//! Message reads: pages (with on-demand older fetch), full message bodies
//! (fetched once, cached LRU), attachments, threads and search.

use std::cell::RefCell;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::rc::Rc;

use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use wireshock_mail::mime;
use wireshock_types::*;

use super::search;
use super::store::{FolderRow, MsgRow, SqlResult, NO_SNOOZED_COPY};
use super::TenantCtx;
use crate::error::{ApiErr, ApiResult};
use crate::http::{Response, EVENT_STREAM};
use crate::platform::SqlValue as V;
use crate::providers::{self, ProviderSearch};
use crate::sync::{self, session};
use crate::util::now_ms;

const FETCH_TIMEOUT_MS: i64 = 20_000;

/// Parse a raw message, cache its `MessageDetail`, and index the body text.
pub fn store_detail(ctx: &TenantCtx, row: &MsgRow, raw: &[u8]) -> SqlResult<MessageDetail> {
    store_parsed_detail(ctx, row, mime::parse_message(raw), raw.len())
}

pub(super) fn store_parsed_detail(
    ctx: &TenantCtx,
    row: &MsgRow,
    p: mime::ParsedMessage,
    raw_len: usize,
) -> SqlResult<MessageDetail> {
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
        invite: p.invite.clone(),
    };
    let json = serde_json::to_string(&detail).unwrap_or_default();
    ctx.store.put_body(row.id, &json, raw_len)?;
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

