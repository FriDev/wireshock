//! Passkey (WebAuthn) ceremonies: signup, discoverable login, add/remove.

use serde::Deserialize;
use serde_json::{json, Value};
use wireshock_types::{PasskeyFinish, PasskeyInfo, PasskeyOptions};

use super::webauthn::{self, RelyingParty, ALG_EDDSA, ALG_ES256, ALG_RS256};
use super::{policy, session_info, start_session, with_cookie, Authed};
use crate::db::{ChallengeRow, PasskeyRow};
use crate::env::Env;
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, Request, Response};
use crate::util::{
    b64url, b64url_decode, describe_user_agent, is_plausible_email, new_id, normalize_email, now_ms,
    random_bytes,
};

/// `PasskeySignupRequest` (`invite_code`; legacy key `invite` still accepted).
#[derive(Deserialize)]
struct SignupBody {
    email: String,
    name: Option<String>,
    #[serde(default)]
    invite_code: Option<String>,
    #[serde(default)]
    invite: Option<String>,
}

const TIMEOUT_MS: i64 = 300_000;

fn rp(env: &Env) -> RelyingParty<'_> {
    RelyingParty {
        rp_id: &env.cfg.rp_id,
        origin: &env.cfg.app_origin,
        android_origin: env.cfg.android_signing_digest().map(|digest| {
            format!("android:apk-key-hash:{}", b64url(&digest))
        }),
        require_user_verification: true,
    }
}

async fn rate_limit(env: &Env, req: &Request) -> ApiResult<()> {
    if env.db.rate_limit(&format!("pk:ip:{}", req.ip), 60, 10 * 60 * 1000).await? {
        Ok(())
    } else {
        Err(ApiErr::rate_limited())
    }
}

#[allow(clippy::too_many_arguments)]
async fn new_challenge(
    env: &Env,
    kind: &str,
    user_id: Option<&str>,
    email: Option<&str>,
    name: Option<&str>,
    user_handle: Option<&str>,
    invite: Option<&str>,
) -> ApiResult<ChallengeRow> {
    let now = now_ms();
    let row = ChallengeRow {
        id: new_id("chl"),
        challenge: b64url(&random_bytes::<32>()),
        kind: kind.into(),
        user_id: user_id.map(Into::into),
        email: email.map(Into::into),
        name: name.map(Into::into),
        user_handle: user_handle.map(Into::into),
        created_at: now,
        expires_at: now + crate::db::CHALLENGE_TTL_MS,
        invite: invite.map(Into::into),
    };
    env.db.insert_challenge(&row).await?;
    Ok(row)
}

fn creation_options(
    env: &Env,
    challenge: &ChallengeRow,
    user_handle: &str,
    email: &str,
    display_name: &str,
    exclude: &[PasskeyRow],
) -> Value {
    json!({
        "rp": { "id": env.cfg.rp_id, "name": env.cfg.instance_name.clone().unwrap_or_else(|| "WireShock".into()) },
        "user": { "id": user_handle, "name": email, "displayName": display_name },
        "challenge": challenge.challenge,
        "pubKeyCredParams": [
            { "type": "public-key", "alg": ALG_ES256 },
            { "type": "public-key", "alg": ALG_EDDSA },
            { "type": "public-key", "alg": ALG_RS256 },
        ],
        "timeout": TIMEOUT_MS,
        "attestation": "none",
        "authenticatorSelection": {
            "residentKey": "required",
            "requireResidentKey": true,
            "userVerification": "required",
        },
        "excludeCredentials": exclude.iter().map(|p| {
            let transports: Value = p.transports.as_deref()
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or_else(|| json!([]));
            json!({ "type": "public-key", "id": p.id, "transports": transports })
        }).collect::<Vec<_>>(),
        "hints": ["client-device"],
        "extensions": { "credProps": true },
    })
}

fn passkey_name(req: &Request, reg: &webauthn::Registration) -> String {
    let ua = req.header("user-agent").unwrap_or_default();
    let device = describe_user_agent(&ua);
    if reg.backup_eligible {
        format!("Synced passkey ({device})")
    } else {
        format!("Passkey ({device})")
    }
}

