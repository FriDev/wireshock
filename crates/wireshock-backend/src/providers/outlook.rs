//! Outlook / Microsoft 365 provider adapter.
//!
//! Uses IMAP + SMTP (XOAUTH2 via bring-your-own Microsoft Entra ID app
//! registration, with automatic refresh-token rotation persistence).

use wireshock_mail::oauth::{
    microsoft_authorize_url, microsoft_code_exchange_body, microsoft_refresh_body,
    microsoft_token_url, TokenResponse, MICROSOFT_MAIL_SCOPES,
};
use wireshock_types::{Account, AccountCredentials, AuthKind, Provider, Security, ServerConfig};

use super::imap::{ImapProvider, STANDARD_CAPABILITIES};
use super::{OAuthProvider, StoredOauthClient};
use crate::env::Config;
use crate::error::ApiErr;
use crate::sync::SyncError;

pub struct MicrosoftOAuthProvider;

pub static OAUTH: MicrosoftOAuthProvider = MicrosoftOAuthProvider;

pub static PROVIDER: ImapProvider = ImapProvider {
    id: "outlook",
    capabilities: STANDARD_CAPABILITIES,
    oauth: Some(&OAUTH),
};

/// True if `account` connects to Outlook.com or Microsoft 365.
pub fn matches_account(account: &Account) -> bool {
    let h = account.incoming.host.to_ascii_lowercase();
    account.provider == Provider::Outlook
        || account.auth_kind == AuthKind::MicrosoftOauth
        || h == "outlook.office365.com"
        || h.ends_with(".office365.com")
        || h.ends_with(".outlook.com")
}

