//! App root: phase switch, responsive shell, theme, keyboard shortcuts, toasts.
use super::compose::ComposeHost;
use super::context_menu::ContextMenuHost;
use super::list::{self, ItemKey, ListCtx, MailList};
use super::onboarding::Onboarding;
use super::overlays::Overlays;
use super::reader::{act_on_open, is_narrow, open_compose_reply, Reader, ReaderUnsubscribe};
use super::settings::SettingsPage;
use super::sidebar::Sidebar;
use super::{icon, logo};
use crate::js;
use crate::router::{self, Mailbox, Panel, Route};
use crate::state::*;
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wireshock_types::*;

fn theme_effect(app: App) {
    let system_dark = RwSignal::new(js::prefers_dark());
    let cb = Closure::<dyn FnMut(bool)>::new(move |d: bool| system_dark.set(d));
    js::on_color_scheme_change(&cb);
    cb.forget();
    Effect::new(move |_| {
        let s = app.settings.get();
        let dark = match s.theme {
            Theme::Dark => true,
            Theme::Light => false,
            Theme::System => system_dark.get(),
        };
        app.dark.set(dark);
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
        if let Some(root) = doc.document_element() {
            let _ = root.set_attribute("data-theme", if dark { "dark" } else { "light" });
            let _ = root.set_attribute("data-density", if s.density == Density::Compact { "compact" } else { "comfortable" });
        }
        if let Ok(Some(ls)) = web_sys::window().unwrap().local_storage() {
            let _ = ls.set_item("wsTheme", match s.theme { Theme::Dark => "dark", Theme::Light => "light", Theme::System => "system" });
            let _ = ls.set_item("wsDensity", if s.density == Density::Compact { "compact" } else { "comfortable" });
        }
        if let Ok(list) = doc.query_selector_all("meta[name=theme-color]") {
            for i in 0..list.length() {
                if let Some(el) = list.item(i).and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
                    let _ = el.set_attribute("content", if dark { "#0B0F17" } else { "#F4F7FB" });
                    let _ = el.remove_attribute("media");
                }
            }
        }
    });
}

