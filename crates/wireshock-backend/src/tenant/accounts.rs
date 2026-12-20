//! Account management: create/test/update/delete, bring-your-own-client
//! OAuth connect (Gmail, Microsoft), export/import.
//!

use std::rc::Rc;

use wireshock_types::*;

use super::TenantCtx;
use crate::auth::google::{pkce_challenge, token_request};
use crate::db::OAuthStateRow;
use crate::error::{ApiErr, ApiResult};
use crate::providers::{
    self, ProviderSignatureResult, PushSignatureOutcome, StoredOauthClient,
};
use crate::sync::{self, session, SyncRequest};
use crate::util::{is_plausible_email, new_id, now_ms, random_token};

const PALETTE: [&str; 10] = [
    "#1D6BF3", "#06B6D4", "#10B981", "#F59E0B", "#6366F1", "#EC4899", "#14B8A6", "#8B5CF6", "#F76707", "#0EA5E9",
];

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
    if let Some(oauth) = providers::oauth_for_creds(c) {
        return oauth.validate_creds(c);
    }
    match c {
        AccountCredentials::Password { password } if password.is_empty() => {
            Err(ApiErr::bad_request("Password is required"))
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
    providers::is_pending_oauth(c)
}

fn pending_message(c: &AccountCredentials) -> &'static str {
    providers::oauth_for_creds(c)
        .map(|o| o.pending_message())
        .unwrap_or("Waiting for authorization")
}

fn trim_server(s: &ServerConfig) -> ServerConfig {
    ServerConfig {
        host: s.host.trim().to_lowercase(),
        port: s.port,
        security: s.security,
    }
}

