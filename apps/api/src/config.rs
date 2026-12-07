//! Core configuration from Worker vars / secrets.

use worker::Env;
use wireshock_backend::env::PlanOverride;
use wireshock_backend::{Config, Plans, Signups, SyncPolicy};

/// Read a var or secret, treating empty strings as unset.
pub fn env_str(env: &Env, name: &str) -> Option<String> {
    env.secret(name)
        .map(|s| s.to_string())
        .or_else(|_| env.var(name).map(|v| v.to_string()))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn from_env(env: &Env) -> Config {
    let app_origin = env_str(env, "APP_ORIGIN")
        .unwrap_or_else(|| "http://localhost:8787".into())
        .trim_end_matches('/')
        .to_string();
    let host = worker::Url::parse(&app_origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "localhost".into());
    let rp_id = env_str(env, "RP_ID").unwrap_or_else(|| host.clone());
    let dev_mode = matches!(env_str(env, "DEV_MODE").as_deref(), Some("1") | Some("true") | Some("yes"));
    // Hosted edition: anyone can sign up unless configured otherwise.
    let signups = env_str(env, "SIGNUPS")
        .and_then(|s| Signups::parse(&s).ok())
        .unwrap_or(Signups::Open);
    let google_login = match (env_str(env, "GOOGLE_LOGIN_CLIENT_ID"), env_str(env, "GOOGLE_LOGIN_CLIENT_SECRET")) {
        (Some(id), Some(secret)) => Some((id, secret)),
        _ => None,
    };
    // Hosted defaults, overridable per field with JSON vars PLAN_FREE / PLAN_PRO.
    let over = |name: &str| -> PlanOverride {
        env_str(env, name)
            .and_then(|j| match serde_json::from_str(&j) {
                Ok(o) => Some(o),
                Err(e) => {
                    log::error!("ignoring invalid {name}: {e}");
                    None
                }
            })
            .unwrap_or_default()
    };
    let hosted = Plans::hosted();
    let plans = Plans {
        free: over("PLAN_FREE").apply(hosted.free),
        pro: over("PLAN_PRO").apply(hosted.pro),
    };
    Config {
        app_origin,
        open_tracking_enabled: true,
        rp_id,
        android_signing_sha256: env_str(env, "ANDROID_SIGNING_SHA256"),
        android_push: (|| wireshock_backend::android_push::AndroidPush::new(
            &env_str(env, "ANDROID_FCM_SERVICE_ACCOUNT_JSON")?,
            &env_str(env, "ANDROID_FCM_APP_ID")?,
            &env_str(env, "ANDROID_FCM_API_KEY")?,
        ))(),
        dev_mode,
        signups,
        self_hosted: false,
        setup_code: None,
        instance_name: env_str(env, "INSTANCE_NAME"),
        google_login,
        master_key: env_str(env, "MASTER_KEY"),
        vapid_private_key: env_str(env, "VAPID_PRIVATE_KEY"),
        vapid_subject: env_str(env, "VAPID_SUBJECT").unwrap_or_else(|| "mailto:support@wireshock.com".into()),
        ehlo_name: env_str(env, "EHLO_NAME").unwrap_or(host),
        // Cost rule: alarm-driven passes, never hold mail sockets (DO hibernation).
        sync: SyncPolicy::cloudflare(),
        plans,
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}
