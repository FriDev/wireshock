//! Sending: build MIME → SMTP → APPEND to Sent (not for Gmail) → `\Answered`
//! on the replied message. Scheduled sends are stored pre-built and
//! delivered by the tenant alarm.

use std::rc::Rc;

use serde::{Deserialize, Serialize};
use wireshock_mail::mime::{self, OutgoingMessage};
use wireshock_types::*;

use super::store::MsgRow;
use super::TenantCtx;
use crate::error::{ApiErr, ApiResult};
use crate::sync::{self, session, SyncError, SyncRequest};
use crate::util::{b64, b64_decode, email_domain, is_plausible_email, now_ms};

const MAX_RECIPIENTS: usize = 100;
const SMTP_TIMEOUT_MS: i64 = 25_000;

#[derive(Debug, Serialize, Deserialize)]
struct ScheduledSend {
    client_op_id: String,
    account_id: String,
    raw: String,
    recipients: Vec<String>,
    message_id: String,
    reply_to_id: Option<i64>,
    #[serde(default)]
    draft_message_id: Option<i64>,
}

fn recipients(req: &SendRequest) -> ApiResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for a in req.to.iter().chain(&req.cc).chain(&req.bcc) {
        let e = a.email.trim().to_string();
        if !is_plausible_email(&e) {
            return Err(ApiErr::bad_request(format!("Invalid recipient address: {e}")));
        }
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&e)) {
            out.push(e);
        }
    }
    if out.is_empty() {
        return Err(ApiErr::bad_request("Add at least one recipient"));
    }
    if out.len() > MAX_RECIPIENTS {
        return Err(ApiErr::bad_request(format!("At most {MAX_RECIPIENTS} recipients")));
    }
    Ok(out)
}

/// SMTP delivery of a pre-built message.
async fn deliver(ctx: &TenantCtx, account: &Account, creds: &AccountCredentials, raw: &[u8], rcpts: &[String]) -> Result<(), SyncError> {
    let fut = async {
        let mut c = session::open_smtp(ctx, account, creds).await?;
        c.send(&account.email, rcpts, raw).await?;
        let _ = c.quit().await;
        Ok(())
    };
    ctx.env
        .with_timeout(SMTP_TIMEOUT_MS, fut)
        .await
        .unwrap_or_else(|| Err(SyncError::Net("Outgoing server timed out".into())))
}

/// After a successful send: save to Sent (non-Gmail IMAP), flag the
/// replied message `\Answered`, and delete any associated server draft.
async fn after_send(
    ctx: Rc<TenantCtx>,
    account: Account,
    creds: AccountCredentials,
    raw: Vec<u8>,
    reply_to_id: Option<i64>,
    draft_message_id: Option<i64>,
) {
    let reply = reply_to_id.and_then(|id| ctx.store.message(id).ok().flatten());
    if let Some(r) = &reply {
        let mut f = r.flags();
        if !f.answered {
            f.answered = true;
            let _ = ctx.store.set_flags(r.id, f, now_ms() + 60_000);
            ctx.broadcast_changed();
        }
    }
    let draft_row = draft_message_id.and_then(|id| ctx.store.message(id).ok().flatten());
    if let Some(d) = &draft_row {
        let _ = ctx.store.delete_messages(&[d.id]);
        ctx.broadcast_changed();
    }
    if account.protocol != Protocol::Imap {
        return;
    }
    let sent = if session::is_gmail(&account) {
        None
    } else {
        ctx.store.folder_by_role(&account.id, FolderRole::Sent).ok().flatten()
    };
    let work = async {
        let mut c = session::open_imap(&ctx, &account, &creds).await?;
        if let Some(sent) = &sent {
            c.append(&sent.raw_path, &["\\Seen"], &raw).await?;
        }
        if let Some(r) = reply.as_ref().filter(|r| r.uid > 0) {
            if let Some(folder) = ctx.store.folder(r.folder_id)? {
                c.select(&folder.raw_path, false, None).await?;
                c.store_flags(&wireshock_mail::imap::UidSet(vec![r.uid as u32]), wireshock_mail::imap::StoreOp::Add, &["\\Answered"])
                    .await?;
            }
        }
        if let Some(d) = draft_row.as_ref().filter(|d| d.uid > 0) {
            if let Some(folder) = ctx.store.folder(d.folder_id)? {
                if folder.role() == FolderRole::Drafts {
                    c.select(&folder.raw_path, false, None).await?;
                    c.delete_uids(&wireshock_mail::imap::UidSet(vec![d.uid as u32])).await?;
                }
            }
        }
        let _ = c.logout().await;
        Ok::<_, SyncError>(())
    };
    match ctx.env.with_timeout(25_000, work).await {
        Some(Ok(())) => {
            if let Some(sent) = sent {
                let req = SyncRequest::folder(&ctx, &account.id, sent.id);
                sync::run_pass(ctx.clone(), req).await;
            }
        }
        Some(Err(e)) => log::warn!("post-send steps failed for {}: {e}", account.id),
        None => log::warn!("post-send steps timed out for {}", account.id),
    }
}

