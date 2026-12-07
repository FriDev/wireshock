//! `/api/*` router: CSRF + session checks, auth and admin endpoints, and
//! forwarding of tenant-scoped requests to the user's tenant actor.

use ::http::Method;
use wireshock_types::ServerInfo;

use crate::auth::{self, google, passkey, Authed};
use crate::env::Env;
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, Request, Response, Upgrade};
use crate::platform::Tenants;

/// Internal header carrying the authenticated user id to a tenant (used by
/// adapters whose tenants live behind another fetch, e.g. Durable Objects).
pub const USER_HEADER: &str = "x-ws-user";
pub const SESSION_HEADER: &str = "x-ws-session";

/// Handle one `/api/*` request.
pub async fn handle(env: &Env, tenants: &dyn Tenants, req: Request) -> Response {
    if matches!(req.method, Method::GET | Method::HEAD) {
        if let Some(segment) = req.path.strip_prefix(crate::open_tracking::PIXEL_PATH) {
            return crate::open_tracking::pixel(env, &req, segment).await;
        }
    }
    let mut resp = match route(env, tenants, req).await {
        Ok(r) => r,
        Err(e) => {
            if e.status >= 500 {
                log::error!("api error: {e}");
            }
            http::error_response(&e)
        }
    };
    if resp.upgrade.is_none() && resp.status != 101 {
        http::apply_security_headers(&mut resp.headers);
    }
    resp
}

fn is_mutating(m: &Method) -> bool {
    matches!(*m, Method::POST | Method::PUT | Method::PATCH | Method::DELETE)
}

/// CSRF: mutating requests need the custom `X-WireShock: 1` header (forces a
/// CORS preflight for cross-origin callers, which we never grant) and must not
/// come from another origin.
pub fn check_csrf(req: &Request, env: &Env) -> ApiResult<()> {
    if !is_mutating(&req.method) {
        return Ok(());
    }
    if req.header("x-wireshock").as_deref() != Some("1") {
        return Err(ApiErr::forbidden("Missing X-WireShock header"));
    }
    check_origin(req, env)
}

fn check_origin(req: &Request, env: &Env) -> ApiResult<()> {
    if let Some(origin) = req.header("origin") {
        if origin != env.cfg.app_origin {
            return Err(ApiErr::forbidden("Cross-origin request rejected"));
        }
    }
    if req.header("sec-fetch-site").as_deref() == Some("cross-site") {
        return Err(ApiErr::forbidden("Cross-site request rejected"));
    }
    Ok(())
}

async fn server_info(env: &Env) -> ApiResult<Response> {
    let setup_required = env.cfg.self_hosted && env.db.user_count().await? == 0;
    let mut response = http::json(&ServerInfo {
        name: "WireShock".into(),
        version: env.cfg.version.clone(),
        signups: env.cfg.signups.as_str().into(),
        instance_name: env.cfg.instance_name.clone(),
        public_url: env.cfg.app_origin.clone(),
        push: env.cfg.vapid_private_key.is_some(),
        open_tracking_available: crate::open_tracking::available(&env.cfg),
        standalone_admin: !env.cfg.self_hosted,
        setup_required,
        setup_code_required: setup_required && env.cfg.setup_code.is_some(),
    })?;
    response.set_header("cache-control", "no-store");
    Ok(response)
}

