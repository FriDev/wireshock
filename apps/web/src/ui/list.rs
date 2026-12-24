//! Message list: thread grouping, smart inbox sections, virtualized
//! rendering, hover quick actions, right-click menus, multi-select,
//! quick filters, swipe actions and pull-to-refresh.
use super::compose::open_compose_draft;
use super::{dot, icon, Avatar};
use crate::router::{self, InboxCategory, Mailbox, Route};
use crate::search;
use crate::state::*;
use crate::sync;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use wasm_bindgen::{closure::Closure, JsCast};
use wireshock_types::*;

pub const SEC_PINNED: u64 = 0;
pub const SEC_PEOPLE: u64 = 1;
pub const SEC_NOTIF: u64 = 2;
pub const SEC_NEWS: u64 = 3;

/// Stable copyable identity key for virtualized `<For>` rows and category bundles.
/// Excluding `top` prevents tearing down and remounting surviving rows
/// whenever an item above is archived.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ItemKey {
    Section(u8),
    Bundle(u64),
    Row(MessageId),
}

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
    pub category: Category,
    pub tag_ids: std::collections::BTreeSet<u32>,
    pub role: FolderRole,
    pub subject: String,
    pub snippet: String,
    pub date: i64,
    pub snoozed_until: Option<i64>,
    pub pending: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Item {
    Section {
        id: u8,
        label: String,
        meta: String,
    },
    Bundle {
        sec: u64,
        category: InboxCategory,
        count: usize,
        unread: usize,
        preview: Option<String>,
        ids: Vec<MessageId>,
    },
    Row(Row),
}

