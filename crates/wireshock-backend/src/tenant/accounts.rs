//! Account management: create/test/update/delete, bring-your-own-client
//! OAuth connect (Gmail, Microsoft), export/import.
//!

use std::rc::Rc;

use serde::{Deserialize, Serialize};
use wireshock_mail::oauth::{
    google_authorize_url, google_code_exchange_body, microsoft_authorize_url, microsoft_code_exchange_body,
    microsoft_token_url, GMAIL_SCOPE, MICROSOFT_MAIL_SCOPES,
};
use wireshock_types::*;

use super::TenantCtx;
use crate::auth::google::{exchange_code, pkce_challenge, token_request};
use crate::db::OAuthStateRow;
use crate::error::{ApiErr, ApiResult};
use crate::sync::{self, session, SyncRequest};
use crate::util::{is_plausible_email, new_id, now_ms, random_token};

const PALETTE: [&str; 10] = [
    "#1D6BF3", "#06B6D4", "#10B981", "#F59E0B", "#6366F1", "#EC4899", "#14B8A6", "#8B5CF6", "#F76707", "#0EA5E9",
];
const PENDING_GOOGLE: &str = "Waiting for Google authorization";
const PENDING_MICROSOFT: &str = "Waiting for Microsoft authorization";

/// Entra tenant: "common", "consumers", "organizations", a GUID or a domain.
fn valid_ms_tenant(t: &str) -> bool {
    !t.is_empty() && t.len() <= 100 && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

fn valid_color(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|ch| ch.is_ascii_hexdigit())
}

fn valid_server(s: &ServerConfig) -> bool {
    let h = s.host.trim();
    !h.is_empty() && h.len() <= 253 && !h.contains(char::is_whitespace) && !h.contains('/') && s.port > 0
}

fn validate(na: &NewAccount) -> ApiResult<()> {
    if !is_plausible_email(&na.email) {
        return Err(ApiErr::bad_request("Enter a valid email address"));
    }
    if na.display_name.chars().count() > 100 {
        return Err(ApiErr::bad_request("Display name is too long"));
    }
    if !valid_server(&na.incoming) {
        return Err(ApiErr::bad_request("Incoming server host and port are required"));
    }
    if !valid_server(&na.outgoing) {
        return Err(ApiErr::bad_request("Outgoing server host and port are required"));
    }
    if na.username.trim().is_empty() || na.username.len() > 320 {
        return Err(ApiErr::bad_request("Username is required"));
    }
    if let Some(c) = &na.color {
        if !valid_color(c) {
            return Err(ApiErr::bad_request("Color must be #rrggbb"));
        }
    }
    validate_creds(&na.credentials)
}

fn validate_creds(c: &AccountCredentials) -> ApiResult<()> {
    match c {
        AccountCredentials::Password { password } if password.is_empty() => {
            Err(ApiErr::bad_request("Password is required"))
        }
        AccountCredentials::GmailOauth { client_id, client_secret, .. }
            if client_id.trim().is_empty() || client_secret.trim().is_empty() =>
        {
            Err(ApiErr::bad_request("Google client ID and client secret are required"))
        }
        AccountCredentials::MicrosoftOauth { client_id, tenant, client_secret, .. } => {
            if client_id.trim().is_empty() {
                Err(ApiErr::bad_request("Microsoft application (client) ID is required"))
            } else if !valid_ms_tenant(tenant.trim()) {
                Err(ApiErr::bad_request("Microsoft tenant must be common, consumers, organizations or a tenant ID"))
            } else if client_secret.as_deref().map(str::trim).unwrap_or("").is_empty() {
                Err(ApiErr::bad_request("A client secret is required for server accounts (Web platform app)"))
            } else {
                Ok(())
            }
        }
        _ => Ok(()),
    }
}

fn auth_kind(c: &AccountCredentials) -> AuthKind {
    match c {
        AccountCredentials::Password { .. } => AuthKind::Password,
        AccountCredentials::GmailOauth { .. } => AuthKind::GmailOauth,
        AccountCredentials::MicrosoftOauth { .. } => AuthKind::MicrosoftOauth,
    }
}

