//! Sync engine: alarm-driven, time-boxed passes over a tenant's accounts.
//!
//! Each pass connects, detects changes cheaply (STATUS/CONDSTORE/QRESYNC/
//! UIDNEXT for IMAP, UIDL for POP3), applies them, and disconnects. When the
//! [`crate::env::SyncPolicy`] allows it, [`idle`] additionally keeps an IMAP
//! IDLE connection on each inbox and triggers an inbox pass on new mail.

pub mod idle;
pub mod imap;
pub mod oauth;
pub mod pop3;
pub mod session;

use std::rc::Rc;

use futures_util::stream::{self, StreamExt};
use wireshock_mail::MailError;
use wireshock_types::{AccountStatus, ServerEvent};

use crate::error::ApiErr;
use crate::platform::SqlError;
use crate::providers;
use crate::tenant::store::AccountRow;
use crate::tenant::{notify, TenantCtx};
use crate::util::now_ms;

#[derive(Debug, Clone)]
pub enum SyncError {
    /// Credentials rejected / token revoked → `AccountStatus::AuthError`.
    Auth(String),
    /// Network, TLS, protocol or server error (transient or config).
    Net(String),
    /// Account needs user action before it can sync (e.g. pending OAuth).
    NotReady(String),
    Internal(String),
    MessageMissing(u32),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::MessageMissing(uid) => write!(f, "message UID {uid} not found"),
            SyncError::Auth(m) | SyncError::Net(m) | SyncError::NotReady(m) | SyncError::Internal(m) => f.write_str(m),
        }
    }
}

impl From<MailError> for SyncError {
    fn from(e: MailError) -> Self {
        match e {
            MailError::Auth(m) => SyncError::Auth(m),
            MailError::MessageMissing(uid) => SyncError::MessageMissing(uid),
            other => SyncError::Net(other.to_string()),
        }
    }
}

impl From<SqlError> for SyncError {
    fn from(e: SqlError) -> Self {
        SyncError::Internal(e.to_string())
    }
}

impl From<ApiErr> for SyncError {
    fn from(e: ApiErr) -> Self {
        SyncError::Internal(e.message)
    }
}

