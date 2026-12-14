//! Conversation reader: thread view, interactive categorization, draft resume,
//! per-message actions, expandable headers, sandboxed HTML bodies and attachments.
use super::compose::open_compose_draft;
use super::{dot, icon, Avatar};
use crate::js;
use crate::router::{Mailbox, Route};
use crate::state::*;
use crate::sync;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::collections::{HashMap, HashSet};
use wireshock_types::*;

pub fn is_narrow() -> bool {
    web_sys::window().and_then(|w| w.match_media("(max-width: 767px)").ok().flatten()).is_some_and(|query| query.matches())
}

/// Pinned messages in the reader's conversation, including hidden folder copies.
pub(crate) fn pinned_thread_ids(app: App, id: MessageId) -> Vec<MessageId> {
    app.messages.with(|messages| {
        let Some(head) = messages.get(&id) else { return Vec::new() };
        app.folders.with(|folders| {
            let is_trash_or_spam = |m: &MessageSummary| folders.get(&m.folder_id)
                .is_some_and(|f| matches!(f.role, FolderRole::Trash | FolderRole::Spam));
            let include_trash_or_spam = is_trash_or_spam(head);
            messages.values().filter(|m| {
                m.flags.flagged && m.account_id == head.account_id && m.thread_id == head.thread_id
                    && (include_trash_or_spam || !is_trash_or_spam(m))
            }).map(|m| m.id).collect()
        })
    })
}

/// Advance after archiving from the reader on any screen size.
/// Other actions that leave the current conversation return phones to the list.
pub fn act_on_open(app: App, action: MessageAction) {
    let ctx = super::list::ctx();
    let Route::Mail { mailbox, open: Some(id) } = app.route.get_untracked() else { return };
    let ids = if action == MessageAction::Unpin {
        pinned_thread_ids(app, id)
    } else {
        ctx.ids_for(id)
    };
    let leaves = matches!(action, MessageAction::Archive | MessageAction::Trash | MessageAction::Spam | MessageAction::Move { .. } | MessageAction::Delete | MessageAction::NotSpam);
    let next = if leaves && (action == MessageAction::Archive || !is_narrow()) {
        ctx.neighbor(id, 1).or_else(|| ctx.neighbor(id, -1))
    } else {
        None
    };
    sync::act(app, ids, action);
    if leaves {
        let target = Route::Mail { mailbox, open: next };
        if next.is_some() {
            crate::router::replace_reader(&target);
        } else {
            crate::router::close_to_route(target);
        }
    }
}

pub fn open_compose_reply(app: App, mode: ComposeMode, id: MessageId) {
    let route = app.route.get_untracked();
    spawn_local(async move {
        if let Some(init) = reply_init(app, mode, id).await {
            if app.route.get_untracked() == route {
                app.open_compose(init);
            }
        }
    });
}

async fn reply_init(app: App, mode: ComposeMode, id: MessageId) -> Option<ComposeInit> {
    let detail = sync::load_body(app, id).await.ok();
    let m = app.messages.with_untracked(|map| map.get(&id).cloned())
        .or_else(|| detail.as_ref().map(|d| d.summary.clone()))?;
    let account = app.account(&m.account_id);
    let own = account.as_ref().map(|a| a.email.to_lowercase()).unwrap_or_default();
    let mut c = ComposeInit::blank();
    c.mode = mode.clone();
    c.account_id = Some(m.account_id.clone());
    let reply_to = detail.as_ref().map(|d| d.reply_to.clone()).unwrap_or_default();
    let from_me = m.from.email.to_lowercase() == own;
    let quoted_body = match &detail {
        Some(d) => match &d.html {
            Some(h) => crate::state::sanitize_rich_html(h),
            None => sync::html_escape(d.text.as_deref().unwrap_or(&m.snippet)).replace('\n', "<br>"),
        },
        None => sync::html_escape(&m.snippet),
    };
    let when = js::fmt_full(m.date as f64);
    match mode {
        ComposeMode::Reply | ComposeMode::ReplyAll => {
            c.subject = if m.subject.to_lowercase().starts_with("re:") { m.subject.clone() } else { format!("Re: {}", m.subject) };
            c.to = if from_me { m.to.clone() } else if !reply_to.is_empty() { reply_to } else { vec![m.from.clone()] };
            if mode == ComposeMode::ReplyAll {
                let mut seen: HashSet<String> = c.to.iter().map(|a| a.email.to_lowercase()).collect();
                seen.insert(own.clone());
                for a in m.to.iter().chain(m.cc.iter()) {
                    if seen.insert(a.email.to_lowercase()) {
                        c.cc.push(a.clone());
                    }
                }
            }
            c.reply_to_id = Some(m.id);
            c.quote_html = format!(
                "<p>On {}, {} wrote:</p><blockquote>{}</blockquote>",
                sync::html_escape(&when),
                sync::html_escape(&fmt_addr(&m.from)),
                quoted_body
            );
        }
        ComposeMode::Forward => {
            c.subject = if m.subject.to_lowercase().starts_with("fwd:") { m.subject.clone() } else { format!("Fwd: {}", m.subject) };
            c.forward_of_id = Some(m.id);
            let to: Vec<String> = m.to.iter().map(fmt_addr).collect();
            c.quote_html = format!(
                "<p>---------- Forwarded message ----------<br>From: {}<br>Date: {}<br>Subject: {}<br>To: {}</p>{}",
                sync::html_escape(&fmt_addr(&m.from)),
                sync::html_escape(&when),
                sync::html_escape(&m.subject),
                sync::html_escape(&to.join(", ")),
                quoted_body
            );
        }
        ComposeMode::New => {}
    }
    Some(c)
}

#[derive(Clone, PartialEq)]
pub(super) enum UnsubscribeTarget {
    Web(String),
    OneClick(MessageId, String),
    Email(Address, AccountId),
}

#[derive(Clone, Copy)]
pub(super) struct ReaderUnsubscribe {
    target: RwSignal<Option<(MessageId, UnsubscribeTarget)>>,
    status: RwSignal<HashMap<MessageId, UnsubscribeStatus>>,
}

#[derive(Clone, Copy)]
enum UnsubscribeStatus {
    Sending,
    Sent,
    WebFallback,
}

impl ReaderUnsubscribe {
    pub fn new() -> Self {
        Self {
            target: RwSignal::new(None),
            status: RwSignal::new(HashMap::new()),
        }
    }

    pub fn target(self, app: App) -> Option<UnsubscribeTarget> {
        let Route::Mail { open: Some(open), .. } = app.route.get() else { return None };
        self.target.with(|value| {
            let (_, target) = value.as_ref().filter(|(id, _)| *id == open)?;
            if let UnsubscribeTarget::OneClick(id, url) = target {
                match self.status.with(|statuses| statuses.get(id).copied()) {
                    Some(UnsubscribeStatus::Sending | UnsubscribeStatus::Sent) => return None,
                    Some(UnsubscribeStatus::WebFallback) => return Some(UnsubscribeTarget::Web(url.clone())),
                    None => {}
                }
            }
            Some(target.clone())
        })
    }

    pub fn run(self, app: App) {
        let Some(target) = self.target(app) else { return };
        if let UnsubscribeTarget::OneClick(id, url) = target {
            self.status.update(|statuses| { statuses.insert(id, UnsubscribeStatus::Sending); });
            spawn_local(async move {
                let result = crate::api::post::<_, bool>(
                    &format!("/api/messages/{id}/unsubscribe"),
                    &serde_json::json!({}),
                ).await;
                match result {
                    Ok(true) => {
                        let _ = self.status.try_update(|statuses| statuses.insert(id, UnsubscribeStatus::Sent));
                        app.toast_ok("Unsubscribed");
                    }
                    _ => {
                        let _ = self.status.try_update(|statuses| statuses.insert(id, UnsubscribeStatus::WebFallback));
                        app.toast_action("Automatic unsubscribe failed.", "Open unsubscribe page", 8_000, move || {
                            open_unsubscribe(app, UnsubscribeTarget::Web(url.clone()));
                        });
                    }
                }
            });
        } else {
            open_unsubscribe(app, target);
        }
    }
}