fn pending_oauth(c: &AccountCredentials) -> bool {
    matches!(
        c,
        AccountCredentials::GmailOauth { refresh_token: None, .. }
            | AccountCredentials::MicrosoftOauth { refresh_token: None, .. }
    )
}

fn pending_message(c: &AccountCredentials) -> &'static str {
    match c {
        AccountCredentials::MicrosoftOauth { .. } => PENDING_MICROSOFT,
        _ => PENDING_GOOGLE,
    }
}

fn trim_server(s: &ServerConfig) -> ServerConfig {
    ServerConfig {
        host: s.host.trim().to_lowercase(),
        port: s.port,
        security: s.security,
    }
}

fn build_account(id: &str, na: &NewAccount, sort_order: i32, color: String) -> Account {
    Account {
        id: id.to_string(),
        email: na.email.trim().to_string(),
        display_name: na.display_name.trim().to_string(),
        color,
        provider: na.provider,
        protocol: na.protocol,
        auth_kind: auth_kind(&na.credentials),
        incoming: trim_server(&na.incoming),
        outgoing: trim_server(&na.outgoing),
        username: na.username.trim().to_string(),
        status: if pending_oauth(&na.credentials) {
            AccountStatus::AuthError { message: pending_message(&na.credentials).into() }
        } else {
            AccountStatus::Syncing
        },
        notify: na.notify.unwrap_or_default(),
        signature: na.signature.clone().filter(|s| !s.trim().is_empty()),
        sort_order,
        last_sync_at: None,
        created_at: now_ms(),
    }
}

fn encrypt_creds(ctx: &TenantCtx, account_id: &str, c: &AccountCredentials) -> ApiResult<String> {
    let json = serde_json::to_vec(c).map_err(|e| ApiErr::internal(e.to_string()))?;
    Ok(ctx.cipher()?.encrypt(&json, account_id))
}

pub fn list(ctx: &TenantCtx) -> ApiResult<Vec<Account>> {
    Ok(ctx.store.accounts()?)
}

fn load(ctx: &TenantCtx, id: &str) -> ApiResult<(Account, AccountCredentials)> {
    let row = ctx.store.account_row(id)?.ok_or_else(|| ApiErr::not_found("Account"))?;
    let account = row.account().ok_or_else(|| ApiErr::internal("corrupt account"))?;
    let creds = session::load_creds(ctx, &row)?;
    Ok((account, creds))
}