fn reply_headers(ctx: &TenantCtx, row: &MsgRow) -> (Option<String>, Vec<String>) {
    let Some(mid) = row.message_id_hdr.clone() else {
        return (None, vec![]);
    };
    let mut refs: Vec<String> = ctx
        .store
        .body(row.id)
        .ok()
        .flatten()
        .and_then(|j| serde_json::from_str::<MessageDetail>(&j).ok())
        .map(|d| d.references)
        .unwrap_or_default();
    refs.retain(|r| r != &mid);
    refs.push(mid.clone());
    let skip = refs.len().saturating_sub(20);
    (Some(mid), refs.split_off(skip))
}

fn draft_reply_headers(ctx: &TenantCtx, id: MessageId) -> (Option<String>, Vec<String>) {
    ctx.store
        .body(id)
        .ok()
        .flatten()
        .and_then(|j| serde_json::from_str::<MessageDetail>(&j).ok())
        .map(|d| (d.in_reply_to, d.references))
        .unwrap_or((None, vec![]))
}

pub async fn handle(ctx: &Rc<TenantCtx>, req: SendRequest) -> ApiResult<SendResponse> {
    if req.client_op_id.trim().is_empty() || req.client_op_id.len() > 128 {
        return Err(ApiErr::bad_request("client_op_id is required"));
    }
    if let Some(prev) = ctx.store.op_result(&req.client_op_id)? {
        if let Ok(r) = serde_json::from_str::<SendResponse>(&prev) {
            return Ok(r);
        }
    }
    let rcpts = recipients(&req)?;
    let row = ctx.store.account_row(&req.account_id)?.ok_or_else(|| ApiErr::not_found("Account"))?;
    let account = row.account().ok_or_else(|| ApiErr::internal("corrupt account"))?;
    let creds = session::load_creds(ctx, &row)?;

    let max_send = ctx.plan().1.max_send_bytes.min(usize::MAX as u64) as usize;
    let too_big = || {
        ApiErr::limit_reached(format!(
            "This message is larger than your plan allows ({} including attachments)",
            crate::util::human_bytes(max_send as u64)
        ))
    };
    let mut attachments = Vec::with_capacity(req.attachments.len());
    let mut total = req.text.len() + req.html.as_deref().map(str::len).unwrap_or(0);
    for a in &req.attachments {
        let bytes = b64_decode(&a.data).ok_or_else(|| ApiErr::bad_request(format!("Attachment {} is not valid base64", a.filename)))?;
        total += bytes.len();
        if total > max_send {
            return Err(too_big());
        }
        let mime_type = if a.mime_type.contains('/') { a.mime_type.clone() } else { "application/octet-stream".into() };
        attachments.push((a.filename.clone(), mime_type, bytes));
    }

    // Forward: carry over the original message's (non-inline) attachments
    // unless the client already re-attached a file with the same name.
    if let Some(fid) = req.forward_of_id {
        if let Some(orig) = ctx.store.message(fid)? {
            let raw = super::messages::fetch_raw(ctx, &orig).await?;
            let parsed = mime::parse_message(&raw);
            for att in parsed.attachments.iter().filter(|a| !a.inline) {
                if attachments.iter().any(|(n, _, _)| n == &att.filename) {
                    continue;
                }
                if let Some((name, mime_type, bytes)) = mime::extract_part(&raw, &att.part_id) {
                    total += bytes.len();
                    if total > max_send {
                        return Err(too_big());
                    }
                    attachments.push((name, mime_type, bytes));
                }
            }
        }
    }

    let (in_reply_to, references) = match req.reply_to_id {
        Some(id) => match ctx.store.message(id)? {
            Some(r) => reply_headers(ctx, &r),
            None => (None, vec![]),
        },
        None => req
            .draft_message_id
            .map(|did| draft_reply_headers(ctx, did))
            .unwrap_or((None, vec![])),
    };

    let now = now_ms();
    let scheduled = req.send_at.filter(|t| *t > now + 5_000);
    let from = Address {
        name: Some(account.display_name.clone()).filter(|n| !n.trim().is_empty()),
        email: account.email.clone(),
    };
    let domain = email_domain(&account.email).unwrap_or_else(|| "wireshock.com".into());
    let (raw, message_id) = mime::build_message(&OutgoingMessage {
        from: &from,
        to: &req.to,
        cc: &req.cc,
        bcc: &req.bcc,
        subject: &req.subject,
        text: &req.text,
        html: req.html.as_deref(),
        in_reply_to: in_reply_to.as_deref(),
        references: &references,
        attachments: &attachments,
        message_id_domain: &domain,
        date: scheduled.unwrap_or(now),
    });

    if let Some(send_at) = scheduled {
        let job = ScheduledSend {
            client_op_id: req.client_op_id.clone(),
            account_id: account.id.clone(),
            raw: b64(&raw),
            recipients: rcpts,
            message_id: message_id.clone(),
            reply_to_id: req.reply_to_id,
            draft_message_id: req.draft_message_id,
        };
        ctx.store
            .insert_scheduled(&account.id, &serde_json::to_string(&job).unwrap_or_default(), send_at)?;
        let resp = SendResponse { queued: true, message_id_header: message_id };
        ctx.store.put_op(&req.client_op_id, &serde_json::to_string(&resp).unwrap_or_default())?;
        ctx.ensure_alarm_within(send_at - now).await;
        return Ok(resp);
    }

    deliver(ctx, &account, &creds, &raw, &rcpts).await?;
    let resp = SendResponse { queued: false, message_id_header: message_id };
    ctx.store.put_op(&req.client_op_id, &serde_json::to_string(&resp).unwrap_or_default())?;
    ctx.spawn(after_send(ctx.clone(), account, creds, raw, req.reply_to_id, req.draft_message_id));
    Ok(resp)
}