impl Item {
    pub fn item_key(&self) -> ItemKey {
        match self {
            Item::Section { id, .. } => ItemKey::Section(*id),
            Item::Bundle { sec, .. } => ItemKey::Bundle(*sec),
            Item::Row(r) => ItemKey::Row(r.id),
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
    pub active_bundle: RwSignal<Option<u64>>,
    pub keyboard_item: RwSignal<Option<ItemKey>>,
    pub has_more_local: Memo<bool>,
    pub display_limit: RwSignal<usize>,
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

    /// Move through the rendered list, including Smart Inbox bundles, skipping section headers.
    pub fn adjacent_item(&self, current: Option<ItemKey>, delta: i32) -> Option<ItemKey> {
        let step: isize = if delta < 0 { -1 } else { 1 };
        self.items.with_untracked(|items| {
            let index = items.iter().position(|item| match (current, item) {
                (Some(ItemKey::Row(id)), Item::Row(row)) => row.ids.contains(&id) || row.id == id,
                _ => current == Some(item.item_key()),
            });
            let mut next = match index {
                Some(i) => i.checked_add_signed(step)?,
                None => if step < 0 { items.len().checked_sub(1)? } else { 0 },
            };
            while let Some(item) = items.get(next) {
                if !matches!(item, Item::Section { .. }) {
                    return Some(item.item_key());
                }
                next = next.checked_add_signed(step)?;
            }
            None
        })
    }

    pub fn bundle_mailbox(&self, sec: u64) -> Option<Mailbox> {
        let category = self.items.with_untracked(|items| items.iter().find_map(|item| match item {
            Item::Bundle { sec: key, category, .. } if *key == sec => Some(*category),
            _ => None,
        }))?;
        let account = match self.mailbox.get_untracked() {
            Mailbox::Account(id) => Some(id),
            _ => None,
        };
        Some(Mailbox::Category { account, category })
    }

}

pub fn focus_keyboard_item(item: ItemKey) {
    request_animation_frame(move || {
        let selector = match item {
            ItemKey::Row(id) => format!("[data-ws-row='{id}'], .row.keyboard-current .row-link"),
            ItemKey::Bundle(id) => format!("[data-ws-bundle='{id}']"),
            ItemKey::Section(_) => return,
        };
        let target = web_sys::window().and_then(|window| window.document())
            .and_then(|document| document.query_selector(&selector).ok().flatten())
            .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok());
        if let Some(target) = target {
            let _ = target.focus();
        } else {
            crate::js::focus_el(".scroller");
        }
    });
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
                            if sync::is_protected(app, m.id) {
                                if let Some(existing) = map.get(&m.id) {
                                    m.flags = existing.flags;
                                    m.folder_id = existing.folder_id;
                                    m.category = existing.category;
                                } else {
                                    continue;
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
    let display_limit = RwSignal::new(sync::PAGE_SIZE);
    let computed = Memo::new(move |_| {
        compute(app, &mailbox.get(), &query.get(), &search_state.get(), display_limit.get())
    });
    let items = Memo::new(move |_| computed.with(|c| c.0.clone()));
    let has_more_local = Memo::new(move |_| computed.with(|c| c.1));
    let active_bundle = RwSignal::new(None);
    let keyboard_item = RwSignal::new(None);
    Effect::new(move |prev: Option<(Mailbox, String)>| {
        let mb = mailbox.get();
        let q = query.get();
        let restored = prev.as_ref().and_then(|(prev_mb, _)| match prev_mb {
            Mailbox::Category { category, .. }
                if q.is_empty() && prev_mb.parent_inbox().as_ref() == Some(&mb) =>
            {
                Some(cat_sec(*category))
            }
            _ => None,
        });
        active_bundle.set(restored);
        (mb, q)
    });
    let c = ListCtx {
        items, active_bundle, keyboard_item, has_more_local, display_limit, mailbox, query, search_request, search_state, retry_search,
        next_search_page, requested_search_page, loading_search_page, failed_search_page,
    };
    CTX.with(|x| x.set(Some(c)));
    c
}

fn compute(app: App, mailbox: &Mailbox, query: &str, state: &SearchState, limit: usize) -> (Vec<Item>, bool) {
    let settings = app.settings.get();
    let pending = app.pending.get();
    let filter = app.list_filter.get();
    let colors: HashMap<AccountId, String> = app.accounts.with(|a| a.iter().map(|x| (x.id.clone(), x.color.clone())).collect());
    let roles: HashMap<FolderId, FolderRole> =
        app.folders.with(|f| f.values().map(|x| (x.id, x.role)).collect());
    let q = search::parse(query);
    let pinned_open = if *mailbox == Mailbox::Pinned {
        match app.route.get() {
            Route::Mail { open, .. } => open,
            _ => None,
        }
    } else {
        None
    };
    let searching = !query.is_empty();
    let search_ids: Option<HashSet<MessageId>> = if searching {
        match state {
            SearchState::Complete { ids, .. } | SearchState::Loading(ids) | SearchState::Failed(ids) => {
                Some(ids.iter().copied().collect())
            }
            _ => None,
        }
    } else {
        None
    };
    let role_of = |fid: FolderId| roles.get(&fid).copied().unwrap_or(FolderRole::Other);

    let hidden_drafts = sync::hidden_drafts(app);
    let msgs = app.messages.read();
    // A provider can expose an inbox message again through an archive or label.
    let fingerprint = |m: &MessageSummary| (m.date, m.from.email.trim().to_ascii_lowercase(), m.size, m.subject.trim().to_string());
    let snoozed_copies: HashSet<_> = msgs.values()
        .filter(|m| m.snoozed_until.is_some() && role_of(m.folder_id) == FolderRole::Inbox)
        .map(|m| (m.account_id.as_str(), fingerprint(m))).collect();
    let include = |m: &MessageSummary| -> bool {
        if hidden_drafts.contains(&m.id) {
            return false;
        }
        let role = role_of(m.folder_id);
        if searching {
            if matches!(role, FolderRole::Trash | FolderRole::Spam) {
                return false;
            }
            return match state {
                SearchState::Complete { .. } | SearchState::Loading(_) => {
                    search_ids.as_ref().is_some_and(|s| s.contains(&m.id))
                }
                SearchState::Failed(_) => {
                    search_ids.as_ref().is_some_and(|s| s.contains(&m.id)) || (!q.is_empty() && q.matches(m))
                }
                _ => !q.is_empty() && q.matches(m),
            };
        }
        if let Mailbox::Tag(id) = mailbox {
            return m.tag_ids.contains(id) && settings.tags.tags.iter().any(|tag| tag.id == *id);
        }
        if m.search_only {
            return false;
        }
        let snoozed = m.snoozed_until.is_some() && role == FolderRole::Inbox;
        if matches!(mailbox, Mailbox::Snoozed) {
            return snoozed;
        }
        if snoozed || (role != FolderRole::Inbox && !snoozed_copies.is_empty()
            && matches!(mailbox, Mailbox::All | Mailbox::Account(_) | Mailbox::Pinned | Mailbox::Category { .. })
            && snoozed_copies.contains(&(m.account_id.as_str(), fingerprint(m)))) {
            return false;
        }
        let inbox_match = role == FolderRole::Inbox
            || (settings.show_archived && matches!(role, FolderRole::Archive | FolderRole::All));
        match mailbox {
            Mailbox::All => inbox_match,
            Mailbox::Pinned => m.flags.flagged && !matches!(role, FolderRole::Trash | FolderRole::Spam),
            Mailbox::Category { account, category } => {
                if account.as_ref().is_some_and(|a| &m.account_id != a) {
                    return false;
                }
                match category {
                    InboxCategory::Pinned => {
                        m.flags.flagged && !matches!(role, FolderRole::Trash | FolderRole::Spam)
                    }
                    _ => role == FolderRole::Inbox,
                }
            }
            Mailbox::Role(r) => {
                role == *r || (*r == FolderRole::Archive && role == FolderRole::All)
            }
            Mailbox::Account(a) => inbox_match && &m.account_id == a,
            Mailbox::Folder(f) => m.folder_id == *f,
            Mailbox::Snoozed | Mailbox::Search(_) | Mailbox::Tag(_) => false,
        }
    };

    // Group into conversations (per account + thread), newest first, borrowing
    // keys directly from the store to avoid per-message String clones.
    let group = !matches!(mailbox, Mailbox::Role(FolderRole::Drafts) | Mailbox::Snoozed);
    let is_sent_or_drafts = matches!(mailbox, Mailbox::Role(FolderRole::Sent | FolderRole::Drafts));
    let mut threads: HashMap<(&str, &str), Vec<&MessageSummary>> = HashMap::new();
    let mut singles: Vec<Vec<&MessageSummary>> = Vec::new();
    for m in msgs.values() {
        if !include(m) {
            continue;
        }
        if group {
            threads.entry((m.account_id.as_str(), m.thread_id.as_str())).or_default().push(m);
        } else {
            singles.push(vec![m]);
        }
    }
    let mut convs: Vec<Vec<&MessageSummary>> = threads.into_values().collect();
    convs.extend(singles);
    let mut rows: Vec<(u64, Row)> = convs
        .into_iter()
        .map(|mut v| {
            let flagged = v.iter().any(|m| m.flags.flagged);
            if v.len() > 1 {
                // Collapse Gmail / multi-label folder duplicates (e.g. Pinned showing
                // both INBOX and [Gmail]/All Mail copies of the same message).
                let rank = |fid: FolderId| -> u8 {
                    match role_of(fid) {
                        FolderRole::Inbox => 5,
                        FolderRole::Sent | FolderRole::Drafts => 4,
                        FolderRole::Archive | FolderRole::Other => 3,
                        FolderRole::All => 2,
                        FolderRole::Trash | FolderRole::Spam => 1,
                    }
                };
                v.sort_by(|a, b| {
                    b.date.cmp(&a.date)
                        .then_with(|| (Some(b.id) == pinned_open).cmp(&(Some(a.id) == pinned_open)))
                        .then_with(|| rank(b.folder_id).cmp(&rank(a.folder_id)))
                });
                let mut seen: HashSet<(i64, String, u32, &str)> = HashSet::with_capacity(v.len());
                v.retain(|m| seen.insert(sync::message_copy_key(m)));
            }
            let latest = v[0];
            let who = if v.len() > 1 {
                let mut names: Vec<String> = Vec::with_capacity(v.len().min(4));
                for m in v.iter().rev() {
                    let n = first_name(&m.from);
                    if !names.contains(&n) {
                        names.push(n);
                    }
                }
                if names.len() > 1 {
                    let start = names.len().saturating_sub(3);
                    names[start..].join(", ")
                } else if is_sent_or_drafts {
                    latest.to.first().map(|a| format!("To: {}", display_name(a))).unwrap_or_else(|| "(no recipients)".into())
                } else {
                    display_name(&latest.from)
                }
            } else if is_sent_or_drafts {
                latest.to.first().map(|a| format!("To: {}", display_name(a))).unwrap_or_else(|| "(no recipients)".into())
            } else {
                display_name(&latest.from)
            };
            let sec = InboxCategory::from_mail_category(settings.inbox_grouping.effective(latest.category)).map_or(SEC_PEOPLE, cat_sec);
            let ids: Vec<MessageId> = v.iter().map(|m| m.id).collect();
            let latest_role = role_of(latest.folder_id);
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
                flagged,
                attach: v.iter().any(|m| m.has_attachments),
                draft: latest.flags.draft || latest_role == FolderRole::Drafts,
                category: latest.category,
                tag_ids: v.iter().flat_map(|m| m.tag_ids.iter().copied()).collect(),
                role: latest_role,
                subject: if latest.subject.trim().is_empty() { "(no subject)".into() } else { latest.subject.clone() },
                snippet: latest.snippet.clone(),
                date: v.iter().map(|m| m.resurfaced_at.unwrap_or(m.date)).max().unwrap_or(latest.date),
                snoozed_until: latest.snoozed_until,
            };
            (sec, row)
        })
        .collect();
    drop(msgs);
    if !searching {
        if let Mailbox::Category { category, .. } = mailbox {
            if let Some(category) = category.mail_category() {
                rows.retain(|(_, r)| !r.flagged && settings.inbox_grouping.effective(r.category) == category);
            }
        }
        match filter {
            ListFilter::All => {}
            ListFilter::Unread => rows.retain(|(_, r)| r.unread),
            ListFilter::Pinned => rows.retain(|(_, r)| r.flagged),
            ListFilter::Attachments => rows.retain(|(_, r)| r.attach),
        }
    }
    rows.sort_by_key(|(_, r)| std::cmp::Reverse(r.date));

    let smart = settings.smart_inbox
        && !settings.show_archived
        && !searching
        && filter == ListFilter::All
        && matches!(mailbox, Mailbox::All | Mailbox::Account(_));

    if !smart {
        let limit = pinned_open
            .and_then(|id| rows.iter().position(|(_, row)| row.ids.contains(&id)))
            .map_or(limit, |index| limit.max(index + 1));
        let has_more_local = if !searching && rows.len() > limit {
            rows.truncate(limit);
            true
        } else {
            false
        };
        return (rows.into_iter().map(|(_, r)| Item::Row(r)).collect(), has_more_local);
    }

    // Smart Inbox: show compact Category bundle cards (Pinned, Notifications,
    // Newsletters) as the first few items with previews, followed by the rest
    // of the inbox (People) as a single chronological stream. Clicking any
    // category card navigates to its dedicated category page so archiving never
    // causes items to pop up in a section above.
    let mut pinned: Vec<Row> = Vec::new();
    let mut people: Vec<Row> = Vec::new();
    let mut bundles: HashMap<u64, Vec<Row>> = HashMap::new();
    for (sec, r) in rows {
        if r.flagged {
            pinned.push(r);
        } else if sec == SEC_PEOPLE {
            people.push(r);
        } else {
            bundles.entry(sec).or_default().push(r);
        }
    }

    let account_scope = match mailbox {
        Mailbox::Account(aid) => Some(aid.as_str()),
        _ => None,
    };

    let make_bundle = |sec: u64, category: InboxCategory, list: &[Row]| -> Option<Item> {
        let srv = app.category_count(account_scope, category);
        let local_unread = list.iter().filter(|r| r.unread).count();
        let (count, unread) = match srv {
            Some(c) => ((c.total as usize).max(list.len()), c.unread as usize),
            None => (list.len(), local_unread),
        };
        if count == 0 {
            return None;
        }
        let preview = list.first().map(|r| {
            if r.subject.trim().is_empty() { r.snippet.clone() } else { r.subject.clone() }
        }).filter(|text| !text.trim().is_empty());
        let ids: Vec<MessageId> = list.iter().flat_map(|r| r.ids.iter().copied()).collect();
        Some(Item::Bundle {
            sec,
            category,
            count,
            unread,
            preview,
            ids,
        })
    };

    let has_more_local = people.len() > limit;
    if has_more_local {
        people.truncate(limit);
    }

    let mut built_bundles = Vec::new();
    if let Some(b) = make_bundle(SEC_PINNED, InboxCategory::Pinned, &pinned) {
        built_bundles.push(b);
    }
    for group in settings.inbox_grouping.bundles() {
        let Some(category) = InboxCategory::from_mail_category(group.category) else { continue };
        let sec = cat_sec(category);
        if let Some(bundle) = make_bundle(sec, category, bundles.get(&sec).map_or(&[], Vec::as_slice)) {
            built_bundles.push(bundle);
        }
    }

    let mut out = Vec::with_capacity(people.len() + built_bundles.len() + 2);
    if !built_bundles.is_empty() {
        out.push(Item::Section {
            id: 0,
            label: format!("Bundles · {}", built_bundles.len()),
            meta: "Smart Inbox".into(),
        });
        out.extend(built_bundles);
        if !people.is_empty() {
            let people_unread = people.iter().filter(|r| r.unread).count();
            let people_label = if people_unread > 0 {
                format!("People · {people_unread} unread")
            } else {
                "People".into()
            };
            out.push(Item::Section {
                id: 1,
                label: people_label,
                meta: "Newest".into(),
            });
        }
    }
    out.extend(people.into_iter().map(Item::Row));
    (out, has_more_local)
}

fn mailbox_page_query(app: App, mb: &Mailbox) -> Option<String> {
    if app.settings.with_untracked(|s| s.show_archived) {
        match mb {
            Mailbox::All => return Some("view=unified_inbox&include_archived=1".into()),
            Mailbox::Account(account) => return Some(format!(
                "view=unified_inbox&include_archived=1&account_id={}", crate::api::enc(account)
            )),
            _ => {}
        }
    }
    let smart = app.settings.with_untracked(|s| s.smart_inbox)
        && app.list_filter.get_untracked() == ListFilter::All;
    match mb {
        Mailbox::All => Some(if smart {
            "view=unified_inbox&category=main".to_string()
        } else {
            "view=unified_inbox".to_string()
        }),
        Mailbox::Pinned => Some("view=pinned".to_string()),
        Mailbox::Snoozed => Some("view=snoozed".to_string()),
        Mailbox::Tag(id) => Some(format!("tag_id={id}")),
        Mailbox::Category { account, category } => {
            if let Some(category) = category.mail_category() {
                if let Some(account) = account {
                    app.role_folder(account, FolderRole::Inbox)
                        .map(|folder| format!("folder_id={folder}&category={}", category.key()))
                } else {
                    Some(format!("view=unified_inbox&category={}", category.key()))
                }
            } else {
                Some(account.as_ref().map_or_else(|| "view=pinned".into(),
                    |id| format!("view=pinned&account_id={}", crate::api::enc(id))))
            }
        }
        Mailbox::Folder(f) => Some(format!("folder_id={f}")),
        Mailbox::Account(a) => app.role_folder(a, FolderRole::Inbox).map(|f| {
            if smart {
                format!("folder_id={f}&category=main")
            } else {
                format!("folder_id={f}")
            }
        }),
        Mailbox::Role(FolderRole::Inbox) => Some("view=unified_inbox".to_string()),
        Mailbox::Role(FolderRole::Sent) => Some("role=sent".to_string()),
        Mailbox::Role(FolderRole::Drafts) => Some("role=drafts".to_string()),
        Mailbox::Role(FolderRole::Archive | FolderRole::All) => Some("role=archive".to_string()),
        Mailbox::Role(FolderRole::Trash) => Some("role=trash".to_string()),
        Mailbox::Role(FolderRole::Spam) => Some("role=spam".to_string()),
        Mailbox::Role(FolderRole::Other) | Mailbox::Search(_) => None,
    }
}

fn mailbox_page_key(app: App, mailbox: &Mailbox, query: &str) -> String {
    let path = router::mailbox_path(mailbox);
    if query.contains("category=main") {
        let bundles = app.settings.with_untracked(|settings| {
            settings.inbox_grouping.bundles().map(|group| group.category.key()).collect::<Vec<_>>().join(",")
        });
        format!("{path}:{query}:{bundles}")
    } else {
        format!("{path}:{query}")
    }
}

pub fn mailbox_title(app: App, m: &Mailbox) -> String {
    match m {
        Mailbox::All => "All inboxes".into(),
        Mailbox::Pinned => "Pinned".into(),
        Mailbox::Snoozed => "Snoozed".into(),
        Mailbox::Tag(id) => app.settings.with(|s| s.tags.tags.iter().find(|tag| tag.id == *id)
            .map(|tag| tag.name.clone()).unwrap_or_else(|| "Tag".into())),
        Mailbox::Category { category, .. } => category_title(app, *category),
        Mailbox::Role(r) => role_label(*r).into(),
        Mailbox::Account(a) => app
            .accounts
            .with(|l| l.iter().find(|x| &x.id == a).map(|x| if x.display_name.is_empty() { x.email.clone() } else { x.display_name.clone() }))
            .unwrap_or_else(|| "Inbox".into()),
        Mailbox::Folder(f) => app.folders.with(|l| l.get(f).map(|x| x.name.clone())).unwrap_or_else(|| "Folder".into()),
        Mailbox::Search(_) => "Search".into(),
    }
}

fn category_title(app: App, category: InboxCategory) -> String {
    category.mail_category().map_or_else(|| "Pinned".into(), |category| {
        app.settings.with(|settings| settings.inbox_grouping.name(category).to_string())
    })
}

fn cat_sec(c: InboxCategory) -> u64 {
    match c {
        InboxCategory::Pinned => SEC_PINNED,
        InboxCategory::Notification => SEC_NOTIF,
        InboxCategory::Newsletter => SEC_NEWS,
        InboxCategory::Custom(id) => u64::from(id) + 4,
    }
}

fn section_icon(sec: u64) -> &'static str {
    match sec {
        SEC_PINNED => "pin",
        SEC_PEOPLE => "users",
        SEC_NOTIF => "bell",
        SEC_NEWS => "news",
        _ => "tag",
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
    let loaded_unread = Memo::new(move |_| {
        ctx.items.with(|it| it.iter().filter(|i| matches!(i, Item::Row(r) if r.unread)).count())
    });
    // Authoritative unread total for the active mailbox/category (from server
    // folder counts & inbox_counts) so infinite scrolling never inflates it.
    let unread = Memo::new(move |_| {
        let mailbox = ctx.mailbox.get();
        if !ctx.query.get().is_empty() || app.list_filter.get() != ListFilter::All
            || (matches!(mailbox, Mailbox::All | Mailbox::Account(_)) && app.settings.with(|s| s.show_archived))
        {
            return loaded_unread.get();
        }
        match mailbox {
            Mailbox::All => app.folders.with(|f| {
                f.values()
                    .filter(|x| x.role == FolderRole::Inbox)
                    .map(|x| app.visible_unread(x) as usize)
                    .sum()
            }),
            Mailbox::Account(ref aid) => app.folders.with(|f| {
                f.values()
                    .filter(|x| x.role == FolderRole::Inbox && &x.account_id == aid)
                    .map(|x| app.visible_unread(x) as usize)
                    .sum()
            }),
            Mailbox::Folder(fid) => app.folders.with(|f| f.get(&fid).map(|x| app.visible_unread(x) as usize).unwrap_or(0)),
            Mailbox::Role(role) => app.folders.with(|f| {
                f.values()
                    .filter(|x| x.role == role || (role == FolderRole::Archive && x.role == FolderRole::All))
                    .map(|x| app.visible_unread(x) as usize)
                    .sum()
            }),
            Mailbox::Pinned => app
                .category_count(None, InboxCategory::Pinned)
                .map(|c| c.unread as usize)
                .unwrap_or_else(|| loaded_unread.get()),
            Mailbox::Category { ref account, category } => app
                .category_count(account.as_deref(), category)
                .map(|c| c.unread as usize)
                .unwrap_or_else(|| loaded_unread.get()),
            Mailbox::Snoozed | Mailbox::Search(_) | Mailbox::Tag(_) => loaded_unread.get(),
        }
    });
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

    // Reset multi-selection when changing mailbox.
    Effect::new(move |prev: Option<Mailbox>| {
        let mb = ctx.mailbox.get();
        if prev.as_ref().is_some_and(|p| p != &mb) {
            app.clear_selection();
        }
        mb
    });

    let show_filters = Memo::new(move |_| {
        ctx.query.get().is_empty()
            && !matches!(ctx.mailbox.get(), Mailbox::Role(FolderRole::Drafts) | Mailbox::Search(_))
    });
    let empty_folder_role = Memo::new(move |_| match ctx.mailbox.get() {
        Mailbox::Role(FolderRole::Trash) => Some((FolderRole::Trash, "Trash")),
        Mailbox::Role(FolderRole::Spam) => Some((FolderRole::Spam, "Spam")),
        _ => None,
    });
    let active_category = Memo::new(move |_| match ctx.mailbox.get() {
        Mailbox::Category { account, category } => Some((account, category)),
        _ => None,
    });
    let has_rows = Memo::new(move |_| ctx.items.with(|it| it.iter().any(|i| matches!(i, Item::Row(_)))));

    view! {
        <section class="pane list-pane" id="mail-list" tabindex="-1" class:selecting=move || app.selected.with(|s| !s.is_empty()) aria-label="Messages">
            <header class="list-head">
                <div class="list-head-row">
                    {move || match active_category.get() {
                        Some((acc, _)) => {
                            let parent = match acc {
                                Some(id) => Mailbox::Account(id),
                                None => Mailbox::All,
                            };
                            let back_href = router::to_hash(&Route::Mail { mailbox: parent, open: None });
                            view! {
                                <a class="icon-btn list-back" href=back_href data-history-back="" aria-label="Back to inbox" title="Back to inbox (Esc)">
                                    {icon("chevron-left")}
                                </a>
                            }.into_any()
                        }
                        None => view! {
                            <button class="icon-btn only-mobile-tablet" aria-label="Open navigation" aria-controls="mailbox-navigation" aria-expanded=move || app.drawer.get().to_string() on:click=move |_| crate::router::open_panel(crate::router::Panel::Drawer)>
                                {icon("menu")}
                            </button>
                        }.into_any(),
                    }}
                    <div class="list-title">
                        {move || active_category.get().map(|(_, cat)| {
                            let sec = cat_sec(cat);
                            let ic = section_icon(sec);
                            view! { <span class=format!("sec-ic cat-head-ic sec-{sec}")>{icon(ic)}</span> }
                        })}
                        <div class="list-title-text">
                            <h1>{move || title.get()}</h1>
                            {move || {
                                let n = unread.get();
                                let status = if app.syncing.get() { Some("Syncing…".to_string()) }
                                    else if n > 0 { Some(format!("{n} unread")) }
                                    else { None };
                                status.map(|status| view! { <span class="list-sub">{status}</span> })
                            }}
                        </div>
                    </div>
                    {move || {
                        let Some((_, cat)) = active_category.get() else { return ().into_any() };
                        if !has_rows.get() {
                            return ().into_any();
                        }
                        let can_arch = cat.mail_category().is_some();
                        let archive_label = format!("Archive all {}", category_title(app, cat));
                        view! {
                            <div class="cat-head-actions">
                                <Show when=move || { loaded_unread.get() > 0 }>
                                    <button class="sec-markall" title="Mark loaded messages as read" on:click=move |_| {
                                        let unread_ids: Vec<MessageId> = ctx
                                            .rows()
                                            .into_iter()
                                            .flat_map(|r| r.ids)
                                            .filter(|id| app.messages.with_untracked(|m| m.get(id).is_some_and(|x| !x.flags.seen)))
                                            .collect();
                                        sync::act(app, unread_ids, MessageAction::MarkRead);
                                    }>
                                        {icon("check-all")}<span>{move || {
                                            let lu = loaded_unread.get();
                                            let tu = unread.get();
                                            if tu > lu { "Mark read".to_string() } else { format!("Read {lu}") }
                                        }}</span>
                                    </button>
                                </Show>
                                {can_arch.then(|| view! {
                                    <button class="icon-btn sm" title=archive_label.clone()
                                        aria-label=archive_label.clone()
                                        on:click=move |_| {
                                            let ids: Vec<MessageId> = ctx.rows().into_iter().flat_map(|r| r.ids).collect();
                                            sync::act(app, ids, MessageAction::Archive);
                                        }>
                                        {icon("archive")}
                                    </button>
                                })}
                            </div>
                        }.into_any()
                    }}
                    <Show when=move || ctx.query.get().is_empty()
                        && matches!(ctx.mailbox.get(), Mailbox::All | Mailbox::Account(_))>
                        <label class="archive-filter">
                            <input type="checkbox" role="switch" class="switch" aria-label="Show archived emails"
                                prop:checked=move || app.settings.with(|s| s.show_archived)
                                on:change=move |ev| {
                                    let enabled = event_target_checked(&ev);
                                    app.clear_selection();
                                    sync::save_settings(app, |settings| settings.show_archived = enabled);
                                } />
                            "Archived"
                        </label>
                    </Show>
                    <super::assistant::AssistantToggle />
                    <button class="icon-btn only-mobile" aria-label="Search" on:click=move |_| {
                        search_open.set(true);
                        if let Some(el) = search_ref.get() { let _ = el.focus(); }
                    }>{icon("search")}</button>
                    <button class="icon-btn hide-mobile" aria-label="Refresh" title="Refresh" class:spin=move || app.syncing.get()
                        on:click=move |_| sync::sync_now(app)>{icon("refresh")}</button>
                </div>
                <div class="search" class:open=move || search_open.get() || !app.search.get().is_empty() role="search">
                    {icon("search")}
                    <input node_ref=search_ref id="search" type="search" placeholder="Search mail…"
                        title="Search mail (try from:, is:unread, has:attachment)"
                        aria-label="Search mail" enterkeyhint="search" autocomplete="off" spellcheck="false"
                        prop:value=move || app.search.get()
                        on:input=on_search_input on:keydown=on_search_key
                        on:blur=move |_| if app.search.get_untracked().is_empty() { search_open.set(false) } />
                    <Show when=move || !app.search.get().is_empty()>
                        <button class="icon-btn sm" aria-label="Clear search" on:click=move |_| app.clear_search()>{icon("x")}</button>
                    </Show>
                </div>
                <Show when=move || show_filters.get()>
                    <div class="filter-bar" role="tablist" aria-label="Filter messages">
                        {[
                            (ListFilter::All, "All"),
                            (ListFilter::Unread, "Unread"),
                            (ListFilter::Pinned, "Pinned"),
                            (ListFilter::Attachments, "Files"),
                        ]
                        .into_iter()
                        .map(|(f, label)| {
                            view! {
                                <button type="button" role="tab" class="filter-pill"
                                    class:on=move || app.list_filter.get() == f
                                    aria-selected=move || (app.list_filter.get() == f).to_string()
                                    on:click=move |_| router::set_filter(f)>
                                    {label}
                                </button>
                            }
                        })
                        .collect_view()}
                    </div>
                </Show>
            </header>
            <Show when=move || app.selected.with(|s| !s.is_empty())>
                <BulkActionBar />
            </Show>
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
            {move || {
                let Some((role, name)) = empty_folder_role.get() else { return ().into_any() };
                let has_rows = ctx.items.with(|it| it.iter().any(|i| matches!(i, Item::Row(_))));
                if !has_rows {
                    return ().into_any();
                }
                view! {
                    <div class="banner folder-banner">
                        {icon(if role == FolderRole::Trash { "trash" } else { "shield" })}
                        <span>{format!("Messages in {name} can be cleared permanently.")}</span>
                        <button class="btn danger sm" on:click=move |_| {
                            let ids: Vec<MessageId> = ctx.rows().into_iter().flat_map(|r| r.ids).collect();
                            if ids.is_empty() { return; }
                            let ok = web_sys::window()
                                .and_then(|w| w.confirm_with_message(&format!("Permanently delete {} message{} in {name}?", ids.len(), if ids.len() == 1 { "" } else { "s" })).ok())
                                .unwrap_or(false);
                            if ok {
                                sync::act(app, ids, MessageAction::Delete);
                            }
                        }>{format!("Empty {name}")}</button>
                    </div>
                }.into_any()
            }}
            <For each=move || reauth.get() key=|a| a.id.clone() let:acc>
                <ReauthBanner acc=acc />
            </For>
            <Show when=move || ctx.mailbox.get() == Mailbox::Role(FolderRole::Drafts) && ctx.query.get().is_empty()>
                <LocalDrafts />
            </Show>
            <Show when=move || ctx.query.get().is_empty() && match ctx.mailbox.get() {
                Mailbox::Role(FolderRole::Sent) => true,
                Mailbox::Folder(id) => app.folder_role(id) == FolderRole::Sent,
                _ => false,
            }>
                <OutgoingRows />
            </Show>
            <VirtualList />
            <PaneResizer />
        </section>
    }
}

#[component]
fn PaneResizer() -> impl IntoView {
    let app = app();
    let start_x = StoredValue::new(0.0f64);
    let start_w = StoredValue::new(360.0f64);
    let active_ptr = StoredValue::new(None::<i32>);
    let on_down = move |ev: leptos::ev::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        ev.prevent_default();
        let cur_w = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| el.parent_element())
            .map(|p| p.get_bounding_client_rect().width())
            .unwrap_or_else(|| app.list_width.get_untracked().unwrap_or(360) as f64);
        start_x.set_value(ev.client_x() as f64);
        start_w.set_value(cur_w);
        active_ptr.set_value(Some(ev.pointer_id()));
        app.resizing.set(true);
        if let Some(el) = ev.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            let _ = el.set_pointer_capture(ev.pointer_id());
        }
    };
    let on_move = move |ev: leptos::ev::PointerEvent| {
        if active_ptr.get_value() != Some(ev.pointer_id()) {
            return;
        }
        let next = (start_w.get_value() + (ev.client_x() as f64 - start_x.get_value())).round().clamp(280.0, 560.0) as u32;
        app.list_width.set(Some(next));
    };
    let finish = move |ev: leptos::ev::PointerEvent| {
        if active_ptr.get_value() != Some(ev.pointer_id()) {
            return;
        }
        active_ptr.set_value(None);
        app.resizing.set(false);
        app.set_list_width(app.list_width.get_untracked());
    };
    view! {
        <div class="pane-resizer hide-mobile" role="separator" aria-orientation="vertical"
            aria-label="Resize message list" title="Drag to resize · double-click to reset"
            on:pointerdown=on_down on:pointermove=on_move on:pointerup=finish on:pointercancel=finish
            on:dblclick=move |_| app.set_list_width(None)></div>
    }
}

