//! Gmail / Google Workspace provider adapter.
//!
//! Uses IMAP + SMTP (XOAUTH2 or app password) with Gmail-specific semantics:
//! * Archive moves from the current folder to `[Gmail]/All Mail` (dropping the
//!   local inbox row since All Mail holds its own copy).
//! * Outgoing SMTP auto-saves to `[Gmail]/Sent Mail` (skip IMAP APPEND).
//! * Native `X-GM-RAW` search and All Mail deduplication.
//! * Bring-your-own Google Cloud OAuth client (`https://mail.google.com/`).

use wireshock_mail::oauth::{
    google_authorize_url, google_code_exchange_body, google_refresh_body, TokenResponse,
    GMAIL_SCOPE, GOOGLE_TOKEN_URL,
};
use wireshock_types::{Account, AccountCredentials, Provider, Security, ServerConfig};

use super::imap::ImapProvider;
use super::{OAuthProvider, ProviderCapabilities, StoredOauthClient};
use crate::env::Config;
use crate::error::ApiErr;
use crate::sync::SyncError;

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
};

pub struct GmailOAuthProvider;

pub static OAUTH: GmailOAuthProvider = GmailOAuthProvider;

pub static PROVIDER: ImapProvider = ImapProvider {
    id: "gmail",
    capabilities: GMAIL_CAPABILITIES,
    oauth: Some(&OAUTH),
};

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
            GMAIL_SCOPE,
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