#[component]
pub fn Root() -> impl IntoView {
    let app = app();
    theme_effect(app);
    let phase = Memo::new(move |_| app.phase.get());
    view! {
        {move || match phase.get() {
            Phase::Booting => view! {
                <div class="splash">
                    <div class="boot-content">
                        <span aria-hidden="true">{logo("splash-logo")}</span>
                        <p role="status">"Opening WireShock…"</p>
                    </div>
                </div>
            }.into_any(),
            Phase::SignedOut => view! { <super::auth::AuthScreen /> }.into_any(),
            Phase::Ready => view! { <Shell /> }.into_any(),
        }}
        <Toasts />
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Screen {
    Mail,
    Settings,
    Onboarding,
}

#[component]
fn Shell() -> impl IntoView {
    let app = app();
    let ctx = list::new_ctx(app);
    provide_context(ctx);
    provide_context(ReaderUnsubscribe::new());
    let assistant_open = move || app.location.with(|location| location.panels.contains(&Panel::Assistant));
    provide_context(super::ai_reply::ReplyModelChoice(RwSignal::new(None)));
    let screen = Memo::new(move |_| match app.route.get() {
        Route::Mail { .. } | Route::Compose | Route::Signup(_) | Route::Login(_) | Route::SignInCode => Screen::Mail,
        Route::Settings(_) => Screen::Settings,
        Route::AddAccount | Route::AddAccountStep(_) | Route::Connected(_) => Screen::Onboarding,
    });
    let has_open = Memo::new(move |_| matches!(app.route.get(), Route::Mail { open: Some(_), .. }));

    shortcuts(app, ctx);

    Effect::new(move |previous: Option<Route>| {
        let current = app.route.get();
        if previous.as_ref().is_some_and(|previous| previous != &current) {
            if !matches!(current, Route::Mail { open: None, .. }) {
                ctx.active_bundle.set(None);
            }
            ctx.keyboard_item.set(None);
            if is_narrow() {
                match (previous.as_ref(), &current) {
                    (Some(Route::Mail { mailbox: old, open: Some(id) }), Route::Mail { mailbox, open: None })
                        if old == mailbox => {
                            ctx.keyboard_item.set(Some(ItemKey::Row(*id)));
                            list::focus_keyboard_item(ItemKey::Row(*id));
                        }
                    (_, Route::Mail { open: Some(_), .. }) => focus_after_layout(".reader-scroll"),
                    _ => {}
                }
            }
        }
        current
    });

    let demo_dismissed = RwSignal::new(false);
    let show_demo_banner = Memo::new(move |_| app.demo.get() && !demo_dismissed.get());

    view! {
        <div class="app-shell" class:has-demo-banner=move || show_demo_banner.get()>
            <Show when=move || show_demo_banner.get()>
                <div class="demo-banner" role="region" aria-label="Interactive demo">
                    <span class="demo-banner-copy">
                        {icon("sparkles")}
                        <strong>"Interactive Demo"</strong>
                        <span class="demo-banner-sep">" — "</span>
                        <span class="demo-banner-desc">"Connect your real inboxes free in 30 seconds"</span>
                    </span>
                    <div class="demo-banner-actions">
                        <button type="button" class="demo-banner-cta" on:click=move |_| super::admin::exit_demo_to_signup()>
                            "Create Free Account"
                            <span aria-hidden="true">" →"</span>
                        </button>
                        <button type="button" class="icon-btn sm demo-banner-close" aria-label="Dismiss demo banner" on:click=move |_| demo_dismissed.set(true)>
                            {icon("x")}
                        </button>
                    </div>
                </div>
            </Show>
            <div class="app" class:has-open=move || has_open.get() class:drawer-open=move || app.drawer.get()
                 class:screen-mail=move || screen.get() == Screen::Mail
                 class:assistant-open=move || screen.get() == Screen::Mail && assistant_open()
                 class:sidebar-collapsed=move || app.sidebar_collapsed.get()
                 class:reader-fullscreen=move || app.reader_fullscreen.get() && screen.get() == Screen::Mail && has_open.get()
                 class:resizing=move || app.resizing.get()
                 style=move || app.list_width.get().map(|w| format!("--list-w:{w}px;")).unwrap_or_default()>
                <a class="skip-link" href="#main" on:click=move |ev| {
                    ev.prevent_default();
                    let target = if screen.get_untracked() == Screen::Mail && !has_open.get_untracked() { "mail-list" } else { "main" };
                    if let Some(el) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.get_element_by_id(target))
                        .and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok()) {
                        el.set_tab_index(-1);
                        let _ = el.focus();
                    }
                }>"Skip to content"</a>
                <Sidebar />
                <div class="scrim" aria-hidden="true" on:click=move |_| crate::router::close_panel(&crate::router::Panel::Drawer)></div>
                {move || match screen.get() {
                    Screen::Mail => view! { <MailList /> <Reader /> }.into_any(),
                    Screen::Settings => view! { <SettingsPage /> }.into_any(),
                    // The demo has no real mailbox to connect: never mount the provider/credential flow in it.
                    Screen::Onboarding if app.demo.get() => view! {
                        <main class="pane onboard" id="main"><div class="onboard-inner">
                            <div class="onboard-top"><button class="icon-btn only-mobile-tablet" aria-label="Open navigation" on:click=move |_| crate::router::open_panel(crate::router::Panel::Drawer)>{icon("menu")}</button></div>
                            <super::admin::DemoSignupCard />
                        </div></main>
                    }.into_any(),
                    Screen::Onboarding => view! { <Onboarding /> }.into_any(),
                }}
                <Show when=move || screen.get() == Screen::Mail && !has_open.get()>
                    <button class="fab only-mobile-tablet" aria-label="Compose" on:click=move |_| app.open_compose(ComposeInit::blank())>{icon("pencil")}</button>
                </Show>
                <Show when=move || screen.get() == Screen::Mail && assistant_open()>
                    <super::assistant::AssistantPanel />
                </Show>
                <ComposeHost />
                <Overlays />
                <ContextMenuHost />
            </div>
        </div>
    }
}

fn focus_after_layout(selector: &'static str) {
    request_animation_frame(move || js::focus_el(selector));
}

fn typing_target(ev: &web_sys::KeyboardEvent) -> bool {
    let Some(t) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok()) else { return false };
    let tag = t.tag_name().to_lowercase();
    tag == "input" || tag == "textarea" || tag == "select" || t.is_content_editable()
}