/// Download the raw RFC 822 message from the server via the account's provider adapter.
pub async fn fetch_raw(ctx: &TenantCtx, row: &MsgRow) -> ApiResult<Vec<u8>> {
    let arow = ctx
        .store
        .account_row(&row.account_id)?
        .ok_or_else(|| ApiErr::not_found("Account"))?;
    let account = arow.account().ok_or_else(|| ApiErr::internal("corrupt account"))?;
    let creds = session::load_creds(ctx, &arow)?;
    let provider = providers::for_account(&account);
    match ctx
        .env
        .with_timeout(FETCH_TIMEOUT_MS, provider.fetch_raw(ctx, &account, &creds, row))
        .await
    {
        Some(Err(e @ sync::SyncError::MessageMissing(uid))) => {
            // A concurrent move or sync may already have changed this cache row.
            if let Some(current) = ctx.store.message(row.id)? {
                if current.folder_id == row.folder_id && current.uid == i64::from(uid) {
                    ctx.store.delete_messages(&[row.id])?;
                    ctx.broadcast_changed();
                } else {
                    return Err(ApiErr::conflict("The message moved. Try again."));
                }
            }
            Err(e.into())
        }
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

/// Parse (and backfill into cached `MessageDetail`) a calendar invitation for
/// messages whose cached body predates `MessageDetail.invite`.
pub async fn invite(ctx: &TenantCtx, id: i64) -> ApiResult<Option<CalendarInvite>> {
    let row = ctx.store.message(id)?.ok_or_else(|| ApiErr::not_found("Message"))?;
    if let Some(json) = ctx.store.body(id)? {
        if let Ok(d) = serde_json::from_str::<MessageDetail>(&json) {
            if d.invite.is_some() {
                return Ok(d.invite);
            }
        }
    }
    let raw = fetch_raw(ctx, &row).await?;
    let row = ctx.store.message(id)?.unwrap_or(row);
    let d = store_detail(ctx, &row, &raw)?;
    Ok(d.invite)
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

/// Collapse duplicate copies of the same message across folders (e.g. Gmail
/// exposes every message in `[Gmail]/All Mail` as well as `INBOX`, `Sent`, or
/// custom label folders), preferring primary folders (`Inbox` > `Sent`/`Drafts`
/// > `Archive`/`Other` > `All` > `Trash`/`Spam`).
fn dedupe(ctx: &TenantCtx, rows: Vec<MsgRow>) -> Vec<MsgRow> {
    if rows.len() <= 1 {
        return rows;
    }
    #[derive(Deserialize)]
    struct R {
        id: i64,
        role: String,
    }
    let roles: HashMap<i64, String> = ctx
        .store
        .rows::<R>("SELECT id, role FROM folders", crate::p![])
        .unwrap_or_default()
        .into_iter()
        .map(|r| (r.id, r.role))
        .collect();
    let rank = |fid: i64| -> u8 {
        match roles.get(&fid).map(String::as_str) {
            Some("inbox") => 5,
            Some("sent") | Some("drafts") => 4,
            Some("archive") | Some("other") => 3,
            Some("all") => 2,
            Some("trash") | Some("spam") => 1,
            _ => 0,
        }
    };
    let mut best: HashMap<(String, String), usize> = HashMap::new();
    let mut keep = vec![true; rows.len()];
    for (i, r) in rows.iter().enumerate() {
        let dedupe_id = match r.message_id_hdr.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(mid) => format!("m:{}", mid.to_ascii_lowercase()),
            None => format!(
                "f:{}:{}:{}:{}",
                r.date,
                r.from_addr().email.trim().to_ascii_lowercase(),
                r.size,
                r.subject.trim()
            ),
        };
        let key = (r.account_id.clone(), dedupe_id);
        match best.get(&key) {
            None => {
                best.insert(key, i);
            }
            Some(&j) => {
                if rank(r.folder_id) > rank(rows[j].folder_id) {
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
    let limit = q.get("limit").and_then(|l| l.parse::<usize>().ok()).unwrap_or(30).clamp(1, 200);
    let before = q.get("before").and_then(|b| b.parse::<i64>().ok());
    let category_filter = match q.get("category").map(String::as_str) {
        None | Some("") => None,
        Some("main") => Some(super::store::inbox_stream_filter(&ctx.store.settings()?.inbox_grouping)),
        Some(key) => {
            let category = Category::parse(key).ok_or_else(|| ApiErr::bad_request("Unknown category"))?;
            let grouping = ctx.store.settings()?.inbox_grouping;
            if grouping.effective(category) != category || category == Category::Unsorted {
                Some(("1 = 0".into(), vec![]))
            } else {
                Some(("category = ?".into(), crate::p![category.key()]))
            }
        }
    };
    if category_filter.as_ref().is_some_and(|(sql, _)| sql == "1 = 0") {
        return Ok(MessagePage { messages: vec![], next_before: None });
    }
    let append_category = |cond: &mut String, params: &mut Vec<V>| {
        if let Some((filter, values)) = &category_filter {
            cond.push_str(" AND ");
            cond.push_str(filter);
            params.extend(values.iter().cloned());
        }
    };
    let mut rows;
    if let Some(tag) = q.get("tag_id") {
        let id: u32 = tag.parse().map_err(|_| ApiErr::bad_request("Invalid tag"))?;
        rows = if ctx.store.settings()?.tags.tags.iter().any(|tag| tag.id == id) {
            ctx.store.tagged_page(id, before, limit + 1)?
        } else {
            vec![]
        };
    } else if let Some(fid) = q.get("folder_id") {
        let fid: i64 = fid.parse().map_err(|_| ApiErr::bad_request("folder_id must be an integer"))?;
        let folder = ctx.store.folder(fid)?.ok_or_else(|| ApiErr::not_found("Folder"))?;
        let mut cond = "folder_id = ?".to_string();
        if folder.role() == FolderRole::Inbox {
            cond.push_str(" AND snoozed_until IS NULL");
        }
        let mut params = crate::p![fid];
        append_category(&mut cond, &mut params);
        rows = ctx.store.page(&cond, params.clone(), before, limit + 1)?;

        let account = ctx.store.account_row(&folder.account_id)?.and_then(|r| r.account());
        let supports_older = account
            .as_ref()
            .is_some_and(|a| providers::for_account(a).capabilities().fetch_older);
        let should_fetch_older = rows.len() <= limit
            && (before.is_some() || category_filter.is_some())
            && supports_older
            && folder.initial_done != 0
            && folder.oldest_reached == 0;
        if should_fetch_older {
            if let (Some(account), Some(arow)) = (account, ctx.store.account_row(&folder.account_id)?) {
                let creds = session::load_creds(ctx, &arow)?;
                let want = (limit + 1 - rows.len()).max(if category_filter.is_some() { 50 } else { 25 });
                let deadline = now_ms() + 12_000;
                let provider = providers::for_account(&account);
                match ctx.env.with_timeout(
                    15_000,
                    provider.fetch_older(ctx, &account, &creds, &folder, want, deadline),
                )
                .await
                {
                    Some(Ok(n)) if n > 0 => {
                        rows = ctx.store.page(&cond, params, before, limit + 1)?;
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
    } else if let Some(role) = q.get("role") {
        let (cond, needs_dedupe) = match role.as_str() {
            "archive" => ("folder_id IN (SELECT id FROM folders WHERE role IN ('archive', 'all'))", true),
            "sent" => ("folder_id IN (SELECT id FROM folders WHERE role = 'sent')", false),
            "drafts" => ("folder_id IN (SELECT id FROM folders WHERE role = 'drafts')", false),
            "trash" => ("folder_id IN (SELECT id FROM folders WHERE role = 'trash')", false),
            "spam" => ("folder_id IN (SELECT id FROM folders WHERE role = 'spam')", false),
            "inbox" => ("folder_id IN (SELECT id FROM folders WHERE role = 'inbox')", false),
            _ => return Err(ApiErr::bad_request("Unknown folder role")),
        };
        let mut cond = cond.to_string();
        if role == "inbox" {
            cond.push_str(" AND snoozed_until IS NULL");
        }
        let mut params: Vec<V> = vec![];
        if let Some(acc) = q.get("account_id") {
            cond.push_str(" AND account_id = ?");
            params.push(V::Text(acc.clone()));
        }
        append_category(&mut cond, &mut params);
        rows = ctx.store.page(&cond, params, before, limit + 1)?;
        if needs_dedupe {
            rows = dedupe(ctx, rows);
        }
    } else {
        let view = q.get("view").map(String::as_str).unwrap_or("unified_inbox");
        let include_archived = q.get("include_archived").is_some_and(|v| v == "1");
        let mut cond = match view {
            "unified_inbox" if include_archived =>
                "folder_id IN (SELECT id FROM folders WHERE role IN ('inbox', 'archive', 'all'))".to_string(),
            "unified_inbox" => "folder_id IN (SELECT id FROM folders WHERE role = 'inbox')".to_string(),
            "snoozed" => "snoozed_until IS NOT NULL AND folder_id IN (SELECT id FROM folders WHERE role = 'inbox')".to_string(),
            "pinned" => "flagged = 1 AND folder_id NOT IN (SELECT id FROM folders WHERE role IN ('trash', 'spam'))".to_string(),
            "unread" => "seen = 0 AND folder_id IN (SELECT id FROM folders WHERE role = 'inbox')".to_string(),
            _ => return Err(ApiErr::bad_request("Unknown view")),
        };
        let mut params: Vec<V> = vec![];
        if let Some(acc) = q.get("account_id") {
            cond.push_str(" AND account_id = ?");
            params.push(V::Text(acc.clone()));
        }
        if view != "snoozed" {
            cond.push_str(" AND snoozed_until IS NULL");
        }
        if view == "pinned" || (include_archived && view == "unified_inbox") {
            cond.push_str(" AND ");
            cond.push_str(NO_SNOOZED_COPY);
        }
        append_category(&mut cond, &mut params);
        rows = ctx.store.page(&cond, params.clone(), before, limit + 1)?;
        if view == "unified_inbox" && rows.len() <= limit && (before.is_some() || category_filter.is_some()) {
            // Pull the next page from remote inboxes that haven't reached their oldest message.
            let inboxes: Vec<FolderRow> = ctx
                .store
                .rows(
                    "SELECT * FROM folders WHERE (role = 'inbox' OR (? = 1 AND role IN ('archive', 'all'))) AND initial_done != 0 AND oldest_reached = 0",
                    crate::p![i64::from(include_archived)],
                )
                .unwrap_or_default();
            let want = (limit + 1 - rows.len()).max(if category_filter.is_some() { 50 } else { 25 });
            let deadline = now_ms() + 12_000;
            let mut fetched_any = false;
            for folder in inboxes {
                if q.get("account_id").is_some_and(|a| a != &folder.account_id) {
                    continue;
                }
                let Some(arow) = ctx.store.account_row(&folder.account_id)? else { continue };
                let Some(account) = arow.account() else { continue };
                let provider = providers::for_account(&account);
                if !provider.capabilities().fetch_older {
                    continue;
                }
                let Ok(creds) = session::load_creds(ctx, &arow) else { continue };
                if let Some(Ok(n)) = ctx
                    .env
                    .with_timeout(
                        12_000,
                        provider.fetch_older(ctx, &account, &creds, &folder, want, deadline),
                    )
                    .await
                {
                    if n > 0 {
                        fetched_any = true;
                    }
                }
            }
            if fetched_any {
                rows = ctx.store.page(&cond, params, before, limit + 1)?;
                ctx.broadcast_changed();
            }
        }
        if view == "pinned" {
            rows = dedupe(ctx, rows);
        }
    }
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next_before = if more { rows.last().map(MsgRow::inbox_date) } else { None };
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

#[derive(Default, Serialize, Deserialize)]
struct SearchCursor {
    /// Inclusive upper UID for each folder. Zero means the folder is exhausted.
    folders: HashMap<i64, (i64, u32)>,
    cached: Option<(i64, i64)>,
    cache_exhausted: bool,
}

impl SearchCursor {
    fn read(q: &HashMap<String, String>) -> ApiResult<Option<Self>> {
        if q.get("paged").is_none_or(|value| value != "1") {
            return Ok(None);
        }
        let Some(value) = q.get("cursor") else { return Ok(Some(Self::default())) };
        crate::util::b64url_decode(value)
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .map(Some)
            .ok_or_else(|| ApiErr::bad_request("Invalid search cursor"))
    }
}

#[derive(Serialize)]
struct SearchPageUpdate {
    #[serde(flatten)]
    update: SearchUpdate,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

pub fn search_stream(ctx: &Rc<TenantCtx>, q: &HashMap<String, String>) -> ApiResult<Response> {
    search_text(q)?;
    let cursor = SearchCursor::read(q)?;
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let q = q.clone();
    let tenant = ctx.clone();
    ctx.spawn(async move {
        let send = |done, results, next_cursor| {
            let update = SearchPageUpdate { update: SearchUpdate { done, results }, next_cursor };
            let json = serde_json::to_string(&update).map_err(std::io::Error::other)?;
            Ok(format!("data: {json}\n\n").into_bytes())
        };
        let publish = |results| { let _ = tx.try_send(send(false, results, None)); };
        let search = search_page(&tenant, &q, cursor, Some(&publish));
        let closed = tx.closed();
        futures_util::pin_mut!(search, closed);
        match futures_util::future::select(search, closed).await {
            futures_util::future::Either::Left((result, _)) => {
                let event = result.map_err(|e| std::io::Error::other(e.to_string())).and_then(|(results, next)| send(true, results, next));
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
    search_page(ctx, q, None, publish).await.map(|(results, _)| results)
}

async fn search_page(
    ctx: &TenantCtx,
    q: &HashMap<String, String>,
    cursor: Option<SearchCursor>,
    publish: Option<&dyn Fn(SearchResults)>,
) -> ApiResult<(SearchResults, Option<String>)> {
    let text = search_text(q)?;
    let limit = q.get("limit").and_then(|l| l.parse::<usize>().ok()).unwrap_or(50).clamp(1, 200);
    let account_id = q.get("account_id").filter(|a| !a.is_empty()).map(String::as_str);
    let parsed = search::parse(text);
    let live = q.get("scope").is_some_and(|s| s == "server");
    let mut rows = vec![];
    let mut incomplete = false;
    let folder_progress = RefCell::new(HashMap::new());
    let cached = if let Some(publish) = publish.filter(|_| !q.contains_key("cursor")) {
        let rows = search_cached(ctx, &parsed, account_id, limit, None).unwrap_or_default();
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
                return Ok((SearchResults { messages: vec![], incomplete: false }, None));
            }
            keys.push("ALL");
        }
        let criteria = ProviderSearch {
            keys: keys.join(" "),
            terms: &terms,
            gmail_query: search::gmail_query(text),
            attachment: parsed.has_attachment,
            limit,
            publish: publish.map(|_| &publish_batch as &dyn Fn(&[MsgRow])),
            cursor_folders: cursor.as_ref().map(|c| &c.folders),
            folder_progress: &folder_progress,
        };
        let accounts = ctx.store.account_rows()?.into_iter()
            .filter(|row| account_id.is_none_or(|id| id == row.id));
        let results = RefCell::new(&mut rows);
        let mut searches = stream::iter(accounts).map(|row| {
            let (criteria, results) = (&criteria, &results);
            async move {
                let Some(account) = row.account() else { return Ok(false) };
                let provider = providers::for_account(&account);
                if !provider.capabilities().server_search {
                    return Ok(false);
                }
                let creds = session::load_creds(ctx, &row)?;
                provider.search(ctx, &account, &creds, criteria, results).await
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
    let cached = if (!live || incomplete) && cursor.as_ref().is_none_or(|cursor| !cursor.cache_exhausted) {
        Some(search_cached(ctx, &parsed, account_id, limit, cursor.as_ref().and_then(|cursor| cursor.cached))?)
    } else {
        None
    };
    if let Some(cursor) = cursor {
        return finish_search_page(ctx, rows, cached, cursor, folder_progress.into_inner(), limit, incomplete);
    }
    rows.extend(cached.into_iter().flatten());
    Ok((search_snapshot(ctx, rows, limit, incomplete), None))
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

/// Merge per-folder pages without advancing a folder past hits omitted from this page.
fn finish_search_page(
    ctx: &TenantCtx,
    rows: Vec<MsgRow>,
    cached: Option<Vec<MsgRow>>,
    mut cursor: SearchCursor,
    progress: HashMap<i64, (i64, u32)>,
    limit: usize,
    incomplete: bool,
) -> ApiResult<(SearchResults, Option<String>)> {
    let mut folders: HashMap<i64, VecDeque<MsgRow>> = HashMap::new();
    for row in rows {
        folders.entry(row.folder_id).or_default().push_back(row);
    }
    let cache_may_have_more = cached.as_ref().is_some_and(|rows| rows.len() == limit * 2);
    if let Some(cached) = cached {
        folders.insert(0, cached.into());
    }
    let mut heads = BinaryHeap::new();
    for (&folder, rows) in &folders {
        if let Some(row) = rows.front() {
            heads.push((row.date, row.id, folder));
        }
    }
    let mut page = Vec::new();
    let mut seen = HashSet::new();
    while page.len() < limit {
        let Some((_, _, folder)) = heads.pop() else { break };
        let rows = folders.get_mut(&folder).expect("folder in heap");
        let row = rows.pop_front().expect("row in heap");
        if folder == 0 {
            cursor.cached = Some((row.date, row.id));
        } else if let Some((validity, _)) = progress.get(&folder) {
            cursor.folders.insert(folder, (*validity, (row.uid as u32).saturating_sub(1)));
        }
        if seen.insert(row.id) {
            page.push(row);
        }
        if let Some(row) = rows.front() {
            heads.push((row.date, row.id, folder));
        }
    }
    let mut more = !heads.is_empty();
    for (folder, (validity, next)) in progress {
        if folders.get(&folder).is_none_or(VecDeque::is_empty) {
            cursor.folders.insert(folder, (validity, next));
            more |= next != 0;
        }
    }
    if folders.get(&0).is_some_and(VecDeque::is_empty) {
        cursor.cache_exhausted = !cache_may_have_more;
        more |= cache_may_have_more;
    }
    let next = if more {
        Some(crate::util::b64url(&serde_json::to_vec(&cursor).map_err(|e| ApiErr::internal(e.to_string()))?))
    } else {
        None
    };
    Ok((search_snapshot(ctx, page, limit, incomplete), next))
}

fn search_cached(
    ctx: &TenantCtx,
    parsed: &search::ParsedQuery,
    account_id: Option<&str>,
    limit: usize,
    before: Option<(i64, i64)>,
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
    if let Some((date, id)) = before {
        sql.push_str(" AND (m.date < ? OR (m.date = ? AND m.id < ?))");
        params.extend(crate::p![date, date, id]);
    }
    sql.push_str(" ORDER BY m.date DESC, m.id DESC LIMIT ?");
    params.push(V::Integer((limit * 2) as i64));
    Ok(ctx.store.rows(&sql, params)?)
}
