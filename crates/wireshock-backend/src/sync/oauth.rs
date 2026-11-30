//! OAuth access tokens for bring-your-own-client accounts (Gmail and
//! Microsoft): cached in memory and, encrypted, in `account_sync`; refreshed
//! at the provider's token endpoint when expiring. Microsoft rotates refresh
//! tokens, so a returned `refresh_token` replaces the stored one.

use wireshock_mail::oauth::{
    google_refresh_body, microsoft_refresh_body, microsoft_token_url, GOOGLE_TOKEN_URL, MICROSOFT_MAIL_SCOPES,
};
use wireshock_types::AccountCredentials;

use super::SyncError;
use crate::auth::google::token_request;
use crate::tenant::TenantCtx;
use crate::util::now_ms;

const EARLY_REFRESH_MS: i64 = 120_000;

fn token_aad(account_id: &str) -> String {
    format!("{account_id}:access_token")
}

pub fn invalidate(ctx: &TenantCtx, account_id: &str) {
    ctx.forget_token(account_id);
    if let Ok(mut st) = ctx.store.sync_state(account_id) {
        st.token = None;
        st.token_expires_at = 0;
        let _ = ctx.store.save_sync_state(&st);
    }
}

/// A valid access token for an OAuth account (refreshing when needed).
pub async fn access_token(ctx: &TenantCtx, account_id: &str, creds: &AccountCredentials) -> Result<String, SyncError> {
    let now = now_ms();
    if let Some((tok, exp)) = ctx.cached_token(account_id) {
        if exp > now + EARLY_REFRESH_MS {
            return Ok(tok);
        }
    }
    let cipher = ctx.cipher()?;
    let mut st = ctx.store.sync_state(account_id)?;
    if st.token_expires_at > now + EARLY_REFRESH_MS {
        if let Some(tok) = st
            .token
            .as_deref()
            .and_then(|b| cipher.decrypt(b, &token_aad(account_id)).ok())
            .and_then(|p| String::from_utf8(p).ok())
        {
            ctx.cache_token(account_id, &tok, st.token_expires_at);
            return Ok(tok);
        }
    }

    let (provider, url, body) = match creds {
        AccountCredentials::GmailOauth { client_id, client_secret, refresh_token } => {
            let rt = refresh_token
                .as_deref()
                .ok_or_else(|| SyncError::NotReady("Google authorization pending".into()))?;
            ("Google", GOOGLE_TOKEN_URL.to_string(), google_refresh_body(client_id, client_secret, rt))
        }
        AccountCredentials::MicrosoftOauth { client_id, tenant, client_secret, refresh_token } => {
            let rt = refresh_token
                .as_deref()
                .ok_or_else(|| SyncError::NotReady("Microsoft authorization pending".into()))?;
            (
                "Microsoft",
                microsoft_token_url(tenant.trim()),
                microsoft_refresh_body(client_id, client_secret.as_deref(), rt, MICROSOFT_MAIL_SCOPES),
            )
        }
        AccountCredentials::Password { .. } => {
            return Err(SyncError::Internal("password account has no access token".into()))
        }
    };
    let tr = match token_request(&*ctx.env.http, &url, body).await {
        Ok(t) => t,
        Err(e) if e.is_auth() => {
            return Err(SyncError::Auth(format!(
                "{provider} access expired or was revoked ({}). Reconnect the account.",
                e.message
            )))
        }
        Err(e) => return Err(SyncError::Net(format!("{provider} token refresh failed: {e}"))),
    };
    let expires_at = now + tr.expires_in.unwrap_or(3600) * 1000;
    ctx.cache_token(account_id, &tr.access_token, expires_at);
    st.token = Some(cipher.encrypt(tr.access_token.as_bytes(), &token_aad(account_id)));
    st.token_expires_at = expires_at;
    let _ = ctx.store.save_sync_state(&st);

    // Persist a rotated refresh token (Microsoft does this on every refresh).
    if let (Some(new_rt), AccountCredentials::MicrosoftOauth { client_id, tenant, client_secret, refresh_token }) =
        (tr.refresh_token.as_deref(), creds)
    {
        if refresh_token.as_deref() != Some(new_rt) {
            let updated = AccountCredentials::MicrosoftOauth {
                client_id: client_id.clone(),
                tenant: tenant.clone(),
                client_secret: client_secret.clone(),
                refresh_token: Some(new_rt.to_string()),
            };
            if let Some(account) = ctx.store.account_row(account_id)?.and_then(|r| r.account()) {
                let json = serde_json::to_vec(&updated).map_err(|e| SyncError::Internal(e.to_string()))?;
                let blob = cipher.encrypt(&json, account_id);
                ctx.store.update_creds(&account.id, &blob)?;
            }
        }
    }
    Ok(tr.access_token)
}
