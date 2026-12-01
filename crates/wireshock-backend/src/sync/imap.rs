//! IMAP incremental sync (CONDSTORE / QRESYNC / UIDNEXT), Gmail aware.

use std::collections::{HashMap, HashSet};

use wireshock_mail::imap::{self as mimap, FetchedMessage, UidSet};
use wireshock_mail::{mime, MailError};
use wireshock_types::{Account, AccountCredentials, Address, Flags, FolderRole};

use super::{imap_date, session, SyncError, SyncReport, SyncRequest};
use crate::platform::SqlError;
use crate::tenant::store::{FolderRow, NewMsg};
use crate::tenant::{messages, TenantCtx};
use crate::util::now_ms;

const FETCH_BATCH: usize = 100;
const PREVIEW_BYTES: u32 = 2048;
const INITIAL_WINDOW_MS: i64 = 60 * 24 * 3600 * 1000;
const MIN_INITIAL: usize = 100;
const FLAG_SCAN_CAP: usize = 300;
const LIST_INTERVAL_MS: i64 = 3600 * 1000;
const IMPORTANT_INTERVAL_MS: i64 = 5 * 60 * 1000;
const OTHER_INTERVAL_MS: i64 = 30 * 60 * 1000;
const OTHER_PER_PASS: usize = 8;
const PREFETCH_PER_PASS: usize = 5;
const PREFETCH_NEWEST: i64 = 50;

pub type Client = crate::net::Imap;

pub struct Caps {
    pub condstore: bool,
    pub qresync: bool,
}

/// Map IMAP system flags.
pub fn flags_from(raw: &[String]) -> Flags {
    let has = |f: &str| raw.iter().any(|x| x.eq_ignore_ascii_case(f));
    Flags {
        seen: has("\\Seen"),
        flagged: has("\\Flagged"),
        answered: has("\\Answered"),
        draft: has("\\Draft"),
    }
}

pub async fn negotiate(c: &mut Client) -> Caps {
    let caps = c.capabilities().clone();
    let mut condstore = caps.has("CONDSTORE");
    let mut qresync = false;
    if caps.has("QRESYNC") && caps.has("ENABLE") {
        if let Ok(enabled) = c.enable(&["QRESYNC"]).await {
            qresync = enabled.iter().any(|e| e.eq_ignore_ascii_case("QRESYNC"));
            condstore |= qresync;
        }
    } else if condstore && caps.has("ENABLE") {
        let _ = c.enable(&["CONDSTORE"]).await;
    }
    Caps { condstore, qresync }
}

/// LIST folders, recording their identity so results can be opened later.
pub async fn list_folders(
    ctx: &TenantCtx,
    c: &mut Client,
    account: &Account,
    reconcile: bool,
) -> Result<Vec<FolderRow>, SyncError> {
    let boxes = c.list().await?;
    if ctx.store.account_row(&account.id)?.is_none() {
        return Err(SyncError::NotReady("Account was removed".into()));
    }
    let mut seen = HashSet::new();
    for b in &boxes {
        let role = mimap::folder_role(b);
        let name = match &b.delimiter {
            Some(d) if !d.is_empty() => b.name.rsplit(d.as_str()).next().unwrap_or(&b.name).to_string(),
            _ => b.name.clone(),
        };
        let name = if role == FolderRole::Inbox { "Inbox".to_string() } else { name };
        ctx.store.upsert_folder(
            &account.id,
            &b.name,
            &b.raw_name,
            &name,
            b.delimiter.as_deref(),
            role,
            b.selectable(),
        )?;
        seen.insert(b.raw_name.clone());
    }
    let mut folders = Vec::new();
    for folder in ctx.store.folders(&account.id)? {
        if seen.contains(&folder.raw_path) {
            folders.push(folder);
        } else if reconcile && !boxes.is_empty() {
            ctx.store.delete_folder(folder.id)?;
        }
    }
    Ok(folders)
}

