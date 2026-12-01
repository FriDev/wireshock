//! The per-user tenant actor: owns the user's SQLite database (accounts,
//! mail cache, settings, push subscriptions), schedules sync passes, holds
//! IMAP IDLE watchers (when the policy allows), and broadcasts live events.
//!
//! Hosted by a Durable Object on Cloudflare and by a dedicated thread with a
//! current-thread runtime natively; either way all of a tenant's work runs on
//! one thread, so store calls without an `.await` in between are atomic.

pub mod accounts;
pub mod actions;
pub mod api;
pub mod assistant;
pub mod categorization;
pub(crate) mod tags;
pub mod messages;
mod mcp;
pub mod notify;
mod snooze;
pub mod reply;
pub mod schema;
pub mod search;
pub mod send;
pub mod store;
pub mod unsubscribe;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use wireshock_types::{ClientEvent, Plan, PlanLimits, ServerEvent};

use crate::crypto::{CredCipher, DEV_MASTER_KEY};
use crate::env::Env;
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, Request, Response};
use crate::platform::{TenantHost, TenantSql};
use crate::util::now_ms;
use store::Store;

/// How long a looked-up plan is trusted before re-reading the global DB.
const PLAN_TTL_MS: i64 = 60_000;

pub struct TenantCtx {
    pub env: Env,
    pub store: Store,
    pub host: Rc<dyn TenantHost>,
    mem: RefCell<Mem>,
    tagging: std::cell::Cell<bool>,
    categorizing: std::cell::Cell<bool>,
}

#[derive(Default)]
struct Mem {
    tenant_id: Option<String>,
    cipher: Option<CredCipher>,
    syncing: HashSet<String>,
    /// Accounts whose sync was requested while one was running.
    rerun: HashSet<String>,
    /// account id → (access token, expires_at ms)
    tokens: HashMap<String, (String, i64)>,
    /// account id → running IDLE watcher.
    watchers: HashMap<String, crate::sync::idle::Watcher>,
    /// (plan, fetched_at ms) of the owning user.
    plan: Option<(Plan, u32, i64)>,
    /// Per-account FIFO queue of remote action plans (serialized one IMAP
    /// session at a time per account so bursts never race or hit connection limits).
    action_queues: HashMap<String, VecDeque<actions::Plan>>,
    /// Accounts whose action queue drain task is currently running.
    action_running: HashSet<String>,
    /// Monotonic local message mutation generation so a failed earlier plan
    /// (e.g. MarkRead) never reverts a message moved/deleted by a later plan.
    msg_gen_seq: u64,
    msg_gen: HashMap<i64, u64>,
    /// Reference-counted `(folder_id, uid)` pairs whose remote Move/Expunge is
    /// currently queued or in-flight, preventing sync/fetch_older from re-inserting them.
    inflight_removed_uids: HashMap<(i64, u32), u32>,
}

impl TenantCtx {
    pub fn tenant_id(&self) -> Option<String> {
        if let Some(t) = self.mem.borrow().tenant_id.clone() {
            return Some(t);
        }
        let t = self.store.meta_get("tenant_id").ok().flatten()?;
        self.mem.borrow_mut().tenant_id = Some(t.clone());
        Some(t)
    }

    /// Bind this tenant to its user on first request; reject mismatches.
    pub fn bind_tenant(&self, user_id: &str) -> ApiResult<()> {
        match self.tenant_id() {
            Some(t) if t == user_id => Ok(()),
            Some(_) => Err(ApiErr::forbidden("Tenant mismatch")),
            None => {
                self.store.meta_set("tenant_id", user_id)?;
                self.mem.borrow_mut().tenant_id = Some(user_id.to_string());
                Ok(())
            }
        }
    }

    pub fn cipher(&self) -> ApiResult<CredCipher> {
        if let Some(c) = self.mem.borrow().cipher.clone() {
            return Ok(c);
        }
        let tenant = self.tenant_id().ok_or_else(|| ApiErr::internal("tenant not bound"))?;
        let master = match &self.env.cfg.master_key {
            Some(k) => k.clone(),
            None if self.env.cfg.dev_mode => DEV_MASTER_KEY.to_string(),
            None => return Err(ApiErr::not_configured("Master key")),
        };
        let c = CredCipher::derive(&master, &tenant);
        self.mem.borrow_mut().cipher = Some(c.clone());
        Ok(c)
    }

