//! Authentication: sessions, magic links + 6-digit email codes, passkeys,
//! Sign in with Google, and the signup policy.

pub mod android;
pub mod google;
pub mod passkey;
pub mod policy;
pub mod webauthn;

use serde::{Deserialize, Serialize};
use wireshock_types::{AuthMethods, SessionInfo};

use crate::db::{EmailCodeOutcome, UserRow};
use crate::env::{Config, Env};
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, Request, Response};
use crate::mailer;
use crate::util::{is_plausible_email, normalize_email, now_ms, random_code, random_token, token_hash};

pub use crate::http::with_cookie;

pub const SESSION_COOKIE: &str = "ws_session";
const SESSION_MAX_AGE_S: i64 = 30 * 24 * 3600;
/// Sessions are extended (and the cookie re-issued) at most once a day.
const ROLL_INTERVAL_MS: i64 = 24 * 3600 * 1000;

/// An authenticated request.
pub struct Authed {
    pub user: UserRow,
    pub session_hash: String,
    pub session_created_at: i64,
    /// `Set-Cookie` to attach when the rolling session was extended.
    pub refresh_cookie: Option<String>,
}

impl Authed {
    pub fn require_recent_sign_in(&self) -> ApiResult<()> {
        if now_ms() - self.session_created_at > 5 * 60 * 1000 {
            return Err(ApiErr::forbidden("Sign in again before performing this action."));
        }
        Ok(())
    }
}

pub fn session_cookie(cfg: &Config, token: &str) -> String {
    format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={SESSION_MAX_AGE_S}{}",
        if cfg.secure_cookies() { "; Secure" } else { "" }
    )
}

pub fn clear_cookie(cfg: &Config, name: &str) -> String {
    format!(
        "{name}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{}",
        if cfg.secure_cookies() { "; Secure" } else { "" }
    )
}

pub async fn authenticate(env: &Env, req: &Request) -> ApiResult<Option<Authed>> {
    let Some(token) = req.cookie(SESSION_COOKIE).filter(|t| t.len() >= 32 && t.len() < 128) else {
        return Ok(None);
    };
    let hash = token_hash(&token);
    let Some(session) = env.db.session(&hash).await? else {
        return Ok(None);
    };
    let Some(user) = env.db.user_by_id(&session.user_id).await? else {
        return Ok(None);
    };
    if user.auth_generation != session.auth_generation {
        return Ok(None);
    }
    let mut refresh_cookie = None;
    if now_ms() - session.last_seen_at > ROLL_INTERVAL_MS {
        env.db.touch_session(&hash).await?;
        refresh_cookie = Some(session_cookie(&env.cfg, &token));
    }
    Ok(Some(Authed {
        user,
        session_hash: hash,
        session_created_at: session.created_at,
        refresh_cookie,
    }))
}

/// Create a session for `user_id`, returning the `Set-Cookie` header value.
pub async fn start_session(env: &Env, req: &Request, user: &UserRow) -> ApiResult<String> {
    let token = random_token();
    let ua = req.header("user-agent").map(|u| u.chars().take(256).collect::<String>());
    env.db.insert_session(&token_hash(&token), &user.id, ua.as_deref(), user.auth_generation).await?;
    Ok(session_cookie(&env.cfg, &token))
}

pub fn methods(env: &Env) -> AuthMethods {
    AuthMethods {
        passkey: true,
        magic_link: env.mailer.is_some() || env.cfg.dev_mode,
        google: env.cfg.google_login.is_some(),
    }
}

pub fn session_info(env: &Env, user: Option<&UserRow>) -> SessionInfo {
    SessionInfo {
        user: user.map(|row| {
            let mut user = row.to_api();
            user.is_admin = crate::admin::is_admin(env, row);
            user
        }),
        methods: methods(env),
    }
}

