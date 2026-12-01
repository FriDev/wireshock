//! Gmail / Google Workspace provider adapter.
//!
//! Uses IMAP + SMTP (XOAUTH2 or app password) with Gmail-specific semantics:
//! * Archive moves from the current folder to `[Gmail]/All Mail` (dropping the
//!   local inbox row since All Mail holds its own copy).
//! * Outgoing SMTP auto-saves to `[Gmail]/Sent Mail` (skip IMAP APPEND).
//! * Native `X-GM-RAW` search and All Mail deduplication.
//! * Bring-your-own Google Cloud OAuth client (`https://mail.google.com/`).

use std::cell::RefCell;

use async_trait::async_trait;
use serde::Deserialize;
use wireshock_mail::oauth::{
    google_authorize_url, google_code_exchange_body, google_refresh_body, url_encode,
    TokenResponse, GMAIL_AUTH_SCOPES, GMAIL_SCOPE, GOOGLE_TOKEN_URL,
};
use wireshock_types::{
    Account, AccountCredentials, Provider, Security, ServerConfig, TestAccountResult,
};

use super::imap::ImapProvider;
use super::{
    MailProvider, OAuthProvider, ProviderCapabilities, ProviderSearch, ProviderSignatureResult,
    PushSignatureOutcome, RemoteOp, StoredOauthClient,
};
use crate::env::Config;
use crate::error::ApiErr;
use crate::platform::HttpRequest;
use crate::sync::{self, SyncError, SyncReport, SyncRequest};
use crate::tenant::store::{FolderRow, MsgRow};
use crate::tenant::TenantCtx;

const GMAIL_SEND_AS_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/settings/sendAs";
const GMAIL_API_TIMEOUT_MS: u64 = 10_000;

pub const GMAIL_CAPABILITIES: ProviderCapabilities = ProviderCapabilities {
    folders: true,
    drafts: true,
    fetch_older: true,
    server_search: true,
    idle: true,
    archive_via_all_mail: true,
    auto_saves_sent: true,
    deduplicates_all_mail: true,
    supports_gmail_raw_search: true,
    native_signature_api: true,
};

pub struct GmailOAuthProvider;

pub static OAUTH: GmailOAuthProvider = GmailOAuthProvider;

static IMAP_INNER: ImapProvider = ImapProvider {
    id: "gmail",
    capabilities: GMAIL_CAPABILITIES,
    oauth: Some(&OAUTH),
};

pub struct GmailProvider;

pub static PROVIDER: GmailProvider = GmailProvider;

#[derive(Debug, Deserialize)]
struct SendAsList {
    #[serde(default, rename = "sendAs")]
    send_as: Vec<SendAsEntry>,
}

#[derive(Debug, Deserialize)]
struct SendAsEntry {
    #[serde(default, rename = "sendAsEmail")]
    send_as_email: String,
    #[serde(default, rename = "isPrimary")]
    is_primary: bool,
    #[serde(default, rename = "isDefault")]
    is_default: bool,
    #[serde(default)]
    signature: String,
}

fn select_send_as<'a>(entries: &'a [SendAsEntry], account_email: &str) -> Option<&'a SendAsEntry> {
    let email = account_email.trim();
    entries
        .iter()
        .find(|e| e.send_as_email.trim().eq_ignore_ascii_case(email))
        .or_else(|| entries.iter().find(|e| e.is_default))
        .or_else(|| entries.iter().find(|e| e.is_primary))
        .or_else(|| entries.iter().find(|e| !e.signature.trim().is_empty()))
        .or_else(|| entries.first())
}

fn clean_gmail_api_signature(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (plain, has_image) = wireshock_mail::mime::html_text_and_images(trimmed);
    if plain.trim().is_empty() && !has_image {
        return None;
    }
    Some(trimmed.to_string())
}