fn normalize_oauth_servers(na: &NewAccount) -> NewAccount {
    let mut out = na.clone();
    match &out.credentials {
        AccountCredentials::GmailOauth { .. } => {
            if out.incoming.host.trim().is_empty() {
                out.incoming = ServerConfig { host: "imap.gmail.com".into(), port: 993, security: Security::Tls };
            }
            if out.outgoing.host.trim().is_empty() {
                out.outgoing = ServerConfig { host: "smtp.gmail.com".into(), port: 465, security: Security::Tls };
            }
        }
        AccountCredentials::MicrosoftOauth { .. } => {
            if out.incoming.host.trim().is_empty() {
                out.incoming = ServerConfig { host: "outlook.office365.com".into(), port: 993, security: Security::Tls };
            }
            if out.outgoing.host.trim().is_empty() {
                out.outgoing = ServerConfig { host: "smtp.office365.com".into(), port: 587, security: Security::Starttls };
            }
        }
        AccountCredentials::Password { .. } => {}
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct StoredOauthClient {
    client_id: String,
    client_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tenant: Option<String>,
}

fn oauth_meta_key(kind: &str) -> String {
    format!("oauth_client:{kind}")
}

fn store_oauth_client(ctx: &TenantCtx, kind: &str, client: &StoredOauthClient) -> ApiResult<()> {
    let key = oauth_meta_key(kind);
    let json = serde_json::to_vec(client).map_err(|e| ApiErr::internal(e.to_string()))?;
    let blob = ctx.cipher()?.encrypt(&json, &key);
    ctx.store.meta_set(&key, &blob)?;
    Ok(())
}

fn save_oauth_client_from_creds(ctx: &TenantCtx, creds: &AccountCredentials) -> ApiResult<()> {
    match creds {
        AccountCredentials::GmailOauth { client_id, client_secret, .. }
            if !client_id.trim().is_empty() && !client_secret.trim().is_empty() =>
        {
            store_oauth_client(
                ctx,
                "gmail",
                &StoredOauthClient {
                    client_id: client_id.trim().to_string(),
                    client_secret: client_secret.trim().to_string(),
                    tenant: None,
                },
            )
        }
        AccountCredentials::MicrosoftOauth { client_id, tenant, client_secret, .. }
            if !client_id.trim().is_empty()
                && client_secret.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()) =>
        {
            store_oauth_client(
                ctx,
                "microsoft",
                &StoredOauthClient {
                    client_id: client_id.trim().to_string(),
                    client_secret: client_secret.as_deref().unwrap_or("").trim().to_string(),
                    tenant: Some(if tenant.trim().is_empty() { "common".into() } else { tenant.trim().to_string() }),
                },
            )
        }
        _ => Ok(()),
    }
}

/// Load a saved OAuth client from tenant meta, falling back to any existing
/// account of the same provider (and backfilling meta on hit).
fn load_saved_oauth_client(ctx: &TenantCtx, kind: &str) -> ApiResult<Option<StoredOauthClient>> {
    let key = oauth_meta_key(kind);
    if let Some(blob) = ctx.store.meta_get(&key)? {
        if let Ok(bytes) = ctx.cipher()?.decrypt(&blob, &key) {
            if let Ok(client) = serde_json::from_slice::<StoredOauthClient>(&bytes) {
                if !client.client_id.trim().is_empty() && !client.client_secret.trim().is_empty() {
                    return Ok(Some(client));
                }
            }
        }
    }
    // Backfill from existing connected accounts so already-configured clients work immediately.
    let mut rows = ctx.store.account_rows()?;
    rows.reverse();
    for row in rows {
        let Ok(creds) = session::load_creds(ctx, &row) else { continue };
        let found = match (kind, creds) {
            ("gmail", AccountCredentials::GmailOauth { client_id, client_secret, .. })
                if !client_id.trim().is_empty() && !client_secret.trim().is_empty() =>
            {
                Some(StoredOauthClient {
                    client_id: client_id.trim().to_string(),
                    client_secret: client_secret.trim().to_string(),
                    tenant: None,
                })
            }
            ("microsoft", AccountCredentials::MicrosoftOauth { client_id, tenant, client_secret, .. })
                if !client_id.trim().is_empty()
                    && client_secret.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()) =>
            {
                Some(StoredOauthClient {
                    client_id: client_id.trim().to_string(),
                    client_secret: client_secret.unwrap_or_default().trim().to_string(),
                    tenant: Some(if tenant.trim().is_empty() { "common".into() } else { tenant.trim().to_string() }),
                })
            }
            _ => None,
        };
        if let Some(client) = found {
            let _ = store_oauth_client(ctx, kind, &client);
            return Ok(Some(client));
        }
    }
    Ok(None)
}

pub fn saved_oauth_clients(ctx: &TenantCtx) -> ApiResult<SavedOauthClients> {
    let gmail = load_saved_oauth_client(ctx, "gmail")?.map(|c| SavedOauthClient {
        client_id: c.client_id,
        tenant: None,
    });
    let microsoft = load_saved_oauth_client(ctx, "microsoft")?.map(|c| SavedOauthClient {
        client_id: c.client_id,
        tenant: c.tenant,
    });
    Ok(SavedOauthClients { gmail, microsoft })
}

