//! Offline-first data layer: IndexedDB cache, delta sync, optimistic actions
//! with an outbox, live events.
use crate::api::{self, ApiErr};
use crate::js;
use crate::router::{self, Mailbox, Route};
use crate::state::*;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use wasm_bindgen::prelude::*;
use wireshock_types::*;

const BODY_CACHE_MAX: u32 = 400;
/// Default number of emails loaded per infinite-scroll page (and initial bootstrap).
pub const PAGE_SIZE: usize = 25;
const NON_DESTRUCTIVE_DEBOUNCE_MS: f64 = 450.0;
const NON_DESTRUCTIVE_MAX_WAIT_MS: f64 = 2000.0;
const DESTRUCTIVE_DEBOUNCE_MS: f64 = 3000.0;
const DESTRUCTIVE_TOAST_TTL_MS: u32 = 3300;
const MAX_BATCH_IDS: usize = 500;
const MAX_BATCH_OPS: usize = 50;

#[derive(Clone, Debug)]
struct BufferedAction {
    batch_id: u32,
    action: MessageAction,
    ids: Vec<MessageId>,
    snapshots: HashMap<MessageId, MessageSummary>,
    conversations: HashSet<(AccountId, String)>,
    destructive: bool,
    toast_id: Option<u32>,
    first_at: f64,
    flush_at: f64,
}

thread_local! {
    static PULLING: Cell<bool> = const { Cell::new(false) };
    static PULL_AGAIN: Cell<bool> = const { Cell::new(false) };
    static DRAINING: Cell<bool> = const { Cell::new(false) };
    static DRAIN_AGAIN: Cell<bool> = const { Cell::new(false) };
    static SENDING_ACCOUNT: RefCell<Option<AccountId>> = const { RefCell::new(None) };
    static ACTION_BUFFER: RefCell<Vec<BufferedAction>> = const { RefCell::new(Vec::new()) };
    static NEXT_BATCH_ID: Cell<u32> = const { Cell::new(1) };
    static FLUSH_GEN: Cell<u32> = const { Cell::new(0) };
    static IDB_DIRTY_PUT: RefCell<HashSet<MessageId>> = RefCell::new(HashSet::new());
    static IDB_DIRTY_DEL: RefCell<HashSet<MessageId>> = RefCell::new(HashSet::new());
    static IDB_FLUSH_SCHEDULED: Cell<bool> = const { Cell::new(false) };
    static DIRECT_MUTATIONS: RefCell<HashSet<MessageId>> = RefCell::new(HashSet::new());
    static ACTION_EPOCH: Cell<u64> = const { Cell::new(0) };
    /// Message ID -> epoch when last locally mutated or outbox-acknowledged.
    static MUTATED_AT: RefCell<HashMap<MessageId, u64>> = RefCell::new(HashMap::new());
    /// Message ID -> ack_epoch after outbox POST succeeded, cleared only once a
    /// `pull()` that started at `>= ack_epoch` completes (`!ch.more`).
    static AWAITING_PULL: RefCell<HashMap<MessageId, u64>> = RefCell::new(HashMap::new());
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct OutboxItem {
    pub id: String,
    pub kind: String,
    pub path: String,
    pub body: String,
    pub created_at: f64,
    #[serde(default)]
    pub ids: Vec<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_draft_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    send_receipt: Option<SendResponse>,
}

#[derive(Clone)]
pub struct Outgoing {
    pub request: Arc<SendRequest>,
    pub local_draft_id: Option<String>,
    pub date: i64,
    receipt: Option<SendResponse>,
    queued: bool,
}

impl Outgoing {
    pub fn new(request: SendRequest, local_draft_id: Option<String>, date: i64) -> Self {
        Self { request: Arc::new(request), local_draft_id, date, receipt: None, queued: false }
    }

    pub fn label(&self, online: bool) -> &'static str {
        match &self.receipt {
            Some(receipt) if receipt.queued => "Scheduled",
            Some(_) => "Sent",
            None if self.queued || !online => "Queued",
            None => "Sending…",
        }
    }

    pub fn anchor(&self) -> Option<MessageId> {
        self.request.reply_to_id.or(self.request.forward_of_id).or(self.request.draft_message_id)
    }

    fn from_outbox(item: &OutboxItem) -> Option<Self> {
        let mut send = Self::new(
            serde_json::from_str(&item.body).ok()?,
            item.local_draft_id.clone(),
            item.created_at as i64,
        );
        send.receipt = item.send_receipt.clone();
        Some(send)
    }
}

pub fn hidden_drafts(app: App) -> HashSet<MessageId> {
    let mut ids = app.hidden_sent_drafts.get();
    app.outgoing.with(|items| ids.extend(items.iter().filter_map(|s| s.request.draft_message_id)));
    ids
}

pub fn draft_is_sending(app: App, id: &str) -> bool {
    app.outgoing.with(|items| items.iter().any(|s| s.local_draft_id.as_deref() == Some(id)))
}

pub fn replace_outgoing(app: App, send: Outgoing) {
    app.outgoing.update(|items| {
        if let Some(current) = items.iter_mut().find(|s| s.request.client_op_id == send.request.client_op_id) {
            *current = send;
        } else {
            items.push(send);
        }
    });
}

