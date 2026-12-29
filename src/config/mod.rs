//! Application configuration.
//!
//! Settings are layered like Rails' `config/environments/*`:
//!
//! 1. built-in defaults for the current environment,
//! 2. `config/settings.toml`, or the file that `CONFIG_PATH` names,
//! 3. `config/environments/<env>.toml`,
//! 4. the encrypted [`Credentials`], where a `password` in the section `[mailer.smtp]` is that of
//!    the settings,
//! 5. environment variables: `DATABASE_URL`, `SECRET_KEY_BASE`, `HOST`, `PORT`, `WEB_CONCURRENCY`,
//!    `ANIMALS_DATABASE_URL` for `databases.animals.url`, and `NOOLARA__MAILER__SMTP__PASSWORD` for
//!    `mailer.smtp.password`, as for all others.
//!
//! Sections that noolara doesn't know are yours, see [`Config::get`] and [`Config::credential`].
//!
//! A program that was built with `--release` contains the files, so they don't have to be on the
//! server: see [`run!`](crate::run!). One that is there takes the place of that in the program.

mod credentials;
mod environment;
mod settings;

pub use credentials::Credentials;
pub use environment::Environment;
pub use settings::*;

use crate::app::databases::PRIMARY;
use crate::app::{Content, Files, Root};
use crate::error::{Error, Result};
use crate::mailer::DeliveryMethod;
use crate::record::db::sibling;
use crate::support::similar;
use crate::support::time::{Tz, find_zone};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Default settings file, kept for backwards compatibility with earlier noolara versions.
pub const DEFAULT_CONFIG_PATH: &str = "config/settings.toml";

/// What the settings files can contain.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct FileConfig {
    app_name: Option<String>,
    time_zone: Option<String>,
    secret_key_base: Option<String>,
    server: ServerConfig,
    database: DatabaseConfig,
    databases: BTreeMap<String, DatabaseConfig>,
    encryption: EncryptionConfig,
    cors: CorsConfig,
    security: SecurityConfig,
    session: SessionConfig,
    i18n: I18nConfig,
    mailer: MailerConfig,
    mailbox: MailboxConfig,
    jobs: JobsConfig,
    cable: CableConfig,
    cache: CacheConfig,
    storage: StorageConfig,
    views: ViewsConfig,
    assets: AssetsConfig,
    log: LogConfig,
    mongodb: Option<MongoConfig>,
}

/// The fully resolved configuration.
#[derive(Clone)]
pub struct Config {
    pub env: Environment,
    pub root: PathBuf,
    pub app_name: String,
    /// `time_zone = "Europe/Istanbul"`, for requests and jobs that don't have
    /// [another one](crate::support::time). UTC if there is none.
    pub time_zone: Tz,
    pub secret_key_base: String,
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    /// `[databases.<name>]`, see [several databases](crate::record::db#several-databases).
    pub databases: BTreeMap<String, DatabaseConfig>,
    pub encryption: EncryptionConfig,
    pub cors: CorsConfig,
    pub security: SecurityConfig,
    pub session: SessionConfig,
    pub i18n: I18nConfig,
    pub mailer: MailerConfig,
    pub mailbox: MailboxConfig,
    pub jobs: JobsConfig,
    pub cable: CableConfig,
    pub cache: CacheConfig,
    pub storage: StorageConfig,
    pub views: ViewsConfig,
    pub assets: AssetsConfig,
    pub log: LogConfig,
    pub mongodb: Option<MongoConfig>,
    /// The merged settings document, for custom sections (see [`Config::get`]).
    pub raw: toml::Value,
    /// Decrypted credentials, if any.
    pub credentials: toml::Value,
    /// What the program contains, see [`run!`](crate::run!).
    pub(crate) files: Files,
    /// What is odd about the settings. Logged when the app starts, because there is no log yet
    /// when they are read.
    pub(crate) warnings: Vec<String>,
}

/// Most sections contain secrets, and what is printed ends up in a log.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Config { env, root, app_name, .. } = self;
        f.debug_struct("Config").field("env", env).field("root", root).field("app_name", app_name).finish_non_exhaustive()
    }
}

