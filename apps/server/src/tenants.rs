//! Native tenant actors: one OS thread per user running a current-thread
//! tokio runtime + `LocalSet` (the equivalent of a Durable Object). All of a
//! tenant's work — API requests, alarms, sync passes, IMAP IDLE watchers —
//! runs there, serialized, against its own SQLite file.

use std::any::Any;
use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::LocalBoxFuture;
use tokio::sync::{broadcast, mpsc, oneshot, Notify};
use tokio_util::sync::CancellationToken;
use wireshock_backend::http::{error_response, Request, Response};
use wireshock_backend::platform::{TenantHost, Tenants};
use wireshock_backend::tenant::Tenant;
use wireshock_backend::util::now_ms;
use wireshock_backend::ApiErr;
use wireshock_types::ClientEvent;

use crate::app::Shared;
use crate::sqlite::{self, TenantDb};

enum Msg {
    Fetch(Box<Request>, oneshot::Sender<Response>),
    Client(ClientEvent),
    Hello(oneshot::Sender<String>),
}

/// Cross-thread handle to a running tenant actor.
pub struct TenantHandle {
    pub user_id: String,
    tx: mpsc::UnboundedSender<Msg>,
    /// Live events for `/api/events` sockets.
    pub events: broadcast::Sender<Arc<str>>,
    /// socket id → foreground flag.
    sockets: Mutex<HashMap<u64, bool>>,
    next_socket: AtomicU64,
    /// Cancelled when the tenant stops (sockets close).
    pub closed: CancellationToken,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl TenantHandle {
    pub fn add_socket(&self) -> u64 {
        let id = self.next_socket.fetch_add(1, Ordering::Relaxed);
        self.lock_sockets().insert(id, true);
        id
    }

    pub fn set_foreground(&self, socket: u64, fg: bool) {
        if let Some(v) = self.lock_sockets().get_mut(&socket) {
            *v = fg;
        }
    }

    pub fn remove_socket(&self, socket: u64) {
        self.lock_sockets().remove(&socket);
    }

    fn lock_sockets(&self) -> std::sync::MutexGuard<'_, HashMap<u64, bool>> {
        self.sockets.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn client_event(&self, ev: ClientEvent) {
        let _ = self.tx.send(Msg::Client(ev));
    }

    pub async fn hello(&self) -> Option<String> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(Msg::Hello(tx)).ok()?;
        rx.await.ok()
    }

    pub async fn fetch(&self, req: Request) -> Response {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Msg::Fetch(Box::new(req), tx)).is_err() {
            return error_response(&ApiErr::new(503, "internal", "Tenant is restarting, try again"));
        }
        rx.await
            .unwrap_or_else(|_| error_response(&ApiErr::new(503, "internal", "Tenant stopped, try again")))
    }
}

/// All running tenant actors.
#[derive(Default)]
pub struct Registry {
    map: Mutex<HashMap<String, Arc<TenantHandle>>>,
}

impl Registry {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<TenantHandle>>> {
        self.map.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The running actor for `user_id`, started on demand.
    pub fn get(&self, shared: &Arc<Shared>, user_id: &str) -> Arc<TenantHandle> {
        let mut map = self.lock();
        if let Some(h) = map.get(user_id) {
            if !h.closed.is_cancelled() {
                return h.clone();
            }
        }
        let h = spawn(shared.clone(), user_id.to_string());
        map.insert(user_id.to_string(), h.clone());
        h
    }

    fn remove(&self, user_id: &str, handle: &Arc<TenantHandle>) {
        let mut map = self.lock();
        if map.get(user_id).is_some_and(|h| Arc::ptr_eq(h, handle)) {
            map.remove(user_id);
        }
    }

    /// Stop every actor and wait (bounded) for their threads.
    pub async fn shutdown(&self, timeout: Duration) {
        let handles: Vec<Arc<TenantHandle>> = self.lock().drain().map(|(_, h)| h).collect();
        for h in &handles {
            h.closed.cancel();
        }
        let joins: Vec<_> = handles
            .iter()
            .filter_map(|h| h.thread.lock().ok().and_then(|mut t| t.take()))
            .collect();
        let wait = tokio::task::spawn_blocking(move || {
            for j in joins {
                let _ = j.join();
            }
        });
        if tokio::time::timeout(timeout, wait).await.is_err() {
            tracing::warn!("some tenants did not stop within {timeout:?}");
        }
    }
}

/// Router → tenant dispatch for the core.
pub struct NativeTenants(pub Arc<Shared>);

#[async_trait(?Send)]
impl Tenants for NativeTenants {
    async fn fetch(&self, user_id: &str, req: Request) -> Response {
        self.0.tenants.get(&self.0, user_id).fetch(req).await
    }
}

pub fn db_path(shared: &Shared, user_id: &str) -> PathBuf {
    shared.cfg.tenants_dir().join(format!("{user_id}.db"))
}

fn valid_user_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn spawn(shared: Arc<Shared>, user_id: String) -> Arc<TenantHandle> {
    let (tx, rx) = mpsc::unbounded_channel();
    let (events, _) = broadcast::channel(256);
    let closed = shared.shutdown.child_token();
    let handle = Arc::new(TenantHandle {
        user_id: user_id.clone(),
        tx,
        events,
        sockets: Mutex::new(HashMap::new()),
        next_socket: AtomicU64::new(1),
        closed,
        thread: Mutex::new(None),
    });
    let h2 = handle.clone();
    let short: String = user_id.chars().rev().take(8).collect::<String>().chars().rev().collect();
    let thread = std::thread::Builder::new()
        .name(format!("tenant-{short}"))
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::error!("tenant runtime: {e}");
                    return;
                }
            };
            let local = tokio::task::LocalSet::new();
            let destroyed = local.block_on(&rt, actor(shared.clone(), h2.clone(), rx));
            // Dropping the LocalSet ends every remaining task (IDLE watchers,
            // background syncs) and with them the last DB handles.
            drop(local);
            drop(rt);
            h2.closed.cancel();
            shared.tenants.remove(&h2.user_id, &h2);
            if destroyed {
                let path = db_path(&shared, &h2.user_id);
                for suffix in ["", "-wal", "-shm"] {
                    let p = PathBuf::from(format!("{}{suffix}", path.display()));
                    if let Err(e) = std::fs::remove_file(&p) {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            tracing::warn!("removing {}: {e}", p.display());
                        }
                    }
                }
                tracing::info!("tenant {} deleted", h2.user_id);
            }
        })
        .expect("spawn tenant thread");
    *handle.thread.lock().unwrap_or_else(|p| p.into_inner()) = Some(thread);
    handle
}