pub fn remove_outgoing(app: App, op: &str) {
    app.outgoing.update(|items| items.retain(|s| s.request.client_op_id != op));
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LocalDraft {
    pub id: String,
    pub account_id: Option<AccountId>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub html: String,
    pub reply_to_id: Option<MessageId>,
    pub forward_of_id: Option<MessageId>,
    #[serde(default)]
    pub draft_message_id: Option<MessageId>,
    #[serde(default)]
    pub attachments: Vec<OutgoingAttachment>,
    #[serde(default)]
    pub track_open: Option<bool>,
    pub updated_at: f64,
}

// ---------------------------------------------------------------------------
// IDB helpers
// ---------------------------------------------------------------------------

async fn idb_all<T: for<'a> Deserialize<'a>>(store: &str) -> Vec<T> {
    match js::idb_get_all(store).await {
        Ok(v) => v.as_string().and_then(|s| serde_json::from_str::<Vec<T>>(&s).ok()).unwrap_or_default(),
        Err(_) => vec![],
    }
}

async fn idb_put<T: Serialize>(store: &str, items: &[T]) {
    if items.is_empty() {
        return;
    }
    if let Ok(s) = serde_json::to_string(items) {
        let _ = js::idb_put_many(store, &s).await;
    }
}

async fn idb_del<K: Serialize>(store: &str, keys: &[K]) {
    if keys.is_empty() {
        return;
    }
    if let Ok(s) = serde_json::to_string(keys) {
        let _ = js::idb_delete_many(store, &s).await;
    }
}

pub async fn meta_get<T: for<'a> Deserialize<'a>>(key: &str) -> Option<T> {
    js::idb_meta_get(key).await.ok()?.as_string().and_then(|s| serde_json::from_str(&s).ok())
}

pub async fn meta_set<T: Serialize>(key: &str, v: &T) {
    if let Ok(s) = serde_json::to_string(v) {
        let _ = js::idb_meta_set(key, &s).await;
    }
}

pub async fn drafts_all() -> Vec<LocalDraft> {
    let mut d: Vec<LocalDraft> = idb_all("drafts").await;
    d.sort_by(|a, b| b.updated_at.partial_cmp(&a.updated_at).unwrap_or(std::cmp::Ordering::Equal));
    d
}
pub async fn draft_get(id: &str) -> Option<LocalDraft> {
    let key = serde_json::to_string(id).ok()?;
    let value = js::idb_get("drafts", &key).await.ok()?.as_string()?;
    serde_json::from_str(&value).ok()
}

impl From<LocalDraft> for ComposeInit {
    fn from(draft: LocalDraft) -> Self {
        let mut init = Self::blank();
        init.account_id = draft.account_id;
        init.to = draft.to;
        init.cc = draft.cc;
        init.bcc = draft.bcc;
        init.subject = draft.subject;
        init.html = draft.html;
        init.reply_to_id = draft.reply_to_id;
        init.forward_of_id = draft.forward_of_id;
        init.draft_id = Some(draft.id);
        init.draft_message_id = draft.draft_message_id;
        init.attachments = draft.attachments;
        init.track_open = draft.track_open;
        init
    }
}

pub async fn draft_put(d: &LocalDraft) {
    idb_put("drafts", std::slice::from_ref(d)).await;
}
pub async fn draft_delete(id: &str) {
    idb_del("drafts", &[id.to_string()]).await;
}

pub async fn refresh_local_drafts_count(app: App) {
    let list = drafts_all().await;
    let unsynced = app.messages.with_untracked(|m| {
        list.iter()
            .filter(|d| !draft_is_sending(app, &d.id) && d.draft_message_id.is_none_or(|id| !m.contains_key(&id)))
            .count()
    });
    app.local_drafts_count.set(unsynced);
}

pub async fn save_server_draft(app: App, req: SaveDraftRequest, local_id: &str) -> Result<MessageSummary, String> {
    let replace = req.replace_message_id;
    let resp: SaveDraftResponse = api::post("/api/drafts", &req).await.map_err(|e| e.message())?;
    let summary = resp.message.clone();
    app.outgoing.update(|items| {
        for send in items.iter_mut().filter(|s| s.local_draft_id.as_deref() == Some(local_id)) {
            Arc::make_mut(&mut send.request).draft_message_id = Some(summary.id);
        }
    });
    app.messages.update(|map| {
        if let Some(old_id) = replace {
            if old_id != summary.id {
                map.remove(&old_id);
            }
        }
        map.insert(summary.id, summary.clone());
    });
    if let Some(old_id) = replace {
        if old_id != summary.id {
            app.bodies.update(|b| { b.remove(&old_id); });
            idb_del("messages", &[old_id]).await;
        }
    }
    idb_put("messages", std::slice::from_ref(&summary)).await;
    if replace.is_some() {
        // Apply tombstones for any other cached folder copies of the old draft.
        leptos::task::spawn_local(pull(app));
    }
    Ok(summary)
}

// Direct mailbox edits protect their optimistic fields from older sync responses.
fn begin_direct_mutation(app: App, ids: &[MessageId]) -> Result<(), String> {
    let acquired = DIRECT_MUTATIONS.with(|active| {
        let mut active = active.borrow_mut();
        if ids.iter().any(|id| active.contains(id)) {
            return false;
        }
        active.extend(ids);
        true
    });
    if !acquired {
        return Err("Another change is being saved. Try again in a moment.".into());
    }
    let epoch = bump_epoch();
    record_mutated(ids, epoch);
    add_pending(app, ids);
    Ok(())
}

fn end_direct_mutation(app: App, ids: &[MessageId]) {
    let epoch = bump_epoch();
    mark_awaiting_pull(ids, epoch);
    DIRECT_MUTATIONS.with(|active| active.borrow_mut().retain(|id| !ids.contains(id)));
    release_pending(app, ids);
    mark_idb_dirty(app, ids);
    spawn_local(pull(app));
}

fn mailbox_edit_error(err: ApiErr) -> String {
    if err.is_offline() { "Connect to the internet and try again.".into() } else { err.message() }
}

pub async fn assign_tag(app: App, ids: Vec<MessageId>, tag_id: u32, apply: bool) -> Result<(), String> {
    let (previous, targets) = app.messages.with_untracked(|messages| {
        let key = |m: &MessageSummary| m.message_id_header.as_ref().map(|h| (m.account_id.clone(), h.clone(), m.date));
        let mut targets = HashMap::new();
        for id in &ids {
            if let Some(message) = messages.get(id) {
                if let Some(key) = key(message) {
                    targets.entry(key).or_insert(*id);
                }
            }
        }
        let mut sources: HashMap<_, _> = ids.iter().map(|id| (*id, *id)).collect();
        let mut previous = HashMap::new();
        for message in messages.values() {
            if let Some(source) = key(message).and_then(|key| targets.get(&key)) {
                sources.insert(message.id, *source);
            }
            if sources.contains_key(&message.id) {
                previous.insert(message.id, message.tag_ids.contains(&tag_id));
            }
        }
        (previous, sources)
    });
    let protected: Vec<_> = targets.keys().copied().collect();
    begin_direct_mutation(app, &protected)?;
    let apply_tag = |message: &mut MessageSummary, apply| {
        if apply {
            if !message.tag_ids.contains(&tag_id) {
                message.tag_ids.push(tag_id);
            }
        } else {
            message.tag_ids.retain(|tag| *tag != tag_id);
        }
    };
    app.messages.update(|messages| {
        for id in &protected {
            if let Some(message) = messages.get_mut(id) {
                apply_tag(message, apply);
            }
        }
    });
    let mut confirmed = HashMap::new();
    let mut error = None;
    for ids in ids.chunks(500) {
        let request = TagAssignment { ids: ids.to_vec(), tag_id, apply };
        match api::post::<_, Vec<MessageSummary>>("/api/messages/tags", &request).await {
            Ok(rows) => confirmed.extend(rows.into_iter().map(|m| (m.id, m))),
            Err(err) => {
                error = Some(mailbox_edit_error(err));
                break;
            }
        }
    }
    app.messages.update(|messages| {
        for (id, source) in targets {
            if let Some(message) = messages.get_mut(&id) {
                if let Some(saved) = confirmed.get(&id).or_else(|| confirmed.get(&source)) {
                    message.tag_ids = saved.tag_ids.clone();
                } else if let Some(was_applied) = previous.get(&id) {
                    apply_tag(message, *was_applied);
                }
            }
        }
    });
    end_direct_mutation(app, &protected);
    error.map_or(Ok(()), Err)
}

pub async fn snooze(app: App, request: SnoozeRequest) -> Result<(), String> {
    let ids = &request.ids;
    begin_direct_mutation(app, ids)?;
    let previous = app.messages.with_untracked(|messages| {
        ids.iter().filter_map(|id| messages.get(id).map(|m| (*id, (m.snoozed_until, m.resurfaced_at))))
            .collect::<HashMap<_, _>>()
    });
    let now = js::now() as i64;
    update_snooze(app, ids, |i, m| {
        if request.until.is_none() && m.snoozed_until.is_some() {
            m.resurfaced_at = Some(now.saturating_sub(i as i64).max(m.date));
        }
        m.snoozed_until = request.until;
    });
    let result = api::post::<_, OkResponse>("/api/messages/snooze", &request).await;
    if result.is_err() {
        update_snooze(app, ids, |_, m| {
            if let Some((until, resurfaced)) = previous.get(&m.id) {
                m.snoozed_until = *until;
                m.resurfaced_at = *resurfaced;
            }
        });
    }
    end_direct_mutation(app, ids);
    result.map(|_| ()).map_err(mailbox_edit_error)
}

fn update_snooze(app: App, ids: &[MessageId], mutate: impl Fn(usize, &mut MessageSummary)) {
    let touched = app.messages.with_untracked(|messages| {
        ids.iter().filter_map(|id| messages.get(id).map(|m| (m.account_id.clone(), m.thread_id.clone())))
            .collect::<HashSet<_>>()
    });
    let before_threads = snapshot_thread_buckets(app, &touched);
    let mut unread_delta = HashMap::<FolderId, i64>::new();
    batch(|| {
        app.messages.update(|messages| {
            for (i, id) in ids.iter().enumerate() {
                if let Some(m) = messages.get_mut(id) {
                    let was_snoozed = m.snoozed_until.is_some();
                    mutate(i, m);
                    if !m.flags.seen {
                        *unread_delta.entry(m.folder_id).or_default() +=
                            i64::from(m.snoozed_until.is_some()) - i64::from(was_snoozed);
                    }
                }
            }
        });
        app.inbox_counts.update(|counts| {
            for (folder, delta) in unread_delta {
                let count = counts.snoozed_unread.entry(folder).or_default();
                *count = (i64::from(*count) + delta).max(0) as u32;
            }
        });
        apply_count_deltas(app, &[], &HashMap::new(), &touched, &before_threads);
    });
}

pub async fn recategorize_inbox(app: App) -> Result<RecategorizeResponse, String> {
    let r: RecategorizeResponse = api::post("/api/messages/recategorize", &serde_json::json!({}))
        .await
        .map_err(|e| e.message())?;
    if r.updated > 0 {
        pull(app).await;
    }
    Ok(r)
}

pub fn recategorize_notice(result: RecategorizeResponse) -> String {
    match (result.queued, result.updated) {
        (0, 0) => "Smart Inbox is up to date".into(),
        (0, 1) => "Re-categorized 1 message".into(),
        (0, updated) => format!("Re-categorized {updated} messages"),
        (1, _) => "Queued 1 message for automatic sorting".into(),
        (queued, _) => format!("Queued {queued} messages for automatic sorting"),
    }
}

pub async fn detect_signature(account_id: &str) -> Result<DetectedSignature, String> {
    api::post::<_, DetectedSignature>(
        &format!("/api/accounts/{}/detect-signature", api::enc(account_id)),
        &serde_json::json!({}),
    )
    .await
    .map_err(|e| e.message())
}

pub async fn sync_signature(
    app: App,
    account_id: &str,
    req: SyncSignatureRequest,
) -> Result<SyncSignatureResponse, String> {
    let resp = api::post::<_, SyncSignatureResponse>(
        &format!("/api/accounts/{}/sync-signature", api::enc(account_id)),
        &req,
    )
    .await
    .map_err(|e| e.message())?;
    let acc = resp.account.clone();
    app.accounts.update(|l| {
        if let Some(x) = l.iter_mut().find(|x| x.id == acc.id) {
            *x = acc.clone();
        }
        l.sort_by_key(|a| a.sort_order);
    });
    idb_put("accounts", std::slice::from_ref(&acc)).await;
    Ok(resp)
}

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------

pub fn boot(app: App) {
    // History traversal and direct hash edits both restore the URL state.
    app.apply_location(router::current());
    let _ = window_event_listener(leptos::ev::hashchange, move |_| app.apply_location(router::current()));
    let _ = window_event_listener(leptos::ev::click, move |event| {
        if event.default_prevented() || event.button() != 0 || event.meta_key() || event.ctrl_key()
            || event.shift_key() || event.alt_key() {
            return;
        }
        let link = event.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .and_then(|element| element.closest("a[href^='#/']").ok().flatten());
        let Some(link) = link else { return };
        if !link.has_attribute("download") && link.get_attribute("target").is_none_or(|target| target == "_self") {
            if let Some(hash) = link.get_attribute("href") {
                event.prevent_default();
                if link.has_attribute("data-history-back") {
                    router::close_to_route(router::parse(&hash));
                } else {
                    router::navigate_link(&hash);
                }
            }
        }
    });

    // Connectivity.
    app.online.set(js::online_now());
    let _ = window_event_listener(leptos::ev::online, move |_| {
        app.online.set(true);
        if app.phase.get_untracked() == Phase::Ready {
            spawn_local(async move {
                drain_outbox(app).await;
                pull(app).await;
            });
        }
    });
    let _ = window_event_listener(leptos::ev::offline, move |_| app.online.set(false));

    // Share target → compose.
    if let Some(s) = js::share_params() {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
            let mut c = ComposeInit::blank();
            c.subject = v["title"].as_str().unwrap_or_default().to_string();
            c.html = html_escape(v["text"].as_str().unwrap_or_default()).replace('\n', "<br>");
            app.open_compose(c);
        }
    }

    // Service worker: updates + messages.
    let on_update = Closure::<dyn FnMut()>::new(move || app.update_ready.set(true));
    let on_msg = Closure::<dyn FnMut(String)>::new(move |s: String| on_sw_message(app, &s));
    js::sw_register(&on_update, &on_msg);
    on_update.forget();
    on_msg.forget();

    if js::is_android_wrapper() {
        Effect::new(move |_| {
            if app.update_ready.get()
                && app.phase.get() == Phase::Ready
                && matches!(app.route.get(), Route::Mail { .. })
                && !app.accounts.with(|accounts| accounts.is_empty())
                && app.location.with(|location| location.compose_id().is_none())
                && app.overlay.get() == Overlay::None
                && app.outbox_count.get() == 0
                && app.online.get()
            {
                js::sw_apply_update();
            }
        });
    }
    spawn_local(start(app));
}

fn on_sw_message(app: App, s: &str) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(s) else { return };
    match v["type"].as_str() {
        Some("NAVIGATE") => {
            if let Some(url) = v["url"].as_str() {
                let hash = url.split_once('#').map(|(_, h)| format!("#{h}")).unwrap_or_else(|| "#/".into());
                router::navigate_link(&hash);
            }
        }
        Some("DRAIN_OUTBOX") => spawn_local(drain_outbox(app)),
        Some("PUSH_TEST_RECEIVED") => app.toast_ok("This browser received the test notification."),
        Some("ANDROID_RESUME") if app.phase.get_untracked() == Phase::Ready => {
            spawn_local(pull(app));
        }
        Some("PUSH") => {
            if let Ok(p) = serde_json::from_value::<PushPayload>(v["payload"].clone()) {
                if !p.account_id.is_empty() {
                    // The event socket shows the new-mail toast.
                    spawn_local(pull(app));
                    return;
                }
                let url = p.url.clone();
                app.toast_action(format!("{} — {}", p.title, p.body), "Open", 6000, move || {
                    if let Some((_, h)) = url.split_once('#') {
                        router::navigate_link(h);
                    }
                });
                spawn_local(pull(app));
            }
        }
        _ => {}
    }
}

