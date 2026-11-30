//! Opening authenticated protocol sessions for an account.

use std::future::Future;

use wireshock_mail::MailError;
use wireshock_types::{Account, AccountCredentials};

use super::{oauth, SyncError};
use crate::net::{self, Imap, Pop3, Smtp};
use crate::tenant::store::AccountRow;
use crate::tenant::TenantCtx;

pub fn is_gmail(account: &Account) -> bool {
    crate::providers::gmail::matches_account(account)
}

/// Decrypt the stored credentials of an account.
pub fn load_creds(ctx: &TenantCtx, row: &AccountRow) -> Result<AccountCredentials, SyncError> {
    let blob = row
        .creds
        .as_deref()
        .ok_or_else(|| SyncError::NotReady("Credentials missing".into()))?;
    let plain = ctx
        .cipher()?
        .decrypt(blob, &row.id)
        .map_err(|_| SyncError::Internal("could not decrypt credentials".into()))?;
    serde_json::from_slice(&plain).map_err(|e| SyncError::Internal(format!("bad credentials: {e}")))
}

pub enum Secret {
    Password(String),
    Bearer(String),
}

pub async fn secret(ctx: &TenantCtx, account: &Account, creds: &AccountCredentials) -> Result<Secret, SyncError> {
    match creds {
        AccountCredentials::Password { password } => Ok(Secret::Password(password.clone())),
        _ if crate::providers::oauth_for_creds(creds).is_some() => {
            Ok(Secret::Bearer(oauth::access_token(ctx, &account.id, creds).await?))
        }
        _ => Err(SyncError::Internal("unsupported credential type".into())),
    }
}

/// Shared connect + authenticate retry loop: retries once with a fresh OAuth
/// token when a cached access token is rejected by the server.
async fn open_with_auth_retry<C, F, Fut>(
    ctx: &TenantCtx,
    account: &Account,
    creds: &AccountCredentials,
    mut connect_and_auth: F,
) -> Result<C, SyncError>
where
    F: FnMut(Secret) -> Fut,
    Fut: Future<Output = Result<C, MailError>>,
{
    for attempt in 0..2 {
        let s = secret(ctx, account, creds).await?;
        let is_bearer = matches!(s, Secret::Bearer(_));
        match connect_and_auth(s).await {
            Ok(client) => return Ok(client),
            Err(e) if e.is_auth() && is_bearer && attempt == 0 => {
                oauth::invalidate(ctx, &account.id);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(SyncError::Auth("authentication failed".into()))
}

/// Connect + authenticate over IMAP. Retries once with a fresh OAuth token
/// when a cached token is rejected.
pub async fn open_imap(ctx: &TenantCtx, account: &Account, creds: &AccountCredentials) -> Result<Imap, SyncError> {
    open_with_auth_retry(ctx, account, creds, |s| async move {
        let mut c = net::imap_connect(&*ctx.env.net, &account.incoming).await?;
        match &s {
            Secret::Password(p) => c.login(&account.username, p).await?,
            Secret::Bearer(t) => c.authenticate_xoauth2(&account.username, t).await?,
        }
        Ok(c)
    })
    .await
}

pub async fn open_pop3(ctx: &TenantCtx, account: &Account, creds: &AccountCredentials) -> Result<Pop3, SyncError> {
    open_with_auth_retry(ctx, account, creds, |s| async move {
        let mut c = net::pop3_connect(&*ctx.env.net, &account.incoming).await?;
        match &s {
            Secret::Password(p) => c.login(&account.username, p).await?,
            Secret::Bearer(t) => c.authenticate_xoauth2(&account.username, t).await?,
        }
        Ok(c)
    })
    .await
}

pub async fn open_smtp(ctx: &TenantCtx, account: &Account, creds: &AccountCredentials) -> Result<Smtp, SyncError> {
    open_with_auth_retry(ctx, account, creds, |s| async move {
        let mut c = net::smtp_connect(&*ctx.env.net, &ctx.env.cfg.ehlo_name, &account.outgoing).await?;
        match &s {
            Secret::Password(p) => c.login(&account.username, p).await?,
            Secret::Bearer(t) => c.authenticate_xoauth2(&account.username, t).await?,
        }
        Ok(c)
    })
    .await
}
