//! POP3 sync: single INBOX folder, UIDL diff, `TOP n 30` summaries.
//! Never deletes from the server unless the user deletes.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use wireshock_mail::mime;
use wireshock_types::{Account, AccountCredentials, Address, Flags, FolderRole};

use super::{session, SyncError, SyncReport, SyncRequest};
use crate::tenant::store::NewMsg;
use crate::tenant::TenantCtx;
use crate::util::now_ms;

const TOP_LINES: u32 = 30;
const CAP: usize = 1500;

pub fn inbox_id(ctx: &TenantCtx, account: &Account) -> Result<i64, SyncError> {
    Ok(ctx
        .store
        .upsert_folder(&account.id, "INBOX", "INBOX", "Inbox", None, FolderRole::Inbox, true)?)
}

pub async fn sync_account(
    ctx: &TenantCtx,
    account: &Account,
    creds: &AccountCredentials,
    req: &SyncRequest,
) -> Result<SyncReport, SyncError> {
    let deadline = req.deadline - 3_000;
    let store = &ctx.store;
    let folder_id = inbox_id(ctx, account)?;
    let folder = store
        .folder(folder_id)?
        .ok_or_else(|| SyncError::Internal("inbox missing".into()))?;
    let initial = folder.initial_done == 0;

    let mut c = session::open_pop3(ctx, account, creds).await?;
    let uidl = c.uidl().await?;
    let sizes: HashMap<u32, u32> = c.list().await.unwrap_or_default().into_iter().collect();

    #[derive(Deserialize)]
    struct R {
        id: i64,
        pop_uidl: Option<String>,
    }
    let cached: HashMap<String, i64> = store
        .rows::<R>("SELECT id, pop_uidl FROM messages WHERE folder_id = ?", crate::p![folder_id])?
        .into_iter()
        .filter_map(|r| r.pop_uidl.map(|u| (u, r.id)))
        .collect();
    let server: HashSet<&str> = uidl.iter().map(|(_, u)| u.as_str()).collect();
    let gone: Vec<i64> = cached
        .iter()
        .filter(|(u, _)| !server.contains(u.as_str()))
        .map(|(_, id)| *id)
        .collect();
    store.delete_messages(&gone)?;

    // Newest first (highest message number), within the cache window.
    let mut fresh: Vec<&(u32, String)> = uidl.iter().filter(|(_, u)| !cached.contains_key(u)).collect();
    fresh.sort_by_key(|e| std::cmp::Reverse(e.0));
    let budget = CAP.saturating_sub(cached.len() - gone.len());
    fresh.truncate(budget);

    let mut report = SyncReport::default();
    let mut next_uid = folder.uid_next.unwrap_or(1).max(1);
    let recent = now_ms() - 48 * 3600 * 1000;
    let sender_rules = store.sender_categories().unwrap_or_default();
    let mut complete = true;
    for (num, uid) in fresh {
        if now_ms() > deadline {
            complete = false;
            break;
        }
        let top = c.top(*num, TOP_LINES).await?;
        let parsed = mime::parse_message(&top);
        let h = &parsed.headers;
        let from = h.from.clone().or_else(|| h.sender.clone()).unwrap_or(Address { name: None, email: String::new() });
        let category = sender_rules
            .get(&from.email.trim().to_ascii_lowercase()).copied();
        let settings = store.settings()?;
        let decide = !initial && category.is_none()
            && settings.inbox_grouping.automatic.is_some();
        let category = category.unwrap_or_else(|| mime::categorize_raw(&top));
        let row = NewMsg {
            account_id: account.id.clone(),
            folder_id,
            uid: next_uid,
            pop_uidl: Some(uid.clone()),
            thread_id: mime::thread_key(h, None),
            message_id_hdr: h.message_id.clone(),
            from,
            to: h.to.clone(),
            cc: h.cc.clone(),
            subject: h.subject.clone(),
            snippet: parsed.snippet.clone(),
            date: h.date.unwrap_or_else(now_ms),
            flags: Flags::default(),
            has_attachments: !parsed.attachments.is_empty(),
            category,
            size: sizes.get(num).copied().unwrap_or(top.len() as u32),
            modseq: None,
            on_demand: false,
        };
        next_uid += 1;
        let (id, created) = store.insert_synced_message(&row, decide, !initial && settings.tags.automatic.is_some())?;
        if created {
            report.inserted += 1;
            if !initial && row.date > recent {
                report.notify.push(id);
            }
        }
    }
    let _ = c.quit().await;

    let unread = store.count(
        "SELECT COUNT(*) AS n FROM messages WHERE folder_id = ? AND seen = 0",
        crate::p![folder_id],
    )?;
    store.set_folder_counts(folder_id, unread, uidl.len() as i64)?;
    store.save_folder_sync(folder_id, None, Some(next_uid), None, !initial || complete)?;
    Ok(report)
}

/// Download a full message by UIDL (for opening / attachments / delete).
pub async fn retrieve(
    ctx: &TenantCtx,
    account: &Account,
    creds: &AccountCredentials,
    uidl: &str,
) -> Result<Vec<u8>, SyncError> {
    let mut c = session::open_pop3(ctx, account, creds).await?;
    let num = c
        .uidl()
        .await?
        .into_iter()
        .find(|(_, u)| u == uidl)
        .map(|(n, _)| n)
        .ok_or_else(|| SyncError::Net("Message no longer exists on the server".into()))?;
    let raw = c.retr(num).await?;
    let _ = c.quit().await;
    Ok(raw)
}

/// Delete messages from the POP3 server by UIDL.
pub async fn delete(ctx: &TenantCtx, account: &Account, creds: &AccountCredentials, uidls: &[String]) -> Result<(), SyncError> {
    let mut c = session::open_pop3(ctx, account, creds).await?;
    let map: HashMap<String, u32> = c.uidl().await?.into_iter().map(|(n, u)| (u, n)).collect();
    for u in uidls {
        if let Some(n) = map.get(u) {
            c.dele(*n).await?;
        }
    }
    c.quit().await?;
    Ok(())
}
