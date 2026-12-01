//! Minimal hash router (`/#/...`) — works with static hosting and keeps the
//! OAuth return route `/#/accounts/<id>?connected=1` intact.
use crate::api::enc;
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
    Connected(AccountId),
    Compose,
    /// `#/signup?invite=<code>` (invite links from the admin settings).
    Signup(Option<String>),
    /// `#/login?error=<code>` (server redirects after a failed link/Google sign-in).
    Login(Option<String>),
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
    let (mb_parts, open) = match parts.iter().position(|p| *p == "m") {
        Some(i) if i + 1 < parts.len() => (&parts[..i], parts[i + 1].parse::<i64>().ok()),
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
        ["settings", s] => Route::Settings(s.to_string()),
        ["add-account"] => Route::AddAccount,
        ["compose"] => Route::Compose,
        ["signup"] => Route::Signup(query_param(query, "invite")),
        ["login"] => Route::Login(query_param(query, "error")),
        ["accounts", id] if query.contains("connected") => Route::Connected(dec(id)),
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
        Route::Settings(s) => format!("#/settings/{s}"),
        Route::AddAccount => "#/add-account".into(),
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

pub fn navigate(r: &Route) {
    let h = to_hash(r);
    if let Some(w) = web_sys::window() {
        let _ = w.location().set_hash(&h);
    }
}

/// Replace the current history entry (no back-stack growth).
pub fn replace(r: &Route) {
    if replace_entry(r) {
        // replaceState doesn't fire hashchange; notify other callers manually.
        if let (Some(window), Ok(event)) = (web_sys::window(), web_sys::Event::new("hashchange")) {
            let _ = window.dispatch_event(&event);
        }
    }
}

/// Normalize the current history entry from inside the hashchange handler.
pub(crate) fn replace_entry(r: &Route) -> bool {
    web_sys::window()
        .and_then(|window| window.history().ok())
        .is_some_and(|history| {
            history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&to_hash(r))).is_ok()
        })
}

pub fn back() {
    if let Some(w) = web_sys::window() {
        if let Ok(h) = w.history() {
            let _ = h.back();
        }
    }
}