fn unsubscribe_target(header: &str, account: &AccountId) -> Option<UnsubscribeTarget> {
    let mut email = None;
    for entry in header.split('<').skip(1) {
        let Some((value, _)) = entry.split_once('>') else { continue };
        let Ok(url) = web_sys::Url::new(value.trim()) else { continue };
        match url.protocol().as_str() {
            "https:" | "http:" if url.username().is_empty() && url.password().is_empty() => {
                return Some(UnsubscribeTarget::Web(url.href()));
            }
            "mailto:" if email.is_none() && !url.pathname().is_empty() => {
                email = Some(UnsubscribeTarget::Email(
                    Address { name: None, email: url.pathname() },
                    account.clone(),
                ));
            }
            _ => {}
        }
    }
    email
}

fn open_unsubscribe(app: App, target: UnsubscribeTarget) {
    match target {
        UnsubscribeTarget::Web(url) => {
            if let Some(window) = web_sys::window() {
                if window.open_with_url_and_target_and_features(&url, "_blank", "noopener,noreferrer").is_err() {
                    app.toast_err("Couldn't open the unsubscribe page");
                }
            }
        }
        UnsubscribeTarget::OneClick(_, _) => {}
        UnsubscribeTarget::Email(address, account) => {
            let mut draft = ComposeInit::blank();
            draft.account_id = Some(account);
            draft.to = vec![address];
            draft.subject = "unsubscribe".into();
            draft.html = "Please unsubscribe me from this list.".into();
            app.open_compose(draft);
        }
    }
}

#[component]
pub fn Reader() -> impl IntoView {
    let app = app();
    let open = Memo::new(move |_| match app.route.get() {
        Route::Mail { open, .. } => open,
        _ => None,
    });
    view! {
        <section class="pane reader-pane" aria-label="Reader" id="main" tabindex="-1">
            {move || match open.get() {
                Some(id) => view! { <Conversation id /> }.into_any(),
                None => view! { <ReaderEmpty /> }.into_any(),
            }}
        </section>
    }
}

#[component]
fn ReaderEmpty() -> impl IntoView {
    let app = app();
    let unread = Memo::new(move |_| app.folders.with(|f| f.values().filter(|x| x.role == FolderRole::Inbox).map(|x| x.unread).sum::<u32>()));
    view! {
        <div class="reader-empty">
            {super::logo("reader-empty-logo")}
            <p class="reader-empty-title">{move || {
                let n = unread.get();
                if n == 0 { "Nothing unread. Enjoy the quiet.".to_string() } else { format!("{n} unread across your inboxes") }
            }}</p>
            <p class="reader-empty-hint"><kbd>"j"</kbd>" / "<kbd>"k"</kbd>" to move · "<kbd>"c"</kbd>" to compose · "<kbd>"?"</kbd>" for all shortcuts"</p>
        </div>
    }
}