async fn route(env: &Env, tenants: &dyn Tenants, req: Request) -> ApiResult<Response> {
    if req.path == "/api/mcp" {
        return mcp(env, tenants, req).await;
    }
    if req.method == Method::GET && req.path == "/.well-known/assetlinks.json" {
        let links = env.cfg.android_signing_digest().map(|digest| {
            let fingerprint = digest.iter().map(|byte| format!("{byte:02X}")).collect::<Vec<_>>().join(":");
            serde_json::json!({
                "relation": ["delegate_permission/common.get_login_creds", "delegate_permission/common.handle_all_urls"],
                "target": {
                    "namespace": "android_app",
                    "package_name": "com.wireshock.android",
                    "sha256_cert_fingerprints": [fingerprint],
                },
            })
        });
        return http::json(&links.into_iter().collect::<Vec<_>>());
    }

    check_csrf(&req, env)?;
    let path = req.path.clone();
    let rest = path.strip_prefix("/api/").unwrap_or("");
    let segs: Vec<&str> = rest.split('/').collect();
    let method = req.method.clone();

    // Public endpoints (no session required).
    match (&method, segs.as_slice()) {
        (&Method::GET, ["push", "android", "config"]) => {
            return http::json(&env.cfg.android_push.as_ref().map(|push| push.client()));
        }
        (&Method::GET, ["info"]) => return server_info(env).await,
        (&Method::GET, ["auth", "session"]) => {
            let authed = auth::authenticate(env, &req).await?;
            let resp = auth::get_session(env, authed.as_ref()).await?;
            return finish(resp, authed.as_ref());
        }
        (&Method::POST, ["auth", "magic-link"]) => return auth::request_magic_link(env, &req).await,
        (&Method::GET, ["auth", "magic", "verify"]) => return auth::verify_magic_link(env, &req).await,
        (&Method::POST, ["auth", "email-code", "verify"]) => return auth::verify_email_code(env, &req).await,
        (&Method::POST, ["auth", "passkey", "signup", "options"]) => return passkey::signup_options(env, &req).await,
        (&Method::POST, ["auth", "passkey", "signup", "finish"]) => return passkey::signup_finish(env, &req).await,
        (&Method::POST, ["auth", "passkey", "login", "options"]) => return passkey::login_options(env, &req).await,
        (&Method::POST, ["auth", "passkey", "login", "finish"]) => return passkey::login_finish(env, &req).await,
        (&Method::GET, ["auth", "android", "authorize"]) => return auth::android::authorize(env, &req).await,
        (&Method::POST, ["auth", "android", "token"]) => return auth::android::token(env, &req).await,
        (&Method::GET, ["auth", "google", "start"]) => return google::start(env, &req).await,
        (&Method::GET, ["auth", "google", "callback"]) => return google::callback(env, &req).await,
        (&Method::POST, ["auth", "logout"]) => {
            let authed = auth::authenticate(env, &req).await?;
            if let (Some(expected), Some(session)) = (req.header("x-wireshock-account"), authed.as_ref()) {
                if expected != session.user.id { return Err(ApiErr::unauthorized()); }
            }
            return auth::logout(env, authed.as_ref()).await;
        }
        (&Method::GET, ["push", "vapid"]) => {
            let v = env.vapid().ok_or_else(|| ApiErr::not_configured("Web Push"))?;
            return http::json(&wireshock_types::VapidKey { public_key: v.public_key });
        }
        _ => {}
    }

    // Everything else needs a session.
    let Some(authed) = auth::authenticate(env, &req).await? else {
        // Browser navigations (OAuth return) get a redirect, not a JSON 401.
        if matches!(segs.as_slice(), ["oauth", _, "callback"]) {
            return http::redirect("/#/login?error=session_expired");
        }
        return Err(ApiErr::unauthorized());
    };
    let user_id = authed.user.id.clone();
    let named_resource = matches!(segs.as_slice(), ["events"] | ["messages", _, "attachments", _] | ["image-proxy"]);
    let expected_owner = req.header("x-wireshock-account").or_else(|| {
        named_resource.then(|| req.query.get("account_owner").cloned()).flatten()
    });
    if expected_owner.as_deref().is_some_and(|owner| owner != user_id)
        || (expected_owner.is_none()
            && ((method == Method::POST && matches!(segs.as_slice(), ["send"] | ["messages", "snooze"] | ["messages", "tags"] | ["messages", "actions", ..] | ["push", "android", ..]))
                || (is_mutating(&method) && matches!(segs.as_slice(), ["assistant", ..]))))
    {
        return Err(ApiErr::unauthorized());
    }
    let resp = match (&method, segs.as_slice()) {
        (&Method::POST, ["auth", "passkey", "register", "options"]) => {
            authed.require_recent_sign_in()?;
            passkey::register_options(env, &authed, &req).await?
        }
        (&Method::POST, ["auth", "passkey", "register", "finish"]) => {
            authed.require_recent_sign_in()?;
            passkey::register_finish(env, &authed, &req).await?
        }
        (&Method::GET, ["auth", "passkeys"]) => passkey::list(env, &authed).await?,
        (&Method::DELETE, ["auth", "passkeys", id]) => passkey::delete(env, &authed, id).await?,
        (&Method::DELETE, ["me"]) => delete_me(env, tenants, &authed).await?,
        (&Method::GET, ["accounts", "export"]) => {
            authed.require_recent_sign_in()?;
            forward(tenants, req, &user_id).await
        }
        (&Method::GET, ["me", "usage"]) => forward(tenants, req, &user_id).await,
        (&Method::GET, ["image-proxy"]) => {
            check_origin(&req, env)?;
            if req.header("sec-fetch-site").is_some_and(|site| site != "same-origin") {
                return Err(ApiErr::forbidden("Image proxy requires a same-origin request"));
            }
            crate::image_proxy::handle(env, &req).await?
        }
        (&Method::GET, ["autoconfig"]) => crate::autoconfig::handle(env, &req).await?,
        (&Method::GET, ["oauth", kind, "callback"]) if crate::providers::oauth_by_kind(kind).is_some() => {
            oauth_callback(env, tenants, &authed, &req, kind).await?
        }
        (_, ["admin", ..]) => crate::admin::handle(env, &authed, &req, &segs[1..]).await?,
        (&Method::GET, ["events"]) => {
            if !req.is_websocket_upgrade() {
                return Err(ApiErr::bad_request("Expected a WebSocket upgrade"));
            }
            check_origin(&req, env)?;
            // The adapter accepts the socket and attaches it to the tenant.
            let mut r = Response::new(101, Vec::new());
            r.upgrade = Some(Upgrade::Events { user_id, session_hash: authed.session_hash.clone() });
            return Ok(r);
        }
        (&Method::GET, ["assistant", "connections"])
        | (&Method::POST, ["assistant", "connections", _])
        | (&Method::DELETE, ["assistant", "connections", _])
        | (&Method::POST, ["assistant", "reviews", _, "approve"])
        | (&Method::GET, ["assistant", "permissions", _]) => {
            let mut req = req;
            req.headers.insert("x-assistant-generation", generation_header(authed.user.auth_generation)?);
            forward(tenants, req, &user_id).await
        }
        (&Method::GET | &Method::PUT | &Method::DELETE, ["assistant", "reply-provider"])
        | (&Method::GET, ["assistant", "reply-provider", "models"])
        | (&Method::GET | &Method::POST, ["assistant", "reply-providers"])
        | (&Method::PUT | &Method::DELETE, ["assistant", "reply-providers", _])
        | (&Method::GET, ["assistant", "reply-providers", _, "models" | "decision-models"])
        | (&Method::GET | &Method::PUT, ["assistant", "reply-prompt"])
        | (&Method::POST, ["assistant", "generate-reply"])
        | (&Method::GET, ["assistant", "reviews"])
        | (&Method::POST, ["assistant", "permissions", _])
        | (&Method::DELETE, ["assistant", "reviews", _]) => forward(tenants, req, &user_id).await,
        (_, [first, ..]) if is_tenant_route(first) => forward(tenants, req, &user_id).await,
        _ => return Err(ApiErr::not_found("Endpoint")),
    };
    finish(resp, Some(&authed))
}

