//! Message reads: pages (with on-demand older fetch), full message bodies
//! (fetched once, cached LRU), attachments, threads and search.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use futures_util::stream::{self, StreamExt};
use serde::Deserialize;
use wireshock_mail::{mime, MailError};
use wireshock_types::*;

use super::search;
use super::store::{FolderRow, MsgRow, SqlResult};
use super::TenantCtx;
use crate::error::{ApiErr, ApiResult};
use crate::http::{Response, EVENT_STREAM};
use crate::platform::SqlValue as V;
use crate::sync::{self, session, SyncError};
use crate::util::now_ms;

const FETCH_TIMEOUT_MS: i64 = 20_000;

/// Parse a raw message, cache its `MessageDetail`, and index the body text.
pub fn store_detail(ctx: &TenantCtx, row: &MsgRow, raw: &[u8]) -> SqlResult<MessageDetail> {
    let p = mime::parse_message(raw);
    let detail = MessageDetail {
        summary: row.summary(),
        message_id_header: p.headers.message_id.clone(),
        in_reply_to: p.headers.in_reply_to.clone(),
        references: p.headers.references.clone(),
        reply_to: p.headers.reply_to.clone(),
        bcc: p.headers.bcc.clone(),
        text: p.text.clone(),
        html: p.html.clone(),
        attachments: p.attachments.clone(),
        list_unsubscribe: p.headers.list_unsubscribe.clone(),
    };
    let json = serde_json::to_string(&detail).unwrap_or_default();
    ctx.store.put_body(row.id, &json, raw.len())?;
    let body_text = p
        .text
        .clone()
        .unwrap_or_else(|| p.html.as_deref().map(|h| mime::snippet(h, true)).unwrap_or_default());
    ctx.store.fts_reindex(row, &body_text)?;
    if row.snippet.is_empty() && !p.snippet.is_empty() {
        let seq = ctx.store.next_seq()?;
        ctx.store
            .exec("UPDATE messages SET snippet = ?, seq = ? WHERE id = ?", crate::p![&p.snippet, seq, row.id])?;
    }
    Ok(detail)
}

/// Download the raw RFC 822 message from the server.
pub async fn fetch_raw(ctx: &TenantCtx, row: &MsgRow) -> ApiResult<Vec<u8>> {
    let arow = ctx
        .store
        .account_row(&row.account_id)?
        .ok_or_else(|| ApiErr::not_found("Account"))?;
    let account = arow.account().ok_or_else(|| ApiErr::internal("corrupt account"))?;
    let creds = session::load_creds(ctx, &arow)?;
    let fut = async {
        match account.protocol {
            Protocol::Imap => {
                if row.uid <= 0 {
                    return Err(SyncError::Net("This message is being moved; try again in a moment".into()));
                }
                let folder = ctx
                    .store
                    .folder(row.folder_id)?
                    .ok_or_else(|| SyncError::Internal("folder missing".into()))?;
                let mut c = session::open_imap(ctx, &account, &creds).await?;
                let selected = c.select(&folder.raw_path, true, None).await?;
                if let (Some(cached), Some(current)) = (folder.uid_validity, selected.uid_validity) {
                    if cached != i64::from(current) {
                        return Err(SyncError::Net("The mail folder changed. Sync and try again.".into()));
                    }
                }
                let raw = c.fetch_raw(row.uid as u32).await?;
                let _ = c.logout().await;
                if raw.is_empty() {
                    return Err(SyncError::Net("Message no longer exists on the server".into()));
                }
                Ok(raw)
            }
            Protocol::Pop3 => {
                let uidl = row
                    .pop_uidl
                    .as_deref()
                    .ok_or_else(|| SyncError::Internal("missing UIDL".into()))?;
                sync::pop3::retrieve(ctx, &account, &creds, uidl).await
            }
        }
    };
    match ctx.env.with_timeout(FETCH_TIMEOUT_MS, fut).await {
        Some(r) => r.map_err(ApiErr::from),
        None => Err(ApiErr::connection_failed("Mail server timed out")),
    }
}