fn shortcuts(app: App, ctx: ListCtx) {
    let handle = window_event_listener(leptos::ev::keydown, move |ev| {
        if ev.default_prevented() || ev.is_composing() {
            return;
        }
        let key = ev.key();
        if (ev.meta_key() || ev.ctrl_key()) && key.eq_ignore_ascii_case("k") {
            ev.prevent_default();
            if app.overlay.get_untracked() == Overlay::Palette {
                app.close_overlay();
            } else if app.overlay.get_untracked() == Overlay::None {
                app.open_overlay(Overlay::Palette);
            }
            return;
        }
        if ev.meta_key() || ev.ctrl_key() || ev.alt_key() || typing_target(&ev) {
            return;
        }
        if app.location.with_untracked(|location| location.compose_id().is_some()) && !app.compose_minimized.get_untracked() {
            return;
        }
        if app.context_menu.get_untracked().is_some() {
            if key == "Escape" {
                app.close_context_menu();
                ev.prevent_default();
            }
            return;
        }
        if app.overlay.get_untracked() != Overlay::None {
            if key == "Escape" {
                app.close_overlay();
            }
            return;
        }
        if app.drawer.get_untracked() && key != "[" {
            if key == "Escape" {
                router::close_panel(&Panel::Drawer);
                ev.prevent_default();
            }
            return;
        }
        let route = app.route.get_untracked();
        let in_mail = matches!(route, Route::Mail { .. });
        let open = match &route {
            Route::Mail { open, .. } => *open,
            _ => None,
        };
        let mailbox = match &route {
            Route::Mail { mailbox, .. } => mailbox.clone(),
            _ => Mailbox::All,
        };
        let single_pane = is_narrow() || app.reader_fullscreen.get_untracked();
        let bundle = ctx.active_bundle.get_untracked();
        let focused = ev.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| {
                el.get_attribute("data-ws-row").and_then(|id| id.parse().ok()).map(ItemKey::Row)
                    .or_else(|| el.get_attribute("data-ws-bundle").and_then(|id| id.parse().ok()).map(ItemKey::Bundle))
            });
        let current = if single_pane && open.is_none() {
            focused.or_else(|| ctx.keyboard_item.get_untracked()).or_else(|| bundle.map(ItemKey::Bundle))
        } else {
            bundle.map(ItemKey::Bundle).or_else(|| open.map(ItemKey::Row))
        };
        let activate = |item: ItemKey| match item {
            ItemKey::Row(id) => {
                ctx.active_bundle.set(None);
                if mailbox == Mailbox::Role(FolderRole::Drafts)
                    && app.messages.with_untracked(|messages| messages.get(&id).is_some_and(|m| m.flags.draft))
                {
                    super::compose::open_compose_draft(app, id);
                } else {
                    let route = Route::Mail { mailbox: mailbox.clone(), open: Some(id) };
                    if open.is_some() && single_pane {
                        router::replace_reader(&route);
                    } else {
                        app.navigate(route);
                    }
                }
            }
            ItemKey::Bundle(sec) => {
                if let Some(mailbox) = ctx.bundle_mailbox(sec) {
                    ctx.active_bundle.set(None);
                    app.navigate(Route::Mail { mailbox, open: None });
                }
            }
            ItemKey::Section(_) => {}
        };
        let selected_ids = || -> Vec<MessageId> {
            let sel = app.selected.get_untracked();
            if sel.is_empty() {
                return Vec::new();
            }
            ctx.rows()
                .into_iter()
                .filter(|r| sel.contains(&r.id))
                .flat_map(|r| r.ids)
                .collect()
        };
        let act_selected_or_open = |action: MessageAction| {
            let sel_ids = selected_ids();
            if !sel_ids.is_empty() {
                app.clear_selection();
                crate::sync::act(app, sel_ids, action);
            } else if open.is_some() {
                act_on_open(app, action);
            }
        };
        let has_target = open.is_some() || app.selected.with_untracked(|s| !s.is_empty());
        let mut handled = true;
        match key.as_str() {
            "j" | "J" | "ArrowDown" | "k" | "K" | "ArrowUp" if in_mail => {
                let delta = if matches!(key.as_str(), "j" | "J" | "ArrowDown") { 1 } else { -1 };
                if single_pane && open.is_some() {
                    // The hardware arrows scroll the visible reader on phones.
                    // Explicit J/K shortcuts still move between conversations.
                    if matches!(key.as_str(), "ArrowUp" | "ArrowDown") {
                        handled = false;
                    } else if let Some(id) = open.and_then(|id| ctx.neighbor(id, delta)) {
                        activate(ItemKey::Row(id));
                    }
                } else if let Some(item) = ctx.adjacent_item(current, delta) {
                    if single_pane {
                        ctx.keyboard_item.set(Some(item));
                        list::focus_keyboard_item(item);
                    } else {
                        js::focus_el(".scroller");
                        match item {
                            ItemKey::Bundle(sec) => {
                                if open.is_some() {
                                    router::close_to_route(Route::Mail { mailbox: mailbox.clone(), open: None });
                                }
                                ctx.active_bundle.set(Some(sec));
                            }
                            _ => activate(item),
                        }
                    }
                }
            }
            "Enter" | "o" if in_mail && (open.is_none() || bundle.is_some()) => {
                let native_activation = key == "Enter" && ev.target()
                    .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                    .is_some_and(|el| el.closest("a[href], button").ok().flatten().is_some());
                if native_activation {
                    handled = false;
                } else if let Some(item) = current.or_else(|| ctx.adjacent_item(None, 1)) {
                    activate(item);
                } else {
                    handled = false;
                }
            }
            "ArrowRight" if in_mail && !ev.shift_key() => {
                let in_tablist = ev.target()
                    .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                    .is_some_and(|el| el.closest("[role=\"tablist\"]").ok().flatten().is_some());
                if in_tablist {
                    handled = false;
                } else if open.is_none() {
                    if let Some(item) = current.or_else(|| ctx.adjacent_item(None, 1)) {
                        if !single_pane {
                            js::focus_el(".scroller");
                        }
                        activate(item);
                    } else {
                        handled = false;
                    }
                } else if single_pane {
                    handled = false;
                } else {
                    js::focus_el(".reader-scroll");
                }
            }
            "ArrowLeft" if in_mail && !ev.shift_key() => {
                let in_tablist = ev.target()
                    .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                    .is_some_and(|el| el.closest("[role=\"tablist\"]").ok().flatten().is_some());
                if in_tablist {
                    handled = false;
                } else if app.reader_fullscreen.get_untracked() {
                    crate::router::close_panel(&crate::router::Panel::ReaderFullscreen);
                } else if open.is_some() {
                    router::close_to_route(Route::Mail { mailbox: mailbox.clone(), open: None });
                    if !single_pane { focus_after_layout(".scroller"); }
                } else if let Some(parent) = mailbox.parent_inbox() {
                    router::close_to_route(Route::Mail { mailbox: parent, open: None });
                    js::focus_el(".scroller");
                } else if bundle.is_some() {
                    ctx.active_bundle.set(None);
                } else if matches!(mailbox, Mailbox::Search(_)) || !app.search.get_untracked().is_empty() {
                    app.clear_search();
                } else if mailbox != Mailbox::All {
                    app.navigate(Route::Mail { mailbox: Mailbox::All, open: None });
                    js::focus_el(".scroller");
                } else {
                    handled = false;
                }
            }
            "Escape" => {
                if js::close_message_details(true) {
                    ev.prevent_default();
                    return;
                }
                if app.reader_fullscreen.get_untracked() {
                    crate::router::close_panel(&crate::router::Panel::ReaderFullscreen);
                } else if app.selected.with_untracked(|s| !s.is_empty()) {
                    app.clear_selection();
                } else if app.drawer.get_untracked() {
                    crate::router::close_panel(&crate::router::Panel::Drawer);
                } else if open.is_some() {
                    router::close_to_route(Route::Mail { mailbox: mailbox.clone(), open: None });
                } else if bundle.is_some() {
                    ctx.active_bundle.set(None);
                } else if let Some(parent) = mailbox.parent_inbox() {
                    router::close_to_route(Route::Mail { mailbox: parent, open: None });
                } else if matches!(mailbox, Mailbox::Search(_)) || !app.search.get_untracked().is_empty() {
                    app.clear_search();
                } else {
                    handled = false;
                }
            }
            "[" => {
                let narrow = web_sys::window()
                    .and_then(|w| w.inner_width().ok())
                    .and_then(|v| v.as_f64())
                    .is_some_and(|w| w < 1100.0);
                if narrow {
                    router::toggle_panel(Panel::Drawer);
                } else {
                    app.toggle_sidebar();
                }
            }
            "z" if open.is_some() => app.toggle_fullscreen(),
            "e" if in_mail && has_target => act_selected_or_open(MessageAction::Archive),
            "#" | "Delete" if in_mail && has_target => act_selected_or_open(MessageAction::Trash),
            "!" if in_mail && has_target => act_selected_or_open(MessageAction::Spam),
            "s" if in_mail && has_target => {
                let ids = selected_ids();
                super::overlays::open_snooze(app, if ids.is_empty() {
                    open.map(|id| ctx.ids_for(id)).unwrap_or_default()
                } else {
                    ids
                });
            }
            "p" if in_mail && has_target => {
                let sel_ids = selected_ids();
                let flagged = if sel_ids.is_empty() {
                    open.is_some_and(|id| !super::reader::pinned_thread_ids(app, id).is_empty())
                } else {
                    ctx.rows().iter().any(|r| r.flagged && r.ids.iter().any(|id| sel_ids.contains(id)))
                };
                act_selected_or_open(if flagged { MessageAction::Unpin } else { MessageAction::Pin });
            }
            "x" if in_mail && open.is_some() => {
                let o = open.unwrap();
                app.selected.update(|s| {
                    if !s.remove(&o) {
                        s.insert(o);
                    }
                });
            }
            "u" if in_mail && has_target => {
                let had_sel = app.selected.with_untracked(|s| !s.is_empty());
                act_selected_or_open(MessageAction::MarkUnread);
                if !had_sel && open.is_some() {
                    router::close_to_route(Route::Mail { mailbox: mailbox.clone(), open: None });
                }
            }
            "v" if in_mail && has_target => {
                let sel_ids = selected_ids();
                let ids = if !sel_ids.is_empty() { sel_ids } else { ctx.ids_for(open.unwrap()) };
                app.open_overlay(Overlay::Move(ids));
            }
            "r" | "a" | "f" if open.is_some() => {
                let ids = ctx.ids_for(open.unwrap());
                let last = app.messages.with_untracked(|m| ids.iter().filter_map(|i| m.get(i)).max_by_key(|x| x.date).map(|x| x.id)).unwrap_or(open.unwrap());
                let mode = match key.as_str() {
                    "r" => ComposeMode::Reply,
                    "a" => ComposeMode::ReplyAll,
                    _ => ComposeMode::Forward,
                };
                open_compose_reply(app, mode, last);
            }
            "c" => app.open_compose(ComposeInit::blank()),
            "/" if in_mail => js::focus_el("#search"),
            "?" => app.open_overlay(Overlay::Help),
            _ => handled = false,
        }
        if handled {
            ev.prevent_default();
        }
    });
    on_cleanup(move || handle.remove());
}