#[component]
fn Conversation(id: MessageId) -> impl IntoView {
    let app = app();
    let fetch_error = RwSignal::new(None::<crate::api::ApiErr>);
    let alive = StoredValue::new(true);
    on_cleanup(move || alive.set_value(false));
    // A notification or deep link can open a conversation outside the local cache.
    let fetch_head = move || {
        fetch_error.set(None);
        let req_epoch = sync::action_epoch();
        spawn_local(async move {
            let result = sync::load_body(app, id).await;
            if alive.try_get_value() != Some(true) {
                return;
            }
            match result {
                Ok(detail) if !sync::is_stale_for_page(app, id, req_epoch) => {
                    app.messages.update(|messages| {
                        messages.insert(id, detail.summary);
                    });
                }
                Ok(_) => fetch_error.set(Some(crate::api::ApiErr::Http {
                    status: 404, code: String::new(), message: String::new(),
                })),
                Err(error) => fetch_error.set(Some(error)),
            }
        });
    };
    if app.messages.with_untracked(|m| !m.contains_key(&id)) {
        fetch_head();
    }
    let head = Memo::new(move |_| app.messages.with(|m| m.get(&id).cloned()));
    let thread = Memo::new(move |_| {
        let Some(h) = head.get() else { return vec![] };
        let roles = app.folders.with(|f| f.iter().map(|(k, v)| (*k, v.role)).collect::<std::collections::HashMap<_, _>>());
        let role = |f: FolderId| roles.get(&f).copied().unwrap_or(FolderRole::Other);
        let role_rank = |f: FolderId| -> u8 {
            match role(f) {
                FolderRole::Inbox => 5,
                FolderRole::Sent | FolderRole::Drafts => 4,
                FolderRole::Archive | FolderRole::Other => 3,
                FolderRole::All => 2,
                FolderRole::Trash | FolderRole::Spam => 1,
            }
        };
        let head_bad = matches!(role(h.folder_id), FolderRole::Trash | FolderRole::Spam);
        let hidden_drafts = sync::hidden_drafts(app);
        let raw: Vec<MessageSummary> = app.messages.with(|m| {
            m.values()
                .filter(|x| x.account_id == h.account_id && x.thread_id == h.thread_id)
                .filter(|x| !hidden_drafts.contains(&x.id))
                .filter(|x| head_bad || !matches!(role(x.folder_id), FolderRole::Trash | FolderRole::Spam))
                .cloned()
                .collect()
        });
        // Collapse Gmail / multi-label folder duplicates (e.g. INBOX + [Gmail]/All Mail)
        // keeping the highest-priority folder copy of each distinct message.
        let mut best: std::collections::HashMap<(i64, String, u32, &str), usize> =
            std::collections::HashMap::with_capacity(raw.len());
        let mut keep = vec![true; raw.len()];
        for (i, x) in raw.iter().enumerate() {
            let key = sync::message_copy_key(x);
            match best.get(&key) {
                None => {
                    best.insert(key, i);
                }
                Some(&j) => {
                    let ri = (role_rank(x.folder_id), x.id == id, x.folder_id == h.folder_id);
                    let rj = (role_rank(raw[j].folder_id), raw[j].id == id, raw[j].folder_id == h.folder_id);
                    if ri > rj {
                        keep[j] = false;
                        best.insert(key, i);
                    } else {
                        keep[i] = false;
                    }
                }
            }
        }
        let mut v: Vec<MessageSummary> = raw
            .into_iter()
            .zip(keep)
            .filter_map(|(m, k)| k.then_some(m))
            .collect();
        v.sort_by_key(|x| x.date);
        v
    });
    let outgoing = move || {
        let Some(head) = head.get() else { return Vec::new() };
        app.messages.with(|messages| app.outgoing.with(|items| {
            items.iter().filter(|s| s.anchor().is_some_and(|anchor| anchor == id
                || messages.get(&anchor).is_some_and(|m| m.account_id == head.account_id && m.thread_id == head.thread_id)))
                .cloned().collect::<Vec<_>>()
        }))
    };
    // Track component liveness so rapid `e` / `j` / `k` navigation skips
    // redundant thread fetches and avoids touching disposed signals.
    // Load the whole thread + mark read once per open.
    Effect::new(move |done: Option<bool>| {
        if done == Some(true) {
            return true;
        }
        let Some(h) = head.get() else { return false };
        let tid = h.thread_id.clone();
        spawn_local(async move {
            sync::sleep(60).await;
            if alive.try_get_value() == Some(true) {
                sync::load_thread(app, tid).await;
            }
        });
        let unread: Vec<MessageId> = thread.get_untracked().iter().filter(|m| !m.flags.seen).map(|m| m.id).collect();
        if !unread.is_empty() {
            sync::act(app, unread, MessageAction::MarkRead);
        }
        // Softly warm the next conversation's body from IDB (zero network) for
        // instant 0ms rendering when pressing `j` or `e`.
        if let Some(next) = super::list::ctx().neighbor(id, 1) {
            spawn_local(async move {
                sync::sleep(120).await;
                if alive.try_get_value() == Some(true) {
                    sync::warm_body_from_idb(app, next).await;
                }
            });
        }
        true
    });
    // Expanded state: last + initially unread.
    let expanded = RwSignal::new(HashSet::<MessageId>::new());
    Effect::new(move |init: Option<bool>| {
        if init == Some(true) {
            return true;
        }
        let t = thread.get();
        if t.is_empty() {
            return false;
        }
        let mut s = HashSet::new();
        for m in &t {
            if !m.flags.seen {
                s.insert(m.id);
            }
        }
        if let Some(l) = t.last() {
            s.insert(l.id);
        }
        s.insert(id);
        expanded.set(s);
        true
    });

    // Keep the delivered reply expanded when the server copy takes over.
    Effect::new(move |previous: Option<Option<MessageId>>| {
        let latest = thread.with(|messages| messages.iter().rev()
            .find(|m| !m.flags.draft && app.folder_role(m.folder_id) == FolderRole::Sent)
            .map(|m| m.id));
        if let Some(latest) = latest {
            if previous.is_some_and(|previous| previous != Some(latest)) {
                expanded.update(|ids| { ids.insert(latest); });
            }
        }
        latest
    });

    let flagged = Memo::new(move |_| !pinned_thread_ids(app, id).is_empty());
    let account = Memo::new(move |_| head.get().and_then(|h| app.accounts.with(|a| a.iter().find(|x| x.id == h.account_id).cloned())));
    let snoozed_until = Memo::new(move |_| head.get().and_then(|m| m.snoozed_until));
    let head_role = Memo::new(move |_| head.get().map(|h| app.folder_role(h.folder_id)).unwrap_or(FolderRole::Other));
    let in_trash = Memo::new(move |_| matches!(head_role.get(), FolderRole::Trash | FolderRole::Spam | FolderRole::Drafts));
    let in_spam = Memo::new(move |_| head_role.get() == FolderRole::Spam);
    let in_archived = Memo::new(move |_| matches!(head_role.get(), FolderRole::Archive | FolderRole::All | FolderRole::Trash | FolderRole::Spam));
    let cat_open = RwSignal::new(false);
    let cat_trigger = NodeRef::<leptos::html::Button>::new();
    let tags_open = RwSignal::new(false);
    let cat_remember = RwSignal::new(true);
    let light_email = RwSignal::new(false);
    let prev_id = Memo::new(move |_| super::list::ctx().neighbor(id, -1));
    let next_id = Memo::new(move |_| super::list::ctx().neighbor(id, 1));
    let open_neighbor = move |target: Option<MessageId>| {
        if let Some(tid) = target {
            let mb = match app.route.get_untracked() {
                Route::Mail { mailbox, .. } => mailbox,
                _ => Mailbox::All,
            };
            app.navigate(Route::Mail { mailbox: mb, open: Some(tid) });
        }
    };
    let last_id = Memo::new(move |_| {
        thread
            .with(|t| t.iter().rev().find(|m| !m.flags.draft).or_else(|| t.last()).map(|m| m.id))
            .unwrap_or(id)
    });
    let unsub = Memo::new(move |_| {
        let latest = last_id.get();
        app.bodies.with(|bodies| {
            let detail = bodies.get(&latest)?;
            let target = unsubscribe_target(detail.list_unsubscribe.as_deref()?, &detail.summary.account_id)?;
            Some((latest, target))
        })
    });
    let unsubscribe_context = expect_context::<ReaderUnsubscribe>();
    let unsubscribe_check = LocalResource::new(move || {
        let target = unsub.get();
        let online = app.online.get();
        let demo = app.demo.get_untracked();
        async move {
            let (latest, target) = target?;
            let resolved = match &target {
                UnsubscribeTarget::Web(url) if online && !demo => {
                    match crate::api::get::<bool>(&format!("/api/messages/{latest}/unsubscribe")).await {
                        Ok(true) => UnsubscribeTarget::OneClick(latest, url.clone()),
                        _ => target.clone(),
                    }
                }
                _ => target.clone(),
            };
            Some(((latest, target), resolved))
        }
    });
    Effect::new(move |_| {
        let current = unsub.get();
        let resolved = unsubscribe_check.get().flatten()
            .filter(|(checked, _)| Some(checked) == current.as_ref())
            .map(|(_, target)| (id, target));
        unsubscribe_context.target.set(resolved);
    });
    let unsubscribe_disabled = move || unsubscribe_context.target(app).is_none();
    let unsubscribe_label = move || match unsubscribe_context.status.with(|status| status.get(&last_id.get()).copied()) {
        Some(UnsubscribeStatus::Sending) => "Unsubscribing…",
        Some(UnsubscribeStatus::Sent) => "Unsubscribed",
        _ => "Unsubscribe",
    };
    let run_unsubscribe = move |_| unsubscribe_context.run(app);
    let all_expanded = Memo::new(move |_| {
        let t = thread.get();
        !t.is_empty() && expanded.with(|e| t.iter().all(|m| e.contains(&m.id)))
    });

    let go_back = move || {
        let mb = match app.route.get_untracked() {
            Route::Mail { mailbox, .. } => mailbox,
            _ => Mailbox::All,
        };
        crate::router::close_to_route(Route::Mail { mailbox: mb, open: None });
    };
    let back = move |_| go_back();

    view! {
        <Show when=move || head.get().is_some() fallback=move || view! {
            <div class="reader">
                <div class="reader-bar">
                    <button type="button" class="btn ghost" on:click=back>{icon("chevron-left")}"Back to list"</button>
                </div>
                <div class="reader-loading">
                    {move || match fetch_error.get() {
                        None => view! {
                            <div class="skeleton-lines" role="status">
                                <span class="sr-only">"Loading conversation…"</span>
                                <span aria-hidden="true"></span><span aria-hidden="true"></span><span class="short" aria-hidden="true"></span>
                            </div>
                        }.into_any(),
                        Some(crate::api::ApiErr::Http { status: 404 | 410, .. }) => view! {
                            <div class="reader-load-error" role="status">
                                {icon("mail")}
                                <h2>"Message unavailable"</h2>
                                <p>"It may have moved or been deleted."</p>
                            </div>
                        }.into_any(),
                        Some(error) => view! {
                            <div class="reader-load-error" role="status">
                                {icon("cloud-off")}
                                <h2>"Couldn't open this conversation"</h2>
                                <p>{if error.is_offline() { "Check your connection and try again.".into() } else { error.message() }}</p>
                                <button type="button" class="btn" on:click=move |_| fetch_head()>"Try again"</button>
                            </div>
                        }.into_any(),
                    }}
                </div>
            </div>
        }>
            <div class="reader">
                <div class="reader-bar" role="toolbar" aria-label="Message actions">
                    <button class="icon-btn only-mobile-tablet back" aria-label="Back to list" on:click=back>{icon("chevron-left")}</button>
                    <Show when=move || app.reader_fullscreen.get()>
                        <button type="button" class="btn ghost sm hide-mobile fs-exit-btn" title="Exit fullscreen (Esc)"
                            on:click=move |_| crate::router::close_panel(&crate::router::Panel::ReaderFullscreen)>
                            {icon("chevron-left")}<span>"Inbox"</span>
                        </button>
                    </Show>
                    <div class="bar-group">
                        {move || if in_archived.get() {
                            view! {
                                <button class="icon-btn hide-mobile" title="Move to Inbox" aria-label="Move to Inbox" on:click=move |_| act_on_open(app, MessageAction::NotSpam)>{icon("inbox")}</button>
                            }.into_any()
                        } else {
                            view! {
                                <button class="icon-btn hide-mobile" title="Archive (e)" aria-label="Archive" on:click=move |_| act_on_open(app, MessageAction::Archive)>{icon("archive")}</button>
                            }.into_any()
                        }}
                        <Show when=move || head_role.get() == FolderRole::Inbox && head.get().is_some_and(|m| !m.search_only)>
                            <button class="icon-btn" title=move || if snoozed_until.get().is_some() { "Manage snooze (s)" } else { "Snooze (s)" }
                                aria-label=move || if snoozed_until.get().is_some() { "Manage snooze" } else { "Snooze" }
                                on:click=move |_| super::overlays::open_snooze(app, super::list::ctx().ids_for(id))>{icon("clock")}</button>
                        </Show>
                        <button class="icon-btn hide-mobile" title=move || if in_trash.get() { "Delete forever (#)" } else { "Trash (#)" } aria-label="Trash"
                            on:click=move |_| act_on_open(app, if in_trash.get_untracked() { MessageAction::Delete } else { MessageAction::Trash })>{icon("trash")}</button>
                        <button class="icon-btn" title="Move to… (v)" aria-label="Move" on:click=move |_| {
                            let ids = super::list::ctx().ids_for(id);
                            app.open_overlay(Overlay::Move(ids));
                        }>{icon("move")}</button>
                        {move || if in_spam.get() {
                            view! {
                                <button class="btn ghost sm hide-mobile" title="Not spam" on:click=move |_| act_on_open(app, MessageAction::NotSpam)>{icon("inbox")}"Not spam"</button>
                            }.into_any()
                        } else {
                            view! {
                                <button class="icon-btn hide-mobile" title="Mark as spam (!)" aria-label="Mark as spam" on:click=move |_| act_on_open(app, MessageAction::Spam)>{icon("shield")}</button>
                            }.into_any()
                        }}
                    </div>
                    <div class="bar-group">
                        <button class="icon-btn" class:pin-on=move || flagged.get()
                            title=move || if flagged.get() { "Unpin (p)" } else { "Pin (p)" }
                            aria-label="Pin" aria-pressed=move || flagged.get().to_string()
                            on:click=move |_| act_on_open(app, if flagged.get_untracked() { MessageAction::Unpin } else { MessageAction::Pin })>{icon("pin")}</button>
                        <button class="icon-btn" title="Mark unread (u)" aria-label="Mark unread" on:click=move |_| {
                            act_on_open(app, MessageAction::MarkUnread);
                            if is_narrow() { go_back(); }
                        }>{icon("mail")}</button>
                        <Show when=move || unsub.get().is_some()>
                            <button class="btn ghost sm hide-mobile" disabled=unsubscribe_disabled on:click=run_unsubscribe>{icon("unsubscribe")}{unsubscribe_label}</button>
                        </Show>
                    </div>
                    <div class="bar-spacer"></div>
                    <super::assistant::AssistantToggle />
                    <div class="bar-group hide-mobile">
                        <Show when=move || app.dark.get()>
                            <button type="button" class="icon-btn" class:on=move || light_email.get()
                                title=move || if light_email.get() { "View email in dark theme" } else { "View email on light background" }
                                aria-label="Toggle light email background"
                                aria-pressed=move || light_email.get().to_string()
                                on:click=move |_| light_email.update(|v| *v = !*v)>
                                {move || icon(if light_email.get() { "moon" } else { "sun" })}
                            </button>
                        </Show>
                        <button class="icon-btn" title="Print" aria-label="Print conversation" on:click=move |_| {
                            if let Some(w) = web_sys::window() { let _ = w.print(); }
                        }>{icon("printer")}</button>
                        <button class="icon-btn hide-narrow-reader" title="Reply (r)" aria-label="Reply" on:click=move |_| open_compose_reply(app, ComposeMode::Reply, last_id.get_untracked())>{icon("reply")}</button>
                        <button class="icon-btn hide-narrow-reader" title="Reply all (a)" aria-label="Reply all" on:click=move |_| open_compose_reply(app, ComposeMode::ReplyAll, last_id.get_untracked())>{icon("reply-all")}</button>
                        <button class="icon-btn hide-narrow-reader" title="Forward (f)" aria-label="Forward" on:click=move |_| open_compose_reply(app, ComposeMode::Forward, last_id.get_untracked())>{icon("forward")}</button>
                    </div>
                    <div class="bar-group hide-mobile">
                        <button type="button" class="icon-btn" title="Newer conversation (k)" aria-label="Newer conversation"
                            disabled=move || prev_id.get().is_none()
                            on:click=move |_| open_neighbor(prev_id.get_untracked())>{icon("chevron-up")}</button>
                        <button type="button" class="icon-btn" title="Older conversation (j)" aria-label="Older conversation"
                            disabled=move || next_id.get().is_none()
                            on:click=move |_| open_neighbor(next_id.get_untracked())>{icon("chevron-down")}</button>
                        <button type="button" class="icon-btn" class:on=move || app.reader_fullscreen.get()
                            title=move || if app.reader_fullscreen.get() { "Exit fullscreen (z / Esc)" } else { "Fullscreen reader (z)" }
                            aria-label=move || if app.reader_fullscreen.get() { "Exit fullscreen" } else { "Fullscreen reader" }
                            aria-pressed=move || app.reader_fullscreen.get().to_string()
                            on:click=move |_| app.toggle_fullscreen()>
                            {move || icon(if app.reader_fullscreen.get() { "shrink" } else { "maximize" })}
                        </button>
                    </div>
                </div>
                <div class="reader-scroll" tabindex="-1"
                    on:scroll=move |_| { js::close_message_details(false); }>
                    <header class="reader-head">
                        <h2 class="reader-subject">{move || head.get().map(|h| if h.subject.trim().is_empty() { "(no subject)".to_string() } else { h.subject }).unwrap_or_default()}</h2>
                        <div class="reader-tags">
                            <Show when=move || !app.demo.get()>
                                <super::tags::TagPicker ids=Signal::derive(move || thread.with(|messages| messages.iter().map(|message| message.id).collect()))
                                    show_chips=true expanded=tags_open close_on_open=cat_open />
                            </Show>
                            {move || account.get().map(|a| view! { <span class="tag tag-meta">{dot(a.color.clone())}{a.email.clone()}</span> })}
                            {move || head.get().map(|h| {
                                let (cur_cat, l) = app.settings.with(|settings| {
                                    let grouping = &settings.inbox_grouping;
                                    (grouping.effective(h.category), grouping.name(h.category).to_string())
                                });
                                let c = match cur_cat {
                                    Category::People => "cat-people",
                                    Category::Notification => "cat-notif",
                                    Category::Newsletter => "cat-news",
                                    Category::Unsorted | Category::Custom(_) => "",
                                };
                                view! {
                                    <span class="pop-anchor" on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                                        if ev.key() == "Escape" && cat_open.get_untracked() {
                                            ev.stop_propagation();
                                            cat_open.set(false);
                                            if let Some(trigger) = cat_trigger.get_untracked() {
                                                let _ = trigger.focus();
                                            }
                                        }
                                    }>
                                        <button type="button" node_ref=cat_trigger class=format!("tag tag-cat {c}") title="Change Smart Inbox category"
                                            aria-haspopup="menu" aria-expanded=move || cat_open.get().to_string()
                                            on:click=move |_| {
                                                tags_open.set(false);
                                                cat_open.update(|o| *o = !*o);
                                            }>
                                            <span>{l}</span>{icon("chevron-down")}
                                        </button>
                                        <Show when=move || cat_open.get()>
                                            <div class="menu cat-pop" role="menu">
                                                <div class="menu-title">"Move to category"</div>
                                                {crate::state::category_choices(app).into_iter().map(|(cat, lbl)| {
                                                    let ic = crate::state::category_icon(cat);
                                                    view! {
                                                        <button type="button" role="menuitem" class:on=cat == cur_cat on:click=move |_| {
                                                            let ids = super::list::ctx().ids_for(id);
                                                            sync::act(app, ids, MessageAction::SetCategory { category: cat, remember_sender: cat_remember.get_untracked() });
                                                            cat_open.set(false);
                                                        }>
                                                            {icon(ic)}<span>{lbl}</span>
                                                            {(cat == cur_cat).then(|| icon("check"))}
                                                        </button>
                                                    }
                                                }).collect_view()}
                                                <label class="ctx-remember">
                                                    <input type="checkbox" prop:checked=move || cat_remember.get()
                                                        on:change=move |ev| cat_remember.set(event_target_checked(&ev)) />
                                                    <span>"Always use for this sender"</span>
                                                </label>
                                            </div>
                                        </Show>
                                    </span>
                                }
                            })}
                            {move || {
                                let n = thread.with(|t| t.len());
                                (n > 1).then(|| view! {
                                    <span class="tag tag-meta">{format!("{n} messages")}</span>
                                    {(n > 2).then(|| view! {
                                        <button type="button" class="tag tag-btn" on:click=move |_| {
                                            if all_expanded.get_untracked() {
                                                let keep = last_id.get_untracked();
                                                let mut s = HashSet::new();
                                                s.insert(keep);
                                                expanded.set(s);
                                            } else {
                                                let all: HashSet<MessageId> = thread.with_untracked(|t| t.iter().map(|m| m.id).collect());
                                                expanded.set(all);
                                            }
                                        }>{move || if all_expanded.get() { "Collapse all" } else { "Expand all" }}</button>
                                    })}
                                })
                            }}
                            <Show when=move || unsub.get().is_some()>
                                <button class="tag tag-btn only-mobile" disabled=unsubscribe_disabled on:click=run_unsubscribe>{unsubscribe_label}</button>
                            </Show>
                        </div>
                    </header>
                    <ol class="thread">
                        <For each=move || thread.get() key=|m| (m.id, m.flags.seen, m.flags.flagged, m.flags.draft) let:m>
                            <ThreadMessage m=m.clone() expanded light_email multi=Signal::derive(move || thread.with(|messages| messages.len() > 1)) />
                        </For>
                        <For each=outgoing key=|s| s.request.client_op_id.clone() let:s>
                            <OutgoingMessage send=s />
                        </For>
                    </ol>
                    <div class="reply-row">
                        <button class="btn" on:click=move |_| open_compose_reply(app, ComposeMode::Reply, last_id.get_untracked())>{icon("reply")}"Reply"</button>
                        <button class="btn" on:click=move |_| open_compose_reply(app, ComposeMode::ReplyAll, last_id.get_untracked())>{icon("reply-all")}"Reply all"</button>
                        <button class="btn" on:click=move |_| open_compose_reply(app, ComposeMode::Forward, last_id.get_untracked())>{icon("forward")}"Forward"</button>
                    </div>
                </div>
                <nav class="mobile-actions only-mobile" aria-label="Quick actions">
                    <button aria-label=move || if in_trash.get() { "Delete forever" } else { "Trash" } on:click=move |_| act_on_open(app, if in_trash.get_untracked() { MessageAction::Delete } else { MessageAction::Trash })>{icon("trash")}<span>{move || if in_trash.get() { "Delete" } else { "Trash" }}</span></button>
                    <button aria-label="Reply" class="reply-action" on:click=move |_| open_compose_reply(app, ComposeMode::Reply, last_id.get_untracked())>{icon("reply")}<span>"Reply"</span></button>
                    <button aria-label="Reply all" on:click=move |_| open_compose_reply(app, ComposeMode::ReplyAll, last_id.get_untracked())>{icon("reply-all")}<span>"Reply all"</span></button>
                    <button aria-label="Forward" on:click=move |_| open_compose_reply(app, ComposeMode::Forward, last_id.get_untracked())>{icon("forward")}<span>"Forward"</span></button>
                    <button aria-label=move || if in_archived.get() { "Move to Inbox" } else { "Archive" } on:click=move |_| act_on_open(app, if in_archived.get_untracked() { MessageAction::NotSpam } else { MessageAction::Archive })>{move || icon(if in_archived.get() { "inbox" } else { "archive" })}<span>{move || if in_archived.get() { "Inbox" } else { "Archive" }}</span></button>
                </nav>
            </div>
        </Show>
    }
}