fn env_defaults(env: Environment) -> toml::Value {
    let settings = match env {
        // Only names that lead to a developer's machine, so that other sites can't reach the app
        // through its visitor's browser by pointing their own name to it.
        Environment::Development => {
            r#"
            [server]
            timing = true
            [database]
            url = "sqlite://db/development.sqlite3"
            log_queries = true
            [security]
            expose_detailed_errors = true
            allowed_hosts = [".localhost", ".test", "0.0.0.0/0", "::/0"]
            [views]
            reload = true
            strict_loading = true
            [mailer]
            previews = true
            [mailbox]
            pages = true
            [log]
            level = "debug"
            "#
        }
        Environment::Test => {
            r#"
            [database]
            url = "sqlite::memory:"
            [encryption]
            key = "the key for tests, which everybody knows"
            support_unencrypted_data = true
            [security]
            csrf_protection = false
            expose_detailed_errors = true
            [views]
            strict_loading = true
            [mailer]
            delivery_method = "test"
            [jobs]
            adapter = "test"
            [cable]
            adapter = "test"
            [cache]
            store = "null"
            [storage]
            root = "tmp/storage"
            "#
        }
        Environment::Production | Environment::Other(_) => {
            r#"
            [server]
            host = "0.0.0.0"
            compress = true
            [security]
            enable_hsts = true
            [session]
            secure = true
            [log]
            request_id = true
            "#
        }
    };
    let mut settings = toml::from_str(settings).expect("valid built-in defaults");
    if !env.is_local() {
        set_path(&mut settings, &["database", "url"], format!("sqlite://db/{env}.sqlite3").into());
    }
    settings
}

/// Deep-merge `overlay` into `base` (tables merge recursively, other values replace).
pub fn merge_toml(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(b), toml::Value::Table(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(existing) => merge_toml(existing, v),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (b, o) => *b = o,
    }
}

fn read_toml(file: &Content, name: &str) -> Result<toml::Value> {
    toml::from_str(&file.read_text()?).map_err(|e| Error::Config(format!("{}: {e}", file.place(name))))
}

fn set_path(doc: &mut toml::Value, path: &[&str], value: toml::Value) {
    let mut cur = doc;
    for (i, key) in path.iter().enumerate() {
        let table = match cur {
            toml::Value::Table(t) => t,
            _ => return,
        };
        if i == path.len() - 1 {
            table.insert(key.to_string(), value);
            return;
        }
        cur = table.entry(key.to_string()).or_insert_with(|| toml::Value::Table(Default::default()));
    }
}

impl Config {
    /// Load configuration for the current environment from the current directory.
    pub fn load() -> Result<Config> {
        let root = std::env::var("NOOLARA_ROOT").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."));
        Self::load_from(&root, Environment::current())
    }

    /// Load configuration rooted at `root` for `env`.
    pub fn load_from(root: &Path, env: Environment) -> Result<Config> {
        Self::load_with(Files::default(), root, env)
    }