    /// The owner's plan and its limits (cached; see [`Self::refresh_plan`]).
    pub fn plan(&self) -> (Plan, PlanLimits) {
        let (plan, paid_accounts, _) = self.mem.borrow().plan.unwrap_or_default();
        let mut limits = self.env.cfg.plans.limits(plan);
        if paid_accounts > 0 {
            limits.max_accounts = paid_accounts;
        }
        (plan, limits)
    }

    /// Body cache cap for the owner's plan.
    pub fn cache_cap(&self) -> i64 {
        self.plan().1.cache_bytes.min(i64::MAX as u64) as i64
    }

    /// Re-read the owner's plan from the global DB when the cache is stale.
    pub async fn refresh_plan(&self) {
        let fresh = self.mem.borrow().plan.is_some_and(|(_, _, at)| at > now_ms() - PLAN_TTL_MS);
        if fresh {
            return;
        }
        let Some(user_id) = self.tenant_id() else { return };
        match self.env.db.user_by_id(&user_id).await {
            Ok(Some(u)) => self.mem.borrow_mut().plan = Some((u.plan(), u.paid_accounts, now_ms())),
            Ok(None) => {}
            Err(e) => log::warn!("plan lookup for {user_id} failed: {e}"),
        }
    }

    pub fn cached_token(&self, account_id: &str) -> Option<(String, i64)> {
        self.mem.borrow().tokens.get(account_id).cloned()
    }

    pub fn cache_token(&self, account_id: &str, token: &str, expires_at: i64) {
        self.mem
            .borrow_mut()
            .tokens
            .insert(account_id.to_string(), (token.to_string(), expires_at));
    }

    pub fn forget_token(&self, account_id: &str) {
        self.mem.borrow_mut().tokens.remove(account_id);
    }

    /// Mark an account as syncing; false if a sync is already running (the
    /// request is remembered and re-run when the current pass ends).
    pub fn begin_sync(&self, account_id: &str) -> bool {
        let mut m = self.mem.borrow_mut();
        if m.syncing.insert(account_id.to_string()) {
            true
        } else {
            m.rerun.insert(account_id.to_string());
            false
        }
    }

    /// Returns true when another sync was requested meanwhile.
    pub fn end_sync(&self, account_id: &str) -> bool {
        let mut m = self.mem.borrow_mut();
        m.syncing.remove(account_id);
        m.rerun.remove(account_id)
    }

