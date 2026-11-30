//! Unified email provider adapter framework.
//!
//! Every email provider / transport (Gmail, Outlook/Microsoft 365, generic IMAP,
//! POP3, and future adapters such as JMAP or provider REST APIs) implements
//! [`MailProvider`]. OAuth-capable providers additionally expose an
//! [`OAuthProvider`] for credential validation, consent URLs, code exchange,
//! token refresh, and refresh-token rotation.
//!
//! Core subsystems (`sync`, `actions`, `messages`, `send`, `accounts`, `idle`)
//! talk exclusively to this framework via [`for_account`], [`oauth_by_kind`],
//! and [`oauth_for_creds`] rather than branching on protocol or provider names.

pub mod gmail;
pub mod imap;
pub mod outlook;
pub mod pop3;

use std::cell::RefCell;
use std::collections::HashMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use wireshock_mail::imap::StoreOp;
use wireshock_mail::oauth::TokenResponse;
use wireshock_types::{
    Account, AccountCredentials, Protocol, ServerConfig, TestAccountResult,
};

use crate::env::Config;
use crate::error::ApiErr;
use crate::sync::{session, SyncError, SyncReport, SyncRequest};
use crate::tenant::store::{FolderRow, MsgRow};
use crate::tenant::TenantCtx;

pub const SMTP_TIMEOUT_MS: i64 = 25_000;
pub const TEST_TIMEOUT_MS: i64 = 15_000;

/// Declarative capabilities and behavioral quirks for a mail provider adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCapabilities {
    /// Supports multiple folders and server-side moves.
    pub folders: bool,
    /// Supports saving / updating drafts on the server.
    pub drafts: bool,
    /// Supports fetching older pages beyond the initial sync window.
    pub fetch_older: bool,
    /// Supports live server-side search.
    pub server_search: bool,
    /// Supports long-lived inbox push / IDLE watching.
    pub idle: bool,
    /// Archive removes the message from the current folder into All Mail
    /// (Gmail model, where All Mail holds its own cached copy).
    pub archive_via_all_mail: bool,
    /// Outgoing SMTP automatically saves a copy in Sent (skip IMAP APPEND).
    pub auto_saves_sent: bool,
    /// Messages may appear in both All Mail and another folder.
    pub deduplicates_all_mail: bool,
    /// Supports native Gmail `X-GM-RAW` search queries when advertised.
    pub supports_gmail_raw_search: bool,
    /// Supports reading/writing signatures via a native provider API (when OAuth is used).
    pub native_signature_api: bool,
}

/// Result of pulling a signature from a native provider API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderSignatureResult {
    /// Provider API returned a non-empty signature.
    Found { html: String, source: &'static str },
    /// Provider API succeeded and reported an empty/unset signature.
    Empty,
    /// Provider does not expose a signature API, or credentials don't support it.
    Unavailable,
}

/// Result of pushing a signature update back to a native provider API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushSignatureOutcome {
    /// Signature updated on the provider.
    Pushed,
    /// Provider does not expose a signature write API.
    Unsupported,
    /// Provider rejected write due to missing OAuth scope; user should reconnect.
    NeedsReauth(String),
}

/// Remote mutation executed by [`MailProvider::execute_actions`].
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum RemoteOp {
    Store {
        folder: FolderRow,
        uids: Vec<u32>,
        op: StoreOp,
        flag: &'static str,
    },
    Move {
        folder: FolderRow,
        uids: Vec<u32>,
        dest: FolderRow,
    },
    Expunge {
        folder: FolderRow,
        uids: Vec<u32>,
    },
    PopDelete {
        uidls: Vec<String>,
    },
}

/// Callback invoked incrementally as server search hits arrive.
pub type SearchPublish<'a> = &'a dyn Fn(&[MsgRow]);

/// Live server-side search parameters passed to [`MailProvider::search`].
pub struct ProviderSearch<'a> {
    pub keys: String,
    pub terms: &'a [(&'a str, &'a str)],
    pub gmail_query: String,
    pub attachment: Option<bool>,
    pub limit: usize,
    pub publish: Option<SearchPublish<'a>>,
    /// Inclusive upper UID cursor per folder (`(uid_validity, max_uid)`).
    pub cursor_folders: Option<&'a HashMap<i64, (i64, u32)>>,
    pub folder_progress: &'a RefCell<HashMap<i64, (i64, u32)>>,
}