    /// The same for a program that contains these files. Those below `root` take their place.
    pub(crate) fn load_with(files: Files, root: &Path, env: Environment) -> Result<Config> {
        let mut doc = env_defaults(env);
        let all = files.root_in(root, "");
        let settings = match std::env::var("CONFIG_PATH").ok().filter(|path| !path.is_empty()) {
            Some(path) if !Path::new(&path).is_file() => return Err(Error::Config(format!("CONFIG_PATH: there is no file {path}"))),
            Some(path) => Some(Content::File(path.into())),
            None => all.find(DEFAULT_CONFIG_PATH),
        };
        let of_env = format!("config/environments/{env}.toml");
        for (file, name) in [(settings, DEFAULT_CONFIG_PATH), (all.find(&of_env), &of_env)] {
            if let Some(file) = file {
                merge_toml(&mut doc, read_toml(&file, name)?);
            }
        }
        let (credentials, warning) = match Credentials::find(root, env, &files).read() {
            Ok(credentials) => (credentials, None),
            Err(e) => (None, Some(format!("could not read the credentials: {e}"))),
        };
        let known = serde_json::to_value(FileConfig::default()).unwrap_or_default();
        if let Some(settings) = credentials.as_ref().and_then(|credentials| settings_in(credentials, &known)) {
            merge_toml(&mut doc, settings);
        }
        apply_env_vars(&mut doc, |name| std::env::var(name).ok());
        apply_overrides(
            &mut doc,
            &known,
            std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?))),
        );
        let mut config = Self::from_toml(root, env, doc, credentials.unwrap_or(toml::Value::Table(Default::default())))?;
        config.warnings.extend(warning);
        config.files = files;
        Ok(config)
    }

    /// Defaults only, without reading files (useful in tests).
    pub fn defaults(env: Environment) -> Config {
        Self::from_toml(Path::new("."), env, env_defaults(env), toml::Value::Table(Default::default()))
            .expect("built-in defaults are valid")
    }

    /// The directory of the application: `NOOLARA_ROOT`, or else the closest one with a
    /// `config/settings.toml` that the current directory is in, or else the current directory.
    pub fn find_root() -> PathBuf {
        if let Some(root) = std::env::var_os("NOOLARA_ROOT").filter(|root| !root.is_empty()) {
            return root.into();
        }
        let here = std::env::current_dir().unwrap_or_else(|_| ".".into());
        let root = here.ancestors().find(|dir| dir.join(DEFAULT_CONFIG_PATH).is_file());
        root.map_or_else(|| here.clone(), Path::to_path_buf)
    }

    /// The configuration for tests of the application in this directory:
    /// `Config::test(env!("CARGO_MANIFEST_DIR"))`.
    pub fn test(root: impl AsRef<Path>) -> Result<Config> {
        Self::load_from(root.as_ref(), Environment::Test)
    }

    fn from_toml(root: &Path, env: Environment, doc: toml::Value, credentials: toml::Value) -> Result<Config> {
        let mut complete = doc.clone();
        complete_databases(&mut complete);
        let file: FileConfig = complete.try_into().map_err(|e: toml::de::Error| Error::Config(e.to_string()))?;
        let app_name = file.app_name.clone().unwrap_or_else(|| {
            std::fs::canonicalize(root)
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "noolara".into())
        });
        let time_zone = file.time_zone.as_deref().map_or(Ok(Tz::UTC), find_zone);
        let time_zone = time_zone.map_err(|e| Error::Config(format!("time_zone: {e}")))?;
        let secret_key_base = file
            .secret_key_base
            .clone()
            .or_else(|| credentials.get("secret_key_base").and_then(|v| v.as_str()).map(String::from))
            .unwrap_or_else(|| match env {
                Environment::Test => "test-secret-key-base-0123456789abcdef0123456789abcdef".into(),
                Environment::Development => local_secret(root),
                Environment::Production | Environment::Other(_) => String::new(),
            });
        let mut session = file.session.clone();
        if session.key.is_empty() {
            session.key = format!("_{}_session", crate::support::parameterize_with(&app_name, "_"));
        }
        let mut warnings = unknown_settings(&doc);
        let is_sent = !matches!(file.mailer.delivery_method, DeliveryMethod::Log | DeliveryMethod::Test);
        if !env.is_local() && is_sent && file.mailer.default_url_host.is_empty() {
            warnings.push("links in mails lead to this computer: mailer.default_url_host is missing".into());
        }
        Ok(Config {
            env,
            root: root.to_path_buf(),
            app_name,
            time_zone,
            secret_key_base,
            server: file.server,
            database: file.database,
            databases: file.databases,
            encryption: file.encryption,
            cors: file.cors,
            security: file.security,
            session,
            i18n: file.i18n,
            mailer: file.mailer,
            mailbox: file.mailbox,
            jobs: file.jobs,
            cable: file.cable,
            cache: file.cache,
            storage: file.storage,
            views: file.views,
            assets: file.assets,
            log: file.log,
            mongodb: file.mongodb,
            warnings,
            raw: doc,
            credentials,
            files: Files::default(),
        })
    }

    /// Fail early on settings that are unsafe or can't work.
    pub fn validate(&self) -> Result<()> {
        if !self.env.is_local() && self.secret_key_base.len() < 32 {
            return Err(Error::Config(
                "secret_key_base is missing or too short: set SECRET_KEY_BASE or add it to the credentials (the command `secret` makes one up)"
                    .into(),
            ));
        }
        if self.cors.allow_credentials && self.cors.allow_origin.split(',').any(|origin| origin.trim() == "*") {
            return Err(Error::Config(
                "cors.allow_credentials would let every site act for its visitors: name the origins in cors.allow_origin".into(),
            ));
        }
        if self.databases.contains_key(PRIMARY) {
            return Err(Error::Config("[databases.primary] needs another name, because that's the one of [database]".into()));
        }
        if !self.cable.path.is_empty() && !self.cable.path.starts_with('/') {
            return Err(Error::Config(format!("cable.path starts with a slash: \"/{}\"", self.cable.path)));
        }
        if self.mailbox.ingress.is_some() && self.mailbox.secret.is_empty() {
            return Err(Error::Config(
                "mailbox.ingress needs mailbox.secret, so that not everybody can send mails to the app: add it to the credentials".into(),
            ));
        }
        if self.session.same_site == crate::http::SameSite::None && !self.session.secure {
            return Err(Error::Config("session.same_site = \"none\" needs session.secure = true".into()));
        }
        Ok(())
    }

    /// Read a custom setting by dotted path: `config.get::<String>("payments.api_url")`.
    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Option<T> {
        lookup(&self.raw, path).and_then(|v| v.clone().try_into().ok())
    }

    /// Read a credential by dotted path: `config.credential::<String>("aws.secret_key")`.
    pub fn credential<T: DeserializeOwned>(&self, path: &str) -> Option<T> {
        lookup(&self.credentials, path).and_then(|v| v.clone().try_into().ok())
    }

    /// The names of all databases, the primary one first.
    pub(crate) fn database_names(&self) -> impl Iterator<Item = &str> {
        let primary = (!self.database.url.is_empty()).then_some(PRIMARY);
        primary.into_iter().chain(self.databases.keys().map(String::as_str))
    }

    /// The settings of the database with this name. If they don't say where it is, it's next to
    /// the primary one: `blog_production_animals`.
    pub(crate) fn database_of(&self, name: &str) -> Result<DatabaseConfig> {
        let is_primary = name == PRIMARY;
        let settings = if is_primary { Some(&self.database) } else { self.databases.get(name) };
        let missing = || Error::Config(format!("there is no database `{name}`: add [databases.{name}] to the settings"));
        let mut settings = settings.cloned().ok_or_else(missing)?;
        if settings.url.is_empty() && !is_primary {
            settings.url = sibling(&self.database.url, name);
        }
        match settings.url.is_empty() {
            true if is_primary => Err(Error::Config("database.url is not set".into())),
            true => Err(Error::Config(format!("databases.{name}.url is not set"))),
            false => Ok(settings),
        }
    }

    /// Resolve a path relative to the application root.
    pub fn path(&self, relative: impl AsRef<Path>) -> PathBuf {
        let r = relative.as_ref();
        if r.is_absolute() { r.to_path_buf() } else { self.root.join(r) }
    }

    /// The files of the application in one of its directories, such as `app/views`: those that are
    /// there, and those in the program.
    pub(crate) fn files_in(&self, dir: &str) -> Root {
        self.files.root_in(&self.root, dir)
    }

    /// Where URLs lead that aren't made for a request.
    pub(crate) fn default_base_url(&self) -> String {
        match self.mailer.default_url_host.trim_end_matches('/') {
            "" => format!("http://localhost:{}", self.server.port),
            url if url.contains("://") => url.to_string(),
            host => format!("https://{host}"),
        }
    }
}

