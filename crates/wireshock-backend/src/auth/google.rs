//! Sign in with Google (WireShock's own OAuth client; `openid email profile`).
//!
//! Authorization-code flow with PKCE + nonce + a state cookie bound to the
//! browser. The ID token is received directly from Google's token endpoint
//! over TLS, so (per OIDC Core §3.1.3.7) its claims are validated without a
//! JWKS signature check.

use serde::Deserialize;

use super::{clear_cookie, policy, start_session, with_cookie};
use crate::db::OAuthStateRow;
use crate::env::Env;
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, Request, Response};
use crate::platform::{HttpClient, HttpRequest};
use crate::util::{b64url, b64url_decode, now_ms, random_token, sha256};
use wireshock_mail::oauth::{form_encode, google_code_exchange_body, TokenResponse, GOOGLE_AUTH_URL, GOOGLE_TOKEN_URL};

const STATE_COOKIE: &str = "ws_oauth";

pub fn pkce_challenge(verifier: &str) -> String {
    b64url(&sha256(verifier.as_bytes()))
}

/// POST a form to an OAuth token endpoint (Google or Microsoft) and parse
/// the token response; errors carry `error[: error_description]`.
pub async fn token_request(h: &dyn HttpClient, url: &str, body: String) -> Result<TokenResponse, TokenError> {
    let resp = h
        .fetch(HttpRequest {
            method: ::http::Method::POST,
            url: url.to_string(),
            headers: vec![
                ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
                ("Accept".into(), "application/json".into()),
            ],
            body: Some(body.into_bytes()),
            timeout_ms: 15_000,
        })
        .await
        .map_err(|e| TokenError { code: String::new(), message: e, network: true })?;
    let (status, bytes) = (resp.status, resp.body);
    if status == 200 {
        serde_json::from_slice(&bytes).map_err(|e| TokenError {
            code: String::new(),
            message: format!("bad token response: {e}"),
            network: true,
        })
    } else {
        #[derive(Deserialize)]
        struct GErr {
            error: Option<String>,
            error_description: Option<String>,
        }
        let e: Option<GErr> = serde_json::from_slice(&bytes).ok();
        let code = e.as_ref().and_then(|e| e.error.clone()).unwrap_or_default();
        let desc = e
            .and_then(|e| e.error_description)
            .map(|d| d.lines().next().unwrap_or("").to_string())
            .unwrap_or_else(|| format!("HTTP {status}"));
        Err(TokenError { code, message: desc, network: status >= 500 })
    }
}

#[derive(Debug, Clone)]
pub struct TokenError {
    /// OAuth `error` code (`invalid_grant`, …), empty for transport errors.
    pub code: String,
    pub message: String,
    /// Transport / server-side failure (retryable).
    pub network: bool,
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.code.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.code, self.message)
        }
    }
}

impl TokenError {
    /// The grant / client is unusable: the user must re-authorize.
    pub fn is_auth(&self) -> bool {
        matches!(
            self.code.as_str(),
            "invalid_grant" | "invalid_client" | "unauthorized_client" | "interaction_required" | "consent_required"
        )
    }
}

/// Exchange an authorization code at Google's token endpoint.
pub async fn exchange_code(h: &dyn HttpClient, body: String) -> Result<TokenResponse, String> {
    token_request(h, GOOGLE_TOKEN_URL, body).await.map_err(|e| e.to_string())
}

pub async fn start(env: &Env, req: &Request) -> ApiResult<Response> {
    start_login(env, req, None).await
}

pub(super) async fn start_login(
    env: &Env,
    req: &Request,
    android: Option<super::android::Authorization>,
) -> ApiResult<Response> {
    let Some((client_id, _)) = env.cfg.google_login.clone() else {
        return Err(ApiErr::not_configured("Sign in with Google"));
    };
    if !env.db.rate_limit(&format!("g:ip:{}", req.ip), 30, 10 * 60 * 1000).await? {
        return Err(ApiErr::rate_limited());
    }
    let state = random_token();
    let verifier = random_token();
    let nonce = random_token();
    let now = now_ms();
    // The Android flow has its own state kind. Its downstream OAuth request
    // travels with the Google PKCE verifier in this typed state payload.
    let (kind, stored_verifier) = match android {
        Some(android) => ("login_android", serde_json::to_string(&(verifier.as_str(), android))?),
        None => ("login", verifier.clone()),
    };
    env.db
        .insert_oauth_state(&OAuthStateRow {
            state: state.clone(),
            kind: kind.into(),
            user_id: None,
            account_id: None,
            verifier: stored_verifier,
            nonce: Some(nonce.clone()),
            created_at: now,
            expires_at: now + crate::db::OAUTH_STATE_TTL_MS,
            invite: policy::clean_invite(req.query.get("invite").map(String::as_str)),
        })
        .await?;
    let redirect_uri = env.cfg.google_login_redirect_uri();
    let challenge = pkce_challenge(&verifier);
    let url = format!(
        "{GOOGLE_AUTH_URL}?{}",
        form_encode(&[
            ("client_id", &client_id),
            ("redirect_uri", &redirect_uri),
            ("response_type", "code"),
            ("scope", "openid email profile"),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("prompt", "select_account"),
        ])
    );
    let cookie = format!(
        "{STATE_COOKIE}={state}; Path=/api/auth/google; HttpOnly; SameSite=Lax; Max-Age=900{}",
        if env.cfg.secure_cookies() { "; Secure" } else { "" }
    );
    with_cookie(http::redirect(&url)?, &cookie)
}