fn plan_folders(folders: &[FolderRow], req: &SyncRequest, now: i64) -> Vec<FolderRow> {
    if let Some(id) = req.folder {
        return folders.iter().filter(|f| f.id == id && f.selectable != 0).cloned().collect();
    }
    let mut inbox = vec![];
    let mut important = vec![];
    let mut other = vec![];
    for f in folders.iter().filter(|f| f.selectable != 0) {
        match f.role() {
            FolderRole::Inbox => inbox.push(f.clone()),
            FolderRole::Sent | FolderRole::Drafts | FolderRole::Archive | FolderRole::All | FolderRole::Trash | FolderRole::Spam => {
                let interval = if req.manual { 60_000 } else { IMPORTANT_INTERVAL_MS };
                if f.last_synced_at < now - interval || f.initial_done == 0 {
                    important.push(f.clone())
                }
            }
            FolderRole::Other => {
                if f.last_synced_at < now - OTHER_INTERVAL_MS {
                    other.push(f.clone())
                }
            }
        }
    }
    important.sort_by_key(|f| f.last_synced_at);
    other.sort_by_key(|f| f.last_synced_at);
    other.truncate(OTHER_PER_PASS);
    inbox.into_iter().chain(important).chain(other).collect()
}

pub async fn sync_account(
    ctx: &TenantCtx,
    account: &Account,
    creds: &AccountCredentials,
    req: &SyncRequest,
) -> Result<SyncReport, SyncError> {
    let soft_deadline = req.deadline - 3_000;
    let now = now_ms();
    let mut c = session::open_imap(ctx, account, creds).await?;
    let caps = negotiate(&mut c).await;

    let mut st = ctx.store.sync_state(&account.id)?;
    let mut folders = ctx.store.folders(&account.id)?;
    if folders.is_empty() || req.relist || st.last_list_at < now - LIST_INTERVAL_MS {
        let listed = list_folders(ctx, &mut c, account, true).await?;
        st.last_list_at = now;
        ctx.store.save_sync_state(&st)?;
        if !listed.is_empty() {
            folders = listed;
        }
    }

    let mut report = SyncReport::default();
    for f in plan_folders(&folders, req, now) {
        if now_ms() > soft_deadline {
            break;
        }
        match sync_folder(ctx, &mut c, account, &f, &caps, soft_deadline, &mut report).await {
            Ok(()) => {}
            // Folder-level refusal (deleted mailbox, ACL…): skip it, keep going.
            Err(MailError::Server(m)) => {
                log::warn!("skipping folder {}: {m}", f.path);
                ctx.store.touch_folder(f.id)?;
            }
            Err(e) => return Err(e.into()),
        }
    }

    if now_ms() < soft_deadline && req.folder.is_none() {
        if let Err(e) = prefetch_bodies(ctx, &mut c, account, soft_deadline).await {
            log::warn!("body prefetch failed: {e}");
        }
    }
    let _ = c.logout().await;
    Ok(report)
}

