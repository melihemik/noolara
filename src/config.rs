//! Application configuration.
//!
//! Settings are layered like Rails' `config/environments/*`:
//!
//! 1. built-in defaults for the current environment,
//! 2. `config/settings.toml`,
//! 3. `config/environments/<env>.toml`,
//! 4. environment variables (`DATABASE_URL`, `SECRET_KEY_BASE`, `HOST`, `PORT`, ...).
//!
//! Secrets can live in encrypted credentials (`config/credentials.toml.enc` +
//! `config/master.key` or `NOOLARA_MASTER_KEY`).

use crate::error::{Error, Result};
use crate::security::MessageEncryptor;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Default settings file, kept for backwards compatibility with earlier noolara versions.
pub const DEFAULT_CONFIG_PATH: &str = "config/settings.toml";

/// The running environment (`NOOLARA_ENV` / `RAILS_ENV`-style).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Environment {
    Development,
    Test,
    Production,
}

impl Environment {
    /// Read `NOOLARA_ENV` (falls back to `APP_ENV`, then development).
    pub fn current() -> Environment {
        std::env::var("NOOLARA_ENV")
            .or_else(|_| std::env::var("APP_ENV"))
            .map(|s| Environment::parse(&s))
            .unwrap_or(Environment::Development)
    }

    pub fn parse(s: &str) -> Environment {
        match s.trim().to_ascii_lowercase().as_str() {
            "production" | "prod" => Environment::Production,
            "test" => Environment::Test,
            _ => Environment::Development,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Environment::Development => "development",
            Environment::Test => "test",
            Environment::Production => "production",
        }
    }

    pub fn is_development(&self) -> bool {
        *self == Environment::Development
    }
    pub fn is_test(&self) -> bool {
        *self == Environment::Test
    }
    pub fn is_production(&self) -> bool {
        *self == Environment::Production
    }
}

impl std::fmt::Display for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub workers: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig { host: "127.0.0.1".into(), port: 3000, workers: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct DatabaseConfig {
    /// `sqlite://db/development.sqlite3`, `postgres://user:pass@host/db`, `mysql://...`.
    /// An empty string disables the database.
    pub url: String,
    /// Maximum number of connections.
    pub pool: u32,
    /// Seconds to wait for a free connection.
    pub checkout_timeout: u64,
    /// Seconds after which an idle connection is closed (0 keeps them open).
    pub idle_timeout: u64,
    pub log_queries: bool,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        DatabaseConfig { url: String::new(), pool: 5, checkout_timeout: 5, idle_timeout: 300, log_queries: false }
    }
}

