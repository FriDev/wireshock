//! Navigation sidebar: unified views, accounts with folders, settings.
use super::{dot, icon, logo};
use crate::router::{self, Mailbox, Route};
use crate::state::*;
use crate::sync;
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use std::collections::HashSet;
use wireshock_types::*;

#[component]
fn NavCount(count: Signal<u32>, #[prop(optional)] muted: bool) -> impl IntoView {
    view! {
        <span class="nav-count" class:muted=muted hidden=move || count.get() == 0>
            <span class="nav-count-full">{move || count.get().to_string()}</span>
            <span class="nav-count-compact" aria-hidden="true">
                {move || { let n = count.get(); if n > 999 { "999+".into() } else { n.to_string() } }}
            </span>
        </span>
    }
}

#[component]
pub fn Sidebar() -> impl IntoView {
    let app = app();
    let panel = NodeRef::<html::Nav>::new();
    let previous = StoredValue::new_local(None::<web_sys::HtmlElement>);
    Effect::new(move |_| {
        let open = app.drawer.get();
        let Some(nav) = panel.get() else { return };
        if open {
            previous.set_value(nav.owner_document().and_then(|d| d.active_element())
                .and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok()));
            request_animation_frame(move || {
                if !app.drawer.get_untracked() {
                    return;
                }
                if let Some(close) = panel.get_untracked()
                    .and_then(|nav| nav.query_selector(".drawer-close").ok().flatten())
                    .and_then(|close| close.dyn_into::<web_sys::HtmlElement>().ok()) {
                    let _ = close.focus();
                }
            });
        } else if let Some(opener) = previous.try_update_value(Option::take).flatten() {
            if opener.is_connected() {
                let _ = opener.focus();
            }
        }
    });
    let drawer_keys = move |ev: leptos::ev::KeyboardEvent| {
        if !app.drawer.get_untracked() {
            return;
        }
        if ev.key() == "Escape" {
            ev.prevent_default();
            ev.stop_propagation();
            router::close_panel(&router::Panel::Drawer);
        } else if let Some(nav) = panel.get_untracked() {
            super::overlays::trap_tab(&ev, &nav);
        }
    };
    let expanded = RwSignal::new(HashSet::<AccountId>::new());
    let current = Memo::new(move |_| match app.route.get() {
        Route::Mail { mailbox, .. } => Some(mailbox),
        _ => None,
    });
    let total_unread = Memo::new(move |_| app.folders.with(|f| f.values().filter(|x| x.role == FolderRole::Inbox).map(|x| app.visible_unread(x)).sum::<u32>()));
    let role_unread = move |r: FolderRole| app.folders.with(|f| f.values().filter(|x| x.role == r).map(|x| app.visible_unread(x)).sum::<u32>());
    let pinned_count = Memo::new(move |_| {
        if let Some(c) = app.category_count(None, router::InboxCategory::Pinned) {
            return c.total as usize;
        }
        app.messages.with(|m| {
            let mut threads = HashSet::new();
            for x in m.values() {
                if x.flags.flagged && x.snoozed_until.is_none() {
                    threads.insert((x.account_id.as_str(), x.thread_id.as_str()));
                }
            }
            threads.len()
        })
    });

    let item = move |mb: Mailbox, label: &'static str, ic: &'static str, count: Signal<u32>, muted_count: bool| {
        let mb2 = mb.clone();
        let mb_ctx = mb.clone();
        let active = Memo::new(move |_| {
            let cur = current.get();
            cur.as_ref() == Some(&mb2)
                || (mb2 == Mailbox::All && matches!(cur, Some(Mailbox::Category { account: None, .. })))
        });
        let href = router::to_hash(&Route::Mail { mailbox: mb, open: None });
        let on_ctx = move |ev: leptos::ev::MouseEvent| {
            ev.prevent_default();
            app.open_context_menu(ContextMenu::Sidebar {
                x: ev.client_x() as f64,
                y: ev.client_y() as f64,
                mailbox: mb_ctx.clone(),
                account_id: None,
                label: label.to_string(),
                unread: if muted_count { 0 } else { count.get_untracked() },
            });
        };
        view! {
            <a class="nav-item" href=href class:active=active aria-current=move || active.get().then_some("page")
               data-rail-label=label
               on:contextmenu=on_ctx>
                {icon(ic)}<span class="nav-label">{label}</span>
                <NavCount count=count muted=muted_count />
            </a>
        }
    };

    view! {
        <nav class="sidebar" id="mailbox-navigation" node_ref=panel aria-label="Mailboxes" on:keydown=drawer_keys>
            <div class="side-top">
                <a class="brand" href="#/all" aria-label="WireShock — All inboxes" data-rail-label="WireShock — All inboxes">{logo("brand-logo")}<span>"WireShock"</span></a>
                <button type="button" class="icon-btn sm side-toggle only-desktop"
                    aria-label=move || if app.sidebar_collapsed.get() { "Expand sidebar" } else { "Collapse sidebar" }
                    aria-expanded=move || (!app.sidebar_collapsed.get()).to_string()
                    data-rail-label=move || if app.sidebar_collapsed.get() { "Expand sidebar ([)" } else { "Collapse sidebar ([)" }
                    on:click=move |_| app.toggle_sidebar()>
                    {move || icon(if app.sidebar_collapsed.get() { "panel-left-open" } else { "panel-left-close" })}
                </button>
                <button type="button" class="icon-btn only-mobile-tablet drawer-close" aria-label="Close navigation" on:click=move |_| crate::router::close_panel(&crate::router::Panel::Drawer)>{icon("x")}</button>
            </div>
            <button class="btn primary compose-btn hide-mobile" data-rail-label="Compose (C)" aria-label="Compose" on:click=move |_| app.open_compose(ComposeInit::blank())>
                {icon("pencil")}<span>"Compose"</span><kbd>"C"</kbd>
            </button>
            <div class="side-scroll">
                <div class="nav-group">
                    {item(Mailbox::All, "All inboxes", "layers", Signal::derive(move || total_unread.get()), false)}
                    {item(Mailbox::Snoozed, "Snoozed", "clock", Signal::derive(|| 0), true)}
                    {item(Mailbox::Pinned, "Pinned", "pin", Signal::derive(move || pinned_count.get() as u32), true)}
                </div>
                <div class="nav-group">
                    <div class="nav-heading">
                        <span>"Accounts"</span>
                        <a class="icon-btn sm" href="#/add-account" aria-label="Add account" data-rail-label="Add account">{icon("plus")}</a>
                    </div>
                    <For each=move || app.accounts.get() key=|a| format!("{}{}{}{:?}", a.id, a.color, a.display_name, a.status) let:acc>
                        <AccountNav acc current expanded />
                    </For>
                </div>
                <div class="nav-group">
                    <div class="nav-heading"><span>"Everywhere"</span></div>
                    {item(Mailbox::Role(FolderRole::Sent), "Sent", "send", Signal::derive(|| 0), true)}
                    {item(Mailbox::Role(FolderRole::Drafts), "Drafts", "pencil", Signal::derive(move || {
                        let srv: u32 = app.folders.with(|f| f.values().filter(|x| x.role == FolderRole::Drafts).map(|x| x.total).sum());
                        let hidden = sync::hidden_drafts(app);
                        let sending = app.messages.with(|m| hidden.iter()
                            .filter(|id| m.get(id).is_some_and(|m| app.folder_role(m.folder_id) == FolderRole::Drafts))
                            .count() as u32);
                        srv.saturating_sub(sending).saturating_add(app.local_drafts_count.get() as u32)
                    }), true)}
                    {item(Mailbox::Role(FolderRole::Archive), "Archive", "archive", Signal::derive(|| 0), true)}
                    {item(Mailbox::Role(FolderRole::Spam), "Spam", "shield", Signal::derive(move || role_unread(FolderRole::Spam)), true)}
                    {item(Mailbox::Role(FolderRole::Trash), "Trash", "trash", Signal::derive(|| 0), true)}
                </div>
                <Show when=move || !app.demo.get()>
                    <div class="nav-group">
                        <div class="nav-heading">
                            <span>"Tags"</span>
                            <a class="icon-btn sm" href="#/settings/tags" aria-label="Manage tags"
                                data-rail-label="Manage tags">{icon("plus")}</a>
                        </div>
                        <For each=move || app.settings.with(|s| s.tags.tags.clone())
                            key=|tag| (tag.id, tag.name.clone(), tag.color.clone(), tag.emoji.clone())
                            let:tag>
                            {let id = tag.id;
                            view! {
                                <a class="nav-item" href=format!("#/tag/{id}")
                                    data-rail-label=tag.name.clone() aria-label=tag.name.clone()
                                    class:active=move || current.get() == Some(Mailbox::Tag(id))
                                    aria-current=move || (current.get() == Some(Mailbox::Tag(id))).then_some("page")>
                                    <span class="mail-tag-icon" style:--mail-tag-color=tag.color aria-hidden="true">{tag.emoji}</span>
                                    <span class="nav-label">{tag.name.clone()}</span>
                                </a>
                            }}
                        </For>
                    </div>
                </Show>
            </div>
            <div class="side-foot">
                <a class="nav-item" href="#/settings" data-rail-label="Settings" class:active=move || matches!(app.route.get(), Route::Settings(_))>
                    {icon("settings")}<span class="nav-label">"Settings"</span>
                </a>
                <div class="sync-state" role="status">
                    {move || if !app.online.get() {
                        view! { <span class="state off" title="Offline">{icon("cloud-off")}<span class="state-txt">"Offline"</span></span> }.into_any()
                    } else if app.syncing.get() {
                        view! { <span class="state" title="Syncing…">{icon("refresh")}<span class="state-txt">"Syncing…"</span></span> }.into_any()
                    } else if app.demo.get() {
                        view! { <span class="state demo" title="Demo mode">{icon("sparkles")}<span class="state-txt">"Demo mode"</span></span> }.into_any()
                    } else {
                        view! { <span class="state ok" title="Up to date">{icon("check")}<span class="state-txt">"Up to date"</span></span> }.into_any()
                    }}
                </div>
            </div>
        </nav>
    }
}