async fn start(app: App) {
    let mut demo = js::demo_requested();
    loop {
        js::set_demo(demo);
        app.demo.set(demo);
        js::idb_use(if demo { "wireshock-demo" } else { "wireshock" });
        load_server_info(app).await;
        match api::get::<SessionInfo>("/api/auth/session").await {
            Ok(s) => {
                app.methods.set(s.methods.clone());
                match s.user {
                    Some(u) => {
                        use_session(app, u).await;
                    }
                    None => {
                        js::set_account_owner(None);
                        app.phase.set(Phase::SignedOut);
                    }
                }
                return;
            }
            Err(e) => {
                if !demo && e.is_offline() {
                    if let Some(owner) = js::cached_account_owner() {
                        js::idb_use(&format!("wireshock-user-{owner}"));
                        if let Some(user) = meta_get::<User>("user").await.filter(|user| user.id == owner) {
                            js::set_account_owner(Some(owner));
                            load_cache(app).await;
                            app.user.set(Some(user));
                        }
                    }
                }
                let probe_failed = matches!(e, ApiErr::Decode(_) | ApiErr::Http { status: 404, .. } | ApiErr::Http { status: 405, .. })
                    || (e.is_offline() && app.user.get_untracked().is_none());
                if !demo && js::is_local_host() && probe_failed {
                    // Local dev without a backend: fall back to the demo backend.
                    demo = true;
                    continue;
                }
                if app.user.get_untracked().is_some() {
                    // Offline (or server hiccup) with a cached session: run from cache.
                    app.phase.set(Phase::Ready);
                    wire_live(app);
                } else {
                    app.phase.set(Phase::SignedOut);
                }
                return;
            }
        }
    }
}

/// `GET /api/info`: instance name + signup policy (cached for offline starts).
async fn load_server_info(app: App) {
    match api::get::<ServerInfo>("/api/info").await {
        Ok(i) => {
            meta_set("server_info", &i).await;
            app.server_info.set(Some(i));
        }
        Err(_) => app.server_info.set(meta_get::<ServerInfo>("server_info").await),
    }
}

/// Plan + usage meters (`GET /api/me/usage`); absent on older servers.
pub async fn refresh_usage(app: App) {
    if let Ok(u) = api::get::<Usage>("/api/me/usage").await {
        app.usage.set(Some(u));
    }
}

async fn load_cache(app: App) {
    if let Some(s) = meta_get::<Settings>("settings").await {
        app.settings.set(s);
    }
    if let Some(ic) = meta_get::<InboxCounts>("inbox_counts").await {
        app.inbox_counts.set(ic);
    }
    let cursor = meta_get::<i64>("cursor").await.unwrap_or(0);
    app.cursor.set_value(cursor);
    let mut accounts: Vec<Account> = idb_all("accounts").await;
    accounts.sort_by_key(|a| a.sort_order);
    let folders: Vec<Folder> = idb_all("folders").await;
    let messages: Vec<MessageSummary> = idb_all("messages").await;
    let outbox: Vec<OutboxItem> = idb_all("outbox").await;
    app.accounts.set(accounts);
    app.folders.set(folders.into_iter().map(|f| (f.id, f)).collect());
    app.messages.set(messages.into_iter().map(|m| (m.id, m)).collect());
    app.outgoing.set(outbox.iter().filter(|it| it.kind == "send").filter_map(Outgoing::from_outbox).collect());
    reconcile_outgoing(app);
    set_pending(app, &outbox);
    spawn_local(refresh_local_drafts_count(app));
}

pub async fn use_session(app: App, user: User) {
    if !app.demo.get_untracked() {
        js::idb_use(&format!("wireshock-user-{}", user.id));
    }
    js::set_account_owner(Some(user.id.clone()));
    load_cache(app).await;
    meta_set("user", &user).await;
    app.user.set(Some(user));
    app.phase.set(Phase::Ready);
    after_sign_in(app).await;
}

pub async fn after_sign_in(app: App) {
    if matches!(app.route.get_untracked(), Route::Signup(_) | Route::Login(_) | Route::SignInCode) {
        router::replace(&Route::default());
    }
    spawn_local(refresh_usage(app));
    if !app.demo.get_untracked() && js::push_supported() && js::notif_permission() == "granted" {
        spawn_local(async { let _ = crate::ui::onboarding::register_push().await; });
    }
    if let Ok(s) = api::get::<Settings>("/api/settings").await {
        meta_set("settings", &s).await;
        app.settings.set(s);
    }
    wire_live(app);
    drain_outbox(app).await;
    pull(app).await;
    // A pull may already have been running (socket open); wait for it.
    let mut n = 0;
    while PULLING.with(|p| p.get()) && n < 100 {
        sleep(100).await;
        n += 1;
    }
    if app.accounts.with_untracked(|a| a.is_empty())
        && matches!(app.route.get_untracked(), Route::Mail { .. }) {
            router::replace(&Route::AddAccount);
        }
}

thread_local! {
    static LIVE: Cell<bool> = const { Cell::new(false) };
}

fn wire_live(app: App) {
    if LIVE.with(|l| l.replace(true)) {
        return;
    }
    let on_msg = Closure::<dyn FnMut(String)>::new(move |s: String| {
        if let Ok(ev) = serde_json::from_str::<ServerEvent>(&s) {
            on_event(app, ev);
        }
    });
    let on_state = Closure::<dyn FnMut(String)>::new(move |s: String| {
        if s == "open" {
            send_visibility();
            spawn_local(pull(app));
        }
    });
    js::events_connect(&on_msg, &on_state);
    on_msg.forget();
    on_state.forget();

    let _ = window_event_listener(leptos::ev::visibilitychange, move |_| {
        send_visibility();
        if is_visible() {
            spawn_local(async move {
                drain_outbox(app).await;
                pull(app).await;
            });
        } else {
            // Persist and dispatch any debounced optimistic batches before backgrounding.
            flush_all(app, false);
        }
    });
    let _ = window_event_listener(leptos::ev::pagehide, move |_| {
        flush_all(app, true);
    });

    // Badge = total unread in inboxes.
    Effect::new(move |_| {
        let n: u32 = app.folders.with(|f| f.values().filter(|f| f.role == FolderRole::Inbox).map(|f| app.visible_unread(f)).sum());
        js::set_badge(n);
    });

    // Periodic safety-net poll (the socket nudges us normally).
    set_interval(
        move || {
            if is_visible() {
                spawn_local(pull(app));
            }
        },
        Duration::from_secs(120),
    );
}

fn is_visible() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .map(|d| d.visibility_state() == web_sys::VisibilityState::Visible)
        .unwrap_or(true)
}

fn send_visibility() {
    let ev = if is_visible() { ClientEvent::Foreground } else { ClientEvent::Background };
    if let Ok(s) = serde_json::to_string(&ev) {
        js::events_send(&s);
    }
}

pub fn sync_now(app: App) {
    spawn_local(request_sync(app));
}

pub async fn request_sync(app: App) {
    if let Ok(s) = serde_json::to_string(&ClientEvent::SyncNow { account_id: None }) {
        js::events_send(&s);
    }
    let _ = api::raw("POST", "/api/sync", Some("{}".into())).await;
    pull(app).await;
}

fn on_event(app: App, ev: ServerEvent) {
    match ev {
        ServerEvent::Changed { cursor } => {
            if cursor > app.cursor.get_value() {
                spawn_local(pull(app));
            }
        }
        ServerEvent::NewMail { account_id, messages } => {
            app.messages.update(|map| {
                for m in &messages {
                    map.entry(m.id).or_insert_with(|| m.clone());
                }
            });
            if is_visible() {
                let mode = app.accounts.with_untracked(|accounts| {
                    accounts.iter().find(|a| a.id == account_id).map(|a| a.notify)
                });
                let eligible: Vec<_> = messages.iter().filter(|m| match mode {
                    Some(NotifyMode::All) => true,
                    Some(NotifyMode::People) => m.category == Category::People,
                    _ => false,
                }).collect();
                if let Some(m) = eligible.first() {
                    let id = m.id;
                    let text = if eligible.len() > 1 {
                        format!("{} new messages", eligible.len())
                    } else {
                        format!("{}: {}", display_name(&m.from), if m.subject.is_empty() { "(no subject)" } else { &m.subject })
                    };
                    app.toast_action(text, "Open", 6000, move || {
                        app.navigate(Route::Mail { mailbox: router::Mailbox::All, open: Some(id) });
                    });
                }
            }
            spawn_local(pull(app));
        }
        ServerEvent::SnoozeEnded { messages } => {
            if is_visible() {
                if let Some(first) = messages.first() {
                    let single = messages.len() == 1;
                    let id = single.then_some(first.id);
                    let text = if single {
                        let subject = if first.subject.trim().is_empty() { "(no subject)" } else { &first.subject };
                        format!("Snoozed email is back: {subject}")
                    } else {
                        format!("{} snoozed emails are back", messages.len())
                    };
                    app.toast_action(text, "Open", 6000, move || {
                        app.navigate(Route::Mail { mailbox: router::Mailbox::All, open: id });
                    });
                }
            }
            spawn_local(pull(app));
        }
        ServerEvent::AccountStatus { account_id, status } => {
            app.accounts.update(|a| {
                if let Some(acc) = a.iter_mut().find(|x| x.id == account_id) {
                    acc.status = status;
                }
            });
        }
    }
}

