//! Who signs the requests: keys from the settings, or those that Amazon gives its own machines.

use super::client::{Problem, client, element, explain};
use crate::config::S3Config;
use crate::error::{Error, Result};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration as StdDuration;

/// The keys of a user or a role.
#[derive(Clone, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Keys {
    #[serde(rename = "AccessKeyId")]
    pub id: String,
    #[serde(rename = "SecretAccessKey")]
    pub secret: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default, rename = "Expiration")]
    pub expires_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Keys({})", self.id)
    }
}

/// Where keys that don't last come from.
#[derive(PartialEq)]
enum Source {
    /// The account of a program in a cluster, which stands for a role.
    Token { file: PathBuf, role: String, session: String, sts: String },
    /// The address that a container has for this.
    Container { url: String, token: Option<String>, token_file: Option<PathBuf> },
    /// The address that all machines have.
    Machine { url: String },
}

/// The keys of a service.
#[derive(Clone)]
pub enum KeyRing {
    Fixed(Keys),
    Renewed(Arc<Renewed>),
}

pub struct Renewed {
    source: Source,
    current: Mutex<Option<Keys>>,
    is_renewing: AtomicBool,
}

const HINT: &str = "set `access_key_id` and `secret_access_key` of the service in the credentials, \
                    or AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY";

impl KeyRing {
    /// The keys in the settings, or the first that are found in the places where Amazon's own
    /// programs look for them.
    pub fn find(config: &S3Config, region: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<KeyRing> {
        let keys = |id, secret, token| KeyRing::Fixed(Keys { id, secret, token, expires_at: None });
        match (config.access_key_id.clone(), config.secret_access_key.clone()) {
            (Some(id), Some(secret)) => return Ok(keys(id, secret, config.session_token.clone())),
            (None, None) => {}
            _ => return Err(Error::Config(format!("only one half of the keys is there: {HINT}"))),
        }
        if let (Some(id), Some(secret)) = (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY")) {
            return Ok(keys(id, secret, env("AWS_SESSION_TOKEN")));
        }
        let source = if let (Some(file), Some(role)) = (env("AWS_WEB_IDENTITY_TOKEN_FILE"), env("AWS_ROLE_ARN")) {
            let domain = super::domain_of(region);
            let sts = env("AWS_ENDPOINT_URL_STS").unwrap_or_else(|| format!("https://sts.{region}.{domain}"));
            let session = env("AWS_ROLE_SESSION_NAME").unwrap_or_else(|| "noolara".into());
            Source::Token { file: file.into(), role, session, sts }
        } else if let Some(keys) = in_shared_file(env) {
            return Ok(KeyRing::Fixed(keys));
        } else if let Some(url) = env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")
            .map(|path| format!("http://169.254.170.2{path}"))
            .or_else(|| env("AWS_CONTAINER_CREDENTIALS_FULL_URI"))
        {
            let token_file = env("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE").map(PathBuf::from);
            Source::Container { url, token: env("AWS_CONTAINER_AUTHORIZATION_TOKEN"), token_file }
        } else {
            // Machines elsewhere have no such address.
            let is_elsewhere = config.endpoint.is_some() || env("AWS_EC2_METADATA_DISABLED").as_deref() == Some("true");
            if is_elsewhere {
                return Err(Error::Config(format!("there are no keys: {HINT}")));
            }
            let url = env("AWS_EC2_METADATA_SERVICE_ENDPOINT").unwrap_or_else(|| "http://169.254.169.254".into());
            Source::Machine { url: url.trim_end_matches('/').into() }
        };
        Ok(KeyRing::Renewed(Arc::new(Renewed { source, current: Mutex::default(), is_renewing: AtomicBool::new(false) })))
    }

    /// The keys, if nobody has to be asked for them.
    pub fn ready(&self) -> Option<Keys> {
        match self {
            KeyRing::Fixed(keys) => Some(keys.clone()),
            KeyRing::Renewed(renewed) => renewed.ready(),
        }
    }

    /// The keys. This waits for new ones if there are none, which is only the case when the first
    /// request is signed: later they are renewed in time.
    pub fn get(&self) -> Result<Keys> {
        match self {
            KeyRing::Fixed(keys) => Ok(keys.clone()),
            KeyRing::Renewed(renewed) => renewed.get(),
        }
    }
}

impl Renewed {
    fn current(&self) -> MutexGuard<'_, Option<Keys>> {
        self.current.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn ready(self: &Arc<Self>) -> Option<Keys> {
        let keys = self.current().clone()?;
        let left = keys.expires_at.map_or(Duration::MAX, |time| time - Utc::now());
        if left < Duration::minutes(5) && !self.is_renewing.swap(true, Relaxed) {
            let ring = self.clone();
            std::thread::spawn(move || {
                match ring.ask() {
                    Ok(keys) => *ring.current() = Some(keys),
                    Err(e) => log::warn!("the keys for S3 can't be renewed: {e}"),
                }
                ring.is_renewing.store(false, Relaxed);
            });
        }
        (left > Duration::seconds(30)).then_some(keys)
    }