fn resolve_saved_oauth_creds(ctx: &TenantCtx, creds: &AccountCredentials) -> ApiResult<AccountCredentials> {
    match creds {
        AccountCredentials::GmailOauth { client_id, client_secret, refresh_token } => {
            let (id, sec) = (client_id.trim(), client_secret.trim());
            if !id.is_empty() && !sec.is_empty() {
                return Ok(AccountCredentials::GmailOauth {
                    client_id: id.to_string(),
                    client_secret: sec.to_string(),
                    refresh_token: refresh_token.clone(),
                });
            }
            if let Some(saved) = load_saved_oauth_client(ctx, "gmail")? {
                return Ok(AccountCredentials::GmailOauth {
                    client_id: if id.is_empty() { saved.client_id } else { id.to_string() },
                    client_secret: if sec.is_empty() { saved.client_secret } else { sec.to_string() },
                    refresh_token: refresh_token.clone(),
                });
            }
            Ok(creds.clone())
        }
        AccountCredentials::MicrosoftOauth { client_id, tenant, client_secret, refresh_token } => {
            let id = client_id.trim();
            let sec = client_secret.as_deref().map(str::trim).unwrap_or("");
            let t = tenant.trim();
            if !id.is_empty() && !sec.is_empty() {
                return Ok(AccountCredentials::MicrosoftOauth {
                    client_id: id.to_string(),
                    tenant: if t.is_empty() { "common".into() } else { t.to_string() },
                    client_secret: Some(sec.to_string()),
                    refresh_token: refresh_token.clone(),
                });
            }
            if let Some(saved) = load_saved_oauth_client(ctx, "microsoft")? {
                return Ok(AccountCredentials::MicrosoftOauth {
                    client_id: if id.is_empty() { saved.client_id } else { id.to_string() },
                    tenant: if !t.is_empty() {
                        t.to_string()
                    } else {
                        saved.tenant.unwrap_or_else(|| "common".into())
                    },
                    client_secret: Some(if sec.is_empty() { saved.client_secret } else { sec.to_string() }),
                    refresh_token: refresh_token.clone(),
                });
            }
            Ok(creds.clone())
        }
        AccountCredentials::Password { .. } => Ok(creds.clone()),
    }
}

/// Insert without side effects; returns the account and resolved credentials.
fn insert(ctx: &TenantCtx, na: &NewAccount) -> ApiResult<(Account, AccountCredentials)> {
    let mut na = normalize_oauth_servers(na);
    na.credentials = resolve_saved_oauth_creds(ctx, &na.credentials)?;
    validate(&na)?;
    let existing = ctx.store.account_rows()?;
    let max = ctx.plan().1.max_accounts as usize;
    if existing.len() >= max {
        return Err(ApiErr::limit_reached(format!(
            "Your plan allows up to {max} connected accounts. Remove one to add another."
        )));
    }
    let id = new_id("acc");
    let color = na
        .color
        .clone()
        .unwrap_or_else(|| PALETTE[existing.len() % PALETTE.len()].to_string());
    let sort_order = existing.iter().map(|r| r.sort_order as i32 + 1).max().unwrap_or(0);
    let account = build_account(&id, &na, sort_order, color);
    let blob = encrypt_creds(ctx, &id, &na.credentials)?;
    ctx.store.insert_account(&account, &blob)?;
    save_oauth_client_from_creds(ctx, &na.credentials)?;
    Ok((account, na.credentials))
}

/// Start a consent round-trip for a BYO-client OAuth account; `None` for
/// password accounts.
async fn authorize_url(ctx: &TenantCtx, account: &Account, creds: &AccountCredentials) -> ApiResult<Option<String>> {
    let kind = match creds {
        AccountCredentials::GmailOauth { .. } => "gmail",
        AccountCredentials::MicrosoftOauth { .. } => "microsoft",
        AccountCredentials::Password { .. } => return Ok(None),
    };
    let tenant = ctx.tenant_id().ok_or_else(|| ApiErr::internal("tenant not bound"))?;
    let state = random_token();
    let verifier = random_token();
    let now = now_ms();
    ctx.env
        .db
        .insert_oauth_state(&OAuthStateRow {
            state: state.clone(),
            kind: kind.into(),
            user_id: Some(tenant),
            account_id: Some(account.id.clone()),
            verifier: verifier.clone(),
            nonce: None,
            created_at: now,
            expires_at: now + crate::db::OAUTH_STATE_TTL_MS,
            invite: None,
        })
        .await?;
    let challenge = pkce_challenge(&verifier);
    Ok(Some(match creds {
        AccountCredentials::MicrosoftOauth { client_id, tenant, .. } => microsoft_authorize_url(
            tenant.trim(),
            client_id.trim(),
            &ctx.env.cfg.microsoft_redirect_uri(),
            MICROSOFT_MAIL_SCOPES,
            &state,
            Some(&account.email),
            Some(&challenge),
        ),
        AccountCredentials::GmailOauth { client_id, .. } => google_authorize_url(
            client_id.trim(),
            &ctx.env.cfg.gmail_redirect_uri(),
            GMAIL_SCOPE,
            &state,
            Some(&account.email),
            Some(&challenge),
        ),
        AccountCredentials::Password { .. } => unreachable!(),
    }))
}

