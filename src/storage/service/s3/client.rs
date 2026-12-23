//! Requests that are tried again if it's worth it.

use super::sign::Headers;
use crate::error::{Error, Result};
use bytes::Bytes;
use rand::Rng;
use reqwest::{Client, Method, Response};
use rustls_platform_verifier::BuilderVerifierExt;
use std::sync::Arc;
use std::time::Duration;

/// A client that trusts what the system trusts.
pub fn client() -> Result<Client> {
    // Databases and mails use the same one. Programs with two of them don't know which to take.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|builder| builder.with_platform_verifier())
        .map_err(|e| Error::Config(format!("encrypted connections aren't possible: {e}")))?
        .with_no_client_auth();
    Client::builder()
        .tls_backend_preconfigured(tls)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .pool_idle_timeout(Duration::from_secs(20))
        .user_agent(concat!("noolara/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| Error::Config(explain(&e)))
}

/// Why something didn't work: errors only say where, and what is behind them is more interesting.
pub fn explain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut causes = vec![error.to_string()];
    let mut cause = error.source();
    while let Some(error) = cause {
        let text = error.to_string();
        if causes.last().is_none_or(|last| !last.contains(&text)) {
            causes.push(text);
        }
        cause = error.source();
    }
    causes.join(": ")
}

/// The first element with this name in an XML document.
pub fn element(xml: &str, name: &str) -> Option<String> {
    let (_, rest) = xml.split_once(&format!("<{name}>"))?;
    let (text, _) = rest.split_once(&format!("</{name}>"))?;
    let entities = [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#34;", "\""), ("&apos;", "'"), ("&#39;", "'"), ("&amp;", "&")];
    Some(entities.iter().fold(text.to_string(), |text, (entity, c)| text.replace(entity, c)))
}

/// What became of a request.
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    /// 0 if there was no answer.
    pub status: u16,
    /// `NoSuchKey`
    pub code: String,
    message: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.code.as_str(), self.status) {
            ("", 0) => f.write_str(&self.message),
            ("", status) => write!(f, "{} ({status})", self.message),
            (code, _) => write!(f, "{} ({code})", self.message),
        }
    }
}

impl Problem {
    /// What S3 says about it.
    pub fn read(status: u16, answer: &str) -> Problem {
        let reason = reqwest::StatusCode::from_u16(status).ok().and_then(|status| status.canonical_reason()).unwrap_or("it didn't work");
        let code = element(answer, "Code").unwrap_or_default();
        Problem { status, code, message: element(answer, "Message").unwrap_or_else(|| reason.to_string()) }
    }

    pub fn unanswered(message: String) -> Problem {
        Problem { status: 0, code: String::new(), message }
    }

    /// Whether there is no such file.
    pub fn is_missing(&self) -> bool {
        self.status == 404 && matches!(self.code.as_str(), "" | "NoSuchKey" | "NotFound")
    }

    /// Whether it could work the next time.
    fn is_temporary(&self) -> bool {
        matches!(self.status, 0 | 429 | 500 | 502 | 503 | 504) || self.code == "RequestTimeout"
    }
}

const ATTEMPTS: u32 = 3;
/// For how long to wait for something to happen.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// Send a request, several times if it has to be. `sign` gives it its headers each time.
pub async fn send(client: &Client, method: &Method, url: &str, content: Bytes, sign: impl Fn() -> Headers) -> Result<Response, Problem> {
    // Slow connections need some time for what they send.
    let patience = PATIENCE + Duration::from_secs(content.len() as u64 / 50_000);
    let mut attempt = 0;
    loop {
        attempt += 1;
        let request = sign().iter().fold(client.request(method.clone(), url), |request, (name, value)| request.header(name, value));
        let sent = tokio::time::timeout(patience, request.body(content.clone()).send()).await;
        let problem = match sent {
            Ok(Ok(response)) if response.status().is_success() => return Ok(response),
            Ok(Ok(response)) => {
                let status = response.status().as_u16();
                let answer = tokio::time::timeout(PATIENCE, response.text()).await.ok().and_then(|answer| answer.ok());
                Problem::read(status, &answer.unwrap_or_default())
            }
            Ok(Err(e)) => Problem::unanswered(explain(&e.without_url())),
            Err(_) => Problem::unanswered("there was no answer in time".into()),
        };
        if attempt == ATTEMPTS || !problem.is_temporary() {
            return Err(problem);
        }
        log::debug!("S3: {problem}, trying again");
        let pause = 100 * 4u64.pow(attempt - 1);
        let pause = rand::thread_rng().gen_range(pause / 2..=pause);
        tokio::time::sleep(Duration::from_millis(pause)).await;
    }
}