fn generation_header(generation: i64) -> ApiResult<::http::HeaderValue> {
    ::http::HeaderValue::from_str(&generation.to_string()).map_err(|e| ApiErr::internal(e.to_string()))
}

async fn mcp(env: &Env, tenants: &dyn Tenants, mut req: Request) -> ApiResult<Response> {
    check_origin(&req, env)?;
    if req.method != Method::POST {
        let mut resp = Response::new(405, Vec::new());
        resp.headers.insert(::http::header::ALLOW, ::http::HeaderValue::from_static("POST"));
        return Ok(resp);
    }
    if req.body.len() > 1024 * 1024 {
        return Err(ApiErr::bad_request("AI request is too large"));
    }
    let authorization = req.header("authorization").ok_or_else(ApiErr::unauthorized)?;
    let token = authorization.strip_prefix("Bearer ").ok_or_else(ApiErr::unauthorized)?;
    let (owner, rest) = token.split_once('.').ok_or_else(ApiErr::unauthorized)?;
    let (provider, secret) = rest.split_once('.').ok_or_else(ApiErr::unauthorized)?;
    if owner.len() != 30 || !owner.starts_with("usr_")
        || !owner[4..].bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        || !crate::tenant::assistant::PROVIDERS.contains(&provider)
        || secret.len() != 43
    {
        return Err(ApiErr::unauthorized());
    }
    let user = env.db.user_by_id(owner).await?.ok_or_else(ApiErr::unauthorized)?;
    req.headers.insert("x-assistant-generation", generation_header(user.auth_generation)?);
    req.headers.remove(::http::header::COOKIE);
    req.headers.remove("x-client-op-id");
    let mut response = forward(tenants, req, owner).await;
    response.headers.insert(::http::header::CACHE_CONTROL, ::http::HeaderValue::from_static("no-store"));
    Ok(response)
}

