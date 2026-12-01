//! The HTTP server: `/api/*` (core router on a pool of `LocalSet` threads),
//! `/api/events` WebSockets, `/healthz`, and the PWA.

use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, State};
use axum::http::{Request as HttpRequest, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{broadcast, Semaphore};
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;
use tokio_util::task::LocalPoolHandle;
use tower_http::compression::CompressionLayer;
use wireshock_backend::db::Db;
use wireshock_backend::http::{error_response, parse_query, Request, Upgrade, MAX_BODY_BYTES};
use wireshock_backend::mailer::{parse_from, SmtpMailer};
use wireshock_backend::platform::Mailer;
use wireshock_backend::{ApiErr, Env};
use wireshock_types::ClientEvent;

use crate::config::Config;
use crate::platform::{NativeNet, ReqwestHttp, TokioRuntime};
use crate::sqlite::GlobalDb;
use crate::tenants::{NativeTenants, Registry};
use crate::web::WebAssets;

/// Process-wide state (`Send + Sync`). `!Send` core services are built per
/// thread from it with [`Shared::env`].
pub struct Shared {
    pub cfg: Config,
    pub core: wireshock_backend::Config,
    pub global: GlobalDb,
    pub http: reqwest::Client,
    pub tls: TlsConnector,
    /// Global limit on concurrent account sync passes.
    pub sync_slots: Arc<Semaphore>,
    pub tenants: Registry,
    pub pool: LocalPoolHandle,
    pub web: WebAssets,
    pub shutdown: CancellationToken,
}

impl Shared {
    /// Core services for the current thread.
    pub fn env(&self) -> Env {
        let net: Rc<NativeNet> = Rc::new(NativeNet {
            tls: self.tls.clone(),
            allow_private_mail: self.cfg.allow_private_mail,
            allow_plaintext_mail: self.cfg.allow_plaintext_mail,
        });
        let rt = Rc::new(TokioRuntime);
        let mailer: Option<Rc<dyn Mailer>> = self.cfg.smtp.as_ref().map(|s| {
            Rc::new(SmtpMailer {
                net: net.clone(),
                rt: rt.clone(),
                ehlo: self.core.ehlo_name.clone(),
                server: s.server.clone(),
                username: s.username.clone(),
                password: s.password.clone(),
                from: parse_from(&s.from),
            }) as Rc<dyn Mailer>
        });
        Env {
            cfg: Rc::new(self.core.clone()),
            db: Db::new(Rc::new(self.global.clone())),
            http: Rc::new(ReqwestHttp(self.http.clone())),
            net,
            rt,
            mailer,
        }
    }

    /// Run a `!Send` core future on the local pool and wait for its result.
    pub async fn run_local<F, Fut, T>(self: &Arc<Self>, f: F) -> Result<T, ApiErr>
    where
        F: FnOnce(Arc<Shared>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = T> + 'static,
        T: Send + 'static,
    {
        let me = self.clone();
        self.pool
            .spawn_pinned(move || f(me))
            .await
            .map_err(|e| ApiErr::internal(format!("worker task failed: {e}")))
    }
}

pub fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/.well-known/assetlinks.json", get(api))
        .route("/api", any(api))
        .route("/api/{*rest}", any(api))
        .fallback(crate::web::serve)
        .layer(CompressionLayer::new())
        .with_state(shared)
}

async fn healthz(State(shared): State<Arc<Shared>>) -> Response {
    let ok = shared
        .run_local(|s| async move { s.env().db.user_count().await.is_ok() })
        .await
        .unwrap_or(false);
    if ok {
        (StatusCode::OK, "ok\n").into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "database unavailable\n").into_response()
    }
}