    pub(crate) fn watchers(&self) -> std::cell::RefMut<'_, HashMap<String, crate::sync::idle::Watcher>> {
        std::cell::RefMut::map(self.mem.borrow_mut(), |m| &mut m.watchers)
    }

    // -- serialized action queue + in-flight tracking -------------------------

    pub(crate) fn bump_msg_gen(&self, id: i64) -> u64 {
        let mut m = self.mem.borrow_mut();
        m.msg_gen_seq = m.msg_gen_seq.wrapping_add(1).max(1);
        let g = m.msg_gen_seq;
        m.msg_gen.insert(id, g);
        // Keep map bounded on very long-lived DO instances.
        if m.msg_gen.len() > 10_000 {
            let cutoff = g.saturating_sub(5_000);
            m.msg_gen.retain(|_, v| *v > cutoff);
        }
        g
    }

    pub(crate) fn current_msg_gen(&self, id: i64) -> u64 {
        self.mem.borrow().msg_gen.get(&id).copied().unwrap_or(0)
    }

    pub(crate) fn mark_uid_removed(&self, folder_id: i64, uid: u32) {
        let mut m = self.mem.borrow_mut();
        *m.inflight_removed_uids.entry((folder_id, uid)).or_default() += 1;
    }

    pub(crate) fn unmark_uid_removed(&self, folder_id: i64, uid: u32) {
        let mut m = self.mem.borrow_mut();
        if let Some(count) = m.inflight_removed_uids.get_mut(&(folder_id, uid)) {
            if *count <= 1 {
                m.inflight_removed_uids.remove(&(folder_id, uid));
            } else {
                *count -= 1;
            }
        }
    }

    pub(crate) fn is_uid_removed(&self, folder_id: i64, uid: u32) -> bool {
        self.mem.borrow().inflight_removed_uids.contains_key(&(folder_id, uid))
    }

    pub(crate) fn has_inflight_actions(&self, account_id: &str) -> bool {
        let m = self.mem.borrow();
        m.action_running.contains(account_id)
            || m.action_queues.get(account_id).is_some_and(|q| !q.is_empty())
    }

    /// Push a remote action plan onto the account's FIFO queue. Returns `true`
    /// if the caller should spawn the account's drain worker.
    pub(crate) fn enqueue_action_plan(&self, plan: actions::Plan) -> bool {
        let mut m = self.mem.borrow_mut();
        let account_id = plan.account.id.clone();
        m.action_queues.entry(account_id.clone()).or_default().push_back(plan);
        m.action_running.insert(account_id)
    }

    /// Pop the next queued plan for `account_id`, or mark the worker idle if empty.
    pub(crate) fn pop_action_plan(&self, account_id: &str) -> Option<actions::Plan> {
        let mut m = self.mem.borrow_mut();
        let next = m.action_queues.get_mut(account_id).and_then(|q| q.pop_front());
        if next.is_none() {
            m.action_queues.remove(account_id);
            m.action_running.remove(account_id);
        }
        next
    }

    // -- events ---------------------------------------------------------------

    pub fn broadcast(&self, event: &ServerEvent) {
        if let Ok(text) = serde_json::to_string(event) {
            self.host.broadcast(&text);
        }
    }

    pub fn broadcast_changed(&self) {
        if let Ok(cursor) = self.store.current_seq() {
            self.broadcast(&ServerEvent::Changed { cursor });
        }
    }

    pub fn has_foreground_client(&self) -> bool {
        self.host.has_foreground_client()
    }

    // -- scheduling -------------------------------------------------------------

    pub fn cadence_ms(&self) -> i64 {
        let p = &self.env.cfg.sync;
        let background = self.plan().1.background_sync_secs.max(30) as i64 * 1000;
        if self.has_foreground_client() {
            p.foreground_ms.min(background)
        } else if self.store.has_push_subs().unwrap_or(false) {
            background
        } else {
            // Nobody to notify: never faster than the platform's idle cadence.
            background.max(p.idle_cadence_ms)
        }
    }

    /// When the next alarm should fire, or `None` when there is nothing to do.
    fn next_alarm_at(&self) -> Option<i64> {
        let now = now_ms();
        let accounts = self.store.account_rows().unwrap_or_default();
        let mut next: Option<i64> = None;
        let mut consider = |t: i64| next = Some(next.map_or(t, |n: i64| n.min(t)));
        if !accounts.is_empty() {
            consider(now + self.cadence_ms());
            for a in &accounts {
                let st = self.store.sync_state(&a.id).unwrap_or_default();
                if st.retry_at > now {
                    consider(st.retry_at);
                }
            }
        }
        if let Ok(Some(t)) = self.store.next_scheduled_at() {
            consider(t.max(now + 1_000));
        }
        if let Ok(Some(t)) = self.store.next_recategorization_at() {
            consider(t.max(now + 1_000));
        }
        if let Ok(Some(t)) = self.store.next_snooze_at() {
            consider(t.max(now + 1_000));
        }
        next
    }

    pub async fn reschedule(&self) {
        match self.next_alarm_at() {
            Some(at) => self.host.set_alarm(at).await,
            None => self.host.delete_alarm().await,
        }
    }

    /// Ensure an alarm fires within `within_ms` (never pushes one later).
    pub async fn ensure_alarm_within(&self, within_ms: i64) {
        let target = now_ms() + within_ms.max(0);
        let current = self.host.get_alarm().await;
        if current.map(|c| c > target).unwrap_or(true) {
            self.host.set_alarm(target).await;
        }
    }

    /// Run `fut` in the background (after the response is sent).
    pub fn spawn<F: std::future::Future<Output = ()> + 'static>(&self, fut: F) {
        self.host.spawn(Box::pin(fut));
    }
}

/// A tenant actor instance (one per user).
pub struct Tenant {
    pub ctx: Rc<TenantCtx>,
}

impl Tenant {
    pub fn new(env: Env, sql: Rc<dyn TenantSql>, host: Rc<dyn TenantHost>) -> Self {
        let store = Store::new(sql);
        if let Err(e) = schema::migrate(&store) {
            log::error!("tenant schema migration failed: {e}");
        }
        Self {
            ctx: Rc::new(TenantCtx {
                env,
                store,
                host,
                mem: RefCell::new(Mem::default()),
                tagging: Default::default(),
                categorizing: Default::default(),
            }),
        }
    }

