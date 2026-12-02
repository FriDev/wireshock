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
use crate::db::{AdminUserRow, Db, InviteRow, UserRow};
use serde::{Deserialize, Serialize};
use crate::env::Env;
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, Request, Response};
use crate::util::{is_plausible_email, normalize_email, now_ms, random_bytes};

const HOSTED_ADMIN_EMAIL: &str = "kaushal@wireshock.com";

pub(crate) fn can_administer(self_hosted: bool, email: &str, verified: bool, instance_admin: bool) -> bool {
    if self_hosted {
        instance_admin
    } else {
        verified && email.eq_ignore_ascii_case(HOSTED_ADMIN_EMAIL)
    }
}

pub fn is_admin(env: &Env, user: &UserRow) -> bool {
    can_administer(env.cfg.self_hosted, &user.email, user.email_verified != 0, user.is_admin != 0)
}

pub async fn handle(env: &Env, authed: &Authed, req: &Request, segs: &[&str]) -> ApiResult<Response> {
    if !is_admin(env, &authed.user) {
        return Err(ApiErr::forbidden("Administrators only"));
    }
    match (&req.method, segs) {
        (&Method::GET, ["overview"]) if !env.cfg.self_hosted => overview(env).await,
        (&Method::GET, ["users"]) if req.query.contains_key("page") => user_page(env, req).await,
        (&Method::GET, ["users"]) => http::json(&instance_users(&env.db, env.cfg.self_hosted).await?),
        (&Method::PATCH, ["users", id]) => {
            let body: UpdateUser = req.json()?;
            if let Some(plan) = body.plan {
                if !env.db.set_plan(id, plan).await? {
                    return Err(ApiErr::not_found("User"));
                }
            }
            let row = env.db.admin_user(id).await?.ok_or_else(|| ApiErr::not_found("User"))?;
            let user = user_to_api(row, env.cfg.self_hosted);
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
    instance_users(db, true).await
}

async fn instance_users(db: &Db, self_hosted: bool) -> ApiResult<Vec<AdminUser>> {
    Ok(db.admin_users().await?.into_iter().map(|user| user_to_api(user, self_hosted)).collect())
}

fn user_to_api(u: AdminUserRow, self_hosted: bool) -> AdminUser {
    AdminUser {
        is_admin: can_administer(self_hosted, &u.email, u.email_verified != 0, u.is_admin != 0),
        id: u.id,
        email: u.email,
        name: u.name,
        created_at: u.created_at,
        last_seen_at: u.last_seen_at,
        passkeys: u.passkeys.max(0) as u32,
        plan: crate::db::parse_plan(u.plan.as_deref().unwrap_or("free")),
        paid_accounts: u.paid_accounts,
        email_verified: u.email_verified != 0,
    }
}

async fn user_page(env: &Env, req: &Request) -> ApiResult<Response> {
    const PAGE_SIZE: u32 = 25;
    let page = req.query.get("page").and_then(|p| p.parse::<u32>().ok())
        .and_then(|p| p.checked_mul(PAGE_SIZE))
        .ok_or_else(|| ApiErr::bad_request("Invalid page"))?;
    let search = req.query.get("q").map(|q| q.trim().chars().take(254).collect::<String>().to_lowercase())
        .unwrap_or_default();
    let mut rows = env.db.admin_user_page(&search, page, PAGE_SIZE + 1).await?;
    let more = rows.len() > PAGE_SIZE as usize;
    rows.truncate(PAGE_SIZE as usize);
    let users: Vec<_> = rows.into_iter().map(|u| user_to_api(u, env.cfg.self_hosted)).collect();
    http::json(&serde_json::json!({ "users": users, "more": more }))
}

const DAY_MS: i64 = 86_400_000;

#[derive(Deserialize, Serialize)]
struct Totals {
    users: i64,
    verified: i64,
    paid: i64,
    paid_mailboxes: i64,
    passkey_users: i64,
    active_7d: i64,
    active_30d: i64,
    new_7d: i64,
    open_invites: i64,
}

#[derive(Deserialize, Serialize)]
struct SignupDay {
    day: i64,
    count: i64,
}

#[derive(Deserialize, Serialize)]
struct WatchCounts {
    active: i64,
    expiring: i64,
    expired: i64,
}

#[derive(Deserialize, Serialize)]
struct Housekeeping {
    scheduled_at: i64,
    finished_at: i64,
    succeeded: i64,
    last_success_at: Option<i64>,
}

async fn overview(env: &Env) -> ApiResult<Response> {
    let now = now_ms();
    let today = now.div_euclid(DAY_MS);
    let totals: Totals = env.db.first(
        "SELECT COUNT(*) AS users,
                COUNT(*) FILTER (WHERE email_verified = 1) AS verified,
                COUNT(*) FILTER (WHERE paid_accounts > 0) AS paid,
                COALESCE(SUM(paid_accounts), 0) AS paid_mailboxes,
                COUNT(*) FILTER (WHERE EXISTS (
                    SELECT 1 FROM passkeys k WHERE k.user_id = u.id AND k.auth_generation = u.auth_generation
                )) AS passkey_users,
                COUNT(*) FILTER (WHERE EXISTS (
                    SELECT 1 FROM sessions s WHERE s.user_id = u.id AND s.auth_generation = u.auth_generation AND s.last_seen_at >= ?1
                )) AS active_7d,
                COUNT(*) FILTER (WHERE EXISTS (
                    SELECT 1 FROM sessions s WHERE s.user_id = u.id AND s.auth_generation = u.auth_generation AND s.last_seen_at >= ?2
                )) AS active_30d,
                COUNT(*) FILTER (WHERE u.created_at >= ?3) AS new_7d,
                (SELECT COUNT(*) FROM invites WHERE used_at IS NULL AND (expires_at IS NULL OR expires_at > ?4)) AS open_invites
         FROM users u", p![now - 7 * DAY_MS, now - 30 * DAY_MS, (today - 6) * DAY_MS, now],
    ).await?.ok_or_else(|| ApiErr::internal("Admin totals unavailable"))?;
    let totals_query_ms = (now_ms() - now).max(0);
    let signups: Vec<SignupDay> = env.db.all(
        "SELECT CAST(created_at / ?1 AS INTEGER) AS day, COUNT(*) AS count FROM users
         WHERE created_at >= ?2 AND created_at < ?3 GROUP BY day ORDER BY day",
        p![DAY_MS, (today - 29) * DAY_MS, (today + 1) * DAY_MS],
    ).await?;
    let housekeeping: Option<Housekeeping> = env.db.first(
        "SELECT scheduled_at, finished_at, succeeded, last_success_at FROM housekeeping_status WHERE singleton = 1", p![],
    ).await?;
    let watches: WatchCounts = env.db.first(
        "SELECT COUNT(*) FILTER (WHERE expires_at > ?1) AS active,
                COUNT(*) FILTER (WHERE expires_at > ?1 AND expires_at <= ?2) AS expiring,
                COUNT(*) FILTER (WHERE expires_at <= ?1) AS expired
         FROM gmail_watches", p![now, now + DAY_MS],
    ).await?.ok_or_else(|| ApiErr::internal("Gmail watch counts unavailable"))?;
    http::json(&serde_json::json!({
        "totals": totals,
        "today": today,
        "signups": signups,
        "signup_policy": env.cfg.signups.as_str(),
        "health": {
            "checked_at": now_ms(),
            "totals_query_ms": totals_query_ms,
            "housekeeping": housekeeping,
            "gmail_watches": watches,
            "email_sign_in": env.mailer.is_some(),
            "google_sign_in": env.cfg.google_login.is_some(),
            "push": env.cfg.vapid_private_key.is_some()
        }
    }))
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
    fn hosted_access_uses_verified_email_and_self_hosted_uses_the_instance_role() {
        let check = super::can_administer;
        assert!(check(false, "Kaushal@wireshock.com", true, false));
        assert!(!check(false, "kaushal@wireshock.com", false, true));
        assert!(!check(false, "another@wireshock.com", true, true));
        assert!(!check(false, "kaushal@wireshock.com.example.com", true, true));
        assert!(check(true, "another@example.com", false, true));
        assert!(!check(true, "kaushal@wireshock.com", true, false));
    }

    #[test]
    fn invite_codes_look_right() {
        let c = super::invite_code();
        assert_eq!(c.len(), 11);
        assert_eq!(&c[5..6], "-");
    }
}