fn lookup<'a>(doc: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    path.split('.').try_fold(doc, |cur, key| cur.get(key))
}

/// The part of the credentials that are settings of the framework: `[mailer.smtp] password = "..."`
/// is the password of that section.
fn settings_in(credentials: &toml::Value, known: &serde_json::Value) -> Option<toml::Value> {
    let (Some(credentials), Some(known)) = (credentials.as_table(), known.as_object().filter(|known| !known.is_empty())) else {
        return Some(credentials.clone());
    };
    let known = credentials.iter().filter_map(|(key, value)| Some((key.clone(), settings_in(value, known.get(key)?)?)));
    Some(toml::Value::Table(known.collect())).filter(|settings| settings.as_table().is_some_and(|table| !table.is_empty()))
}

/// What `[databases.animals]` doesn't say is as in `[database]`, except for where it is.
fn complete_databases(doc: &mut toml::Value) {
    let mut primary = doc.get("database").cloned().unwrap_or_else(|| toml::Value::Table(Default::default()));
    if let Some(primary) = primary.as_table_mut() {
        primary.remove("url");
        primary.remove("replicas");
    }
    for (_, settings) in doc.get_mut("databases").and_then(toml::Value::as_table_mut).into_iter().flatten() {
        let mut complete = primary.clone();
        merge_toml(&mut complete, settings.clone());
        *settings = complete;
    }
}