/// Reusable bring-your-own OAuth client stored encrypted in tenant meta.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredOauthClient {
    pub client_id: String,
    pub client_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

/// Unified OAuth lifecycle adapter for bring-your-own-client providers.
pub trait OAuthProvider: Sync {
    /// Route / metadata identifier (e.g. `"gmail"`, `"microsoft"`).
    fn kind(&self) -> &'static str;

    /// Human-readable provider name for error messages (e.g. `"Google"`, `"Microsoft"`).
    fn display_name(&self) -> &'static str;

    /// Default incoming and outgoing server configs when the user omits hosts.
    fn default_servers(&self) -> (ServerConfig, ServerConfig);

    /// Status message shown while waiting for the user to finish OAuth consent.
    fn pending_message(&self) -> &'static str;

    /// Callback redirect URI derived from backend configuration.
    fn redirect_uri(&self, cfg: &Config) -> String;

    /// Validate provider-specific credential fields.
    fn validate_creds(&self, creds: &AccountCredentials) -> Result<(), ApiErr>;

    /// Extract a complete reusable OAuth client from credentials, if present.
    fn extract_client(&self, creds: &AccountCredentials) -> Option<StoredOauthClient>;

    /// Fill missing client fields in `creds` from a previously saved client.
    fn merge_saved_client(
        &self,
        creds: &AccountCredentials,
        saved: &StoredOauthClient,
    ) -> AccountCredentials;

    /// Build the browser authorization redirect URL (with PKCE challenge).
    fn authorize_url(
        &self,
        cfg: &Config,
        account: &Account,
        creds: &AccountCredentials,
        state: &str,
        challenge: &str,
    ) -> Result<String, ApiErr>;

    /// Token endpoint URL and `application/x-www-form-urlencoded` body for
    /// exchanging an authorization code.
    fn code_exchange_request(
        &self,
        cfg: &Config,
        creds: &AccountCredentials,
        code: &str,
        verifier: &str,
    ) -> Result<(String, String), ApiErr>;

    /// Validate token response (scopes, refresh token) and return updated
    /// credentials. On error, optionally returns an account status message to
    /// persist alongside the API error.
    fn finish_creds(
        &self,
        creds: AccountCredentials,
        tokens: &TokenResponse,
    ) -> Result<AccountCredentials, (Option<String>, ApiErr)>;

    /// Token endpoint URL and form body for refreshing an access token.
    fn refresh_request(&self, creds: &AccountCredentials) -> Result<(String, String), SyncError>;

    /// Return updated credentials if this provider rotated its refresh token.
    fn rotate_refresh_token(
        &self,
        creds: &AccountCredentials,
        new_refresh_token: &str,
    ) -> Option<AccountCredentials>;
}

/// Unified mail provider adapter implemented by every email backend.
#[async_trait(?Send)]
pub trait MailProvider: Sync {
    /// Stable adapter identifier (`"gmail"`, `"outlook"`, `"imap"`, `"pop3"`).
    fn id(&self) -> &'static str;

    /// Declarative feature flags and behavioral quirks.
    fn capabilities(&self) -> ProviderCapabilities;

