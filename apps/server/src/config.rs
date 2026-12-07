//! Configuration: defaults ← optional `wireshock.toml` ← `WIRESHOCK_*` env.
//!
//! Secrets (master key, VAPID keys) live separately in
//! `<data_dir>/secrets.toml` (see [`crate::secrets`]). [`Config::core`]
//! builds the platform-agnostic [`wireshock_backend::Config`].

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use wireshock_types::{Security, ServerConfig};

pub use wireshock_backend::Signups;

/// When to believe `X-Forwarded-For` (client IPs for rate limiting / logs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustProxy {
    /// Only from loopback / private-network peers (a local reverse proxy). Default.
    Private,
    Always,
    Never,
}

#[derive(Clone)]
pub struct SmtpConfig {
    pub server: ServerConfig,
    pub username: Option<String>,
    pub password: Option<String>,
    pub from: String,
}

impl std::fmt::Debug for SmtpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpConfig")
            .field("server", &self.server)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("from", &self.from)
            .finish()
    }
}

#[derive(Clone)]
pub struct GoogleLogin {
    pub client_id: String,
    pub client_secret: String,
}

impl std::fmt::Debug for GoogleLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleLogin").field("client_id", &self.client_id).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// e.g. `https://mail.example.com` (no trailing slash).
    pub public_url: String,
    pub open_tracking_enabled: bool,
    pub bind: SocketAddr,
    pub data_dir: PathBuf,
    /// Serve the PWA from this directory instead of the embedded copy.
    pub web_dir: Option<PathBuf>,
    pub signups: Signups,
    pub instance_name: Option<String>,
    /// WebAuthn relying party id (defaults to the public URL host).
    pub rp_id: String,
    pub dev_mode: bool,
    pub log: String,
    pub log_json: bool,
    pub trust_proxy: TrustProxy,
    pub allow_private_mail: bool,
    pub allow_plaintext_mail: bool,
    /// Max concurrent account sync passes across all users.
    pub sync_concurrency: usize,
    /// Keep IMAP IDLE connections on server-account inboxes.
    pub idle: bool,
    pub smtp: Option<SmtpConfig>,
    pub google_login: Option<GoogleLogin>,
    pub vapid_subject: String,
    /// Per-plan limits (default: effectively unlimited).
    pub plans: wireshock_backend::Plans,
}

/// `wireshock.toml` (every key optional; env vars win).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    public_url: Option<String>,
    open_tracking_enabled: Option<bool>,
    bind: Option<String>,
    port: Option<u16>,
    data_dir: Option<PathBuf>,
    web_dir: Option<PathBuf>,
    signups: Option<String>,
    instance_name: Option<String>,
    rp_id: Option<String>,
    dev: Option<bool>,
    log: Option<String>,
    log_format: Option<String>,
    trust_proxy: Option<String>,
    allow_private_mail: Option<bool>,
    allow_plaintext_mail: Option<bool>,
    sync_concurrency: Option<usize>,
    idle: Option<bool>,
    vapid_subject: Option<String>,
    smtp: Option<FileSmtp>,
    google_login: Option<FileGoogle>,
    plans: Option<FilePlans>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePlans {
    free: Option<wireshock_backend::env::PlanOverride>,
    pro: Option<wireshock_backend::env::PlanOverride>,
}