impl From<SyncError> for ApiErr {
    fn from(e: SyncError) -> Self {
        match e {
            SyncError::Auth(m) => ApiErr::auth_failed(m),
            SyncError::Net(m) => ApiErr::connection_failed(m),
            SyncError::MessageMissing(_) => ApiErr::new(404, "message_missing", "Message no longer exists on the mail server"),
            SyncError::NotReady(m) => ApiErr::bad_request(m),
            SyncError::Internal(m) => {
                log::error!("sync internal error: {m}");
                ApiErr::internal("Internal error")
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct SyncRequest {
    /// Restrict to these accounts (all when `None`).
    pub accounts: Option<Vec<String>>,
    /// Restrict to one folder (e.g. the folder the user just opened).
    pub folder: Option<i64>,
    /// User-initiated: ignores backoff and auth-error parking.
    pub manual: bool,
    /// Re-LIST folders.
    pub relist: bool,
    /// Absolute wall-clock deadline (ms).
    pub deadline: i64,
}

impl SyncRequest {
    pub fn alarm(_ctx: &TenantCtx, deadline: i64) -> Self {
        Self { accounts: None, folder: None, manual: false, relist: false, deadline }
    }

    pub fn manual(ctx: &TenantCtx, accounts: Option<Vec<String>>) -> Self {
        Self {
            accounts,
            folder: None,
            manual: true,
            relist: false,
            deadline: now_ms() + ctx.env.cfg.sync.pass_budget_ms,
        }
    }

    pub fn first_sync(ctx: &TenantCtx, account_id: &str) -> Self {
        Self {
            accounts: Some(vec![account_id.to_string()]),
            folder: None,
            manual: true,
            relist: true,
            deadline: now_ms() + ctx.env.cfg.sync.pass_budget_ms,
        }
    }

    pub fn folder(_ctx: &TenantCtx, account_id: &str, folder_id: i64) -> Self {
        Self {
            accounts: Some(vec![account_id.to_string()]),
            folder: Some(folder_id),
            manual: true,
            relist: false,
            deadline: now_ms() + 15_000,
        }
    }
}

#[derive(Debug, Default)]
pub struct SyncReport {
    /// Newly arrived, notification-eligible inbox message ids.
    pub notify: Vec<i64>,
    pub inserted: usize,
}

/// Backoff after consecutive transient failures: 1, 2, 4 … 60 minutes.
pub fn backoff_ms(errors: i64) -> i64 {
    let mins = 1i64 << errors.clamp(0, 6);
    mins.min(60) * 60_000
}

fn eligible(ctx: &TenantCtx, row: &AccountRow, req: &SyncRequest, now: i64) -> bool {
    if let Some(ids) = &req.accounts {
        if !ids.contains(&row.id) {
            return false;
        }
    }
    if matches!(row.status(), AccountStatus::AuthError { .. }) && !req.manual {
        return false;
    }
    let st = ctx.store.sync_state(&row.id).unwrap_or_default();
    if req.manual {
        // Debounce bursts of manual triggers.
        return req.folder.is_some() || row.last_sync_at.unwrap_or(0) < now - 5_000;
    }
    // Don't compete with in-flight remote actions on this account during alarm passes.
    if ctx.has_inflight_actions(&row.id) {
        return false;
    }
    if st.retry_at > now {
        return false;
    }
    // Alarm passes: skip accounts synced very recently (e.g. by a manual sync).
    row.last_sync_at.unwrap_or(0) < now - ctx.cadence_ms() / 2
}

/// Run one sync pass over eligible accounts.
pub async fn run_pass(ctx: Rc<TenantCtx>, req: SyncRequest) {
    let now = now_ms();
    let seq_before = ctx.store.current_seq().unwrap_or(0);
    let rows: Vec<AccountRow> = ctx
        .store
        .account_rows()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| eligible(&ctx, r, &req, now))
        .collect();
    stream::iter(rows)
        .map(|row| {
            let ctx = ctx.clone();
            let req = req.clone();
            async move { sync_account(ctx, row, &req).await }
        })
        .buffer_unordered(ctx.env.cfg.sync.account_concurrency.max(1))
        .collect::<Vec<()>>()
        .await;
    let _ = futures_util::join!(
        crate::tenant::categorization::run(&ctx, req.deadline),
        crate::tenant::tags::run(&ctx, req.deadline),
    );
    if ctx.store.current_seq().unwrap_or(0) != seq_before {
        ctx.broadcast_changed();
    }
}

fn set_status(ctx: &TenantCtx, account_id: &str, status: AccountStatus) -> bool {
    let changed = ctx.store.set_account_status(account_id, &status).unwrap_or(false);
    if changed {
        ctx.broadcast(&ServerEvent::AccountStatus {
            account_id: account_id.to_string(),
            status,
        });
    }
    changed
}

async fn sync_account(ctx: Rc<TenantCtx>, row: AccountRow, req: &SyncRequest) {
    if !ctx.begin_sync(&row.id) {
        return;
    }
    let id = row.id.clone();
    let outcome = {
        // Global (cross-tenant) concurrency limit.
        let _permit = ctx.host.sync_permit().await;
        sync_account_inner(&ctx, &row, req).await
    };
    let now = now_ms();
    let mut st = ctx.store.sync_state(&id).unwrap_or_default();
    match outcome {
        Some(Ok(report)) => {
            st.errors = 0;
            st.retry_at = 0;
            let status_changed = set_status(&ctx, &id, AccountStatus::Ok);
            let _ = ctx.store.set_last_sync(&id, now, status_changed || report.inserted > 0 || row.last_sync_at.is_none());
            if !report.notify.is_empty() {
                if let Some(account) = ctx.store.account_row(&id).ok().flatten().and_then(|r| r.account()) {
                    notify::new_mail(&ctx, &account, &report.notify).await;
                }
            }
            if req.folder.is_none() || row.last_sync_at.is_none() {
                crate::tenant::accounts::auto_pull_signature(&ctx, &id).await;
            }
        }
        Some(Err(SyncError::Auth(msg))) => {
            st.errors += 1;
            st.retry_at = now + 6 * 3600 * 1000;
            set_status(&ctx, &id, AccountStatus::AuthError { message: msg });
        }
        Some(Err(SyncError::NotReady(msg))) => {
            set_status(&ctx, &id, AccountStatus::AuthError { message: msg });
        }
        Some(Err(e)) => {
            st.errors += 1;
            st.retry_at = now + backoff_ms(st.errors - 1);
            log::warn!("sync {id} failed ({} in a row): {e}", st.errors);
            if st.errors >= 2 || row.last_sync_at.is_none() {
                set_status(&ctx, &id, AccountStatus::Error { message: e.to_string() });
            }
        }
        None => {
            // Hard deadline hit: progress so far is committed; continue next pass.
            let _ = ctx.store.set_last_sync(&id, now, false);
        }
    }
    let _ = ctx.store.save_sync_state(&st);
    if ctx.end_sync(&id) {
        // Another trigger (e.g. IDLE) arrived during this pass: run again.
        let c = ctx.clone();
        let mut again = req.clone();
        again.accounts = Some(vec![id]);
        again.manual = true;
        again.deadline = now_ms() + ctx.env.cfg.sync.pass_budget_ms;
        ctx.spawn(async move { run_pass(c, again).await });
    }
}

async fn sync_account_inner(
    ctx: &Rc<TenantCtx>,
    row: &AccountRow,
    req: &SyncRequest,
) -> Option<Result<SyncReport, SyncError>> {
    let Some(account) = row.account() else {
        return Some(Err(SyncError::Internal("corrupt account row".into())));
    };
    let creds = match session::load_creds(ctx, row) {
        Ok(c) => c,
        Err(e) => return Some(Err(e)),
    };
    if row.last_sync_at.is_none() {
        set_status(ctx, &account.id, AccountStatus::Syncing);
    }
    let remaining = req.deadline - now_ms();
    if remaining <= 1_000 {
        return None;
    }
    let provider = providers::for_account(&account);
    ctx.env
        .with_timeout(remaining, provider.sync(ctx, &account, &creds, req))
        .await
}

/// Format a Unix-ms timestamp as an IMAP date (`1-Jan-2026`).
pub fn imap_date(ms: i64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{d}-{}-{y}", MONTHS[(m - 1) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imap_dates() {
        assert_eq!(imap_date(0), "1-Jan-1970");
        assert_eq!(imap_date(951_782_400_000), "29-Feb-2000");
        assert_eq!(imap_date(1_764_374_400_000), "29-Nov-2025");
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff_ms(0), 60_000);
        assert_eq!(backoff_ms(1), 120_000);
        assert_eq!(backoff_ms(10), 3_600_000);
    }
}