fn kick_sync(ctx: &Rc<TenantCtx>, account_id: &str) {
    let c = ctx.clone();
    let req = SyncRequest::first_sync(ctx, account_id);
    ctx.spawn(async move {
        sync::run_pass(c.clone(), req).await;
        sync::idle::ensure(&c);
        c.reschedule().await;
    });
}

pub async fn create(ctx: &Rc<TenantCtx>, na: NewAccount) -> ApiResult<CreateAccountResponse> {
    let (account, creds) = insert(ctx, &na)?;
    let authorize = if pending_oauth(&creds) {
        authorize_url(ctx, &account, &creds).await?
    } else {
        kick_sync(ctx, &account.id);
        None
    };
    ctx.broadcast_changed();
    Ok(CreateAccountResponse {
        account,
        authorize_url: authorize,
    })
}

pub async fn reauth(ctx: &Rc<TenantCtx>, id: &str) -> ApiResult<CreateAccountResponse> {
    let (account, creds) = load(ctx, id)?;
    match creds {
        AccountCredentials::GmailOauth { .. } | AccountCredentials::MicrosoftOauth { .. } => {
            let url = authorize_url(ctx, &account, &creds).await?;
            Ok(CreateAccountResponse {
                account,
                authorize_url: url,
            })
        }
        AccountCredentials::Password { .. } => {
            // Password accounts: just retry now (credentials are changed via PATCH).
            let mut st = ctx.store.sync_state(id)?;
            st.errors = 0;
            st.retry_at = 0;
            ctx.store.save_sync_state(&st)?;
            kick_sync(ctx, id);
            Ok(CreateAccountResponse {
                account,
                authorize_url: None,
            })
        }
    }
}

/// Internal: finish an OAuth consent (called by the router's callback).
pub async fn finish_oauth(ctx: &Rc<TenantCtx>, kind: &str, account_id: &str, code: &str, verifier: &str) -> ApiResult<()> {
    let (account, creds) = load(ctx, account_id)?;
    let (new_creds, tokens) = match (kind, creds) {
        ("gmail", AccountCredentials::GmailOauth { client_id, client_secret, refresh_token: old }) => {
            let body = google_code_exchange_body(
                &client_id,
                &client_secret,
                code,
                &ctx.env.cfg.gmail_redirect_uri(),
                Some(verifier),
            );
            let tokens = exchange_code(&*ctx.env.http, body)
                .await
                .map_err(|e| ApiErr::auth_failed(format!("Google rejected the authorization: {e}")))?;
            if !tokens.scope.as_deref().map(|s| s.split(' ').any(|x| x == GMAIL_SCOPE)).unwrap_or(true) {
                ctx.store.set_account_status(
                    account_id,
                    &AccountStatus::AuthError {
                        message: "Mail access was not granted. Allow full Gmail access and try again.".into(),
                    },
                )?;
                return Err(ApiErr::auth_failed("Gmail scope not granted"));
            }
            let refresh = tokens.refresh_token.clone().or(old).ok_or_else(|| {
                ApiErr::auth_failed(
                    "Google did not return a refresh token. Remove WireShock at myaccount.google.com/permissions and connect again.",
                )
            })?;
            (
                AccountCredentials::GmailOauth { client_id, client_secret, refresh_token: Some(refresh) },
                tokens,
            )
        }
        ("microsoft", AccountCredentials::MicrosoftOauth { client_id, tenant, client_secret, refresh_token: old }) => {
            let body = microsoft_code_exchange_body(
                &client_id,
                client_secret.as_deref(),
                code,
                &ctx.env.cfg.microsoft_redirect_uri(),
                MICROSOFT_MAIL_SCOPES,
                Some(verifier),
            );
            let tokens = token_request(&*ctx.env.http, &microsoft_token_url(tenant.trim()), body)
                .await
                .map_err(|e| ApiErr::auth_failed(format!("Microsoft rejected the authorization: {e}")))?;
            let refresh = tokens.refresh_token.clone().or(old).ok_or_else(|| {
                ApiErr::auth_failed("Microsoft did not return a refresh token (is offline_access allowed?)")
            })?;
            (
                AccountCredentials::MicrosoftOauth { client_id, tenant, client_secret, refresh_token: Some(refresh) },
                tokens,
            )
        }
        _ => return Err(ApiErr::bad_request("Account does not use this OAuth provider")),
    };
    let blob = encrypt_creds(ctx, account_id, &new_creds)?;
    ctx.store.update_account(&account, Some(&blob))?;
    sync::oauth::invalidate(ctx, account_id);
    ctx.cache_token(account_id, &tokens.access_token, now_ms() + tokens.expires_in.unwrap_or(3600) * 1000);
    let mut st = ctx.store.sync_state(account_id)?;
    st.errors = 0;
    st.retry_at = 0;
    ctx.store.save_sync_state(&st)?;
    ctx.store.set_account_status(account_id, &AccountStatus::Syncing)?;
    ctx.broadcast_changed();
    kick_sync(ctx, account_id);
    Ok(())
}

