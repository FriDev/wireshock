//! IMAP IDLE watchers (RFC 2177): one long-lived connection per IMAP
//! account, parked on the INBOX, that triggers an inbox sync pass as soon as
//! the server reports new mail. Enabled by [`crate::env::SyncPolicy::idle`]
//! (native server only — on Cloudflare an open socket would keep the Durable
//! Object from hibernating).
//!
//! IDLE is re-issued every `idle_refresh_ms` (< 29 minutes) with a NOOP in
//! between; dropped connections are re-established with exponential backoff.
//! Periodic passes still cover other folders and POP3 accounts.

use std::rc::Rc;

use futures_util::future::{abortable, AbortHandle};
use wireshock_types::{Account, AccountStatus, FolderRole};

use super::{session, SyncError, SyncRequest};
use crate::providers;
use crate::tenant::TenantCtx;
use crate::util::now_ms;

const BACKOFF_MIN_MS: i64 = 5_000;
const BACKOFF_MAX_MS: i64 = 10 * 60_000;

pub struct Watcher {
    /// Connection-relevant settings; a change restarts the watcher.
    fingerprint: String,
    handle: AbortHandle,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn fingerprint(a: &Account) -> String {
    format!(
        "{}:{}:{:?}|{}|{:?}",
        a.incoming.host, a.incoming.port, a.incoming.security, a.username, a.auth_kind
    )
}

fn wants_idle(a: &Account) -> bool {
    providers::for_account(a).capabilities().idle && !matches!(a.status, AccountStatus::AuthError { .. })
}

/// Start / restart / stop watchers so they match the current accounts.
pub fn ensure(ctx: &Rc<TenantCtx>) {
    if !ctx.env.cfg.sync.idle {
        return;
    }
    let accounts: Vec<Account> = ctx.store.accounts().unwrap_or_default();
    let mut watchers = ctx.watchers();
    watchers.retain(|id, w| {
        accounts
            .iter()
            .any(|a| &a.id == id && wants_idle(a) && fingerprint(a) == w.fingerprint)
    });
    for a in accounts.iter().filter(|a| wants_idle(a)) {
        if watchers.contains_key(&a.id) {
            continue;
        }
        let (fut, handle) = abortable(run(ctx.clone(), a.id.clone()));
        watchers.insert(a.id.clone(), Watcher { fingerprint: fingerprint(a), handle });
        ctx.spawn(async move {
            let _ = fut.await;
        });
    }
}

pub fn stop(ctx: &TenantCtx, account_id: &str) {
    ctx.watchers().remove(account_id);
}

pub fn stop_all(ctx: &TenantCtx) {
    ctx.watchers().clear();
}

enum End {
    /// Server lacks IDLE or the account can't log in: give up until the
    /// account changes (periodic passes keep it in sync / report errors).
    Stop(String),
    /// Transient: reconnect after a backoff.
    Retry(String),
}

async fn run(ctx: Rc<TenantCtx>, account_id: String) {
    let mut backoff = BACKOFF_MIN_MS;
    loop {
        match session(&ctx, &account_id, &mut backoff).await {
            End::Stop(why) => {
                log::info!("IDLE watcher for {account_id} stopped: {why}");
                ctx.watchers().remove(&account_id);
                return;
            }
            End::Retry(why) => {
                log::debug!("IDLE for {account_id} interrupted ({why}); retrying in {}s", backoff / 1000);
                ctx.env.rt.sleep(backoff as u64).await;
                backoff = (backoff * 2).min(BACKOFF_MAX_MS);
            }
        }
    }
}

/// One IDLE connection; returns when it ends.
async fn session(ctx: &Rc<TenantCtx>, account_id: &str, backoff: &mut i64) -> End {
    let Some(row) = ctx.store.account_row(account_id).ok().flatten() else {
        return End::Stop("account deleted".into());
    };
    let Some(account) = row.account() else {
        return End::Stop("corrupt account".into());
    };
    if !wants_idle(&account) {
        return End::Stop("account needs attention".into());
    }
    let Some(inbox) = ctx.store.folder_by_role(account_id, FolderRole::Inbox).ok().flatten() else {
        // First sync has not listed folders yet.
        return End::Retry("inbox not synced yet".into());
    };
    let creds = match session::load_creds(ctx, &row) {
        Ok(c) => c,
        Err(e) => return End::Stop(e.to_string()),
    };
    let mut c = match ctx.env.with_timeout(30_000, session::open_imap(ctx, &account, &creds)).await {
        Some(Ok(c)) => c,
        Some(Err(SyncError::Auth(m))) | Some(Err(SyncError::NotReady(m))) => return End::Stop(m),
        Some(Err(e)) => return End::Retry(e.to_string()),
        None => return End::Retry("connect timed out".into()),
    };
    if !c.capabilities().has("IDLE") {
        let _ = c.logout().await;
        return End::Stop("server does not support IDLE".into());
    }
    if let Err(e) = c.select(&inbox.raw_path, true, None).await {
        return End::Retry(e.to_string());
    }
    *backoff = BACKOFF_MIN_MS;
    let refresh = ctx.env.cfg.sync.idle_refresh_ms.max(60_000);
    loop {
        if let Err(e) = c.idle_start().await {
            return End::Retry(format!("IDLE: {e}"));
        }
        let deadline = now_ms() + refresh;
        let mut changed = false;
        while !changed {
            let remaining = deadline - now_ms();
            if remaining <= 0 {
                break;
            }
            match ctx.env.with_timeout(remaining, c.idle_wait()).await {
                None => break, // refresh IDLE
                Some(Err(e)) => return End::Retry(e.to_string()),
                Some(Ok(())) => loop {
                    match c.idle_read().await {
                        Ok(ev) => changed |= ev.is_change(),
                        Err(e) => return End::Retry(e.to_string()),
                    }
                    if !c.idle_has_buffered() {
                        break;
                    }
                },
            }
        }
        match c.idle_done().await {
            Ok(more) => changed |= more,
            Err(e) => return End::Retry(e.to_string()),
        }
        if changed {
            log::debug!("IDLE: new activity in {account_id} inbox");
            let req = SyncRequest::folder(ctx, account_id, inbox.id);
            super::run_pass(ctx.clone(), req).await;
        } else if let Err(e) = c.noop().await {
            return End::Retry(e.to_string());
        }
    }
}
