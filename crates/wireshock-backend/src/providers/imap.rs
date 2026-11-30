//! Shared IMAP + SMTP provider adapter.
//!
//! Used directly for standard IMAP providers (Fastmail, iCloud, Yahoo, Zoho,
//! custom IMAP servers) and parameterized with provider-specific capabilities
//! and OAuth adapters for Gmail and Outlook/Microsoft 365.

use std::cell::RefCell;
use std::collections::HashMap;

use async_trait::async_trait;
use wireshock_mail::imap::{StoreOp, UidSet};
use wireshock_mail::MailError;
use wireshock_types::{Account, AccountCredentials, FolderRole, TestAccountResult};

use super::{
    deliver_smtp, test_smtp, MailProvider, OAuthProvider, ProviderCapabilities, ProviderSearch,
    RemoteOp, TEST_TIMEOUT_MS,
};
use crate::sync::{self, session, SyncError, SyncReport, SyncRequest};
use crate::tenant::store::{FolderRow, MsgRow};
use crate::tenant::TenantCtx;
use crate::util::now_ms;

pub struct ImapProvider {
    pub id: &'static str,
    pub capabilities: ProviderCapabilities,
    pub oauth: Option<&'static dyn OAuthProvider>,
}

pub const STANDARD_CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
    folders: true,
    drafts: true,
    fetch_older: true,
    server_search: true,
    idle: true,
    archive_via_all_mail: false,
    auto_saves_sent: false,
    deduplicates_all_mail: false,
    supports_gmail_raw_search: false,
    native_signature_api: false,
};

pub static STANDARD_IMAP: ImapProvider = ImapProvider {
    id: "imap",
    capabilities: STANDARD_CAPABILITIES,
    oauth: None,
};