    /// OAuth adapter when this provider supports OAuth authentication.
    fn oauth(&self) -> Option<&'static dyn OAuthProvider> {
        None
    }

    /// Test incoming and outgoing connectivity and credentials.
    async fn test_connection(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
    ) -> TestAccountResult;

    /// Run an incremental sync pass for this account.
    async fn sync(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        req: &SyncRequest,
    ) -> Result<SyncReport, SyncError>;

    /// Fetch older messages beyond the locally cached window for a folder.
    async fn fetch_older(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        folder: &FolderRow,
        limit: usize,
        deadline: i64,
    ) -> Result<usize, SyncError>;

    /// Download the raw RFC 822 bytes of a message.
    async fn fetch_raw(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        row: &MsgRow,
    ) -> Result<Vec<u8>, SyncError>;

    /// Execute a coalesced sequence of remote mutations in a single session.
    async fn execute_actions(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        ops: &[RemoteOp],
    ) -> Result<(), SyncError>;

    /// Deliver an outgoing RFC 822 message.
    async fn send_message(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        raw: &[u8],
        recipients: &[String],
    ) -> Result<(), SyncError>;

    /// Perform post-send remote housekeeping (append to Sent when needed,
    /// mark replied message `\Answered`, delete replaced server draft).
    /// Returns the Sent folder id if it should be synced afterwards.
    async fn after_send(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        raw: &[u8],
        reply_to: Option<&MsgRow>,
        draft_row: Option<&MsgRow>,
    ) -> Result<Option<i64>, SyncError>;

    /// Save (and optionally replace) a draft on the server.
    /// Returns the assigned server UID when known.
    async fn save_draft(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        drafts_folder: &FolderRow,
        raw: &[u8],
        replace_old: Option<&MsgRow>,
    ) -> Result<Option<u32>, SyncError>;

    /// Perform live server-side search for this account.
    async fn search(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        criteria: &ProviderSearch<'_>,
        results: &RefCell<&mut Vec<MsgRow>>,
    ) -> Result<bool, SyncError>;

    /// Pull the account's signature from a native provider API when available.
    async fn fetch_provider_signature(
        &self,
        _ctx: &TenantCtx,
        _account: &Account,
        _creds: &AccountCredentials,
    ) -> Result<ProviderSignatureResult, SyncError> {
        Ok(ProviderSignatureResult::Unavailable)
    }

    /// Push a signature update back to a native provider API when available.
    async fn push_provider_signature(
        &self,
        _ctx: &TenantCtx,
        _account: &Account,
        _creds: &AccountCredentials,
        _signature_html: &str,
    ) -> Result<PushSignatureOutcome, SyncError> {
        Ok(PushSignatureOutcome::Unsupported)
    }
}

// ---------------------------------------------------------------------------
// Registry & resolution
// ---------------------------------------------------------------------------

static OAUTH_PROVIDERS: [&'static dyn OAuthProvider; 2] = [&gmail::OAUTH, &outlook::OAUTH];

/// Resolve the unified mail provider adapter for an account.
pub fn for_account(account: &Account) -> &'static dyn MailProvider {
    if account.protocol == Protocol::Pop3 {
        return &pop3::PROVIDER;
    }
    if gmail::matches_account(account) {
        return &gmail::PROVIDER;
    }
    if outlook::matches_account(account) {
        return &outlook::PROVIDER;
    }
    &imap::STANDARD_IMAP
}

/// All registered OAuth providers.
pub fn all_oauth() -> &'static [&'static dyn OAuthProvider] {
    &OAUTH_PROVIDERS
}

/// Look up an OAuth provider by route/meta kind (`"gmail"`, `"microsoft"`).
pub fn oauth_by_kind(kind: &str) -> Option<&'static dyn OAuthProvider> {
    OAUTH_PROVIDERS.iter().copied().find(|p| p.kind() == kind)
}

/// Resolve the OAuth provider matching a credential variant, if any.
pub fn oauth_for_creds(creds: &AccountCredentials) -> Option<&'static dyn OAuthProvider> {
    match creds {
        AccountCredentials::GmailOauth { .. } => Some(&gmail::OAUTH),
        AccountCredentials::MicrosoftOauth { .. } => Some(&outlook::OAUTH),
        AccountCredentials::Password { .. } => None,
    }
}

/// True when credentials represent an OAuth account whose consent is still pending.
pub fn is_pending_oauth(creds: &AccountCredentials) -> bool {
    matches!(
        creds,
        AccountCredentials::GmailOauth { refresh_token: None, .. }
            | AccountCredentials::MicrosoftOauth { refresh_token: None, .. }
    )
}

/// Shared SMTP delivery helper used by all SMTP-backed providers.
pub async fn deliver_smtp(
    ctx: &TenantCtx,
    account: &Account,
    creds: &AccountCredentials,
    raw: &[u8],
    recipients: &[String],
) -> Result<(), SyncError> {
    let fut = async {
        let mut c = session::open_smtp(ctx, account, creds).await?;
        c.send(&account.email, recipients, raw).await?;
        let _ = c.quit().await;
        Ok(())
    };
    ctx.env
        .with_timeout(SMTP_TIMEOUT_MS, fut)
        .await
        .unwrap_or_else(|| Err(SyncError::Net("Outgoing server timed out".into())))
}