async fn sync_folder(
    ctx: &TenantCtx,
    c: &mut Client,
    account: &Account,
    folder: &FolderRow,
    caps: &Caps,
    deadline: i64,
    report: &mut SyncReport,
) -> Result<(), MailError> {
    let store = &ctx.store;
    let status = c.status(&folder.raw_path).await?;
    let server_uv = status.uid_validity.map(i64::from);
    let Some(mut f) = store.folder(folder.id).map_err(io)? else { return Ok(()) };
    if f.uid_validity.is_some() && server_uv.is_some() && f.uid_validity != server_uv {
        log::info!("UIDVALIDITY changed for {}; dropping cache", f.path);
        store.reset_folder(f.id).map_err(io)?;
        f = store.folder(f.id).map_err(io)?.unwrap_or(f);
    }
    let old_total = f.total;
    let server_next = status.uid_next.map(i64::from);
    store
        .set_folder_counts(f.id, status.unseen.map(i64::from).unwrap_or(f.unread), status.exists as i64)
        .map_err(io)?;

    let unchanged = f.initial_done != 0
        && caps.condstore
        && server_uv == f.uid_validity
        && server_next.is_some()
        && server_next == f.uid_next
        && status.highest_modseq.is_some()
        && status.highest_modseq.map(|m| m as i64) == f.highest_modseq
        && status.exists as i64 == old_total;
    if unchanged {
        store.touch_folder(f.id).map_err(io)?;
        return Ok(());
    }

    let qresync_param = match (caps.qresync, f.initial_done != 0, f.uid_validity, f.highest_modseq) {
        (true, true, Some(uv), Some(hm)) if hm > 0 => Some((uv as u32, hm as u64)),
        _ => None,
    };
    let sel = c.select(&f.raw_path, true, qresync_param).await?;
    let uv = sel.uid_validity.map(i64::from).or(server_uv);
    let uid_next = sel.uid_next.map(i64::from).or(server_next);
    let modseq = sel.highest_modseq.or(status.highest_modseq).map(|m| m as i64);

    // 1. Expunged messages.
    if qresync_param.is_some() {
        if !sel.vanished.is_empty() {
            let v: Vec<i64> = sel.vanished.iter().map(|u| *u as i64).collect();
            store.delete_uids(f.id, &v).map_err(io)?;
        }
    } else if f.initial_done != 0 && (status.exists as i64 != old_total || uid_next != f.uid_next || !caps.condstore) {
        let cached = store.folder_uids(f.id).map_err(io)?;
        if let Some(min) = cached.first() {
            let server: HashSet<u32> = c.uid_search(&format!("UID {min}:*")).await?.into_iter().collect();
            let gone: Vec<i64> = cached.iter().copied().filter(|u| !server.contains(&(*u as u32))).collect();
            if !gone.is_empty() {
                store.delete_uids(f.id, &gone).map_err(io)?;
            }
        }
    }

    // 2. New messages.
    let mut initial_done = f.initial_done != 0;
    let mut next_saved = f.uid_next;
    if !initial_done {
        let since = imap_date(now_ms() - INITIAL_WINDOW_MS);
        let mut uids = c.uid_search(&format!("SINCE {since}")).await?;
        if uids.len() < MIN_INITIAL {
            uids = c.uid_search("ALL").await?;
        }
        uids.sort_unstable();
        let cap = f.cache_cap();
        let start = uids.len().saturating_sub(cap);
        let cached: HashSet<i64> = store.folder_uids(f.id).map_err(io)?.into_iter().collect();
        let mut missing: Vec<u32> = uids[start..]
            .iter()
            .copied()
            .filter(|u| !cached.contains(&(*u as i64)) && !ctx.is_uid_removed(f.id, *u))
            .collect();
        missing.reverse(); // newest first so the inbox fills top-down
        let fetched = fetch_insert(ctx, c, account, &f, &missing, false, false, deadline, report).await?;
        if fetched == missing.len() {
            initial_done = true;
            next_saved = uid_next;
        }
    } else if let Some(from) = f.uid_next {
        if uid_next.map(|n| n > from).unwrap_or(true) {
            let mut uids: Vec<u32> = c
                .uid_search(&format!("UID {from}:*"))
                .await?
                .into_iter()
                .filter(|u| *u as i64 >= from && !ctx.is_uid_removed(f.id, *u))
                .collect();
            uids.sort_unstable();
            let fetched = fetch_insert(ctx, c, account, &f, &uids, true, false, deadline, report).await?;
            next_saved = if fetched == uids.len() {
                uid_next.or_else(|| uids.last().map(|u| *u as i64 + 1)).or(Some(from))
            } else {
                if fetched > 0 { Some(uids[fetched - 1] as i64 + 1) } else { Some(from) }
            };
        }
    } else {
        next_saved = uid_next;
    }

    // 3. Flag changes on cached messages.
    if f.initial_done != 0 {
        let updates = match (caps.condstore, f.highest_modseq) {
            (true, Some(hm)) if hm > 0 => c.fetch_flags_changed_since(hm as u64).await?,
            _ => {
                let cached = store.folder_uids(f.id).map_err(io)?;
                let newest: Vec<u32> = cached.iter().rev().take(FLAG_SCAN_CAP).map(|u| *u as u32).collect();
                if newest.is_empty() {
                    vec![]
                } else {
                    c.fetch_flags(&UidSet(newest)).await?
                }
            }
        };
        for u in updates {
            store
                .apply_server_flags(f.id, u.uid as i64, flags_from(&u.flags), u.modseq)
                .map_err(io)?;
        }
    }

    store.save_folder_sync(f.id, uv, next_saved, modseq, initial_done).map_err(io)?;
    if let Some(fresh) = store.folder(f.id).map_err(io)? {
        store.enforce_cap(&fresh).map_err(io)?;
    }
    // Pending-move placeholders that were never adopted (no Message-ID match).
    store
        .delete_messages_where("folder_id = ? AND uid < 0 AND pending_until < ?", crate::p![f.id, now_ms() - 600_000])
        .map_err(io)?;
    Ok(())
}