#[async_trait(?Send)]
impl MailProvider for ImapProvider {
    fn id(&self) -> &'static str {
        self.id
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities
    }

    fn oauth(&self) -> Option<&'static dyn OAuthProvider> {
        self.oauth
    }

    async fn test_connection(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
    ) -> TestAccountResult {
        let incoming = async {
            let r = async {
                let mut c = session::open_imap(ctx, account, creds).await?;
                let _ = c.list().await?;
                let _ = c.logout().await;
                Ok::<_, SyncError>(())
            };
            ctx.env
                .with_timeout(TEST_TIMEOUT_MS, r)
                .await
                .unwrap_or_else(|| Err(SyncError::Net("Timed out".into())))
        };
        let outgoing = test_smtp(ctx, account, creds);
        let (i, o) = futures_util::future::join(incoming, outgoing).await;
        TestAccountResult {
            incoming_ok: i.is_ok(),
            outgoing_ok: o.is_ok(),
            incoming_error: i.err().map(|e| e.to_string()),
            outgoing_error: o.err().map(|e| e.to_string()),
        }
    }

    async fn sync(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        req: &SyncRequest,
    ) -> Result<SyncReport, SyncError> {
        sync::imap::sync_account(ctx, account, creds, req).await
    }

    async fn fetch_older(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        folder: &FolderRow,
        limit: usize,
        deadline: i64,
    ) -> Result<usize, SyncError> {
        sync::imap::fetch_older(ctx, account, creds, folder, limit, deadline).await
    }

    async fn fetch_raw(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        row: &MsgRow,
    ) -> Result<Vec<u8>, SyncError> {
        if row.uid <= 0 {
            return Err(SyncError::Net(
                "This message is being moved; try again in a moment".into(),
            ));
        }
        let folder = ctx
            .store
            .folder(row.folder_id)?
            .ok_or_else(|| SyncError::Internal("folder missing".into()))?;
        let mut c = session::open_imap(ctx, account, creds).await?;
        let selected = c.select(&folder.raw_path, true, None).await?;
        if let (Some(cached), Some(current)) = (folder.uid_validity, selected.uid_validity) {
            if cached != i64::from(current) {
                return Err(SyncError::Net(
                    "The mail folder changed. Sync and try again.".into(),
                ));
            }
        }
        let raw = c.fetch_raw(row.uid as u32).await?;
        let _ = c.logout().await;
        if raw.is_empty() {
            return Err(SyncError::Net(
                "Message no longer exists on the server".into(),
            ));
        }
        Ok(raw)
    }

    async fn execute_actions(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        ops: &[RemoteOp],
    ) -> Result<(), SyncError> {
        if ops.is_empty() {
            return Ok(());
        }
        let mut c = session::open_imap(ctx, account, creds).await?;
        let mut selected_folder: Option<i64> = None;
        for op in ops {
            match op {
                RemoteOp::Store { folder, uids, op, flag } => {
                    if uids.is_empty() {
                        continue;
                    }
                    if selected_folder != Some(folder.id) {
                        c.select(&folder.raw_path, false, None).await?;
                        selected_folder = Some(folder.id);
                    }
                    c.store_flags(&UidSet(uids.clone()), *op, &[flag]).await?;
                }
                RemoteOp::Move { folder, uids, dest } => {
                    if uids.is_empty() {
                        continue;
                    }
                    if selected_folder != Some(folder.id) {
                        c.select(&folder.raw_path, false, None).await?;
                        selected_folder = Some(folder.id);
                    }
                    c.uid_move(&UidSet(uids.clone()), &dest.raw_path).await?;
                }
                RemoteOp::Expunge { folder, uids } => {
                    if uids.is_empty() {
                        continue;
                    }
                    if selected_folder != Some(folder.id) {
                        c.select(&folder.raw_path, false, None).await?;
                        selected_folder = Some(folder.id);
                    }
                    c.delete_uids(&UidSet(uids.clone())).await?;
                }
                RemoteOp::PopDelete { .. } => {}
            }
        }
        let _ = c.logout().await;
        Ok(())
    }

    async fn send_message(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        raw: &[u8],
        recipients: &[String],
    ) -> Result<(), SyncError> {
        deliver_smtp(ctx, account, creds, raw, recipients).await
    }

    async fn after_send(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        raw: &[u8],
        reply_to: Option<&MsgRow>,
        draft_row: Option<&MsgRow>,
    ) -> Result<Option<i64>, SyncError> {
        let sent = if self.capabilities.auto_saves_sent {
            None
        } else {
            ctx.store.folder_by_role(&account.id, FolderRole::Sent).ok().flatten()
        };
        let has_reply = reply_to.is_some_and(|r| r.uid > 0);
        let has_draft = draft_row.is_some_and(|d| d.uid > 0);
        if sent.is_none() && !has_reply && !has_draft {
            return Ok(None);
        }
        let mut c = session::open_imap(ctx, account, creds).await?;
        if let Some(sent) = &sent {
            c.append(&sent.raw_path, &["\\Seen"], raw).await?;
        }
        if let Some(r) = reply_to.filter(|r| r.uid > 0) {
            if let Some(folder) = ctx.store.folder(r.folder_id)? {
                c.select(&folder.raw_path, false, None).await?;
                c.store_flags(&UidSet(vec![r.uid as u32]), StoreOp::Add, &["\\Answered"])
                    .await?;
            }
        }
        if let Some(d) = draft_row.filter(|d| d.uid > 0) {
            if let Some(folder) = ctx.store.folder(d.folder_id)? {
                if folder.role() == FolderRole::Drafts {
                    c.select(&folder.raw_path, false, None).await?;
                    c.delete_uids(&UidSet(vec![d.uid as u32])).await?;
                }
            }
        }
        let _ = c.logout().await;
        Ok(sent.map(|s| s.id))
    }

    async fn save_draft(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        drafts_folder: &FolderRow,
        raw: &[u8],
        replace_old: Option<&MsgRow>,
    ) -> Result<Option<u32>, SyncError> {
        let mut c = session::open_imap(ctx, account, creds).await?;
        let new_uid = c
            .append(&drafts_folder.raw_path, &["\\Draft", "\\Seen"], raw)
            .await?;
        if let Some(old) = replace_old.filter(|d| d.uid > 0) {
            c.select(&drafts_folder.raw_path, false, None).await?;
            let _ = c.delete_uids(&UidSet(vec![old.uid as u32])).await;
        }
        let _ = c.logout().await;
        Ok(new_uid)
    }

    async fn search(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        criteria: &ProviderSearch<'_>,
        results: &RefCell<&mut Vec<MsgRow>>,
    ) -> Result<bool, SyncError> {
        let mut client = session::open_imap(ctx, account, creds).await?;
        let gmail_ext =
            self.capabilities.supports_gmail_raw_search || client.capabilities().has("X-GM-EXT-1");
        sync::imap::negotiate(&mut client).await;
        let mut folders = sync::imap::list_folders(ctx, &mut client, account, false).await?;
        folders.sort_by_key(|folder| match folder.role() {
            FolderRole::All if gmail_ext => 0,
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
                let bound = criteria
                    .cursor_folders
                    .and_then(|folders| folders.get(&folder.id))
                    .filter(|(previous, _)| *previous == validity)
                    .map(|(_, bound)| *bound);
                if bound == Some(0) {
                    return Ok(true);
                }
                let range = bound.map(|uid| format!("UID 1:{uid}")).unwrap_or_default();
                let keys = if range.is_empty() {
                    criteria.keys.clone()
                } else if criteria.keys.is_empty() {
                    range.clone()
                } else {
                    format!("{range} {}", criteria.keys)
                };
                let mut attachment = criteria.attachment;
                let limit = criteria.limit;
                let mut uids = if gmail_ext && client.capabilities().has("X-GM-EXT-1") {
                    match client
                        .uid_search_terms(&range, &[("X-GM-RAW", &criteria.gmail_query)])
                        .await
                    {
                        Ok(uids) => {
                            attachment = None;
                            uids
                        }
                        Err(MailError::Server(_)) => {
                            client.uid_search_terms(&keys, criteria.terms).await?
                        }
                        Err(e) => return Err(e.into()),
                    }
                } else {
                    client.uid_search_terms(&keys, criteria.terms).await?
                };
                if let Some(bound) = bound {
                    uids.retain(|uid| *uid <= bound);
                }
                let cap = if attachment.is_some() {
                    limit.max(100) * 4
                } else {
                    limit
                };
                let mut count = 0;
                let newest: Vec<_> = uids.iter().rev().take(cap).copied().collect();
                let batch_size = if criteria.publish.is_some() { 20 } else { 50 };
                let mut scanned = 0;
                if criteria.cursor_folders.is_some() && !uids.is_empty() {
                    criteria
                        .folder_progress
                        .borrow_mut()
                        .insert(folder.id, (validity, uids[uids.len() - 1]));
                }
                for batch in newest.chunks(batch_size) {
                    let mut fetched = client.fetch_summaries(&UidSet(batch.to_vec())).await?;
                    fetched.retain(|message| {
                        attachment.is_none_or(|want| want == message.has_attachments)
                    });
                    fetched.sort_by_key(|message| std::cmp::Reverse(message.uid));
                    let truncated = fetched.len() > limit - count;
                    fetched.truncate(limit - count);
                    let next_uid = if truncated {
                        fetched.last().map(|message| message.uid)
                    } else if scanned + batch.len() < uids.len() {
                        batch.last().copied()
                    } else {
                        None
                    };
                    let previews = if criteria.publish.is_some() {
                        HashMap::new()
                    } else {
                        sync::imap::fetch_previews(&mut client, &fetched).await
                    };
                    let Some(current) = ctx.store.folder(folder.id)? else {
                        return Ok(false);
                    };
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
                        let new = sync::imap::to_new_msg(
                            account,
                            &folder,
                            &message,
                            previews.get(&message.uid),
                            true,
                        );
                        let id = ctx.store.insert_search_hit(&new)?;
                        if let Some(mut hit) = ctx.store.message(id)? {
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
                    scanned += batch.len();
                    if criteria.cursor_folders.is_some() {
                        let next = next_uid.map_or(0, |uid| uid.saturating_sub(1));
                        criteria
                            .folder_progress
                            .borrow_mut()
                            .insert(folder.id, (validity, next));
                    }
                    if let Some(publish) = criteria.publish.filter(|_| count > count_before) {
                        publish(&results.borrow());
                    }
                    if count >= limit {
                        return Ok(true);
                    }
                }
                if criteria.cursor_folders.is_some() {
                    if uids.is_empty() {
                        criteria
                            .folder_progress
                            .borrow_mut()
                            .insert(folder.id, (validity, 0));
                    }
                    Ok(true)
                } else {
                    Ok(attachment.is_none() || uids.len() <= cap)
                }
            };
            match search.await {
                Ok(done) => {
                    complete &= done;
                    covered_by_all_mail |= gmail_ext && role == FolderRole::All && done;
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
}
