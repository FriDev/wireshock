//! Message list: thread grouping, smart inbox sections, virtualized
//! rendering, swipe actions and pull-to-refresh.
use super::{dot, icon, Avatar};
use crate::router::{self, Mailbox, Route};
use crate::search;
use crate::state::*;
use crate::sync;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::collections::HashMap;
use wasm_bindgen::{closure::Closure, JsCast};
use wireshock_types::*;

pub const SEC_PINNED: u8 = 0;
pub const SEC_PEOPLE: u8 = 1;
pub const SEC_NOTIF: u8 = 2;
pub const SEC_NEWS: u8 = 3;

#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub id: MessageId,
    pub ids: Vec<MessageId>,
    pub account_id: AccountId,
    pub color: String,
    pub from: Address,
    pub who: String,
    pub count: usize,
    pub unread: bool,
    pub flagged: bool,
    pub attach: bool,
    pub draft: bool,
    pub subject: String,
    pub snippet: String,
    pub date: i64,
    pub pending: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Item {
    Header { sec: u8, count: usize, unread: usize, collapsed: bool, preview: String, ids: Vec<MessageId> },
    Row(Row),
}

impl Item {
    pub fn key(&self) -> String {
        match self {
            Item::Header { sec, count, unread, collapsed, .. } => format!("h{sec}:{count}:{unread}:{collapsed}"),
            Item::Row(r) => format!(
                "r{}:{}:{}:{}:{}:{}:{}",
                r.id, r.unread as u8, r.flagged as u8, r.pending as u8, r.count, r.color, r.snippet.len()
            ),
        }
    }
}

const SEARCH_PAGE_SIZE: usize = 20;

#[derive(serde::Deserialize)]
struct SearchPageUpdate {
    #[serde(flatten)]
    update: SearchUpdate,
    next_cursor: Option<String>,
}

#[derive(Clone, Copy)]
pub struct ListCtx {
    pub items: Memo<Vec<Item>>,
    pub mailbox: Memo<Mailbox>,
    pub query: Memo<String>,
    search_request: Memo<Option<String>>,
    search_state: Memo<SearchState>,
    retry_search: RwSignal<u32>,
    next_search_page: RwSignal<Option<String>>,
    requested_search_page: RwSignal<Option<String>>,
    loading_search_page: RwSignal<bool>,
    failed_search_page: RwSignal<bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum SearchState {
    #[default]
    Preview,
    Loading(Vec<MessageId>),
    Offline,
    Failed(Vec<MessageId>),
    Complete { ids: Vec<MessageId>, incomplete: bool },
}

impl ListCtx {
    fn load_search_page(&self) {
        if !self.loading_search_page.get_untracked() && self.requested_search_page.get_untracked().is_none() {
            if let Some(cursor) = self.next_search_page.get_untracked() {
                self.requested_search_page.set(Some(cursor));
            }
        }
    }