#[component]
fn OutgoingMessage(send: sync::Outgoing) -> impl IntoView {
    let app = app();
    let op = send.request.client_op_id.clone();
    let from = app.account(&send.request.account_id).map(|account| Address {
        name: Some(account.display_name),
        email: account.email,
    }).unwrap_or(Address { name: Some("You".into()), email: String::new() });
    let to = send.request.to.iter().chain(&send.request.cc).chain(&send.request.bcc)
        .map(fmt_addr).collect::<Vec<_>>().join(", ");
    let text = send.request.text.clone();
    let attachments = send.request.attachments.iter().map(|a| a.filename.clone()).collect::<Vec<_>>();
    let expanded = RwSignal::new(true);
    view! {
        <li class="tmsg outgoing-message" class:expanded=move || expanded.get()>
            <div class="tmsg-head-wrap">
                <button type="button" class="tmsg-head" aria-expanded=move || expanded.get().to_string()
                    on:click=move |_| expanded.update(|open| *open = !*open)>
                    <Avatar addr=from.clone() size=36 />
                    <span class="tmsg-who">
                        <span class="tmsg-name">
                            {display_name(&from)}
                            <span class="send-status-slot" role="status">
                                {move || app.outgoing.with(|items| items.iter().find(|s| s.request.client_op_id == op)
                                    .map(|s| view! { <span class="chip send-status">{s.label(app.online.get())}</span> }))}
                            </span>
                        </span>
                        <span class="tmsg-sub">{format!("to {to}")}</span>
                    </span>
                    <time class="tmsg-date">{short_time(send.date)}</time>
                </button>
            </div>
            <Show when=move || expanded.get()>
                <div class="tmsg-body">
                    <PlainBody text=text.clone() />
                    {(!attachments.is_empty()).then(|| view! {
                        <div class="outgoing-attachments">{icon("paperclip")}<span>{attachments.join(", ")}</span></div>
                    })}
                </div>
            </Show>
        </li>
    }
}