pub async fn update(ctx: &Rc<TenantCtx>, id: &str, u: UpdateAccount) -> ApiResult<Account> {
    let (mut account, _) = load(ctx, id)?;
    let mut resync = false;
    let mut drop_cache = false;
    if let Some(n) = u.display_name {
        if n.chars().count() > 100 {
            return Err(ApiErr::bad_request("Display name is too long"));
        }
        account.display_name = n.trim().to_string();
    }
    if let Some(c) = u.color {
        if !valid_color(&c) {
            return Err(ApiErr::bad_request("Color must be #rrggbb"));
        }
        account.color = c;
    }
    if let Some(n) = u.notify {
        account.notify = n;
    }
    if let Some(sig) = u.signature {
        account.signature = sig.filter(|s| !s.trim().is_empty());
    }
    if let Some(o) = u.sort_order {
        account.sort_order = o;
    }
    if let Some(inc) = u.incoming {
        if !valid_server(&inc) {
            return Err(ApiErr::bad_request("Invalid incoming server"));
        }
        let inc = trim_server(&inc);
        drop_cache |= inc.host != account.incoming.host;
        resync |= inc != account.incoming;
        account.incoming = inc;
    }
    if let Some(out) = u.outgoing {
        if !valid_server(&out) {
            return Err(ApiErr::bad_request("Invalid outgoing server"));
        }
        account.outgoing = trim_server(&out);
    }
    if let Some(user) = u.username {
        if user.trim().is_empty() {
            return Err(ApiErr::bad_request("Username is required"));
        }
        resync |= user.trim() != account.username;
        account.username = user.trim().to_string();
    }
    let mut blob = None;
    if let Some(c) = &u.credentials {
        let resolved = resolve_saved_oauth_creds(ctx, c)?;
        validate_creds(&resolved)?;
        account.auth_kind = auth_kind(&resolved);
        blob = Some(encrypt_creds(ctx, id, &resolved)?);
        save_oauth_client_from_creds(ctx, &resolved)?;
        resync = true;
    }
    ctx.store.update_account(&account, blob.as_deref())?;
    if drop_cache {
        for f in ctx.store.folders(id)? {
            ctx.store.delete_folder(f.id)?;
        }
    }
    if resync {
        sync::oauth::invalidate(ctx, id);
        let mut st = ctx.store.sync_state(id)?;
        st.errors = 0;
        st.retry_at = 0;
        st.last_list_at = 0;
        ctx.store.save_sync_state(&st)?;
        let pending = u.credentials.as_ref().map(pending_oauth).unwrap_or(false);
        sync::idle::stop(ctx, id);
        if !pending {
            ctx.store.set_account_status(id, &AccountStatus::Syncing)?;
            kick_sync(ctx, id);
        }
    }
    ctx.broadcast_changed();
    ctx.store
        .account_row(id)?
        .and_then(|r| r.account())
        .ok_or_else(|| ApiErr::internal("account vanished"))
}

