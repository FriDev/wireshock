//! POP3 + SMTP provider adapter.
//!
//! Single-folder (INBOX) sync via UIDL diff, on-demand `RETR`, server-side
//! delete via `DELE`, and outgoing delivery via SMTP.

use std::cell::RefCell;

use async_trait::async_trait;
use wireshock_types::{Account, AccountCredentials, TestAccountResult};

use super::{
    deliver_smtp, test_smtp, MailProvider, ProviderCapabilities, ProviderSearch, RemoteOp,
    TEST_TIMEOUT_MS,
};
use crate::sync::{self, session, SyncError, SyncReport, SyncRequest};
use crate::tenant::store::{FolderRow, MsgRow};
use crate::tenant::TenantCtx;

pub const POP3_CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
    folders: false,
    drafts: false,
    fetch_older: false,
    server_search: false,
    idle: false,
    archive_via_all_mail: false,
    auto_saves_sent: false,
    deduplicates_all_mail: false,
    supports_gmail_raw_search: false,
    native_signature_api: false,
};

pub struct Pop3Provider;

pub static PROVIDER: Pop3Provider = Pop3Provider;

#[async_trait(?Send)]
impl MailProvider for Pop3Provider {
    fn id(&self) -> &'static str {
        "pop3"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        POP3_CAPABILITIES
    }

    async fn test_connection(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
    ) -> TestAccountResult {
        let incoming = async {
            let r = async {
                let mut c = session::open_pop3(ctx, account, creds).await?;
                let _ = c.stat().await?;
                let _ = c.quit().await;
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
        sync::pop3::sync_account(ctx, account, creds, req).await
    }

    async fn fetch_older(
        &self,
        _ctx: &TenantCtx,
        _account: &Account,
        _creds: &AccountCredentials,
        _folder: &FolderRow,
        _limit: usize,
        _deadline: i64,
    ) -> Result<usize, SyncError> {
        Ok(0)
    }

    async fn fetch_raw(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        row: &MsgRow,
    ) -> Result<Vec<u8>, SyncError> {
        let uidl = row
            .pop_uidl
            .as_deref()
            .ok_or_else(|| SyncError::Internal("missing UIDL".into()))?;
        sync::pop3::retrieve(ctx, account, creds, uidl).await
    }

    async fn execute_actions(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        ops: &[RemoteOp],
    ) -> Result<(), SyncError> {
        let mut uidls = Vec::new();
        for op in ops {
            if let RemoteOp::PopDelete { uidls: u } = op {
                uidls.extend(u.iter().cloned());
            }
        }
        if !uidls.is_empty() {
            sync::pop3::delete(ctx, account, creds, &uidls).await?;
        }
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
        _ctx: &TenantCtx,
        _account: &Account,
        _creds: &AccountCredentials,
        _raw: &[u8],
        _reply_to: Option<&MsgRow>,
        _draft_row: Option<&MsgRow>,
    ) -> Result<Option<i64>, SyncError> {
        Ok(None)
    }

    async fn save_draft(
        &self,
        _ctx: &TenantCtx,
        _account: &Account,
        _creds: &AccountCredentials,
        _drafts_folder: &FolderRow,
        _raw: &[u8],
        _replace_old: Option<&MsgRow>,
    ) -> Result<Option<u32>, SyncError> {
        Err(SyncError::NotReady(
            "Draft sync is only available for IMAP accounts".into(),
        ))
    }

    async fn search(
        &self,
        _ctx: &TenantCtx,
        _account: &Account,
        _creds: &AccountCredentials,
        _criteria: &ProviderSearch<'_>,
        _results: &RefCell<&mut Vec<MsgRow>>,
    ) -> Result<bool, SyncError> {
        Ok(false)
    }
}