#[component]
fn Toasts() -> impl IntoView {
    let app = app();
    view! {
        <div class="toasts" role="region" aria-label="Notifications" aria-live="polite">
            <Show when=move || app.update_ready.get()>
                <div class="toast">
                    {icon("sparkles")}<span>"A new version of WireShock is ready."</span>
                    <button class="toast-btn" on:click=move |_| js::sw_apply_update()>"Reload"</button>
                    <button class="icon-btn sm" aria-label="Later" on:click=move |_| app.update_ready.set(false)>{icon("x")}</button>
                </div>
            </Show>
            <For each=move || app.toasts.get() key=|t| t.id let:t>
                {
                    let id = t.id;
                    let cls = match t.kind { ToastKind::Error => "toast error", ToastKind::Success => "toast success", ToastKind::Info => "toast" };
                    let ic = match t.kind { ToastKind::Error => "alert", ToastKind::Success => "check", ToastKind::Info => "zap" };
                    view! {
                        <div class=cls role=if t.kind == ToastKind::Error { "alert" } else { "status" }>
                            {icon(ic)}<span>{t.text.clone()}</span>
                            {t.action.clone().map(|(label, f)| view! {
                                <button class="toast-btn" on:click=move |_| { f(); app.dismiss_toast(id); }>{label}</button>
                            })}
                            <button class="icon-btn sm" aria-label="Dismiss" on:click=move |_| app.dismiss_toast(id)>{icon("x")}</button>
                        </div>
                    }
                }
            </For>
        </div>
    }
}
