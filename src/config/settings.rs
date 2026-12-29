//! The sections of `config/settings.toml`, with their defaults.

use crate::cable::Adapter as CableAdapter;
use crate::http::SameSite;
use crate::jobs::Adapter;
use crate::mailbox::Ingress;
use crate::mailer::DeliveryMethod;
use crate::record::Encryption;
use crate::record::db::redact_url;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

/// `[server]`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    /// Threads that accept requests.
    pub workers: usize,
    /// Proxies in front of the app, whose `X-Forwarded-*` headers are believed: addresses,
    /// networks such as `203.0.113.0/24`, or `private` for all private networks (the default).
    pub trusted_proxies: Vec<String>,
    /// Tell browsers how much time the parts of an answer took, for their developer tools
    /// (`config.server_timing`). On in development.
    pub timing: bool,
    /// Serve the files in `public/` (`config.public_file_server.enabled`).
    pub static_files: bool,
    /// For how many seconds browsers may keep them without asking for a new version.
    pub static_max_age: u64,
    /// Compress responses for the clients that accept it.
    pub compress: bool,
    /// For how many seconds requests may go on when the server is asked to stop.
    pub shutdown_timeout: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            host: "127.0.0.1".into(),
            port: 3000,
            workers: std::thread::available_parallelism().map_or(1, |n| n.get()),
            trusted_proxies: vec!["private".into()],
            timing: false,
            static_files: true,
            static_max_age: 0,
            compress: false,
            shutdown_timeout: 20,
        }
    }
}

/// `[database]`, and `[databases.<name>]` for [others](crate::record::db#several-databases).
#[derive(Clone, Serialize, Deserialize)]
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
    /// What every statement says in a comment about where it comes from, for the lists of slow or
    /// current ones that databases have: `["application", "controller", "action", "job"]`.
    ///
    /// Apart from the name of the application, this is what is known about the current request or
    /// job. [`monitoring::set_context`](crate::monitoring::set_context) can add more. It shouldn't be
    /// different for each request, though: the database would have to plan every statement anew.
    pub query_tags: Vec<String>,
    /// Copies of the database that answer questions, see [replicas](crate::record::db#replicas).
    pub replicas: Vec<String>,
    /// For so many seconds after a change, the same browser doesn't ask them.
    pub replica_delay: f64,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        DatabaseConfig {
            url: String::new(),
            pool: 5,
            checkout_timeout: 5,
            idle_timeout: 300,
            log_queries: false,
            query_tags: Vec::new(),
            replicas: Vec::new(),
            replica_delay: 2.0,
        }
    }
}

impl std::fmt::Debug for DatabaseConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let replicas: Vec<String> = self.replicas.iter().map(|url| redact_url(url)).collect();
        f.debug_struct("DatabaseConfig")
            .field("url", &redact_url(&self.url))
            .field("pool", &self.pool)
            .field("replicas", &replicas)
            .finish_non_exhaustive()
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

/// `[encryption]`, for [encrypted attributes](crate::record::encryption).
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EncryptionConfig {
    /// A secret, for the credentials. `db:encryption:init` makes one up.
    pub key: String,
    /// Keys that were used before.
    pub previous_keys: Vec<String>,
    /// Read and find values that aren't encrypted, too.
    pub support_unencrypted_data: bool,
}

impl EncryptionConfig {
    /// The keys, if there are any.
    pub fn keys(&self) -> crate::Result<Option<Encryption>> {
        if self.key.is_empty() {
            return Ok(None);
        }
        let mut encryption = Encryption::new(&self.key)?.support_unencrypted_data(self.support_unencrypted_data);
        for key in &self.previous_keys {
            encryption = encryption.with_previous_key(key)?;
        }
        Ok(Some(encryption))
    }
}

impl std::fmt::Debug for EncryptionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncryptionConfig").field("support_unencrypted_data", &self.support_unencrypted_data).finish_non_exhaustive()
    }
}