#[component]
fn ThreadMessage(m: MessageSummary, expanded: RwSignal<HashSet<MessageId>>, light_email: RwSignal<bool>, multi: Signal<bool>) -> impl IntoView {
    let app = app();
    let id = m.id;
    let is_exp = Memo::new(move |_| expanded.with(|e| e.contains(&id)));
    let details_panel: NodeRef<html::Dl> = NodeRef::new();
    Effect::new(move |_| {
        if let Some(panel) = details_panel.get() {
            js::bind_message_details(&panel);
        }
    });
    let toggle = move |_| {
        expanded.update(|e| {
            if !e.remove(&id) {
                e.insert(id);
            }
        })
    };
    let to_line = {
        let v: Vec<String> = m.to.iter().chain(&m.cc).map(fmt_addr).collect();
        if v.is_empty() { String::new() } else { format!("to {}", v.join(", ")) }
    };
    let date_short = short_time(m.date);
    let date_full = js::fmt_full(m.date as f64);
    let details_id = format!("message-details-{id}");
    let details_controls = details_id.clone();
    let details_date = date_full.clone();
    let snippet = m.snippet.clone();
    let email = m.from.email.clone();
    let from_addr = m.from.clone();
    let sender_name = distinct_address_name(&from_addr);
    let sender_label = sender_name.unwrap_or(&email).to_string();
    let show_sender_email = sender_name.is_some() && !email.is_empty();
    let to_list = m.to.clone();
    let cc_list = m.cc.clone();
    let role = app.folder_role(m.folder_id);
    let is_draft = m.flags.draft || role == FolderRole::Drafts;
    let is_flagged = m.flags.flagged;
    view! {
        <li class="tmsg" class:expanded=move || is_exp.get() class:is-draft=is_draft>
            <div class="tmsg-head-wrap">
                <button type="button" class="tmsg-head" on:click=toggle aria-expanded=move || is_exp.get().to_string()>
                    <Avatar addr=m.from.clone() size=36 />
                    <span class="tmsg-who">
                        <span class="tmsg-name">
                            {sender_label}
                            {show_sender_email.then(|| view! { <span class="tmsg-email">{format!(" <{email}>")}</span> })}
                            {is_draft.then(|| view! { <span class="chip draft">"Draft"</span> })}
                            {(role == FolderRole::Sent && !is_draft).then(|| view! { <span class="chip send-status">"Sent"</span> })}
                        </span>
                        <span class="tmsg-sub">
                            {move || if is_exp.get() { to_line.clone() } else { snippet.clone() }}
                        </span>
                    </span>
                    <time class="tmsg-date" title=date_full.clone()>{date_short}</time>
                </button>
                <Show when=move || is_exp.get()>
                    <button type="button" class="icon-btn sm tmsg-details-toggle"
                        aria-label="Message details" aria-controls=details_controls.clone() aria-expanded="false">
                        {icon("chevron-down")}
                    </button>
                    <div class="tmsg-actions hide-mobile">
                        {if is_draft {
                            view! {
                                <button type="button" class="btn primary sm" on:click=move |ev| { ev.stop_propagation(); open_compose_draft(app, id); }>
                                    {icon("pencil")}"Resume"
                                </button>
                            }.into_any()
                        } else {
                            view! {
                                <button type="button" class="icon-btn sm" class:pin-on=is_flagged
                                    title=if is_flagged { "Unpin message" } else { "Pin message" }
                                    aria-label="Pin message"
                                    on:click=move |ev| {
                                        ev.stop_propagation();
                                        sync::act(app, vec![id], if is_flagged { MessageAction::Unpin } else { MessageAction::Pin });
                                    }>{icon("pin")}</button>
                                <button type="button" class="icon-btn sm" title="Reply to this message" aria-label="Reply"
                                    on:click=move |ev| { ev.stop_propagation(); open_compose_reply(app, ComposeMode::Reply, id); }>{icon("reply")}</button>
                                <button type="button" class="icon-btn sm" title="Reply all" aria-label="Reply all"
                                    on:click=move |ev| { ev.stop_propagation(); open_compose_reply(app, ComposeMode::ReplyAll, id); }>{icon("reply-all")}</button>
                                <button type="button" class="icon-btn sm" title="Forward" aria-label="Forward"
                                    on:click=move |ev| { ev.stop_propagation(); open_compose_reply(app, ComposeMode::Forward, id); }>{icon("forward")}</button>
                            }.into_any()
                        }}
                    </div>
                </Show>
            </div>
            <Show when=move || is_exp.get()>
                <dl class="tmsg-details" id=details_id.clone() node_ref=details_panel>
                    <div>
                        <dt>"From"</dt>
                        <dd>
                            <button type="button" class="detail-addr" title="Click to copy email" on:click={
                                let em = from_addr.email.clone();
                                move |_| {
                                    let em = em.clone();
                                    spawn_local(async move { let _ = js::copy_text(&em).await; app.toast("Copied email address"); });
                                }
                            }>{fmt_addr(&from_addr)}</button>
                        </dd>
                    </div>
                    {(!to_list.is_empty()).then(|| view! {
                        <div><dt>"To"</dt><dd>{to_list.iter().map(fmt_addr).collect::<Vec<_>>().join(", ")}</dd></div>
                    })}
                    {(!cc_list.is_empty()).then(|| view! {
                        <div><dt>"Cc"</dt><dd>{cc_list.iter().map(fmt_addr).collect::<Vec<_>>().join(", ")}</dd></div>
                    })}
                    <div><dt>"Date"</dt><dd>{details_date.clone()}</dd></div>
                </dl>
            </Show>
            <Show when=move || is_exp.get() && multi.get() && !app.demo.get()>
                <div class="thread-mail-tags">
                    <super::tags::TagPicker ids=Signal::derive(move || vec![id]) show_chips=true />
                </div>
            </Show>
            <Show when=move || is_exp.get() && is_draft>
                <div class="draft-banner">
                    {icon("pencil")}
                    <span>"This is an unsent draft."</span>
                    <button type="button" class="btn primary sm" on:click=move |_| open_compose_draft(app, id)>"Resume editing"</button>
                    <button type="button" class="btn ghost sm" on:click=move |_| sync::act(app, vec![id], MessageAction::Delete)>"Discard"</button>
                </div>
            </Show>
            <Show when=move || is_exp.get()>
                <MessageBody id light_email />
            </Show>
        </li>
    }
}

