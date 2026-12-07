//! Core configuration (built by each adapter) and the bundle of platform
//! services handed to handlers.

use std::rc::Rc;

use serde::Deserialize;
use wireshock_types::{Plan, PlanLimits};

use crate::db::Db;
use crate::platform::{HttpClient, Mailer, Net, Runtime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signups {
    /// Anyone can create an account (hosted edition).
    Open,
    /// New accounts need an admin-issued invite code (the first user is exempt).
    Invite,
    /// No new accounts, except the very first user (who becomes admin).
    Closed,
}

impl Signups {
    pub fn as_str(self) -> &'static str {
        match self {
            Signups::Open => "open",
            Signups::Invite => "invite",
            Signups::Closed => "closed",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Signups::Open),
            "invite" | "invites" | "invite-only" | "invite_only" => Ok(Signups::Invite),
            "closed" | "none" => Ok(Signups::Closed),
            other => Err(format!("signups must be open, invite or closed (got {other:?})")),
        }
    }
}

/// Sync scheduling policy — the main cost/latency difference between platforms.
#[derive(Debug, Clone)]
pub struct SyncPolicy {
    /// Hold an IMAP IDLE connection on every server account's INBOX.
    /// (Never on Cloudflare: an open socket keeps a Durable Object awake.)
    pub idle: bool,
    /// Pass cadence while a client is in the foreground.
    pub foreground_ms: i64,
    /// Cadence with push subscriptions (or always, natively).
    pub push_ms: i64,
    /// Cadence when idle without push subscriptions.
    pub idle_cadence_ms: i64,
    /// Wall-clock budget of one pass.
    pub pass_budget_ms: i64,
    /// Accounts synced concurrently within one tenant pass.
    pub account_concurrency: usize,
    /// Re-issue IDLE (and NOOP) this often; RFC 2177 says < 29 minutes.
    pub idle_refresh_ms: i64,
}

impl SyncPolicy {
    /// Cloudflare: alarm-driven passes, no held sockets (DO hibernation).
    pub fn cloudflare() -> Self {
        Self {
            idle: false,
            foreground_ms: 60_000,
            push_ms: 5 * 60_000,
            idle_cadence_ms: 15 * 60_000,
            pass_budget_ms: 25_000,
            // Workers allow 6 simultaneous open connections per invocation.
            account_concurrency: 4,
            idle_refresh_ms: 25 * 60_000,
        }
    }

    /// Self-hosted: sockets are free, so IDLE on inboxes + 5-minute passes.
    pub fn native() -> Self {
        Self {
            idle: true,
            foreground_ms: 60_000,
            push_ms: 5 * 60_000,
            idle_cadence_ms: 5 * 60_000,
            pass_budget_ms: 60_000,
            account_concurrency: 4,
            idle_refresh_ms: 25 * 60_000,
        }
    }
}

/// Limits per plan (from configuration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plans {
    pub free: PlanLimits,
    pub pro: PlanLimits,
}

const MB: u64 = 1024 * 1024;

impl Plans {
    pub fn limits(&self, plan: Plan) -> PlanLimits {
        match plan {
            Plan::Free => self.free,
            Plan::Pro => self.pro,
        }
    }

    /// Hosted edition defaults.
    pub fn hosted() -> Self {
        Self {
            free: PlanLimits { max_accounts: 10, cache_bytes: 500 * MB, background_sync_secs: 300, max_send_bytes: 25 * MB },
            pro: PlanLimits { max_accounts: 50, cache_bytes: 5 * 1024 * MB, background_sync_secs: 60, max_send_bytes: 35 * MB },
        }
    }

    /// Self-hosted defaults: effectively unlimited (request bodies are still
    /// capped at 40 MB, i.e. ~29 MB of attachments after base64).
    pub fn unlimited() -> Self {
        let l = PlanLimits {
            max_accounts: 1000,
            cache_bytes: 1024 * 1024 * MB,
            background_sync_secs: 300,
            max_send_bytes: 1024 * MB,
        };
        Self { free: l, pro: l }
    }
}

