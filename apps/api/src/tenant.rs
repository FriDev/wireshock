//! The `Tenant` Durable Object: hosts the core tenant actor for one user
//! (`user:<id>`). Alarms drive sync passes; event sockets are hibernatable.

use std::any::Any;
use std::rc::Rc;

use async_trait::async_trait;
use futures_util::future::LocalBoxFuture;
use serde::{Deserialize, Serialize};
use wireshock_backend::platform::TenantHost;
use wireshock_backend::router::{SESSION_HEADER, USER_HEADER};
use wireshock_types::ClientEvent;
use worker::*;

use crate::platform::{core_env, to_core, to_worker, DoSql};

#[durable_object]
pub struct Tenant {
    core: wireshock_backend::tenant::Tenant,
    host: Rc<DoHost>,
    env: Env,
}

/// Per-socket state persisted across hibernation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SocketMeta {
    foreground: bool,
    user_id: String,
    session_hash: String,
}

struct DoHost {
    state: State,
    db: wireshock_backend::db::Db,
}

fn at_time(ms: i64) -> ScheduledTime {
    ScheduledTime::new(js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64)))
}

#[async_trait(?Send)]
impl TenantHost for DoHost {
    fn broadcast(&self, text: &str) {
        let sockets = self.state.get_websockets();
        if sockets.is_empty() { return; }
        let db = self.db.clone();
        let text = text.to_owned();
        self.state.wait_until(async move {
            for ws in sockets {
                let meta = ws.deserialize_attachment::<SocketMeta>().ok().flatten();
                if let Some(meta) = meta {
                    if db.session_is_active(&meta.session_hash, &meta.user_id).await {
                        let _ = ws.send_with_str(&text);
                        continue;
                    }
                }
                let _ = ws.close(Some(1008), Some("Session ended"));
            }
        });
    }
    fn has_clients(&self) -> bool {
        !self.state.get_websockets().is_empty()
    }
    fn has_foreground_client(&self) -> bool {
        self.state.get_websockets().iter().any(|ws| {
            ws.deserialize_attachment::<SocketMeta>()
                .ok()
                .flatten()
                .map(|m| m.foreground)
                .unwrap_or(false)
        })
    }
    fn close_sockets(&self, reason: &str) {
        for ws in self.state.get_websockets() {
            let _ = ws.close(Some(1000), Some(reason));
        }
    }
    async fn get_alarm(&self) -> Option<i64> {
        self.state.storage().get_alarm().await.ok().flatten()
    }
    async fn set_alarm(&self, at_ms: i64) {
        let _ = self.state.storage().set_alarm(at_time(at_ms)).await;
    }
    async fn delete_alarm(&self) {
        let _ = self.state.storage().delete_alarm().await;
    }
    fn spawn(&self, fut: LocalBoxFuture<'static, ()>) {
        self.state.wait_until(fut);
    }
    async fn sync_permit(&self) -> Box<dyn Any> {
        // Concurrency is bounded per DO (SyncPolicy::account_concurrency).
        Box::new(())
    }
    async fn destroy(&self) -> std::result::Result<(), String> {
        self.state.storage().delete_all().await.map_err(|e| e.to_string())
    }
}

impl DurableObject for Tenant {
    fn new(state: State, env: Env) -> Self {
        crate::logging::init();
        let sql = state.storage().sql();
        let core_config = core_env(&env).expect("D1 binding `DB` is required");
        let host = Rc::new(DoHost { state, db: core_config.db.clone() });
        Self {
            core: wireshock_backend::tenant::Tenant::new(core_config, Rc::new(DoSql(sql)), host.clone()),
            host,
            env,
        }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        let user = req.headers().get(USER_HEADER)?.unwrap_or_default();
        if req.path() == crate::gmail_push::SYNC_PATH && req.method() == Method::Post {
            return crate::gmail_push::sync_inbox(self.core.ctx.clone(), &user, &req.text().await?).await;
        }
        let is_ws = req.headers().get("Upgrade")?.map(|u| u.eq_ignore_ascii_case("websocket")).unwrap_or(false);
        if is_ws && req.path() == "/api/events" {
            if let Err(e) = self.core.ctx.bind_tenant(&user) {
                return Ok(to_worker(wireshock_backend::http::error_response(&e)));
            }
            let hash = req.headers().get(SESSION_HEADER)?.unwrap_or_default();
            if hash.is_empty() || !self.host.db.session_is_active(&hash, &user).await {
                return Response::error("Session ended", 401);
            }
            return self.accept_events(user, hash);
        }
        let creq = to_core(&mut req).await?;
        Ok(to_worker(self.core.fetch(&user, creq).await))
    }

    async fn alarm(&self) -> Result<Response> {
        self.core.alarm().await;
        if let Err(error) = crate::gmail_push::renew(&self.env, &self.core.ctx).await {
            log::warn!("Gmail watch maintenance failed: {error}");
        }
        Response::ok("ok")
    }

    async fn websocket_message(&self, ws: WebSocket, message: WebSocketIncomingMessage) -> Result<()> {
        let Some(mut meta) = ws.deserialize_attachment::<SocketMeta>().ok().flatten() else {
            let _ = ws.close(Some(1008), Some("Session ended"));
            return Ok(());
        };
        if !self.host.db.session_is_active(&meta.session_hash, &meta.user_id).await {
            let _ = ws.close(Some(1008), Some("Session ended"));
            return Ok(());
        }
        let text = match message {
            WebSocketIncomingMessage::String(s) => s,
            WebSocketIncomingMessage::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
        };
        if text.len() > 16 * 1024 { return Ok(()); }
        let Ok(event) = serde_json::from_str::<ClientEvent>(&text) else {
            return Ok(());
        };
        match &event {
            ClientEvent::Ping => {
                let _ = ws.send_with_str(r#"{"type":"pong"}"#);
                return Ok(());
            }
            ClientEvent::Foreground => {
                meta.foreground = true;
                let _ = ws.serialize_attachment(&meta);
            }
            ClientEvent::Background => {
                meta.foreground = false;
                let _ = ws.serialize_attachment(&meta);
            }
            ClientEvent::SyncNow { .. } => {}
        }
        self.core.client_event(event).await;
        Ok(())
    }

    async fn websocket_close(&self, ws: WebSocket, _code: usize, _reason: String, _was_clean: bool) -> Result<()> {
        let _ = ws.close(Some(1000), Some("closed"));
        Ok(())
    }

    async fn websocket_error(&self, _ws: WebSocket, _error: Error) -> Result<()> {
        Ok(())
    }
}

impl Tenant {
    /// Accept a hibernatable WebSocket for `/api/events`.
    fn accept_events(&self, user_id: String, session_hash: String) -> Result<Response> {
        let pair = WebSocketPair::new()?;
        self.host.state.accept_web_socket(&pair.server);
        let _ = pair.server.serialize_attachment(SocketMeta { foreground: true, user_id, session_hash });
        let _ = pair.server.send_with_str(self.core.hello());
        Response::from_websocket(pair.client)
    }
}