/// `[cors]`: which other sites may use the app from the browsers of their visitors.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CorsConfig {
    /// The origins, separated by commas: `https://app.example.com, https://*.example.org`. None
    /// when empty, and all for `*`.
    pub allow_origin: String,
    pub allowed_methods: Vec<String>,
    /// Request headers. Whatever is asked for when empty.
    pub allowed_headers: Vec<String>,
    /// Response headers that scripts may read, besides the simple ones.
    pub expose_headers: Vec<String>,
    /// Whether requests come with cookies. Not possible for `*`.
    pub allow_credentials: bool,
    /// Only below these paths: `["/api/"]`. Everywhere when empty.
    pub paths: Vec<String>,
    /// For how many seconds browsers remember the permission.
    pub max_age: usize,
}

impl Default for CorsConfig {
    fn default() -> Self {
        CorsConfig {
            allow_origin: String::new(),
            allowed_methods: strings(&["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"]),
            allowed_headers: Vec::new(),
            expose_headers: Vec::new(),
            allow_credentials: false,
            paths: Vec::new(),
            max_age: 3600,
        }
    }
}

/// `[security]`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    pub max_payload_bytes: usize,
    /// The hosts that the app answers for (`config.hosts`): `example.com`, `.example.com` with its
    /// subdomains, or addresses such as `10.0.0.0/8`. Empty = all.
    pub allowed_hosts: Vec<String>,
    /// Show detailed error pages (on in development).
    pub expose_detailed_errors: bool,
    /// Tell browsers to use only HTTPS from now on.
    pub enable_hsts: bool,
    /// Redirect plain HTTP requests to HTTPS (`config.force_ssl`).
    pub force_ssl: bool,
    /// Paths for load balancers and monitoring. They answer for any host and without HTTPS, and
    /// aren't logged.
    pub probe_paths: Vec<String>,
    /// `protect_from_forgery` for non-GET requests.
    pub csrf_protection: bool,
    /// Other sites whose forms and WebSockets may use this app: `https://www.example.com`.
    pub trusted_origins: Vec<String>,
    /// Parameters masked in logs (`config.filter_parameters`).
    pub filter_parameters: Vec<String>,
    /// Optional `Content-Security-Policy` header value. `{nonce}` stands for a new value on every
    /// page, which templates get from `csp_nonce()`: `"script-src 'self' 'nonce-{nonce}'"`.
    pub content_security_policy: Option<String>,
    /// Only report what the policy would forbid.
    pub content_security_policy_report_only: bool,
    /// Headers for all responses that don't have them (`config.action_dispatch.default_headers`).
    /// They add to the usual ones; an empty value takes one of those away. What pages may use, for
    /// example, is up to `permissions-policy = "camera=(), geolocation=(self)"`
    /// (`config.permissions_policy`), and an action that needs more says so with
    /// `c.add_header("permissions-policy", "camera=(self)")`.
    pub headers: BTreeMap<String, String>,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        SecurityConfig {
            max_payload_bytes: 10 * 1024 * 1024,
            allowed_hosts: Vec::new(),
            expose_detailed_errors: false,
            enable_hsts: false,
            force_ssl: false,
            probe_paths: strings(&["/up"]),
            csrf_protection: true,
            trusted_origins: Vec::new(),
            filter_parameters: strings(&["passw", "secret", "token", "_key", "crypt", "salt", "certificate", "otp", "ssn", "cvv", "cvc"]),
            content_security_policy: None,
            content_security_policy_report_only: false,
            headers: BTreeMap::new(),
        }
    }
}

/// Where sessions are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStore {
    /// In an encrypted cookie. It has room for 4 KB.
    #[default]
    Cookie,
    /// In the [cache](crate::cache), or in the memory if that keeps nothing.
    Cache,
    /// In the table `noolara_sessions`.
    Database,
}

