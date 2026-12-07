//! Global reactive application state (provided via context).
use crate::router::{self, Location, Panel, Route};
use leptos::prelude::*;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use wireshock_types::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Booting,
    SignedOut,
    Ready,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

pub type Action = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct Toast {
    pub id: u32,
    pub version: u32,
    pub text: String,
    pub kind: ToastKind,
    pub action: Option<(String, Action)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ComposeMode {
    New,
    Reply,
    ReplyAll,
    Forward,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComposeInit {
    pub mode: ComposeMode,
    pub account_id: Option<AccountId>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub html: String,
    pub quote_html: String,
    pub reply_to_id: Option<MessageId>,
    pub forward_of_id: Option<MessageId>,
    pub draft_id: Option<String>,
    /// Server IMAP draft message id when editing/syncing a server draft.
    pub draft_message_id: Option<MessageId>,
    pub attachments: Vec<OutgoingAttachment>,
}

impl ComposeInit {
    pub fn blank() -> Self {
        Self {
            mode: ComposeMode::New,
            account_id: None,
            to: vec![],
            cc: vec![],
            bcc: vec![],
            subject: String::new(),
            html: String::new(),
            quote_html: String::new(),
            reply_to_id: None,
            forward_of_id: None,
            draft_id: None,
            draft_message_id: None,
            attachments: vec![],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ListFilter {
    #[default]
    All,
    Unread,
    Pinned,
    Attachments,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ContextMenu {
    Message {
        x: f64,
        y: f64,
        row_id: MessageId,
        ids: Vec<MessageId>,
        account_id: AccountId,
        from: Address,
        subject: String,
        unread: bool,
        flagged: bool,
        draft: bool,
        category: Category,
        role: FolderRole,
        conv_count: usize,
    },
    Sidebar {
        x: f64,
        y: f64,
        mailbox: crate::router::Mailbox,
        account_id: Option<AccountId>,
        label: String,
        unread: u32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Overlay {
    None,
    Help,
    Palette,
    Move(Vec<MessageId>),
    Snooze(Vec<MessageId>),
    Backup,
    Restore,
}

#[derive(Clone, Copy)]
pub struct App {
    pub phase: RwSignal<Phase>,
    pub user: RwSignal<Option<User>>,
    pub methods: RwSignal<AuthMethods>,
    pub accounts: RwSignal<Vec<Account>>,
    pub folders: RwSignal<HashMap<FolderId, Folder>>,
    pub messages: RwSignal<HashMap<MessageId, MessageSummary>>,
    pub settings: RwSignal<Settings>,
    pub route: RwSignal<Route>,
    pub location: RwSignal<Location>,
    /// Message ids with queued (not yet acknowledged) mutations.
    pub pending: RwSignal<HashMap<MessageId, u32>>,
    pub outbox_count: RwSignal<usize>,
    pub online: RwSignal<bool>,
    pub syncing: RwSignal<bool>,
    pub toasts: RwSignal<Vec<Toast>>,
    pub compose: RwSignal<Option<ComposeInit>>,
    compose_snapshot: StoredValue<Option<(String, ComposeInit)>>,
    pub compose_save: StoredValue<Option<Rc<dyn Fn() -> ComposeInit>>, LocalStorage>,
    pub compose_minimized: RwSignal<bool>,
    pub search: RwSignal<String>,
    pub list_filter: RwSignal<ListFilter>,
    pub selected: RwSignal<HashSet<MessageId>>,
    pub last_selected: StoredValue<Option<MessageId>>,
    pub context_menu: RwSignal<Option<ContextMenu>>,
    context_payload: StoredValue<Option<(String, ContextMenu)>>,
    pub local_drafts_count: RwSignal<usize>,
    pub sidebar_collapsed: RwSignal<bool>,
    pub reader_fullscreen: RwSignal<bool>,
    pub list_width: RwSignal<Option<u32>>,
    pub resizing: RwSignal<bool>,
    pub drawer: RwSignal<bool>,
    pub overlay: RwSignal<Overlay>,
    pub bodies: RwSignal<HashMap<MessageId, MessageDetail>>,
    pub dark: RwSignal<bool>,
    pub update_ready: RwSignal<bool>,
    pub cursor: StoredValue<i64>,
    pub demo: RwSignal<bool>,
    /// Paging state for older mail per mailbox key: `Some(before)` or `None` when exhausted.
    pub older: RwSignal<HashMap<String, Option<i64>>>,
    pub loading_older: RwSignal<bool>,
    pub toast_seq: StoredValue<u32>,
    /// `GET /api/info` (instance name, signup policy, public URL).
    pub server_info: RwSignal<Option<ServerInfo>>,
    pub usage: RwSignal<Option<Usage>>,
    /// Authoritative server-computed conversation counts per Smart Inbox category & Pinned.
    pub inbox_counts: RwSignal<InboxCounts>,
}

fn load_sidebar_collapsed() -> bool {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|ls| ls.get_item("wsSidebarCollapsed").ok().flatten())
        .is_some_and(|v| v == "1")
}

fn load_list_width() -> Option<u32> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|ls| ls.get_item("wsListWidth").ok().flatten())
        .and_then(|v| v.parse::<u32>().ok())
        .map(|w| w.clamp(280, 560))
}

impl App {
    pub fn new() -> Self {
        Self {
            phase: RwSignal::new(Phase::Booting),
            user: RwSignal::new(None),
            methods: RwSignal::new(AuthMethods::default()),
            accounts: RwSignal::new(vec![]),
            folders: RwSignal::new(HashMap::new()),
            messages: RwSignal::new(HashMap::new()),
            settings: RwSignal::new(Settings::default()),
            route: RwSignal::new(Route::default()),
            location: RwSignal::new(Location::default()),
            pending: RwSignal::new(HashMap::new()),
            outbox_count: RwSignal::new(0),
            online: RwSignal::new(true),
            syncing: RwSignal::new(false),
            toasts: RwSignal::new(vec![]),
            compose: RwSignal::new(None),
            compose_snapshot: StoredValue::new(None),
            compose_save: StoredValue::new_local(None),
            compose_minimized: RwSignal::new(false),
            search: RwSignal::new(String::new()),
            list_filter: RwSignal::new(ListFilter::All),
            selected: RwSignal::new(HashSet::new()),
            last_selected: StoredValue::new(None),
            context_menu: RwSignal::new(None),
            context_payload: StoredValue::new(None),
            local_drafts_count: RwSignal::new(0),
            sidebar_collapsed: RwSignal::new(load_sidebar_collapsed()),
            reader_fullscreen: RwSignal::new(false),
            list_width: RwSignal::new(load_list_width()),
            resizing: RwSignal::new(false),
            drawer: RwSignal::new(false),
            overlay: RwSignal::new(Overlay::None),
            bodies: RwSignal::new(HashMap::new()),
            dark: RwSignal::new(false),
            update_ready: RwSignal::new(false),
            cursor: StoredValue::new(0),
            demo: RwSignal::new(false),
            older: RwSignal::new(HashMap::new()),
            loading_older: RwSignal::new(false),
            toast_seq: StoredValue::new(1),
            server_info: RwSignal::new(None),
            usage: RwSignal::new(None),
            inbox_counts: RwSignal::new(InboxCounts::default()),
        }
    }

    pub fn toast(&self, text: impl Into<String>) {
        self.push_toast(text.into(), ToastKind::Info, None, 4000);
    }
    pub fn toast_ok(&self, text: impl Into<String>) {
        self.push_toast(text.into(), ToastKind::Success, None, 3500);
    }
    pub fn toast_err(&self, text: impl Into<String>) {
        self.push_toast(text.into(), ToastKind::Error, None, 6000);
    }
    pub fn toast_action(&self, text: impl Into<String>, label: &str, ttl: u32, f: impl Fn() + Send + Sync + 'static) -> u32 {
        self.push_toast(text.into(), ToastKind::Info, Some((label.to_string(), Arc::new(f))), ttl)
    }

    pub fn push_toast(&self, text: String, kind: ToastKind, action: Option<(String, Action)>, ttl: u32) -> u32 {
        self.upsert_toast(None, text, kind, action, ttl)
    }

    /// Update an existing toast in place (refreshing its text, action, and
    /// auto-dismiss timer) or push a new one if `existing_id` is absent or gone.
    pub fn upsert_toast(
        &self,
        existing_id: Option<u32>,
        text: String,
        kind: ToastKind,
        action: Option<(String, Action)>,
        ttl: u32,
    ) -> u32 {
        let mut target_id = 0;
        let mut target_ver = 1;
        let mut updated = false;
        if let Some(eid) = existing_id {
            self.toasts.update(|t| {
                if let Some(existing) = t.iter_mut().find(|x| x.id == eid) {
                    existing.version = existing.version.wrapping_add(1);
                    existing.text = text.clone();
                    existing.kind = kind;
                    existing.action = action.clone();
                    target_id = eid;
                    target_ver = existing.version;
                    updated = true;
                }
            });
        }
        if !updated {
            target_id = self.toast_seq.get_value();
            self.toast_seq.set_value(target_id + 1);
            target_ver = 1;
            self.toasts.update(|t| {
                t.push(Toast { id: target_id, version: target_ver, text, kind, action });
                if t.len() > 3 {
                    t.remove(0);
                }
            });
        }
        let toasts = self.toasts;
        if ttl > 0 {
            set_timeout(
                move || toasts.update(|t| t.retain(|x| !(x.id == target_id && x.version == target_ver))),
                std::time::Duration::from_millis(ttl as u64),
            );
        }
        target_id
    }

    pub fn dismiss_toast(&self, id: u32) {
        self.toasts.update(|t| t.retain(|x| x.id != id));
    }

    pub fn account(&self, id: &str) -> Option<Account> {
        self.accounts.with_untracked(|a| a.iter().find(|x| x.id == id).cloned())
    }

    pub fn visible_unread(&self, folder: &Folder) -> u32 {
        self.inbox_counts.with(|counts| {
            folder.unread.saturating_sub(counts.snoozed_unread.get(&folder.id).copied().unwrap_or(0))
        })
    }

    pub fn folder_role(&self, folder_id: FolderId) -> FolderRole {
        self.folders.with_untracked(|f| f.get(&folder_id).map(|f| f.role).unwrap_or(FolderRole::Other))
    }

    /// Folder of the given role for an account (Archive falls back to All Mail).
    pub fn role_folder(&self, account_id: &str, role: FolderRole) -> Option<FolderId> {
        self.folders.with_untracked(|f| {
            let find = |r: FolderRole| f.values().find(|x| x.account_id == account_id && x.role == r).map(|x| x.id);
            find(role).or_else(|| if role == FolderRole::Archive { find(FolderRole::All) } else { None })
        })
    }

    pub fn instance_name(&self) -> Option<String> {
        self.server_info.with(|i| i.as_ref().and_then(|i| i.instance_name.clone()).filter(|n| !n.trim().is_empty()))
    }

    /// Authoritative conversation counts for a Smart Inbox category or Pinned,
    /// optionally scoped to one account. Returns `None` before counts load.
    pub fn category_count(&self, account: Option<&str>, cat: crate::router::InboxCategory) -> Option<CategoryCount> {
        self.inbox_counts.with(|ic| {
            if ic.accounts.is_empty() {
                return None;
            }
            let mut out = CategoryCount::default();
            for a in &ic.accounts {
                if account.is_some_and(|aid| a.account_id != aid) {
                    continue;
                }
                let c = cat.mail_category().map_or(a.pinned, |category| a.bucket(category));
                out.total = out.total.saturating_add(c.total);
                out.unread = out.unread.saturating_add(c.unread);
            }
            Some(out)
        })
    }

    pub fn clear_search(&self) {
        self.search.set(String::new());
        if matches!(self.route.get_untracked(), Route::Mail { mailbox: crate::router::Mailbox::Search(_), .. }) {
            router::close_search();
        }
    }

    pub fn open_compose(&self, init: ComposeInit) {
        let id = init.draft_id.clone().unwrap_or_else(crate::js::random_id);
        let compose_id = self.location.with_untracked(|location| location.compose_id().map(str::to_string));
        if compose_id.as_deref() == Some(id.as_str()) {
            router::set_compose_minimized(false);
            return;
        }
        if let Some(save) = self.compose_save.try_update_value(Option::take).flatten() {
            save();
        }
        if let Some(message_id) = init.draft_message_id {
            if let Some(storage) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) {
                let _ = storage.set_item(&format!("ws-compose:{id}"), &message_id.to_string());
            }
        }
        self.compose_snapshot.set_value(Some((id.clone(), init)));
        router::open_compose(id);
    }

    pub fn finish_compose(&self) {
        self.compose_save.set_value(None);
        self.compose_snapshot.set_value(None);
        if let Some(id) = self.location.with_untracked(|location| location.compose_id().map(str::to_owned)) {
            if let Some(storage) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) {
                let _ = storage.remove_item(&format!("ws-compose:{id}"));
            }
        }
    }

    pub async fn restore_compose(&self) {
        if self.compose_snapshot.with_value(Option::is_some) {
            return;
        }
        let Some(id) = self.location.with_untracked(|location| {
            location.compose_id().filter(|id| !id.is_empty()).map(str::to_string)
        }) else { return };
        let draft = crate::sync::draft_get(&id).await;
        let init = if let Some(draft) = draft {
            Some(ComposeInit::from(draft))
        } else {
            let message_id = web_sys::window().and_then(|w| w.session_storage().ok().flatten())
                .and_then(|storage| storage.get_item(&format!("ws-compose:{id}")).ok().flatten())
                .and_then(|id| id.parse().ok());
            match message_id {
                Some(message_id) => crate::ui::compose::server_draft_init(*self, message_id).await,
                None => None,
            }
        };
        if let Some(init) = init {
            if self.location.with_untracked(|location| location.compose_id() == Some(id.as_str())) {
                self.compose.set(Some(init));
            }
        }
    }

    pub fn apply_location(&self, location: Location) {
        let previous = self.location.get_untracked();
        let old_compose = previous.compose_id();
        let new_compose = location.compose_id();
        if old_compose != new_compose {
            if let Some(save) = self.compose_save.try_update_value(Option::take).flatten() {
                if let Some(id) = old_compose {
                    self.compose_snapshot.set_value(Some((id.to_string(), save())));
                }
            }
            let init = new_compose.map(|id| {
                self.compose_snapshot.with_value(|snapshot| snapshot.as_ref()
                    .filter(|(key, _)| key == id).map(|(_, init)| init.clone()))
                    .unwrap_or_else(ComposeInit::blank)
            });
            self.compose.set(init);
        }
        let overlay = location.panels.iter().rev().find_map(|panel| Some(match panel {
            Panel::Palette => Overlay::Palette,
            Panel::Help => Overlay::Help,
            Panel::Move(ids) => Overlay::Move(ids.clone()),
            Panel::Snooze(ids) => Overlay::Snooze(ids.clone()),
            Panel::Backup => Overlay::Backup,
            Panel::Restore => Overlay::Restore,
            _ => return None,
        })).unwrap_or(Overlay::None);
        if self.overlay.get_untracked() != overlay {
            self.overlay.set(overlay);
        }
        self.drawer.set(location.panels.contains(&Panel::Drawer));
        self.compose_minimized.set(location.panels.contains(&Panel::ComposeMinimized));
        self.reader_fullscreen.set(location.panels.contains(&Panel::ReaderFullscreen));
        if self.list_filter.get_untracked() != location.filter {
            self.list_filter.set(location.filter);
        }
        if previous.route != location.route {
            let changed_mailbox = match (&previous.route, &location.route) {
                (Route::Mail { mailbox: a, .. }, Route::Mail { mailbox: b, .. }) => a != b,
                _ => true,
            };
            if changed_mailbox {
                let query = match &location.route {
                    Route::Mail { mailbox: router::Mailbox::Search(query), .. } => query.clone(),
                    _ => String::new(),
                };
                self.search.set(query);
            }
            self.route.set(location.route.clone());
        }
        if previous != location {
            let context_menu = self.context_payload.with_value(|payload| payload.as_ref()
                .filter(|(id, _)| location.panels.contains(&Panel::ContextMenu(id.clone())))
                .map(|(_, menu)| menu.clone()));
            if self.context_menu.get_untracked() != context_menu {
                self.context_menu.set(context_menu);
            }
            self.location.set(location);
        }
    }

    pub fn open_context_menu(&self, menu: ContextMenu) {
        let id = crate::js::random_id();
        self.context_payload.set_value(Some((id.clone(), menu)));
        router::open_panel(Panel::ContextMenu(id));
    }

    pub fn close_context_menu(&self) {
        if let Some(panel) = self.location.with_untracked(|location| location.panels.iter()
            .find(|panel| matches!(panel, Panel::ContextMenu(_))).cloned()) {
            router::close_panel(&panel);
        }
    }

    pub fn open_overlay(&self, overlay: Overlay) {
        let panel = match overlay {
            Overlay::None => return,
            Overlay::Palette => Panel::Palette,
            Overlay::Help => Panel::Help,
            Overlay::Move(ids) => Panel::Move(ids),
            Overlay::Snooze(ids) => Panel::Snooze(ids),
            Overlay::Backup => Panel::Backup,
            Overlay::Restore => Panel::Restore,
        };
        router::open_panel(panel);
    }

    pub fn close_overlay(&self) {
        let panel = match self.overlay.get_untracked() {
            Overlay::None => return,
            Overlay::Palette => Panel::Palette,
            Overlay::Help => Panel::Help,
            Overlay::Move(ids) => Panel::Move(ids),
            Overlay::Snooze(ids) => Panel::Snooze(ids),
            Overlay::Backup => Panel::Backup,
            Overlay::Restore => Panel::Restore,
        };
        router::close_panel(&panel);
    }

    pub fn clear_selection(&self) {
        self.selected.update(|s| s.clear());
        self.last_selected.set_value(None);
    }

    pub fn toggle_sidebar(&self) {
        let next = !self.sidebar_collapsed.get_untracked();
        self.sidebar_collapsed.set(next);
        if let Some(Ok(Some(ls))) = web_sys::window().map(|w| w.local_storage()) {
            let _ = ls.set_item("wsSidebarCollapsed", if next { "1" } else { "0" });
        }
    }

    pub fn toggle_fullscreen(&self) {
        router::toggle_panel(Panel::ReaderFullscreen);
    }

    pub fn set_list_width(&self, w: Option<u32>) {
        let clamped = w.map(|v| v.clamp(280, 560));
        self.list_width.set(clamped);
        if let Some(Ok(Some(ls))) = web_sys::window().map(|w| w.local_storage()) {
            match clamped {
                Some(px) => {
                    let _ = ls.set_item("wsListWidth", &px.to_string());
                }
                None => {
                    let _ = ls.remove_item("wsListWidth");
                }
            }
        }
    }

    pub fn navigate(&self, r: Route) {
        crate::router::navigate(&r);
    }
}

pub fn app() -> App {
    expect_context::<App>()
}

// ---------------------------------------------------------------------------
// Presentation helpers
// ---------------------------------------------------------------------------

pub const ACCOUNT_COLORS: [&str; 8] = ["#1D6BF3", "#06B6D4", "#10B981", "#F59E0B", "#6366F1", "#EC4899", "#14B8A6", "#8B5CF6"];

pub fn display_name(a: &Address) -> String {
    match &a.name {
        Some(n) if !n.trim().is_empty() => n.trim().trim_matches('"').to_string(),
        _ => a.email.split('@').next().unwrap_or(&a.email).to_string(),
    }
}

pub fn first_name(a: &Address) -> String {
    let n = display_name(a);
    n.split_whitespace().next().unwrap_or(&n).to_string()
}

pub fn initials(a: &Address) -> String {
    let n = display_name(a);
    let mut it = n.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric()));
    let a1 = it.next();
    let a2 = it.next_back();
    match (a1, a2) {
        (Some(x), Some(y)) => format!("{}{}", x.to_uppercase(), y.to_uppercase()),
        (Some(x), None) => x.to_uppercase().to_string(),
        _ => "?".into(),
    }
}

/// Soft avatar hue from an email address.
pub fn avatar_hue(email: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in email.to_lowercase().bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    // Spread over a pleasant set of hues.
    const HUES: [u32; 10] = [250, 215, 190, 160, 140, 35, 20, 345, 300, 275];
    HUES[(h % HUES.len() as u32) as usize]
}

pub fn fmt_addr(a: &Address) -> String {
    match &a.name {
        Some(n) if !n.is_empty() => format!("{n} <{}>", a.email),
        _ => a.email.clone(),
    }
}

/// Compact list timestamp: time today, weekday this week, date otherwise.
/// Uses cached JS `Intl.DateTimeFormat` singletons for fast 120Hz row mounting.
pub fn short_time(ms: i64) -> String {
    crate::js::fmt_short_time(ms as f64)
}

pub fn fmt_size(b: u32) -> String {
    let b = b as f64;
    if b < 1024.0 {
        format!("{b} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.0} KB", b / 1024.0)
    } else {
        format!("{:.1} MB", b / 1024.0 / 1024.0)
    }
}

pub fn role_label(r: FolderRole) -> &'static str {
    match r {
        FolderRole::Inbox => "Inbox",
        FolderRole::Sent => "Sent",
        FolderRole::Drafts => "Drafts",
        FolderRole::Archive => "Archive",
        FolderRole::Trash => "Trash",
        FolderRole::Spam => "Spam",
        FolderRole::All => "All Mail",
        FolderRole::Other => "Folder",
    }
}

