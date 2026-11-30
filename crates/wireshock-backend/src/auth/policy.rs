//! Signup policy (`open` / `invite` / `closed`). The very first user of an
//! instance can always sign up and becomes its admin.

use crate::db::UserRow;
use crate::env::{Env, Signups};
use crate::error::{ApiErr, ApiResult};

/// Normalise a user-typed invite code.
pub fn clean_invite(code: Option<&str>) -> Option<String> {
    code.map(|c| c.trim().to_string()).filter(|c| !c.is_empty() && c.len() <= 64)
}

/// May `email` create a new account? Returns the invite code that will be
/// consumed on creation, if one is needed.
pub async fn check(env: &Env, email: &str, invite: Option<&str>) -> ApiResult<Option<String>> {
    if env.db.user_count().await? == 0 {
        return Ok(None);
    }
    match env.cfg.signups {
        Signups::Open => Ok(None),
        Signups::Closed => Err(ApiErr::signups_closed()),
        Signups::Invite => {
            let code = clean_invite(invite)
                .ok_or_else(|| ApiErr::invite_required("An invite code is required to sign up on this server"))?;
            let valid = env.db.invite(&code).await?.is_some_and(|i| {
                i.used_at.is_none()
                    && i.expires_at.map(|t| t > crate::util::now_ms()).unwrap_or(true)
                    && i.email.as_deref().map(|e| e.eq_ignore_ascii_case(email)).unwrap_or(true)
            });
            if valid {
                Ok(Some(code))
            } else {
                Err(ApiErr::invalid_invite("This invite code is invalid, expired or already used"))
            }
        }
    }
}

/// Create a user if the policy allows it, consuming the invite.
pub async fn create_user(
    env: &Env,
    email: &str,
    name: Option<&str>,
    avatar_url: Option<&str>,
    verified: bool,
    webauthn_handle: Option<&str>,
    invite: Option<&str>,
) -> ApiResult<UserRow> {
    let code = check(env, email, invite).await?;
    if let Some(code) = &code {
        if !env.db.consume_invite(code, email, email).await? {
            return Err(ApiErr::invalid_invite("This invite code is invalid, expired or already used"));
        }
    }
    let user = env.db.create_user(email, name, avatar_url, verified, webauthn_handle).await?;
    if let Some(code) = &code {
        env.db.set_invite_user(code, &user.id).await?;
    }
    if user.is_admin != 0 {
        log::info!("first user {} created as instance admin", user.id);
    }
    Ok(user)
}