/// `[session]`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionConfig {
    /// `cookie`, `cache` or `database`. With the last two, browsers only have a key to the session.
    /// There is room for more in it, and when it ends with `reset_session`, copies of the cookie
    /// are worthless too.
    pub store: SessionStore,
    /// Cookie name; defaults to `_<app>_session`.
    pub key: String,
    /// For how many seconds a session is kept after it was last used (`None` = until the browser
    /// is closed).
    pub max_age: Option<i64>,
    /// Only over HTTPS.
    pub secure: bool,
    /// Share the session with subdomains: `example.com`.
    pub domain: Option<String>,
    pub same_site: SameSite,
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig {
            store: SessionStore::Cookie,
            key: String::new(),
            max_age: None,
            secure: false,
            domain: None,
            same_site: SameSite::Lax,
        }
    }
}

/// `[i18n]`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct I18nConfig {
    pub default_locale: String,
    pub available_locales: Vec<String>,
}

impl Default for I18nConfig {
    fn default() -> Self {
        I18nConfig { default_locale: "en".into(), available_locales: strings(&["en", "tr"]) }
    }
}

/// How mails are kept secret on their way to the server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SmtpSecurity {
    /// The connection is encrypted after a greeting, usually on port 587.
    #[default]
    Starttls,
    /// It is from the start, usually on port 465.
    Tls,
    /// It isn't, for servers on the same machine.
    None,
}

/// `[mailer.smtp]`
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    /// `starttls`, `tls` or `none`.
    pub security: SmtpSecurity,
    /// The name with which the app introduces itself to the server. That of the machine if there
    /// is none.
    pub domain: Option<String>,
    /// For how many seconds to wait for the server.
    pub timeout: u64,
}

impl std::fmt::Debug for SmtpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let SmtpConfig { host, port, username, security, .. } = self;
        f.debug_struct("SmtpConfig")
            .field("host", host)
            .field("port", port)
            .field("username", username)
            .field("security", security)
            .finish_non_exhaustive()
    }
}

impl Default for SmtpConfig {
    fn default() -> Self {
        SmtpConfig {
            host: String::new(),
            port: 587,
            username: None,
            password: None,
            security: SmtpSecurity::Starttls,
            domain: None,
            timeout: 30,
        }
    }
}

/// `[mailer]`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MailerConfig {
    /// `log`, `test`, `file`, `smtp` or `custom`.
    pub delivery_method: DeliveryMethod,
    /// The sender of mails that don't name one.
    pub default_from: String,
    /// Directory for the `file` delivery method.
    pub file_location: String,
    /// Where links in mails lead: `https://example.com`. This computer, if it's empty.
    pub default_url_host: String,
    /// Whether `/noolara/mailers` shows previews of mails. In development it does by default.
    pub previews: bool,
    pub smtp: SmtpConfig,
}

impl Default for MailerConfig {
    fn default() -> Self {
        MailerConfig {
            delivery_method: DeliveryMethod::Log,
            default_from: "from@example.com".into(),
            file_location: "tmp/mails".into(),
            default_url_host: String::new(),
            previews: false,
            smtp: SmtpConfig::default(),
        }
    }
}

/// `[mailbox]`, see [incoming mails](crate::mailbox).
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MailboxConfig {
    /// Who sends mails to the app: `relay`, `postmark`, `sendgrid`, `mailgun` or `mandrill`.
    pub ingress: Option<Ingress>,
    /// The password that they know, or the key with which they sign what they send. It belongs into
    /// the [credentials](crate::config::Credentials).
    pub secret: String,
    /// For how many days mails are kept after a mailbox has processed them
    /// (`config.action_mailbox.incinerate_after`).
    pub keep_days: u32,
    /// The [service](StorageConfig::services) that they are kept in, `storage.service` if it's
    /// empty.
    pub service: String,
    /// How large a mail may be. `security.max_payload_bytes` is for other requests.
    pub max_megabytes: usize,
    /// Whether `/noolara/mailbox` shows the mails to everybody, and lets them write some. In
    /// development it does by default.
    pub pages: bool,
}

