//! Opening authenticated protocol sessions for an account.

use wireshock_types::{Account, AccountCredentials, Provider};

use super::{oauth, SyncError};
use crate::net::{self, Imap, Pop3, Smtp};
use crate::tenant::store::AccountRow;
use crate::tenant::TenantCtx;

pub fn is_gmail(account: &Account) -> bool {
    let h = account.incoming.host.to_ascii_lowercase();
    account.provider == Provider::Gmail || h == "imap.gmail.com" || h.ends_with(".gmail.com") || h.ends_with("googlemail.com")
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
        AccountCredentials::GmailOauth { .. } | AccountCredentials::MicrosoftOauth { .. } => {
            Ok(Secret::Bearer(oauth::access_token(ctx, &account.id, creds).await?))
        }
    }
}

/// Connect + authenticate over IMAP. Retries once with a fresh OAuth token
/// when a cached token is rejected.
pub async fn open_imap(ctx: &TenantCtx, account: &Account, creds: &AccountCredentials) -> Result<Imap, SyncError> {
    for attempt in 0..2 {
        let s = secret(ctx, account, creds).await?;
        let mut c = net::imap_connect(&*ctx.env.net, &account.incoming).await?;
        let res = match &s {
            Secret::Password(p) => c.login(&account.username, p).await,
            Secret::Bearer(t) => c.authenticate_xoauth2(&account.username, t).await,
        };
        match res {
            Ok(()) => return Ok(c),
            Err(e) if e.is_auth() && matches!(s, Secret::Bearer(_)) && attempt == 0 => {
                oauth::invalidate(ctx, &account.id);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(SyncError::Auth("authentication failed".into()))
}

pub async fn open_pop3(ctx: &TenantCtx, account: &Account, creds: &AccountCredentials) -> Result<Pop3, SyncError> {
    for attempt in 0..2 {
        let s = secret(ctx, account, creds).await?;
        let mut c = net::pop3_connect(&*ctx.env.net, &account.incoming).await?;
        let res = match &s {
            Secret::Password(p) => c.login(&account.username, p).await,
            Secret::Bearer(t) => c.authenticate_xoauth2(&account.username, t).await,
        };
        match res {
            Ok(()) => return Ok(c),
            Err(e) if e.is_auth() && matches!(s, Secret::Bearer(_)) && attempt == 0 => {
                oauth::invalidate(ctx, &account.id);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(SyncError::Auth("authentication failed".into()))
}

pub async fn open_smtp(ctx: &TenantCtx, account: &Account, creds: &AccountCredentials) -> Result<Smtp, SyncError> {
    for attempt in 0..2 {
        let s = secret(ctx, account, creds).await?;
        let mut c = net::smtp_connect(&*ctx.env.net, &ctx.env.cfg.ehlo_name, &account.outgoing).await?;
        let res = match &s {
            Secret::Password(p) => c.login(&account.username, p).await,
            Secret::Bearer(t) => c.authenticate_xoauth2(&account.username, t).await,
        };
        match res {
            Ok(()) => return Ok(c),
            Err(e) if e.is_auth() && matches!(s, Secret::Bearer(_)) && attempt == 0 => {
                oauth::invalidate(ctx, &account.id);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(SyncError::Auth("authentication failed".into()))
}