#[component]
fn MessageBody(id: MessageId, light_email: RwSignal<bool>) -> impl IntoView {
    let app = app();
    // Synchronous RAM hit: zero skeleton flash when cached or prefetched from IDB.
    let initial = app.bodies.with_untracked(|b| b.get(&id).cloned());
    let needs_load = initial.is_none();
    let preview = app.sent_previews.with_value(|previews| previews.get(&id).cloned());
    let detail = RwSignal::new(initial);
    let error = RwSignal::new(None::<String>);
    let allow_once = RwSignal::new(false);
    let alive = StoredValue::new(true);
    on_cleanup(move || alive.set_value(false));

    let sent = move || app.messages.with(|messages| messages.get(&id).map(|message| message.folder_id))
        .is_some_and(|folder_id| app.folders.with(|folders| folders.get(&folder_id).is_some_and(|folder| folder.role == FolderRole::Sent)));

    let load = move || {
        error.set(None);
        spawn_local(async move {
            match sync::load_body(app, id).await {
                Ok(d) if alive.try_get_value() == Some(true) => {
                    app.sent_previews.update_value(|previews| { previews.remove(&id); });
                    detail.set(Some(d));
                },
                Err(e) if alive.try_get_value() == Some(true) => error.set(Some(e.message())),
                _ => {}
            }
        });
    };
    if needs_load {
        load();
    }

    view! {
        <div class="tmsg-body">
            <Show when=sent><OpenTrackingStatus id /></Show>
            {move || {
                if let Some(e) = error.get() {
                    return view! {
                        <div class="body-error" role="status">
                            {icon("cloud-off")}<span>{e}</span>
                            <button class="btn sm" on:click=move |_| load()>"Try again"</button>
                        </div>
                    }.into_any();
                }
                let Some(d) = detail.get() else {
                    if let Some(text) = &preview {
                        return view! { <PlainBody text=text.clone() /> }.into_any();
                    }
                    return view! { <div class="skeleton-lines" role="status"><span class="sr-only">"Loading message…"</span><span aria-hidden="true"></span><span aria-hidden="true"></span><span aria-hidden="true"></span><span class="short" aria-hidden="true"></span></div> }.into_any();
                };
                let atts: Vec<Attachment> = d.attachments.iter().filter(|a| !a.inline || a.content_id.is_none()).cloned().collect();
                let has_ics = d.invite.is_some()
                    || d.attachments.iter().any(|a| {
                        a.mime_type == "text/calendar"
                            || a.mime_type == "application/ics"
                            || a.filename.to_ascii_lowercase().ends_with(".ics")
                    });
                let account_email = app
                    .account(&d.summary.account_id)
                    .map(|a| a.email)
                    .unwrap_or_default();
                let body = match d.html.clone() {
                    Some(h) if !h.trim().is_empty() => view! { <HtmlBody id html=h atts=d.attachments.clone() allow_once light_email /> }.into_any(),
                    _ => {
                        let text = d.text.clone().unwrap_or_default();
                        view! { <PlainBody text /> }.into_any()
                    }
                };
                view! {
                    {has_ics.then(|| view! {
                        <CalendarInviteCard id initial=d.invite.clone() account_email=account_email.clone() />
                    })}
                    {body}
                    {(!atts.is_empty()).then(|| view! {
                        <ul class="atts" aria-label="Attachments">
                            {atts.into_iter().map(|a| {
                                let name = a.filename.clone();
                                let part = a.part_id.clone();
                                let ext = name.rsplit('.').next().unwrap_or("").to_uppercase();
                                let ext = if ext.len() > 4 || ext == name.to_uppercase() { "FILE".to_string() } else { ext };
                                view! {
                                    <li>
                                        <button class="att" on:click=move |_| {
                                            let (p, n) = (part.clone(), name.clone());
                                            spawn_local(async move { let _ = js::download_attachment(id as f64, &p, &n).await; });
                                        } title=format!("Download {}", a.filename)>
                                            <span class="att-ext">{ext}</span>
                                            <span class="att-meta"><span class="att-name">{a.filename.clone()}</span><span class="att-size">{fmt_size(a.size)}</span></span>
                                            {icon("download")}
                                        </button>
                                    </li>
                                }
                            }).collect_view()}
                        </ul>
                    })}
                }.into_any()
            }}
        </div>
    }
}

#[component]
fn OpenTrackingStatus(id: MessageId) -> impl IntoView {
    let activity = RwSignal::new(None::<OpenTrackingActivity>);
    let refresh = move || {
        spawn_local(async move {
            let path = format!("/api/messages/{id}/open-tracking");
            if let Ok(current) = crate::api::get::<Option<OpenTrackingActivity>>(&path).await {
                activity.try_set(current);
            }
        });
    };
    refresh();
    if let Ok(timer) = leptos::leptos_dom::helpers::set_interval_with_handle(
        move || {
            if activity.with(|item| item.as_ref().is_some_and(|item| item.first_fetch_at.is_none() || item.expires_at <= js::now() as i64)) {
                refresh();
            }
        },
        std::time::Duration::from_secs(30),
    ) {
        on_cleanup(move || timer.clear());
    }

    view! {
        {move || activity.get().map(|item| {
            let (label, time) = if let Some(time) = item.first_fetch_at {
                ("Possible open", Some(time))
            } else if let Some(time) = item.first_automatic_at {
                ("Image fetched automatically", Some(time))
            } else {
                ("No open activity detected", None)
            };
            view! {
                <div class="message-open-tracking" role="status">
                    {icon("eye")}
                    <div>
                        <div><strong>{label}</strong>{time.map(|time| format!(" · {}", short_time(time)))}</div>
                        <span>"Based on image loads for this message. Privacy features can hide or trigger activity."</span>
                    </div>
                </div>
            }
        })}
    }
}