pub async fn delete(ctx: &Rc<TenantCtx>, id: &str) -> ApiResult<()> {
    if ctx.store.account_row(id)?.is_none() {
        return Err(ApiErr::not_found("Account"));
    }
    sync::idle::stop(ctx, id);
    ctx.store.delete_account(id)?;
    ctx.forget_token(id);
    ctx.broadcast_changed();
    ctx.reschedule().await;
    Ok(())
}

pub async fn test(ctx: &TenantCtx, na: NewAccount) -> ApiResult<TestAccountResult> {
    validate(&na)?;
    if pending_oauth(&na.credentials) {
        let msg = "OAuth accounts are verified when you authorize access";
        return Ok(TestAccountResult {
            incoming_ok: false,
            outgoing_ok: false,
            incoming_error: Some(msg.into()),
            outgoing_error: Some(msg.into()),
        });
    }
    let account = build_account("acc_test", &na, 0, PALETTE[0].into());
    let creds = &na.credentials;
    let incoming = async {
        let r = async {
            match account.protocol {
                Protocol::Imap => {
                    let mut c = session::open_imap(ctx, &account, creds).await?;
                    let _ = c.list().await?;
                    let _ = c.logout().await;
                }
                Protocol::Pop3 => {
                    let mut c = session::open_pop3(ctx, &account, creds).await?;
                    let _ = c.stat().await?;
                    let _ = c.quit().await;
                }
            }
            Ok::<_, sync::SyncError>(())
        };
        ctx.env.with_timeout(15_000, r).await.unwrap_or_else(|| Err(sync::SyncError::Net("Timed out".into())))
    };
    let outgoing = async {
        let r = async {
            let c = session::open_smtp(ctx, &account, creds).await?;
            let _ = c.quit().await;
            Ok::<_, sync::SyncError>(())
        };
        ctx.env.with_timeout(15_000, r).await.unwrap_or_else(|| Err(sync::SyncError::Net("Timed out".into())))
    };
    let (i, o) = futures_util::future::join(incoming, outgoing).await;
    Ok(TestAccountResult {
        incoming_ok: i.is_ok(),
        outgoing_ok: o.is_ok(),
        incoming_error: i.err().map(|e| e.to_string()),
        outgoing_error: o.err().map(|e| e.to_string()),
    })
}

pub fn export(ctx: &TenantCtx) -> ApiResult<AccountsExport> {
    let mut accounts = Vec::new();
    for row in ctx.store.account_rows()? {
        let Some(a) = row.account() else { continue };
        let creds = session::load_creds(ctx, &row)?;
        accounts.push(NewAccount {
                email: a.email,
            display_name: a.display_name,
            color: Some(a.color),
            provider: a.provider,
            protocol: a.protocol,
            incoming: a.incoming,
            outgoing: a.outgoing,
            username: a.username,
            credentials: creds,
            notify: Some(a.notify),
            signature: a.signature,
        });
    }
    Ok(AccountsExport {
        version: 1,
        exported_at: now_ms(),
        accounts,
    })
}

/// Import accounts from a backup (duplicates are skipped).
pub async fn import(ctx: &Rc<TenantCtx>, data: AccountsExport) -> ApiResult<Vec<Account>> {
    if data.version != 1 {
        return Err(ApiErr::bad_request("Unsupported backup version"));
    }
    let existing = ctx.store.accounts()?;
    let mut created = Vec::new();
    for na in &data.accounts {
        let dup = existing.iter().chain(created.iter()).any(|a: &Account| {
            a.email.eq_ignore_ascii_case(na.email.trim())
                && a.protocol == na.protocol
                && a.incoming.host.eq_ignore_ascii_case(na.incoming.host.trim())
        });
        if dup {
            continue;
        }
        created.push(insert(ctx, na)?.0);
    }
    if !created.is_empty() {
        let ids: Vec<String> = created
            .iter()
            .filter(|a| !matches!(a.status, AccountStatus::AuthError { .. }))
            .map(|a| a.id.clone())
            .collect();
        let c = ctx.clone();
        let mut req = SyncRequest::manual(ctx, Some(ids));
        req.relist = true;
        ctx.spawn(async move {
            sync::run_pass(c.clone(), req).await;
            sync::idle::ensure(&c);
            c.reschedule().await;
        });
        ctx.broadcast_changed();
    }
    Ok(created)
}