/// Shared SMTP connectivity probe used by `test_connection`.
pub async fn test_smtp(
    ctx: &TenantCtx,
    account: &Account,
    creds: &AccountCredentials,
) -> Result<(), SyncError> {
    let r = async {
        let c = session::open_smtp(ctx, account, creds).await?;
        let _ = c.quit().await;
        Ok::<_, SyncError>(())
    };
    ctx.env
        .with_timeout(TEST_TIMEOUT_MS, r)
        .await
        .unwrap_or_else(|| Err(SyncError::Net("Timed out".into())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wireshock_types::{AccountStatus, AuthKind, NotifyMode, Provider, Security};

    fn make_account(provider: Provider, protocol: Protocol, auth_kind: AuthKind, host: &str) -> Account {
        Account {
            id: "acc_1".into(),
            email: "user@example.com".into(),
            display_name: "User".into(),
            color: "#1D6BF3".into(),
            provider,
            protocol,
            auth_kind,
            incoming: ServerConfig { host: host.into(), port: 993, security: Security::Tls },
            outgoing: ServerConfig { host: "smtp.example.com".into(), port: 465, security: Security::Tls },
            username: "user@example.com".into(),
            status: AccountStatus::Ok,
            notify: NotifyMode::People,
            signature: None,
            signature_sync: false,
            signature_source: None,
            sort_order: 0,
            last_sync_at: None,
            created_at: 0,
        }
    }

    #[test]
    fn resolves_provider_adapters_and_capabilities() {
        let g = make_account(Provider::Gmail, Protocol::Imap, AuthKind::GmailOauth, "imap.gmail.com");
        let p = for_account(&g);
        assert_eq!(p.id(), "gmail");
        assert!(p.capabilities().archive_via_all_mail);
        assert!(p.capabilities().auto_saves_sent);
        assert!(p.capabilities().supports_gmail_raw_search);
        assert_eq!(p.oauth().map(|o| o.kind()), Some("gmail"));

        // Custom domain hosted on Google Workspace (Provider::Other + imap.gmail.com)
        let gw = make_account(Provider::Other, Protocol::Imap, AuthKind::Password, "imap.gmail.com");
        assert_eq!(for_account(&gw).id(), "gmail");

        let o = make_account(Provider::Outlook, Protocol::Imap, AuthKind::MicrosoftOauth, "outlook.office365.com");
        let p = for_account(&o);
        assert_eq!(p.id(), "outlook");
        assert!(!p.capabilities().archive_via_all_mail);
        assert!(!p.capabilities().auto_saves_sent);
        assert_eq!(p.oauth().map(|o| o.kind()), Some("microsoft"));

        let fm = make_account(Provider::Fastmail, Protocol::Imap, AuthKind::Password, "imap.fastmail.com");
        let p = for_account(&fm);
        assert_eq!(p.id(), "imap");
        assert!(p.capabilities().folders);
        assert!(p.capabilities().idle);
        assert!(p.oauth().is_none());

        let pop = make_account(Provider::Other, Protocol::Pop3, AuthKind::Password, "pop.example.com");
        let p = for_account(&pop);
        assert_eq!(p.id(), "pop3");
        assert!(!p.capabilities().folders);
        assert!(!p.capabilities().drafts);
        assert!(!p.capabilities().idle);
        assert!(!p.capabilities().server_search);
    }

    #[test]
    fn oauth_registry_and_rotation() {
        assert_eq!(oauth_by_kind("gmail").map(|o| o.display_name()), Some("Google"));
        assert_eq!(oauth_by_kind("microsoft").map(|o| o.display_name()), Some("Microsoft"));
        assert!(oauth_by_kind("unknown").is_none());

        let ms_creds = AccountCredentials::MicrosoftOauth {
            client_id: "cid".into(),
            tenant: "common".into(),
            client_secret: Some("sec".into()),
            refresh_token: Some("old_rt".into()),
        };
        let ms = oauth_for_creds(&ms_creds).unwrap();
        assert!(ms.rotate_refresh_token(&ms_creds, "old_rt").is_none());
        let rotated = ms.rotate_refresh_token(&ms_creds, "new_rt").unwrap();
        assert_eq!(
            rotated,
            AccountCredentials::MicrosoftOauth {
                client_id: "cid".into(),
                tenant: "common".into(),
                client_secret: Some("sec".into()),
                refresh_token: Some("new_rt".into()),
            }
        );

        let g_creds = AccountCredentials::GmailOauth {
            client_id: "cid".into(),
            client_secret: "sec".into(),
            refresh_token: Some("old_rt".into()),
        };
        let g = oauth_for_creds(&g_creds).unwrap();
        assert!(g.rotate_refresh_token(&g_creds, "new_rt").is_none());
    }
}