fn verify_reg(env: &Env, challenge: &ChallengeRow, cred: &Value) -> ApiResult<webauthn::Registration> {
    let raw = b64url_decode(&challenge.challenge).ok_or_else(|| ApiErr::internal("bad challenge"))?;
    webauthn::verify_registration(cred, &raw, &rp(env))
        .map_err(|e| ApiErr::auth_failed(format!("Passkey registration failed: {e}")))
}

async fn store_passkey(env: &Env, req: &Request, user: &crate::db::UserRow, reg: &webauthn::Registration) -> ApiResult<()> {
    let id = b64url(&reg.credential_id);
    if env.db.passkey(&id).await?.is_some() {
        return Err(ApiErr::conflict("This passkey is already registered"));
    }
    env.db
        .insert_passkey(&PasskeyRow {
            id,
            user_id: user.id.clone(),
            auth_generation: user.auth_generation,
            public_key: b64url(&reg.public_key),
            alg: reg.alg,
            sign_count: reg.sign_count as i64,
            transports: Some(serde_json::to_string(&reg.transports).unwrap_or_else(|_| "[]".into())),
            name: passkey_name(req, reg),
            backup_eligible: reg.backup_eligible as i64,
            backed_up: reg.backed_up as i64,
            created_at: now_ms(),
            last_used_at: None,
        })
        .await
}

// -- signup (new user) --------------------------------------------------------

pub async fn signup_options(env: &Env, req: &Request) -> ApiResult<Response> {
    if env.mailer.is_some() || env.cfg.dev_mode {
        return Err(ApiErr::forbidden("Verify your email before adding a passkey."));
    }
    rate_limit(env, req).await?;
    let body: SignupBody = req.json()?;
    let email = normalize_email(&body.email);
    if !is_plausible_email(&email) {
        return Err(ApiErr::bad_request("Enter a valid email address"));
    }
    if env.db.user_by_email(&email).await?.is_some() {
        return Err(ApiErr::conflict(
            "An account with this email already exists. Sign in, then add a passkey in Settings.",
        ));
    }
    let invite = policy::check(env, &email, body.invite_code.as_deref().or(body.invite.as_deref())).await?;
    let name = body.name.map(|n| n.trim().chars().take(80).collect::<String>()).filter(|n| !n.is_empty());
    let handle = b64url(&random_bytes::<16>());
    let ch = new_challenge(env, "signup", None, Some(&email), name.as_deref(), Some(&handle), invite.as_deref()).await?;
    let display = name.clone().unwrap_or_else(|| email.clone());
    http::json(&PasskeyOptions {
        challenge_id: ch.id.clone(),
        public_key: creation_options(env, &ch, &handle, &email, &display, &[]),
    })
}

pub async fn signup_finish(env: &Env, req: &Request) -> ApiResult<Response> {
    if env.mailer.is_some() || env.cfg.dev_mode {
        return Err(ApiErr::forbidden("Verify your email before adding a passkey."));
    }
    rate_limit(env, req).await?;
    let body: PasskeyFinish = req.json()?;
    let ch = env
        .db
        .take_challenge(&body.challenge_id, "signup")
        .await?
        .ok_or_else(|| ApiErr::bad_request("Passkey challenge expired, try again"))?;
    let reg = verify_reg(env, &ch, &body.credential)?;
    let email = ch.email.clone().ok_or_else(|| ApiErr::internal("challenge without email"))?;
    if env.db.user_by_email(&email).await?.is_some() {
        return Err(ApiErr::conflict("An account with this email already exists"));
    }
    let user = policy::create_user(
        env,
        &email,
        ch.name.as_deref(),
        None,
        false,
        ch.user_handle.as_deref(),
        ch.invite.as_deref(),
    )
    .await?;
    store_passkey(env, req, &user, &reg).await?;
    let cookie = start_session(env, req, &user).await?;
    with_cookie(http::json(&session_info(env, Some(&user)))?, &cookie)
}

// -- discoverable login ---------------------------------------------------------

pub async fn login_options(env: &Env, req: &Request) -> ApiResult<Response> {
    rate_limit(env, req).await?;
    let ch = new_challenge(env, "login", None, None, None, None, None).await?;
    http::json(&PasskeyOptions {
        challenge_id: ch.id.clone(),
        public_key: json!({
            "challenge": ch.challenge,
            "rpId": env.cfg.rp_id,
            "timeout": TIMEOUT_MS,
            "userVerification": "required",
            "allowCredentials": [],
        }),
    })
}