impl Default for MailboxConfig {
    fn default() -> Self {
        MailboxConfig { ingress: None, secret: String::new(), keep_days: 30, service: String::new(), max_megabytes: 50, pages: false }
    }
}

/// Without the secret, because what is printed ends up in a log.
impl std::fmt::Debug for MailboxConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let MailboxConfig { ingress, keep_days, service, max_megabytes, pages, secret: _ } = self;
        f.debug_struct("MailboxConfig")
            .field("ingress", ingress)
            .field("keep_days", keep_days)
            .field("service", service)
            .field("max_megabytes", max_megabytes)
            .field("pages", pages)
            .finish_non_exhaustive()
    }
}

/// `[jobs]`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct JobsConfig {
    /// `async` (in the memory of the process), `database` (for all processes, and still there
    /// after a restart), `inline` (do them at once) or `test` (only remember them).
    pub adapter: Adapter,
    /// How many jobs run at the same time in one process.
    pub workers: usize,
    /// The queues that this process looks after, the most important first: `["urgent", "mail*",
    /// "*"]`. All when empty.
    pub queues: Vec<String>,
    /// Whether the web server does jobs of the `database` adapter as well. If not, run
    /// `cargo run -- jobs:work` next to it.
    pub in_server: bool,
    /// How often to look for jobs that other processes have enqueued.
    pub poll_interval_ms: u64,
    /// For how many seconds running jobs may go on when the process has to stop. After that they
    /// are left to others.
    pub shutdown_timeout: u64,
    /// For how many hours finished jobs are kept in the database. Not at all for 0.
    pub keep_finished_hours: u32,
    /// Another one of the [databases](crate::record::db#several-databases) for the jobs. They are
    /// then written when the transaction that they were enqueued in is over.
    pub database: Option<String>,
}

impl Default for JobsConfig {
    fn default() -> Self {
        JobsConfig {
            adapter: Adapter::Async,
            workers: 3,
            queues: Vec::new(),
            in_server: true,
            poll_interval_ms: 1000,
            shutdown_timeout: 5,
            keep_finished_hours: 24,
            database: None,
        }
    }
}

/// `[cable]`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CableConfig {
    /// `async` (only reaches the pages that are connected to this process), `database` (those of
    /// all processes) or `test` (like `async`, and remember what was sent).
    pub adapter: CableAdapter,
    /// Where browsers open WebSockets. Nowhere when empty.
    pub path: String,
    /// How often to look for messages of other processes.
    pub poll_interval_ms: u64,
    /// Another one of the [databases](crate::record::db#several-databases) for the messages.
    pub database: Option<String>,
}

impl Default for CableConfig {
    fn default() -> Self {
        CableConfig { adapter: CableAdapter::Async, path: "/cable".into(), poll_interval_ms: 100, database: None }
    }
}

/// `[cache]`, see [stores](crate::cache#stores).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheConfig {
    /// `memory`, `file`, `database`, `null`, or one from
    /// [`Application::cache_store`](crate::app::Application::cache_store).
    pub store: String,
    /// The directory for `file`.
    pub path: String,
    /// When the oldest entries have to go. Without a number it's 64 for `memory`, 256 for
    /// `database`, and 1024 for `file`.
    pub max_megabytes: Option<u64>,
    /// Another one of the [databases](crate::record::db#several-databases) for the entries.
    pub database: Option<String>,
}

impl Default for CacheConfig {
    fn default() -> Self {
        CacheConfig { store: "memory".into(), path: "tmp/cache".into(), max_megabytes: None, database: None }
    }
}

