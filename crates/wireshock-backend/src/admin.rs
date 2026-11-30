//! Instance administration (admin users only):
//!
//! * `GET /api/admin/users` → `Vec<AdminUser>`
//! * `GET /api/admin/invites` → `Vec<Invite>`
//! * `POST /api/admin/invites` (`NewInvite`) → `Invite`
//! * `DELETE /api/admin/invites/:code` → `OkResponse`
//! * `PATCH /api/admin/users/:id` (`UpdateUser { plan }`) → `AdminUser`

use ::http::Method;
use wireshock_types::{AdminUser, Invite, NewInvite, UpdateUser};

use crate::auth::Authed;
use crate::db::{Db, InviteRow};
use crate::env::Env;
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, Request, Response};
use crate::util::{is_plausible_email, normalize_email, now_ms, random_bytes};

pub async fn handle(env: &Env, authed: &Authed, req: &Request, segs: &[&str]) -> ApiResult<Response> {
    if authed.user.is_admin == 0 {
        return Err(ApiErr::forbidden("Administrators only"));
    }
    match (&req.method, segs) {
        (&Method::GET, ["users"]) => http::json(&users(&env.db).await?),
        (&Method::PATCH, ["users", id]) => {
            let body: UpdateUser = req.json()?;
            if let Some(plan) = body.plan {
                if !env.db.set_plan(id, plan).await? {
                    return Err(ApiErr::not_found("User"));
                }
            }
            let user = users(&env.db)
                .await?
                .into_iter()
                .find(|u| u.id == *id)
                .ok_or_else(|| ApiErr::not_found("User"))?;
            http::json(&user)
        }
        (&Method::GET, ["invites"]) => {
            let list: Vec<Invite> = env.db.invites().await?.iter().map(|i| to_api(env, i)).collect();
            http::json(&list)
        }
        (&Method::POST, ["invites"]) => {
            let body: NewInvite = req.json()?;
            let inv = create_invite(&env.db, body, Some(&authed.user.id)).await?;
            http::json(&to_api(env, &inv))
        }
        (&Method::DELETE, ["invites", code]) => {
            if !env.db.delete_invite(code).await? {
                return Err(ApiErr::not_found("Invite"));
            }
            http::ok()
        }
        _ => Err(ApiErr::not_found("Endpoint")),
    }
}

pub async fn users(db: &Db) -> ApiResult<Vec<AdminUser>> {
    Ok(db
        .admin_users()
        .await?
        .into_iter()
        .map(|u| AdminUser {
            id: u.id,
            email: u.email,
            name: u.name,
            is_admin: u.is_admin != 0,
            created_at: u.created_at,
            last_seen_at: u.last_seen_at,
            passkeys: u.passkeys.max(0) as u32,
            plan: crate::db::parse_plan(u.plan.as_deref().unwrap_or("free")),
        })
        .collect())
}

/// Human-friendly code: 10 Crockford base32 characters, `XXXXX-XXXXX`.
pub fn invite_code() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let raw = random_bytes::<10>();
    let chars: String = raw.iter().map(|b| ALPHABET[(*b & 31) as usize] as char).collect();
    format!("{}-{}", &chars[..5], &chars[5..])
}

pub async fn create_invite(db: &Db, body: NewInvite, created_by: Option<&str>) -> ApiResult<InviteRow> {
    let email = match body.email.as_deref().map(normalize_email).filter(|e| !e.is_empty()) {
        Some(e) if !is_plausible_email(&e) => return Err(ApiErr::bad_request("Enter a valid email address")),
        other => other,
    };
    let now = now_ms();
    let days = body.expires_in_days.unwrap_or(7);
    let row = InviteRow {
        code: invite_code(),
        note: body.note.map(|n| n.trim().chars().take(200).collect::<String>()).filter(|n| !n.is_empty()),
        email,
        created_by: created_by.map(str::to_string),
        created_at: now,
        expires_at: (days > 0).then(|| now + days.min(3650) as i64 * 24 * 3600 * 1000),
        used_by: None,
        used_at: None,
    };
    db.insert_invite(&row).await?;
    Ok(row)
}

pub fn invite_url(origin: &str, code: &str) -> String {
    format!("{origin}/#/signup?invite={code}")
}

pub fn to_api(env: &Env, i: &InviteRow) -> Invite {
    Invite {
        code: i.code.clone(),
        url: invite_url(&env.cfg.app_origin, &i.code),
        note: i.note.clone(),
        email: i.email.clone(),
        created_at: i.created_at,
        expires_at: i.expires_at,
        used_at: i.used_at,
        used_by: i.used_by.clone(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn invite_codes_look_right() {
        let c = super::invite_code();
        assert_eq!(c.len(), 11);
        assert_eq!(&c[5..6], "-");
    }
}
