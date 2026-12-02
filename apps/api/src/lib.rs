//! WireShock hosted backend on Cloudflare Workers — a thin adapter around
//! `wireshock-backend` (see docs/ARCHITECTURE.md):
//!
//! * `/api/*` → core router (auth, sessions, CSRF) with D1 as the global DB;
//!   tenant-scoped requests go to the user's `Tenant` Durable Object.
//! * everything else is served by the static assets binding (`apps/web/dist`).

pub mod config;
mod gmail_push;
mod admin_portal;
mod billing;
pub mod logging;
pub mod platform;
pub mod tenant;

use wireshock_backend::http::Upgrade;
use worker::{event, Context, Env, Headers, Request, RequestInit, Response, Result, ScheduleContext, ScheduledEvent};

pub use tenant::Tenant;

#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    logging::init();
    let path = req.path();
    if path == "/admin" || path.starts_with("/admin/") {
        return admin_portal::fetch(req, &env).await;
    }
    if gmail_push::is_webhook(&path) {
        return gmail_push::webhook(req, &env).await;
    }
    if path == "/api" || path.starts_with("/api/") || path == "/.well-known/assetlinks.json" {
        return api(req, env).await;
    }
    // Normally unreachable: assets are served before the worker except for
    // `run_worker_first` paths. Fall back to the assets binding regardless.
    env.assets("ASSETS")?.fetch_request(req).await
}

async fn api(mut req: Request, env: Env) -> Result<Response> {
    let core_env = platform::core_env(&env)?;
    // Kept for WebSocket upgrades, which are forwarded to the DO as-is.
    let url = req.url()?;
    let headers = req.headers().clone();
    let creq = match platform::to_core(&mut req).await {
        Err(worker::Error::RustError(message)) if message == platform::BODY_LIMIT_ERROR => {
            return Response::error("Request body too large", 413);
        }
        result => result?,
    };
    let tenants = platform::CfTenants(env.clone());
    if let Some(resp) = billing::route(&env, &core_env, &tenants, &creq).await {
        return Ok(platform::to_worker(resp));
    }
    let resp = wireshock_backend::router::handle(&core_env, &tenants, creq).await;
    match &resp.upgrade {
        Some(Upgrade::Events { user_id, session_hash }) => {
            let fwd = Headers::new();
            for (k, v) in headers.entries() {
                if !k.to_ascii_lowercase().starts_with("x-ws-") {
                    fwd.append(&k, &v)?;
                }
            }
            fwd.set(wireshock_backend::router::USER_HEADER, user_id)?;
            fwd.set(wireshock_backend::router::SESSION_HEADER, session_hash)?;
            let mut init = RequestInit::new();
            init.with_headers(fwd);
            let wreq = Request::new_with_init(url.as_str(), &init)?;
            platform::tenant_stub(&env, user_id)?.fetch_with_request(wreq).await
        }
        None => Ok(platform::to_worker(resp)),
    }
}

/// Daily housekeeping of the global D1 (expired sessions, links, states).
#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    use wireshock_backend::{p, util::now_ms};
    logging::init();
    let core = match platform::core_env(&env) {
        Ok(core) => core,
        Err(err) => {
            worker::console_error!("D1 unavailable: {err}");
            return;
        }
    };
    let watch_cleanup = core.db.run("DELETE FROM gmail_watches WHERE expires_at <= ?1", p![now_ms()]).await;
    let global_cleanup = core.db.cleanup().await;
    if let Err(err) = &watch_cleanup {
        worker::console_error!("Gmail watch cleanup failed: {err}");
    }
    if let Err(err) = &global_cleanup {
        worker::console_error!("D1 cleanup failed: {err}");
    }
    let succeeded = watch_cleanup.is_ok() && global_cleanup.is_ok();
    let finished_at = now_ms();
    if let Err(err) = core.db.run(
        "INSERT INTO housekeeping_status (singleton, scheduled_at, finished_at, succeeded, last_success_at)
         VALUES (1, ?1, ?2, ?3, CASE WHEN ?3 THEN ?2 END)
         ON CONFLICT(singleton) DO UPDATE SET
            scheduled_at = excluded.scheduled_at,
            finished_at = excluded.finished_at,
            succeeded = excluded.succeeded,
            last_success_at = COALESCE(excluded.last_success_at, housekeeping_status.last_success_at)
         WHERE excluded.scheduled_at >= housekeeping_status.scheduled_at",
        p![event.schedule() as i64, finished_at, succeeded],
    ).await {
        worker::console_error!("Could not record housekeeping status: {err}");
    }
}