fn to_axum(r: wireshock_backend::Response) -> Response {
    let body = r.stream.map_or_else(|| Body::from(r.body), Body::from_stream);
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::from_u16(r.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    *resp.headers_mut() = r.headers;
    resp
}

async fn api(
    State(shared): State<Arc<Shared>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: HttpRequest<Body>,
) -> Response {
    let (mut parts, body) = req.into_parts();
    let ws = if parts.uri.path() == "/api/events" {
        WebSocketUpgrade::from_request_parts(&mut parts, &()).await.ok()
    } else {
        None
    };
    let bytes = match axum::body::to_bytes(body, MAX_BODY_BYTES + 1).await {
        Ok(b) if b.len() <= MAX_BODY_BYTES => b,
        Ok(_) | Err(_) => {
            return to_axum(error_response(&ApiErr::new(413, "bad_request", "Request body too large")));
        }
    };
    let core_req = Request {
        method: parts.method.clone(),
        path: parts.uri.path().to_string(),
        query: parse_query(parts.uri.query()),
        ip: crate::web::client_ip(Some(peer.ip()), &parts.headers, shared.cfg.trust_proxy),
        headers: parts.headers,
        body: bytes.to_vec(),
    };
    let resp = shared
        .run_local(|s| async move {
            let env = s.env();
            let tenants = NativeTenants(s.clone());
            wireshock_backend::router::handle(&env, &tenants, core_req).await
        })
        .await;
    let resp = match resp {
        Ok(r) => r,
        Err(e) => error_response(&e),
    };
    match (&resp.upgrade, ws) {
        (Some(Upgrade::Events { user_id, session_hash }), Some(ws)) => {
            let user_id = user_id.clone();
            let session_hash = session_hash.clone();
            let s = shared.clone();
            ws.max_message_size(16 * 1024).on_upgrade(move |socket| events_socket(socket, s, user_id, session_hash))
        }
        (Some(_), None) => to_axum(error_response(&ApiErr::bad_request("Expected a WebSocket upgrade"))),
        (None, _) => to_axum(resp),
    }
}

/// Bridge one `/api/events` WebSocket to the user's tenant actor.
async fn events_socket(socket: WebSocket, shared: Arc<Shared>, user_id: String, session_hash: String) {
    let active = || {
        let user_id = user_id.clone();
        let session_hash = session_hash.clone();
        shared.run_local(|s| async move {
            s.env().db.session_is_active(&session_hash, &user_id).await
        })
    };
    if !matches!(active().await, Ok(true)) {
        return;
    }
    let handle = shared.tenants.get(&shared, &user_id);
    let id = handle.add_socket();
    let mut events = handle.events.subscribe();
    let (mut sink, mut stream) = socket.split();
    if let Some(hello) = handle.hello().await {
        if sink.send(Message::Text(hello.into())).await.is_err() {
            handle.remove_socket(id);
            return;
        }
    }
    let keepalive = tokio::time::sleep(Duration::from_secs(50));
    tokio::pin!(keepalive);
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Ok(text) => {
                    if !matches!(active().await, Ok(true)) || sink.send(Message::Text(text.as_ref().into())).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            msg = stream.next() => match msg {
                Some(Ok(Message::Text(text))) => {
                    if !matches!(active().await, Ok(true)) { break; }
                    let Ok(ev) = serde_json::from_str::<ClientEvent>(text.as_str()) else { continue };
                    match ev {
                        ClientEvent::Ping => {
                            if sink.send(Message::Text(r#"{"type":"pong"}"#.into())).await.is_err() {
                                break;
                            }
                        }
                        ClientEvent::Foreground => {
                            handle.set_foreground(id, true);
                            handle.client_event(ev);
                        }
                        ClientEvent::Background => handle.set_foreground(id, false),
                        other => handle.client_event(other),
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
            _ = &mut keepalive => {
                keepalive.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(50));
                if !matches!(active().await, Ok(true)) || sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            _ = handle.closed.cancelled() => {
                let _ = sink.send(Message::Close(None)).await;
                break;
            }
        }
    }
    handle.remove_socket(id);
}

/// Daily housekeeping of the global database.
pub fn spawn_housekeeping(shared: Arc<Shared>) {
    tokio::spawn(async move {
        loop {
            let r = shared.run_local(|s| async move { s.env().db.cleanup().await }).await;
            if let Ok(Err(e)) | Err(e) = r {
                tracing::warn!("cleanup failed: {e}");
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(6 * 3600)) => {}
                _ = shared.shutdown.cancelled() => return,
            }
        }
    });
}

/// Start actors for every user with stored data so sync, IDLE and push run
/// without anyone signed in.
pub async fn boot_tenants(shared: &Arc<Shared>) {
    let ids = shared
        .run_local(|s| async move { s.env().db.all_user_ids().await })
        .await;
    let ids = match ids {
        Ok(Ok(ids)) => ids,
        Ok(Err(e)) | Err(e) => {
            tracing::error!("listing users: {e}");
            return;
        }
    };
    let mut n = 0;
    for id in ids {
        if crate::tenants::db_path(shared, &id).exists() {
            shared.tenants.get(shared, &id);
            n += 1;
        }
    }
    tracing::info!("started {n} tenant(s)");
}