/// The variables that others know as well.
fn apply_env_vars(doc: &mut toml::Value, variable: impl Fn(&str) -> Option<String>) {
    let number = |s: String| s.parse::<i64>().map(toml::Value::Integer).unwrap_or(toml::Value::String(s));
    let vars: [(&str, &[&str], fn(String) -> toml::Value); 6] = [
        ("DATABASE_URL", &["database", "url"], toml::Value::String),
        ("SECRET_KEY_BASE", &["secret_key_base"], toml::Value::String),
        ("HOST", &["server", "host"], toml::Value::String),
        ("PORT", &["server", "port"], number),
        ("WEB_CONCURRENCY", &["server", "workers"], number),
        ("NOOLARA_LOG_QUERIES", &["database", "log_queries"], |s| toml::Value::Boolean(s == "1" || s == "true")),
    ];
    let variable = |name: &str| variable(name).filter(|value| !value.is_empty());
    for (name, path, convert) in vars {
        if let Some(value) = variable(name) {
            set_path(doc, path, convert(value));
        }
    }
    let databases: Vec<String> =
        doc.get("databases").and_then(toml::Value::as_table).into_iter().flat_map(|table| table.keys().cloned()).collect();
    for name in databases {
        if let Some(url) = variable(&format!("{}_DATABASE_URL", name.replace('-', "_").to_uppercase())) {
            set_path(doc, &["databases", &name, "url"], url.into());
        }
    }
}

/// `NOOLARA__MAILER__SMTP__PASSWORD` is the setting `mailer.smtp.password`.
fn apply_overrides(doc: &mut toml::Value, known: &serde_json::Value, variables: impl Iterator<Item = (String, String)>) {
    for (name, text) in variables {
        let Some(path) = name.strip_prefix("NOOLARA__").map(str::to_lowercase) else { continue };
        let path: Vec<&str> = path.split("__").collect();
        let default = match path[..] {
            ["databases", _, ref setting @ ..] => setting.iter().try_fold(&known["database"], |known, key| known.get(key)),
            _ => path.iter().try_fold(known, |known, key| known.get(key)),
        };
        let value = match default {
            Some(serde_json::Value::Bool(_)) => match text.as_str() {
                "true" | "1" => Some(true.into()),
                "false" | "0" | "" => Some(false.into()),
                _ => None,
            },
            Some(serde_json::Value::Number(_)) => text.parse::<i64>().map(Into::into).or(text.parse::<f64>().map(Into::into)).ok(),
            Some(serde_json::Value::Array(_)) => {
                let items = text.split(',').map(str::trim).filter(|item| !item.is_empty());
                Some(items.map(toml::Value::from).collect::<Vec<_>>().into())
            }
            _ => None,
        };
        // What doesn't fit is reported when the settings are read.
        set_path(doc, &path, value.unwrap_or(toml::Value::String(text)));
    }
}

/// Development secret persisted in `tmp/local_secret.txt` so sessions survive restarts.
fn local_secret(root: &Path) -> String {
    let path = root.join("tmp/local_secret.txt");
    if let Ok(s) = std::fs::read_to_string(&path)
        && s.trim().len() >= 32
    {
        return s.trim().to_string();
    }
    let secret = crate::security::generate_secret();
    if let Err(e) = credentials::write_secret(&path, &secret) {
        eprintln!("{} could not be written ({e}): sessions will end with the program", path.display());
    }
    secret
}

/// Settings in the known sections that don't exist, usually because of a typo.
fn unknown_settings(doc: &toml::Value) -> Vec<String> {
    let known = serde_json::to_value(FileConfig::default()).unwrap_or_default();
    let (Some(doc), Some(known)) = (doc.as_table(), known.as_object()) else { return Vec::new() };
    let mut warnings = Vec::new();
    for (section, settings) in doc {
        if section == "databases" {
            for (name, settings) in settings.as_table().into_iter().flatten() {
                if let (Some(settings), Some(known)) = (settings.as_table(), known["database"].as_object()) {
                    check_section(&format!("databases.{name}"), settings, known, &mut warnings);
                }
            }
            continue;
        }
        match (known.get(section), settings.as_table()) {
            (Some(serde_json::Value::Object(known)), Some(settings)) => check_section(section, settings, known, &mut warnings),
            (Some(_), _) => {}
            // It may be a section of the application, unless it looks like one of ours.
            (None, _) => {
                if let Some(meant) = similar(section, known.keys()) {
                    warnings.push(format!("the settings have a section `{section}`; did you mean `{meant}`?"));
                }
            }
        }
    }
    warnings
}