fn split_plain_links(text: &str) -> Vec<(String, bool)> {
    let mut parts = Vec::new();
    let mut cursor = 0;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let next = rest.find("https://").into_iter().chain(rest.find("http://")).min();
        let Some(offset) = next else {
            parts.push((rest.to_string(), false));
            break;
        };
        if offset > 0 {
            parts.push((rest[..offset].to_string(), false));
        }
        let after = &rest[offset..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
            .unwrap_or(after.len());
        let raw = &after[..end];
        let trimmed = raw.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
        let trailing = &raw[trimmed.len()..];
        if trimmed.len() > "https://".len() {
            parts.push((trimmed.to_string(), true));
            if !trailing.is_empty() {
                parts.push((trailing.to_string(), false));
            }
        } else {
            parts.push((raw.to_string(), false));
        }
        cursor += offset + end;
    }
    parts
}

fn render_plain_runs(text: &str) -> impl IntoView {
    split_plain_links(text)
        .into_iter()
        .map(|(segment, is_url)| {
            if is_url {
                let href = segment.clone();
                view! { <a class="plain-link" href=href target="_blank" rel="noopener noreferrer">{segment}</a> }.into_any()
            } else {
                view! { {segment} }.into_any()
            }
        })
        .collect_view()
}

#[component]
fn PlainBody(text: String) -> impl IntoView {
    // Split off the quoted tail ("On … wrote:" / "> " lines) behind a toggle.
    let lines: Vec<&str> = text.lines().collect();
    let cut = lines
        .iter()
        .position(|l| {
            let t = l.trim();
            t.starts_with('>') || (t.starts_with("On ") && t.ends_with("wrote:")) || t.starts_with("-----Original Message")
        })
        .unwrap_or(lines.len());
    let main = lines[..cut].join("\n").trim_end().to_string();
    let quoted = lines[cut..].join("\n");
    let show = RwSignal::new(false);
    let has_quote = !quoted.trim().is_empty();
    view! {
        <div class="plain">{render_plain_runs(&main)}</div>
        {has_quote.then(|| view! {
            <button type="button" class="quote-toggle" aria-expanded=move || show.get().to_string()
                aria-label=move || if show.get() { "Hide quoted replies" } else { "Show quoted replies" }
                on:click=move |_| show.update(|s| *s = !*s)>
                <span aria-hidden="true">{icon("more")}</span>
            </button>
            <Show when=move || show.get()>
                <div class="plain quoted">{render_plain_runs(&quoted)}</div>
            </Show>
        })}
    }
}

#[component]
fn HtmlBody(id: MessageId, html: String, atts: Vec<Attachment>, allow_once: RwSignal<bool>, light_email: RwSignal<bool>) -> impl IntoView {
    let app = app();
    let frame = NodeRef::<html::Iframe>::new();
    let cid_map: std::collections::HashMap<String, String> = atts
        .iter()
        .filter_map(|a| a.content_id.as_ref().map(|c| (c.trim_matches(|ch| ch == '<' || ch == '>').to_string(), a.part_id.clone())))
        .collect();
    let cid_json = serde_json::to_string(&cid_map).unwrap_or_else(|_| "{}".into());
    let built = Memo::new(move |_| {
        let allow = allow_once.get() || app.settings.with(|s| s.load_remote_images);
        let force_light = light_email.get();
        let dark = app.dark.get() && !force_light;
        let r = js::build_srcdoc(&html, allow, id as f64, dark, &cid_json);
        (
            js::prop(&r, "srcdoc").as_string().unwrap_or_default(),
            js::prop(&r, "remote").as_f64().unwrap_or(0.0) as u32,
            js::prop(&r, "paper").as_bool().unwrap_or(false) || (app.dark.get() && force_light),
        )
    });
    Effect::new(move |_| {
        if let Some(f) = frame.get() {
            js::auto_height(&f);
        }
    });
    view! {
        <Show when=move || built.with(|b| b.1 > 0)>
            <div class="images-bar" role="status">
                {icon("image")}
                <span>"Remote images are hidden to protect your privacy."</span>
                <button class="btn sm" on:click=move |_| allow_once.set(true)>"Load images"</button>
                <a class="link sm" href="#/settings/general">"Always load"</a>
            </div>
        </Show>
        <div class="html-wrap" class:paper=move || built.with(|b| b.2)>
            <iframe node_ref=frame class="html-frame" title="Message content"
                sandbox="allow-same-origin allow-popups allow-popups-to-escape-sandbox"
                referrerpolicy="no-referrer"
                prop:srcdoc=move || built.with(|b| b.0.clone())></iframe>
        </div>
    }
}

const MONTHS_UP: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
const MONTHS_SHORT: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const WEEKDAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

fn invite_date_badge(inv: &CalendarInvite) -> Option<(&'static str, String)> {
    if let Some(ms) = inv.start_ms {
        let p = js::local_parts(ms as f64);
        let m = p.get(1).copied().unwrap_or(0) as usize;
        let d = p.get(2).copied().unwrap_or(0) as u32;
        if (1..=12).contains(&m) && d > 0 {
            return Some((MONTHS_UP[m - 1], d.to_string()));
        }
    }
    if let Some(raw) = inv.start_raw.as_deref() {
        if raw.len() >= 8 {
            let m = raw[4..6].parse::<usize>().ok()?;
            let d = raw[6..8].parse::<u32>().ok()?;
            if (1..=12).contains(&m) && d > 0 {
                return Some((MONTHS_UP[m - 1], d.to_string()));
            }
        }
    }
    None
}

fn fmt_raw_time(raw: &str) -> Option<String> {
    if raw.len() < 15 || raw.as_bytes()[8] != b'T' {
        return None;
    }
    let hh = raw[9..11].parse::<u32>().ok()?;
    let mm = raw[11..13].parse::<u32>().ok()?;
    let (h12, ampm) = match hh {
        0 => (12, "AM"),
        1..=11 => (hh, "AM"),
        12 => (12, "PM"),
        _ => (hh - 12, "PM"),
    };
    Some(format!("{h12}:{mm:02} {ampm}"))
}

fn invite_when(inv: &CalendarInvite) -> String {
    if inv.all_day {
        if let Some(ms) = inv.start_ms {
            return format!("{} · All day", js::fmt_date(ms as f64, false));
        }
        return "All day".to_string();
    }
    if let Some(s_ms) = inv.start_ms {
        let p = js::local_parts(s_ms as f64);
        let wd = p
            .get(5)
            .copied()
            .map(|n| WEEKDAYS_SHORT[(n.rem_euclid(7)) as usize])
            .unwrap_or("");
        let date = js::fmt_date(s_ms as f64, false);
        let start_t = js::fmt_time(s_ms as f64);
        let range = match inv.end_ms {
            Some(e_ms) if e_ms > s_ms => format!("{start_t} – {}", js::fmt_time(e_ms as f64)),
            _ => start_t,
        };
        return if wd.is_empty() {
            format!("{date} · {range}")
        } else {
            format!("{wd}, {date} · {range}")
        };
    }
    if let Some(raw) = inv.start_raw.as_deref() {
        let date = if raw.len() >= 8 {
            match (raw[4..6].parse::<usize>(), raw[6..8].parse::<u32>()) {
                (Ok(m), Ok(d)) if (1..=12).contains(&m) => format!("{} {d}", MONTHS_SHORT[m - 1]),
                _ => String::new(),
            }
        } else {
            String::new()
        };
        let time = match (fmt_raw_time(raw), inv.end_raw.as_deref().and_then(fmt_raw_time)) {
            (Some(s), Some(e)) => format!("{s} – {e}"),
            (Some(s), None) => s,
            _ => String::new(),
        };
        let tz = inv
            .timezone
            .as_deref()
            .filter(|t| !t.is_empty())
            .map(|t| format!(" ({})", t.rsplit('/').next().unwrap_or(t).replace('_', " ")))
            .unwrap_or_default();
        return match (date.is_empty(), time.is_empty()) {
            (false, false) => format!("{date} · {time}{tz}"),
            (false, true) => format!("{date}{tz}"),
            (true, false) => format!("{time}{tz}"),
            (true, true) => String::new(),
        };
    }
    String::new()
}