fn io(e: SqlError) -> MailError {
    MailError::Io(std::io::Error::other(e.to_string()))
}

/// Build a cache row from a FETCH result.
pub fn to_new_msg(account: &Account, folder: &FolderRow, m: &FetchedMessage, preview: Option<&Vec<u8>>, on_demand: bool) -> NewMsg {
    let h = mime::parse_headers(&m.header);
    let snippet = preview
        .map(|b| mime::decode_preview(b, m.text_encoding.as_deref(), m.text_charset.as_deref(), m.text_is_html))
        .unwrap_or_default();
    NewMsg {
        account_id: account.id.clone(),
        folder_id: folder.id,
        uid: m.uid as i64,
        pop_uidl: None,
        thread_id: mime::thread_key(&h, m.gm_thrid),
        message_id_hdr: h.message_id.clone(),
        from: h
            .from
            .clone()
            .or_else(|| h.sender.clone())
            .unwrap_or(Address { name: None, email: String::new() }),
        to: h.to.clone(),
        cc: h.cc.clone(),
        subject: h.subject.clone(),
        snippet,
        date: m.internal_date.or(h.date).unwrap_or_else(now_ms),
        flags: flags_from(&m.flags),
        has_attachments: m.has_attachments,
        category: mime::categorize_raw(&m.header),
        size: m.size,
        modseq: m.modseq,
        on_demand,
    }
}

/// Fetch summaries + previews for `uids` in batches and insert them.
/// Returns how many UIDs were processed before the deadline.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_insert(
    ctx: &TenantCtx,
    c: &mut Client,
    account: &Account,
    folder: &FolderRow,
    uids: &[u32],
    notify: bool,
    on_demand: bool,
    deadline: i64,
    report: &mut SyncReport,
) -> Result<usize, MailError> {
    let mut done = 0;
    let recent = now_ms() - 48 * 3600 * 1000;
    let sender_rules = ctx.store.sender_categories().unwrap_or_default();
    for batch in uids.chunks(FETCH_BATCH) {
        if now_ms() > deadline {
            break;
        }
        let fetched = c.fetch_summaries(&UidSet(batch.to_vec())).await?;
        let previews = fetch_previews(c, &fetched).await;
        let settings = ctx.store.settings().map_err(io)?;
        let arriving = notify && folder.role() == FolderRole::Inbox;
        let auto_enabled = arriving && settings.inbox_grouping.automatic.is_some();
        let auto_tag = arriving && settings.tags.automatic.is_some();
        for m in &fetched {
            if ctx.is_uid_removed(folder.id, m.uid) {
                continue;
            }
            let mut row = to_new_msg(account, folder, m, previews.get(&m.uid), on_demand);
            let rule = sender_rules.get(&row.from.email.trim().to_ascii_lowercase());
            if let Some(&cat) = rule {
                row.category = cat;
            }
            let decide = auto_enabled && rule.is_none();
            let (id, created) = ctx.store.insert_synced_message(&row, decide, auto_tag).map_err(io)?;
            if created {
                report.inserted += 1;
                if notify && folder.role() == FolderRole::Inbox && !row.flags.seen && row.date > recent {
                    report.notify.push(id);
                }
            }
        }
        done += batch.len();
    }
    Ok(done)
}