pub async fn wipe_local(app: App) {
    js::set_account_owner(None);
    ACTION_BUFFER.with(|b| b.borrow_mut().clear());
    FLUSH_GEN.with(|g| g.set(g.get().wrapping_add(1)));
    IDB_DIRTY_PUT.with(|s| s.borrow_mut().clear());
    IDB_DIRTY_DEL.with(|s| s.borrow_mut().clear());
    MUTATED_AT.with(|m| m.borrow_mut().clear());
    DIRECT_MUTATIONS.with(|m| m.borrow_mut().clear());
    AWAITING_PULL.with(|a| a.borrow_mut().clear());
    SENDING_ACCOUNT.with(|a| a.borrow_mut().take());
    let _ = js::idb_clear(r#"["accounts","folders","messages","bodies","meta","outbox","drafts"]"#).await;
    app.accounts.set(vec![]);
    app.folders.set(HashMap::new());
    app.messages.set(HashMap::new());
    app.bodies.set(HashMap::new());
    app.pending.set(HashMap::new());
    app.outgoing.set(Vec::new());
    app.sent_previews.set_value(HashMap::new());
    app.hidden_sent_drafts.set(HashSet::new());
    app.cursor.set_value(0);
    app.user.set(None);
    app.usage.set(None);
    app.inbox_counts.set(InboxCounts::default());
}

// ---------------------------------------------------------------------------
// Delta sync
// ---------------------------------------------------------------------------

pub async fn pull(app: App) {
    if PULLING.with(|p| p.replace(true)) {
        PULL_AGAIN.with(|p| p.set(true));
        return;
    }
    app.syncing.set(true);
    loop {
        PULL_AGAIN.with(|p| p.set(false));
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > 200 {
                break;
            }
            let req_epoch = action_epoch();
            let since = app.cursor.get_value();
            let path = if since == 0 {
                format!("/api/changes?since=0&bootstrap=1&limit={PAGE_SIZE}")
            } else {
                format!("/api/changes?since={since}&limit=500")
            };
            let ch = match api::get::<Changes>(&path).await {
                Ok(c) => c,
                Err(ApiErr::Unauthorized) => {
                    on_unauthorized(app).await;
                    break;
                }
                Err(e) => {
                    if e.is_offline() {
                        app.online.set(false);
                    }
                    break;
                }
            };
            app.online.set(js::online_now());
            if ch.reset {
                let _ = js::idb_clear(r#"["accounts","folders","messages"]"#).await;
                app.accounts.set(vec![]);
                app.folders.set(HashMap::new());
                app.messages.set(HashMap::new());
                app.older.set(HashMap::new());
                app.cursor.set_value(0);
                meta_set("cursor", &0i64).await;
                if since == 0 {
                    break;
                }
                continue;
            }
            if ch.messages.iter().any(|m| waiting_for_send_receipt(app, m)) {
                // Do not advance the cursor past a Sent copy that arrived before
                // its send response. The outbox schedules another pull at completion.
                break;
            }
            apply_changes(app, &ch, req_epoch).await;
            app.cursor.set_value(ch.cursor);
            meta_set("cursor", &ch.cursor).await;
            if !ch.more {
                clear_awaiting_pull_up_to(req_epoch);
                break;
            }
        }
        if !PULL_AGAIN.with(|p| p.get()) {
            break;
        }
    }
    PULLING.with(|p| p.set(false));
    app.syncing.set(false);
}

async fn apply_changes(app: App, ch: &Changes, req_epoch: u64) {
    let buffered = buffered_ids();
    let pending = app.pending.get_untracked();
    let awaiting_newer: HashSet<MessageId> = AWAITING_PULL.with(|a| {
        a.borrow()
            .iter()
            .filter(|&(_, &ack)| ack > req_epoch)
            .map(|(&id, _)| id)
            .collect()
    });
    let has_optimistic = !buffered.is_empty() || !pending.is_empty() || !awaiting_newer.is_empty();
    if !ch.accounts.is_empty() || !ch.deleted_accounts.is_empty() {
        app.accounts.update(|list| {
            for a in &ch.accounts {
                match list.iter_mut().find(|x| x.id == a.id) {
                    Some(x) => *x = a.clone(),
                    None => list.push(a.clone()),
                }
            }
            list.retain(|x| !ch.deleted_accounts.contains(&x.id));
            list.sort_by_key(|a| a.sort_order);
        });
    }
    if !ch.folders.is_empty() || !ch.deleted_folders.is_empty() {
        app.folders.update(|map| {
            for f in &ch.folders {
                let mut next = f.clone();
                if has_optimistic {
                    // Keep optimistic unread counts steady until buffered/outbox
                    // mutations finish syncing to the server.
                    if let Some(prev) = map.get(&f.id) {
                        next.unread = prev.unread;
                    }
                }
                map.insert(f.id, next);
            }
            for id in &ch.deleted_folders {
                map.remove(id);
            }
        });
    }
    let msgs: Vec<MessageSummary> = ch
        .messages
        .iter()
        .filter(|m| {
            !pending.contains_key(&m.id)
                && !buffered.contains(&m.id)
                && !awaiting_newer.contains(&m.id)
        })
        .cloned()
        .collect();
    let del_msgs: Vec<MessageId> = ch
        .deleted_messages
        .iter()
        .copied()
        .filter(|id| !buffered.contains(id) && !awaiting_newer.contains(id))
        .collect();
    if !msgs.is_empty() || !del_msgs.is_empty() || !ch.deleted_accounts.is_empty() {
        app.messages.update(|map| {
            for m in &msgs {
                map.insert(m.id, m.clone());
            }
            for id in &del_msgs {
                map.remove(id);
            }
            if !ch.deleted_accounts.is_empty() {
                map.retain(|_, m| !ch.deleted_accounts.contains(&m.account_id));
            }
        });
    }
    if !del_msgs.is_empty() {
        app.hidden_sent_drafts.update(|drafts| drafts.retain(|id| !del_msgs.contains(id)));
    }
    reconcile_outgoing(app);
    if let Some(s) = &ch.settings {
        app.settings.set(s.clone());
        meta_set("settings", s).await;
    }
    if !has_optimistic {
        if let Some(ic) = &ch.inbox_counts {
            app.inbox_counts.set(ic.clone());
            meta_set("inbox_counts", ic).await;
        }
    }
    spawn_local(refresh_local_drafts_count(app));
    idb_put("accounts", &ch.accounts).await;
    idb_put("folders", &ch.folders).await;
    idb_put("messages", &msgs).await;
    idb_del("accounts", &ch.deleted_accounts).await;
    idb_del("folders", &ch.deleted_folders).await;
    idb_del("messages", &del_msgs).await;
}

async fn on_unauthorized(app: App) {
    if app.phase.get_untracked() == Phase::Ready {
        wipe_local(app).await;
        app.phase.set(Phase::SignedOut);
        app.toast("Your session ended. Sign in to continue.");
    }
}

/// Fetch a page of emails for a mailbox (initial newest page when `before` is
/// `None`, or the next older page when `before` is `Some(ts)`).
pub async fn load_older(app: App, key: String, query: String, before: Option<i64>) {
    if app.loading_older.get_untracked() {
        return;
    }
    app.loading_older.set(true);
    let req_epoch = action_epoch();
    let url = match before {
        Some(ts) => format!("/api/messages?{query}&before={ts}&limit={PAGE_SIZE}"),
        None => format!("/api/messages?{query}&limit={PAGE_SIZE}"),
    };
    match api::get::<MessagePage>(&url).await {
        Ok(page) => {
            let fresh: Vec<MessageSummary> = page
                .messages
                .into_iter()
                .filter(|m| !is_stale_for_page(app, m.id, req_epoch))
                .collect();
            if !fresh.is_empty() {
                app.messages.update(|map| {
                    for m in &fresh {
                        map.entry(m.id).or_insert_with(|| m.clone());
                    }
                });
                idb_put("messages", &fresh).await;
            }
            app.older.update(|o| {
                o.insert(key, page.next_before);
            });
        }
        Err(e) => {
            if !e.is_offline() {
                app.older.update(|o| {
                    o.insert(key, None);
                });
            }
        }
    }
    app.loading_older.set(false);
}

// ---------------------------------------------------------------------------
// Bodies
// ---------------------------------------------------------------------------

pub async fn load_body(app: App, id: MessageId) -> Result<MessageDetail, ApiErr> {
    if let Some(d) = app.bodies.with_untracked(|b| b.get(&id).cloned()) {
        return Ok(d);
    }
    if let Ok(v) = js::idb_body_get(id as f64).await {
        if let Some(d) = v.as_string().and_then(|s| serde_json::from_str::<MessageDetail>(&s).ok()) {
            cache_body(app, d.clone());
            return Ok(d);
        }
    }
    let d = api::get::<MessageDetail>(&format!("/api/messages/{id}")).await.inspect_err(|err| {
        if err.code() == "message_missing" || err.code() == "not_found" {
            leptos::task::spawn_local(pull(app));
        }
    })?;
    if let Ok(s) = serde_json::to_string(&d) {
        let _ = js::idb_body_put(id as f64, &s, BODY_CACHE_MAX).await;
    }
    cache_body(app, d.clone());
    Ok(d)
}

/// Fetch parsed calendar invite metadata for a message whose cached body predates `invite`.
pub async fn load_invite(app: App, id: MessageId) -> Option<CalendarInvite> {
    let inv = api::get::<Option<CalendarInvite>>(&format!("/api/messages/{id}/invite"))
        .await
        .ok()
        .flatten()?;
    let mut updated: Option<MessageDetail> = None;
    app.bodies.update(|b| {
        if let Some(d) = b.get_mut(&id) {
            d.invite = Some(inv.clone());
            updated = Some(d.clone());
        }
    });
    if let Some(d) = updated {
        if let Ok(s) = serde_json::to_string(&d) {
            let _ = js::idb_body_put(id as f64, &s, BODY_CACHE_MAX).await;
        }
    }
    Some(inv)
}

/// Send a calendar RSVP (`Accept`, `Maybe`/`Tentative`, or `Decline`) for `id`.
pub async fn send_rsvp(
    app: App,
    id: MessageId,
    part_id: Option<String>,
    status: RsvpStatus,
) -> Result<RsvpResponse, String> {
    let req = RsvpRequest { part_id, status };
    let resp: RsvpResponse = api::post(&format!("/api/messages/{id}/rsvp"), &req)
        .await
        .map_err(|e| e.message())?;
    let mut updated: Option<MessageDetail> = None;
    let account_email = app
        .messages
        .with_untracked(|m| m.get(&id).map(|x| x.account_id.clone()))
        .and_then(|aid| app.account(&aid))
        .map(|a| a.email);
    app.bodies.update(|b| {
        if let Some(d) = b.get_mut(&id) {
            if let Some(inv) = d.invite.as_mut() {
                if let Some(ref em) = account_email {
                    if let Some(att) = inv.attendees.iter_mut().find(|a| a.email.eq_ignore_ascii_case(em)) {
                        att.status = status;
                    } else {
                        inv.attendees.push(CalendarAttendee {
                            email: em.clone(),
                            name: None,
                            status,
                        });
                    }
                }
            }
            updated = Some(d.clone());
        }
    });
    if let Some(d) = updated {
        if let Ok(s) = serde_json::to_string(&d) {
            let _ = js::idb_body_put(id as f64, &s, BODY_CACHE_MAX).await;
        }
    }
    Ok(resp)
}

/// Warm a message body from IndexedDB into the in-memory cache (zero network)
/// so stepping to the next message renders synchronously without a skeleton flash.
pub async fn warm_body_from_idb(app: App, id: MessageId) {
    if app.bodies.with_untracked(|b| b.contains_key(&id)) {
        return;
    }
    if let Ok(v) = js::idb_body_get(id as f64).await {
        if let Some(d) = v.as_string().and_then(|s| serde_json::from_str::<MessageDetail>(&s).ok()) {
            cache_body(app, d);
        }
    }
}

fn cache_body(app: App, d: MessageDetail) {
    app.bodies.update(|b| {
        if b.len() > 60 {
            let drop: Vec<MessageId> = b.keys().take(20).cloned().collect();
            for k in drop {
                b.remove(&k);
            }
        }
        b.insert(d.summary.id, d);
    });
}

pub async fn load_thread(app: App, thread_id: String) {
    let req_epoch = action_epoch();
    if let Ok(t) = api::get::<Thread>(&format!("/api/threads/{}", api::enc(&thread_id))).await {
        let fresh: Vec<MessageSummary> = t
            .messages
            .into_iter()
            .filter(|m| !is_stale_for_page(app, m.id, req_epoch) && !waiting_for_send_receipt(app, m))
            .collect();
        if !fresh.is_empty() {
            app.messages.update(|map| {
                for m in fresh {
                    map.entry(m.id).or_insert(m);
                }
            });
            reconcile_outgoing(app);
        }
    }
}

fn waiting_for_send_receipt(app: App, m: &MessageSummary) -> bool {
    SENDING_ACCOUNT.with(|account| account.borrow().as_ref() == Some(&m.account_id))
        && app.folder_role(m.folder_id) == FolderRole::Sent
        && app.messages.with_untracked(|messages| !messages.contains_key(&m.id))
}

// ---------------------------------------------------------------------------
// Optimistic actions + debounced batching + outbox
// ---------------------------------------------------------------------------

pub fn action_epoch() -> u64 {
    ACTION_EPOCH.with(|e| e.get())
}

fn bump_epoch() -> u64 {
    ACTION_EPOCH.with(|e| {
        let next = e.get().wrapping_add(1).max(1);
        e.set(next);
        next
    })
}

fn record_mutated(ids: &[MessageId], epoch: u64) {
    MUTATED_AT.with(|m| {
        let mut map = m.borrow_mut();
        for &id in ids {
            map.insert(id, epoch);
        }
        if map.len() > 2000 {
            let cutoff = epoch.saturating_sub(1000);
            map.retain(|_, v| *v > cutoff);
        }
    });
}

fn mark_awaiting_pull(ids: &[MessageId], ack_epoch: u64) {
    AWAITING_PULL.with(|a| {
        let mut map = a.borrow_mut();
        for &id in ids {
            map.insert(id, ack_epoch);
        }
    });
    record_mutated(ids, ack_epoch);
}

fn clear_awaiting_pull_up_to(req_epoch: u64) {
    AWAITING_PULL.with(|a| {
        a.borrow_mut().retain(|_, ack| *ack > req_epoch);
    });
}

fn add_pending(app: App, ids: &[MessageId]) {
    if ids.is_empty() {
        return;
    }
    app.pending.update(|p| {
        for &id in ids {
            *p.entry(id).or_default() += 1;
        }
    });
}

fn release_pending(app: App, ids: &[MessageId]) {
    if ids.is_empty() {
        return;
    }
    app.pending.update(|p| {
        for &id in ids {
            if let Some(cnt) = p.get_mut(&id) {
                if *cnt <= 1 {
                    p.remove(&id);
                } else {
                    *cnt -= 1;
                }
            }
        }
    });
}

fn set_pending(app: App, items: &[OutboxItem]) {
    let mut p: HashMap<MessageId, u32> = HashMap::new();
    for it in items {
        for id in &it.ids {
            *p.entry(*id).or_default() += 1;
        }
    }
    app.pending.set(p);
    app.outbox_count.set(items.iter().filter(|it| it.send_receipt.is_none()).count());
}

fn buffered_ids() -> HashSet<MessageId> {
    ACTION_BUFFER.with(|buf| {
        let mut set = HashSet::new();
        for b in buf.borrow().iter() {
            for &id in &b.ids {
                set.insert(id);
            }
        }
        set
    })
}

/// True when `id` has a local optimistic mutation (debounced in memory, queued
/// in the outbox, or just acknowledged and awaiting the next delta pull) that
/// server responses must not clobber.
pub fn is_protected(app: App, id: MessageId) -> bool {
    app.pending.with_untracked(|p| p.contains_key(&id))
        || ACTION_BUFFER.with(|buf| buf.borrow().iter().any(|b| b.ids.contains(&id)))
        || AWAITING_PULL.with(|a| a.borrow().contains_key(&id))
}

/// True when a non-delta endpoint (`load_older`, `load_thread`, single-message
/// fetch) started at `req_epoch` must not insert or overwrite `id`.
pub fn is_stale_for_page(app: App, id: MessageId, req_epoch: u64) -> bool {
    if is_protected(app, id) {
        return true;
    }
    MUTATED_AT.with(|m| m.borrow().get(&id).is_some_and(|&ep| ep > req_epoch))
}

fn is_destructive(action: &MessageAction) -> bool {
    matches!(
        action,
        MessageAction::Archive
            | MessageAction::Trash
            | MessageAction::Spam
            | MessageAction::Move { .. }
            | MessageAction::Delete
            | MessageAction::NotSpam
    )
}

fn destructive_label(action: &MessageAction) -> &'static str {
    match action {
        MessageAction::Archive => "Archived",
        MessageAction::Trash => "Moved to Trash",
        MessageAction::Spam => "Marked as spam",
        MessageAction::NotSpam => "Moved to Inbox",
        MessageAction::Delete => "Deleted forever",
        _ => "Moved",
    }
}

