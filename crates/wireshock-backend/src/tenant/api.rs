//! HTTP surface of the tenant DO (requests arrive pre-authenticated from the
//! worker router with the trusted `X-WS-User` header).

use std::rc::Rc;

use ::http::Method;
use serde::Deserialize;
use wireshock_types::*;

use super::{accounts, actions, assistant, categorization, messages, notify, reply, send, TenantCtx};
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, json, percent_decode, Request, Response};
use crate::sync::{self, SyncRequest};

fn op_id(req: &Request) -> Option<String> {
    // Header-based idempotency for mutating endpoints whose bodies carry no
    // client_op_id (accounts, settings, push): `X-Client-Op-Id`.
    req.header("x-client-op-id").filter(|i| !i.is_empty() && i.len() <= 128)
}

fn remember<T: serde::Serialize>(ctx: &TenantCtx, req_op: Option<String>, value: &T) -> ApiResult<Response> {
    if let Some(id) = req_op {
        ctx.store
            .put_op(&format!("h:{id}"), &serde_json::to_string(value).unwrap_or_default())?;
    }
    json(value)
}

#[derive(Deserialize)]
struct OAuthFinish {
    account_id: String,
    code: String,
    verifier: String,
}

pub async fn handle(ctx: Rc<TenantCtx>, req: Request) -> ApiResult<Response> {
    let method = req.method.clone();
    let segs: Vec<&str> = req.segments();
    let segs: &[&str] = &segs;
    let q = &req.query;
    let op_id = op_id(&req);
    if matches!(method, Method::POST | Method::PUT | Method::PATCH | Method::DELETE) {
        if let Some(id) = &op_id {
            if let Some(body) = ctx.store.op_result(&format!("h:{id}"))? {
                return Ok(http::raw_json(body, 200));
            }
        }
    }

    match (method, segs) {
        // -- internal (router → tenant only) -------------------------------------
        (Method::POST, ["internal", "oauth", kind, "finish"]) if crate::providers::oauth_by_kind(kind).is_some() => {
            let b: OAuthFinish = req.json()?;
            accounts::finish_oauth(&ctx, kind, &b.account_id, &b.code, &b.verifier).await?;
            http::ok()
        }
        (Method::POST, ["internal", "destroy"]) => {
            ctx.host.close_sockets("account deleted");
            sync::idle::stop_all(&ctx);
            ctx.host.delete_alarm().await;
            ctx.store.wipe()?;
            ctx.host
                .destroy()
                .await
                .map_err(|e| ApiErr::internal(format!("could not delete tenant storage: {e}")))?;
            http::ok()
        }

        // -- accounts -------------------------------------------------------------
        (Method::GET, ["accounts"]) => json(&accounts::list(&ctx)?),
        (Method::GET, ["accounts", "oauth-clients"]) => json(&accounts::saved_oauth_clients(&ctx)?),
        (Method::POST, ["accounts", "test"]) => {
            let na: NewAccount = req.json()?;
            json(&accounts::test(&ctx, na).await?)
        }
        (Method::POST, ["accounts"]) => {
            let na: NewAccount = req.json()?;
            let r = accounts::create(&ctx, na).await?;
            remember(&ctx, op_id, &r)
        }
        (Method::GET, ["accounts", "export"]) => json(&accounts::export(&ctx)?),
        (Method::POST, ["accounts", "import"]) => {
            let data: AccountsExport = req.json()?;
            let created = accounts::import(&ctx, data).await?;
            remember(&ctx, op_id, &created)
        }
        (Method::PATCH, ["accounts", id]) => {
            let u: UpdateAccount = req.json()?;
            json(&accounts::update(&ctx, id, u).await?)
        }
        (Method::DELETE, ["accounts", id]) => {
            accounts::delete(&ctx, id).await?;
            remember(&ctx, op_id, &OkResponse { ok: true })
        }
        (Method::POST, ["accounts", id, "reauth"]) => json(&accounts::reauth(&ctx, id).await?),
        (Method::POST, ["accounts", id, "detect-signature"]) => json(&accounts::detect_signature(&ctx, id).await?),
        (Method::POST, ["accounts", id, "sync-signature"]) => {
            let r: SyncSignatureRequest = req.json().unwrap_or_default();
            json(&accounts::sync_signature(&ctx, id, r).await?)
        }

        // -- sync / changes ----------------------------------------------------------
        (Method::GET, ["changes"]) => {
            let since = q.get("since").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            let limit = q.get("limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(500).clamp(1, 2000);
            if since == 0 && q.get("bootstrap").is_some_and(|v| v == "1") {
                json(&ctx.store.bootstrap_changes(limit.min(100))?)
            } else {
                json(&ctx.store.changes(since, limit)?)
            }
        }
        (Method::POST, ["sync"]) => {
            let account = q.get("account_id").filter(|a| !a.is_empty()).cloned();
            queue_sync(&ctx, account)?;
            http::ok()
        }
        // -- messages ------------------------------------------------------------------
        (Method::GET, ["messages"]) => json(&messages::page(&ctx, q).await?),
        (Method::POST, ["messages", "snooze"]) => {
            let request: SnoozeRequest = req.json()?;
            super::snooze::set(&ctx, request).await?;
            remember(&ctx, op_id, &OkResponse { ok: true })
        }
        (Method::POST, ["messages", "actions"]) => {
            let a: ActionRequest = req.json()?;
            json(&actions::handle(&ctx, a).await?)
        }
        (Method::POST, ["messages", "actions", "batch"]) => {
            let b: BatchActionRequest = req.json()?;
            json(&actions::handle_batch(&ctx, b).await?)
        }
        (Method::POST, ["messages", "tags"]) => {
            json(&super::tags::assign(&ctx, req.json()?)?)
        }
        (Method::POST, ["messages", "recategorize"]) => {
            json(&super::categorization::recategorize(&ctx).await?)
        }
        (Method::GET, ["messages", id]) => {
            let id = parse_id(id)?;
            json(&messages::detail(&ctx, id).await?)
        }
        (Method::GET, ["messages", id, "unsubscribe"]) => {
            json(&super::unsubscribe::supported(&ctx, parse_id(id)?).await?)
        }
        (Method::POST, ["messages", id, "unsubscribe"]) => {
            super::unsubscribe::execute(&ctx, parse_id(id)?).await?;
            json(&true)
        }
        (Method::GET, ["messages", id, "open-tracking"]) => {
            json(&crate::open_tracking::activity(&ctx, parse_id(id)?).await?)
        }
        (Method::GET, ["messages", id, "invite"]) => {
            let id = parse_id(id)?;
            json(&messages::invite(&ctx, id).await?)
        }
        (Method::POST, ["messages", id, "rsvp"]) => {
            let id = parse_id(id)?;
            let r: RsvpRequest = req.json()?;
            json(&send::rsvp(&ctx, id, r).await?)
        }
        (Method::GET, ["messages", id, "attachments", part]) => {
            let id = parse_id(id)?;
            let inline = q.get("inline").map(|v| v == "1" || v == "true").unwrap_or(false);
            messages::attachment(&ctx, id, part, inline).await
        }
        (Method::GET, ["threads", tid]) => {
            let tid = percent_decode(tid);
            json(&messages::thread(&ctx, &tid)?)
        }
        (Method::GET, ["search"]) if q.get("stream").is_some_and(|s| s == "1") => messages::search_stream(&ctx, q),
        (Method::GET, ["search"]) => json(&messages::search(&ctx, q, None).await?),
        (Method::POST, ["send"]) => {
            let s: SendRequest = req.json()?;
            json(&send::handle(&ctx, s).await?)
        }
        (Method::POST, ["drafts"]) => {
            let d: SaveDraftRequest = req.json()?;
            json(&send::save_draft(&ctx, d).await?)
        }

        (Method::GET, ["assistant", "connections"]) => assistant::connections(&ctx, assistant_generation(&req)?),
        (Method::POST, ["assistant", "connections", provider]) => {
            assistant::connect(&ctx, provider, assistant_generation(&req)?)
        }
        (Method::DELETE, ["assistant", "connections", provider]) => assistant::disconnect(&ctx, provider),
        (Method::GET, ["assistant", "permissions", provider]) => super::mcp::permission_view(&ctx, provider, assistant_generation(&req)?),
        (Method::POST, ["assistant", "permissions", provider]) => super::mcp::save_permissions(&ctx, provider, req.json()?),
        (Method::POST, ["mcp"]) => super::mcp::handle(&ctx, &req, assistant_generation(&req)?).await,
        (Method::GET, ["assistant", "reply-provider"]) => json(&reply::provider(&ctx)?),
        (Method::GET, ["assistant", "reply-provider", "models"]) => {
            json(&reply::models(&ctx, None, q.get("endpoint").map(String::as_str)).await?)
        }
        (Method::PUT, ["assistant", "reply-provider"]) => json(&reply::save(&ctx, None, true, req.json()?)?),
        (Method::DELETE, ["assistant", "reply-provider"]) => reply::remove(&ctx, None),
        (Method::GET, ["assistant", "reply-providers"]) => json(&reply::providers(&ctx)?),
        (Method::POST, ["assistant", "reply-providers"]) => json(&reply::save(&ctx, None, false, req.json()?)?),
        (Method::PUT, ["assistant", "reply-providers", id]) => json(&reply::save(&ctx, Some(id), false, req.json()?)?),
        (Method::DELETE, ["assistant", "reply-providers", id]) => reply::remove(&ctx, Some(id)),
        (Method::GET, ["assistant", "reply-providers", id, "models"]) => {
            json(&reply::models(&ctx, Some(id), q.get("endpoint").map(String::as_str)).await?)
        }
        (Method::GET, ["assistant", "reply-providers", id, "decision-models"]) => {
            json(&reply::decision_models(&ctx, id).await?)
        }
        (Method::GET, ["assistant", "reply-prompt"]) => json(&reply::prompt(&ctx)?),
        (Method::PUT, ["assistant", "reply-prompt"]) => json(&reply::save_prompt(&ctx, req.json()?)?),
        (Method::POST, ["assistant", "generate-reply"]) => json(&reply::generate(&ctx, req.json()?).await?),
        (Method::GET, ["assistant", "reviews"]) => json(&assistant::reviews(&ctx)?),
        (Method::POST, ["assistant", "reviews", id, "approve"]) => assistant::approve(&ctx, id, assistant_generation(&req)?).await,
        (Method::DELETE, ["assistant", "reviews", id]) => assistant::dismiss(&ctx, id),

        // -- usage -----------------------------------------------------------------
        (Method::GET, ["me", "usage"]) => {
            let (plan, limits) = ctx.plan();
            json(&Usage {
                plan,
                limits,
                accounts: ctx.store.account_rows()?.len() as u32,
                cache_bytes: ctx.store.body_cache_bytes()?.max(0) as u64,
            })
        }

        // -- settings ------------------------------------------------------------------
        (Method::GET, ["settings"]) => json(&ctx.store.settings()?),
        (Method::PUT, ["settings", "inbox-grouping"]) => {
            let settings = categorization::save(&ctx, req.json()?).await?;
            remember(&ctx, op_id, &settings)
        }
        (Method::PUT, ["settings", "tags"]) => {
            let settings = super::tags::save(&ctx, req.json()?).await?;
            remember(&ctx, op_id, &settings)
        }
        (Method::PUT, ["settings"]) => {
            let body: serde_json::Value = req.json()?;
            let mut s: Settings = serde_json::from_value(body.clone())?;
            let current = ctx.store.settings()?;
            if body.get("track_sent_opens").is_none() {
                s.track_sent_opens = current.track_sent_opens;
            }
            if s.track_sent_opens && !current.track_sent_opens && !crate::open_tracking::available(&ctx.env.cfg) {
                return Err(ApiErr::not_configured("Open tracking"));
            }
            s.inbox_grouping = current.inbox_grouping;
            s.tags = current.tags;
            if s.undo_send_seconds > 60 {
                return Err(ApiErr::bad_request("undo_send_seconds must be ≤ 60"));
            }
            ctx.store.set_settings(&s)?;
            ctx.broadcast_changed();
            json(&s)
        }

        // -- push -----------------------------------------------------------------------
        (Method::POST, ["push", "android", "register"]) => {
            if ctx.env.cfg.android_push.is_none() {
                return Err(ApiErr::not_configured("Android push"));
            }
            let registration: crate::android_push::Registration = req.json()?;
            if !registration.valid() {
                return Err(ApiErr::bad_request("Invalid Android notification registration"));
            }
            ctx.store.register_android_push(&registration)?;
            ctx.ensure_alarm_within(ctx.env.cfg.sync.push_ms).await;
            http::ok()
        }
        (Method::POST, ["push", "android", "test"]) => {
            #[derive(Deserialize)]
            struct Test {
                installation: String,
                test_id: Option<String>,
            }
            let test: Test = req.json()?;
            let test_id = test.test_id.filter(|id| {
                id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
            });
            let payload = serde_json::json!({"test": true, "test_id": test_id});
            if notify::send_android(&ctx, &[payload], Some(&test.installation)).await == 0 {
                return Err(ApiErr::connection_failed("Could not deliver an Android notification"));
            }
            json(&serde_json::json!({"ok": true, "receipt": test_id.is_some()}))
        }
        (Method::POST, ["push", "android", "unregister"]) => {
            #[derive(Deserialize)]
            struct Unregister {
                installation: String,
            }
            let unregister: Unregister = req.json()?;
            ctx.store.delete_android_push_installation(&unregister.installation)?;
            http::ok()
        }
        (Method::POST, ["push", "subscribe"]) => {
            let s: PushSubscription = req.json()?;
            if s.endpoint.len() > 2048 || !crate::push::supported_endpoint(&s.endpoint) {
                return Err(ApiErr::bad_request("Invalid push endpoint"));
            }
            let p256dh = crate::util::b64url_decode(&s.keys.p256dh).unwrap_or_default();
            let auth = crate::util::b64url_decode(&s.keys.auth).unwrap_or_default();
            if p256dh.len() != 65 || auth.len() != 16 {
                return Err(ApiErr::bad_request("Invalid push subscription keys"));
            }
            ctx.store.upsert_push_sub(&s)?;
            ctx.ensure_alarm_within(ctx.env.cfg.sync.push_ms).await;
            http::ok()
        }
        (Method::POST, ["push", "unsubscribe"]) => {
            #[derive(Deserialize)]
            struct U {
                endpoint: String,
            }
            let u: U = req.json()?;
            ctx.store.delete_push_sub(&u.endpoint)?;
            http::ok()
        }
        (Method::POST, ["push", "test"]) => {
            if ctx.env.vapid().is_none() {
                return Err(ApiErr::not_configured("Web Push"));
            }
            #[derive(Deserialize)]
            struct Test {
                endpoint: Option<String>,
            }
            let test: Test = req.json()?;
            let payload = PushPayload {
                title: "WireShock".into(),
                body: "Notifications are working.".into(),
                tag: "test".into(),
                url: "/#/inbox".into(),
                account_id: String::new(),
                message_id: None,
                unread_total: ctx.store.unread_inbox_total()?,
            };
            let (ok, failed) = notify::send(&ctx, &payload, "high", test.endpoint.as_deref()).await;
            if ok == 0 {
                return Err(if failed > 0 {
                    ApiErr::connection_failed("Push service rejected the notification. Turn notifications on again and retry.")
                } else {
                    ApiErr::bad_request("Turn on notifications on this device before testing.")
                });
            }
            http::ok()
        }

        _ => Err(ApiErr::not_found("Endpoint")),
    }
}

fn parse_id(s: &str) -> ApiResult<i64> {
    s.parse().map_err(|_| ApiErr::bad_request("Invalid id"))
}


fn assistant_generation(req: &Request) -> ApiResult<i64> {
    req.header("x-assistant-generation")
        .and_then(|s| s.parse().ok())
        .ok_or_else(ApiErr::unauthorized)
}

pub(super) fn queue_sync(ctx: &Rc<TenantCtx>, account: Option<String>) -> ApiResult<()> {
    if let Some(id) = &account {
        if ctx.store.account_row(id)?.is_none() {
            return Err(ApiErr::not_found("Account"));
        }
    }
    let tenant = ctx.clone();
    let mut request = SyncRequest::manual(ctx, account.map(|id| vec![id]));
    request.relist = true;
    ctx.spawn(async move {
        sync::run_pass(tenant.clone(), request).await;
        tenant.reschedule().await;
    });
    Ok(())
}