/// `POST /api/drafts` — save or update a draft in the account's IMAP Drafts folder.
pub async fn save_draft(ctx: &Rc<TenantCtx>, req: SaveDraftRequest) -> ApiResult<SaveDraftResponse> {
    if req.client_op_id.trim().is_empty() || req.client_op_id.len() > 128 {
        return Err(ApiErr::bad_request("client_op_id is required"));
    }
    if let Some(prev) = ctx.store.op_result(&req.client_op_id)? {
        if let Ok(r) = serde_json::from_str::<SaveDraftResponse>(&prev) {
            return Ok(r);
        }
    }
    let row = ctx.store.account_row(&req.account_id)?.ok_or_else(|| ApiErr::not_found("Account"))?;
    let account = row.account().ok_or_else(|| ApiErr::internal("corrupt account"))?;
    let creds = session::load_creds(ctx, &row)?;
    if account.protocol != Protocol::Imap {
        return Err(ApiErr::bad_request("Draft sync is only available for IMAP accounts"));
    }
    let drafts_folder = ctx
        .store
        .folder_by_role(&account.id, FolderRole::Drafts)?
        .ok_or_else(|| ApiErr::bad_request("No Drafts folder found on this account"))?;

    let max_send = ctx.plan().1.max_send_bytes.min(usize::MAX as u64) as usize;
    let mut attachments = Vec::with_capacity(req.attachments.len());
    let mut total = req.text.len() + req.html.as_deref().map(str::len).unwrap_or(0);
    for a in &req.attachments {
        let bytes = b64_decode(&a.data).ok_or_else(|| ApiErr::bad_request(format!("Attachment {} is not valid base64", a.filename)))?;
        total += bytes.len();
        if total > max_send {
            return Err(ApiErr::limit_reached("Draft exceeds maximum message size"));
        }
        let mime_type = if a.mime_type.contains('/') { a.mime_type.clone() } else { "application/octet-stream".into() };
        attachments.push((a.filename.clone(), mime_type, bytes));
    }

    let old_draft = match req.replace_message_id {
        Some(id) => ctx
            .store
            .message(id)?
            .filter(|m| m.account_id == account.id && m.folder_id == drafts_folder.id),
        None => None,
    };

    let reply_parent = match req.reply_to_id {
        Some(id) => ctx.store.message(id)?,
        None => None,
    };
    let (in_reply_to, references) = match &reply_parent {
        Some(r) => reply_headers(ctx, r),
        None => old_draft
            .as_ref()
            .map(|old| draft_reply_headers(ctx, old.id))
            .unwrap_or((None, vec![])),
    };

    let now = now_ms();
    let from = Address {
        name: Some(account.display_name.clone()).filter(|n| !n.trim().is_empty()),
        email: account.email.clone(),
    };
    let domain = email_domain(&account.email).unwrap_or_else(|| "wireshock.com".into());
    let (raw, message_id) = mime::build_draft_message(&OutgoingMessage {
        from: &from,
        to: &req.to,
        cc: &req.cc,
        bcc: &req.bcc,
        subject: &req.subject,
        text: &req.text,
        html: req.html.as_deref(),
        in_reply_to: in_reply_to.as_deref(),
        references: &references,
        attachments: &attachments,
        message_id_domain: &domain,
        date: now,
    });

    let work = async {
        let mut c = session::open_imap(ctx, &account, &creds).await?;
        let new_uid = c.append(&drafts_folder.raw_path, &["\\Draft", "\\Seen"], &raw).await?;
        if let Some(old) = old_draft.as_ref().filter(|d| d.uid > 0) {
            c.select(&drafts_folder.raw_path, false, None).await?;
            let _ = c.delete_uids(&wireshock_mail::imap::UidSet(vec![old.uid as u32])).await;
        }
        let _ = c.logout().await;
        Ok::<_, SyncError>(new_uid)
    };
    let appended_uid = match ctx.env.with_timeout(20_000, work).await {
        Some(Ok(uid)) => uid,
        Some(Err(e)) => return Err(ApiErr::from(e)),
        None => return Err(ApiErr::connection_failed("Mail server timed out while saving draft")),
    };

    if let Some(old) = &old_draft {
        ctx.store.delete_messages(&[old.id])?;
    }

    let parsed = mime::parse_message(&raw);
    let thread_id = reply_parent
        .as_ref()
        .map(|r| r.thread_id.clone())
        .or_else(|| old_draft.as_ref().map(|d| d.thread_id.clone()))
        .unwrap_or_else(|| mime::thread_key(&parsed.headers, None));
    let placeholder_uid = appended_uid
        .map(i64::from)
        .unwrap_or_else(|| -(now % 1_000_000_000 + 1));
    let new_msg = super::store::NewMsg {
        account_id: account.id.clone(),
        folder_id: drafts_folder.id,
        uid: placeholder_uid,
        pop_uidl: None,
        thread_id,
        message_id_hdr: Some(message_id),
        from,
        to: req.to,
        cc: req.cc,
        subject: req.subject,
        snippet: parsed.snippet.clone(),
        date: now,
        flags: Flags { seen: true, flagged: false, answered: false, draft: true },
        has_attachments: !parsed.attachments.is_empty(),
        category: Category::People,
        size: raw.len().min(u32::MAX as usize) as u32,
        modseq: None,
        on_demand: false,
    };
    let (id, _) = ctx.store.insert_message(&new_msg)?;
    let stored = ctx
        .store
        .message(id)?
        .ok_or_else(|| ApiErr::internal("saved draft missing"))?;
    let _ = super::messages::store_detail(ctx, &stored, &raw);
    if appended_uid.is_none() {
        let c = ctx.clone();
        let fid = drafts_folder.id;
        let acc_id = account.id.clone();
        ctx.spawn(async move {
            let sr = SyncRequest::folder(&c, &acc_id, fid);
            sync::run_pass(c, sr).await;
        });
    }
    let resp = SaveDraftResponse { message: stored.summary() };
    ctx.store.put_op(&req.client_op_id, &serde_json::to_string(&resp).unwrap_or_default())?;
    ctx.broadcast_changed();
    Ok(resp)
}