fn is_tenant_route(first: &str) -> bool {
    matches!(
        first,
        "accounts" | "changes" | "messages" | "threads" | "send" | "drafts" | "search" | "sync" | "settings" | "push"
    )
}

fn finish(resp: Response, authed: Option<&Authed>) -> ApiResult<Response> {
    match authed.and_then(|a| a.refresh_cookie.as_deref()) {
        Some(cookie) => auth::with_cookie(resp, cookie),
        None => Ok(resp),
    }
}

/// Forward a request to the user's tenant (client-supplied internal headers
/// are stripped; adapters add the trusted identity themselves).
pub async fn forward(tenants: &dyn Tenants, mut req: Request, user_id: &str) -> Response {
    let internal: Vec<_> = req
        .headers
        .keys()
        .filter(|k| k.as_str().starts_with("x-ws-"))
        .cloned()
        .collect();
    for k in internal {
        req.headers.remove(k);
    }
    tenants.fetch(user_id, req).await
}

/// Internal call into a tenant (path under `/internal/`).
pub async fn tenant_internal(tenants: &dyn Tenants, user_id: &str, path: &str, body: serde_json::Value) -> Response {
    tenants.fetch(user_id, Request::new(Method::POST, path).with_json(&body)).await
}

async fn delete_me(env: &Env, tenants: &dyn Tenants, authed: &Authed) -> ApiResult<Response> {
    let resp = tenant_internal(tenants, &authed.user.id, "/internal/destroy", serde_json::json!({})).await;
    if resp.status >= 300 {
        log::error!("tenant destroy failed: {} {}", resp.status, resp.text());
        return Err(ApiErr::internal("Could not delete tenant data"));
    }
    env.db.delete_user(&authed.user.id).await?;
    auth::with_cookie(http::ok()?, &auth::clear_cookie(&env.cfg, auth::SESSION_COOKIE))
}

/// `GET /api/oauth/{gmail,microsoft}/callback?code&state` — finish a
/// bring-your-own-client account connection.
async fn oauth_callback(env: &Env, tenants: &dyn Tenants, authed: &Authed, req: &Request, kind: &str) -> ApiResult<Response> {
    let q = &req.query;
    let state = q.get("state").cloned().unwrap_or_default();
    let Some(st) = env.db.take_oauth_state(&state, kind).await? else {
        return http::redirect("/#/accounts?oauth_error=expired");
    };
    let account_id = st.account_id.clone().unwrap_or_default();
    if st.user_id.as_deref() != Some(authed.user.id.as_str()) {
        return http::redirect("/#/accounts?oauth_error=wrong_user");
    }
    if let Some(err) = q.get("error") {
        let reason = if err == "access_denied" { "denied" } else { "failed" };
        return http::redirect(&format!("/#/accounts/{account_id}?oauth_error={reason}"));
    }
    let Some(code) = q.get("code") else {
        return http::redirect(&format!("/#/accounts/{account_id}?oauth_error=failed"));
    };
    let resp = tenant_internal(
        tenants,
        &authed.user.id,
        &format!("/internal/oauth/{kind}/finish"),
        serde_json::json!({ "account_id": account_id, "code": code, "verifier": st.verifier }),
    )
    .await;
    if resp.status >= 300 {
        log::warn!("{kind} oauth finish failed: {}", resp.text());
        return http::redirect(&format!("/#/accounts/{account_id}?oauth_error=failed"));
    }
    http::redirect(&format!("/#/accounts/{account_id}?connected=1"))
}