pub async fn detail(ctx: &TenantCtx, id: i64) -> ApiResult<MessageDetail> {
    let row = ctx.store.message(id)?.ok_or_else(|| ApiErr::not_found("Message"))?;
    if let Some(json) = ctx.store.body(id)? {
        if let Ok(mut d) = serde_json::from_str::<MessageDetail>(&json) {
            d.summary = row.summary();
            return Ok(d);
        }
    }
    let raw = fetch_raw(ctx, &row).await?;
    // Row may have changed (flags) while we were fetching.
    let row = ctx.store.message(id)?.unwrap_or(row);
    let d = store_detail(ctx, &row, &raw)?;
    ctx.store.evict_bodies(ctx.cache_cap())?;
    Ok(d)
}

fn content_disposition(kind: &str, filename: &str) -> String {
    let ascii: String = filename
        .chars()
        .map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' })
        .collect();
    format!(
        "{kind}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        crate::util::url_encode(filename)
    )
}

pub async fn attachment(ctx: &TenantCtx, id: i64, part_id: &str, inline: bool) -> ApiResult<Response> {
    let row = ctx.store.message(id)?.ok_or_else(|| ApiErr::not_found("Message"))?;
    let raw = fetch_raw(ctx, &row).await?;
    let (filename, mime_type, bytes) =
        mime::extract_part(&raw, part_id).ok_or_else(|| ApiErr::not_found("Attachment"))?;
    let mime_type = mime_type.to_ascii_lowercase();
    // Only passive image types may render inline; everything else downloads.
    let inline_ok = inline
        && matches!(
            mime_type.as_str(),
            "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/avif" | "image/bmp"
        );
    let filename = if filename.is_empty() { format!("attachment-{part_id}") } else { filename };
    let mut resp = Response::new(200, bytes);
    resp.set_header(
        "content-type",
        if mime_type.contains('/') && !mime_type.contains(['\r', '\n']) { &mime_type } else { "application/octet-stream" },
    );
    resp.set_header(
        "content-disposition",
        &content_disposition(if inline_ok { "inline" } else { "attachment" }, &filename),
    );
    resp.set_header("cache-control", "private, max-age=86400");
    resp.set_header("content-security-policy", "default-src 'none'; sandbox");
    Ok(resp)
}

/// Gmail exposes one message in several folders (INBOX + All Mail …):
/// collapse duplicates by Message-ID, preferring non-"All" folders.
fn dedupe(ctx: &TenantCtx, rows: Vec<MsgRow>) -> Vec<MsgRow> {
    #[derive(Deserialize)]
    struct R {
        id: i64,
    }
    let all_folders: HashSet<i64> = ctx
        .store
        .rows::<R>("SELECT id FROM folders WHERE role = 'all'", crate::p![])
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.id)
        .collect();
    if all_folders.is_empty() {
        return rows;
    }
    let mut best: HashMap<(String, String), usize> = HashMap::new();
    let mut keep = vec![true; rows.len()];
    for (i, r) in rows.iter().enumerate() {
        let Some(mid) = &r.message_id_hdr else { continue };
        let key = (r.account_id.clone(), mid.clone());
        match best.get(&key) {
            None => {
                best.insert(key, i);
            }
            Some(&j) => {
                let i_all = all_folders.contains(&r.folder_id);
                let j_all = all_folders.contains(&rows[j].folder_id);
                if j_all && !i_all {
                    keep[j] = false;
                    best.insert(key, i);
                } else {
                    keep[i] = false;
                }
            }
        }
    }
    rows.into_iter().zip(keep).filter(|(_, k)| *k).map(|(r, _)| r).collect()
}

fn folder_needs_refresh(ctx: &TenantCtx, f: &FolderRow) -> bool {
    let interval = if f.role() == FolderRole::Inbox { 60_000 } else { 120_000 };
    f.selectable != 0 && f.last_synced_at < now_ms() - interval && ctx.store.account_row(&f.account_id).ok().flatten().is_some()
}