fn destructive_toast_text(action: &MessageAction, conv_count: usize) -> String {
    let label = destructive_label(action);
    if conv_count > 1 {
        format!("{label} · {conv_count} conversations")
    } else {
        label.to_string()
    }
}

/// Coalesce adjacent identical `ActionOp`s (deduplicating IDs within each op).
fn coalesce_action_ops(ops: Vec<ActionOp>) -> Vec<ActionOp> {
    let mut out: Vec<ActionOp> = Vec::with_capacity(ops.len());
    for op in ops {
        if op.ids.is_empty() {
            continue;
        }
        if let Some(last) = out.last_mut() {
            if last.action == op.action && last.ids.len() + op.ids.len() <= MAX_BATCH_IDS {
                for id in op.ids {
                    if !last.ids.contains(&id) {
                        last.ids.push(id);
                    }
                }
                continue;
            }
        }
        let mut deduped = Vec::with_capacity(op.ids.len());
        for id in op.ids {
            if !deduped.contains(&id) {
                deduped.push(id);
            }
        }
        out.push(ActionOp { ids: deduped, action: op.action });
    }
    out
}

fn build_action_outbox_item(ops: Vec<ActionOp>) -> Option<OutboxItem> {
    let ops = coalesce_action_ops(ops);
    if ops.is_empty() {
        return None;
    }
    let client_op_id = js::random_id();
    let mut all_ids = Vec::new();
    let mut seen = HashSet::new();
    for op in &ops {
        for &id in &op.ids {
            if seen.insert(id) {
                all_ids.push(id);
            }
        }
    }
    let (path, body) = if ops.len() == 1 {
        let op = ops.into_iter().next().unwrap();
        let req = ActionRequest {
            client_op_id: client_op_id.clone(),
            ids: op.ids,
            action: op.action,
        };
        ("/api/messages/actions".to_string(), serde_json::to_string(&req).unwrap_or_default())
    } else {
        let req = BatchActionRequest {
            client_op_id: client_op_id.clone(),
            actions: ops,
        };
        ("/api/messages/actions/batch".to_string(), serde_json::to_string(&req).unwrap_or_default())
    };
    Some(OutboxItem {
        id: client_op_id,
        kind: "action".into(),
        path,
        body,
        created_at: js::now(),
        ids: all_ids,
        local_draft_id: None,
        send_receipt: None,
    })
}

fn schedule_flush(app: App) {
    let next_at = ACTION_BUFFER.with(|buf| {
        buf.borrow()
            .iter()
            .map(|b| b.flush_at)
            .reduce(f64::min)
    });
    let gen = FLUSH_GEN.with(|g| {
        let next = g.get().wrapping_add(1);
        g.set(next);
        next
    });
    let Some(target) = next_at else {
        return;
    };
    let delay_ms = (target - js::now()).max(0.0).ceil() as u64;
    set_timeout(
        move || {
            if FLUSH_GEN.with(|g| g.get()) == gen {
                flush_due(app, false, false);
            }
        },
        Duration::from_millis(delay_ms),
    );
}

/// Immediately flush all buffered actions (used on `visibilitychange` hidden
/// and `pagehide` so rapid bursts are never lost when closing or switching tabs).
pub fn flush_all(app: App, keepalive: bool) {
    flush_idb_dirty_now(app);
    flush_due(app, true, keepalive);
}

fn flush_due(app: App, force_all: bool, keepalive: bool) {
    let now = js::now();
    let ready: Vec<BufferedAction> = ACTION_BUFFER.with(|buf| {
        let mut buf = buf.borrow_mut();
        if buf.is_empty() {
            return Vec::new();
        }
        if force_all {
            return std::mem::take(&mut *buf);
        }
        // Determine the latest due index; if a destructive op is due, include
        // any earlier non-destructive ops so causal order (e.g. MarkRead before
        // Archive) is preserved and they ride in the same batch request.
        let mut due_flags: Vec<bool> = buf.iter().map(|b| b.flush_at <= now + 50.0).collect();
        let mut last_destructive_due = None;
        for (i, b) in buf.iter().enumerate() {
            if due_flags[i] && b.destructive {
                last_destructive_due = Some(i);
            }
        }
        if let Some(last_idx) = last_destructive_due {
            for i in 0..last_idx {
                if !buf[i].destructive {
                    due_flags[i] = true;
                }
            }
        }
        // Hold back any non-destructive IDs (e.g. MarkRead) that are also
        // waiting in a later destructive batch (e.g. Archive) so they flush
        // together in one single batch request instead of firing premature
        // MarkRead requests and racing Archive on IMAP.
        let mut pending_destructive_ids: HashSet<MessageId> = HashSet::new();
        let mut next_destructive_at: Option<f64> = None;
        for (i, b) in buf.iter().enumerate() {
            if !due_flags[i] && b.destructive {
                for &id in &b.ids {
                    pending_destructive_ids.insert(id);
                }
                next_destructive_at = Some(match next_destructive_at {
                    Some(t) => t.min(b.flush_at),
                    None => b.flush_at,
                });
            }
        }
        let mut extracted = Vec::new();
        let mut kept = Vec::new();
        for (mut entry, is_due) in buf.drain(..).zip(due_flags) {
            if is_due {
                if !entry.destructive && !pending_destructive_ids.is_empty() {
                    let mut send_now = Vec::new();
                    let mut held = Vec::new();
                    for &id in &entry.ids {
                        if pending_destructive_ids.contains(&id) {
                            held.push(id);
                        } else {
                            send_now.push(id);
                        }
                    }
                    if !held.is_empty() {
                        let mut kept_entry = entry.clone();
                        kept_entry.ids = held;
                        if let Some(t) = next_destructive_at {
                            kept_entry.flush_at = t;
                        }
                        kept.push(kept_entry);
                    }
                    if !send_now.is_empty() {
                        entry.ids = send_now;
                        extracted.push(entry);
                    }
                } else {
                    extracted.push(entry);
                }
            } else {
                kept.push(entry);
            }
        }
        *buf = kept;
        extracted
    });

    schedule_flush(app);

    if ready.is_empty() {
        return;
    }

    let ops: Vec<ActionOp> = ready
        .into_iter()
        .map(|b| ActionOp { ids: b.ids, action: b.action })
        .collect();
    let Some(item) = build_action_outbox_item(ops) else {
        return;
    };

    if keepalive {
        // Fire a keepalive POST immediately so tab close delivers the batch,
        // and also persist to IDB outbox (idempotent via client_op_id) in case
        // the network is down when the tab closes.
        js::api_keepalive("POST", &item.path, Some(item.body.clone()));
        let item_idb = item.clone();
        spawn_local(async move {
            idb_put("outbox", std::slice::from_ref(&item_idb)).await;
        });
        return;
    }

    // Mark pending SYNCHRONOUSLY before spawning the async IDB write so there
    // is zero unprotected gap between leaving ACTION_BUFFER and entering outbox.
    add_pending(app, &item.ids);
    app.outbox_count.update(|c| *c += 1);
    spawn_local(push_outbox(app, item, true));
}

fn undo_batch(app: App, batch_id: u32) {
    let now = js::now();
    let removed = ACTION_BUFFER.with(|buf| {
        let mut buf = buf.borrow_mut();
        let removed = buf.iter().position(|b| b.batch_id == batch_id).map(|i| buf.remove(i));
        if removed.is_some() {
            // Re-arm any non-destructive entries whose flush timer had been
            // deferred to ride along with the undone destructive batch.
            for b in buf.iter_mut() {
                if !b.destructive && b.flush_at > now + NON_DESTRUCTIVE_DEBOUNCE_MS {
                    b.flush_at = now + NON_DESTRUCTIVE_DEBOUNCE_MS;
                }
            }
        }
        removed
    });
    let Some(batch) = removed else {
        return;
    };
    let snapshot: Vec<MessageSummary> = batch.snapshots.into_values().collect();
    restore(app, snapshot);
    schedule_flush(app);
}