#[async_trait(?Send)]
impl MailProvider for GmailProvider {
    fn id(&self) -> &'static str {
        IMAP_INNER.id()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        IMAP_INNER.capabilities()
    }

    fn oauth(&self) -> Option<&'static dyn OAuthProvider> {
        IMAP_INNER.oauth()
    }

    async fn test_connection(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
    ) -> TestAccountResult {
        IMAP_INNER.test_connection(ctx, account, creds).await
    }

    async fn sync(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        req: &SyncRequest,
    ) -> Result<SyncReport, SyncError> {
        IMAP_INNER.sync(ctx, account, creds, req).await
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
        IMAP_INNER
            .fetch_older(ctx, account, creds, folder, limit, deadline)
            .await
    }

    async fn fetch_raw(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        row: &MsgRow,
    ) -> Result<Vec<u8>, SyncError> {
        IMAP_INNER.fetch_raw(ctx, account, creds, row).await
    }

    async fn execute_actions(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        ops: &[RemoteOp],
    ) -> Result<(), SyncError> {
        IMAP_INNER.execute_actions(ctx, account, creds, ops).await
    }

    async fn send_message(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        raw: &[u8],
        recipients: &[String],
    ) -> Result<(), SyncError> {
        IMAP_INNER
            .send_message(ctx, account, creds, raw, recipients)
            .await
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
        IMAP_INNER
            .after_send(ctx, account, creds, raw, reply_to, draft_row)
            .await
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
        IMAP_INNER
            .save_draft(ctx, account, creds, drafts_folder, raw, replace_old)
            .await
    }

    async fn search(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        criteria: &ProviderSearch<'_>,
        results: &RefCell<&mut Vec<MsgRow>>,
    ) -> Result<bool, SyncError> {
        IMAP_INNER.search(ctx, account, creds, criteria, results).await
    }

    async fn fetch_provider_signature(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
    ) -> Result<ProviderSignatureResult, SyncError> {
        if !matches!(
            creds,
            AccountCredentials::GmailOauth {
                refresh_token: Some(_),
                ..
            }
        ) {
            return Ok(ProviderSignatureResult::Unavailable);
        }
        for attempt in 0..2 {
            let token = sync::oauth::access_token(ctx, &account.id, creds).await?;
            let resp = ctx
                .env
                .http
                .fetch(HttpRequest {
                    method: ::http::Method::GET,
                    url: GMAIL_SEND_AS_URL.to_string(),
                    headers: vec![
                        ("Authorization".into(), format!("Bearer {token}")),
                        ("Accept".into(), "application/json".into()),
                    ],
                    body: None,
                    timeout_ms: GMAIL_API_TIMEOUT_MS,
                })
                .await
                .map_err(|e| SyncError::Net(format!("Gmail signature fetch failed: {e}")))?;

            if resp.status == 401 && attempt == 0 {
                sync::oauth::invalidate(ctx, &account.id);
                continue;
            }
            if resp.status == 403 {
                log::warn!("Gmail sendAs GET returned 403 for {}; falling back to Sent mail", account.id);
                return Ok(ProviderSignatureResult::Unavailable);
            }
            if !(200..300).contains(&resp.status) {
                return Err(SyncError::Net(format!(
                    "Gmail signature API returned HTTP {}",
                    resp.status
                )));
            }
            let list: SendAsList = serde_json::from_slice(&resp.body)
                .map_err(|e| SyncError::Internal(format!("Gmail sendAs parse error: {e}")))?;
            if let Some(entry) = select_send_as(&list.send_as, &account.email) {
                if let Some(html) = clean_gmail_api_signature(&entry.signature) {
                    return Ok(ProviderSignatureResult::Found {
                        html,
                        source: "gmail_api",
                    });
                }
            }
            return Ok(ProviderSignatureResult::Empty);
        }
        Ok(ProviderSignatureResult::Unavailable)
    }

    async fn push_provider_signature(
        &self,
        ctx: &TenantCtx,
        account: &Account,
        creds: &AccountCredentials,
        signature_html: &str,
    ) -> Result<PushSignatureOutcome, SyncError> {
        if !matches!(
            creds,
            AccountCredentials::GmailOauth {
                refresh_token: Some(_),
                ..
            }
        ) {
            return Ok(PushSignatureOutcome::Unsupported);
        }
        let html = wireshock_mail::mime::signature_to_html(signature_html);
        let body = serde_json::to_vec(&serde_json::json!({ "signature": html }))
            .map_err(|e| SyncError::Internal(e.to_string()))?;
        let url = format!("{GMAIL_SEND_AS_URL}/{}", url_encode(account.email.trim()));
        for attempt in 0..2 {
            let token = sync::oauth::access_token(ctx, &account.id, creds).await?;
            let resp = ctx
                .env
                .http
                .fetch(HttpRequest {
                    method: ::http::Method::PATCH,
                    url: url.clone(),
                    headers: vec![
                        ("Authorization".into(), format!("Bearer {token}")),
                        ("Content-Type".into(), "application/json".into()),
                        ("Accept".into(), "application/json".into()),
                    ],
                    body: Some(body.clone()),
                    timeout_ms: GMAIL_API_TIMEOUT_MS,
                })
                .await
                .map_err(|e| SyncError::Net(format!("Gmail signature update failed: {e}")))?;

            if resp.status == 401 && attempt == 0 {
                sync::oauth::invalidate(ctx, &account.id);
                continue;
            }
            if resp.status == 403 {
                return Ok(PushSignatureOutcome::NeedsReauth(
                    "Saved in WireShock. Reconnect Google to grant permission to update your Gmail signature.".into(),
                ));
            }
            if (200..300).contains(&resp.status) {
                return Ok(PushSignatureOutcome::Pushed);
            }
            return Err(SyncError::Net(format!(
                "Gmail signature update returned HTTP {}",
                resp.status
            )));
        }
        Ok(PushSignatureOutcome::NeedsReauth(
            "Saved in WireShock. Reconnect Google to update your Gmail signature.".into(),
        ))
    }
}