/// Entra tenant: `"common"`, `"consumers"`, `"organizations"`, a GUID or a domain.
pub fn valid_tenant(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 100
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

impl OAuthProvider for MicrosoftOAuthProvider {
    fn kind(&self) -> &'static str {
        "microsoft"
    }

    fn display_name(&self) -> &'static str {
        "Microsoft"
    }

    fn default_servers(&self) -> (ServerConfig, ServerConfig) {
        (
            ServerConfig {
                host: "outlook.office365.com".into(),
                port: 993,
                security: Security::Tls,
            },
            ServerConfig {
                host: "smtp.office365.com".into(),
                port: 587,
                security: Security::Starttls,
            },
        )
    }

    fn pending_message(&self) -> &'static str {
        "Waiting for Microsoft authorization"
    }

    fn redirect_uri(&self, cfg: &Config) -> String {
        cfg.microsoft_redirect_uri()
    }

    fn validate_creds(&self, creds: &AccountCredentials) -> Result<(), ApiErr> {
        match creds {
            AccountCredentials::MicrosoftOauth {
                client_id,
                tenant,
                client_secret,
                ..
            } => {
                if client_id.trim().is_empty() {
                    Err(ApiErr::bad_request(
                        "Microsoft application (client) ID is required",
                    ))
                } else if !valid_tenant(tenant.trim()) {
                    Err(ApiErr::bad_request(
                        "Microsoft tenant must be common, consumers, organizations or a tenant ID",
                    ))
                } else if client_secret.as_deref().map(str::trim).unwrap_or("").is_empty() {
                    Err(ApiErr::bad_request(
                        "A client secret is required for server accounts (Web platform app)",
                    ))
                } else {
                    Ok(())
                }
            }
            _ => Err(ApiErr::bad_request("Account does not use Microsoft OAuth")),
        }
    }

    fn extract_client(&self, creds: &AccountCredentials) -> Option<StoredOauthClient> {
        match creds {
            AccountCredentials::MicrosoftOauth {
                client_id,
                tenant,
                client_secret,
                ..
            } if !client_id.trim().is_empty()
                && client_secret
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty()) =>
            {
                Some(StoredOauthClient {
                    client_id: client_id.trim().to_string(),
                    client_secret: client_secret.as_deref().unwrap_or("").trim().to_string(),
                    tenant: Some(if tenant.trim().is_empty() {
                        "common".into()
                    } else {
                        tenant.trim().to_string()
                    }),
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
            AccountCredentials::MicrosoftOauth {
                client_id,
                tenant,
                client_secret,
                refresh_token,
            } => {
                let id = client_id.trim();
                let sec = client_secret.as_deref().map(str::trim).unwrap_or("");
                let t = tenant.trim();
                AccountCredentials::MicrosoftOauth {
                    client_id: if id.is_empty() {
                        saved.client_id.clone()
                    } else {
                        id.to_string()
                    },
                    tenant: if !t.is_empty() {
                        t.to_string()
                    } else {
                        saved.tenant.clone().unwrap_or_else(|| "common".into())
                    },
                    client_secret: Some(if sec.is_empty() {
                        saved.client_secret.clone()
                    } else {
                        sec.to_string()
                    }),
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
        let AccountCredentials::MicrosoftOauth {
            client_id, tenant, ..
        } = creds
        else {
            return Err(ApiErr::bad_request("Account does not use Microsoft OAuth"));
        };
        Ok(microsoft_authorize_url(
            tenant.trim(),
            client_id.trim(),
            &self.redirect_uri(cfg),
            MICROSOFT_MAIL_SCOPES,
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
        let AccountCredentials::MicrosoftOauth {
            client_id,
            tenant,
            client_secret,
            ..
        } = creds
        else {
            return Err(ApiErr::bad_request("Account does not use Microsoft OAuth"));
        };
        Ok((
            microsoft_token_url(tenant.trim()),
            microsoft_code_exchange_body(
                client_id,
                client_secret.as_deref(),
                code,
                &self.redirect_uri(cfg),
                MICROSOFT_MAIL_SCOPES,
                Some(verifier),
            ),
        ))
    }

    fn finish_creds(
        &self,
        creds: AccountCredentials,
        tokens: &TokenResponse,
    ) -> Result<AccountCredentials, (Option<String>, ApiErr)> {
        let AccountCredentials::MicrosoftOauth {
            client_id,
            tenant,
            client_secret,
            refresh_token: old,
        } = creds
        else {
            return Err((
                None,
                ApiErr::bad_request("Account does not use this OAuth provider"),
            ));
        };
        let refresh = tokens.refresh_token.clone().or(old).ok_or_else(|| {
            (
                None,
                ApiErr::auth_failed(
                    "Microsoft did not return a refresh token (is offline_access allowed?)",
                ),
            )
        })?;
        Ok(AccountCredentials::MicrosoftOauth {
            client_id,
            tenant,
            client_secret,
            refresh_token: Some(refresh),
        })
    }

    fn refresh_request(&self, creds: &AccountCredentials) -> Result<(String, String), SyncError> {
        let AccountCredentials::MicrosoftOauth {
            client_id,
            tenant,
            client_secret,
            refresh_token,
        } = creds
        else {
            return Err(SyncError::Internal(
                "expected Microsoft OAuth credentials".into(),
            ));
        };
        let rt = refresh_token
            .as_deref()
            .ok_or_else(|| SyncError::NotReady("Microsoft authorization pending".into()))?;
        Ok((
            microsoft_token_url(tenant.trim()),
            microsoft_refresh_body(client_id, client_secret.as_deref(), rt, MICROSOFT_MAIL_SCOPES),
        ))
    }

    fn rotate_refresh_token(
        &self,
        creds: &AccountCredentials,
        new_refresh_token: &str,
    ) -> Option<AccountCredentials> {
        let AccountCredentials::MicrosoftOauth {
            client_id,
            tenant,
            client_secret,
            refresh_token,
        } = creds
        else {
            return None;
        };
        if refresh_token.as_deref() == Some(new_refresh_token) {
            return None;
        }
        Some(AccountCredentials::MicrosoftOauth {
            client_id: client_id.clone(),
            tenant: tenant.clone(),
            client_secret: client_secret.clone(),
            refresh_token: Some(new_refresh_token.to_string()),
        })
    }
}