/// Apply an action optimistically in the UI immediately, then coalesce and
/// debounce it into a batched server update. Rapid bursts (e.g. hitting `e`
/// repeatedly to archive many conversations) update the UI instantaneously,
/// share a single updating Undo toast, and flush in a single batch request.
/// Identity used by the list and reader to collapse copies across folders.
pub(crate) fn message_copy_key(m: &MessageSummary) -> (i64, String, u32, &str) {
    (m.date, m.from.email.trim().to_ascii_lowercase(), m.size, m.subject.trim())
}

pub fn act(app: App, mut ids: Vec<MessageId>, action: MessageAction) {
    if action == MessageAction::Unpin {
        app.messages.with_untracked(|messages| {
            let copies: HashSet<_> = ids.iter().filter_map(|id| messages.get(id))
                .map(|m| (&m.account_id, &m.thread_id, message_copy_key(m)))
                .collect();
            ids.extend(messages.values().filter(|m| {
                m.flags.flagged && copies.contains(&(&m.account_id, &m.thread_id, message_copy_key(m)))
            }).map(|m| m.id));
        });
    }
    let mut deduped = Vec::with_capacity(ids.len());
    for id in ids {
        if !deduped.contains(&id) {
            deduped.push(id);
        }
    }
    if deduped.is_empty() {
        return;
    }
    let snapshot: Vec<MessageSummary> = app
        .messages
        .with_untracked(|m| deduped.iter().filter_map(|i| m.get(i).cloned()).collect());
    let epoch = bump_epoch();
    record_mutated(&deduped, epoch);
    apply_local(app, &deduped, &action);
    if action == MessageAction::Pin {
        let route = app.route.get_untracked();
        if let Route::Mail { mailbox, open } = route {
            let open = snapshot.iter()
                .filter(|m| m.snoozed_until.is_none()
                    && !matches!(app.folder_role(m.folder_id), FolderRole::Trash | FolderRole::Spam))
                .max_by_key(|m| (Some(m.id) == open, m.date, m.id))
                .map(|m| m.id);
            if let Some(id) = open {
                if mailbox != router::Mailbox::Pinned || !app.search.with_untracked(|s| s.is_empty()) {
                    app.search.set(String::new());
                    app.navigate(Route::Mail { mailbox: router::Mailbox::Pinned, open: Some(id) });
                }
            }
        }
    }

    let destructive = is_destructive(&action);
    let now = js::now();
    let mut should_flush_now = false;

    if !destructive {
        if let MessageAction::SetCategory { category, remember_sender } = &action {
            let label = app.settings.with_untracked(|s| s.inbox_grouping.name(*category).to_string());
            if *remember_sender {
                app.toast(format!("Moved to {label} · remembered for this sender"));
            } else {
                app.toast(format!("Moved to {label}"));
            }
        }
        let id_set: HashSet<MessageId> = deduped.iter().copied().collect();
        ACTION_BUFFER.with(|buf| {
            let mut buf = buf.borrow_mut();
            // Coalesce with the latest compatible non-destructive entry as long
            // as no later entry touches any of the same message IDs.
            let mut merged = false;
            for i in (0..buf.len()).rev() {
                if !buf[i].destructive
                    && buf[i].action == action
                    && buf[i].ids.len() + deduped.len() <= MAX_BATCH_IDS
                {
                    for &id in &deduped {
                        if !buf[i].ids.contains(&id) {
                            buf[i].ids.push(id);
                        }
                    }
                    buf[i].flush_at = (now + NON_DESTRUCTIVE_DEBOUNCE_MS)
                        .min(buf[i].first_at + NON_DESTRUCTIVE_MAX_WAIT_MS);
                    should_flush_now = buf[i].ids.len() >= MAX_BATCH_IDS;
                    merged = true;
                    break;
                }
                if buf[i].ids.iter().any(|id| id_set.contains(id)) {
                    break;
                }
            }
            if !merged {
                let batch_id = NEXT_BATCH_ID.with(|n| {
                    let id = n.get();
                    n.set(id.wrapping_add(1));
                    id
                });
                let flush_at = now + NON_DESTRUCTIVE_DEBOUNCE_MS;
                should_flush_now = deduped.len() >= MAX_BATCH_IDS;
                buf.push(BufferedAction {
                    batch_id,
                    action: action.clone(),
                    ids: deduped,
                    snapshots: HashMap::new(),
                    conversations: HashSet::new(),
                    destructive: false,
                    toast_id: None,
                    first_at: now,
                    flush_at,
                });
            }
        });
    } else {
        let mut toast_update: Option<(u32, Option<u32>, MessageAction, usize)> = None;
        ACTION_BUFFER.with(|buf| {
            let mut buf = buf.borrow_mut();
            // Coalesce consecutive same-action destructive bursts (e.g. rapid `e`)
            // into one active undoable batch with an in-place updating toast.
            // Move the merged destructive batch to the tail so any intervening
            // non-destructive ops (e.g. MarkRead on newly-opened emails) remain
            // causally BEFORE Archive/Trash/Move.
            let can_merge_last = buf
                .iter()
                .rposition(|b| b.destructive)
                .filter(|&idx| {
                    buf[idx].action == action
                        && buf[idx].ids.len() + deduped.len() <= MAX_BATCH_IDS
                        && !buf[idx + 1..].iter().any(|later| {
                            later.ids.iter().any(|id| buf[idx].ids.contains(id))
                        })
                });
            if let Some(idx) = can_merge_last {
                let mut entry = buf.remove(idx);
                for &id in &deduped {
                    if !entry.ids.contains(&id) {
                        entry.ids.push(id);
                    }
                }
                for m in &snapshot {
                    entry.snapshots.entry(m.id).or_insert_with(|| m.clone());
                    entry.conversations.insert((m.account_id.clone(), m.thread_id.clone()));
                }
                entry.flush_at = now + DESTRUCTIVE_DEBOUNCE_MS;
                should_flush_now = entry.ids.len() >= MAX_BATCH_IDS;
                toast_update = Some((
                    entry.batch_id,
                    entry.toast_id,
                    entry.action.clone(),
                    entry.conversations.len().max(1),
                ));
                buf.push(entry);
            } else {
                let batch_id = NEXT_BATCH_ID.with(|n| {
                    let id = n.get();
                    n.set(id.wrapping_add(1));
                    id
                });
                let mut snapshots = HashMap::with_capacity(snapshot.len());
                let mut conversations = HashSet::new();
                for m in snapshot {
                    conversations.insert((m.account_id.clone(), m.thread_id.clone()));
                    snapshots.insert(m.id, m);
                }
                let conv_count = conversations.len().max(1);
                should_flush_now = deduped.len() >= MAX_BATCH_IDS;
                buf.push(BufferedAction {
                    batch_id,
                    action: action.clone(),
                    ids: deduped,
                    snapshots,
                    conversations,
                    destructive: true,
                    toast_id: None,
                    first_at: now,
                    flush_at: now + DESTRUCTIVE_DEBOUNCE_MS,
                });
                toast_update = Some((batch_id, None, action.clone(), conv_count));
            }
        });

        if let Some((batch_id, existing_tid, act_kind, conv_count)) = toast_update {
            let text = destructive_toast_text(&act_kind, conv_count);
            let undo_cb: crate::state::Action = std::sync::Arc::new(move || undo_batch(app, batch_id));
            let new_tid = app.upsert_toast(
                existing_tid,
                text,
                ToastKind::Info,
                Some(("Undo".to_string(), undo_cb)),
                DESTRUCTIVE_TOAST_TTL_MS,
            );
            ACTION_BUFFER.with(|buf| {
                if let Some(entry) = buf.borrow_mut().iter_mut().find(|b| b.batch_id == batch_id) {
                    entry.toast_id = Some(new_tid);
                }
            });
        }
    }

    if should_flush_now {
        // Force-flush batches that reached MAX_BATCH_IDS to stay well below server limits.
        ACTION_BUFFER.with(|buf| {
            for b in buf.borrow_mut().iter_mut() {
                if b.ids.len() >= MAX_BATCH_IDS {
                    b.flush_at = now;
                }
            }
        });
        flush_due(app, false, false);
    } else {
        schedule_flush(app);
    }
}

fn restore(app: App, snapshot: Vec<MessageSummary>) {
    let ids: Vec<MessageId> = snapshot.iter().map(|m| m.id).collect();
    let epoch = bump_epoch();
    record_mutated(&ids, epoch);
    let mut touched_threads: HashSet<(AccountId, String)> = HashSet::new();
    for m in &snapshot {
        touched_threads.insert((m.account_id.clone(), m.thread_id.clone()));
    }
    let before_msgs = snapshot_msg_unread(app, &ids);
    let before_threads = snapshot_thread_buckets(app, &touched_threads);
    app.messages.update(|map| {
        for m in &snapshot {
            map.insert(m.id, m.clone());
        }
    });
    apply_count_deltas(app, &ids, &before_msgs, &touched_threads, &before_threads);
    mark_idb_dirty(app, &ids);
}

fn mark_idb_dirty(app: App, ids: &[MessageId]) {
    let (changed, removed): (Vec<MessageId>, Vec<MessageId>) = app.messages.with_untracked(|m| {
        let mut ch = Vec::new();
        let mut rm = Vec::new();
        for &id in ids {
            if m.contains_key(&id) {
                ch.push(id);
            } else {
                rm.push(id);
            }
        }
        (ch, rm)
    });
    IDB_DIRTY_PUT.with(|p| {
        let mut p = p.borrow_mut();
        IDB_DIRTY_DEL.with(|d| {
            let mut d = d.borrow_mut();
            for id in changed {
                d.remove(&id);
                p.insert(id);
            }
            for id in removed {
                p.remove(&id);
                d.insert(id);
            }
        });
    });
    if !IDB_FLUSH_SCHEDULED.with(|s| s.replace(true)) {
        set_timeout(
            move || {
                IDB_FLUSH_SCHEDULED.with(|s| s.set(false));
                flush_idb_dirty_now(app);
            },
            Duration::from_millis(150),
        );
    }
}

fn flush_idb_dirty_now(app: App) {
    let put_ids: Vec<MessageId> = IDB_DIRTY_PUT.with(|p| p.borrow_mut().drain().collect());
    let del_ids: Vec<MessageId> = IDB_DIRTY_DEL.with(|d| d.borrow_mut().drain().collect());
    if put_ids.is_empty() && del_ids.is_empty() {
        return;
    }
    let changed: Vec<MessageSummary> = app
        .messages
        .with_untracked(|m| put_ids.iter().filter_map(|i| m.get(i).cloned()).collect());
    spawn_local(async move {
        idb_put("messages", &changed).await;
        idb_del("messages", &del_ids).await;
    });
}