fn build_account(id: &str, na: &NewAccount, sort_order: i32, color: String) -> Account {
    let auth = auth_kind(&na.credentials);
    let sig = na.signature.clone().filter(|s| !s.trim().is_empty());
    let sig_sync = na
        .signature_sync
        .unwrap_or(auth == AuthKind::GmailOauth && sig.is_none())
        && auth == AuthKind::GmailOauth;
    let sig_source = sig.as_ref().map(|_| "manual".to_string());
    Account {
        id: id.to_string(),
        email: na.email.trim().to_string(),
        display_name: na.display_name.trim().to_string(),
        color,
        provider: na.provider,
        protocol: na.protocol,
        auth_kind: auth,
        incoming: trim_server(&na.incoming),
        outgoing: trim_server(&na.outgoing),
        username: na.username.trim().to_string(),
        status: if pending_oauth(&na.credentials) {
            AccountStatus::AuthError { message: pending_message(&na.credentials).into() }
        } else {
            AccountStatus::Syncing
        },
        notify: na.notify.unwrap_or_default(),
        signature: sig,
        signature_sync: sig_sync,
        signature_source: sig_source,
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
    if let Some(oauth) = providers::oauth_for_creds(&out.credentials) {
        let (default_in, default_out) = oauth.default_servers();
        if out.incoming.host.trim().is_empty() {
            out.incoming = default_in;
        }
        if out.outgoing.host.trim().is_empty() {
            out.outgoing = default_out;
        }
    }
    out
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
    if let Some(oauth) = providers::oauth_for_creds(creds) {
        if let Some(client) = oauth.extract_client(creds) {
            return store_oauth_client(ctx, oauth.kind(), &client);
        }
    }
    Ok(())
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
    let Some(oauth) = providers::oauth_by_kind(kind) else {
        return Ok(None);
    };
    // Backfill from existing connected accounts so already-configured clients work immediately.
    let mut rows = ctx.store.account_rows()?;
    rows.reverse();
    for row in rows {
        let Ok(creds) = session::load_creds(ctx, &row) else { continue };
        if let Some(client) = oauth.extract_client(&creds) {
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
    let Some(oauth) = providers::oauth_for_creds(creds) else {
        return Ok(creds.clone());
    };
    if let Some(complete) = oauth.extract_client(creds) {
        return Ok(oauth.merge_saved_client(creds, &complete));
    }
    if let Some(saved) = load_saved_oauth_client(ctx, oauth.kind())? {
        return Ok(oauth.merge_saved_client(creds, &saved));
    }
    Ok(creds.clone())
}

/// Insert without side effects; returns the account and resolved credentials.
fn insert(ctx: &TenantCtx, na: &NewAccount) -> ApiResult<(Account, AccountCredentials)> {
    let mut na = normalize_oauth_servers(na);
    na.credentials = resolve_saved_oauth_creds(ctx, &na.credentials)?;
    validate(&na)?;
    let existing = ctx.store.account_rows()?;
    let (plan, limits) = ctx.plan();
    let max = limits.max_accounts as usize;
    if existing.len() >= max {
        let msg = if ctx.env.cfg.self_hosted {
            format!("Your plan allows up to {max} connected accounts. Remove one to add another.")
        } else if plan == Plan::Free {
            format!(
                "Your Free plan includes up to {max} connected accounts. Upgrade to WireShock Pro ($5/mo for 5 accounts, 5 GB cache, 1-min sync) or remove an account to add another."
            )
        } else {
            format!(
                "Your Pro plan includes up to {max} connected accounts. Add seats in Plan & usage or remove an account to add another."
            )
        };
        return Err(ApiErr::limit_reached(msg));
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
    let Some(oauth) = providers::oauth_for_creds(creds) else {
        return Ok(None);
    };
    let tenant = ctx.tenant_id().ok_or_else(|| ApiErr::internal("tenant not bound"))?;
    let state = random_token();
    let verifier = random_token();
    let now = now_ms();
    ctx.env
        .db
        .insert_oauth_state(&OAuthStateRow {
            state: state.clone(),
            kind: oauth.kind().into(),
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
    Ok(Some(oauth.authorize_url(
        &ctx.env.cfg,
        account,
        creds,
        &state,
        &challenge,
    )?))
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
    let oauth = providers::oauth_by_kind(kind)
        .filter(|o| providers::oauth_for_creds(&creds).is_some_and(|c| c.kind() == o.kind()))
        .ok_or_else(|| ApiErr::bad_request("Account does not use this OAuth provider"))?;
    let (token_url, body) = oauth.code_exchange_request(&ctx.env.cfg, &creds, code, verifier)?;
    let tokens = token_request(&*ctx.env.http, &token_url, body)
        .await
        .map_err(|e| ApiErr::auth_failed(format!("{} rejected the authorization: {e}", oauth.display_name())))?;
    let new_creds = match oauth.finish_creds(creds, &tokens) {
        Ok(c) => c,
        Err((status_msg, err)) => {
            if let Some(message) = status_msg {
                ctx.store.set_account_status(account_id, &AccountStatus::AuthError { message })?;
            }
            return Err(err);
        }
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
        account.signature_source = account.signature.as_ref().map(|_| "manual".into());
        let _ = ctx.store.meta_set(&format!("sig_user_set:{id}"), "1");
    }
    if let Some(ss) = u.signature_sync {
        account.signature_sync = ss && account.supports_provider_signature_sync();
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
    let user = ctx.tenant_id().ok_or_else(|| ApiErr::internal("tenant not bound"))?;
    ctx.env.db.run("DELETE FROM open_tracking WHERE user_id = ?1 AND account_id = ?2", p![user, id]).await?;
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
    let provider = providers::for_account(&account);
    Ok(provider.test_connection(ctx, &account, &na.credentials).await)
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
            signature_sync: Some(a.signature_sync),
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

const SIG_SYNC_COOLDOWN_MS: i64 = 15 * 60 * 1000;
const SIG_AUTO_API_COOLDOWN_MS: i64 = 6 * 3600 * 1000;
const SIG_AUTO_SENT_COOLDOWN_MS: i64 = 5 * 60 * 1000;

fn meta_i64(ctx: &TenantCtx, key: &str) -> i64 {
    ctx.store
        .meta_get(key)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
}

/// Extract a signature from an account's recent Sent messages (checking already-cached
/// bodies first, then fetching up to `max_fetch` uncached recent messages on demand).
async fn extract_signature_from_sent(
    ctx: &Rc<TenantCtx>,
    account_id: &str,
    scan_limit: usize,
    max_fetch: usize,
) -> ApiResult<Option<String>> {
    let Some(sent) = ctx.store.folder_by_role(account_id, FolderRole::Sent)? else {
        return Ok(None);
    };
    let rows = ctx
        .store
        .page("folder_id = ?", crate::p![sent.id], None, scan_limit)?;
    // 1. Check already-cached Sent bodies first (instant, zero network).
    for row in &rows {
        if let Some(json) = ctx.store.body(row.id)? {
            if let Ok(detail) = serde_json::from_str::<MessageDetail>(&json) {
                if let Some(sig) = wireshock_mail::mime::extract_signature(
                    detail.html.as_deref(),
                    detail.text.as_deref(),
                ) {
                    return Ok(Some(sig));
                }
            }
        }
    }
    // 2. Fetch up to `max_fetch` most recent uncached Sent messages on demand.
    let mut fetched = 0;
    for row in rows.iter().filter(|r| r.uid > 0) {
        if fetched >= max_fetch {
            break;
        }
        if ctx.store.body(row.id)?.is_some() {
            continue;
        }
        fetched += 1;
        if let Ok(raw) = super::messages::fetch_raw(ctx, row).await {
            if let Ok(detail) = super::messages::store_detail(ctx, row, &raw) {
                if let Some(sig) = wireshock_mail::mime::extract_signature(
                    detail.html.as_deref(),
                    detail.text.as_deref(),
                ) {
                    return Ok(Some(sig));
                }
            }
        }
    }
    Ok(None)
}

/// Best-effort signature detection: tries the native provider API first (e.g.
/// Gmail `users.settings.sendAs`) and falls back to extracting from recent Sent
/// messages (Outlook, iCloud, Fastmail, Yahoo, Gmail app password, IMAP, etc.).
pub async fn detect_signature(ctx: &Rc<TenantCtx>, id: &str) -> ApiResult<DetectedSignature> {
    let (account, creds) = load(ctx, id)?;
    let provider = providers::for_account(&account);
    if let Ok(ProviderSignatureResult::Found { html, source }) =
        provider.fetch_provider_signature(ctx, &account, &creds).await
    {
        return Ok(DetectedSignature {
            signature: Some(html),
            source: Some(source.into()),
        });
    }
    if let Some(sig) = extract_signature_from_sent(ctx, &account.id, 12, 3).await? {
        return Ok(DetectedSignature {
            signature: Some(sig),
            source: Some("sent_mail".into()),
        });
    }
    Ok(DetectedSignature {
        signature: None,
        source: None,
    })
}

/// Toggle, pull, or push provider signature sync (`POST /api/accounts/:id/sync-signature`).
pub async fn sync_signature(
    ctx: &Rc<TenantCtx>,
    id: &str,
    req: SyncSignatureRequest,
) -> ApiResult<SyncSignatureResponse> {
    let (mut account, creds) = load(ctx, id)?;
    let provider = providers::for_account(&account);
    let can_sync = account.supports_provider_signature_sync();

    if let Some(enabled) = req.enabled {
        account.signature_sync = enabled && can_sync;
        if !enabled && req.push_signature.is_none() {
            ctx.store.update_account(&account, None)?;
            ctx.broadcast_changed();
            return Ok(SyncSignatureResponse {
                account,
                source: None,
                pulled: false,
                pushed: false,
                needs_reauth: false,
                notice: None,
            });
        }
    }

    // Push mode: save locally and push to provider API when sync is enabled.
    if let Some(new_sig) = req.push_signature {
        let cleaned = new_sig.trim().to_string();
        account.signature = if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        };
        let _ = ctx.store.meta_set(&format!("sig_user_set:{id}"), "1");

        let mut pushed = false;
        let mut needs_reauth = false;
        let mut notice = None;
        if account.signature_sync && can_sync {
            match provider
                .push_provider_signature(
                    ctx,
                    &account,
                    &creds,
                    account.signature.as_deref().unwrap_or(""),
                )
                .await
            {
                Ok(PushSignatureOutcome::Pushed) => {
                    pushed = true;
                    account.signature_source = account.signature.as_ref().map(|_| "gmail_api".into());
                    let _ = ctx
                        .store
                        .meta_set(&format!("sig_sync_at:{id}"), &now_ms().to_string());
                }
                Ok(PushSignatureOutcome::NeedsReauth(msg)) => {
                    needs_reauth = true;
                    notice = Some(msg);
                    account.signature_source = account.signature.as_ref().map(|_| "manual".into());
                }
                Ok(PushSignatureOutcome::Unsupported) => {
                    account.signature_source = account.signature.as_ref().map(|_| "manual".into());
                }
                Err(e) => {
                    log::warn!("signature push failed for {id}: {e}");
                    notice = Some(format!(
                        "Saved in WireShock, but couldn't push to provider ({e})."
                    ));
                    account.signature_source = account.signature.as_ref().map(|_| "manual".into());
                }
            }
        } else {
            account.signature_source = account.signature.as_ref().map(|_| "manual".into());
        }

        ctx.store.update_account(&account, None)?;
        ctx.broadcast_changed();
        let source = account.signature_source.clone();
        return Ok(SyncSignatureResponse {
            account,
            source,
            pulled: false,
            pushed,
            needs_reauth,
            notice,
        });
    }

    // Pull mode: fetch latest signature from provider API (falling back to Sent mail).
    let mut pulled = false;
    let mut source = None;
    let mut notice = None;
    let mut api_handled = false;

    if can_sync {
        match provider.fetch_provider_signature(ctx, &account, &creds).await {
            Ok(ProviderSignatureResult::Found { html, source: src }) => {
                account.signature = Some(html);
                account.signature_source = Some(src.into());
                pulled = true;
                source = Some(src.into());
                api_handled = true;
                let _ = ctx
                    .store
                    .meta_set(&format!("sig_sync_at:{id}"), &now_ms().to_string());
            }
            Ok(ProviderSignatureResult::Empty) => {
                api_handled = true;
                let _ = ctx
                    .store
                    .meta_set(&format!("sig_sync_at:{id}"), &now_ms().to_string());
                if req.enabled.is_none() && account.signature_source.as_deref() == Some("gmail_api")
                {
                    account.signature = None;
                    account.signature_source = None;
                    notice = Some("Your Gmail signature is currently empty.".into());
                } else if account.signature.is_none() {
                    // Check Sent mail as a fallback in case Gmail sendAs is blank.
                    if let Some(sig) = extract_signature_from_sent(ctx, &account.id, 12, 3).await? {
                        account.signature = Some(sig);
                        account.signature_source = Some("sent_mail".into());
                        pulled = true;
                        source = Some("sent_mail".into());
                    } else {
                        notice = Some("No signature is set in Gmail yet.".into());
                    }
                } else {
                    notice = Some("Sync enabled. No signature is set in Gmail yet — click Save to push yours.".into());
                }
            }
            Ok(ProviderSignatureResult::Unavailable) => {}
            Err(e) => {
                log::warn!("provider signature pull failed for {id}: {e}");
                notice = Some(format!("Couldn't reach provider ({e})."));
            }
        }
    }

    if !api_handled {
        if let Some(sig) = extract_signature_from_sent(ctx, &account.id, 12, 3).await? {
            account.signature = Some(sig);
            account.signature_source = Some("sent_mail".into());
            pulled = true;
            source = Some("sent_mail".into());
        } else if notice.is_none() {
            notice = Some("No signature found on provider or in recent Sent mail.".into());
        }
    }

    ctx.store.update_account(&account, None)?;
    ctx.broadcast_changed();
    Ok(SyncSignatureResponse {
        account,
        source,
        pulled,
        pushed: false,
        needs_reauth: false,
        notice,
    })
}

/// Background automatic signature pull run after account sync passes.
///
/// 1. When `account.signature_sync` is enabled on a supported provider (Gmail OAuth),
///    periodically refreshes the signature from the provider API.
/// 2. For ANY account (Gmail, Outlook, iCloud, Fastmail, Yahoo, IMAP, etc.) whose
///    signature is still unset and was never manually edited/cleared by the user,
///    automatically pulls the signature via provider API or recent Sent mail.
pub async fn auto_pull_signature(ctx: &Rc<TenantCtx>, id: &str) {
    let Ok((mut account, creds)) = load(ctx, id) else {
        return;
    };
    let now = now_ms();
    let provider = providers::for_account(&account);

    // Path A: Ongoing provider API sync (e.g. Gmail OAuth with signature_sync = true).
    if account.signature_sync && account.supports_provider_signature_sync() {
        let key = format!("sig_sync_at:{id}");
        if now - meta_i64(ctx, &key) < SIG_SYNC_COOLDOWN_MS {
            return;
        }
        let _ = ctx.store.meta_set(&key, &now.to_string());
        match provider.fetch_provider_signature(ctx, &account, &creds).await {
            Ok(ProviderSignatureResult::Found { html, source }) => {
                let Ok((mut fresh, _)) = load(ctx, id) else {
                    return;
                };
                if fresh.signature_sync && fresh.signature.as_deref() != Some(html.as_str()) {
                    fresh.signature = Some(html);
                    fresh.signature_source = Some(source.into());
                    if ctx.store.update_account(&fresh, None).is_ok() {
                        ctx.broadcast_changed();
                    }
                }
            }
            Ok(ProviderSignatureResult::Empty) => {
                let Ok((mut fresh, _)) = load(ctx, id) else {
                    return;
                };
                if fresh.signature_sync
                    && fresh.signature_source.as_deref() == Some("gmail_api")
                    && fresh.signature.is_some()
                {
                    fresh.signature = None;
                    fresh.signature_source = None;
                    if ctx.store.update_account(&fresh, None).is_ok() {
                        ctx.broadcast_changed();
                    }
                }
            }
            Ok(ProviderSignatureResult::Unavailable) => {}
            Err(e) => {
                log::debug!("auto provider signature sync skipped for {id}: {e}");
            }
        }
        return;
    }

    // Path B: One-time automatic pull for accounts without a signature yet.
    if account.signature.is_some() {
        return;
    }
    if ctx
        .store
        .meta_get(&format!("sig_user_set:{id}"))
        .ok()
        .flatten()
        .is_some()
    {
        return;
    }

    // B1. Try native provider API first (covers existing Gmail OAuth accounts seamlessly).
    if account.supports_provider_signature_sync() {
        let api_key = format!("sig_auto_api_at:{id}");
        if now - meta_i64(ctx, &api_key) >= SIG_AUTO_API_COOLDOWN_MS {
            let _ = ctx.store.meta_set(&api_key, &now.to_string());
            if let Ok(ProviderSignatureResult::Found { html, source }) =
                provider.fetch_provider_signature(ctx, &account, &creds).await
            {
                let Ok((mut fresh, _)) = load(ctx, id) else {
                    return;
                };
                if fresh.signature.is_none() {
                    fresh.signature = Some(html);
                    fresh.signature_source = Some(source.into());
                    fresh.signature_sync = true;
                    let _ = ctx
                        .store
                        .meta_set(&format!("sig_sync_at:{id}"), &now.to_string());
                    if ctx.store.update_account(&fresh, None).is_ok() {
                        ctx.broadcast_changed();
                    }
                    return;
                }
            }
        }
    }

    // B2. Fallback: extract from Sent folder (Outlook, iCloud, Fastmail, Yahoo, IMAP, Gmail fallback).
    let Ok(Some(sent)) = ctx.store.folder_by_role(&account.id, FolderRole::Sent) else {
        return;
    };
    let Ok(latest_rows) = ctx.store.page("folder_id = ?", crate::p![sent.id], None, 1) else {
        return;
    };
    let Some(latest) = latest_rows.first() else {
        return;
    };
    let sent_id_key = format!("sig_auto_sent_id:{id}");
    let sent_at_key = format!("sig_auto_sent_at:{id}");
    if meta_i64(ctx, &sent_id_key) == latest.id {
        return;
    }
    if now - meta_i64(ctx, &sent_at_key) < SIG_AUTO_SENT_COOLDOWN_MS {
        return;
    }
    let _ = ctx.store.meta_set(&sent_id_key, &latest.id.to_string());
    let _ = ctx.store.meta_set(&sent_at_key, &now.to_string());

    if let Ok(Some(sig)) = extract_signature_from_sent(ctx, &account.id, 10, 2).await {
        let Ok((mut fresh, _)) = load(ctx, id) else {
            return;
        };
        if fresh.signature.is_none()
            && ctx
                .store
                .meta_get(&format!("sig_user_set:{id}"))
                .ok()
                .flatten()
                .is_none()
        {
            fresh.signature = Some(sig);
            fresh.signature_source = Some("sent_mail".into());
            account = fresh;
            if ctx.store.update_account(&account, None).is_ok() {
                ctx.broadcast_changed();
            }
        }
    }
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
            signature_sync: None,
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
            signature_sync: None,
        });
        assert_eq!(ms.incoming.host, "outlook.office365.com");
        assert_eq!(ms.outgoing.host, "smtp.office365.com");
        assert_eq!(ms.outgoing.port, 587);
        assert!(validate(&ms).is_ok());
    }
}
