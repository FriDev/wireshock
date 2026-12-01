//! First-party Android OAuth client. WireShock federates sign-in with Google
//! then exchanges its own authorization code for a WireShock session.

use serde::{Deserialize, Serialize};
use wireshock_mail::oauth::form_encode;

use super::{google, session_info, start_session, with_cookie};
use crate::db::OAuthStateRow;
use crate::env::Env;
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, Request, Response};
use crate::util::{now_ms, random_token, token_hash};

const CLIENT_ID: &str = "com.wireshock.android";
const REDIRECT: &str = "com.wireshock.android:/oauth2redirect";
const CODE_TTL_MS: i64 = 2 * 60 * 1000;

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Authorization {
    state: String,
    challenge: String,
}

fn is_token(s: &str) -> bool {
    s.len() == 43
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn validate_authorize(req: &Request) -> ApiResult<Authorization> {
    let field = |name| req.query.get(name).map(String::as_str).unwrap_or("");
    if field("client_id") != CLIENT_ID
        || field("redirect_uri") != REDIRECT
        || field("response_type") != "code"
        || field("code_challenge_method") != "S256"
        || !is_token(field("state"))
        || !is_token(field("code_challenge"))
    {
        return Err(ApiErr::bad_request(
            "Invalid WireShock Android authorization request",
        ));
    }
    Ok(Authorization {
        state: field("state").into(),
        challenge: field("code_challenge").into(),
    })
}

pub async fn authorize(env: &Env, req: &Request) -> ApiResult<Response> {
    if !env.cfg.secure_cookies() {
        return Err(ApiErr::bad_request("Android sign-in requires HTTPS"));
    }
    google::start_login(env, req, Some(validate_authorize(req)?)).await
}

impl Authorization {
    pub(super) async fn complete(
        &self,
        env: &Env,
        user: &crate::db::UserRow,
    ) -> ApiResult<Response> {
        let code = random_token();
        let now = now_ms();
        env.db
            .insert_oauth_state(&OAuthStateRow {
                state: token_hash(&code),
                kind: "android_code".into(),
                user_id: Some(user.id.clone()),
                account_id: None,
                verifier: self.challenge.clone(),
                nonce: Some(user.auth_generation.to_string()),
                created_at: now,
                expires_at: now + CODE_TTL_MS,
                invite: None,
            })
            .await?;
        self.return_page("code", &code)
    }

    pub(super) fn fail(&self, reason: &str) -> ApiResult<Response> {
        self.return_page("error", reason)
    }

    fn return_page(&self, key: &str, value: &str) -> ApiResult<Response> {
        let query = form_encode(&[("state", &self.state), (key, value)]).replace('&', "&amp;");
        let message = if key == "code" {
            "You’re signed in"
        } else {
            "Sign-in couldn’t finish"
        };
        let mut response = Response::new(200, format!(
            r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta name="color-scheme" content="light dark"><title>WireShock sign-in</title><style>body{{font:1rem system-ui;margin:0;padding:2rem}}main{{max-width:26rem;margin:12vh auto}}a{{display:inline-block;padding:.85rem 1.2rem;background:#1558d6;color:white;border-radius:12px;text-decoration:none;font-weight:600}}</style><main><h1>{message}</h1><a href="{REDIRECT}?{query}">Return to WireShock</a></main></html>"#
        ).into_bytes());
        response.set_header("content-type", "text/html; charset=utf-8");
        response.set_header("cache-control", "no-store");
        response.set_header("content-security-policy", "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'");
        Ok(response)
    }
}

pub async fn token(env: &Env, req: &Request) -> ApiResult<Response> {
    if !env.cfg.secure_cookies()
        || req.body.len() > 2048
        || req.header("content-type").as_deref() != Some("application/x-www-form-urlencoded")
    {
        return Err(ApiErr::bad_request(
            "Invalid WireShock Android token request",
        ));
    }
    let fields = http::parse_query(std::str::from_utf8(&req.body).ok());
    let field = |name| fields.get(name).map(String::as_str).unwrap_or("");
    let code = field("code");
    let verifier = field("code_verifier");
    if field("client_id") != CLIENT_ID
        || field("redirect_uri") != REDIRECT
        || field("grant_type") != "authorization_code"
        || !is_token(code)
        || !is_token(verifier)
    {
        return Err(ApiErr::bad_request(
            "Invalid WireShock Android token request",
        ));
    }
    if !env
        .db
        .rate_limit(&format!("android:ip:{}", req.ip), 60, 10 * 60 * 1000)
        .await?
    {
        return Err(ApiErr::rate_limited());
    }
    let invalid = || {
        ApiErr::new(
            400,
            "invalid_grant",
            "The sign-in code expired or was already used",
        )
    };
    let grant = env
        .db
        .take_android_code(&token_hash(code), &google::pkce_challenge(verifier))
        .await?
        .ok_or_else(invalid)?;
    let user = env
        .db
        .user_by_id(grant.user_id.as_deref().ok_or_else(invalid)?)
        .await?
        .ok_or_else(invalid)?;
    if grant.nonce.as_deref().and_then(|n| n.parse::<i64>().ok()) != Some(user.auth_generation) {
        return Err(invalid());
    }

    let cookie = start_session(env, req, &user).await?;
    let mut response = with_cookie(http::json(&session_info(env, Some(&user)))?, &cookie)?;
    response.set_header("cache-control", "no-store");
    response.set_header("pragma", "no-cache");
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_the_registered_client_and_s256() {
        let token = "A".repeat(43);
        let mut request = Request::new(::http::Method::GET, "/api/auth/android/authorize");
        for (name, value) in [
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT),
            ("response_type", "code"),
            ("code_challenge_method", "S256"),
            ("state", &token),
            ("code_challenge", &token),
        ] {
            request.query.insert(name.into(), value.into());
        }
        assert!(validate_authorize(&request).is_ok());
        request
            .query
            .insert("redirect_uri".into(), format!("{REDIRECT}/other"));
        assert!(validate_authorize(&request).is_err());
        request.query.insert("redirect_uri".into(), REDIRECT.into());
        request
            .query
            .insert("code_challenge_method".into(), "plain".into());
        assert!(validate_authorize(&request).is_err());
    }
}