/// [`TenantHost`] for a native actor.
struct Host {
    handle: Arc<TenantHandle>,
    shared: Arc<Shared>,
    alarm: Cell<Option<i64>>,
    wake: Notify,
    destroyed: Cell<bool>,
}

#[async_trait(?Send)]
impl TenantHost for Host {
    fn broadcast(&self, text: &str) {
        let _ = self.handle.events.send(Arc::from(text));
    }
    fn has_clients(&self) -> bool {
        !self.handle.lock_sockets().is_empty()
    }
    fn has_foreground_client(&self) -> bool {
        self.handle.lock_sockets().values().any(|fg| *fg)
    }
    fn close_sockets(&self, _reason: &str) {
        self.handle.closed.cancel();
    }
    async fn get_alarm(&self) -> Option<i64> {
        self.alarm.get()
    }
    async fn set_alarm(&self, at_ms: i64) {
        self.alarm.set(Some(at_ms));
        self.wake.notify_one();
    }
    async fn delete_alarm(&self) {
        self.alarm.set(None);
        self.wake.notify_one();
    }
    fn spawn(&self, fut: LocalBoxFuture<'static, ()>) {
        tokio::task::spawn_local(fut);
    }
    async fn sync_permit(&self) -> Box<dyn Any> {
        match self.shared.sync_slots.clone().acquire_owned().await {
            Ok(p) => Box::new(p),
            Err(_) => Box::new(()),
        }
    }
    async fn destroy(&self) -> Result<(), String> {
        // Files are removed once the actor has stopped and closed the DB.
        self.destroyed.set(true);
        Ok(())
    }
}

/// Runs until the tenant stops; returns true when its data was destroyed.
async fn actor(shared: Arc<Shared>, handle: Arc<TenantHandle>, mut rx: mpsc::UnboundedReceiver<Msg>) -> bool {
    let user_id = handle.user_id.clone();
    if !valid_user_id(&user_id) {
        tracing::error!("refusing to start tenant for invalid id {user_id:?}");
        return false;
    }
    let path = db_path(&shared, &user_id);
    let conn = match sqlite::open(&path) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("opening {}: {e}", path.display());
            return false;
        }
    };
    let host = Rc::new(Host {
        handle: handle.clone(),
        shared: shared.clone(),
        alarm: Cell::new(None),
        wake: Notify::new(),
        destroyed: Cell::new(false),
    });
    let tenant = Rc::new(Tenant::new(shared.env(), Rc::new(TenantDb(conn)), host.clone()));
    if let Err(e) = tenant.ctx.bind_tenant(&user_id) {
        tracing::error!("tenant {user_id}: {e}");
        return false;
    }
    tenant.start().await;
    tracing::debug!("tenant {user_id} started");

    let alarm_running = Rc::new(Cell::new(false));
    loop {
        let alarm_at = host.alarm.get();
        let sleep = async {
            match alarm_at {
                Some(at) => tokio::time::sleep(Duration::from_millis((at - now_ms()).max(0) as u64)).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = handle.closed.cancelled() => break,
            msg = rx.recv() => match msg {
                None => break,
                Some(Msg::Fetch(req, reply)) => {
                    let (t, h, uid) = (tenant.clone(), host.clone(), user_id.clone());
                    tokio::task::spawn_local(async move {
                        let resp = t.fetch(&uid, *req).await;
                        let _ = reply.send(resp);
                        if h.destroyed.get() {
                            h.handle.closed.cancel();
                        }
                    });
                }
                Some(Msg::Client(ev)) => {
                    let t = tenant.clone();
                    tokio::task::spawn_local(async move { t.client_event(ev).await });
                }
                Some(Msg::Hello(reply)) => {
                    let _ = reply.send(tenant.hello());
                }
            },
            _ = host.wake.notified() => {}
            _ = sleep => {
                host.alarm.set(None);
                if alarm_running.get() {
                    // Previous pass still running: check again shortly.
                    host.alarm.set(Some(now_ms() + 5_000));
                } else {
                    alarm_running.set(true);
                    let (t, flag) = (tenant.clone(), alarm_running.clone());
                    tokio::task::spawn_local(async move {
                        t.alarm().await;
                        flag.set(false);
                    });
                }
            }
        }
    }

    let destroyed = host.destroyed.get();
    if !destroyed {
        tracing::debug!("tenant {user_id} stopped");
    }
    destroyed
}