/// `[storage]`, see [services](crate::storage#services).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// The service that new files go to: `local` or one of `services`.
    pub service: String,
    /// The directory of the service `local`.
    pub root: String,
    /// How browsers get files that are in a service with URLs of its own, such as S3.
    pub serve: Serve,
    /// For how many seconds such URLs are valid, and those for sending a file.
    pub urls_expire_in: u32,
    /// How large files may be that browsers send before the form (`direct_upload=true`). For those
    /// in a form it's `security.max_payload_bytes`.
    pub max_direct_upload_bytes: u64,
    /// What the URLs of files begin with if there is a CDN: `https://cdn.example.com`.
    pub host: String,
    /// Of images with more pixels than this, in millions, no variants are made: each one takes 3
    /// or 4 bytes of memory.
    pub max_megapixels: u32,
    /// How many variants and previews are made at the same time, 0: half as many as there are CPUs.
    pub image_threads: usize,
    pub paths: StoragePaths,
    /// `[storage.services.<name>]`
    pub services: BTreeMap<String, ServiceConfig>,
}

impl Default for StorageConfig {
    fn default() -> Self {
        StorageConfig {
            service: "local".into(),
            root: "storage".into(),
            serve: Serve::Redirect,
            urls_expire_in: 300,
            max_direct_upload_bytes: 1 << 30,
            host: String::new(),
            max_megapixels: 64,
            image_threads: 0,
            paths: StoragePaths::default(),
            services: BTreeMap::new(),
        }
    }
}

/// `[storage.paths]`: the programs that [look into files](crate::storage#pdfs-and-videos), by their
/// names, or by their places if a shell wouldn't find them. One without a path isn't used.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StoragePaths {
    /// Shows PDFs. It belongs to Poppler.
    pub pdftoppm: String,
    /// Shows PDFs if there is no `pdftoppm`. It belongs to MuPDF.
    pub mutool: String,
    /// Shows videos.
    pub ffmpeg: String,
    /// Tells how large and how long videos and sounds are. It belongs to FFmpeg.
    pub ffprobe: String,
}

impl StoragePaths {
    /// None of them is used, whatever is installed.
    pub fn none() -> Self {
        let [pdftoppm, mutool, ffmpeg, ffprobe] = [const { String::new() }; 4];
        StoragePaths { pdftoppm, mutool, ffmpeg, ffprobe }
    }
}

impl Default for StoragePaths {
    fn default() -> Self {
        let [pdftoppm, mutool, ffmpeg, ffprobe] = ["pdftoppm", "mutool", "ffmpeg", "ffprobe"].map(String::from);
        StoragePaths { pdftoppm, mutool, ffmpeg, ffprobe }
    }
}

/// `storage.serve`
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Serve {
    /// The app sends browsers to the service.
    Redirect,
    /// The app gets files from the service and passes them on. They may be kept by a CDN then.
    Proxy,
}

/// `[storage.services.<name>]`: a `type`, and the settings that belong to it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum ServiceConfig {
    /// A directory.
    Disk {
        root: String,
    },
    /// The memory of the process, for tests.
    Memory,
    S3(S3Config),
    /// Uses the service `primary` and keeps copies of all files in others.
    Mirror {
        primary: String,
        #[serde(deserialize_with = "lenient_list")]
        mirrors: Vec<String>,
    },
}

/// `type = "s3"`: a bucket in Amazon S3, or in another place that works the same way.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct S3Config {
    pub bucket: String,
    /// `eu-central-1`. If there is none it's that of `AWS_REGION`.
    pub region: Option<String>,
    /// Keys belong into the credentials. If there are none, they are looked for where Amazon's own
    /// programs do it: `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, `~/.aws/credentials`, and the
    /// role of a machine or a container.
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    pub session_token: Option<String>,
    /// Another place than Amazon: `https://<account>.r2.cloudflarestorage.com`,
    /// `http://localhost:9000`.
    pub endpoint: Option<String>,
    /// Whether the name of the bucket is in the path of URLs, and not in front of the host. Without
    /// this it's in the path for an `endpoint`.
    #[serde(deserialize_with = "lenient_option")]
    pub force_path_style: Option<bool>,
    /// Everybody may read the bucket, so URLs of files are short and work forever.
    #[serde(deserialize_with = "lenient_bool")]
    pub public: bool,
    /// What such URLs begin with if the bucket has a domain of its own, or a CDN.
    pub public_url: Option<String>,
    /// What to send along with each file, such as `x-amz-storage-class` or `cache-control`.
    pub headers: BTreeMap<String, String>,
}