fn check_section(path: &str, settings: &toml::Table, known: &serde_json::Map<String, serde_json::Value>, warnings: &mut Vec<String>) {
    for (key, value) in settings {
        match (known.get(key), value.as_table()) {
            // Empty by default means that any key is fine.
            (Some(serde_json::Value::Object(known)), Some(settings)) if !known.is_empty() => {
                check_section(&format!("{path}.{key}"), settings, known, warnings)
            }
            (Some(_), _) => {}
            (None, _) => {
                let hint = similar(key, known.keys()).map(|meant| format!("; did you mean `{meant}`?")).unwrap_or_default();
                warnings.push(format!("there is no setting `{path}.{key}`{hint}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layering() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("config/environments")).unwrap();
        std::fs::write(
            dir.path().join("config/settings.toml"),
            "app_name = \"Blog\"\n[server]\nport = 8080\n[payments]\napi_url = \"https://pay\"\n[mongodb]\nuri = \"mongodb://x\"\ndb = \"d\"\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("config/environments/test.toml"), "[server]\nport = 9999\n").unwrap();
        let c = Config::load_from(dir.path(), Environment::Test).unwrap();
        assert_eq!(c.server.port, 9999);
        assert_eq!(c.app_name, "Blog");
        assert_eq!(c.session.key, "_blog_session");
        assert_eq!(c.database.url, "sqlite::memory:");
        assert!(!c.security.csrf_protection);
        assert_eq!(c.get::<String>("payments.api_url").as_deref(), Some("https://pay"));
        assert_eq!(c.mongodb.unwrap().db, "d");
        assert_eq!(c.jobs.adapter, crate::jobs::Adapter::Test);
        std::fs::write(dir.path().join("config/environments/test.toml"), "[jobs]\nadapter = \"sidekiq\"").unwrap();
        let error = Config::load_from(dir.path(), Environment::Test).unwrap_err().to_string();
        assert!(error.contains("sidekiq") && error.contains("`database`"), "{error}");
        std::fs::remove_file(dir.path().join("config/environments/test.toml")).unwrap();

        let prod = Config::load_from(dir.path(), Environment::Production).unwrap();
        assert_eq!(prod.server.port, 8080);
        assert!(prod.validate().is_err());
        let staging = Config::load_from(dir.path(), Environment::parse("Staging")).unwrap();
        assert_eq!((staging.env.as_str(), staging.database.url.as_str()), ("staging", "sqlite://db/staging.sqlite3"));
        assert!(staging.session.secure && !staging.security.expose_detailed_errors && staging.validate().is_err());
    }

    #[test]
    fn secrets_in_other_places() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("config")).unwrap();
        std::fs::write(dir.path().join("config/settings.toml"), "[mailer.smtp]\nhost = \"a\"\npassword = \"public\"").unwrap();
        let secrets = "[mailer.smtp]\npassword = \"secret\"\nnote = 1\n[payments]\nkey = \"k\"\n[security.headers]\nx = \"y\"";
        Credentials::shared(dir.path()).write_plaintext(secrets).unwrap();
        let config = Config::load_from(dir.path(), Environment::Test).unwrap();
        let smtp = &config.mailer.smtp;
        assert_eq!((smtp.host.as_str(), smtp.password.as_deref()), ("a", Some("secret")));
        assert_eq!(config.security.headers.get("x").map(String::as_str), Some("y"));
        assert_eq!((config.get::<String>("payments.key"), config.credential::<String>("payments.key")), (None, Some("k".into())));
        assert_eq!(config.warnings, Vec::<String>::new());

        let variables = [
            ("NOOLARA__MAILER__SMTP__PASSWORD", "12345"),
            ("NOOLARA__MAILER__SMTP__PORT", "25"),
            ("NOOLARA__JOBS__QUEUES", "urgent, mail*"),
            ("NOOLARA__SECURITY__FORCE_SSL", "1"),
            ("NOOLARA__PAYMENTS__URL", "https://pay"),
            ("NOOLARA_ENV", "test"),
        ];
        let mut doc = env_defaults(Environment::Test);
        let known = serde_json::to_value(FileConfig::default()).unwrap();
        apply_overrides(&mut doc, &known, variables.iter().map(|(name, value)| (name.to_string(), value.to_string())));
        let mut config = Config::from_toml(dir.path(), Environment::Test, doc.clone(), toml::Value::Table(Default::default())).unwrap();
        assert_eq!((config.mailer.smtp.password.as_deref(), config.mailer.smtp.port), (Some("12345"), 25));
        assert_eq!(config.default_base_url(), format!("http://localhost:{}", config.server.port));
        config.mailer.default_url_host = "shop.example.com/".into();
        assert_eq!(config.default_base_url(), "https://shop.example.com");
        assert_eq!((&config.jobs.queues, config.security.force_ssl), (&vec!["urgent".to_string(), "mail*".into()], true));
        assert_eq!(config.get::<String>("payments.url").as_deref(), Some("https://pay"));
        apply_overrides(&mut doc, &known, [("NOOLARA__SERVER__PORT".to_string(), "x".to_string())].into_iter());
        let error = Config::from_toml(dir.path(), Environment::Test, doc, toml::Value::Table(Default::default())).unwrap_err();
        assert!(error.to_string().contains("port"), "{error}");
    }

    #[test]
    fn several_databases() {
        let read = |settings: &str, variables: &[(&str, &str)]| {
            let mut doc: toml::Value = toml::from_str(settings).unwrap();
            apply_env_vars(&mut doc, |name| variables.iter().find(|(known, _)| *known == name).map(|(_, value)| value.to_string()));
            let known = serde_json::to_value(FileConfig::default()).unwrap();
            apply_overrides(&mut doc, &known, variables.iter().map(|(name, value)| (name.to_string(), value.to_string())));
            Config::from_toml(Path::new("."), Environment::Production, doc, toml::Value::Table(Default::default())).unwrap()
        };
        let settings = "
            [database]
            url = \"postgres://localhost/blog\"
            pool = 7
            replicas = [\"postgres://copy/blog\"]
            replica_delay = 5
            [databases.animals]
            [databases.big-ones]
            url = \"mysql://localhost/whales\"
            pool = 3
        ";
        let config = read(settings, &[]);
        assert_eq!(config.database_names().collect::<Vec<_>>(), ["primary", "animals", "big-ones"]);
        let what = |config: &Config, name: &str| {
            let DatabaseConfig { url, pool, replicas, replica_delay, .. } = config.database_of(name).unwrap();
            (url, pool, replicas.len(), replica_delay)
        };
        assert_eq!(what(&config, "primary"), ("postgres://localhost/blog".into(), 7, 1, 5.0));
        assert_eq!(what(&config, "animals"), ("postgres://localhost/blog_animals".into(), 7, 0, 5.0));
        assert_eq!(what(&config, "big-ones"), ("mysql://localhost/whales".into(), 3, 0, 5.0));
        assert!(config.database_of("plants").unwrap_err().to_string().contains("add [databases.plants]"));

        let variables = [
            ("DATABASE_URL", "postgres://db/blog"),
            ("BIG_ONES_DATABASE_URL", "postgres://db/whales"),
            ("NOOLARA__DATABASES__ANIMALS__POOL", "9"),
            ("NOOLARA__DATABASES__ANIMALS__REPLICAS", "postgres://a/b, postgres://c/d"),
        ];
        let config = read(settings, &variables);
        assert_eq!(what(&config, "animals"), ("postgres://db/blog_animals".into(), 9, 2, 5.0));
        assert_eq!(what(&config, "big-ones").0, "postgres://db/whales");
        let unknown = unknown_settings(&toml::from_str("[databases.animals]\npol = 3").unwrap());
        assert_eq!(unknown, ["there is no setting `databases.animals.pol`; did you mean `pool`?"]);
        let secrets = "url = \"postgres://u:secret@localhost/a\"\nreplicas = [\"postgres://u:secret@copy/a\"]\n";
        let config = read(&format!("[databases.a]\n{secrets}[mongodb]\nuri = \"mongodb://u:secret@localhost\"\ndb = \"a\""), &[]);
        let shown = format!("{config:?} {:?} {:?}", config.databases, config.mongodb);
        assert!(shown.contains("postgres://u:[FILTERED]@copy/a") && !shown.contains("secret"), "{shown}");
    }

    #[test]
    fn storage_services() {
        let read = |settings: &str, variables: &[(&str, &str)]| {
            let mut doc: toml::Value = toml::from_str(settings).unwrap();
            let known = serde_json::to_value(FileConfig::default()).unwrap();
            apply_overrides(&mut doc, &known, variables.iter().map(|(name, value)| (name.to_string(), value.to_string())));
            Config::from_toml(Path::new("."), Environment::Test, doc, toml::Value::Table(Default::default()))
        };
        let amazon = "[storage.services.amazon]\ntype = \"s3\"\nbucket = \"files\"\nheaders = { cache-control = \"public\" }";
        let variables = [
            ("NOOLARA__STORAGE__SERVICES__AMAZON__PUBLIC", "true"),
            ("NOOLARA__STORAGE__SERVICES__AMAZON__SECRET_ACCESS_KEY", "secret"),
            ("NOOLARA__STORAGE__SERVICES__AMAZON__FORCE_PATH_STYLE", "0"),
            ("NOOLARA__STORAGE__SERVICES__BOTH__TYPE", "mirror"),
            ("NOOLARA__STORAGE__SERVICES__BOTH__PRIMARY", "local"),
            ("NOOLARA__STORAGE__SERVICES__BOTH__MIRRORS", "amazon, disk"),
        ];
        let config = read(amazon, &variables).unwrap();
        let ServiceConfig::S3(bucket) = &config.storage.services["amazon"] else { panic!("{:?}", config.storage) };
        assert_eq!((bucket.bucket.as_str(), bucket.public, bucket.force_path_style), ("files", true, Some(false)));
        assert_eq!((bucket.secret_access_key.as_deref(), bucket.headers["cache-control"].as_str()), (Some("secret"), "public"));
        assert!(!format!("{config:?} {:?}", config.storage).contains("secret"));
        assert!(matches!(&config.storage.services["both"], ServiceConfig::Mirror { mirrors, .. } if mirrors == &["amazon", "disk"]));

        let problem = |line: &str| read(&format!("{amazon}\n{line}"), &[]).unwrap_err().to_string();
        assert!(problem("buckte = \"files\"").contains("unknown field `buckte`"));
        assert!(problem("public = \"maybe\"").contains("expected true or false, not \"maybe\""));
    }

    #[test]
    fn typos() {
        let settings = r#"
            [securty]
            force_ssl = true
            [server]
            prot = 80
            [mailer.smtp]
            usernam = "x"
            [security.headers]
            anything = "is fine"
            [payments]
            api_url = "x"
        "#;
        let mut warnings = unknown_settings(&toml::from_str(settings).unwrap());
        warnings.sort();
        assert_eq!(
            warnings,
            [
                "the settings have a section `securty`; did you mean `security`?",
                "there is no setting `mailer.smtp.usernam`; did you mean `username`?",
                "there is no setting `server.prot`; did you mean `port`?",
            ]
        );
        for env in [Environment::Development, Environment::Test, Environment::Production] {
            assert_eq!(Config::defaults(env).warnings, Vec::<String>::new());
        }
    }

    #[test]
    fn unsafe_combinations() {
        let mut config = Config::defaults(Environment::Test);
        config.cors.allow_origin = "*".into();
        assert!(config.validate().is_ok());
        config.cors.allow_credentials = true;
        assert!(config.validate().unwrap_err().to_string().contains("allow_credentials"));
        config.cors.allow_origin = "https://a.com".into();
        assert!(config.validate().is_ok());
        config.session.same_site = crate::http::SameSite::None;
        assert!(config.validate().is_err());
    }

    #[test]
    fn credentials_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".gitignore"), "/target").unwrap();
        let creds = Credentials::new(root, Environment::Production);
        creds.write_plaintext("secret_key_base = \"abcdefghijklmnopqrstuvwxyz0123456789\"\n[aws]\nkey = \"k\"\n").unwrap();
        assert!(root.join("config/master.key").exists());
        assert_eq!(std::fs::read_to_string(root.join(".gitignore")).unwrap(), "/target\n/config/master.key\n");
        let c = Config::load_from(root, Environment::Production).unwrap();
        assert!(c.validate().is_ok());
        assert_eq!(c.credential::<String>("aws.key").as_deref(), Some("k"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(root.join("config/master.key")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // An environment can have its own.
        let staging = Environment::parse("staging");
        Credentials::only_for(root, staging).write_plaintext("[aws]\nkey = \"s\"\n").unwrap();
        let key = |env| Config::load_from(root, env).unwrap().credential::<String>("aws.key").unwrap();
        assert_eq!((key(staging), key(Environment::Production)), ("s".into(), "k".into()));

        // Without the key the file must not be overwritten with something only a new key opens.
        std::fs::remove_file(root.join("config/master.key")).unwrap();
        assert!(Credentials::shared(root).write_plaintext("a = 1").is_err());
        let config = Config::load_from(root, Environment::Production).unwrap();
        assert!(config.warnings[0].contains("master.key"), "{:?}", config.warnings);
    }
}