fn apply_local(app: App, ids: &[MessageId], action: &MessageAction) {
    let target_for = |acc: &str, role: FolderRole| app.role_folder(acc, role);
    let mut dirty_ids: Vec<MessageId> = ids.to_vec();
    let mut touched_threads: HashSet<(AccountId, String)> = HashSet::new();
    // Collect any extra messages affected by remember_sender before mutating so
    // before/after deltas cover every touched conversation accurately.
    app.messages.with_untracked(|map| {
        for id in ids {
            if let Some(m) = map.get(id) {
                touched_threads.insert((m.account_id.clone(), m.thread_id.clone()));
            }
        }
        if let MessageAction::SetCategory { remember_sender: true, .. } = action {
            let senders: HashSet<String> = ids
                .iter()
                .filter_map(|i| map.get(i))
                .map(|m| m.from.email.trim().to_ascii_lowercase())
                .filter(|e| !e.is_empty())
                .collect();
            if !senders.is_empty() {
                for m in map.values() {
                    if senders.contains(&m.from.email.trim().to_ascii_lowercase()) {
                        touched_threads.insert((m.account_id.clone(), m.thread_id.clone()));
                    }
                }
            }
        }
    });
    let before_msgs = snapshot_msg_unread(app, ids);
    let before_threads = snapshot_thread_buckets(app, &touched_threads);

    app.messages.update(|map| {
        for id in ids {
            let Some(m) = map.get_mut(id) else { continue };
            match action {
                MessageAction::MarkRead => m.flags.seen = true,
                MessageAction::MarkUnread => m.flags.seen = false,
                MessageAction::Pin => {
                    if !m.flags.flagged {
                        m.search_only = false;
                    }
                    m.flags.flagged = true;
                }
                MessageAction::Unpin => m.flags.flagged = false,
                MessageAction::Archive | MessageAction::Trash | MessageAction::Spam | MessageAction::NotSpam => {
                    let role = match action {
                        MessageAction::Archive => FolderRole::Archive,
                        MessageAction::Trash => FolderRole::Trash,
                        MessageAction::Spam => FolderRole::Spam,
                        _ => FolderRole::Inbox,
                    };
                    match target_for(&m.account_id, role) {
                        Some(f) => m.folder_id = f,
                        None => {
                            map.remove(id);
                        }
                    }
                }
                MessageAction::Move { folder_id } => m.folder_id = *folder_id,
                MessageAction::Delete => {
                    map.remove(id);
                }
                MessageAction::SetCategory { category, .. } => {
                    m.category = *category;
                }
            }
        }
        if let MessageAction::SetCategory { category, remember_sender: true } = action {
            let senders: HashSet<String> = ids
                .iter()
                .filter_map(|i| map.get(i))
                .map(|m| m.from.email.trim().to_ascii_lowercase())
                .filter(|e| !e.is_empty())
                .collect();
            if !senders.is_empty() {
                for m in map.values_mut() {
                    if senders.contains(&m.from.email.trim().to_ascii_lowercase()) {
                        m.category = *category;
                        dirty_ids.push(m.id);
                    }
                }
            }
        }
    });
    if is_destructive(action) {
        app.selected.update(|sel| {
            for id in ids {
                sel.remove(id);
            }
        });
    }
    apply_count_deltas(app, ids, &before_msgs, &touched_threads, &before_threads);
    mark_idb_dirty(app, &dirty_ids);
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ThreadState {
    pinned: Option<bool>,             // Some(unread) if pinned (non-trash/spam)
    inbox: Option<(Category, bool)>,  // Some((latest_cat, unread)) if unpinned inbox
}

fn snapshot_msg_unread(app: App, ids: &[MessageId]) -> HashMap<MessageId, (FolderId, bool)> {
    app.messages.with_untracked(|m| {
        let mut out = HashMap::with_capacity(ids.len());
        for &id in ids {
            if let Some(x) = m.get(&id) {
                out.insert(id, (x.folder_id, !x.flags.seen));
            }
        }
        out
    })
}

fn snapshot_thread_buckets(
    app: App,
    keys: &HashSet<(AccountId, String)>,
) -> HashMap<(AccountId, String), ThreadState> {
    if keys.is_empty() {
        return HashMap::new();
    }
    let roles: HashMap<FolderId, FolderRole> =
        app.folders.with_untracked(|f| f.values().map(|x| (x.id, x.role)).collect());
    app.messages.with_untracked(|m| {
        // (pinned_unread, inbox_latest_date, inbox_cat, inbox_unread, inbox_flagged)
        type ThreadBucket = (Option<bool>, i64, Option<Category>, bool, bool);
        let mut acc: HashMap<(AccountId, String), ThreadBucket> = HashMap::new();
        for x in m.values() {
            if x.search_only {
                continue;
            }
            let k = (x.account_id.clone(), x.thread_id.clone());
            if !keys.contains(&k) {
                continue;
            }
            let role = roles.get(&x.folder_id).copied().unwrap_or(FolderRole::Other);
            if role == FolderRole::Inbox && x.snoozed_until.is_some() {
                continue;
            }
            let unread = !x.flags.seen;
            let entry = acc.entry(k).or_insert((None, i64::MIN, None, false, false));
            if x.flags.flagged && !matches!(role, FolderRole::Trash | FolderRole::Spam) {
                entry.0 = Some(entry.0.unwrap_or(false) || unread);
            }
            if role == FolderRole::Inbox {
                let date = x.resurfaced_at.unwrap_or(x.date);
                if date >= entry.1 {
                    entry.1 = date;
                    entry.2 = Some(x.category);
                }
                entry.3 |= unread;
                entry.4 |= x.flags.flagged;
            }
        }
        let mut out = HashMap::with_capacity(keys.len());
        for k in keys {
            let st = match acc.get(k) {
                Some(&(pinned, _, cat, inbox_unread, inbox_flagged)) => ThreadState {
                    pinned,
                    inbox: if !inbox_flagged { cat.map(|c| (c, inbox_unread)) } else { None },
                },
                None => ThreadState { pinned: None, inbox: None },
            };
            out.insert(k.clone(), st);
        }
        out
    })
}

/// Adjust `app.folders` unread totals and `app.inbox_counts` strictly by the
/// before/after delta of the mutated messages/conversations. Loading older
/// pages via infinite scroll never touches these deltas, so unread counts
/// stay exact and never grow when scrolling.
fn apply_count_deltas(
    app: App,
    ids: &[MessageId],
    before_msgs: &HashMap<MessageId, (FolderId, bool)>,
    touched_threads: &HashSet<(AccountId, String)>,
    before_threads: &HashMap<(AccountId, String), ThreadState>,
) {
    let mut folder_deltas: HashMap<FolderId, i64> = HashMap::new();
    let after_msgs = snapshot_msg_unread(app, ids);
    for &id in ids {
        if let Some(&(fid, true)) = before_msgs.get(&id) {
            *folder_deltas.entry(fid).or_default() -= 1;
        }
        if let Some(&(fid, true)) = after_msgs.get(&id) {
            *folder_deltas.entry(fid).or_default() += 1;
        }
    }
    if folder_deltas.values().any(|&d| d != 0) {
        app.folders.update(|f| {
            for (fid, delta) in folder_deltas {
                if delta != 0 {
                    if let Some(folder) = f.get_mut(&fid) {
                        folder.unread = (folder.unread as i64 + delta).max(0) as u32;
                    }
                }
            }
        });
    }

    if !touched_threads.is_empty() && app.inbox_counts.with_untracked(|ic| !ic.accounts.is_empty()) {
        let after_threads = snapshot_thread_buckets(app, touched_threads);
        let grouping = app.settings.with_untracked(|s| s.inbox_grouping.clone());
        app.inbox_counts.update(|ic| {
            let adj = |c: &mut CategoryCount, dt: i32, du: i32| {
                c.total = (c.total as i64 + dt as i64).max(0) as u32;
                c.unread = (c.unread as i64 + du as i64).max(0) as u32;
            };
            for k in touched_threads {
                let b = before_threads.get(k).copied().unwrap_or(ThreadState { pinned: None, inbox: None });
                let a = after_threads.get(k).copied().unwrap_or(ThreadState { pinned: None, inbox: None });
                if b == a {
                    continue;
                }
                let entry = match ic.accounts.iter_mut().find(|x| x.account_id == k.0) {
                    Some(e) => e,
                    None => {
                        ic.accounts.push(AccountInboxCounts { account_id: k.0.clone(), ..Default::default() });
                        ic.accounts.last_mut().unwrap()
                    }
                };
                if b.pinned != a.pinned {
                    if let Some(u) = b.pinned {
                        adj(&mut entry.pinned, -1, if u { -1 } else { 0 });
                    }
                    if let Some(u) = a.pinned {
                        adj(&mut entry.pinned, 1, if u { 1 } else { 0 });
                    }
                }
                if b.inbox != a.inbox {
                    if let Some((cat, u)) = b.inbox {
                        let bucket = entry.bucket_mut(grouping.effective(cat));
                        adj(bucket, -1, if u { -1 } else { 0 });
                    }
                    if let Some((cat, u)) = a.inbox {
                        let bucket = entry.bucket_mut(grouping.effective(cat));
                        adj(bucket, 1, if u { 1 } else { 0 });
                    }
                }
            }
        });
    }
}

pub async fn enqueue_send(app: App, send: Outgoing, draft: LocalDraft) {
    draft_put(&draft).await;
    let item = OutboxItem {
        id: send.request.client_op_id.clone(),
        kind: "send".into(),
        path: "/api/send".into(),
        body: serde_json::to_string(send.request.as_ref()).unwrap_or_default(),
        created_at: send.date as f64,
        ids: vec![],
        local_draft_id: send.local_draft_id,
        send_receipt: None,
    };
    let persisted = match serde_json::to_string(std::slice::from_ref(&item)) {
        Ok(json) => js::idb_put_many("outbox", &json).await.is_ok(),
        Err(_) => false,
    };
    if !persisted {
        remove_outgoing(app, &item.id);
        refresh_local_drafts_count(app).await;
        app.toast_action("Couldn't queue this message.", "Edit draft", 8000, move || {
            if app.location.with_untracked(|location| location.compose_id().is_none()) {
                app.open_compose(draft.clone().into());
            }
        });
        return;
    }
    app.outbox_count.update(|count| *count += 1);
    drain_outbox(app).await;
}

fn reconcile_outgoing(app: App) {
    let resolved = app.outgoing.with_untracked(|items| app.messages.with_untracked(|messages| {
        items.iter().filter_map(|s| {
            let receipt = s.receipt.as_ref()?;
            let actual = messages.values().find(|m| {
                m.account_id == s.request.account_id && !m.flags.draft
                    && m.message_id_header.as_deref() == Some(receipt.message_id_header.as_str())
            })?;
            Some((s.request.client_op_id.clone(), s.request.draft_message_id, actual.id, s.request.text.clone()))
        }).collect::<Vec<_>>()
    }));
    if resolved.is_empty() {
        return;
    }
    batch(|| {
        for (op, draft, sent, text) in &resolved {
            app.sent_previews.update_value(|previews| {
                // Keep only recent previews for messages whose bodies have not been loaded.
                if previews.len() >= 32 {
                    if let Some(oldest) = previews.keys().min().copied() {
                        previews.remove(&oldest);
                    }
                }
                previews.insert(*sent, text.clone());
            });
            if let Some(draft) = draft {
                if app.messages.with_untracked(|messages| messages.contains_key(draft)) {
                    app.hidden_sent_drafts.update(|drafts| { drafts.insert(*draft); });
                }
                if let Route::Mail { open: Some(open), .. } = app.route.get_untracked() {
                    if open == *draft {
                        router::replace(&Route::Mail { mailbox: Mailbox::Role(FolderRole::Sent), open: Some(*sent) });
                    }
                }
            }
            remove_outgoing(app, op);
        }
    });
    spawn_local(async move {
        let ids: Vec<_> = resolved.into_iter().map(|(op, _, _, _)| op).collect();
        idb_del("outbox", &ids).await;
    });
}

async fn push_outbox(app: App, item: OutboxItem, already_pending: bool) {
    if !already_pending {
        add_pending(app, &item.ids);
        app.outbox_count.update(|c| *c += 1);
    }
    idb_put("outbox", std::slice::from_ref(&item)).await;
    drain_outbox(app).await;
}

fn parse_outbox_action_ops(item: &OutboxItem) -> Option<Vec<ActionOp>> {
    if item.kind != "action" {
        return None;
    }
    if item.path == "/api/messages/actions/batch" {
        serde_json::from_str::<BatchActionRequest>(&item.body)
            .ok()
            .map(|r| r.actions)
    } else if item.path == "/api/messages/actions" {
        serde_json::from_str::<ActionRequest>(&item.body)
            .ok()
            .map(|r| vec![ActionOp { ids: r.ids, action: r.action }])
    } else {
        None
    }
}

pub async fn drain_outbox(app: App) {
    if DRAINING.with(|d| d.replace(true)) {
        DRAIN_AGAIN.with(|a| a.set(true));
        return;
    }
    let mut acked_any = false;
    loop {
        DRAIN_AGAIN.with(|a| a.set(false));
        let mut items: Vec<OutboxItem> = idb_all("outbox").await;
        items.retain(|it| it.send_receipt.is_none());
        items.sort_by(|a, b| {
            a.created_at
                .partial_cmp(&b.created_at)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut idx = 0;
        let mut stopped = false;
        while idx < items.len() {
            // Coalesce consecutive queued action items (e.g. built up while
            // offline or during an in-flight request) into one batch POST.
            if items[idx].kind == "action" {
                let mut group_ids = Vec::new();
                let mut group_msg_ids = Vec::new();
                let mut group_ops = Vec::new();
                let mut total_msg_ids = 0usize;
                let mut j = idx;
                while j < items.len() && items[j].kind == "action" {
                    let Some(ops) = parse_outbox_action_ops(&items[j]) else {
                        break;
                    };
                    let add_ids: usize = ops.iter().map(|o| o.ids.len()).sum();
                    if !group_ids.is_empty()
                        && (group_ops.len() + ops.len() > MAX_BATCH_OPS
                            || total_msg_ids + add_ids > MAX_BATCH_IDS)
                    {
                        break;
                    }
                    group_ids.push(items[j].id.clone());
                    group_msg_ids.extend_from_slice(&items[j].ids);
                    group_ops.extend(ops);
                    total_msg_ids += add_ids;
                    j += 1;
                }
                if group_ids.len() > 1 {
                    let coalesced = coalesce_action_ops(group_ops);
                    let req = BatchActionRequest {
                        client_op_id: group_ids[0].clone(),
                        actions: coalesced,
                    };
                    let body = serde_json::to_string(&req).unwrap_or_default();
                    match api::post_raw("/api/messages/actions/batch", body).await {
                        Ok(()) => {
                            idb_del("outbox", &group_ids).await;
                            let ack_epoch = bump_epoch();
                            mark_awaiting_pull(&group_msg_ids, ack_epoch);
                            release_pending(app, &group_msg_ids);
                            app.outbox_count.update(|c| *c = c.saturating_sub(group_ids.len()));
                            acked_any = true;
                        }
                        Err(e) if e.retryable() => {
                            app.online.set(!e.is_offline());
                            let _ = js::request_bg_sync().await;
                            stopped = true;
                            break;
                        }
                        Err(ApiErr::Unauthorized) => {
                            stopped = true;
                            break;
                        }
                        Err(e) => {
                            idb_del("outbox", &group_ids).await;
                            release_pending(app, &group_msg_ids);
                            app.outbox_count.update(|c| *c = c.saturating_sub(group_ids.len()));
                            acked_any = true;
                            app.toast_err(format!("Couldn't apply those changes: {}", e.message()));
                        }
                    }
                    idx = j;
                    continue;
                }
            }

            let it = &items[idx];
            let mut send = (it.kind == "send").then(|| Outgoing::from_outbox(it)).flatten();
            if let Some(send) = &send {
                replace_outgoing(app, send.clone());
                SENDING_ACCOUNT.with(|account| account.replace(Some(send.request.account_id.clone())));
            }
            let result = api::post_raw_response(&it.path, it.body.clone()).await;
            match result {
                Ok(text) => {
                    if let Some(id) = &it.local_draft_id {
                        draft_delete(id).await;
                    }
                    if let Some(send) = &mut send {
                        if let Ok(receipt) = serde_json::from_str::<SendResponse>(&text) {
                            let mut acked = it.clone();
                            acked.send_receipt = Some(receipt.clone());
                            idb_put("outbox", &[acked]).await;
                            send.receipt = Some(receipt);
                            replace_outgoing(app, send.clone());
                            reconcile_outgoing(app);
                        } else {
                            idb_del("outbox", std::slice::from_ref(&it.id)).await;
                            remove_outgoing(app, &it.id);
                        }
                    } else {
                        idb_del("outbox", std::slice::from_ref(&it.id)).await;
                    }
                    if it.kind == "action" {
                        let ack_epoch = bump_epoch();
                        mark_awaiting_pull(&it.ids, ack_epoch);
                    }
                    release_pending(app, &it.ids);
                    app.outbox_count.update(|c| *c = c.saturating_sub(1));
                    if it.kind == "send" {
                        SENDING_ACCOUNT.with(|account| account.replace(None));
                        let scheduled = send.as_ref().and_then(|s| s.receipt.as_ref()).is_some_and(|r| r.queued);
                        app.toast_ok(if scheduled { "Scheduled" } else { "Sent" });
                        spawn_local(pull(app));
                    } else {
                        acked_any = true;
                    }
                }
                Err(e) if e.retryable() => {
                    if let Some(mut send) = send {
                        send.queued = true;
                        replace_outgoing(app, send);
                    }
                    app.online.set(!e.is_offline());
                    let _ = js::request_bg_sync().await;
                    stopped = true;
                    break;
                }
                Err(ApiErr::Unauthorized) => {
                    stopped = true;
                    break;
                }
                Err(e) => {
                    idb_del("outbox", std::slice::from_ref(&it.id)).await;
                    release_pending(app, &it.ids);
                    app.outbox_count.update(|c| *c = c.saturating_sub(1));
                    acked_any = true;
                    if it.kind == "send" {
                        remove_outgoing(app, &it.id);
                        refresh_local_drafts_count(app).await;
                        app.toast_action(format!("Couldn't send your message: {}", e.message()), "Drafts", 8000, move || {
                            app.navigate(Route::Mail { mailbox: Mailbox::Role(FolderRole::Drafts), open: None });
                        });
                    } else {
                        app.toast_err(format!("Couldn't apply that change: {}", e.message()));
                    }
                }
            }
            idx += 1;
        }
        if SENDING_ACCOUNT.with(|account| account.replace(None)).is_some() {
            acked_any = true;
        }
        // An online event can arrive while the previous attempt unwinds.
        if !DRAIN_AGAIN.with(|a| a.get()) || (stopped && !app.online.get_untracked()) {
            break;
        }
    }
    DRAINING.with(|d| d.set(false));
    if acked_any {
        spawn_local(pull(app));
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

pub fn save_settings(app: App, f: impl FnOnce(&mut Settings)) {
    app.settings.update(f);
    let s = app.settings.get_untracked();
    spawn_local(async move {
        meta_set("settings", &s).await;
        if let Err(e) = api::send::<_, Settings>("PUT", "/api/settings", &s).await {
            if !e.is_offline() {
                app.toast_err(format!("Couldn't save settings: {}", e.message()));
            }
        }
    });
}

pub async fn refresh_accounts(app: App) {
    if let Ok(mut list) = api::get::<Vec<Account>>("/api/accounts").await {
        list.sort_by_key(|a| a.sort_order);
        idb_put("accounts", &list).await;
        app.accounts.set(list);
    }
}

pub async fn remove_account_local(app: App, id: &str) {
    app.accounts.update(|a| a.retain(|x| x.id != id));
    let gone_f: Vec<FolderId> = app.folders.with_untracked(|f| f.values().filter(|x| x.account_id == id).map(|x| x.id).collect());
    let gone_m: Vec<MessageId> = app.messages.with_untracked(|m| m.values().filter(|x| x.account_id == id).map(|x| x.id).collect());
    app.folders.update(|f| f.retain(|_, x| x.account_id != id));
    app.messages.update(|m| m.retain(|_, x| x.account_id != id));
    idb_del("accounts", &[id.to_string()]).await;
    idb_del("folders", &gone_f).await;
    idb_del("messages", &gone_m).await;
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub async fn sleep(ms: i32) {
    let p = js_sys::Promise::new(&mut |res, _| {
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&res, ms);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(p).await;
}

/// `PATCH /api/accounts/:id`, updating the local copy.
pub async fn update_account(app: App, id: &str, upd: UpdateAccount) -> Result<Account, String> {
    let acc = api::send::<_, Account>("PATCH", &format!("/api/accounts/{}", api::enc(id)), &upd).await.map_err(|e| e.message())?;
    app.accounts.update(|l| {
        if let Some(x) = l.iter_mut().find(|x| x.id == acc.id) {
            *x = acc.clone();
        }
        l.sort_by_key(|a| a.sort_order);
    });
    idb_put("accounts", std::slice::from_ref(&acc)).await;
    Ok(acc)
}

pub async fn delete_account(app: App, id: &str) -> Result<(), String> {
    api::delete::<OkResponse>(&format!("/api/accounts/{}", api::enc(id))).await.map_err(|e| e.message())?;
    remove_account_local(app, id).await;
    spawn_local(refresh_usage(app));
    Ok(())
}

/// Reconnect an account whose credentials stopped working: OAuth accounts
/// go through the provider again; password accounts return `Err("password")`.
pub async fn reconnect(_app: App, id: &str) -> Result<(), String> {
    let r = api::post::<_, CreateAccountResponse>(&format!("/api/accounts/{}/reauth", api::enc(id)), &serde_json::json!({})).await.map_err(|e| e.message())?;
    let Some(u) = r.authorize_url else { return Err("password".into()) };
    if let Some(w) = web_sys::window() {
        if u.starts_with("/#") || u.starts_with('#') {
            router::navigate_link(u.trim_start_matches('/'));
        } else {
            let _ = w.location().set_href(&u);
        }
    }
    Ok(())
}