pub async fn page(ctx: &Rc<TenantCtx>, q: &HashMap<String, String>) -> ApiResult<MessagePage> {
    let limit = q.get("limit").and_then(|l| l.parse::<usize>().ok()).unwrap_or(50).clamp(1, 200);
    let before = q.get("before").and_then(|b| b.parse::<i64>().ok());
    let mut rows;
    if let Some(fid) = q.get("folder_id") {
        let fid: i64 = fid.parse().map_err(|_| ApiErr::bad_request("folder_id must be an integer"))?;
        let folder = ctx.store.folder(fid)?.ok_or_else(|| ApiErr::not_found("Folder"))?;
        rows = ctx.store.page("folder_id = ?", crate::p![fid], before, limit + 1)?;

        let account = ctx.store.account_row(&folder.account_id)?.and_then(|r| r.account());
        let is_imap = account.as_ref().map(|a| a.protocol == Protocol::Imap).unwrap_or(false);
        if rows.len() <= limit && before.is_some() && is_imap && folder.initial_done != 0 && folder.oldest_reached == 0 {
            if let (Some(account), Some(arow)) = (account, ctx.store.account_row(&folder.account_id)?) {
                let creds = session::load_creds(ctx, &arow)?;
                let want = limit + 1 - rows.len();
                let deadline = now_ms() + 12_000;
                match ctx.env.with_timeout(
                    15_000,
                    sync::imap::fetch_older(ctx, &account, &creds, &folder, want.max(25), deadline),
                )
                .await
                {
                    Some(Ok(n)) if n > 0 => {
                        rows = ctx.store.page("folder_id = ?", crate::p![fid], before, limit + 1)?;
                        ctx.broadcast_changed();
                    }
                    Some(Err(e)) => log::warn!("older page fetch failed: {e}"),
                    _ => {}
                }
            }
        }
        if before.is_none() && folder_needs_refresh(ctx, &folder) {
            let c = ctx.clone();
            let req = sync::SyncRequest::folder(ctx, &folder.account_id, folder.id);
            ctx.spawn(async move { sync::run_pass(c, req).await });
        }
    } else {
        let view = q.get("view").map(String::as_str).unwrap_or("unified_inbox");
        let mut cond = match view {
            "unified_inbox" => "folder_id IN (SELECT id FROM folders WHERE role = 'inbox')".to_string(),
            "pinned" => "flagged = 1 AND folder_id NOT IN (SELECT id FROM folders WHERE role IN ('trash', 'spam'))".to_string(),
            "unread" => "seen = 0 AND folder_id IN (SELECT id FROM folders WHERE role = 'inbox')".to_string(),
            _ => return Err(ApiErr::bad_request("Unknown view")),
        };
        let mut params: Vec<V> = vec![];
        if let Some(acc) = q.get("account_id") {
            cond.push_str(" AND account_id = ?");
            params.push(V::Text(acc.clone()));
        }
        rows = ctx.store.page(&cond, params, before, limit + 1)?;
        if view == "pinned" {
            rows = dedupe(ctx, rows);
        }
    }
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next_before = if more { rows.last().map(|r| r.date) } else { None };
    Ok(MessagePage {
        messages: rows.iter().map(MsgRow::summary).collect(),
        next_before,
    })
}

pub fn thread(ctx: &TenantCtx, thread_id: &str) -> ApiResult<Thread> {
    let rows: Vec<MsgRow> = ctx.store.rows(
        "SELECT * FROM messages WHERE thread_id = ? ORDER BY date ASC, id ASC LIMIT 500",
        crate::p![thread_id],
    )?;
    if rows.is_empty() {
        return Err(ApiErr::not_found("Thread"));
    }
    let rows = dedupe(ctx, rows);
    Ok(Thread {
        thread_id: thread_id.to_string(),
        messages: rows.iter().map(MsgRow::summary).collect(),
    })
}