#[component]
fn BulkActionBar() -> impl IntoView {
    let app = app();
    let ctx = expect_context::<ListCtx>();
    let selected_rows = Memo::new(move |_| {
        let sel = app.selected.get();
        ctx.items.with(|it| {
            it.iter()
                .filter_map(|i| match i {
                    Item::Row(r) if sel.contains(&r.id) => Some(r.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
    });
    let count = Memo::new(move |_| selected_rows.with(|r| r.len()));
    let total_rows = Memo::new(move |_| ctx.items.with(|it| it.iter().filter(|i| matches!(i, Item::Row(_))).count()));
    let any_unread = Memo::new(move |_| selected_rows.with(|r| r.iter().any(|x| x.unread)));
    let all_pinned = Memo::new(move |_| selected_rows.with(|r| !r.is_empty() && r.iter().all(|x| x.flagged)));
    let in_trash_like = Memo::new(move |_| {
        matches!(
            ctx.mailbox.get(),
            Mailbox::Role(FolderRole::Trash | FolderRole::Spam | FolderRole::Drafts)
        )
    });
    let run = move |action: MessageAction| {
        let ids: Vec<MessageId> = selected_rows.with_untracked(|r| r.iter().flat_map(|x| x.ids.clone()).collect());
        if !ids.is_empty() {
            sync::act(app, ids, action);
        }
        app.clear_selection();
    };
    view! {
        <div class="bulk-bar" role="toolbar" aria-label="Selected conversations">
            <button type="button" class="bulk-count" title="Select all / clear" on:click=move |_| {
                if count.get_untracked() >= total_rows.get_untracked() {
                    app.clear_selection();
                } else {
                    let all_ids: std::collections::HashSet<MessageId> = ctx.rows().into_iter().map(|r| r.id).collect();
                    app.selected.set(all_ids);
                }
            }>
                <span class="chk on">{icon("check")}</span>
                <span>{move || format!("{} selected", count.get())}</span>
            </button>
            <div class="bulk-actions">
                <Show when=move || !app.demo.get()>
                    <super::tags::TagPicker ids=Signal::derive(move || selected_rows.with(|rows|
                        rows.iter().flat_map(|row| row.ids.iter().copied()).collect())) />
                </Show>
                <button type="button" class="icon-btn sm" title=move || if all_pinned.get() { "Unpin selected" } else { "Pin selected" }
                    aria-label="Pin selected" class:pin-on=move || all_pinned.get()
                    on:click=move |_| run(if all_pinned.get_untracked() { MessageAction::Unpin } else { MessageAction::Pin })>
                    {icon("pin")}
                </button>
                <button type="button" class="icon-btn sm" title=move || if any_unread.get() { "Mark as read" } else { "Mark as unread" }
                    aria-label="Toggle read"
                    on:click=move |_| run(if any_unread.get_untracked() { MessageAction::MarkRead } else { MessageAction::MarkUnread })>
                    {move || if any_unread.get() { icon("mail-open") } else { icon("mail") }}
                </button>
                <Show when=move || selected_rows.with(|rows| rows.iter().any(|row| super::overlays::has_snoozable(app, &row.ids)))>
                    <button type="button" class="icon-btn sm" title="Snooze (s)" aria-label="Snooze"
                        on:click=move |_| {
                            let ids = selected_rows.with_untracked(|rows| rows.iter().flat_map(|r| r.ids.iter().copied()).collect());
                            super::overlays::open_snooze(app, ids);
                        }>{icon("clock")}</button>
                </Show>
                <button type="button" class="icon-btn sm" title="Archive" aria-label="Archive"
                    on:click=move |_| run(MessageAction::Archive)>{icon("archive")}</button>
                <button type="button" class="icon-btn sm" title="Move to folder…" aria-label="Move"
                    on:click=move |_| {
                        let ids: Vec<MessageId> = selected_rows.with_untracked(|r| r.iter().flat_map(|x| x.ids.clone()).collect());
                        app.clear_selection();
                        if !ids.is_empty() {
                            app.open_overlay(Overlay::Move(ids));
                        }
                    }>{icon("move")}</button>
                <button type="button" class="icon-btn sm" title=move || if in_trash_like.get() { "Delete forever" } else { "Trash" }
                    aria-label="Delete"
                    on:click=move |_| run(if in_trash_like.get_untracked() { MessageAction::Delete } else { MessageAction::Trash })>
                    {icon("trash")}
                </button>
                <button type="button" class="icon-btn sm" title="Clear selection (Esc)" aria-label="Clear selection"
                    on:click=move |_| app.clear_selection()>{icon("x")}</button>
            </div>
        </div>
    }
}

#[component]
fn OutgoingRows() -> impl IntoView {
    let app = app();
    let ctx = ctx();
    let outgoing = move || {
        let folder = match ctx.mailbox.get() {
            Mailbox::Folder(id) => Some(id),
            _ => None,
        };
        app.outgoing.with(|items| items.iter().rev().filter(|s| {
            folder.is_none_or(|id| app.role_folder(&s.request.account_id, FolderRole::Sent) == Some(id))
        }).cloned().collect::<Vec<_>>())
    };
    view! {
        <Show when=move || !outgoing().is_empty()>
            <div class="local-drafts outgoing-list">
                <For each=outgoing key=|s| s.request.client_op_id.clone() let:s>
                    <OutgoingRow send=s />
                </For>
            </div>
        </Show>
    }
}

#[component]
fn OutgoingRow(send: sync::Outgoing) -> impl IntoView {
    let app = app();
    let op = send.request.client_op_id.clone();
    let to = send.request.to.iter().chain(&send.request.cc).chain(&send.request.bcc)
        .map(display_name).collect::<Vec<_>>().join(", ");
    let subject = if send.request.subject.is_empty() { "(no subject)".into() } else { send.request.subject.clone() };
    let text = send.request.text.clone();
    view! {
        <details class="outgoing-row">
            <summary>
                <span class="ld-subj">{subject}</span>
                <span class="send-status-slot" role="status">
                    {move || app.outgoing.with(|items| items.iter().find(|s| s.request.client_op_id == op)
                        .map(|s| view! { <span class="chip send-status">{s.label(app.online.get())}</span> }))}
                </span>
                <span class="ld-to">{format!("To {to}")}</span>
            </summary>
            <div class="outgoing-text">{text}</div>
        </details>
    }
}

#[component]
fn LocalDrafts() -> impl IntoView {
    let app = app();
    let drafts = RwSignal::new(Vec::<sync::LocalDraft>::new());
    Effect::new(move |_| {
        app.compose.track();
        app.messages.track();
        app.outgoing.track();
        spawn_local(async move {
            let all = sync::drafts_all().await;
            let unsynced: Vec<sync::LocalDraft> = app.messages.with_untracked(|m| {
                all.into_iter()
                    .filter(|d| !sync::draft_is_sending(app, &d.id) && d.draft_message_id.is_none_or(|id| !m.contains_key(&id)))
                    .collect()
            });
            app.local_drafts_count.set(unsynced.len());
            drafts.set(unsynced);
        });
    });
    view! {
        <Show when=move || !drafts.get().is_empty()>
            <div class="local-drafts">
                <div class="ld-head">{icon("pencil")}"Unsynced drafts (on this device)"</div>
                <For each=move || drafts.get() key=|d| (d.id.clone(), d.updated_at as i64) let:d>
                    {
                        let d2 = d.clone();
                        let id = d.id.clone();
                        let to = d.to.iter().map(display_name).collect::<Vec<_>>().join(", ");
                        view! {
                            <div class="ld-item">
                                <button class="ld-open" on:click=move |_| {
                                    app.open_compose(d2.clone().into());
                                }>
                                    <span class="ld-subj">{if d.subject.trim().is_empty() { "(no subject)".to_string() } else { d.subject.clone() }}</span>
                                    <span class="ld-to">{if to.is_empty() { "No recipients yet".to_string() } else { format!("To {to}") }}" · "{short_time(d.updated_at as i64)}</span>
                                </button>
                                <button class="icon-btn sm" aria-label="Discard draft" title="Discard draft" on:click=move |_| {
                                    let id = id.clone();
                                    drafts.update(|items| items.retain(|d| d.id != id));
                                    app.local_drafts_count.update(|n| *n = n.saturating_sub(1));
                                    spawn_local(async move { sync::draft_delete(&id).await; });
                                }>{icon("trash")}</button>
                            </div>
                        }
                    }
                </For>
            </div>
        </Show>
    }
}

/// Troubleshooting guide for an OAuth account that needs reconnecting, as (link text, URL).
/// Keyed on `auth_kind`, which the server derives from the stored credentials, and never on
/// `provider`, which the client supplies and can disagree with the credentials (an app-password
/// Gmail account has provider Gmail). Password accounts get no OAuth help. There is deliberately
/// no wildcard arm: a new `AuthKind` must decide here. The link text does not assume a cause.
fn recovery_guide(kind: AuthKind) -> Option<(&'static str, &'static str)> {
    match kind {
        AuthKind::Password => None,
        AuthKind::GmailOauth => Some(("Open Google troubleshooting", "https://wireshock.com/guides/gmail-oauth#trouble")),
        AuthKind::MicrosoftOauth => Some(("Open Microsoft troubleshooting", "https://wireshock.com/guides/outlook-oauth#trouble")),
    }
}

#[component]
fn ReauthBanner(acc: Account) -> impl IntoView {
    let app = app();
    let id = acc.id.clone();
    let busy = RwSignal::new(false);
    let reconnect = move |_: leptos::ev::MouseEvent| {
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
    // Email, current AuthError message and troubleshooting link are derived together from the CURRENT
    // account (looked up by id), not from the snapshot the list handed us when the banner was created.
    // The memo holds only these three values, so unrelated account updates (sync time, colour, ...)
    // neither re-render the banner nor re-announce the alert. If the account is no longer in
    // AuthError, or is gone, nothing is shown.
    let current_id = acc.id.clone();
    let current = Memo::new(move |_| {
        app.accounts.with(|l| {
            l.iter().find(|x| x.id == current_id).and_then(|x| match &x.status {
                AccountStatus::AuthError { message } => Some((x.email.clone(), message.clone(), recovery_guide(x.auth_kind))),
                _ => None,
            })
        })
    });
    view! {
        {move || current.get().map(|(email, msg, guide)| { let has_guide = guide.is_some(); view! {
            <div class="banner warn" role="alert">
                {icon("alert")}
                <span class:banner-text=move || has_guide><strong>{email}</strong>" needs to be reconnected. "{msg}{guide.map(|(label, href)| view! { <a class="btn banner-link" href=href target="_blank" rel="noopener noreferrer">{label}{icon("external")}</a> })}</span>
                <button class="btn sm" disabled=move || busy.get() on:click=reconnect.clone()>"Reconnect"</button>
            </div>
        } })}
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
    let pull_start = StoredValue::new(None::<(i32, i32)>);
    let pulling = RwSignal::new(false);
    const REFRESH_THRESHOLD: f64 = 64.0;
    let refreshing = RwSignal::new(false);

    let offsets = Memo::new(move |_| {
        let compact = app.settings.with(|s| s.density == Density::Compact);
        let row_h = if compact { 64.0 } else { 92.0 };
        let bundle_h = if compact { 38.0 } else { 44.0 };
        let section_h = 28.0;
        ctx.items.with(|items| {
            let mut out = Vec::with_capacity(items.len() + 1);
            let mut y = 0.0;
            out.push(y);
            for item in items {
                y += match item {
                    Item::Section { .. } => section_h,
                    Item::Bundle { .. } => bundle_h,
                    Item::Row(_) => row_h,
                };
                out.push(y);
            }
            out
        })
    });
    // Stable item-key → index map (only recomputes when items change, never on scroll).
    let pos_map = Memo::new(move |_| {
        ctx.items.with(|it| {
            let mut map = HashMap::with_capacity(it.len());
            for (idx, item) in it.iter().enumerate() {
                map.insert(item.item_key(), idx);
            }
            map
        })
    });
    // Generous overscan keeps 120Hz trackpad/ProMotion flings free of blank flashes.
    let range = Memo::new(move |_| {
        let top = scroll_top.get();
        let h = viewport.get();
        offsets.with(|o| {
            let n = o.len().saturating_sub(1);
            let start_px = (top - 900.0).max(0.0);
            let end_px = top + h + 1100.0;
            let s = o.partition_point(|&y| y <= start_px).saturating_sub(1);
            let e = o.partition_point(|&y| y < end_px).min(n);
            (s.min(n), e)
        })
    });
    let visible_keys = Memo::new(move |_| {
        let (s, e) = range.get();
        ctx.items.with(|it| {
            let end = e.min(it.len());
            let mut keys = Vec::with_capacity(end.saturating_sub(s));
            for item in &it[s.min(end)..end] {
                keys.push(item.item_key());
            }
            keys
        })
    });
    let total = Memo::new(move |_| offsets.with(|o| *o.last().unwrap_or(&0.0)));

    // Shared reactive values lifted out of every MessageRow to eliminate ~25x duplicate Memos.
    let multi_account = Memo::new(move |_| app.accounts.with(|a| a.len() > 1));
    let account_emails = Memo::new(move |_| {
        app.accounts.with(|a| a.iter().map(|x| (x.id.clone(), x.email.clone())).collect::<HashMap<_, _>>())
    });
    let open_id = Memo::new(move |_| match app.route.get() {
        Route::Mail { open, .. } => open,
        _ => None,
    });

    let measure = move || {
        if let Some(el) = scroller.get_untracked() {
            let h = el.client_height() as f64;
            if h > 0.0 {
                viewport.set(h);
            }
        }
    };

    // Coalesce passive scroll events into one scroll_top read per frame.
    // Only touchmove can cancel scrolling, once a downward pull is recognized.
    let listeners_attached = StoredValue::new(false);
    Effect::new(move |_| {
        let Some(el) = scroller.get() else { return };
        measure();
        if listeners_attached.get_value() {
            return;
        }
        listeners_attached.set_value(true);
        let target: web_sys::EventTarget = el.clone().into();
        let opts = web_sys::AddEventListenerOptions::new();
        opts.set_passive(true);

        let raf_pending = Rc::new(Cell::new(false));
        let raf_pending_scroll = raf_pending.clone();
        let scroll_cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            if raf_pending_scroll.replace(true) {
                return;
            }
            let raf_flag = raf_pending_scroll.clone();
            let cb = Closure::once_into_js(move || {
                raf_flag.set(false);
                if let Some(Some(el)) = scroller.try_get_untracked() {
                    let top = el.scroll_top() as f64;
                    scroll_top.set(top);
                    let bottom = top + viewport.get_untracked();
                    if top > 0.0
                        && total.get_untracked() - bottom <= 240.0
                        && app.online.get_untracked()
                        && !ctx.failed_search_page.get_untracked()
                    {
                        ctx.load_search_page();
                    }
                }
            });
            if let Some(w) = web_sys::window() {
                if w.request_animation_frame(cb.as_ref().unchecked_ref()).is_err() {
                    raf_pending_scroll.set(false);
                }
            } else {
                raf_pending_scroll.set(false);
            }
        });
        let _ = target.add_event_listener_with_callback_and_add_event_listener_options(
            "scroll",
            scroll_cb.as_ref().unchecked_ref(),
            &opts,
        );

        let touch_start_cb = Closure::<dyn FnMut(web_sys::TouchEvent)>::new(move |ev: web_sys::TouchEvent| {
            let start = (el.scroll_top() <= 0 && !refreshing.get_untracked() && ev.touches().length() == 1)
                .then(|| ev.touches().get(0).map(|t| (t.client_x(), t.client_y())))
                .flatten();
            pull_start.set_value(start);
            pulling.set(false);
            pull.set(0.0);
        });
        let _ = target.add_event_listener_with_callback_and_add_event_listener_options(
            "touchstart",
            touch_start_cb.as_ref().unchecked_ref(),
            &opts,
        );

        let touch_move_cb = Closure::<dyn FnMut(web_sys::TouchEvent)>::new(move |ev: web_sys::TouchEvent| {
            let Some((x0, y0)) = pull_start.get_value() else { return };
            let Some(t) = ev.touches().get(0) else { return };
            let dx = (t.client_x() - x0).abs();
            let dy = t.client_y() - y0;
            let active = pulling.get_untracked();
            if ev.touches().length() != 1 || !ev.cancelable()
                || (!active && (dy < -6 || (dx > 6 && dx > dy)))
            {
                pull_start.set_value(None);
                pulling.set(false);
                pull.set(0.0);
                return;
            }
            if active || (dy > 6 && dy > dx) {
                ev.prevent_default();
                if !active {
                    pulling.set(true);
                }
                let distance = f64::from(dy.max(0));
                // Direct tracking up to the threshold, with resistance beyond it.
                pull.set((distance.min(REFRESH_THRESHOLD)
                    + (distance - REFRESH_THRESHOLD).max(0.0) * 0.3).min(112.0));
            }
        });
        let move_opts = web_sys::AddEventListenerOptions::new();
        move_opts.set_passive(false);
        let _ = target.add_event_listener_with_callback_and_add_event_listener_options(
            "touchmove",
            touch_move_cb.as_ref().unchecked_ref(),
            &move_opts,
        );

        let touch_end_cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
            if ev.type_() == "touchend" && pull.get_untracked() >= REFRESH_THRESHOLD {
                refreshing.set(true);
                crate::js::vibrate(8);
                spawn_local(async move {
                    sync::request_sync(app).await;
                    refreshing.try_set(false);
                });
            }
            pulling.set(false);
            pull.set(0.0);
            pull_start.set_value(None);
        });
        for event in ["touchend", "touchcancel"] {
            let _ = target.add_event_listener_with_callback_and_add_event_listener_options(
                event,
                touch_end_cb.as_ref().unchecked_ref(),
                &opts,
            );
        }

        // Keep closures alive for the component lifetime, detaching on cleanup.
        let held = StoredValue::new_local((target, scroll_cb, touch_start_cb, touch_move_cb, touch_end_cb));
        on_cleanup(move || {
            held.with_value(|(t, sc, ts, tm, te)| {
                let _ = t.remove_event_listener_with_callback("scroll", sc.as_ref().unchecked_ref());
                let _ = t.remove_event_listener_with_callback("touchstart", ts.as_ref().unchecked_ref());
                let _ = t.remove_event_listener_with_callback("touchmove", tm.as_ref().unchecked_ref());
                for event in ["touchend", "touchcancel"] {
                    let _ = t.remove_event_listener_with_callback(event, te.as_ref().unchecked_ref());
                }
            });
        });
    });
    let resize = window_event_listener(leptos::ev::resize, move |_| measure());
    on_cleanup(move || resize.remove());

    // Reset scroll and progressive page window when the mailbox changes.
    Effect::new(move |prev: Option<(Mailbox, bool)>| {
        let mb = (ctx.mailbox.get(), app.settings.with(|s| s.show_archived));
        if prev.as_ref().is_some_and(|p| p != &mb) {
            ctx.display_limit.set(sync::PAGE_SIZE);
            if let Some(el) = scroller.get_untracked() {
                el.set_scroll_top(0);
                scroll_top.set(0.0);
            }
        }
        mb
    });

    // Fetch the initial small page when opening a mailbox or category page whose
    // messages haven't been loaded from the server yet.
    Effect::new(move |_| {
        let mb = ctx.mailbox.get();
        let _folders_ready = app.folders.with(|f| f.len());
        let _filter = app.list_filter.get();
        let _preferences = app.settings.with(|s| (s.smart_inbox, s.show_archived, s.inbox_grouping.revision));
        if !ctx.query.get().is_empty() || !app.online.get() || app.loading_older.get_untracked() {
            return;
        }
        let Some(q) = mailbox_page_query(app, &mb) else { return };
        let key = mailbox_page_key(app, &mb, &q);
        let already_paged = app.older.with_untracked(|o| o.contains_key(&key));
        let local_count = ctx.items.with_untracked(|it| {
            it.iter().filter(|i| matches!(i, Item::Row(_))).count()
        });
        if !already_paged && local_count < sync::PAGE_SIZE {
            spawn_local(sync::load_older(app, key, q, None));
        }
    });

    // Keep the keyboard target visible, including virtualized bundles.
    Effect::new(move |_| {
        let open = open_id.get();
        ctx.mailbox.track();
        let key = open.map(ItemKey::Row).or_else(|| ctx.keyboard_item.get())
            .or_else(|| ctx.active_bundle.get().map(ItemKey::Bundle));
        let Some(key) = key else { return };
        let Some(el) = scroller.get() else { return };
        let idx = pos_map.with_untracked(|p| p.get(&key).copied()).or_else(|| {
            let ItemKey::Row(open) = key else { return None };
            ctx.items.with_untracked(|it| {
                it.iter().position(|i| matches!(i, Item::Row(r) if r.ids.contains(&open)))
            })
        });
        if let Some(i) = idx {
            let (y0, y1) = offsets.with_untracked(|o| (o[i], o[i + 1]));
            let top = el.scroll_top() as f64;
            let h = viewport.get_untracked();
            if y0 < top {
                el.set_scroll_top(y0 as i32);
            } else if y1 > top + h {
                el.set_scroll_top((y1 - h) as i32);
            }
        }
    });

    // Infinite loading: reveal the next local batch or fetch the next page from
    // the server when scrolling near the bottom (or when rapid archiving drops
    // the remaining rows below one viewport).
    let grow_local_window = move || {
        let visible = if ctx.mailbox.get_untracked() == Mailbox::Pinned {
            ctx.items.with_untracked(Vec::len)
        } else {
            0
        };
        ctx.display_limit.update(|n| *n = (*n).max(visible).saturating_add(sync::PAGE_SIZE));
    };
    // Infinite loading: reveal the next local batch or fetch the next page from
    // the server when scrolling near the bottom (or when rapid archiving drops
    // the remaining rows below one viewport).
    Effect::new(move |_| {
        let top = scroll_top.get();
        let h = viewport.get();
        let tot = total.get();
        let more_local = ctx.has_more_local.get();
        let _loading = app.loading_older.get();
        if !ctx.query.get_untracked().is_empty() {
            return;
        }
        let near_bottom = (top > 0.0 && tot - (top + h) <= 500.0)
            || (top == 0.0 && tot > 0.0 && tot <= h + 100.0);
        if !near_bottom {
            return;
        }
        if more_local {
            grow_local_window();
            return;
        }
        if app.loading_older.get_untracked() || !app.online.get_untracked() {
            return;
        }
        let mb = ctx.mailbox.get_untracked();
        let Some(q) = mailbox_page_query(app, &mb) else { return };
        let key = mailbox_page_key(app, &mb, &q);
        let exhausted = app.older.with_untracked(|o| matches!(o.get(&key), Some(None)));
        if exhausted {
            return;
        }
        let before = app.older.with_untracked(|o| o.get(&key).cloned().flatten()).or_else(|| {
            ctx.items.with_untracked(|it| {
                it.iter()
                    .filter_map(|i| if let Item::Row(r) = i { Some(r.date) } else { None })
                    .min()
            })
        });
        grow_local_window();
        spawn_local(sync::load_older(app, key, q, before));
    });

    let empty = Memo::new(move |_| {
        let has_local_drafts = ctx.mailbox.get() == Mailbox::Role(FolderRole::Drafts)
            && ctx.query.get().is_empty()
            && app.local_drafts_count.get() > 0;
        let has_outgoing = ctx.query.get().is_empty() && match ctx.mailbox.get() {
            Mailbox::Role(FolderRole::Sent) => app.outgoing.with(|items| !items.is_empty()),
            Mailbox::Folder(id) if app.folder_role(id) == FolderRole::Sent => app.outgoing.with(|items| {
                items.iter().any(|s| app.role_folder(&s.request.account_id, FolderRole::Sent) == Some(id))
            }),
            _ => false,
        };
        !has_local_drafts && !has_outgoing && ctx.items.with(|i| i.is_empty())
    });

    view! {
        <div class="list-scroll-area" class:pulling=move || pulling.get()
             style:--pull=move || format!("{}px", if refreshing.get() { 52.0 } else { pull.get() })>
            <div class="ptr" class:armed={move || pull.get() >= REFRESH_THRESHOLD || refreshing.get()}
                 class:refreshing=move || refreshing.get() aria-hidden="true">
                <span class="ptr-icon"
                      style:transform=move || format!("rotate({}deg)", pull.get().min(REFRESH_THRESHOLD) * 180.0 / REFRESH_THRESHOLD)>
                    <svg class="i" viewBox="0 0 24 24"><use href="#i-refresh"></use></svg>
                </span>
            </div>
            <div class="scroller" node_ref=scroller
                 role="list" aria-label="Conversations" tabindex="-1">
                <Show when=move || empty.get()>
                    {move || {
                        let searching = matches!(ctx.search_state.get(), SearchState::Loading(_));
                        let syncing = ctx.query.with(|q| q.is_empty()) && app.list_filter.get() == ListFilter::All
                            && (app.syncing.get() || app.loading_older.get());
                        if searching || syncing {
                            view! {
                                <div class="list-skeleton" role="status">
                                    <span class="sr-only">{if searching { "Searching mail…" } else { "Checking for mail…" }}</span>
                                    {(0..5).map(|_| view! {
                                        <div class="list-skeleton-row" aria-hidden="true">
                                            <span class="list-skeleton-avatar"></span>
                                            <span class="list-skeleton-lines"><span></span><span></span></span>
                                        </div>
                                    }).collect_view()}
                                </div>
                            }.into_any()
                        } else {
                            view! { <EmptyState /> }.into_any()
                        }
                    }}
                </Show>
                <div class="vlist" style:height=move || format!("{}px", total.get())>
                    <For each=move || visible_keys.get() key=|k| *k let:k>
                        {match k {
                            ItemKey::Section(id) => view! { <ListSectionHeader id pos_map offsets /> }.into_any(),
                            ItemKey::Bundle(sec) => view! { <CategoryBundle sec pos_map offsets /> }.into_any(),
                            ItemKey::Row(id) => view! { <MessageRow id pos_map offsets multi_account account_emails open_id /> }.into_any(),
                        }}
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
                    <div class="list-foot" role="status">"Loading older messages…"</div>
                </Show>
            </div>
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
                } else if app.list_filter.get() != ListFilter::All {
                    let what = match app.list_filter.get() {
                        ListFilter::Unread => "unread messages",
                        ListFilter::Pinned => "pinned messages",
                        ListFilter::Attachments => "messages with files",
                        ListFilter::All => "messages",
                    };
                    view! {
                        <div class="empty-mark muted">{icon("inbox")}</div>
                        <h2>{format!("No {what}")}</h2>
                        <p>"Nothing in this view matches the active filter."</p>
                        <button class="btn sm" on:click=move |_| router::set_filter(ListFilter::All)>"Show all"</button>
                    }.into_any()
                } else if matches!(ctx.mailbox.get(), Mailbox::Tag(_)) {
                    view! {
                        <div class="empty-mark muted">{icon("tag")}</div>
                        <h2>"No tagged emails"</h2>
                        <p>"Open an email and choose Tags to add it here."</p>
                        <a class="btn sm" href="#/all">{icon("chevron-left")}"Back to inbox"</a>
                    }.into_any()
                } else if let Mailbox::Category { account, category } = ctx.mailbox.get() {
                    let parent = match account {
                        Some(id) => Mailbox::Account(id),
                        None => Mailbox::All,
                    };
                    let back_href = router::to_hash(&Route::Mail { mailbox: parent, open: None });
                    let sec = cat_sec(category);
                    let label = category_title(app, category);
                    let ic = section_icon(sec);
                    view! {
                        <div class="empty-mark">{icon(ic)}</div>
                        <h2>{format!("No {label}")}</h2>
                        <p>"You're all caught up in this category."</p>
                        <a class="btn sm" href=back_href data-history-back="">{icon("chevron-left")}"Back to inbox"</a>
                    }.into_any()
                } else if ctx.mailbox.get() == Mailbox::Snoozed {
                    view! {
                        <div class="empty-mark muted">{icon("clock")}</div>
                        <h2>"No snoozed emails"</h2>
                        <p>"Snoozed emails will return to your inbox at the time you choose."</p>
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
fn ListSectionHeader(
    id: u8,
    pos_map: Memo<HashMap<ItemKey, usize>>,
    offsets: Memo<Vec<f64>>,
) -> impl IntoView {
    let ctx = expect_context::<ListCtx>();
    let idx = Memo::new(move |_| pos_map.with(|p| p.get(&ItemKey::Section(id)).copied()));
    let top = Memo::new(move |_| {
        idx.get()
            .and_then(|i| offsets.with(|o| o.get(i).copied()))
            .unwrap_or(0.0)
    });
    let data = Memo::new(move |_| {
        idx.get().and_then(|i| {
            ctx.items.with(|it| match it.get(i) {
                Some(Item::Section { label, meta, .. }) => Some((label.clone(), meta.clone())),
                _ => None,
            })
        })
    });
    view! {
        <div class="row-wrap list-section-row"
             style:transform=move || format!("translate3d(0,{}px,0)", top.get())
             role="presentation">
            <div class="list-section-hdr">
                <span class="list-section-label">{move || data.with(|d| d.as_ref().map(|x| x.0.clone()).unwrap_or_default())}</span>
                <span class="list-section-meta">{move || data.with(|d| d.as_ref().map(|x| x.1.clone()).unwrap_or_default())}</span>
            </div>
        </div>
    }
}

#[component]
fn CategoryBundle(
    sec: u64,
    pos_map: Memo<HashMap<ItemKey, usize>>,
    offsets: Memo<Vec<f64>>,
) -> impl IntoView {
    let app = app();
    let ctx = expect_context::<ListCtx>();
    let ic = section_icon(sec);
    let idx = Memo::new(move |_| pos_map.with(|p| p.get(&ItemKey::Bundle(sec)).copied()));
    let top = Memo::new(move |_| {
        idx.get()
            .and_then(|i| offsets.with(|o| o.get(i).copied()))
            .unwrap_or(0.0)
    });
    let data = Memo::new(move |_| {
        idx.get().and_then(|i| {
            ctx.items.with(|it| match it.get(i) {
                Some(Item::Bundle { category, count, unread, preview, ids, .. }) => {
                    Some((*category, *count, *unread, preview.clone(), ids.clone()))
                }
                _ => None,
            })
        })
    });
    let label = move || data.with(|d| d.as_ref().map(|x| category_title(app, x.0)).unwrap_or_default());
    let href = Memo::new(move |_| {
        let Some(cat) = data.with(|d| d.as_ref().map(|x| x.0)) else {
            return "#/all".to_string();
        };
        let account = match ctx.mailbox.get() {
            Mailbox::Account(id) => Some(id),
            _ => None,
        };
        router::to_hash(&Route::Mail {
            mailbox: Mailbox::Category { account, category: cat },
            open: None,
        })
    });
    let mark_all = move |ev: leptos::ev::MouseEvent| {
        ev.prevent_default();
        ev.stop_propagation();
        let Some(ids) = data.with_untracked(|d| d.as_ref().map(|x| x.4.clone())) else { return };
        let unread_ids: Vec<MessageId> = app.messages.with_untracked(|m| {
            ids.iter().filter(|i| m.get(i).is_some_and(|x| !x.flags.seen)).copied().collect()
        });
        sync::act(app, unread_ids, MessageAction::MarkRead);
    };
    let can_archive_all = sec != SEC_PINNED;
    let archive_all = move |ev: leptos::ev::MouseEvent| {
        ev.prevent_default();
        ev.stop_propagation();
        if let Some(ids) = data.with_untracked(|d| d.as_ref().map(|x| x.4.clone())) {
            sync::act(app, ids, MessageAction::Archive);
        }
    };
    let has_unread = move || data.with(|d| d.as_ref().is_some_and(|x| x.2 > 0));
    let count_text = move || {
        data.with(|d| match d.as_ref() {
            Some(x) if x.2 > 0 => format!("{} new", x.2),
            Some(x) => format!("{}", x.1),
            None => String::new(),
        })
    };
    let aria_label = move || {
        let name = label();
        data.with(|d| match d.as_ref() {
            Some(x) if x.2 > 0 => format!("{name}, {} new", x.2),
            Some(x) if x.1 == 1 => format!("{name}, 1 message"),
            Some(x) => format!("{name}, {} messages", x.1),
            None => name,
        })
    };
    view! {
        <div class="row-wrap category-row"
             style:transform=move || format!("translate3d(0,{}px,0)", top.get())
             role="listitem">
            <a class="category-link" class:has-unread=has_unread data-ws-bundle=sec
               class:keyboard-current=move || ctx.keyboard_item.get() == Some(ItemKey::Bundle(sec))
               aria-label=aria_label
               aria-current=move || (ctx.active_bundle.get() == Some(sec)).then_some("page")
               href=move || href.get()>
                <span class=format!("sec-ic sec-{sec}") aria-hidden="true">{icon(ic)}</span>
                <span class="category-main">
                    <span class="category-name">{label}</span>
                    {move || data.with(|d| d.as_ref().and_then(|x| x.3.clone()))
                        .map(|preview| view! {
                            <span class="category-sep" aria-hidden="true">"·"</span>
                            <span class="category-preview">{preview}</span>
                        })}
                </span>
                <span class="category-count" aria-hidden="true">{count_text}</span>
                <span class="category-chevron" aria-hidden="true">{icon("chevron-right")}</span>
            </a>
            <div class="row-hover-actions" role="group" aria-label=move || format!("{} quick actions", label())>
                <Show when=has_unread>
                    <button type="button" class="icon-btn sm" on:click=mark_all title="Mark all as read" aria-label="Mark all as read">
                        {icon("check-all")}
                    </button>
                </Show>
                {can_archive_all.then(|| view! {
                    <button type="button" class="icon-btn sm" on:click=archive_all
                        title=format!("Archive all {}", label()) aria-label=format!("Archive all {}", label())>
                        {icon("archive")}
                    </button>
                })}
            </div>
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
fn MessageRow(
    id: MessageId,
    pos_map: Memo<HashMap<ItemKey, usize>>,
    offsets: Memo<Vec<f64>>,
    multi_account: Memo<bool>,
    account_emails: Memo<HashMap<AccountId, String>>,
    open_id: Memo<Option<MessageId>>,
) -> impl IntoView {
    let app = app();
    let ctx = expect_context::<ListCtx>();
    let idx = Memo::new(move |_| pos_map.with(|p| p.get(&ItemKey::Row(id)).copied()));
    let top = Memo::new(move |_| {
        idx.get()
            .and_then(|i| offsets.with(|o| o.get(i).copied()))
            .unwrap_or(0.0)
    });
    // Memo with PartialEq: when an archive shifts rows above, `idx` and `top`
    // change (updating only translate3d), while `row_sig` compares equal and
    // skips every inner DOM update on surviving rows!
    let row_sig = Memo::new(move |_| {
        idx.get().and_then(|i| {
            ctx.items.with(|it| match it.get(i) {
                Some(Item::Row(r)) => Some(r.clone()),
                _ => None,
            })
        })
    });
    let Some(init) = row_sig.get_untracked() else {
        return ().into_any();
    };

    let dx = RwSignal::new(0.0f64);
    let start = StoredValue::new(None::<(f64, f64)>);
    let swiping = StoredValue::new(false);
    let suppress_click = RwSignal::new(false);
    let settling = RwSignal::new(false);
    let is_open = Memo::new(move |_| {
        let Some(o) = open_id.get() else { return false };
        o == id || row_sig.with(|r| r.as_ref().is_some_and(|x| x.ids.contains(&o)))
    });
    let href = move || router::to_hash(&Route::Mail { mailbox: ctx.mailbox.get(), open: Some(id) });

    let swipe_left = Memo::new(move |_| {
        let s = app.settings.with(|s| s.swipe_left);
        row_sig.with(|r| r.as_ref().map(|x| swipe_visual(s, x)).unwrap_or(("x", "", "sw-none")))
    });
    let swipe_right = Memo::new(move |_| {
        let s = app.settings.with(|s| s.swipe_right);
        row_sig.with(|r| r.as_ref().map(|x| swipe_visual(s, x)).unwrap_or(("x", "", "sw-none")))
    });

    let on_down = move |ev: leptos::ev::PointerEvent| {
        if ev.pointer_type() == "mouse" || !ev.is_primary() {
            return;
        }
        start.set_value(Some((ev.client_x() as f64, ev.client_y() as f64)));
        swiping.set_value(false);
        settling.set(false);
    };
    let on_move = move |ev: leptos::ev::PointerEvent| {
        if !ev.is_primary() {
            return;
        }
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
            let v = if allowed { ddx } else { 0.0 };
            dx.set(v.clamp(-260.0, 260.0));
        }
    };
    let on_up = move |ev: leptos::ev::PointerEvent| {
        if !ev.is_primary() {
            return;
        }
        if swiping.get_value() {
            suppress_click.set(true);
            let d = dx.get_untracked();
            let s = app.settings.get_untracked();
            settling.set(true);
            if let Some(row) = row_sig.get_untracked().filter(|_| ev.type_() == "pointerup") {
                if d < -96.0 && s.swipe_left != SwipeAction::None {
                    crate::js::vibrate(10);
                    perform_swipe(app, s.swipe_left, &row);
                } else if d > 96.0 && s.swipe_right != SwipeAction::None {
                    crate::js::vibrate(10);
                    perform_swipe(app, s.swipe_right, &row);
                }
            }
            dx.set(0.0);
            set_timeout(move || { suppress_click.try_set(false); }, std::time::Duration::from_millis(60));
        }
        start.set_value(None);
        swiping.set_value(false);
    };
    let is_selected = Memo::new(move |_| app.selected.with(|s| s.contains(&id)));
    let toggle_select = move |shift: bool| {
        if shift {
            if let Some(anchor) = app.last_selected.get_value() {
                let rows = ctx.rows();
                if let (Some(a), Some(b)) = (rows.iter().position(|x| x.id == anchor), rows.iter().position(|x| x.id == id)) {
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    app.selected.update(|s| {
                        for x in &rows[lo..=hi] {
                            s.insert(x.id);
                        }
                    });
                    return;
                }
            }
        }
        app.selected.update(|s| {
            if !s.remove(&id) {
                s.insert(id);
            }
        });
        app.last_selected.set_value(Some(id));
    };

    let on_click = move |ev: leptos::ev::MouseEvent| {
        if suppress_click.get_untracked() {
            ev.prevent_default();
            return;
        }
        if ev.meta_key() || ev.ctrl_key() || ev.shift_key() {
            ev.prevent_default();
            toggle_select(ev.shift_key());
            return;
        }
        if row_sig.with_untracked(|r| r.as_ref().is_some_and(|x| x.draft))
            && ctx.mailbox.get_untracked() == Mailbox::Role(FolderRole::Drafts)
        {
            ev.prevent_default();
            open_compose_draft(app, id);
        }
    };

    let open_actions = move |x: f64, y: f64| {
        let Some(row) = row_sig.get_untracked() else { return };
        let sel = app.selected.get_untracked();
        if sel.len() > 1 && sel.contains(&id) {
            let sel_rows: Vec<Row> = ctx.rows().into_iter().filter(|x| sel.contains(&x.id)).collect();
            let all_ids: Vec<MessageId> = sel_rows.iter().flat_map(|x| x.ids.clone()).collect();
            let unread = sel_rows.iter().any(|x| x.unread);
            let flagged = sel_rows.iter().all(|x| x.flagged);
            app.open_context_menu(ContextMenu::Message {
                x,
                y,
                row_id: row.id,
                ids: all_ids,
                account_id: row.account_id,
                from: row.from,
                subject: row.subject,
                unread,
                flagged,
                draft: false,
                category: row.category,
                role: row.role,
                conv_count: sel_rows.len(),
            });
        } else {
            app.open_context_menu(ContextMenu::Message {
                x,
                y,
                row_id: row.id,
                ids: row.ids,
                account_id: row.account_id,
                from: row.from,
                subject: row.subject,
                unread: row.unread,
                flagged: row.flagged,
                draft: row.draft,
                category: row.category,
                role: row.role,
                conv_count: 1,
            });
        }
    };

    let actions_at_target = move |target: Option<web_sys::EventTarget>| {
        if let Some(element) = target.and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            let rect = element.get_bounding_client_rect();
            open_actions(rect.right(), rect.bottom());
        }
    };

    let quick_act = move |ev: leptos::ev::MouseEvent, action: MessageAction| {
        ev.prevent_default();
        ev.stop_propagation();
        let Some(row) = row_sig.get_untracked() else { return };
        let open_match = open_id.get_untracked().is_some_and(|o| row.ids.contains(&o));
        let leaves = matches!(
            action,
            MessageAction::Archive | MessageAction::Trash | MessageAction::Delete | MessageAction::NotSpam | MessageAction::Spam
        );
        if open_match && leaves {
            super::reader::act_on_open(app, action);
        } else {
            sync::act(app, row.ids, action);
        }
    };

    let date_memo = Memo::new(move |_| {
        row_sig.with(|r| r.as_ref().map(|x| match x.snoozed_until {
            Some(until) if ctx.mailbox.get() == Mailbox::Snoozed => short_time(until),
            _ => short_time(x.date),
        }).unwrap_or_default())
    });
    let account_id = StoredValue::new(init.account_id.clone());
    let account_title = move || {
        account_id.with_value(|aid| account_emails.with(|m| m.get(aid).cloned().unwrap_or_default()))
    };
    let is_unread = move || row_sig.with(|r| r.as_ref().is_some_and(|x| x.unread));
    let is_flagged = move || row_sig.with(|r| r.as_ref().is_some_and(|x| x.flagged));
    let is_draft = move || row_sig.with(|r| r.as_ref().is_some_and(|x| x.draft));
    let outgoing_label = Memo::new(move |_| {
        let online = app.online.get();
        let row = row_sig.get()?;
        app.messages.with(|messages| {
            let thread = &messages.get(&row.id)?.thread_id;
            app.outgoing.with(|items| {
                items.iter().rev().find(|s| {
                    s.anchor().is_some_and(|id| row.ids.contains(&id)
                        || messages.get(&id).is_some_and(|m| m.account_id == row.account_id && &m.thread_id == thread))
                }).map(|s| s.label(online))
            })
        })
    });
    let in_trash_like = move || {
        row_sig.with(|r| r.as_ref().is_some_and(|x| matches!(x.role, FolderRole::Trash | FolderRole::Spam | FolderRole::Drafts)))
    };
    let in_archived = move || {
        row_sig.with(|r| r.as_ref().is_some_and(|x| matches!(x.role, FolderRole::Archive | FolderRole::All | FolderRole::Trash | FolderRole::Spam)))
    };

    view! {
        <div class="row-wrap" class:settle=move || settling.get()
             style:--swipe-offset=move || format!("{}px", dx.get())
             style:transform=move || format!("translate3d(0,{}px,0)", top.get()) role="listitem">
            <div class=move || format!("swipe-bg left {}", swipe_right.get().2)
                 class:armed={move || dx.get() > 96.0}
                 aria-hidden="true">
                {move || icon(swipe_right.get().0)}<span>{move || swipe_right.get().1}</span>
            </div>
            <div class=move || format!("swipe-bg right {}", swipe_left.get().2)
                 class:armed={move || dx.get() < -96.0}
                 aria-hidden="true">
                <span>{move || swipe_left.get().1}</span>{move || icon(swipe_left.get().0)}
            </div>
            <div class="row"
               class:unread=is_unread class:open=move || is_open.get()
               class:keyboard-current=move || ctx.keyboard_item.with(|item| match item {
                   Some(ItemKey::Row(target)) => *target == id || row_sig.with(|row| row.as_ref().is_some_and(|row| row.ids.contains(target))),
                   _ => false,
               }) class:selected=move || is_selected.get()
               style:--wire-c=move || row_sig.with(|r| r.as_ref().map(|x| x.color.clone()).unwrap_or_default())
               on:pointerdown=on_down on:pointermove=on_move on:pointerup=on_up on:pointercancel=on_up
               on:contextmenu=move |ev| {
                   ev.prevent_default();
                   ev.stop_propagation();
                   open_actions(ev.client_x() as f64, ev.client_y() as f64);
               }>
                <a class="row-link" href=href on:click=on_click data-ws-row=id
                   on:keydown=move |ev| {
                       if ev.key() == "ContextMenu" || (ev.shift_key() && ev.key() == "F10") {
                           ev.prevent_default();
                           actions_at_target(ev.current_target());
                       }
                   }
                   aria-current=move || is_open.get().then_some("true")
                   aria-label=move || row_sig.with(|r| match r {
                       Some(x) => format!("{}{}, {}, {}", if x.unread { "Unread, " } else { "" }, x.who, x.subject, date_memo.get()),
                       None => String::new(),
                   })></a>
                <span class="row-unread" aria-hidden="true"></span>
                <button type="button" class="row-avatar-btn" aria-label=move || row_sig.with(|r| r.as_ref().map(|x| format!("Select conversation from {}", x.who)).unwrap_or_else(|| "Select conversation".into()))
                    aria-pressed=move || is_selected.get().to_string()
                    on:click=move |ev| {
                        ev.prevent_default();
                        ev.stop_propagation();
                        if !suppress_click.get_untracked() {
                            toggle_select(ev.shift_key());
                        }
                    }>
                    <Avatar addr=init.from.clone() />
                    <span class="row-chk" class:on=move || is_selected.get()>{icon("check")}</span>
                </button>
                <span class="row-main">
                    <span class="row-top">
                        <span class="row-who">{move || row_sig.with(|r| r.as_ref().map(|x| x.who.clone()).unwrap_or_default())}</span>
                        <Show when=move || row_sig.with(|r| r.as_ref().is_some_and(|x| x.count > 1))>
                            <span class="row-count">{move || row_sig.with(|r| r.as_ref().map(|x| x.count).unwrap_or(0))}</span>
                        </Show>
                        <Show when=move || is_draft() && outgoing_label.get().is_none()>
                            <span class="chip draft">"Draft"</span>
                        </Show>
                        <span class="send-status-slot" role="status">
                            {move || outgoing_label.get().map(|label| view! { <span class="chip send-status">{label}</span> })}
                        </span>
                        <span class="row-meta">
                            <Show when=move || row_sig.with(|r| r.as_ref().is_some_and(|x| x.pending))>
                                <span class="queued" title="Awaiting sync">{icon("clock")}</span>
                            </Show>
                            <Show when=move || row_sig.with(|r| r.as_ref().is_some_and(|x| x.attach))>
                                <span class="meta-ic" title="Has attachments">{icon("paperclip")}</span>
                            </Show>
                            <Show when=is_flagged>
                                <button type="button" class="meta-ic pin pin-btn" title="Unpin" aria-label="Unpin"
                                    on:click=move |ev| quick_act(ev, MessageAction::Unpin)>{icon("pin")}</button>
                            </Show>
                            <Show when=move || multi_account.get()>
                                <span class="row-acc-dot" title=account_title>{move || dot(row_sig.with(|r| r.as_ref().map(|x| x.color.clone()).unwrap_or_default()))}</span>
                            </Show>
                            <time title=move || row_sig.with(|r| r.as_ref().and_then(|x| x.snoozed_until)
                                .map(|until| format!("Returns {}", crate::js::fmt_full(until as f64))))>
                                {move || date_memo.get()}
                            </time>
                        </span>
                    </span>
                    <span class="row-subject">
                        <span class="row-subject-text">{move || row_sig.with(|r| r.as_ref().map(|x| x.subject.clone()).unwrap_or_default())}</span>
                        {move || {
                            let ids = row_sig.with(|r| r.as_ref().map(|r| r.tag_ids.clone()).unwrap_or_default());
                            let tags = app.settings.with(|s| s.tags.tags.iter().filter(|tag| ids.contains(&tag.id)).take(3).cloned().collect::<Vec<_>>());
                            (!tags.is_empty()).then(|| view! {
                                <span class="row-mail-tags">
                                    {tags.into_iter().map(|tag| view! {
                                        <span class="mail-tag-icon" style:--mail-tag-color=tag.color title=tag.name.clone()
                                            role="img" aria-label=tag.name>{tag.emoji}</span>
                                    }).collect_view()}
                                </span>
                            })
                        }}
                    </span>
                    <span class="row-snippet">{move || row_sig.with(|r| r.as_ref().map(|x| x.snippet.clone()).unwrap_or_default())}</span>
                </span>
                <button type="button" class="icon-btn row-more" aria-label="Conversation actions" aria-haspopup="menu"
                    on:click=move |ev| {
                        if !suppress_click.get_untracked() {
                            actions_at_target(ev.current_target());
                        }
                    }>{icon("more")}</button>
                <div class="row-hover-actions" role="group" aria-label="Quick actions">
                    <Show when=move || !is_draft()>
                        <button type="button" class="icon-btn sm" class:pin-on=is_flagged
                            title=move || if is_flagged() { "Unpin (p)" } else { "Pin (p)" }
                            aria-label=move || if is_flagged() { "Unpin" } else { "Pin" }
                            on:click=move |ev| quick_act(ev, if is_flagged() { MessageAction::Unpin } else { MessageAction::Pin })>
                            {icon("pin")}
                        </button>
                        <button type="button" class="icon-btn sm"
                            title=move || if is_unread() { "Mark as read" } else { "Mark as unread (u)" }
                            aria-label=move || if is_unread() { "Mark as read" } else { "Mark as unread" }
                            on:click=move |ev| quick_act(ev, if is_unread() { MessageAction::MarkRead } else { MessageAction::MarkUnread })>
                            {move || icon(if is_unread() { "mail-open" } else { "mail" })}
                        </button>
                        <button type="button" class="icon-btn sm"
                            title=move || if in_archived() { "Move to Inbox" } else { "Archive (e)" }
                            aria-label=move || if in_archived() { "Move to Inbox" } else { "Archive" }
                            on:click=move |ev| quick_act(ev, if in_archived() { MessageAction::NotSpam } else { MessageAction::Archive })>
                            {move || icon(if in_archived() { "inbox" } else { "archive" })}
                        </button>
                    </Show>
                    <button type="button" class="icon-btn sm"
                        title=move || if in_trash_like() { "Delete forever" } else { "Move to Trash (#)" }
                        aria-label=move || if in_trash_like() { "Delete forever" } else { "Trash" }
                        on:click=move |ev| quick_act(ev, if in_trash_like() { MessageAction::Delete } else { MessageAction::Trash })>
                        {icon("trash")}
                    </button>
                </div>
            </div>
        </div>
    }.into_any()
}