    /// Handle a request for `user_id` (API route or `/internal/*`).
    pub async fn fetch(&self, user_id: &str, req: Request) -> Response {
        if user_id.is_empty() {
            return http::error_response(&ApiErr::forbidden("Missing tenant identity"));
        }
        if let Err(e) = self.ctx.bind_tenant(user_id) {
            return http::error_response(&e);
        }
        if req.path == "/api/me/usage" || (req.method == ::http::Method::POST && req.path.starts_with("/api/accounts")) {
            if let Some((_, _, at)) = &mut self.ctx.mem.borrow_mut().plan { *at = 0; }
        }
        self.ctx.refresh_plan().await;
        match api::handle(self.ctx.clone(), req).await {
            Ok(r) => r,
            Err(e) => {
                if e.status >= 500 {
                    log::error!("tenant api error: {e}");
                }
                http::error_response(&e)
            }
        }
    }

    /// Native start-up: make sure an alarm is pending and IDLE watchers run.
    pub async fn start(&self) {
        let ctx = &self.ctx;
        if ctx.tenant_id().is_none() {
            return;
        }
        ctx.refresh_plan().await;
        if ctx.host.get_alarm().await.is_none() {
            ctx.ensure_alarm_within(5_000).await;
        }
        crate::sync::idle::ensure(ctx);
    }

    /// Alarm: scheduled sends, a sync pass, housekeeping, reschedule.
    pub async fn alarm(&self) {
        let ctx = self.ctx.clone();
        if ctx.tenant_id().is_none() {
            return;
        }
        ctx.refresh_plan().await;
        if ctx.store.next_recategorization_at().ok().flatten().is_some_and(|at| at <= now_ms()) {
            categorization::run_requested(&ctx).await;
        }
        let deadline = now_ms() + ctx.env.cfg.sync.pass_budget_ms;
        if let Err(error) = snooze::wake_due(&ctx).await {
            log::warn!("Could not release snoozed messages: {error}");
        }
        send::run_scheduled(&ctx, deadline).await;
        crate::sync::run_pass(ctx.clone(), crate::sync::SyncRequest::alarm(&ctx, deadline)).await;
        if ctx.store.meta_i64("last_prune_at").unwrap_or(0) < now_ms() - 24 * 3600 * 1000 {
            let _ = ctx.store.prune();
            let _ = ctx.store.meta_set("last_prune_at", &now_ms().to_string());
        }
        // Prefetched bodies count against the plan's cache cap too.
        let _ = ctx.store.evict_bodies(ctx.cache_cap());
        crate::sync::idle::ensure(&ctx);
        ctx.reschedule().await;
    }

    /// A message from an event socket. `Ping` and the per-socket
    /// foreground flag are handled by the adapter before calling this.
    pub async fn client_event(&self, event: ClientEvent) {
        let ctx = self.ctx.clone();
        match event {
            ClientEvent::Foreground => on_foreground(&ctx).await,
            ClientEvent::SyncNow { account_id } => {
                let req = crate::sync::SyncRequest::manual(&ctx, account_id.map(|a| vec![a]));
                let c = ctx.clone();
                ctx.spawn(async move { crate::sync::run_pass(c, req).await });
            }
            ClientEvent::Background | ClientEvent::Ping => {}
        }
    }

    /// First frame for a new event socket.
    pub fn hello(&self) -> String {
        let cursor = self.ctx.store.current_seq().unwrap_or(0);
        serde_json::to_string(&ServerEvent::Changed { cursor }).unwrap_or_default()
    }
}

/// A client came to the foreground: tighten the cadence and catch up if the
/// last sync is older than the foreground cadence.
pub async fn on_foreground(ctx: &Rc<TenantCtx>) {
    let fg = ctx.env.cfg.sync.foreground_ms;
    let stale = ctx
        .store
        .account_rows()
        .unwrap_or_default()
        .iter()
        .any(|a| a.last_sync_at.unwrap_or(0) < now_ms() - fg);
    if stale {
        let c = ctx.clone();
        let req = crate::sync::SyncRequest::manual(ctx, None);
        ctx.spawn(async move { crate::sync::run_pass(c, req).await });
    }
    if !ctx.store.account_rows().unwrap_or_default().is_empty() {
        ctx.ensure_alarm_within(fg).await;
    }
}