/// Find the user for a verified email, creating one (subject to the signup
/// policy) when there is none.
pub async fn verified_user(
    env: &Env,
    email: &str,
    name: Option<&str>,
    avatar_url: Option<&str>,
    invite: Option<&str>,
) -> ApiResult<UserRow> {
    if let Some(u) = env.db.existing_user_for_verified_email(email, name, avatar_url).await? {
        return Ok(u);
    }
    policy::create_user(env, email, name, avatar_url, true, None, invite).await
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub async fn get_session(env: &Env, authed: Option<&Authed>) -> ApiResult<Response> {
    http::json(&session_info(env, authed.map(|a| &a.user)))
}

pub async fn logout(env: &Env, authed: Option<&Authed>) -> ApiResult<Response> {
    if let Some(a) = authed {
        env.db.delete_session(&a.session_hash).await?;
    }
    with_cookie(http::ok()?, &clear_cookie(&env.cfg, SESSION_COOKIE))
}

/// `POST /api/auth/magic-link` body: `MagicLinkRequest` plus an optional
/// invite code (`invite_code`; legacy key `invite` still accepted).
#[derive(Deserialize)]
struct MagicLinkBody {
    email: String,
    #[serde(default)]
    invite_code: Option<String>,
    #[serde(default)]
    invite: Option<String>,
}

#[derive(Serialize)]
struct MagicLinkResponse {
    ok: bool,
    /// Only in dev mode when no mailer is configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    dev_link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dev_code: Option<String>,
}

fn email_code_hash(email: &str, code: &str) -> String {
    token_hash(&format!("{email}:{code}"))
}

pub async fn request_magic_link(env: &Env, req: &Request) -> ApiResult<Response> {
    let body: MagicLinkBody = req.json()?;
    let email = normalize_email(&body.email);
    if !is_plausible_email(&email) {
        return Err(ApiErr::bad_request("Enter a valid email address"));
    }
    if !env.db.rate_limit(&format!("ml:ip:{}", req.ip), 10, 15 * 60 * 1000).await?
        || !env
            .db
            .rate_limit(&format!("ml:em:{}", token_hash(&email)), 5, 60 * 60 * 1000)
            .await?
    {
        return Err(ApiErr::rate_limited());
    }
    // New addresses must be allowed to sign up before we send anything.
    let invite = policy::clean_invite(body.invite_code.as_deref().or(body.invite.as_deref()));
    if env.db.user_by_email(&email).await?.is_none() {
        policy::check(env, &email, invite.as_deref()).await?;
    }

    if env.mailer.is_none() && !env.cfg.dev_mode {
        return Err(ApiErr::not_configured("Email sign-in"));
    }

    let token = random_token();
    let code = random_code();
    env.db
        .insert_magic_link(&token_hash(&token), &email, &email_code_hash(&email, &code), invite.as_deref())
        .await?;
    let link = format!("{}/api/auth/magic/verify?token={token}", env.cfg.app_origin);

    let mut delivered = false;
    if let Some(m) = &env.mailer {
        match m.send(&mailer::magic_link_email(&email, &link, &code)).await {
            Ok(()) => delivered = true,
            Err(_) => log::error!("sign-in email delivery via {} failed", m.kind()),
        }
    }
    if env.cfg.dev_mode {
        // Local development only (mail bindings are simulated or absent):
        // hand the link/code straight back.
        return http::json(&MagicLinkResponse { ok: true, dev_link: Some(link), dev_code: Some(code) });
    }
    match (delivered, env.mailer.is_some()) {
        (false, true) => Err(ApiErr::internal("Could not send the sign-in email, try again")),
        _ => http::json(&MagicLinkResponse { ok: true, dev_link: None, dev_code: None }),
    }
}

pub async fn verify_magic_link(env: &Env, req: &Request) -> ApiResult<Response> {
    let token = req.query.get("token").cloned().unwrap_or_default();
    if !env.db.rate_limit(&format!("mlv:ip:{}", req.ip), 30, 15 * 60 * 1000).await? {
        return http::redirect("/#/login?error=rate_limited");
    }
    if token.len() < 32 || token.len() > 128 {
        return http::redirect("/#/login?error=link_invalid");
    }
    let Some((email, invite)) = env.db.consume_magic_link(&token_hash(&token)).await? else {
        return http::redirect("/#/login?error=link_expired");
    };
    let user = match verified_user(env, &email, None, None, invite.as_deref()).await {
        Ok(u) => u,
        Err(e) if e.code == "invite_required" || e.code == "invalid_invite" || e.code == "signups_closed" => {
            return http::redirect(&format!("/#/login?error={}", e.code));
        }
        Err(e) => return Err(e),
    };
    let cookie = start_session(env, req, &user).await?;
    with_cookie(http::redirect("/")?, &cookie)
}

/// `POST /api/auth/email-code/verify` — `EmailCodeVerify` → `SessionInfo`.
pub async fn verify_email_code(env: &Env, req: &Request) -> ApiResult<Response> {
    let body: wireshock_types::EmailCodeVerify = req.json()?;
    let email = normalize_email(&body.email);
    let code: String = body.code.chars().filter(|c| c.is_ascii_digit()).collect();
    if !is_plausible_email(&email) || code.len() != 6 {
        return Err(ApiErr::bad_request("Enter the 6-digit code from the email"));
    }
    if !env.db.rate_limit(&format!("mlc:ip:{}", req.ip), 30, 15 * 60 * 1000).await? {
        return Err(ApiErr::rate_limited());
    }
    let invite = match env.db.verify_email_code(&email, &email_code_hash(&email, &code)).await? {
        EmailCodeOutcome::Ok { invite } => invite,
        EmailCodeOutcome::Wrong => return Err(ApiErr::auth_failed("That code is not correct")),
        EmailCodeOutcome::TooManyAttempts => {
            return Err(ApiErr::auth_failed("Too many attempts. Request a new code."))
        }
        EmailCodeOutcome::Expired => {
            return Err(ApiErr::auth_failed("This code has expired. Request a new one."))
        }
    };
    let user = verified_user(env, &email, None, None, invite.as_deref()).await?;
    let cookie = start_session(env, req, &user).await?;
    with_cookie(http::json(&session_info(env, Some(&user)))?, &cookie)
}