/// Partial limits for overriding a plan from config (`{"max_accounts": 20}`).
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanOverride {
    pub max_accounts: Option<u32>,
    pub cache_bytes: Option<u64>,
    pub background_sync_secs: Option<u32>,
    pub max_send_bytes: Option<u64>,
}

impl PlanOverride {
    pub fn apply(&self, mut l: PlanLimits) -> PlanLimits {
        if let Some(v) = self.max_accounts {
            l.max_accounts = v;
        }
        if let Some(v) = self.cache_bytes {
            l.cache_bytes = v;
        }
        if let Some(v) = self.background_sync_secs {
            l.background_sync_secs = v.max(30);
        }
        if let Some(v) = self.max_send_bytes {
            l.max_send_bytes = v;
        }
        l
    }
}

#[derive(Clone)]
pub struct Config {
    /// e.g. `https://app.wireshock.com` (no trailing slash).
    pub app_origin: String,
    pub open_tracking_enabled: bool,
    /// WebAuthn relying party id, e.g. `wireshock.com`.
    pub rp_id: String,
    /// SHA-256 fingerprint of the trusted Android APK signing certificate.
    pub android_signing_sha256: Option<String>,
    pub android_push: Option<crate::android_push::AndroidPush>,
    /// Development: returns sign-in links/codes in API responses when no
    /// mailer is configured.
    pub dev_mode: bool,
    pub signups: Signups,
    pub self_hosted: bool,
    /// Optional operator secret to claim an empty instance.
    pub setup_code: Option<String>,
    pub instance_name: Option<String>,
    /// WireShock's own Google sign-in client (id, secret).
    pub google_login: Option<(String, String)>,
    /// Credential encryption master key.
    pub master_key: Option<String>,
    /// VAPID private key (base64url) for Web Push.
    pub vapid_private_key: Option<String>,
    pub vapid_subject: String,
    /// EHLO name presented to SMTP servers.
    pub ehlo_name: String,
    pub sync: SyncPolicy,
    /// Per-plan limits.
    pub plans: Plans,
    /// Version string reported by `GET /api/info`.
    pub version: String,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("app_origin", &self.app_origin)
            .field("rp_id", &self.rp_id)
            .field("dev_mode", &self.dev_mode)
            .field("signups", &self.signups)
            .field("sync", &self.sync)
            .finish_non_exhaustive()
    }
}

impl Config {
    pub fn android_signing_digest(&self) -> Option<[u8; 32]> {
        let fingerprint = self.android_signing_sha256.as_deref()?.trim().replace(':', "");
        if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut digest = [0; 32];
        for (i, byte) in digest.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&fingerprint[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(digest)
    }

    pub fn secure_cookies(&self) -> bool {
        self.app_origin.starts_with("https://")
    }

    pub fn gmail_redirect_uri(&self) -> String {
        format!("{}/api/oauth/gmail/callback", self.app_origin)
    }

    pub fn microsoft_redirect_uri(&self) -> String {
        format!("{}/api/oauth/microsoft/callback", self.app_origin)
    }

    pub fn google_login_redirect_uri(&self) -> String {
        format!("{}/api/auth/google/callback", self.app_origin)
    }
}

/// Platform services shared by the router and tenant actors.
#[derive(Clone)]
pub struct Env {
    pub cfg: Rc<Config>,
    pub db: Db,
    pub http: Rc<dyn HttpClient>,
    pub net: Rc<dyn Net>,
    pub rt: Rc<dyn Runtime>,
    pub mailer: Option<Rc<dyn Mailer>>,
}

impl Env {
    pub fn vapid(&self) -> Option<crate::push::Vapid> {
        let key = self.cfg.vapid_private_key.as_deref()?;
        crate::push::Vapid::from_keys(key, &self.cfg.vapid_subject)
    }

    /// Await `fut` for at most `ms` milliseconds.
    pub async fn with_timeout<F: std::future::Future>(&self, ms: i64, fut: F) -> Option<F::Output> {
        crate::util::timeout(&*self.rt, ms, fut).await
    }
}