impl DatabaseConfig {
    pub fn pool_options(&self) -> crate::record::db::PoolOptions {
        crate::record::db::PoolOptions {
            max_connections: self.pool,
            acquire_timeout: Duration::from_secs(self.checkout_timeout.max(1)),
            idle_timeout: (self.idle_timeout > 0).then(|| Duration::from_secs(self.idle_timeout)),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct CorsConfig {
    /// `""` disables CORS handling, `"*"` allows any origin.
    pub allow_origin: String,
    pub allowed_methods: Vec<String>,
    pub max_age: usize,
}

impl Default for CorsConfig {
    fn default() -> Self {
        CorsConfig {
            allow_origin: String::new(),
            allowed_methods: ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"].iter().map(|s| s.to_string()).collect(),
            max_age: 3600,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    pub max_payload_bytes: usize,
    /// Host authorization (`config.hosts`). Empty = allow all.
    pub allowed_hosts: Vec<String>,
    /// Show detailed error pages (on in development).
    pub expose_detailed_errors: bool,
    pub enable_hsts: bool,
    /// Redirect plain HTTP requests to HTTPS (`config.force_ssl`).
    pub force_ssl: bool,
    /// `protect_from_forgery` for non-GET requests.
    pub csrf_protection: bool,
    /// Parameters masked in logs (`config.filter_parameters`).
    pub filter_parameters: Vec<String>,
    /// Optional `Content-Security-Policy` header value.
    pub content_security_policy: Option<String>,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        SecurityConfig {
            max_payload_bytes: 10 * 1024 * 1024,
            allowed_hosts: Vec::new(),
            expose_detailed_errors: false,
            enable_hsts: false,
            force_ssl: false,
            csrf_protection: true,
            filter_parameters: ["passw", "secret", "token", "_key", "crypt", "salt", "certificate", "otp", "ssn", "cvv", "cvc"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            content_security_policy: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct SessionConfig {
    /// Cookie name; defaults to `_<app>_session`.
    pub key: String,
    /// Cookie lifetime in seconds (`None` = browser session).
    pub max_age: Option<i64>,
    pub secure: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct I18nConfig {
    pub default_locale: String,
    pub available_locales: Vec<String>,
}

impl Default for I18nConfig {
    fn default() -> Self {
        I18nConfig { default_locale: "en".into(), available_locales: vec!["en".into(), "tr".into()] }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    /// `starttls` (default), `tls` or `none`.
    pub security: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct MailerConfig {
    /// `log`, `test`, `file` or `smtp`.
    pub delivery_method: String,
    pub default_from: String,
    /// Directory for the `file` delivery method.
    pub file_location: String,
    /// Host used to build absolute URLs in emails.
    pub default_url_host: String,
    pub smtp: SmtpConfig,
}

impl Default for MailerConfig {
    fn default() -> Self {
        MailerConfig {
            delivery_method: "log".into(),
            default_from: "from@example.com".into(),
            file_location: "tmp/mails".into(),
            default_url_host: "http://localhost:3000".into(),
            smtp: SmtpConfig { port: 587, security: "starttls".into(), ..Default::default() },
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct JobsConfig {
    /// `async` (in-process), `inline` (run immediately), `database` (persistent queue) or `test`.
    pub adapter: String,
    /// Concurrent workers for the `database` adapter.
    pub workers: usize,
    pub poll_interval_ms: u64,
}

impl Default for JobsConfig {
    fn default() -> Self {
        JobsConfig { adapter: "async".into(), workers: 2, poll_interval_ms: 1000 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct CacheConfig {
    /// `memory` or `null`.
    pub store: String,
    pub max_entries: usize,
}

impl Default for CacheConfig {
    fn default() -> Self {
        CacheConfig { store: "memory".into(), max_entries: 10_000 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// Directory for the disk service.
    pub root: String,
}

impl Default for StorageConfig {
    fn default() -> Self {
        StorageConfig { root: "storage".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ViewsConfig {
    /// Re-read templates on every render (development).
    pub reload: bool,
    pub path: String,
    pub default_layout: String,
}

impl Default for ViewsConfig {
    fn default() -> Self {
        ViewsConfig { reload: false, path: "app/views".into(), default_layout: "application".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct MongoConfig {
    pub uri: String,
    pub db: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct FileConfig {
    app_name: Option<String>,
    secret_key_base: Option<String>,
    server: ServerConfig,
    database: DatabaseConfig,
    cors: CorsConfig,
    security: SecurityConfig,
    session: SessionConfig,
    i18n: I18nConfig,
    mailer: MailerConfig,
    jobs: JobsConfig,
    cache: CacheConfig,
    storage: StorageConfig,
    views: ViewsConfig,
    mongodb: Option<MongoConfig>,
}

/// The fully resolved configuration.
#[derive(Debug, Clone)]
pub struct Config {
    pub env: Environment,
    pub root: PathBuf,
    pub app_name: String,
    pub secret_key_base: String,
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub cors: CorsConfig,
    pub security: SecurityConfig,
    pub session: SessionConfig,
    pub i18n: I18nConfig,
    pub mailer: MailerConfig,
    pub jobs: JobsConfig,
    pub cache: CacheConfig,
    pub storage: StorageConfig,
    pub views: ViewsConfig,
    pub mongodb: Option<MongoConfig>,
    /// The merged settings document, for custom sections (see [`Config::get`]).
    pub raw: toml::Value,
    /// Decrypted credentials, if any.
    pub credentials: toml::Value,
}

fn env_defaults(env: Environment) -> toml::Value {
    let s = match env {
        Environment::Development => {
            r#"
            [database]
            url = "sqlite://db/development.sqlite3"
            log_queries = true
            [security]
            expose_detailed_errors = true
            allowed_hosts = []
            [views]
            reload = true
            [mailer]
            delivery_method = "log"
            "#
        }
        Environment::Test => {
            r#"
            [database]
            url = "sqlite::memory:"
            [security]
            csrf_protection = false
            expose_detailed_errors = true
            allowed_hosts = []
            [mailer]
            delivery_method = "test"
            [jobs]
            adapter = "test"
            [cache]
            store = "null"
            [storage]
            root = "tmp/storage"
            "#
        }
        Environment::Production => {
            r#"
            [database]
            url = "sqlite://db/production.sqlite3"
            [server]
            host = "0.0.0.0"
            [security]
            enable_hsts = true
            [session]
            secure = true
            "#
        }
    };
    toml::from_str(s).expect("valid built-in defaults")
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

fn read_toml(path: &Path) -> Result<Option<toml::Value>> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)?;
    let v: toml::Value = toml::from_str(&raw).map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
    Ok(Some(v))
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
        let mut doc = env_defaults(env);
        let settings_path = std::env::var("CONFIG_PATH").map(PathBuf::from).unwrap_or_else(|_| root.join(DEFAULT_CONFIG_PATH));
        if let Some(v) = read_toml(&settings_path)? {
            merge_toml(&mut doc, v);
        }
        if let Some(v) = read_toml(&root.join("config/environments").join(format!("{}.toml", env.as_str())))? {
            merge_toml(&mut doc, v);
        }
        Self::apply_env_vars(&mut doc);
        let credentials = Credentials::new(root, env).read().unwrap_or_else(|e| {
            log::warn!("could not read credentials: {e}");
            None
        });
        Self::from_toml(root, env, doc, credentials.unwrap_or(toml::Value::Table(Default::default())))
    }

    /// Defaults only, without reading files (useful in tests).
    pub fn defaults(env: Environment) -> Config {
        Self::from_toml(Path::new("."), env, env_defaults(env), toml::Value::Table(Default::default()))
            .expect("built-in defaults are valid")
    }

    /// Configuration for tests rooted at `root` (reads files but never fails on a missing secret).
    pub fn test(root: &Path) -> Result<Config> {
        Self::load_from(root, Environment::Test)
    }

    fn apply_env_vars(doc: &mut toml::Value) {
        let vars: [(&str, &[&str], fn(String) -> toml::Value); 6] = [
            ("DATABASE_URL", &["database", "url"], toml::Value::String),
            ("SECRET_KEY_BASE", &["secret_key_base"], toml::Value::String),
            ("HOST", &["server", "host"], toml::Value::String),
            ("PORT", &["server", "port"], |s| s.parse::<i64>().map(toml::Value::Integer).unwrap_or(toml::Value::String(s))),
            ("WEB_CONCURRENCY", &["server", "workers"], |s| s.parse::<i64>().map(toml::Value::Integer).unwrap_or(toml::Value::String(s))),
            ("NOOLARA_LOG_QUERIES", &["database", "log_queries"], |s| toml::Value::Boolean(s == "1" || s == "true")),
        ];
        for (var, path, conv) in vars {
            if let Ok(v) = std::env::var(var)
                && !v.is_empty()
            {
                set_path(doc, path, conv(v));
            }
        }
    }

    fn from_toml(root: &Path, env: Environment, doc: toml::Value, credentials: toml::Value) -> Result<Config> {
        let file: FileConfig = doc.clone().try_into().map_err(|e: toml::de::Error| Error::Config(e.to_string()))?;
        let app_name = file.app_name.clone().unwrap_or_else(|| {
            std::fs::canonicalize(root)
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "noolara".into())
        });
        let secret_key_base = file
            .secret_key_base
            .clone()
            .or_else(|| credentials.get("secret_key_base").and_then(|v| v.as_str()).map(String::from))
            .unwrap_or_else(|| match env {
                Environment::Test => "test-secret-key-base-0123456789abcdef0123456789abcdef".into(),
                Environment::Development => local_secret(root),
                Environment::Production => String::new(),
            });
        let mut session = file.session.clone();
        if session.key.is_empty() {
            session.key = format!("_{}_session", crate::support::parameterize_with(&app_name, "_"));
        }
        Ok(Config {
            env,
            root: root.to_path_buf(),
            app_name,
            secret_key_base,
            server: file.server,
            database: file.database,
            cors: file.cors,
            security: file.security,
            session,
            i18n: file.i18n,
            mailer: file.mailer,
            jobs: file.jobs,
            cache: file.cache,
            storage: file.storage,
            views: file.views,
            mongodb: file.mongodb,
            raw: doc,
            credentials,
        })
    }

    /// Fail early on settings that are unsafe in production.
    pub fn validate(&self) -> Result<()> {
        if self.env.is_production() && self.secret_key_base.len() < 32 {
            return Err(Error::Config(
                "secret_key_base is missing or too short: set SECRET_KEY_BASE or add it to credentials (`noolara secret` generates one)"
                    .into(),
            ));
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

    /// Resolve a path relative to the application root.
    pub fn path(&self, relative: impl AsRef<Path>) -> PathBuf {
        let r = relative.as_ref();
        if r.is_absolute() { r.to_path_buf() } else { self.root.join(r) }
    }
}

fn lookup<'a>(doc: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    path.split('.').try_fold(doc, |cur, key| cur.get(key))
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
    if std::fs::create_dir_all(root.join("tmp")).is_ok() {
        let _ = std::fs::write(&path, &secret);
    }
    secret
}

/// Encrypted credentials (`config/credentials.toml.enc`), unlocked by `config/master.key`
/// or the `NOOLARA_MASTER_KEY` environment variable.
pub struct Credentials {
    pub content_path: PathBuf,
    pub key_path: PathBuf,
}

impl Credentials {
    pub fn new(root: &Path, _env: Environment) -> Self {
        Credentials { content_path: root.join("config/credentials.toml.enc"), key_path: root.join("config/master.key") }
    }

    fn key(&self) -> Result<Option<String>> {
        if let Ok(k) = std::env::var("NOOLARA_MASTER_KEY") {
            return Ok(Some(k));
        }
        if self.key_path.exists() {
            return Ok(Some(std::fs::read_to_string(&self.key_path)?.trim().to_string()));
        }
        Ok(None)
    }

    /// Decrypt the credentials (None when there is no credentials file).
    pub fn read(&self) -> Result<Option<toml::Value>> {
        let plain = match self.read_plaintext()? {
            Some(p) => p,
            None => return Ok(None),
        };
        Ok(Some(toml::from_str(&plain).map_err(|e| Error::Config(format!("credentials: {e}")))?))
    }

    /// Decrypted TOML text.
    pub fn read_plaintext(&self) -> Result<Option<String>> {
        if !self.content_path.exists() {
            return Ok(None);
        }
        let key = self.key()?.ok_or_else(|| Error::Config("missing config/master.key or NOOLARA_MASTER_KEY".into()))?;
        let enc = MessageEncryptor::from_hex_key(&key)?;
        let data = std::fs::read_to_string(&self.content_path)?;
        let bytes = enc.decrypt_bytes(&data).ok_or_else(|| Error::Config("could not decrypt credentials (wrong master key?)".into()))?;
        Ok(Some(String::from_utf8(bytes).map_err(|e| Error::Config(e.to_string()))?))
    }

    /// Encrypt and write TOML text, creating a master key if needed.
    pub fn write_plaintext(&self, toml_text: &str) -> Result<()> {
        toml::from_str::<toml::Value>(toml_text).map_err(|e| Error::Config(format!("invalid TOML: {e}")))?;
        let key = match self.key()? {
            Some(k) => k,
            None => {
                let k = crate::support::secure_random_hex(32);
                if let Some(dir) = self.key_path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&self.key_path, &k)?;
                k
            }
        };
        let enc = MessageEncryptor::from_hex_key(&key)?;
        if let Some(dir) = self.content_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.content_path, enc.encrypt_bytes(toml_text.as_bytes())?)?;
        Ok(())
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

        let prod = Config::load_from(dir.path(), Environment::Production).unwrap();
        assert_eq!(prod.server.port, 8080);
        assert!(prod.validate().is_err());
    }

    #[test]
    fn credentials_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials::new(dir.path(), Environment::Production);
        creds.write_plaintext("secret_key_base = \"abcdefghijklmnopqrstuvwxyz0123456789\"\n[aws]\nkey = \"k\"\n").unwrap();
        assert!(dir.path().join("config/master.key").exists());
        let c = Config::load_from(dir.path(), Environment::Production).unwrap();
        assert!(c.validate().is_ok());
        assert_eq!(c.credential::<String>("aws.key").as_deref(), Some("k"));
    }
}