#[derive(Deserialize)]
struct IdClaims {
    iss: String,
    aud: String,
    exp: i64,
    email: Option<String>,
    email_verified: Option<bool>,
    name: Option<String>,
    picture: Option<String>,
    nonce: Option<String>,
}

fn decode_id_token(id_token: &str) -> Option<IdClaims> {
    let payload = id_token.split('.').nth(1)?;
    serde_json::from_slice(&b64url_decode(payload)?).ok()
}

pub async fn callback(env: &Env, req: &Request) -> ApiResult<Response> {
    let fail = |reason: &str| http::redirect(&format!("/#/login?error={reason}"));
    let Some((client_id, client_secret)) = env.cfg.google_login.clone() else {
        return Err(ApiErr::not_configured("Sign in with Google"));
    };
    let q = &req.query;
    let Some(state) = q.get("state") else {
        return fail(if q.contains_key("error") { "google_cancelled" } else { "google_failed" });
    };
    if req.cookie(STATE_COOKIE).as_deref() != Some(state.as_str()) {
        return fail("google_state");
    }
    let (st, google_verifier, android) = if let Some(st) = env.db.take_oauth_state(state, "login_android").await? {
        let (verifier, android) = serde_json::from_str::<(String, super::android::Authorization)>(&st.verifier)
            .map_err(|_| ApiErr::internal("Invalid Android login state"))?;
        (st, verifier, Some(android))
    } else if let Some(st) = env.db.take_oauth_state(state, "login").await? {
        let verifier = st.verifier.clone();
        (st, verifier, None)
    } else {
        return fail("google_state");
    };
    let clear = clear_cookie(&env.cfg, STATE_COOKIE).replace("Path=/;", "Path=/api/auth/google;");
    let fail = |reason: &str| {
        let response = match &android {
            Some(android) => android.fail(reason)?,
            None => http::redirect(&format!("/#/login?error={reason}"))?,
        };
        with_cookie(response, &clear)
    };
    if q.contains_key("error") {
        return fail("google_cancelled");
    }
    let Some(code) = q.get("code") else { return fail("google_failed") };
    let body = google_code_exchange_body(
        &client_id,
        &client_secret,
        code,
        &env.cfg.google_login_redirect_uri(),
        Some(&google_verifier),
    );
    let tokens = match exchange_code(&*env.http, body).await {
        Ok(t) => t,
        Err(e) => {
            log::error!("google login token exchange failed: {e}");
            return fail("google_failed");
        }
    };
    let Some(claims) = tokens.id_token.as_deref().and_then(decode_id_token) else {
        return fail("google_failed");
    };
    let valid = (claims.iss == "https://accounts.google.com" || claims.iss == "accounts.google.com")
        && claims.aud == client_id
        && claims.exp * 1000 > now_ms()
        && claims.nonce.as_deref() == st.nonce.as_deref()
        && claims.email_verified == Some(true);
    let Some(email) = claims.email.filter(|_| valid) else {
        return fail("google_unverified");
    };
    let user = match super::verified_user(
        env,
        &email.to_lowercase(),
        claims.name.as_deref(),
        claims.picture.as_deref(),
        st.invite.as_deref(),
    )
    .await
    {
        Ok(u) => u,
        Err(e) if matches!(e.code, "invite_required" | "invalid_invite" | "signups_closed" | "setup_code_required") => return fail(e.code),
        Err(e) => return Err(e),
    };
    let response = match android {
        Some(android) => android.complete(env, &user).await?,
        None => with_cookie(http::redirect("/")?, &start_session(env, req, &user).await?)?,
    };
    with_cookie(response, &clear)
}