#[component]
fn AccountNav(acc: Account, current: Memo<Option<Mailbox>>, expanded: RwSignal<HashSet<AccountId>>) -> impl IntoView {
    let app = app();
    let id = acc.id.clone();
    let id_a = id.clone();
    let id_b = id.clone();
    let id_c = id.clone();
    let id_d = id.clone();
    let is_exp = Memo::new(move |_| expanded.with(|e| e.contains(&id_a)));
    let unread = Memo::new(move |_| app.folders.with(|f| f.values().filter(|x| x.account_id == id_b && x.role == FolderRole::Inbox).map(|x| app.visible_unread(x)).sum::<u32>()));
    let folders = Memo::new(move |_| {
        let mut v: Vec<Folder> = app.folders.with(|f| f.values().filter(|x| x.account_id == id_c && x.selectable && x.role != FolderRole::Inbox).cloned().collect());
        let rank = |r: FolderRole| match r {
            FolderRole::Inbox => 0,
            FolderRole::Drafts => 1,
            FolderRole::Sent => 2,
            FolderRole::Archive => 3,
            FolderRole::All => 4,
            FolderRole::Spam => 5,
            FolderRole::Trash => 6,
            FolderRole::Other => 7,
        };
        v.sort_by(|a, b| rank(a.role).cmp(&rank(b.role)).then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase())));
        v
    });
    let mb = Mailbox::Account(id.clone());
    let mb2 = mb.clone();
    let id_active = id.clone();
    let active = Memo::new(move |_| {
        let cur = current.get();
        cur.as_ref() == Some(&mb2)
            || matches!(cur, Some(Mailbox::Category { account: Some(ref a), .. }) if a == &id_active)
    });
    let label = acc.email.clone();
    let auth_err = matches!(acc.status, AccountStatus::AuthError { .. });
    let rail_label = if auth_err {
        format!("{label} · Needs reconnecting")
    } else {
        label.clone()
    };
    let toggle = move |ev: leptos::ev::MouseEvent| {
        ev.prevent_default();
        ev.stop_propagation();
        let id = id_d.clone();
        expanded.update(|e| {
            if !e.remove(&id) {
                e.insert(id);
            }
        });
    };
    let mb_ctx = mb.clone();
    let id_ctx = id.clone();
    let label_ctx = label.clone();
    view! {
        <div class="acc-nav">
            <a class="nav-item acc" href=router::to_hash(&Route::Mail { mailbox: mb, open: None }) class:active=active
               aria-current=move || active.get().then_some("page") data-rail-label=rail_label
               on:contextmenu=move |ev| {
                   ev.prevent_default();
                   app.open_context_menu(ContextMenu::Sidebar {
                       x: ev.client_x() as f64,
                       y: ev.client_y() as f64,
                       mailbox: mb_ctx.clone(),
                       account_id: Some(id_ctx.clone()),
                       label: label_ctx.clone(),
                       unread: unread.get_untracked(),
                   });
               }>
                {dot(acc.color.clone())}
                <span class="nav-label">{label}</span>
                {auth_err.then(|| view! { <span class="warn-ic" role="img" aria-label="Needs reconnecting" title="Needs reconnecting">{icon("alert")}</span> })}
                <NavCount count=unread.into() />
            </a>
            <button class="chev" class:open=move || is_exp.get() aria-label="Show folders" aria-expanded=move || is_exp.get().to_string() on:click=toggle>{icon("chevron-right")}</button>
            <Show when=move || is_exp.get()>
                <div class="folder-list">
                    <For each=move || folders.get() key=|f| (f.id, f.unread, f.name.clone()) let:f>
                        {
                            let fid = f.id;
                            let depth = f.delimiter.as_ref().map(|d| f.path.matches(d.as_str()).count()).unwrap_or(0);
                            let depth = if f.path.starts_with("[Gmail]") { depth.saturating_sub(1) } else { depth };
                            let is_active = move || current.get() == Some(Mailbox::Folder(fid));
                            view! {
                                <a class="nav-item folder" href=router::to_hash(&Route::Mail { mailbox: Mailbox::Folder(fid), open: None })
                                   class:active=is_active style=format!("--depth:{}", depth.min(4))>
                                    {icon(role_icon(f.role))}
                                    <span class="nav-label">{f.name.clone()}</span>
                                    <span class="nav-count muted">{move || { let n = app.visible_unread(&f); if n > 0 { n.to_string() } else { String::new() } }}</span>
                                </a>
                            }
                        }
                    </For>
                </div>
            </Show>
        </div>
    }
}