pub fn role_icon(r: FolderRole) -> &'static str {
    match r {
        FolderRole::Inbox => "inbox",
        FolderRole::Sent => "send",
        FolderRole::Drafts => "pencil",
        FolderRole::Archive | FolderRole::All => "archive",
        FolderRole::Trash => "trash",
        FolderRole::Spam => "shield",
        FolderRole::Other => "folder",
    }
}

pub fn provider_label(p: Provider) -> &'static str {
    match p {
        Provider::Gmail => "Gmail",
        Provider::Outlook => "Outlook",
        Provider::Yahoo => "Yahoo Mail",
        Provider::Icloud => "iCloud Mail",
        Provider::Fastmail => "Fastmail",
        Provider::Zoho => "Zoho Mail",
        Provider::Aol => "AOL Mail",
        Provider::Gmx => "GMX",
        Provider::Proton => "Proton Mail (Bridge)",
        Provider::Other => "IMAP / POP3",
    }
}

/// Sanitize and format a signature string (plain text or rich HTML) into safe
/// inner HTML for preview and compose insertion.
pub fn signature_body_html(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let looks_html = trimmed.contains("<br")
        || trimmed.contains("<p")
        || trimmed.contains("<div")
        || trimmed.contains("<b")
        || trimmed.contains("<strong")
        || trimmed.contains("<i")
        || trimmed.contains("<em")
        || trimmed.contains("<u")
        || trimmed.contains("<a ")
        || trimmed.contains("<span")
        || trimmed.contains("<table")
        || trimmed.to_ascii_lowercase().contains("<img");
    if looks_html {
        crate::js::sanitize_compose_html(trimmed, true)
    } else {
        crate::sync::html_escape(trimmed).replace('\n', "<br>")
    }
}

/// Rebuild rich text from an allowlist before inserting it in the app document.
pub fn sanitize_rich_html(h: &str) -> String {
    crate::js::sanitize_compose_html(h, false)
}

pub fn signature_block_html(raw: &str) -> String {
    let inner = signature_body_html(raw);
    if inner.is_empty() {
        String::new()
    } else {
        format!("<div class=\"ws-sig\">{inner}</div>")
    }
}

pub fn category_choices(app: App) -> Vec<(Category, String)> {
    app.settings.with(|settings| settings.inbox_grouping.groups.iter()
        .map(|group| (group.category, group.name.clone()))
        .chain(std::iter::once((Category::Unsorted, "Unsorted".into())))
        .collect())
}

pub fn category_icon(category: Category) -> &'static str {
    match category {
        Category::People => "users",
        Category::Notification => "bell",
        Category::Newsletter => "news",
        Category::Unsorted | Category::Custom(_) => "tag",
    }
}