fn search_text(q: &HashMap<String, String>) -> ApiResult<&str> {
    let text = q.get("q").map(String::as_str).unwrap_or("").trim();
    if text.len() > 2048 || text.chars().any(|c| c.is_control() && !c.is_whitespace()) {
        return Err(ApiErr::bad_request("Invalid search query"));
    }
    Ok(text)
}

pub fn search_stream(ctx: &Rc<TenantCtx>, q: &HashMap<String, String>) -> ApiResult<Response> {
    search_text(q)?;
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let q = q.clone();
    let tenant = ctx.clone();
    ctx.spawn(async move {
        let send = |done, results| {
            let json = serde_json::to_string(&SearchUpdate { done, results }).map_err(std::io::Error::other)?;
            Ok(format!("data: {json}\n\n").into_bytes())
        };
        let publish = |results| { let _ = tx.try_send(send(false, results)); };
        let search = search(&tenant, &q, Some(&publish));
        let closed = tx.closed();
        futures_util::pin_mut!(search, closed);
        match futures_util::future::select(search, closed).await {
            futures_util::future::Either::Left((result, _)) => {
                let event = result.map_err(|e| std::io::Error::other(e.to_string())).and_then(|results| send(true, results));
                let _ = tx.send(event).await;
            }
            futures_util::future::Either::Right(_) => {}
        }
    });
    let mut response = Response::new(200, Vec::new());
    response.set_header("content-type", EVENT_STREAM);
    response.set_header("cache-control", "no-store, no-transform");
    response.stream = Some(Box::pin(stream::unfold(rx, |mut rx| async {
        rx.recv().await.map(|event| (event, rx))
    })));
    Ok(response)
}

pub async fn search(
    ctx: &TenantCtx,
    q: &HashMap<String, String>,
    publish: Option<&dyn Fn(SearchResults)>,
) -> ApiResult<SearchResults> {
    let text = search_text(q)?;
    let limit = q.get("limit").and_then(|l| l.parse::<usize>().ok()).unwrap_or(50).clamp(1, 200);
    let account_id = q.get("account_id").filter(|a| !a.is_empty()).map(String::as_str);
    let parsed = search::parse(text);
    let live = q.get("scope").is_some_and(|s| s == "server");
    let mut rows = vec![];
    let mut incomplete = false;
    let cached = if let Some(publish) = publish {
        let rows = search_cached(ctx, &parsed, account_id, limit).unwrap_or_default();
        if !rows.is_empty() {
            publish(search_snapshot(ctx, rows.clone(), limit, false));
        }
        rows
    } else {
        Vec::new()
    };
    let publish_batch = |rows: &[MsgRow]| {
        if let Some(publish) = publish {
            let mut snapshot = rows.to_vec();
            snapshot.extend(cached.iter().cloned());
            publish(search_snapshot(ctx, snapshot, limit, false));
        }
    };
    if live && !text.is_empty() {
        let terms = search::imap_terms(text);
        let terms: Vec<_> = terms.iter().map(|(key, value)| (*key, value.as_str())).collect();
        let mut keys = Vec::new();
        if let Some(unread) = parsed.unread {
            keys.push(if unread { "UNSEEN" } else { "SEEN" });
        }
        if let Some(flagged) = parsed.flagged {
            keys.push(if flagged { "FLAGGED" } else { "UNFLAGGED" });
        }
        if keys.is_empty() && terms.is_empty() {
            if parsed.has_attachment.is_none() {
                return Ok(SearchResults { messages: vec![], incomplete: false });
            }
            keys.push("ALL");
        }
        let criteria = ImapSearch {
            keys: keys.join(" "),
            terms: &terms,
            gmail_query: search::gmail_query(text),
            attachment: parsed.has_attachment,
            limit,
            publish: publish.map(|_| &publish_batch as &dyn Fn(&[MsgRow])),
        };
        let accounts = ctx.store.account_rows()?.into_iter()
            .filter(|row| account_id.is_none_or(|id| id == row.id));
        let results = RefCell::new(&mut rows);
        let mut searches = stream::iter(accounts).map(|row| {
            let (criteria, results) = (&criteria, &results);
            async move {
                let Some(account) = row.account() else { return Ok(false) };
                if account.protocol != Protocol::Imap {
                    return Ok(false);
                }
                search_account(ctx, &row, &account, criteria, results).await
            }
        }).buffer_unordered(3);
        let work = async {
            while let Some(result) = searches.next().await {
                match result {
                    Ok(complete) => incomplete |= !complete,
                    Err(e) => {
                        log::warn!("IMAP search failed: {e}");
                        incomplete = true;
                    }
                }
            }
        };
        if ctx.env.with_timeout(FETCH_TIMEOUT_MS, work).await.is_none() {
            incomplete = true;
        }
    }
    if !live || incomplete {
        rows.extend(search_cached(ctx, &parsed, account_id, limit)?);
    }
    Ok(search_snapshot(ctx, rows, limit, incomplete))
}