    pub fn rows(&self) -> Vec<Row> {
        self.items.with_untracked(|it| it.iter().filter_map(|i| if let Item::Row(r) = i { Some(r.clone()) } else { None }).collect())
    }
    /// Ids represented by the list row containing `id` (the whole conversation in this view).
    pub fn ids_for(&self, id: MessageId) -> Vec<MessageId> {
        self.items.with_untracked(|it| {
            it.iter()
                .find_map(|i| match i {
                    Item::Row(r) if r.id == id || r.ids.contains(&id) => Some(r.ids.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| vec![id])
        })
    }
    /// Row id after (or before, at the end) the row containing `id`.
    pub fn neighbor(&self, id: MessageId, delta: i32) -> Option<MessageId> {
        let rows = self.rows();
        let idx = rows.iter().position(|r| r.id == id || r.ids.contains(&id));
        match idx {
            None => rows.first().map(|r| r.id),
            Some(i) => {
                let j = i as i32 + delta;
                if j >= 0 && (j as usize) < rows.len() {
                    Some(rows[j as usize].id)
                } else {
                    None
                }
            }
        }
    }
}

thread_local! {
    static CTX: std::cell::Cell<Option<ListCtx>> = const { std::cell::Cell::new(None) };
}

/// List context, also reachable from global event handlers (no reactive owner).
pub fn ctx() -> ListCtx {
    use_context::<ListCtx>().or_else(|| CTX.with(|c| c.get())).expect("list context")
}

pub fn new_ctx(app: App) -> ListCtx {
    let mailbox = Memo::new(move |_| match app.route.get() {
        Route::Mail { mailbox, .. } => mailbox,
        _ => Mailbox::All,
    });
    let query = Memo::new(move |_| app.search.with(|s| s.trim().to_string()));
    let search_request = Memo::new(move |_| match mailbox.get() {
        Mailbox::Search(submitted) if !submitted.is_empty() && query.get() == submitted => Some(submitted),
        _ => None,
    });
    let retry_search = RwSignal::new(0);
    let response = RwSignal::new(None::<(String, u32, SearchState)>);
    let generation = StoredValue::new(0u64);
    let active_search = StoredValue::new_local(None::<web_sys::AbortController>);
    let next_search_page = RwSignal::new(None::<String>);
    let requested_search_page = RwSignal::new(None::<String>);
    let loading_search_page = RwSignal::new(false);
    let failed_search_page = RwSignal::new(false);
    let search_state = Memo::new(move |_| {
        let Some(q) = search_request.get() else { return SearchState::Preview };
        let attempt = retry_search.get();
        response.with(|r| match r {
            Some((key, version, state)) if *key == q && *version == attempt => state.clone(),
            _ if !app.online.get() => SearchState::Offline,
            _ => SearchState::Loading(vec![]),
        })
    });
    Effect::new(move |_| {
        let request = search_request.get();
        let online = app.online.get();
        let attempt = retry_search.get();
        let page = requested_search_page.get();
        let matching = response.with_untracked(|r| r.as_ref()
            .filter(|(key, version, _)| request.as_ref() == Some(key) && attempt == *version)
            .map(|(_, _, state)| state.clone()));
        // Connectivity updates are independent of search submissions and page requests.
        if matching.is_some() && page.is_none() {
            return;
        }
        if page.is_some() {
            requested_search_page.set(None);
        }
        let continuation = match (matching, page) {
            (Some(SearchState::Complete { ids, incomplete }), Some(cursor)) if online => Some((ids, incomplete, cursor)),
            (Some(_), _) => return,
            _ => None,
        };
        let loading_more = continuation.is_some();
        loading_search_page.set(loading_more);
        failed_search_page.set(false);
        if !loading_more {
            response.set(None);
            next_search_page.set(None);
        }
        let request_id = generation.get_value().wrapping_add(1);
        generation.set_value(request_id);
        if let Some(previous) = active_search.get_value() {
            previous.abort();
        }
        if let Some(q) = request.filter(|_| online) {
            let Ok(controller) = web_sys::AbortController::new() else {
                loading_search_page.set(false);
                if loading_more {
                    failed_search_page.set(true);
                } else {
                    response.set(Some((q, attempt, SearchState::Failed(vec![]))));
                }
                return;
            };
            active_search.set_value(Some(controller.clone()));
            if !loading_more {
                response.set(Some((q.clone(), attempt, SearchState::Loading(vec![]))));
            }
            spawn_local(async move {
                let current = || generation.try_get_value() == Some(request_id)
                    && retry_search.get_untracked() == attempt
                    && search_request.get_untracked().as_ref() == Some(&q);
                let update_query = q.clone();
                let mut path = format!("/api/search?q={}&limit={SEARCH_PAGE_SIZE}&scope=server&stream=1&paged=1", crate::api::enc(&q));
                let (previous, was_incomplete) = match continuation {
                    Some((ids, incomplete, cursor)) => {
                        path.push_str(&format!("&cursor={}", crate::api::enc(&cursor)));
                        (ids, incomplete)
                    }
                    None => (Vec::new(), false),
                };
                let callback = Closure::new(move |line: String| {
                    if generation.try_get_value() != Some(request_id)
                        || retry_search.get_untracked() != attempt
                        || search_request.get_untracked().as_ref() != Some(&update_query)
                    {
                        return;
                    }
                    let Ok(SearchPageUpdate { update, next_cursor }) = serde_json::from_str(&line) else { return };
                    let mut ids = previous.clone();
                    let mut seen: std::collections::HashSet<_> = ids.iter().copied().collect();
                    ids.extend(update.results.messages.iter().map(|m| m.id).filter(|id| seen.insert(*id)));
                    app.messages.update(|map| {
                        for mut m in update.results.messages {
                            if let Some(existing) = map.get(&m.id) {
                                if app.pending.with_untracked(|pending| pending.contains_key(&m.id)) {
                                    m.flags = existing.flags;
                                }
                            }
                            map.insert(m.id, m);
                        }
                    });
                    if update.done {
                        next_search_page.set(next_cursor);
                        loading_search_page.set(false);
                    }
                    let state = if update.done || loading_more {
                        SearchState::Complete { ids, incomplete: was_incomplete || update.results.incomplete }
                    } else {
                        SearchState::Loading(ids)
                    };
                    response.set(Some((update_query.clone(), attempt, state)));
                });
                let _ = crate::js::stream_search(&path, &controller, &callback).await;
                if current() {
                    active_search.set_value(None);
                    if loading_more && loading_search_page.get_untracked() {
                        loading_search_page.set(false);
                        failed_search_page.set(true);
                    }
                    if let SearchState::Loading(ids) = search_state.get_untracked() {
                        response.set(Some((q, attempt, SearchState::Failed(ids))));
                    }
                }
            });
        } else {
            active_search.set_value(None);
        }
    });
    let items = Memo::new(move |_| compute(app, &mailbox.get(), &query.get(), &search_state.get()));
    let c = ListCtx {
        items, mailbox, query, search_request, search_state, retry_search,
        next_search_page, requested_search_page, loading_search_page, failed_search_page,
    };
    CTX.with(|x| x.set(Some(c)));
    c
}

fn section_of(m: &MessageSummary) -> u8 {
    match m.category {
        Category::People => SEC_PEOPLE,
        Category::Notification => SEC_NOTIF,
        Category::Newsletter => SEC_NEWS,
    }
}

fn compute(app: App, mailbox: &Mailbox, query: &str, state: &SearchState) -> Vec<Item> {
    let settings = app.settings.get();
    let collapsed = app.collapsed.get();
    let pending = app.pending.get();
    let colors: HashMap<AccountId, String> = app.accounts.with(|a| a.iter().map(|x| (x.id.clone(), x.color.clone())).collect());
    let roles: HashMap<FolderId, (FolderRole, AccountId)> =
        app.folders.with(|f| f.values().map(|x| (x.id, (x.role, x.account_id.clone()))).collect());
    let q = search::parse(query);
    let searching = !query.is_empty();
    let role_of = |fid: FolderId| roles.get(&fid).map(|r| r.0).unwrap_or(FolderRole::Other);

    let include = |m: &MessageSummary| -> bool {
        let role = role_of(m.folder_id);
        if searching {
            if matches!(role, FolderRole::Trash | FolderRole::Spam) {
                return false;
            }
            return match state {
                SearchState::Complete { ids, .. } | SearchState::Loading(ids) => ids.contains(&m.id),
                SearchState::Failed(ids) => ids.contains(&m.id) || (!q.is_empty() && q.matches(m)),
                _ => !q.is_empty() && q.matches(m),
            };
        }
        if m.search_only {
            return false;
        }
        match mailbox {
            Mailbox::All => role == FolderRole::Inbox,
            Mailbox::Pinned => m.flags.flagged && !matches!(role, FolderRole::Trash | FolderRole::Spam),
            Mailbox::Role(r) => {
                role == *r || (*r == FolderRole::Archive && role == FolderRole::All)
            }
            Mailbox::Account(a) => role == FolderRole::Inbox && &m.account_id == a,
            Mailbox::Folder(f) => m.folder_id == *f,
            Mailbox::Search(_) => false,
        }
    };

    // Group into conversations (per account + thread), newest first.
    let group = !matches!(mailbox, Mailbox::Role(FolderRole::Drafts));
    let mut threads: HashMap<(AccountId, String), Vec<&MessageSummary>> = HashMap::new();
    let mut singles: Vec<Vec<&MessageSummary>> = vec![];
    let msgs = app.messages.read();
    for m in msgs.values() {
        if !include(m) {
            continue;
        }
        if group {
            threads.entry((m.account_id.clone(), m.thread_id.clone())).or_default().push(m);
        } else {
            singles.push(vec![m]);
        }
    }
    let mut convs: Vec<Vec<&MessageSummary>> = threads.into_values().collect();
    convs.extend(singles);
    let mut rows: Vec<(u8, Row)> = convs
        .into_iter()
        .map(|mut v| {
            v.sort_by_key(|m| std::cmp::Reverse(m.date));
            let latest = v[0];
            // Show the latest incoming sender where possible.
            let mut names: Vec<String> = vec![];
            for m in v.iter().rev() {
                let n = first_name(&m.from);
                if !names.contains(&n) {
                    names.push(n);
                }
            }
            let who = if v.len() > 1 && names.len() > 1 {
                let tail: Vec<String> = names.iter().rev().take(3).cloned().collect();
                tail.into_iter().rev().collect::<Vec<_>>().join(", ")
            } else if matches!(mailbox, Mailbox::Role(FolderRole::Sent | FolderRole::Drafts)) {
                latest.to.first().map(|a| format!("To: {}", display_name(a))).unwrap_or_else(|| "(no recipients)".into())
            } else {
                display_name(&latest.from)
            };
            let sec = section_of(latest);
            let ids: Vec<MessageId> = v.iter().map(|m| m.id).collect();
            let row = Row {
                id: latest.id,
                pending: ids.iter().any(|i| pending.contains_key(i)),
                ids,
                account_id: latest.account_id.clone(),
                color: colors.get(&latest.account_id).cloned().unwrap_or_else(|| "#1D6BF3".into()),
                from: latest.from.clone(),
                who,
                count: v.len(),
                unread: v.iter().any(|m| !m.flags.seen),
                flagged: v.iter().any(|m| m.flags.flagged),
                attach: v.iter().any(|m| m.has_attachments),
                draft: latest.flags.draft,
                subject: if latest.subject.trim().is_empty() { "(no subject)".into() } else { latest.subject.clone() },
                snippet: latest.snippet.clone(),
                date: latest.date,
            };
            (sec, row)
        })
        .collect();
    drop(msgs);
    rows.sort_by_key(|(_, r)| std::cmp::Reverse(r.date));

    let smart = settings.smart_inbox && !searching && matches!(mailbox, Mailbox::All | Mailbox::Account(_));
    if !smart {
        return rows.into_iter().map(|(_, r)| Item::Row(r)).collect();
    }
    let mut out = vec![];
    let mut buckets: [Vec<Row>; 4] = Default::default();
    for (sec, r) in rows {
        let s = if r.flagged { SEC_PINNED } else { sec };
        buckets[s as usize].push(r);
    }
    for (sec, rows) in buckets.into_iter().enumerate() {
        if rows.is_empty() {
            continue;
        }
        let sec = sec as u8;
        let is_collapsed = collapsed.contains(&sec);
        let unread = rows.iter().filter(|r| r.unread).count();
        let mut preview: Vec<String> = vec![];
        for r in rows.iter() {
            let n = display_name(&r.from);
            if !preview.contains(&n) {
                preview.push(n);
            }
            if preview.len() >= 4 {
                break;
            }
        }
        let ids: Vec<MessageId> = rows.iter().flat_map(|r| r.ids.clone()).collect();
        out.push(Item::Header { sec, count: rows.len(), unread, collapsed: is_collapsed, preview: preview.join(", "), ids });
        if !is_collapsed {
            out.extend(rows.into_iter().map(Item::Row));
        }
    }
    out
}

pub fn mailbox_title(app: App, m: &Mailbox) -> String {
    match m {
        Mailbox::All => "All inboxes".into(),
        Mailbox::Pinned => "Pinned".into(),
        Mailbox::Role(r) => role_label(*r).into(),
        Mailbox::Account(a) => app
            .accounts
            .with(|l| l.iter().find(|x| &x.id == a).map(|x| if x.display_name.is_empty() { x.email.clone() } else { x.display_name.clone() }))
            .unwrap_or_else(|| "Inbox".into()),
        Mailbox::Folder(f) => app.folders.with(|l| l.get(f).map(|x| x.name.clone())).unwrap_or_else(|| "Folder".into()),
        Mailbox::Search(_) => "Search".into(),
    }
}

fn sec_label(sec: u8) -> (&'static str, &'static str) {
    match sec {
        SEC_PINNED => ("Pinned", "pin"),
        SEC_PEOPLE => ("People", "users"),
        SEC_NOTIF => ("Notifications", "bell"),
        _ => ("Newsletters", "news"),
    }
}

// ---------------------------------------------------------------------------
// Components
// ---------------------------------------------------------------------------

#[component]
pub fn MailList() -> impl IntoView {
    let app = app();
    let ctx = expect_context::<ListCtx>();
    let title = Memo::new(move |_| {
        if !ctx.query.get().is_empty() {
            "Search".to_string()
        } else {
            mailbox_title(app, &ctx.mailbox.get())
        }
    });
    let unread = Memo::new(move |_| ctx.items.with(|it| it.iter().filter(|i| matches!(i, Item::Row(r) if r.unread)).count()));
    let search_open = RwSignal::new(false);
    let search_ref = NodeRef::<html::Input>::new();

    let reauth = Memo::new(move |_| {
        let mb = ctx.mailbox.get();
        app.accounts.with(|a| {
            a.iter()
                .filter(|x| matches!(x.status, AccountStatus::AuthError { .. }))
                .filter(|x| match &mb {
                    Mailbox::Account(id) => &x.id == id,
                    _ => true,
                })
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    let on_search_input = move |ev: leptos::ev::Event| app.search.set(event_target_value(&ev));
    let on_search_key = move |ev: leptos::ev::KeyboardEvent| {
        if ev.key() == "Escape" {
            app.clear_search();
            search_open.set(false);
            if let Some(el) = search_ref.get() {
                let _ = el.blur();
            }
        } else if ev.key() == "Enter" && !ev.is_composing() {
            ev.prevent_default();
            let q = app.search.get_untracked();
            if !q.trim().is_empty() {
                let q = q.trim().to_string();
                if ctx.search_request.get_untracked().as_ref() == Some(&q) {
                    if !matches!(ctx.search_state.get_untracked(), SearchState::Loading(_)) {
                        ctx.retry_search.update(|attempt| *attempt = attempt.wrapping_add(1));
                    }
                } else {
                    app.navigate(Route::Mail { mailbox: Mailbox::Search(q), open: None });
                }
            }
        }
    };

    view! {
        <section class="pane list-pane" aria-label="Messages">
            <header class="list-head">
                <div class="list-head-row">
                    <button class="icon-btn only-mobile-tablet" aria-label="Open navigation" on:click=move |_| app.drawer.set(true)>
                        {icon("menu")}
                    </button>
                    <div class="list-title">
                        <h1>{move || title.get()}</h1>
                        <span class="list-sub">
                            {move || {
                                let n = unread.get();
                                if app.syncing.get() { "Syncing…".to_string() }
                                else if n == 0 { String::new() }
                                else { format!("{n} unread") }
                            }}
                        </span>
                    </div>
                    <button class="icon-btn only-mobile" aria-label="Search" on:click=move |_| {
                        search_open.set(true);
                        if let Some(el) = search_ref.get() { let _ = el.focus(); }
                    }>{icon("search")}</button>
                    <button class="icon-btn hide-mobile" aria-label="Refresh" title="Refresh" class:spin=move || app.syncing.get()
                        on:click=move |_| sync::sync_now(app)>{icon("refresh")}</button>
                </div>
                <div class="search" class:open=move || search_open.get() || !app.search.get().is_empty() role="search">
                    {icon("search")}
                    <input node_ref=search_ref id="search" type="search" placeholder="Search mail   from: is:unread has:attachment"
                        aria-label="Search mail" enterkeyhint="search" autocomplete="off" spellcheck="false"
                        prop:value=move || app.search.get()
                        on:input=on_search_input on:keydown=on_search_key
                        on:blur=move |_| if app.search.get_untracked().is_empty() { search_open.set(false) } />
                    <Show when=move || !app.search.get().is_empty()>
                        <button class="icon-btn sm" aria-label="Clear search" on:click=move |_| app.clear_search()>{icon("x")}</button>
                    </Show>
                </div>
            </header>
            <div role="status">
                {move || match ctx.search_state.get() {
                    SearchState::Loading(ids) => view! {
                        <div class="banner"><span class="search-spinner spin" aria-hidden="true">{icon("refresh")}</span>
                            <span>{if ids.is_empty() { "Searching mail servers…" } else { "Searching for more matches…" }}</span></div>
                    }.into_any(),
                    SearchState::Failed(_) | SearchState::Complete { incomplete: true, .. } => {
                        view! {
                            <div class="banner warn">{icon("alert")}
                                <span>"Search ended early. Results may be missing."</span>
                                <button class="btn sm" on:click=move |_| ctx.retry_search.update(|n| *n = n.wrapping_add(1))>"Retry"</button>
                            </div>
                        }.into_any()
                    },
                    _ => ().into_any(),
                }}
            </div>
            <Show when=move || !app.online.get()>
                <div class="banner offline" role="status">
                    {icon("cloud-off")}
                    <span>"You're offline. Reading from this device"
                        {move || { let n = app.outbox_count.get(); if n > 0 { format!(" · {n} change{} queued", if n == 1 { "" } else { "s" }) } else { String::new() } }}
                    </span>
                </div>
            </Show>
            <For each=move || reauth.get() key=|a| a.id.clone() let:acc>
                <ReauthBanner acc=acc />
            </For>
            <Show when=move || ctx.mailbox.get() == Mailbox::Role(FolderRole::Drafts) && ctx.query.get().is_empty()>
                <LocalDrafts />
            </Show>
            <VirtualList />
        </section>
    }
}

#[component]
fn LocalDrafts() -> impl IntoView {
    let app = app();
    let drafts = RwSignal::new(Vec::<sync::LocalDraft>::new());
    Effect::new(move |_| {
        app.compose.track();
        spawn_local(async move { drafts.set(sync::drafts_all().await) });
    });
    view! {
        <Show when=move || !drafts.get().is_empty()>
            <div class="local-drafts">
                <div class="ld-head">{icon("pencil")}"On this device"</div>
                <For each=move || drafts.get() key=|d| (d.id.clone(), d.updated_at as i64) let:d>
                    {
                        let d2 = d.clone();
                        let id = d.id.clone();
                        let to = d.to.iter().map(display_name).collect::<Vec<_>>().join(", ");
                        view! {
                            <div class="ld-item">
                                <button class="ld-open" on:click=move |_| {
                                    let d = d2.clone();
                                    let mut c = ComposeInit::blank();
                                    c.account_id = d.account_id; c.to = d.to; c.cc = d.cc; c.bcc = d.bcc; c.subject = d.subject;
                                    c.html = d.html; c.reply_to_id = d.reply_to_id; c.forward_of_id = d.forward_of_id; c.draft_id = Some(d.id);
                                    app.compose.set(Some(c));
                                }>
                                    <span class="ld-subj">{if d.subject.trim().is_empty() { "(no subject)".to_string() } else { d.subject.clone() }}</span>
                                    <span class="ld-to">{if to.is_empty() { "No recipients yet".to_string() } else { format!("To {to}") }}" · "{short_time(d.updated_at as i64)}</span>
                                </button>
                                <button class="icon-btn sm" aria-label="Discard draft" on:click=move |_| {
                                    let id = id.clone();
                                    spawn_local(async move { sync::draft_delete(&id).await; drafts.set(sync::drafts_all().await); });
                                }>{icon("trash")}</button>
                            </div>
                        }
                    }
                </For>
            </div>
        </Show>
    }
}

#[component]
fn ReauthBanner(acc: Account) -> impl IntoView {
    let app = app();
    let id = acc.id.clone();
    let busy = RwSignal::new(false);
    let reconnect = move |_| {
        let id = id.clone();
        busy.set(true);
        spawn_local(async move {
            match crate::api::post::<_, CreateAccountResponse>(&format!("/api/accounts/{}/reauth", crate::api::enc(&id)), &serde_json::json!({})).await {
                Ok(r) => match r.authorize_url {
                    Some(u) => {
                        if let Some(w) = web_sys::window() {
                            let _ = w.location().set_href(&u);
                        }
                    }
                    None => app.navigate(Route::Settings(format!("account-{id}"))),
                },
                Err(e) => app.toast_err(e.message()),
            }
            busy.set(false);
        });
    };
    let msg = match &acc.status {
        AccountStatus::AuthError { message } => message.clone(),
        _ => String::new(),
    };
    view! {
        <div class="banner warn" role="alert">
            {icon("alert")}
            <span><strong>{acc.email.clone()}</strong>" needs to be reconnected. "{msg}</span>
            <button class="btn sm" disabled=move || busy.get() on:click=reconnect>"Reconnect"</button>
        </div>
    }
}

#[component]
fn VirtualList() -> impl IntoView {
    let app = app();
    let ctx = expect_context::<ListCtx>();
    let scroller = NodeRef::<html::Div>::new();
    let scroll_top = RwSignal::new(0.0f64);
    let viewport = RwSignal::new(900.0f64);
    let pull = RwSignal::new(0.0f64);
    let pull_start = StoredValue::new(None::<f64>);
    let refreshing = RwSignal::new(false);

    let row_h = Memo::new(move |_| if app.settings.with(|s| s.density == Density::Compact) { 64.0 } else { 92.0 });
    const HEAD_H: f64 = 48.0;
    let offsets = Memo::new(move |_| {
        let rh = row_h.get();
        ctx.items.with(|it| {
            let mut o = Vec::with_capacity(it.len() + 1);
            let mut y = 0.0;
            o.push(0.0);
            for i in it {
                y += match i {
                    Item::Header { .. } => HEAD_H,
                    Item::Row(_) => rh,
                };
                o.push(y);
            }
            o
        })
    });
    let range = Memo::new(move |_| {
        let top = scroll_top.get();
        let h = viewport.get();
        offsets.with(|o| {
            let n = o.len().saturating_sub(1);
            let start_px = (top - 400.0).max(0.0);
            let end_px = top + h + 600.0;
            let s = o.partition_point(|&y| y <= start_px).saturating_sub(1);
            let e = o.partition_point(|&y| y < end_px).min(n);
            (s.min(n), e)
        })
    });
    let visible = Memo::new(move |_| {
        let (s, e) = range.get();
        ctx.items.with(|it| offsets.with(|o| (s..e.min(it.len())).map(|i| (o[i], it[i].clone())).collect::<Vec<_>>()))
    });
    let total = Memo::new(move |_| offsets.with(|o| *o.last().unwrap_or(&0.0)));

    let measure = move || {
        if let Some(el) = scroller.get_untracked() {
            viewport.set(el.client_height() as f64);
        }
    };
    Effect::new(move |_| {
        if scroller.get().is_some() {
            measure();
        }
    });
    let _ = window_event_listener(leptos::ev::resize, move |_| measure());

    // Reset scroll when the mailbox changes.
    Effect::new(move |prev: Option<Mailbox>| {
        let mb = ctx.mailbox.get();
        if prev.as_ref().is_some_and(|p| p != &mb) {
            if let Some(el) = scroller.get_untracked() {
                el.set_scroll_top(0);
                scroll_top.set(0.0);
            }
        }
        mb
    });

    // Keep the open row visible (keyboard navigation).
    Effect::new(move |_| {
        let open = match app.route.get() {
            Route::Mail { open: Some(id), .. } => id,
            _ => return,
        };
        let Some(el) = scroller.get_untracked() else { return };
        let idx = ctx.items.with_untracked(|it| it.iter().position(|i| matches!(i, Item::Row(r) if r.id == open || r.ids.contains(&open))));
        if let Some(i) = idx {
            let (y0, y1) = offsets.with_untracked(|o| (o[i], o[i + 1]));
            let top = el.scroll_top() as f64;
            let h = el.client_height() as f64;
            if y0 < top {
                el.set_scroll_top(y0 as i32);
            } else if y1 > top + h {
                el.set_scroll_top((y1 - h) as i32);
            }
        }
    });

    // Older mail paging when the end is reached.
    Effect::new(move |_| {
        let (_, e) = range.get();
        let n = ctx.items.with(|it| it.len());
        if n == 0 || e < n || !ctx.query.get_untracked().is_empty() {
            return;
        }
        let mb = ctx.mailbox.get_untracked();
        let q = match &mb {
            Mailbox::All => "view=unified_inbox".to_string(),
            Mailbox::Pinned => "view=pinned".to_string(),
            Mailbox::Folder(f) => format!("folder_id={f}"),
            Mailbox::Account(a) => match app.role_folder(a, FolderRole::Inbox) {
                Some(f) => format!("folder_id={f}"),
                None => return,
            },
            _ => return,
        };
        let key = router::mailbox_path(&mb);
        let exhausted = app.older.with_untracked(|o| matches!(o.get(&key), Some(None)));
        if exhausted || !app.online.get_untracked() {
            return;
        }
        let oldest = app.older.with_untracked(|o| o.get(&key).cloned().flatten()).unwrap_or_else(|| {
            ctx.items.with_untracked(|it| it.iter().filter_map(|i| if let Item::Row(r) = i { Some(r.date) } else { None }).min().unwrap_or(0))
        });
        spawn_local(sync::load_older(app, key, q, oldest));
    });

    let on_scroll = move |_| {
        if let Some(el) = scroller.get_untracked() {
            let top = el.scroll_top() as f64;
            scroll_top.set(top);
            let bottom = top + el.client_height() as f64;
            if top > 0.0 && total.get_untracked() - bottom <= 240.0
                && app.online.get_untracked() && !ctx.failed_search_page.get_untracked()
            {
                ctx.load_search_page();
            }
        }
    };
    let on_touch_start = move |ev: leptos::ev::TouchEvent| {
        let at_top = scroller.get_untracked().map(|e| e.scroll_top() <= 0).unwrap_or(false);
        if at_top {
            if let Some(t) = ev.touches().get(0) {
                pull_start.set_value(Some(t.client_y() as f64));
            }
        }
    };
    let on_touch_move = move |ev: leptos::ev::TouchEvent| {
        if let (Some(y0), Some(t)) = (pull_start.get_value(), ev.touches().get(0)) {
            let dy = t.client_y() as f64 - y0;
            if dy > 0.0 {
                pull.set((dy * 0.45).min(96.0));
            } else {
                pull.set(0.0);
            }
        }
    };
    let on_touch_end = move |_| {
        if pull.get_untracked() > 64.0 {
            refreshing.set(true);
            crate::js::vibrate(8);
            sync::sync_now(app);
            set_timeout(move || refreshing.set(false), std::time::Duration::from_millis(900));
        }
        pull.set(0.0);
        pull_start.set_value(None);
    };

    let empty = Memo::new(move |_| ctx.items.with(|i| i.is_empty()));

    view! {
        <div class="ptr" style:height=move || format!("{}px", if refreshing.get() { 56.0 } else { pull.get() })
             class:armed={move || pull.get() > 64.0 || refreshing.get()} aria-hidden="true">
            <span class="ptr-icon" class:spin=move || refreshing.get()
                  style:transform=move || format!("rotate({}deg)", pull.get() * 3.0)>{icon("refresh")}</span>
        </div>
        <div class="scroller" node_ref=scroller on:scroll=on_scroll
             on:touchstart=on_touch_start on:touchmove=on_touch_move on:touchend=on_touch_end
             role="list" aria-label="Conversations" tabindex="-1">
            <Show when=move || empty.get() && !matches!(ctx.search_state.get(), SearchState::Loading(_)) fallback=|| ()>
                <EmptyState />
            </Show>
            <div class="vlist" style:height=move || format!("{}px", total.get())>
                <For each=move || visible.get() key=|(top, it)| format!("{top}:{}", it.key()) let:entry>
                    {
                        let (top, item) = entry;
                        match item {
                            Item::Header { sec, count, unread, collapsed, preview, ids } =>
                                view! { <SectionHeader top sec count unread collapsed preview ids /> }.into_any(),
                            Item::Row(r) => view! { <MessageRow top row=r /> }.into_any(),
                        }
                    }
                </For>
            </div>
            <Show when=move || ctx.loading_search_page.get()>
                <div class="list-foot" role="status">"Loading more matches…"</div>
            </Show>
            <Show when=move || ctx.next_search_page.with(|cursor| cursor.is_some()) && !ctx.loading_search_page.get()>
                <div class="list-foot">
                    <button class="btn sm" disabled=move || !app.online.get()
                        on:click=move |_| ctx.load_search_page()>
                        {move || if ctx.failed_search_page.get() { "Retry loading more matches" } else { "Load more matches" }}
                    </button>
                </div>
            </Show>
            <Show when=move || app.loading_older.get()>
                <div class="list-foot">"Loading older messages…"</div>
            </Show>
        </div>
    }
}

#[component]
fn EmptyState() -> impl IntoView {
    let app = app();
    let ctx = expect_context::<ListCtx>();
    view! {
        <div class="empty">
            {move || {
                let q = ctx.query.get();
                if app.accounts.with(|a| a.is_empty()) {
                    view! {
                        <div class="empty-mark">{super::logo("empty-logo")}</div>
                        <h2>"Add your first account"</h2>
                        <p>"Bring Gmail, iCloud, Outlook or any IMAP mailbox. Everything lands in one calm inbox."</p>
                        <a class="btn primary" href="#/add-account">{icon("plus")}"Add account"</a>
                    }.into_any()
                } else if !q.is_empty() {
                    view! {
                        <div class="empty-mark muted">{icon("search")}</div>
                        {match ctx.search_state.get() {
                            SearchState::Preview => view! { <h2>"Search your mail"</h2><p>"Press Enter to search mail servers."</p> }.into_any(),
                            SearchState::Offline | SearchState::Failed(_) | SearchState::Complete { incomplete: true, .. } =>
                                view! { <h2>"No available matches"</h2><p>"Server search could not finish for “"{q}"”."</p> }.into_any(),
                            SearchState::Complete { .. } if ctx.next_search_page.with(|cursor| cursor.is_some()) =>
                                view! { <h2>"More mail to search"</h2> }.into_any(),
                            SearchState::Complete { .. } =>
                                view! { <h2>"No matches"</h2><p>"No mail matches “"{q}"”."</p> }.into_any(),
                            SearchState::Loading(_) => ().into_any(),
                        }}
                    }.into_any()
                } else {
                    let all_caught_up = matches!(ctx.mailbox.get(), Mailbox::All | Mailbox::Account(_));
                    if all_caught_up {
                        view! {
                            <div class="empty-mark">{icon("zap")}</div>
                            <h2>"Inbox zero"</h2>
                            <p>"You're all caught up. New mail shows up here the moment it arrives."</p>
                        }.into_any()
                    } else {
                        view! {
                            <div class="empty-mark muted">{icon("inbox")}</div>
                            <h2>"Nothing here"</h2>
                            <p>"This folder is empty."</p>
                        }.into_any()
                    }
                }
            }}
        </div>
    }
}

#[component]
fn SectionHeader(top: f64, sec: u8, count: usize, unread: usize, collapsed: bool, preview: String, ids: Vec<MessageId>) -> impl IntoView {
    let app = app();
    let (label, ic) = sec_label(sec);
    let toggle = move |_| {
        app.collapsed.update(|c| {
            if !c.remove(&sec) {
                c.insert(sec);
            }
        })
    };
    let unread_ids: Vec<MessageId> = app.messages.with_untracked(|m| ids.iter().filter(|i| m.get(i).is_some_and(|x| !x.flags.seen)).cloned().collect());
    let mark_all = move |ev: leptos::ev::MouseEvent| {
        ev.stop_propagation();
        sync::act(app, unread_ids.clone(), MessageAction::MarkRead);
    };
    view! {
        <div class="sec-head" class:collapsed=collapsed style=format!("transform:translateY({top}px)") role="presentation">
            <button class="sec-toggle" aria-expanded=(!collapsed).to_string() on:click=toggle>
                <span class=format!("sec-ic sec-{sec}")>{icon(ic)}</span>
                <span class="sec-label">{label}</span>
                <span class="sec-count">{count}</span>
                {collapsed.then(|| view! { <span class="sec-preview">{preview.clone()}</span> })}
                <span class="sec-chev">{icon("chevron-down")}</span>
            </button>
            {(unread > 0).then(|| view! {
                <button class="sec-markall" on:click=mark_all title="Mark all as read">
                    {icon("check-all")}<span>{format!("Mark {unread} read")}</span>
                </button>
            })}
        </div>
    }
}

fn perform_swipe(app: App, action: SwipeAction, r: &Row) {
    let ids = r.ids.clone();
    match action {
        SwipeAction::Archive => sync::act(app, ids, MessageAction::Archive),
        SwipeAction::Trash => sync::act(app, ids, MessageAction::Trash),
        SwipeAction::ToggleRead => sync::act(app, ids, if r.unread { MessageAction::MarkRead } else { MessageAction::MarkUnread }),
        SwipeAction::Pin => sync::act(app, ids, if r.flagged { MessageAction::Unpin } else { MessageAction::Pin }),
        SwipeAction::None => {}
    }
}

fn swipe_visual(a: SwipeAction, r: &Row) -> (&'static str, &'static str, &'static str) {
    match a {
        SwipeAction::Archive => ("archive", "Archive", "sw-archive"),
        SwipeAction::Trash => ("trash", "Trash", "sw-trash"),
        SwipeAction::ToggleRead => {
            if r.unread {
                ("mail-open", "Read", "sw-read")
            } else {
                ("mail", "Unread", "sw-read")
            }
        }
        SwipeAction::Pin => ("pin", if r.flagged { "Unpin" } else { "Pin" }, "sw-pin"),
        SwipeAction::None => ("x", "", "sw-none"),
    }
}

#[component]
fn MessageRow(top: f64, row: Row) -> impl IntoView {
    let app = app();
    let ctx = expect_context::<ListCtx>();
    let dx = RwSignal::new(0.0f64);
    let start = StoredValue::new(None::<(f64, f64)>);
    let swiping = StoredValue::new(false);
    let suppress_click = StoredValue::new(false);
    let settling = RwSignal::new(false);
    let r = StoredValue::new(row.clone());
    let id = row.id;
    let ids = row.ids.clone();
    let is_open = Memo::new(move |_| matches!(app.route.get(), Route::Mail { open: Some(o), .. } if o == id || ids.contains(&o)));
    let multi_account = Memo::new(move |_| app.accounts.with(|a| a.len() > 1));
    let href = move || router::to_hash(&Route::Mail { mailbox: ctx.mailbox.get(), open: Some(id) });

    let (left_ic, left_label, left_cls) = swipe_visual(app.settings.with_untracked(|s| s.swipe_left), &row);
    let (right_ic, right_label, right_cls) = swipe_visual(app.settings.with_untracked(|s| s.swipe_right), &row);

    let on_down = move |ev: leptos::ev::PointerEvent| {
        if ev.pointer_type() == "mouse" {
            return;
        }
        start.set_value(Some((ev.client_x() as f64, ev.client_y() as f64)));
        swiping.set_value(false);
        settling.set(false);
    };
    let on_move = move |ev: leptos::ev::PointerEvent| {
        let Some((x0, y0)) = start.get_value() else { return };
        let ddx = ev.client_x() as f64 - x0;
        let ddy = ev.client_y() as f64 - y0;
        if !swiping.get_value() {
            if ddx.abs() > 10.0 && ddx.abs() > ddy.abs() * 1.4 {
                swiping.set_value(true);
                if let Some(t) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
                    let _ = t.set_pointer_capture(ev.pointer_id());
                }
            } else if ddy.abs() > 10.0 {
                start.set_value(None);
                return;
            }
        }
        if swiping.get_value() {
            ev.prevent_default();
            let s = app.settings.get_untracked();
            let allowed = if ddx < 0.0 { s.swipe_left != SwipeAction::None } else { s.swipe_right != SwipeAction::None };
            let v = if allowed { ddx } else { ddx * 0.15 };
            dx.set(v.clamp(-260.0, 260.0));
        }
    };
    let on_up = move |_ev: leptos::ev::PointerEvent| {
        if swiping.get_value() {
            suppress_click.set_value(true);
            let d = dx.get_untracked();
            let s = app.settings.get_untracked();
            let row = r.get_value();
            settling.set(true);
            if d < -96.0 && s.swipe_left != SwipeAction::None {
                crate::js::vibrate(10);
                perform_swipe(app, s.swipe_left, &row);
            } else if d > 96.0 && s.swipe_right != SwipeAction::None {
                crate::js::vibrate(10);
                perform_swipe(app, s.swipe_right, &row);
            }
            dx.set(0.0);
            set_timeout(move || suppress_click.set_value(false), std::time::Duration::from_millis(60));
        }
        start.set_value(None);
        swiping.set_value(false);
    };
    let on_click = move |ev: leptos::ev::MouseEvent| {
        if suppress_click.get_value() {
            ev.prevent_default();
        }
    };

    let date = short_time(row.date);
    let color = row.color.clone();
    let wire_color = row.color.clone();
    let account_title = app.account(&row.account_id).map(|a| a.email).unwrap_or_default();
    view! {
        <div class="row-wrap" style=format!("transform:translateY({top}px)") role="listitem">
            <div class=format!("swipe-bg left {right_cls}") class:armed={move || dx.get() > 96.0} style:opacity={move || if dx.get() > 4.0 { "1" } else { "0" }}>
                {icon(right_ic)}<span>{right_label}</span>
            </div>
            <div class=format!("swipe-bg right {left_cls}") class:armed={move || dx.get() < -96.0} style:opacity={move || if dx.get() < -4.0 { "1" } else { "0" }}>
                <span>{left_label}</span>{icon(left_ic)}
            </div>
            <a class="row" href=href
               class:unread=row.unread class:open=move || is_open.get() class:settle=move || settling.get()
               style:--wire-c=wire_color
               style:transform=move || { let d = dx.get(); if d == 0.0 { String::new() } else { format!("translateX({d}px)") } }
               on:pointerdown=on_down on:pointermove=on_move on:pointerup=on_up on:pointercancel=on_up on:click=on_click
               aria-current=move || is_open.get().then_some("true")
               aria-label=format!("{}{}, {}, {}", if row.unread { "Unread, " } else { "" }, row.who, row.subject, date)>
                <span class="row-unread" aria-hidden="true"></span>
                <Avatar addr=row.from.clone() />
                <span class="row-main">
                    <span class="row-top">
                        <span class="row-who">{row.who.clone()}</span>
                        {(row.count > 1).then(|| view! { <span class="row-count">{row.count}</span> })}
                        {row.draft.then(|| view! { <span class="chip draft">"Draft"</span> })}
                        <span class="row-meta">
                            {row.pending.then(|| view! { <span class="queued" title="Queued — will sync when online">{icon("clock")}</span> })}
                            {row.attach.then(|| view! { <span class="meta-ic" title="Has attachments">{icon("paperclip")}</span> })}
                            {row.flagged.then(|| view! { <span class="meta-ic pin" title="Pinned">{icon("pin")}</span> })}
                            <Show when=move || multi_account.get()>
                                <span title=account_title.clone()>{dot(color.clone())}</span>
                            </Show>
                            <time>{date.clone()}</time>
                        </span>
                    </span>
                    <span class="row-subject">{row.subject.clone()}</span>
                    <span class="row-snippet">{row.snippet.clone()}</span>
                </span>
            </a>
        </div>
    }
}