/// Deliver due scheduled messages (called from the alarm).
pub async fn run_scheduled(ctx: &Rc<TenantCtx>, deadline: i64) {
    let due = ctx.store.due_scheduled(now_ms()).unwrap_or_default();
    for job in due {
        if now_ms() > deadline - 5_000 {
            break;
        }
        let Ok(s) = serde_json::from_str::<ScheduledSend>(&job.request) else {
            let _ = ctx.store.delete_scheduled(job.id);
            continue;
        };
        let loaded = ctx
            .store
            .account_row(&s.account_id)
            .ok()
            .flatten()
            .and_then(|r| Some((r.account()?, session::load_creds(ctx, &r).ok()?)));
        let Some((account, creds)) = loaded else {
            let _ = ctx.store.delete_scheduled(job.id);
            continue;
        };
        let raw = b64_decode(&s.raw).unwrap_or_default();
        match deliver(ctx, &account, &creds, &raw, &s.recipients).await {
            Ok(()) => {
                let _ = ctx.store.delete_scheduled(job.id);
                after_send(ctx.clone(), account, creds, raw, s.reply_to_id, s.draft_message_id).await;
            }
            Err(e) => {
                let retry = now_ms() + sync::backoff_ms(job.attempts);
                log::warn!("scheduled send {} failed: {e}", job.id);
                let _ = ctx.store.scheduled_failed(job.id, &e.to_string(), retry);
            }
        }
    }
}