fn search_snapshot(ctx: &TenantCtx, mut rows: Vec<MsgRow>, limit: usize, incomplete: bool) -> SearchResults {
    rows.sort_by_key(|row| std::cmp::Reverse((row.date, row.id)));
    let mut seen = HashSet::new();
    rows.retain(|row| seen.insert(row.id));
    let mut rows = dedupe(ctx, rows);
    rows.truncate(limit);
    SearchResults {
        messages: rows.iter().map(MsgRow::summary).collect(),
        incomplete,
    }
}

struct ImapSearch<'a> {
    keys: String,
    terms: &'a [(&'a str, &'a str)],
    gmail_query: String,
    attachment: Option<bool>,
    limit: usize,
    publish: Option<&'a dyn Fn(&[MsgRow])>,
}

async fn search_account(
    ctx: &TenantCtx,
    row: &super::store::AccountRow,
    account: &Account,
    criteria: &ImapSearch<'_>,
    results: &RefCell<&mut Vec<MsgRow>>,
) -> Result<bool, SyncError> {
    let creds = session::load_creds(ctx, row)?;
    let mut client = session::open_imap(ctx, account, &creds).await?;
    let gmail = client.capabilities().has("X-GM-EXT-1");
    sync::imap::negotiate(&mut client).await;
    let mut folders = sync::imap::list_folders(ctx, &mut client, account, false).await?;
    folders.sort_by_key(|folder| match folder.role() {
        FolderRole::All if gmail => 0,
        FolderRole::Inbox => 1,
        FolderRole::Archive | FolderRole::Sent | FolderRole::Drafts => 2,
        _ => 3,
    });
    let mut complete = !folders.is_empty();
    let mut covered_by_all_mail = false;
    for folder in folders {
        let role = folder.role();
        if folder.selectable == 0
            || matches!(role, FolderRole::Trash | FolderRole::Spam)
            || (covered_by_all_mail && role != FolderRole::Drafts)
        {
            continue;
        }
        let search = async {
            let selected = client.select(&folder.raw_path, true, None).await?;
            let Some(validity) = selected.uid_validity.map(i64::from) else {
                return Ok::<bool, SyncError>(false);
            };
            let mut attachment = criteria.attachment;
            let limit = criteria.limit;
            let uids = if gmail {
                match client.uid_search_terms("", &[("X-GM-RAW", &criteria.gmail_query)]).await {
                    Ok(uids) => {
                        // Gmail's index evaluates attachment operators as part of the query.
                        attachment = None;
                        uids
                    }
                    Err(MailError::Server(_)) =>
                        client.uid_search_terms(&criteria.keys, criteria.terms).await?,
                    Err(e) => return Err(e.into()),
                }
            } else {
                client.uid_search_terms(&criteria.keys, criteria.terms).await?
            };
            let cap = if attachment.is_some() { limit.max(100) * 4 } else { limit };
            let mut count = 0;
            let newest: Vec<_> = uids.iter().rev().take(cap).copied().collect();
            let batch_size = if criteria.publish.is_some() { 20 } else { 50 };
            for batch in newest.chunks(batch_size) {
                let mut fetched = client.fetch_summaries(&wireshock_mail::imap::UidSet(batch.to_vec())).await?;
                fetched.retain(|message| attachment.is_none_or(|want| want == message.has_attachments));
                fetched.sort_by_key(|message| std::cmp::Reverse(message.uid));
                fetched.truncate(limit - count);
                let previews = if criteria.publish.is_some() {
                    HashMap::new()
                } else {
                    sync::imap::fetch_previews(&mut client, &fetched).await
                };
                // Validate against the current row after the network awaits, since sync may
                // have deleted the folder or replaced its UID namespace in the meantime.
                let Some(current) = ctx.store.folder(folder.id)? else { return Ok(false) };
                if current.uid_validity.is_some_and(|v| v != validity)
                    || folder.uid_validity.is_some_and(|v| v != validity)
                {
                    return Ok(false);
                }
                if current.uid_validity.is_none() {
                    ctx.store.exec(
                        "UPDATE folders SET uid_validity = ? WHERE id = ?",
                        crate::p![validity, folder.id],
                    )?;
                }
                let count_before = count;
                for message in fetched {
                    let new = sync::imap::to_new_msg(account, &folder, &message, previews.get(&message.uid), true);
                    let id = ctx.store.insert_search_hit(&new)?;
                    if let Some(mut hit) = ctx.store.message(id)? {
                        // The wire flags are fresher unless an optimistic change is in flight.
                        if hit.pending_until <= now_ms() {
                            hit.seen = i64::from(new.flags.seen);
                            hit.flagged = i64::from(new.flags.flagged);
                            hit.answered = i64::from(new.flags.answered);
                            hit.draft = i64::from(new.flags.draft);
                        }
                        results.borrow_mut().push(hit);
                        count += 1;
                    }
                }
                if let Some(publish) = criteria.publish.filter(|_| count > count_before) {
                    publish(&results.borrow());
                }
                if count >= limit {
                    return Ok(true);
                }
            }
            Ok(attachment.is_none() || uids.len() <= cap)
        };
        match search.await {
            Ok(done) => {
                complete &= done;
                covered_by_all_mail |= gmail && role == FolderRole::All && done;
            }
            Err(e) => {
                log::warn!("IMAP folder search failed: {e}");
                complete = false;
            }
        }
    }
    let _ = client.logout().await;
    Ok(complete)
}