fn meeting_label(url: &str) -> &'static str {
    let lower = url.to_ascii_lowercase();
    if lower.contains("meet.google.com") {
        "Join Google Meet"
    } else if lower.contains("zoom.us") {
        "Join Zoom"
    } else if lower.contains("teams.microsoft.com") || lower.contains("teams.live.com") {
        "Join Teams"
    } else if lower.contains("webex.com") {
        "Join Webex"
    } else {
        "Join meeting"
    }
}

fn load_saved_rsvp(uid: &str) -> Option<RsvpStatus> {
    if uid.is_empty() {
        return None;
    }
    let raw = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|ls| ls.get_item(&format!("wsRsvp:{uid}")).ok().flatten())?;
    match raw.as_str() {
        "accepted" => Some(RsvpStatus::Accepted),
        "tentative" => Some(RsvpStatus::Tentative),
        "declined" => Some(RsvpStatus::Declined),
        _ => None,
    }
}

fn save_rsvp_local(uid: &str, status: RsvpStatus) {
    if uid.is_empty() {
        return;
    }
    let v = match status {
        RsvpStatus::Accepted => "accepted",
        RsvpStatus::Tentative => "tentative",
        RsvpStatus::Declined => "declined",
        RsvpStatus::NeedsAction => return,
    };
    if let Some(Ok(Some(ls))) = web_sys::window().map(|w| w.local_storage()) {
        let _ = ls.set_item(&format!("wsRsvp:{uid}"), v);
    }
}

#[component]
fn CalendarInviteCard(
    id: MessageId,
    initial: Option<CalendarInvite>,
    account_email: String,
) -> impl IntoView {
    let app = app();
    let invite = RwSignal::new(initial.clone());
    let sending = RwSignal::new(None::<RsvpStatus>);
    let local_status = RwSignal::new(None::<RsvpStatus>);
    let alive = StoredValue::new(true);
    on_cleanup(move || alive.set_value(false));

    if initial.is_none() {
        spawn_local(async move {
            if let Some(inv) = sync::load_invite(app, id).await {
                if alive.try_get_value() == Some(true) {
                    invite.set(Some(inv));
                }
            }
        });
    }

    let acc_email = StoredValue::new(account_email);

    view! {
        {move || {
            let Some(inv) = invite.get() else {
                return ().into_any();
            };
            let current_status = local_status
                .get()
                .or_else(|| {
                    let from_ics = acc_email.with_value(|em| {
                        inv.attendees
                            .iter()
                            .find(|a| a.email.eq_ignore_ascii_case(em))
                            .map(|a| a.status)
                    });
                    match from_ics {
                        Some(s) if s != RsvpStatus::NeedsAction => Some(s),
                        _ => load_saved_rsvp(&inv.uid).or(from_ics),
                    }
                })
                .unwrap_or(RsvpStatus::NeedsAction);
            let badge = invite_date_badge(&inv);
            let when = invite_when(&inv);
            let org = inv.organizer.as_ref().map(display_name);
            let loc = inv.location.as_ref().filter(|l| {
                inv.meeting_url.as_deref() != Some(l.as_str())
            }).cloned();
            let meet_url = inv.meeting_url.clone();
            let uid = inv.uid.clone();
            let part_id = inv.part_id.clone();
            let can_rsvp = !inv.cancelled && inv.method != "REPLY";

            let respond = move |status: RsvpStatus| {
                if sending.get_untracked().is_some() {
                    return;
                }
                let uid = uid.clone();
                let part_id = part_id.clone();
                sending.set(Some(status));
                spawn_local(async move {
                    match sync::send_rsvp(app, id, Some(part_id), status).await {
                        Ok(resp) => {
                            save_rsvp_local(&uid, resp.status);
                            if alive.try_get_value() == Some(true) {
                                local_status.set(Some(resp.status));
                                sending.set(None);
                            }
                            let label = match resp.status {
                                RsvpStatus::Accepted => "Accepted",
                                RsvpStatus::Tentative => "Responded Maybe",
                                RsvpStatus::Declined => "Declined",
                                RsvpStatus::NeedsAction => "Updated",
                            };
                            app.toast_ok(format!("{label} · sent to {}", resp.organizer));
                        }
                        Err(e) => {
                            if alive.try_get_value() == Some(true) {
                                sending.set(None);
                            }
                            app.toast_err(format!("Couldn't send RSVP: {e}"));
                        }
                    }
                });
            };

            let status_prompt = match current_status {
                RsvpStatus::Accepted => "Going",
                RsvpStatus::Tentative => "Maybe",
                RsvpStatus::Declined => "Declined",
                RsvpStatus::NeedsAction => "Going?",
            };

            view! {
                <div class="invite-card" class:cancelled=inv.cancelled role="region" aria-label="Calendar invitation">
                    <div class="invite-top">
                        {match badge {
                            Some((mon, day)) => view! {
                                <div class="invite-cal" aria-hidden="true">
                                    <span class="invite-cal-mon">{mon}</span>
                                    <span class="invite-cal-day">{day}</span>
                                </div>
                            }.into_any(),
                            None => view! {
                                <div class="invite-cal ic-only" aria-hidden="true">{icon("clock")}</div>
                            }.into_any(),
                        }}
                        <div class="invite-info">
                            <div class="invite-title">{inv.summary.clone()}</div>
                            {(!when.is_empty()).then(|| view! {
                                <div class="invite-when">{when}</div>
                            })}
                            {(org.is_some() || loc.is_some()).then(|| view! {
                                <div class="invite-meta">
                                    {org.map(|o| view! { <span>{format!("Organizer: {o}")}</span> })}
                                    {loc.map(|l| view! { <span class="invite-loc">{l}</span> })}
                                </div>
                            })}
                        </div>
                        {meet_url.map(|url| {
                            let label = meeting_label(&url);
                            view! {
                                <a class="btn sm primary invite-join" href=url target="_blank" rel="noopener noreferrer">
                                    {icon("external")}<span>{label}</span>
                                </a>
                            }
                        })}
                    </div>
                    {if inv.cancelled {
                        view! {
                            <div class="invite-foot">
                                <span class="invite-cancelled-badge">{icon("x")}"This event was cancelled"</span>
                            </div>
                        }.into_any()
                    } else if can_rsvp {
                        let r_acc = respond.clone();
                        let r_may = respond.clone();
                        let r_dec = respond;
                        view! {
                            <div class="invite-foot">
                                <span class="invite-prompt">{status_prompt}</span>
                                <div class="invite-rsvp" role="group" aria-label="Respond to invitation">
                                    <button type="button" class="rsvp-btn accept"
                                        class:active=move || sending.get().unwrap_or(current_status) == RsvpStatus::Accepted
                                        aria-pressed=move || (sending.get().unwrap_or(current_status) == RsvpStatus::Accepted).to_string()
                                        disabled=move || sending.get().is_some()
                                        on:click=move |_| r_acc(RsvpStatus::Accepted)>
                                        {icon("check")}
                                        <span>{move || if sending.get() == Some(RsvpStatus::Accepted) { "Sending…" } else { "Accept" }}</span>
                                    </button>
                                    <button type="button" class="rsvp-btn maybe"
                                        class:active=move || sending.get().unwrap_or(current_status) == RsvpStatus::Tentative
                                        aria-pressed=move || (sending.get().unwrap_or(current_status) == RsvpStatus::Tentative).to_string()
                                        disabled=move || sending.get().is_some()
                                        on:click=move |_| r_may(RsvpStatus::Tentative)>
                                        <span>{move || if sending.get() == Some(RsvpStatus::Tentative) { "Sending…" } else { "Maybe" }}</span>
                                    </button>
                                    <button type="button" class="rsvp-btn decline"
                                        class:active=move || sending.get().unwrap_or(current_status) == RsvpStatus::Declined
                                        aria-pressed=move || (sending.get().unwrap_or(current_status) == RsvpStatus::Declined).to_string()
                                        disabled=move || sending.get().is_some()
                                        on:click=move |_| r_dec(RsvpStatus::Declined)>
                                        {icon("x")}
                                        <span>{move || if sending.get() == Some(RsvpStatus::Declined) { "Sending…" } else { "Decline" }}</span>
                                    </button>
                                </div>
                            </div>
                        }.into_any()
                    } else {
                        ().into_any()
                    }}
                </div>
            }.into_any()
        }}
    }
}