pub async fn login_finish(env: &Env, req: &Request) -> ApiResult<Response> {
    rate_limit(env, req).await?;
    let body: PasskeyFinish = req.json()?;
    let ch = env
        .db
        .take_challenge(&body.challenge_id, "login")
        .await?
        .ok_or_else(|| ApiErr::bad_request("Passkey challenge expired, try again"))?;
    let cred_id = webauthn::credential_id(&body.credential)
        .map_err(|e| ApiErr::bad_request(e.to_string()))?;
    let pk = env
        .db
        .passkey(&b64url(&cred_id))
        .await?
        .ok_or_else(|| ApiErr::auth_failed("This passkey is not registered with WireShock"))?;
    let public_key = b64url_decode(&pk.public_key).ok_or_else(|| ApiErr::internal("corrupt passkey"))?;
    let raw = b64url_decode(&ch.challenge).ok_or_else(|| ApiErr::internal("bad challenge"))?;
    let assertion = webauthn::verify_authentication(
        &body.credential,
        &raw,
        &rp(env),
        &public_key,
        pk.sign_count.max(0) as u32,
    )
    .map_err(|e| ApiErr::auth_failed(format!("Passkey sign-in failed: {e}")))?;
    let user = env
        .db
        .user_by_id(&pk.user_id)
        .await?
        .ok_or_else(|| ApiErr::auth_failed("Account no longer exists"))?;
    if user.auth_generation != pk.auth_generation {
        return Err(ApiErr::auth_failed("This passkey is no longer registered with WireShock"));
    }
    if let Some(handle) = &assertion.user_handle {
        if b64url(handle) != user.webauthn_handle {
            return Err(ApiErr::auth_failed("Passkey does not belong to this account"));
        }
    }
    env.db
        .update_passkey_use(&pk.id, assertion.new_sign_count as i64, assertion.backed_up)
        .await?;
    let cookie = start_session(env, req, &user).await?;
    with_cookie(http::json(&session_info(env, Some(&user)))?, &cookie)
}

// -- signed-in management ---------------------------------------------------------

pub async fn register_options(env: &Env, authed: &Authed, req: &Request) -> ApiResult<Response> {
    rate_limit(env, req).await?;
    let user = &authed.user;
    let existing = env.db.passkeys_for_user(&user.id).await?;
    let ch = new_challenge(env, "register", Some(&user.id), None, None, None, None).await?;
    let display = user.name.clone().unwrap_or_else(|| user.email.clone());
    http::json(&PasskeyOptions {
        challenge_id: ch.id.clone(),
        public_key: creation_options(env, &ch, &user.webauthn_handle, &user.email, &display, &existing),
    })
}

pub async fn register_finish(env: &Env, authed: &Authed, req: &Request) -> ApiResult<Response> {
    rate_limit(env, req).await?;
    let body: PasskeyFinish = req.json()?;
    let ch = env
        .db
        .take_challenge(&body.challenge_id, "register")
        .await?
        .ok_or_else(|| ApiErr::bad_request("Passkey challenge expired, try again"))?;
    if ch.user_id.as_deref() != Some(authed.user.id.as_str()) {
        return Err(ApiErr::forbidden("Challenge belongs to another session"));
    }
    let reg = verify_reg(env, &ch, &body.credential)?;
    store_passkey(env, req, &authed.user, &reg).await?;
    list(env, authed).await
}

pub async fn list(env: &Env, authed: &Authed) -> ApiResult<Response> {
    let rows = env.db.passkeys_for_user(&authed.user.id).await?;
    let out: Vec<PasskeyInfo> = rows
        .into_iter()
        .map(|p| PasskeyInfo {
            id: p.id,
            name: p.name,
            created_at: p.created_at,
            last_used_at: p.last_used_at,
        })
        .collect();
    http::json(&out)
}

pub async fn delete(env: &Env, authed: &Authed, id: &str) -> ApiResult<Response> {
    if !env.db.delete_passkey(&authed.user.id, id).await? {
        return Err(ApiErr::not_found("Passkey"));
    }
    http::ok()
}