pub async fn fetch_previews(c: &mut Client, messages: &[FetchedMessage]) -> HashMap<u32, Vec<u8>> {
    let items: Vec<(u32, String)> = messages
        .iter()
        .filter_map(|m| m.text_section.clone().map(|section| (m.uid, section)))
        .collect();
    if items.is_empty() {
        HashMap::new()
    } else {
        c.fetch_previews(&items, PREVIEW_BYTES).await.unwrap_or_default().into_iter().collect()
    }
}

/// Prefetch bodies of the newest inbox messages so opening them is instant.
async fn prefetch_bodies(ctx: &TenantCtx, c: &mut Client, account: &Account, deadline: i64) -> Result<(), MailError> {
    let Some(inbox) = ctx.store.folder_by_role(&account.id, FolderRole::Inbox).map_err(io)? else {
        return Ok(());
    };
    #[derive(serde::Deserialize)]
    struct R {
        id: i64,
    }
    let ids: Vec<i64> = ctx
        .store
        .rows::<R>(
            "SELECT id FROM (SELECT id, uid FROM messages WHERE folder_id = ? AND uid > 0 AND size < 2000000
                             ORDER BY date DESC LIMIT ?)
             WHERE id NOT IN (SELECT message_id FROM bodies) LIMIT ?",
            crate::p![inbox.id, PREFETCH_NEWEST, PREFETCH_PER_PASS as i64],
        )
        .map_err(io)?
        .into_iter()
        .map(|r| r.id)
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    c.select(&inbox.raw_path, true, None).await?;
    for id in ids {
        if now_ms() > deadline {
            break;
        }
        let Some(row) = ctx.store.message(id).map_err(io)? else { continue };
        let raw = c.fetch_raw(row.uid as u32).await?;
        messages::store_detail(ctx, &row, &raw).map_err(io)?;
    }
    Ok(())
}

/// Fetch older messages beyond the cached window for a folder (on demand).
pub async fn fetch_older(
    ctx: &TenantCtx,
    account: &Account,
    creds: &AccountCredentials,
    folder: &FolderRow,
    limit: usize,
    deadline: i64,
) -> Result<usize, SyncError> {
    let mut c = session::open_imap(ctx, account, creds).await?;
    c.select(&folder.raw_path, true, None).await?;
    let min = ctx.store.oldest_page_uid(folder.id)?;
    let mut uids = match min {
        Some(m) if m > 1 => c.uid_search(&format!("UID 1:{}", m - 1)).await?,
        Some(_) => vec![],
        None => c.uid_search("ALL").await?,
    };
    if let Some(m) = min {
        uids.retain(|u| (*u as i64) < m);
    }
    // Never re-insert UIDs whose Move/Expunge is currently in-flight on IMAP.
    uids.retain(|u| !ctx.is_uid_removed(folder.id, *u));
    uids.sort_unstable();
    let start = uids.len().saturating_sub(limit);
    let mut batch: Vec<u32> = uids[start..].to_vec();
    batch.reverse();
    let mut report = SyncReport::default();
    let n = fetch_insert(ctx, &mut c, account, folder, &batch, false, true, deadline, &mut report).await?;
    if start == 0 && n == batch.len() && !ctx.has_inflight_actions(&account.id) {
        ctx.store.set_oldest_reached(folder.id, true)?;
    }
    let _ = c.logout().await;
    Ok(n)
}