/// `[plans.<name>]` table overlaid by `WIRESHOCK_PLAN_<NAME>` (JSON object).
fn plan_override(
    file: Option<wireshock_backend::env::PlanOverride>,
    env_name: &str,
) -> Result<wireshock_backend::env::PlanOverride, String> {
    match env(env_name) {
        Some(json) => serde_json::from_str(&json).map_err(|e| format!("WIRESHOCK_{env_name}: {e}")),
        None => Ok(file.unwrap_or_default()),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileSmtp {
    host: Option<String>,
    port: Option<u16>,
    security: Option<String>,
    username: Option<String>,
    password: Option<String>,
    from: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileGoogle {
    client_id: Option<String>,
    client_secret: Option<String>,
}

/// Read `WIRESHOCK_<name>`, treating empty strings as unset.
pub fn env(name: &str) -> Option<String> {
    std::env::var(format!("WIRESHOCK_{name}"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn truthy(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

fn pick(env_name: &str, file: Option<String>) -> Option<String> {
    env(env_name).or(file.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
}

pub fn parse_security(s: &str) -> Result<Security, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "tls" | "ssl" | "implicit" => Ok(Security::Tls),
        "starttls" => Ok(Security::Starttls),
        "none" | "plain" => Ok(Security::None),
        other => Err(format!("smtp security must be tls, starttls or none (got {other:?})")),
    }
}

impl Config {
    /// Load configuration. `config_path` comes from `--config` /
    /// `WIRESHOCK_CONFIG`; otherwise `./wireshock.toml` is used when present.
    pub fn load(config_path: Option<&Path>) -> Result<Self, String> {
        let path = config_path
            .map(Path::to_path_buf)
            .or_else(|| env("CONFIG").map(PathBuf::from))
            .or_else(|| Some(PathBuf::from("wireshock.toml")).filter(|p| p.exists()));
        let file: FileConfig = match &path {
            Some(p) => {
                let text = std::fs::read_to_string(p).map_err(|e| format!("reading {}: {e}", p.display()))?;
                toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", p.display()))?
            }
            None => FileConfig::default(),
        };
        Self::from_parts(file)
    }

    fn from_parts(f: FileConfig) -> Result<Self, String> {
        let port: u16 = match env("PORT") {
            Some(p) => p.parse().map_err(|_| format!("WIRESHOCK_PORT is not a port: {p}"))?,
            None => f.port.unwrap_or(8080),
        };
        let bind_host = pick("BIND", f.bind).unwrap_or_else(|| "0.0.0.0".into());
        let bind: SocketAddr = match bind_host.parse::<SocketAddr>() {
            Ok(a) => a,
            Err(_) => format!("{}:{port}", bind_host.trim_matches(['[', ']']))
                .parse()
                .or_else(|_| format!("[{bind_host}]:{port}").parse())
                .map_err(|_| format!("invalid bind address {bind_host:?}"))?,
        };
        let public_url = pick("PUBLIC_URL", f.public_url)
            .unwrap_or_else(|| format!("http://localhost:{}", bind.port()))
            .trim_end_matches('/')
            .to_string();
        let parsed = url::Url::parse(&public_url).map_err(|e| format!("public_url {public_url:?}: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(format!("public_url must be an http(s) URL, got {public_url:?}"));
        }
        if parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some()
            || !parsed.username().is_empty() || parsed.password().is_some()
        {
            return Err("public_url must be an origin with no credentials, path, query, or fragment".into());
        }
        let public_url = parsed.origin().ascii_serialization();
        let host = parsed.host_str().unwrap_or("localhost").to_string();
        let rp_id = pick("RP_ID", f.rp_id).unwrap_or_else(|| host.clone());
        let data_dir = env("DATA_DIR").map(PathBuf::from).or(f.data_dir).unwrap_or_else(|| PathBuf::from("data"));
        let web_dir = env("WEB_DIR").map(PathBuf::from).or(f.web_dir);
        let signups = Signups::parse(&pick("SIGNUPS", f.signups).unwrap_or_else(|| "invite".into()))?;
        let dev_mode = env("DEV").map(|v| truthy(&v)).or(f.dev).unwrap_or(false);
        let log_format = pick("LOG_FORMAT", f.log_format).unwrap_or_else(|| "text".into());
        let trust_proxy = match pick("TRUST_PROXY", f.trust_proxy).as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("auto") | Some("private") => TrustProxy::Private,
            Some("always") | Some("true") | Some("1") => TrustProxy::Always,
            None | Some("never") | Some("false") | Some("0") => TrustProxy::Never,
            Some(o) => return Err(format!("trust_proxy must be private, always or never (got {o:?})")),
        };
        let sync_concurrency = match env("SYNC_CONCURRENCY") {
            Some(v) => v.parse().map_err(|_| format!("WIRESHOCK_SYNC_CONCURRENCY: {v}"))?,
            None => f.sync_concurrency.unwrap_or(8),
        }
        .clamp(1, 256);
        let idle = env("IDLE").map(|v| truthy(&v)).or(f.idle).unwrap_or(true);

        let fs = f.smtp.unwrap_or_default();
        let smtp = match pick("SMTP_HOST", fs.host) {
            Some(host) => {
                let port: u16 = match env("SMTP_PORT") {
                    Some(p) => p.parse().map_err(|_| format!("WIRESHOCK_SMTP_PORT: {p}"))?,
                    None => fs.port.unwrap_or(587),
                };
                let security = match pick("SMTP_SECURITY", fs.security) {
                    Some(s) => parse_security(&s)?,
                    None if port == 465 => Security::Tls,
                    None => Security::Starttls,
                };
                let from = pick("SMTP_FROM", fs.from).unwrap_or_else(|| format!("WireShock <noreply@{host}>"));
                Some(SmtpConfig {
                    server: ServerConfig { host, port, security },
                    username: pick("SMTP_USERNAME", fs.username),
                    password: pick("SMTP_PASSWORD", fs.password),
                    from,
                })
            }
            None => None,
        };
        let fg = f.google_login.unwrap_or_default();
        let google_login = match (pick("GOOGLE_CLIENT_ID", fg.client_id), pick("GOOGLE_CLIENT_SECRET", fg.client_secret)) {
            (Some(client_id), Some(client_secret)) => Some(GoogleLogin { client_id, client_secret }),
            (None, None) => None,
            _ => return Err("google login needs both client_id and client_secret".into()),
        };
        let fp = f.plans.unwrap_or_default();
        let base = wireshock_backend::Plans::unlimited();
        let plans = wireshock_backend::Plans {
            free: plan_override(fp.free, "PLAN_FREE")?.apply(base.free),
            pro: plan_override(fp.pro, "PLAN_PRO")?.apply(base.pro),
        };
        let vapid_subject = pick("VAPID_SUBJECT", f.vapid_subject).unwrap_or_else(|| {
            if parsed.scheme() == "https" {
                public_url.clone()
            } else {
                "mailto:admin@localhost".into()
            }
        });
        Ok(Self {
            public_url,
            open_tracking_enabled: env("OPEN_TRACKING_ENABLED").map(|v| truthy(&v)).or(f.open_tracking_enabled).unwrap_or(false),
            bind,
            data_dir,
            web_dir,
            signups,
            instance_name: pick("INSTANCE_NAME", f.instance_name),
            rp_id,
            dev_mode,
            log: pick("LOG", f.log).unwrap_or_else(|| "info".into()),
            log_json: log_format.eq_ignore_ascii_case("json"),
            trust_proxy,
            allow_private_mail: env("ALLOW_PRIVATE_MAIL").map(|v| truthy(&v)).or(f.allow_private_mail).unwrap_or(false),
            allow_plaintext_mail: env("ALLOW_PLAINTEXT_MAIL").map(|v| truthy(&v)).or(f.allow_plaintext_mail).unwrap_or(false),
            sync_concurrency,
            idle,
            smtp,
            google_login,
            vapid_subject,
            plans,
        })
    }

    pub fn secure_cookies(&self) -> bool {
        self.public_url.starts_with("https://")
    }

    /// The core configuration (secrets merged in).
    pub fn core(&self, secrets: &crate::secrets::Secrets) -> wireshock_backend::Config {
        let mut sync = wireshock_backend::SyncPolicy::native();
        sync.idle = self.idle;
        wireshock_backend::Config {
            app_origin: self.public_url.clone(),
            open_tracking_enabled: self.open_tracking_enabled,
            rp_id: self.rp_id.clone(),
            android_signing_sha256: env("ANDROID_SIGNING_SHA256"),
            android_push: (|| wireshock_backend::android_push::AndroidPush::new(
                &env("ANDROID_FCM_SERVICE_ACCOUNT_JSON")?,
                &env("ANDROID_FCM_APP_ID")?,
                &env("ANDROID_FCM_API_KEY")?,
            ))(),
            dev_mode: self.dev_mode,
            signups: self.signups,
            self_hosted: true,
            setup_code: env("SETUP_CODE"),
            instance_name: self.instance_name.clone(),
            google_login: self
                .google_login
                .as_ref()
                .map(|g| (g.client_id.clone(), g.client_secret.clone())),
            master_key: Some(secrets.master_key.clone()),
            vapid_private_key: Some(secrets.vapid_private_key.clone()),
            vapid_subject: self.vapid_subject.clone(),
            ehlo_name: self.host(),
            sync,
            plans: self.plans,
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    pub fn host(&self) -> String {
        url::Url::parse(&self.public_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "localhost".into())
    }

    pub fn tenants_dir(&self) -> PathBuf {
        self.data_dir.join("tenants")
    }

    pub fn global_db_path(&self) -> PathBuf {
        self.data_dir.join("global.db")
    }

    pub fn secrets_path(&self) -> PathBuf {
        self.data_dir.join("secrets.toml")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_config_parses() {
        let f: FileConfig = toml::from_str(
            r#"
            public_url = "https://MAIL.example.com:443/"
            port = 9000
            signups = "open"
            [plans.free]
            max_accounts = 3
            [smtp]
            host = "smtp.example.com"
            port = 465
            from = "Mail <noreply@example.com>"
            "#,
        )
        .unwrap();
        let c = Config::from_parts(f).unwrap();
        assert_eq!(c.public_url, "https://mail.example.com");
        assert_eq!(c.rp_id, "mail.example.com");
        assert_eq!(c.signups, Signups::Open);
        assert!(c.secure_cookies());
        let smtp = c.smtp.clone().unwrap();
        assert_eq!(smtp.server.security, Security::Tls);
        assert_eq!(c.host(), "mail.example.com");
        assert_eq!(c.plans.free.max_accounts, 3);
        assert_eq!(c.plans.pro.max_accounts, 1000);
        assert!(toml::from_str::<FileConfig>("nope = 1").is_err());
    }

    #[test]
    fn rejects_non_origin_public_urls() {
        for url in [
            "https://x.example/mail",
            "https://x.example/?key=value",
            "https://x.example/#fragment",
            "https://user:password@x.example/",
        ] {
            let f = FileConfig { public_url: Some(url.into()), ..Default::default() };
            assert!(Config::from_parts(f).is_err(), "accepted {url}");
        }
    }
}