/// Best-effort signature detection from an account's recent Sent messages.
pub async fn detect_signature(ctx: &Rc<TenantCtx>, id: &str) -> ApiResult<DetectedSignature> {
    let (account, _) = load(ctx, id)?;
    let Some(sent) = ctx.store.folder_by_role(&account.id, FolderRole::Sent)? else {
        return Ok(DetectedSignature { signature: None, source: None });
    };
    let rows = ctx.store.page("folder_id = ?", crate::p![sent.id], None, 8)?;
    // 1. Check already-cached Sent bodies first (instant, zero network).
    for row in &rows {
        if let Some(json) = ctx.store.body(row.id)? {
            if let Ok(detail) = serde_json::from_str::<MessageDetail>(&json) {
                if let Some(sig) = wireshock_mail::mime::extract_signature(detail.html.as_deref(), detail.text.as_deref()) {
                    return Ok(DetectedSignature {
                        signature: Some(sig),
                        source: Some("sent_mail".into()),
                    });
                }
            }
        }
    }
    // 2. Fetch up to 2 most recent uncached Sent messages on demand.
    let mut fetched = 0;
    for row in rows.iter().filter(|r| r.uid > 0) {
        if fetched >= 2 {
            break;
        }
        if ctx.store.body(row.id)?.is_some() {
            continue;
        }
        fetched += 1;
        if let Ok(raw) = super::messages::fetch_raw(ctx, row).await {
            if let Ok(detail) = super::messages::store_detail(ctx, row, &raw) {
                if let Some(sig) = wireshock_mail::mime::extract_signature(detail.html.as_deref(), detail.text.as_deref()) {
                    return Ok(DetectedSignature {
                        signature: Some(sig),
                        source: Some("sent_mail".into()),
                    });
                }
            }
        }
    }
    Ok(DetectedSignature { signature: None, source: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_server() -> ServerConfig {
        ServerConfig { host: String::new(), port: 993, security: Security::Tls }
    }

    #[test]
    fn oauth_defaults_empty_servers_for_gmail_and_microsoft() {
        let gmail = normalize_oauth_servers(&NewAccount {
            email: "user@gmail.com".into(),
            display_name: "User".into(),
            color: None,
            provider: Provider::Gmail,
            protocol: Protocol::Imap,
            incoming: empty_server(),
            outgoing: empty_server(),
            username: "user@gmail.com".into(),
            credentials: AccountCredentials::GmailOauth {
                client_id: "123.apps.googleusercontent.com".into(),
                client_secret: "GOCSPX-secret".into(),
                refresh_token: None,
            },
            notify: None,
            signature: None,
        });
        assert_eq!(gmail.incoming.host, "imap.gmail.com");
        assert_eq!(gmail.incoming.port, 993);
        assert_eq!(gmail.outgoing.host, "smtp.gmail.com");
        assert_eq!(gmail.outgoing.port, 465);
        assert!(validate(&gmail).is_ok());

        let ms = normalize_oauth_servers(&NewAccount {
            email: "user@outlook.com".into(),
            display_name: "User".into(),
            color: None,
            provider: Provider::Outlook,
            protocol: Protocol::Imap,
            incoming: empty_server(),
            outgoing: empty_server(),
            username: "user@outlook.com".into(),
            credentials: AccountCredentials::MicrosoftOauth {
                client_id: "11111111-1111-1111-1111-111111111111".into(),
                tenant: "common".into(),
                client_secret: Some("secret".into()),
                refresh_token: None,
            },
            notify: None,
            signature: None,
        });
        assert_eq!(ms.incoming.host, "outlook.office365.com");
        assert_eq!(ms.outgoing.host, "smtp.office365.com");
        assert_eq!(ms.outgoing.port, 587);
        assert!(validate(&ms).is_ok());
    }
}