/// True if `account` connects to Gmail or Google Workspace.
pub fn matches_account(account: &Account) -> bool {
    let h = account.incoming.host.to_ascii_lowercase();
    account.provider == Provider::Gmail
        || h == "imap.gmail.com"
        || h.ends_with(".gmail.com")
        || h.ends_with("googlemail.com")
}

impl OAuthProvider for GmailOAuthProvider {
    fn kind(&self) -> &'static str {
        "gmail"
    }

    fn display_name(&self) -> &'static str {
        "Google"
    }

    fn default_servers(&self) -> (ServerConfig, ServerConfig) {
        (
            ServerConfig {
                host: "imap.gmail.com".into(),
                port: 993,
                security: Security::Tls,
            },
            ServerConfig {
                host: "smtp.gmail.com".into(),
                port: 465,
                security: Security::Tls,
            },
        )
    }

    fn pending_message(&self) -> &'static str {
        "Waiting for Google authorization"
    }

    fn redirect_uri(&self, cfg: &Config) -> String {
        cfg.gmail_redirect_uri()
    }

    fn validate_creds(&self, creds: &AccountCredentials) -> Result<(), ApiErr> {
        match creds {
            AccountCredentials::GmailOauth {
                client_id,
                client_secret,
                ..
            } if !client_id.trim().is_empty() && !client_secret.trim().is_empty() => Ok(()),
            AccountCredentials::GmailOauth { .. } => Err(ApiErr::bad_request(
                "Google client ID and client secret are required",
            )),
            _ => Err(ApiErr::bad_request("Account does not use Google OAuth")),
        }
    }

    fn extract_client(&self, creds: &AccountCredentials) -> Option<StoredOauthClient> {
        match creds {
            AccountCredentials::GmailOauth {
                client_id,
                client_secret,
                ..
            } if !client_id.trim().is_empty() && !client_secret.trim().is_empty() => {
                Some(StoredOauthClient {
                    client_id: client_id.trim().to_string(),
                    client_secret: client_secret.trim().to_string(),
                    tenant: None,
                })
            }
            _ => None,
        }
    }

    fn merge_saved_client(
        &self,
        creds: &AccountCredentials,
        saved: &StoredOauthClient,
    ) -> AccountCredentials {
        match creds {
            AccountCredentials::GmailOauth {
                client_id,
                client_secret,
                refresh_token,
            } => {
                let id = client_id.trim();
                let sec = client_secret.trim();
                AccountCredentials::GmailOauth {
                    client_id: if id.is_empty() {
                        saved.client_id.clone()
                    } else {
                        id.to_string()
                    },
                    client_secret: if sec.is_empty() {
                        saved.client_secret.clone()
                    } else {
                        sec.to_string()
                    },
                    refresh_token: refresh_token.clone(),
                }
            }
            _ => creds.clone(),
        }
    }

    fn authorize_url(
        &self,
        cfg: &Config,
        account: &Account,
        creds: &AccountCredentials,
        state: &str,
        challenge: &str,
    ) -> Result<String, ApiErr> {
        let AccountCredentials::GmailOauth { client_id, .. } = creds else {
            return Err(ApiErr::bad_request("Account does not use Google OAuth"));
        };
        Ok(google_authorize_url(
            client_id.trim(),
            &self.redirect_uri(cfg),
            GMAIL_AUTH_SCOPES,
            state,
            Some(&account.email),
            Some(challenge),
        ))
    }

    fn code_exchange_request(
        &self,
        cfg: &Config,
        creds: &AccountCredentials,
        code: &str,
        verifier: &str,
    ) -> Result<(String, String), ApiErr> {
        let AccountCredentials::GmailOauth {
            client_id,
            client_secret,
            ..
        } = creds
        else {
            return Err(ApiErr::bad_request("Account does not use Google OAuth"));
        };
        Ok((
            GOOGLE_TOKEN_URL.to_string(),
            google_code_exchange_body(
                client_id,
                client_secret,
                code,
                &self.redirect_uri(cfg),
                Some(verifier),
            ),
        ))
    }

    fn finish_creds(
        &self,
        creds: AccountCredentials,
        tokens: &TokenResponse,
    ) -> Result<AccountCredentials, (Option<String>, ApiErr)> {
        let AccountCredentials::GmailOauth {
            client_id,
            client_secret,
            refresh_token: old,
        } = creds
        else {
            return Err((
                None,
                ApiErr::bad_request("Account does not use this OAuth provider"),
            ));
        };
        if !tokens
            .scope
            .as_deref()
            .map(|s| s.split(' ').any(|x| x == GMAIL_SCOPE))
            .unwrap_or(true)
        {
            return Err((
                Some("Mail access was not granted. Allow full Gmail access and try again.".into()),
                ApiErr::auth_failed("Gmail scope not granted"),
            ));
        }
        let refresh = tokens.refresh_token.clone().or(old).ok_or_else(|| {
            (
                None,
                ApiErr::auth_failed(
                    "Google did not return a refresh token. Remove WireShock at myaccount.google.com/permissions and connect again.",
                ),
            )
        })?;
        Ok(AccountCredentials::GmailOauth {
            client_id,
            client_secret,
            refresh_token: Some(refresh),
        })
    }

    fn refresh_request(&self, creds: &AccountCredentials) -> Result<(String, String), SyncError> {
        let AccountCredentials::GmailOauth {
            client_id,
            client_secret,
            refresh_token,
        } = creds
        else {
            return Err(SyncError::Internal("expected Google OAuth credentials".into()));
        };
        let rt = refresh_token
            .as_deref()
            .ok_or_else(|| SyncError::NotReady("Google authorization pending".into()))?;
        Ok((
            GOOGLE_TOKEN_URL.to_string(),
            google_refresh_body(client_id, client_secret, rt),
        ))
    }

    fn rotate_refresh_token(
        &self,
        _creds: &AccountCredentials,
        _new_refresh_token: &str,
    ) -> Option<AccountCredentials> {
        // Google does not rotate refresh tokens during standard refreshes.
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_send_as_prefers_matching_email_then_default() {
        let list = vec![
            SendAsEntry {
                send_as_email: "alias@example.com".into(),
                is_primary: false,
                is_default: true,
                signature: "<div>Alias Sig</div>".into(),
            },
            SendAsEntry {
                send_as_email: "Main@Gmail.com".into(),
                is_primary: true,
                is_default: false,
                signature: "<div>Primary Sig</div>".into(),
            },
        ];
        assert_eq!(
            select_send_as(&list, "main@gmail.com").map(|e| e.signature.as_str()),
            Some("<div>Primary Sig</div>")
        );
        assert_eq!(
            select_send_as(&list, "other@gmail.com").map(|e| e.signature.as_str()),
            Some("<div>Alias Sig</div>")
        );
        let image = r#"<div><img src="https://example.com/logo.png"></div>"#;
        assert_eq!(clean_gmail_api_signature(image).as_deref(), Some(image));
        assert_eq!(clean_gmail_api_signature("  <div><br></div> "), None);
        assert_eq!(
            clean_gmail_api_signature("  <div>Alex</div> "),
            Some("<div>Alex</div>".into())
        );
    }
}