fn search_cached(
    ctx: &TenantCtx,
    parsed: &search::ParsedQuery,
    account_id: Option<&str>,
    limit: usize,
) -> ApiResult<Vec<MsgRow>> {
    if parsed.fts.is_none() && parsed.unread.is_none() && parsed.flagged.is_none() && parsed.has_attachment.is_none() {
        return Ok(vec![]);
    }
    let mut params: Vec<V> = vec![];
    let mut sql = match &parsed.fts {
        Some(expr) => {
            params.push(V::Text(expr.clone()));
            "SELECT m.* FROM messages_fts JOIN messages m ON m.id = messages_fts.rowid WHERE messages_fts MATCH ?".to_string()
        }
        None => "SELECT m.* FROM messages m WHERE 1 = 1".to_string(),
    };
    sql.push_str(" AND m.on_demand < 2 AND m.folder_id NOT IN (SELECT id FROM folders WHERE role IN ('trash', 'spam'))");
    for (column, value) in [("seen", parsed.unread.map(|unread| !unread)), ("flagged", parsed.flagged), ("has_attachments", parsed.has_attachment)] {
        if let Some(value) = value {
            sql.push_str(&format!(" AND m.{column} = ?"));
            params.push(V::Integer(i64::from(value)));
        }
    }
    if let Some(acc) = account_id {
        sql.push_str(" AND m.account_id = ?");
        params.push(V::Text(acc.to_string()));
    }
    sql.push_str(" ORDER BY m.date DESC LIMIT ?");
    params.push(V::Integer((limit * 2) as i64));
    Ok(ctx.store.rows(&sql, params)?)
}
