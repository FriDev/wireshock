//! Minimal hash router (`/#/...`) — works with static hosting and keeps the
//! OAuth return route `/#/accounts/<id>?connected=1` intact.
use crate::api::enc;
use crate::state::ListFilter;
use wireshock_types::{AccountId, Category, FolderId, FolderRole, MessageId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InboxCategory {
    Pinned,
    Notification,
    Newsletter,
    Custom(u32),
}

impl InboxCategory {
    pub fn slug(self) -> String {
        match self {
            InboxCategory::Pinned => "pinned".into(),
            InboxCategory::Notification => "notifications".into(),
            InboxCategory::Newsletter => "newsletters".into(),
            InboxCategory::Custom(id) => Category::Custom(id).key(),
        }
    }

    pub fn from_slug(s: &str) -> Option<Self> {
        match s {
            "pinned" => Some(InboxCategory::Pinned),
            "notifications" | "notification" => Some(InboxCategory::Notification),
            "newsletters" | "newsletter" => Some(InboxCategory::Newsletter),
            key => match Category::parse(key)? {
                Category::Custom(id) => Some(Self::Custom(id)),
                _ => None,
            },
        }
    }

    pub fn mail_category(self) -> Option<Category> {
        Some(match self {
            Self::Pinned => return None,
            Self::Notification => Category::Notification,
            Self::Newsletter => Category::Newsletter,
            Self::Custom(id) => Category::Custom(id),
        })
    }

    pub fn from_mail_category(category: Category) -> Option<Self> {
        Some(match category {
            Category::Notification => Self::Notification,
            Category::Newsletter => Self::Newsletter,
            Category::Custom(id) => Self::Custom(id),
            Category::People | Category::Unsorted => return None,
        })
    }

}

#[derive(Debug, Clone, PartialEq)]
pub enum Mailbox {
    All,
    Pinned,
    Snoozed,
    Tag(u32),
    Category { account: Option<AccountId>, category: InboxCategory },
    Role(FolderRole),
    Account(AccountId),
    Folder(FolderId),
    Search(String),
}

impl Mailbox {
    /// For category sub-pages, returns the parent inbox (`All` or `Account`).
    pub fn parent_inbox(&self) -> Option<Mailbox> {
        match self {
            Mailbox::Category { account: None, .. } => Some(Mailbox::All),
            Mailbox::Category { account: Some(id), .. } => Some(Mailbox::Account(id.clone())),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Route {
    Mail { mailbox: Mailbox, open: Option<MessageId> },
    Settings(String),
    AddAccount,
    AddAccountStep(OnboardingStep),
    Connected(AccountId),
    Compose,
    SignInCode,
    /// `#/signup?invite=<code>` (invite links from the admin settings).
    Signup(Option<String>),
    /// `#/login?error=<code>` (server redirects after a failed link/Google sign-in).
    Login(Option<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingStep {
    Email,
    GmailChoice,
    OutlookChoice,
    GoogleGuide,
    MicrosoftGuide,
    Manual,
    Notify,
}

impl OnboardingStep {
    fn slug(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::GmailChoice => "gmail",
            Self::OutlookChoice => "outlook",
            Self::GoogleGuide => "google-guide",
            Self::MicrosoftGuide => "microsoft-guide",
            Self::Manual => "manual",
            Self::Notify => "notifications",
        }
    }

    fn from_slug(slug: &str) -> Option<Self> {
        [Self::GmailChoice, Self::OutlookChoice, Self::GoogleGuide,
            Self::MicrosoftGuide, Self::Manual].into_iter().find(|step| step.slug() == slug)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Panel {
    Drawer,
    ContextMenu(String),
    Palette,
    Help,
    Move(Vec<MessageId>),
    Snooze(Vec<MessageId>),
    Backup,
    Restore,
    ReaderFullscreen,
    Assistant,
    Compose(String),
    ComposeFullscreen,
    ComposeMinimized,
    ScheduleSend,
}

impl Panel {
    fn parse(value: &str) -> Option<Self> {
        let ids = |text: &str| text.split(',').map(str::parse).collect::<Result<Vec<_>, _>>().ok();
        let valid_id = |value: &str| value.len() <= 64 && value.bytes().all(|c|
            c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'));
        Some(match value {
            "nav" => Self::Drawer,
            "palette" => Self::Palette,
            "shortcuts" => Self::Help,
            "backup" => Self::Backup,
            "restore" => Self::Restore,
            "reader-fullscreen" => Self::ReaderFullscreen,
            "assistant" => Self::Assistant,
            "compose-fullscreen" => Self::ComposeFullscreen,
            "compose-minimized" => Self::ComposeMinimized,
            "schedule-send" => Self::ScheduleSend,
            _ => match value.split_once(':')? {
                ("move", value) => Self::Move(ids(value)?),
                ("snooze", value) => Self::Snooze(ids(value)?),
                ("compose", value) if valid_id(value) => Self::Compose(value.into()),
                ("actions", value) if !value.is_empty() && valid_id(value) => Self::ContextMenu(value.into()),
                _ => return None,
            },
        })
    }

    fn slug(&self) -> String {
        let ids = |ids: &[MessageId]| ids.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
        match self {
            Self::Drawer => "nav".into(),
            Self::ContextMenu(id) => format!("actions:{id}"),
            Self::Palette => "palette".into(),
            Self::Help => "shortcuts".into(),
            Self::Move(messages) => format!("move:{}", ids(messages)),
            Self::Snooze(messages) => format!("snooze:{}", ids(messages)),
            Self::Backup => "backup".into(),
            Self::Restore => "restore".into(),
            Self::ReaderFullscreen => "reader-fullscreen".into(),
            Self::Assistant => "assistant".into(),
            Self::Compose(id) => format!("compose:{id}"),
            Self::ComposeFullscreen => "compose-fullscreen".into(),
            Self::ComposeMinimized => "compose-minimized".into(),
            Self::ScheduleSend => "schedule-send".into(),
        }
    }
}

/// The page plus navigation state that can be restored by browser history.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Location {
    pub route: Route,
    pub filter: ListFilter,
    pub panels: Vec<Panel>,
}

impl Location {
    pub fn from_hash(hash: &str) -> Self {
        let route = parse(hash);
        if route == Route::Compose {
            return Self { panels: vec![Panel::Compose(String::new())], ..Self::default() };
        }
        let query = hash.split_once('?').map_or("", |(_, query)| query);
        let filter = match (&route, query_param(query, "filter").as_deref()) {
            (Route::Mail { mailbox: Mailbox::Search(_) | Mailbox::Role(FolderRole::Drafts), .. }, _) => ListFilter::All,
            (Route::Mail { .. }, Some("unread")) => ListFilter::Unread,
            (Route::Mail { .. }, Some("pinned")) => ListFilter::Pinned,
            (Route::Mail { .. }, Some("attachments")) => ListFilter::Attachments,
            _ => ListFilter::All,
        };
        let panels = query.split('&').filter_map(|part| part.strip_prefix("panel="))
            .filter_map(|value| Panel::parse(&dec(value))).collect();
        Self { route, filter, panels }
    }

    pub fn compose_id(&self) -> Option<&str> {
        self.panels.iter().find_map(|panel| match panel {
            Panel::Compose(id) => Some(id.as_str()),
            _ => None,
        })
    }

    pub fn hash(&self) -> String {
        let mut hash = to_hash(&self.route);
        let mut query = |key: &str, value: &str| {
            hash.push(if hash.contains('?') { '&' } else { '?' });
            hash.push_str(key);
            hash.push('=');
            hash.push_str(value);
        };
        match self.filter {
            ListFilter::All => {}
            ListFilter::Unread => query("filter", "unread"),
            ListFilter::Pinned => query("filter", "pinned"),
            ListFilter::Attachments => query("filter", "attachments"),
        }
        for panel in &self.panels {
            query("panel", &panel.slug());
        }
        hash
    }

    fn with_route(&self, route: Route) -> Self {
        let same_mailbox = matches!((&self.route, &route),
            (Route::Mail { mailbox: a, .. }, Route::Mail { mailbox: b, .. }) if a == b);
        let filter = if same_mailbox { self.filter } else { ListFilter::All };
        let panels = if self.panels.contains(&Panel::ComposeMinimized) {
            self.panels.iter().filter(|panel| matches!(panel, Panel::Compose(_) | Panel::ComposeMinimized)).cloned().collect()
        } else {
            Vec::new()
        };
        Self { route, filter, panels }
    }
}

impl Default for Route {
    fn default() -> Self {
        Route::Mail { mailbox: Mailbox::All, open: None }
    }
}

fn dec(s: &str) -> String {
    js_sys::decode_uri_component(s).ok().and_then(|v| v.as_string()).unwrap_or_else(|| s.to_string())
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| dec(v)).filter(|v| !v.trim().is_empty())
}

pub fn parse(hash: &str) -> Route {
    let h = hash.trim_start_matches('#').trim_start_matches('/');
    let (path, query) = h.split_once('?').unwrap_or((h, ""));
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let (mb_parts, open) = match parts.as_slice() {
        [prefix @ .., "m", id] => (prefix, id.parse::<i64>().ok()),
        _ => (&parts[..], None),
    };
    let mailbox = |p: &[&str]| -> Option<Mailbox> {
        Some(match p {
            [] | ["all"] => Mailbox::All,
            ["all", "cat", c] => Mailbox::Category { account: None, category: InboxCategory::from_slug(c)? },
            ["snoozed"] => Mailbox::Snoozed,
            ["pinned"] => Mailbox::Pinned,
            ["tag", id] => Mailbox::Tag(id.parse().ok()?),
            ["sent"] => Mailbox::Role(FolderRole::Sent),
            ["drafts"] => Mailbox::Role(FolderRole::Drafts),
            ["archive"] => Mailbox::Role(FolderRole::Archive),
            ["trash"] => Mailbox::Role(FolderRole::Trash),
            ["spam"] => Mailbox::Role(FolderRole::Spam),
            ["acc", id] => Mailbox::Account(dec(id)),
            ["acc", id, "cat", c] => Mailbox::Category { account: Some(dec(id)), category: InboxCategory::from_slug(c)? },
            ["folder", id] => Mailbox::Folder(id.parse().ok()?),
            ["search", q] => Mailbox::Search(dec(q)),
            _ => return None,
        })
    };
    match parts.as_slice() {
        ["settings"] => Route::Settings(String::new()),
        ["settings", s] => Route::Settings(dec(s)),
        ["add-account"] => Route::AddAccount,
        ["add-account", step] => OnboardingStep::from_slug(step).map_or(Route::AddAccount, Route::AddAccountStep),
        ["login", "code"] => Route::SignInCode,
        ["compose"] => Route::Compose,
        ["signup"] => Route::Signup(query_param(query, "invite")),
        ["login"] => Route::Login(query_param(query, "error")),
        ["accounts", id] if query_param(query, "connected").as_deref() == Some("1") => Route::Connected(dec(id)),
        ["accounts", id] => Route::Mail { mailbox: Mailbox::Account(dec(id)), open: None },
        ["message", id] => Route::Mail { mailbox: Mailbox::All, open: id.parse().ok() },
        _ => match mailbox(mb_parts) {
            Some(mailbox) => Route::Mail { mailbox, open },
            None => Route::default(),
        },
    }
}

pub fn mailbox_path(m: &Mailbox) -> String {
    match m {
        Mailbox::All => "all".into(),
        Mailbox::Pinned => "pinned".into(),
        Mailbox::Snoozed => "snoozed".into(),
        Mailbox::Tag(id) => format!("tag/{id}"),
        Mailbox::Category { account: None, category } => format!("all/cat/{}", category.slug()),
        Mailbox::Category { account: Some(a), category } => format!("acc/{}/cat/{}", enc(a), category.slug()),
        Mailbox::Role(r) => match r {
            FolderRole::Sent => "sent",
            FolderRole::Drafts => "drafts",
            FolderRole::Archive | FolderRole::All => "archive",
            FolderRole::Trash => "trash",
            FolderRole::Spam => "spam",
            _ => "all",
        }
        .into(),
        Mailbox::Account(a) => format!("acc/{}", enc(a)),
        Mailbox::Folder(f) => format!("folder/{f}"),
        Mailbox::Search(q) => format!("search/{}", enc(q)),
    }
}

pub fn to_hash(r: &Route) -> String {
    match r {
        Route::Mail { mailbox, open } => match open {
            Some(id) => format!("#/{}/m/{id}", mailbox_path(mailbox)),
            None => format!("#/{}", mailbox_path(mailbox)),
        },
        Route::Settings(s) if s.is_empty() => "#/settings".into(),
        Route::Settings(s) => format!("#/settings/{}", enc(s)),
        Route::AddAccount => "#/add-account".into(),
        Route::AddAccountStep(step) => format!("#/add-account/{}", step.slug()),
        Route::SignInCode => "#/login/code".into(),
        Route::Connected(id) => format!("#/accounts/{}?connected=1", enc(id)),
        Route::Compose => "#/compose".into(),
        Route::Signup(Some(c)) => format!("#/signup?invite={}", enc(c)),
        Route::Signup(None) => "#/signup".into(),
        Route::Login(Some(e)) => format!("#/login?error={}", enc(e)),
        Route::Login(None) => "#/login".into(),
    }
}

pub fn current_hash() -> String {
    web_sys::window().and_then(|w| w.location().hash().ok()).unwrap_or_default()
}

pub fn current() -> Location {
    Location::from_hash(&current_hash())
}

fn prior_locations(history: &web_sys::History) -> Vec<String> {
    history.state().ok().and_then(|state| state.as_string())
        .and_then(|state| serde_json::from_str(&state).ok()).unwrap_or_default()
}

fn write(location: &Location, replace: bool) {
    let Some(window) = web_sys::window() else { return };
    let Ok(history) = window.history() else { return };
    let hash = location.hash();
    let previous = current_hash();
    if hash == previous {
        return;
    }
    let result = if replace {
        let state = history.state().unwrap_or(wasm_bindgen::JsValue::NULL);
        history.replace_state_with_url(&state, "", Some(&hash))
    } else {
        // Store the parent so UI Back can safely traverse its own entry and
        // fall back to a canonical page for a bookmark or external deep link.
        let mut prior = prior_locations(&history);
        prior.truncate(11);
        prior.insert(0, Location::from_hash(&previous).hash());
        let state = wasm_bindgen::JsValue::from_str(&serde_json::to_string(&prior).unwrap_or_default());
        history.push_state_with_url(&state, "", Some(&hash))
    };
    if result.is_ok() {
        if let Ok(event) = web_sys::Event::new("hashchange") {
            let _ = window.dispatch_event(&event);
        }
    }
}

pub fn navigate(r: &Route) {
    let current = current();
    let location = current.with_route(r.clone());
    navigate_to(&current, &location);
}

fn navigate_to(current: &Location, target: &Location) {
    if current == target {
        return;
    }
    if matches!(current.panels.last(), Some(Panel::Drawer | Panel::Palette | Panel::ContextMenu(_))) {
        // The drawer and palette choose a destination. Back from that
        // destination should return to the underlying page.
        let mut parent = current.clone();
        parent.panels.pop();
        if parent == *target {
            close_to(&parent);
        } else {
            write(target, true);
        }
    } else {
        write(target, false);
    }
}

pub fn navigate_link(hash: &str) {
    let current = current();
    let mut target = Location::from_hash(hash);
    let base = current.with_route(target.route.clone());
    if !hash.split_once('?').is_some_and(|(_, query)| query_param(query, "filter").is_some()) {
        target.filter = base.filter;
    }
    if target.panels.is_empty() {
        target.panels = base.panels;
    }
    navigate_to(&current, &target);
}

pub fn replace(r: &Route) {
    let location = current().with_route(r.clone());
    write(&location, true);
}

pub fn replace_reader(route: &Route) {
    let current = current();
    let mut target = current.with_route(route.clone());
    if current.panels.contains(&Panel::ReaderFullscreen) {
        target.panels.push(Panel::ReaderFullscreen);
    }
    write(&target, true);
}

pub fn set_filter(filter: ListFilter) {
    let mut location = current();
    if location.filter != filter {
        location.filter = filter;
        write(&location, false);
    }
}

pub fn toggle_panel(panel: Panel) {
    if current().panels.contains(&panel) {
        close_panel(&panel);
    } else {
        open_panel(panel);
    }
}

pub fn close_search() {
    if let Some(history) = web_sys::window().and_then(|window| window.history().ok()) {
        let prior = prior_locations(&history).into_iter().enumerate().find(|(_, hash)| {
            matches!(parse(hash), Route::Mail { mailbox, .. } if !matches!(mailbox, Mailbox::Search(_)))
        });
        if let Some((index, _)) = prior {
            if history.go_with_delta(-((index + 1) as i32)).is_ok() {
                return;
            }
        }
    }
    close_to_route(Route::default());
}

pub fn open_panel(panel: Panel) {
    let mut location = current();
    if location.panels.contains(&panel) {
        return;
    }
    let replace = matches!(location.panels.last(), Some(Panel::Drawer | Panel::Palette | Panel::ContextMenu(_)));
    if replace {
        location.panels.pop();
    }
    location.panels.push(panel);
    write(&location, replace);
}

pub fn close_panel(panel: &Panel) {
    let mut location = current();
    if let Some(index) = location.panels.iter().position(|p| p == panel) {
        let top = index + 1 == location.panels.len();
        location.panels.remove(index);
        if top {
            close_to(&location);
        } else {
            write(&location, true);
        }
    }
}

pub fn close_to_route(route: Route) {
    let target = current().with_route(route);
    close_to(&target);
}

fn close_to(target: &Location) {
    let Some(history) = web_sys::window().and_then(|window| window.history().ok()) else { return };
    let hash = target.hash();
    if let Some(index) = prior_locations(&history).iter().position(|prior| prior == &hash) {
        if history.go_with_delta(-((index + 1) as i32)).is_ok() {
            return;
        }
    }
    write(target, true);
}

pub fn open_compose(id: String) {
    let mut location = current();
    if let Some(index) = location.panels.iter().position(|panel| matches!(panel, Panel::Compose(_))) {
        location.panels.truncate(index);
        location.panels.push(Panel::Compose(id));
        write(&location, true);
    } else {
        open_panel(Panel::Compose(id));
    }
}

pub fn set_compose_minimized(minimized: bool) {
    let mut location = current();
    location.panels.retain(|panel| !matches!(panel, Panel::ComposeMinimized | Panel::ScheduleSend));
    if minimized {
        location.panels.push(Panel::ComposeMinimized);
    }
    write(&location, true);
}

pub fn close_compose() {
    let mut location = current();
    if let Some(index) = location.panels.iter().position(|panel| matches!(panel, Panel::Compose(_))) {
        location.panels.truncate(index);
        close_to(&location);
    }
}

pub fn back_or_replace(fallback: Route) {
    if let Some(history) = web_sys::window().and_then(|window| window.history().ok()) {
        if !prior_locations(&history).is_empty() && history.back().is_ok() {
            return;
        }
    }
    replace(&fallback);
}