impl std::fmt::Debug for S3Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let S3Config { bucket, region, access_key_id, endpoint, .. } = self;
        f.debug_struct("S3Config")
            .field("bucket", bucket)
            .field("region", region)
            .field("access_key_id", access_key_id)
            .field("endpoint", endpoint)
            .finish_non_exhaustive()
    }
}

/// `true`, or text as in environment variables: `true`, `1`.
fn lenient_bool<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Flag {
        Bool(bool),
        Text(String),
    }
    match Flag::deserialize(deserializer)? {
        Flag::Bool(value) => Ok(value),
        Flag::Text(text) => match text.as_str() {
            "true" | "1" => Ok(true),
            "false" | "0" | "" => Ok(false),
            _ => Err(serde::de::Error::custom(format!("expected true or false, not {text:?}"))),
        },
    }
}

fn lenient_option<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
    lenient_bool(deserializer).map(Some)
}

/// A list, or text as in environment variables: `a, b`.
fn lenient_list<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum List {
        Items(Vec<String>),
        Text(String),
    }
    Ok(match List::deserialize(deserializer)? {
        List::Items(items) => items,
        List::Text(text) => text.split(',').map(|item| item.trim().to_string()).filter(|item| !item.is_empty()).collect(),
    })
}

/// `[views]`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewsConfig {
    /// Re-read templates on every render (development).
    pub reload: bool,
    pub path: String,
    /// The layout of controllers that don't choose one. None when empty.
    pub default_layout: String,
    /// Put form fields that have errors into `<div class="field_with_errors">`.
    pub field_with_errors: bool,
    /// Whether `{% if post.comments %}` is an error if the comments aren't loaded. Otherwise it's
    /// as if there were none, and the log has a warning. On in development and in tests.
    pub strict_loading: bool,
}

impl Default for ViewsConfig {
    fn default() -> Self {
        ViewsConfig {
            reload: false,
            path: "app/views".into(),
            default_layout: "application".into(),
            field_with_errors: true,
            strict_loading: false,
        }
    }
}

/// `[assets]`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AssetsConfig {
    /// Where browsers load assets from, if not from the app: `https://cdn.example.com`.
    pub host: String,
    /// The directories that are searched for `/assets/...`.
    pub paths: Vec<String>,
}

impl Default for AssetsConfig {
    fn default() -> Self {
        let paths = ["builds", "stylesheets", "javascripts", "images", "fonts"].map(|dir| format!("app/assets/{dir}"));
        let others = strings(&["app/assets", "app/javascript", "vendor/assets", "vendor/javascript"]);
        AssetsConfig { host: String::new(), paths: paths.into_iter().chain(others).collect() }
    }
}

/// `[log]`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LogConfig {
    /// `error`, `warn`, `info`, `debug` or `trace`, unless `RUST_LOG` is set.
    pub level: String,
    /// Put the id of the request in front of each line (`config.log_tags = [:request_id]`).
    pub request_id: bool,
}

impl Default for LogConfig {
    fn default() -> Self {
        LogConfig { level: "info".into(), request_id: false }
    }
}

/// `[mongodb]`
#[derive(Clone, Serialize, Deserialize)]
pub struct MongoConfig {
    pub uri: String,
    pub db: String,
}

impl std::fmt::Debug for MongoConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MongoConfig").field("uri", &redact_url(&self.uri)).field("db", &self.db).finish()
    }
}