    fn get(self: &Arc<Self>) -> Result<Keys> {
        if let Some(keys) = self.ready() {
            return Ok(keys);
        }
        let mut current = self.current();
        // Somebody else may have waited for them in the meantime.
        if let Some(keys) = current.as_ref().filter(|keys| keys.expires_at.is_none_or(|time| time - Utc::now() > Duration::seconds(30))) {
            return Ok(keys.clone());
        }
        let keys = std::thread::scope(|scope| scope.spawn(|| self.ask()).join())
            .unwrap_or_else(|_| Err(Error::msg("the search for keys has crashed")))?;
        Ok(current.insert(keys).clone())
    }

    /// Get new keys. URLs are signed where nothing can be awaited, so this has a thread of its own.
    fn ask(&self) -> Result<Keys> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async {
            let mut attempt = 1;
            loop {
                match self.source.ask().await {
                    Err(_) if attempt < 3 => attempt += 1,
                    Err(e) => return Err(Error::msg(format!("there are no keys for S3 ({e}): {HINT}"))),
                    keys => return keys,
                }
                tokio::time::sleep(StdDuration::from_millis(100)).await;
            }
        })
    }
}

impl Source {
    async fn ask(&self) -> Result<Keys> {
        let client = client()?;
        let patience = StdDuration::from_secs(2);
        let text = async |request: reqwest::RequestBuilder, patience: StdDuration| -> Result<String> {
            let response = request.timeout(patience).send().await.map_err(|e| Error::msg(explain(&e)))?;
            let status = response.status();
            let text = response.text().await.map_err(|e| Error::msg(explain(&e)))?;
            if !status.is_success() {
                return Err(Error::msg(Problem::read(status.as_u16(), &text).to_string()));
            }
            Ok(text)
        };
        let parse =
            |text: String| serde_json::from_str::<Keys>(&text).map_err(|e| Error::msg(format!("the answer doesn't contain keys: {e}")));
        match self {
            Source::Token { file, role, session, sts } => {
                let token = tokio::fs::read_to_string(file).await?;
                let form = form_urlencoded::Serializer::new(String::new())
                    .append_pair("Action", "AssumeRoleWithWebIdentity")
                    .append_pair("Version", "2011-06-15")
                    .append_pair("RoleArn", role)
                    .append_pair("RoleSessionName", session)
                    .append_pair("WebIdentityToken", token.trim())
                    .finish();
                let request = client.post(sts).header("content-type", "application/x-www-form-urlencoded").body(form);
                let answer = text(request, StdDuration::from_secs(10)).await?;
                let part = |name: &str| element(&answer, name).ok_or_else(|| Error::msg(format!("the answer has no {name}")));
                let expires_at = part("Expiration")?.parse().ok();
                Ok(Keys { id: part("AccessKeyId")?, secret: part("SecretAccessKey")?, token: Some(part("SessionToken")?), expires_at })
            }
            Source::Container { url, token, token_file } => {
                let token = match token_file {
                    Some(file) => Some(tokio::fs::read_to_string(file).await?.trim().to_string()),
                    None => token.clone(),
                };
                let request = client.get(url);
                let request = token.into_iter().fold(request, |request, token| request.header("authorization", token));
                parse(text(request, patience).await?)
            }
            Source::Machine { url } => {
                let token = client.put(format!("{url}/latest/api/token")).header("x-aws-ec2-metadata-token-ttl-seconds", "300");
                let token = text(token, patience).await?;
                let get = |path: &str| {
                    let url = format!("{url}/latest/meta-data/iam/security-credentials/{path}");
                    client.get(url).header("x-aws-ec2-metadata-token", token.trim())
                };
                let roles = text(get(""), patience).await?;
                let role = roles.lines().next().filter(|role| !role.is_empty()).ok_or_else(|| Error::msg("this machine has no role"))?;
                parse(text(get(role), patience).await?)
            }
        }
    }
}

/// The keys of the `AWS_PROFILE` in `~/.aws/credentials`.
fn in_shared_file(env: &dyn Fn(&str) -> Option<String>) -> Option<Keys> {
    let home = || env("HOME").or_else(|| env("USERPROFILE")).map(|home| PathBuf::from(home).join(".aws/credentials"));
    let path = env("AWS_SHARED_CREDENTIALS_FILE").map(PathBuf::from).or_else(home)?;
    let text = std::fs::read_to_string(path).ok()?;
    let section = format!("[{}]", env("AWS_PROFILE").unwrap_or_else(|| "default".into()));
    let lines = text.lines().map(str::trim).skip_while(|line| *line != section).skip(1).take_while(|line| !line.starts_with('['));
    let settings: Vec<(&str, &str)> = lines
        .filter(|line| !line.starts_with(['#', ';']))
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect();
    let find = |name: &str| settings.iter().find(|(known, _)| *known == name).map(|(_, value)| value.to_string());
    let (id, secret) = (find("aws_access_key_id")?, find("aws_secret_access_key")?);
    Some(Keys { id, secret, token: find("aws_session_token"), expires_at: None })
}
