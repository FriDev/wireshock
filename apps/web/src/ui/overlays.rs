//! Dialogs: shortcut help, command palette, move-to-folder, backup/restore.
use super::settings::SHORTCUTS;
use super::{dot, icon};
use crate::api;
use crate::js;
use crate::router::{Mailbox, Route};
use crate::state::*;
use crate::sync;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wireshock_types::*;

#[component]
pub fn Overlays() -> impl IntoView {
    let app = app();
    view! {
        {move || match app.overlay.get() {
            Overlay::None => ().into_any(),
            Overlay::Help => view! { <Dialog title="Keyboard shortcuts"><HelpBody /></Dialog> }.into_any(),
            Overlay::Palette => view! { <Palette /> }.into_any(),
            Overlay::Move(ids) => view! { <Dialog title="Move to folder"><MoveBody ids /></Dialog> }.into_any(),
            Overlay::Snooze(ids) => view! { <Dialog title="Snooze until"><SnoozeBody ids /></Dialog> }.into_any(),
            Overlay::Backup => view! { <Dialog title="Back up accounts"><BackupBody /></Dialog> }.into_any(),
            Overlay::Restore => view! { <Dialog title="Restore accounts"><RestoreBody /></Dialog> }.into_any(),
        }}
    }
}

fn close(app: App) {
    app.close_overlay();
}

/// Restore focus after an overlay closes if its opener still exists.
pub(super) fn restore_focus_on_cleanup() {
    let previous = web_sys::window().and_then(|w| w.document()).and_then(|d| d.active_element())
        .and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok());
    let previous = StoredValue::new_local(previous);
    on_cleanup(move || {
        if let Some(Some(element)) = previous.try_get_value() {
            if element.is_connected() {
                let _ = element.focus();
            }
        }
    });
}

/// Cycle only through currently visible controls within a modal.
pub(super) fn trap_tab(ev: &web_sys::KeyboardEvent, panel: &web_sys::HtmlElement) {
    if ev.key() != "Tab" {
        return;
    }
    let Ok(nodes) = panel.query_selector_all(
        "a[href], button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [contenteditable=true], [tabindex]:not([tabindex='-1'])",
    ) else { return };
    let controls = (0..nodes.length())
        .filter_map(|i| nodes.item(i)?.dyn_into::<web_sys::HtmlElement>().ok())
        .filter(|el| el.offset_width() > 0 && el.offset_height() > 0)
        .collect::<Vec<_>>();
    let (Some(first), Some(last)) = (controls.first(), controls.last()) else {
        ev.prevent_default();
        return;
    };
    let current = panel.owner_document().and_then(|d| d.active_element());
    let outside = current.as_ref().is_none_or(|el| !panel.contains(Some(el)));
    if ev.shift_key() {
        if outside || current.as_ref().is_some_and(|el| first.is_same_node(Some(el))) {
            ev.prevent_default();
            let _ = last.focus();
        }
    } else if outside || current.as_ref().is_some_and(|el| last.is_same_node(Some(el))) {
        ev.prevent_default();
        let _ = first.focus();
    }
}

#[component]
fn Dialog(title: &'static str, children: Children) -> impl IntoView {
    let app = app();
    let panel = NodeRef::<html::Div>::new();
    restore_focus_on_cleanup();
    Effect::new(move |_| {
        if let Some(p) = panel.get() {
            let initial = p.query_selector("[data-initial-focus]").ok().flatten()
                .or_else(|| p.query_selector("input:not([type=hidden]), select, textarea, .dialog-body button, .dialog-body [href]").ok().flatten())
                .or_else(|| p.query_selector(".dialog-x").ok().flatten());
            if let Some(el) = initial.and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok()) {
                let _ = el.focus();
            }
        }
    });
    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        if ev.key() == "Escape" {
            ev.stop_propagation();
            close(app);
        } else if let Some(panel) = panel.get_untracked() {
            trap_tab(&ev, &panel);
        }
    };
    view! {
        <div class="overlay" on:click=move |ev| {
            if ev.target() == ev.current_target() { close(app); }
        } on:keydown=on_key>
            <div class="dialog" node_ref=panel role="dialog" aria-modal="true" aria-label=title>
                <header class="dialog-head">
                    <h2>{title}</h2>
                    <button class="icon-btn dialog-x" aria-label="Close" on:click=move |_| close(app)>{icon("x")}</button>
                </header>
                <div class="dialog-body">{children()}</div>
            </div>
        </div>
    }
}

#[component]
fn HelpBody() -> impl IntoView {
    view! {
        <dl class="kbd-list">
            {SHORTCUTS.iter().map(|(k, d)| view! { <div><dt><kbd>{*k}</kbd></dt><dd>{*d}</dd></div> }).collect_view()}
        </dl>
    }
}

#[component]
fn MoveBody(ids: Vec<MessageId>) -> impl IntoView {
    let app = app();
    let account = ids.first().and_then(|i| app.messages.with_untracked(|m| m.get(i).map(|x| x.account_id.clone())));
    let current_folder = ids.first().and_then(|i| app.messages.with_untracked(|m| m.get(i).map(|x| x.folder_id)));
    let filter = RwSignal::new(String::new());
    let folders = Memo::new(move |_| {
        let f = filter.get().to_lowercase();
        let mut v: Vec<Folder> = app.folders.with(|fs| {
            fs.values()
                .filter(|x| Some(&x.account_id) == account.as_ref() && x.selectable && Some(x.id) != current_folder)
                .filter(|x| f.is_empty() || x.path.to_lowercase().contains(&f))
                .cloned()
                .collect()
        });
        v.sort_by(|a, b| (a.role == FolderRole::Other).cmp(&(b.role == FolderRole::Other)).then_with(|| a.path.cmp(&b.path)));
        v
    });
    let ids = StoredValue::new(ids);
    view! {
        <input class="dialog-filter" type="search" placeholder="Filter folders" aria-label="Filter folders"
            on:input=move |ev| filter.set(event_target_value(&ev)) />
        <ul class="pick-list" role="listbox">
            <For each=move || folders.get() key=|f| f.id let:f>
                {
                    let fid = f.id;
                    view! {
                        <li><button role="option" on:click=move |_| {
                            let ids = ids.get_value();
                            if matches!(app.route.get_untracked(), Route::Mail { open: Some(id), .. } if ids.contains(&id)) {
                                super::reader::act_on_open(app, MessageAction::Move { folder_id: fid });
                            } else {
                                close(app);
                                sync::act(app, ids, MessageAction::Move { folder_id: fid });
                            }
                        }>{icon(role_icon(f.role))}<span>{f.path.clone()}</span></button></li>
                    }
                }
            </For>
        </ul>
    }
}

fn pass_strength(p: &str) -> (&'static str, &'static str) {
    let len = p.chars().count();
    let classes = [p.chars().any(|c| c.is_lowercase()), p.chars().any(|c| c.is_uppercase()), p.chars().any(|c| c.is_ascii_digit()), p.chars().any(|c| !c.is_alphanumeric())]
        .iter()
        .filter(|x| **x)
        .count();
    match (len, classes) {
        (0, _) => ("", ""),
        (l, _) if l < 10 => ("Too short — use at least 10 characters", "weak"),
        (l, c) if l >= 16 || (l >= 12 && c >= 3) => ("Strong", "strong"),
        _ => ("Okay — longer is stronger", "ok"),
    }
}

#[component]
fn BackupBody() -> impl IntoView {
    let app = app();
    let pass = RwSignal::new(String::new());
    let pass2 = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let p = pass.get_untracked();
        if p.chars().count() < 10 {
            error.set(Some("Use a passphrase of at least 10 characters.".into()));
            return;
        }
        if p != pass2.get_untracked() {
            error.set(Some("The passphrases don't match.".into()));
            return;
        }
        error.set(None);
        busy.set(true);
        spawn_local(async move {
            let res: Result<(), String> = async {
                let (status, text) = api::raw("GET", "/api/accounts/export", None).await.map_err(|e| e.message())?;
                if !(200..300).contains(&status) {
                    return Err(serde_json::from_str::<ApiError>(&text).map(|e| e.message).unwrap_or_else(|_| format!("Export failed ({status})")));
                }
                // Validate shape before encrypting.
                let _: AccountsExport = serde_json::from_str(&text).map_err(|_| "Unexpected export format".to_string())?;
                let enc = js::encrypt_backup(&text, &p).await.map_err(|e| js::err_msg(&e))?;
                let parts = js::local_parts(js::now());
                let name = format!("wireshock-backup-{:04}-{:02}-{:02}.wireshock", parts[0], parts[1], parts[2]);
                js::save_text(&name, &enc.as_string().unwrap_or_default(), "application/json");
                Ok(())
            }
            .await;
            let visible = busy.try_set(false).is_none();
            match res {
                Ok(()) => {
                    if visible { close(app); }
                    app.toast_ok("Backup downloaded. Keep it and your passphrase somewhere safe.");
                }
                Err(e) if visible => error.set(Some(e)),
                Err(e) => app.toast_err(e),
            }
        });
    };
    view! {
        <form class="dialog-form" on:submit=submit novalidate>
            <p class="muted">"Choose a passphrase to lock the file. You'll need it to restore. It never leaves this device."</p>
            <label class="field"><span>"Passphrase"</span>
                <input type="password" autocomplete="new-password" prop:value=move || pass.get() on:input=move |ev| pass.set(event_target_value(&ev)) /></label>
            <p class=move || format!("strength {}", pass_strength(&pass.get()).1)>{move || pass_strength(&pass.get()).0}</p>
            <label class="field"><span>"Repeat passphrase"</span>
                <input type="password" autocomplete="new-password" prop:value=move || pass2.get() on:input=move |ev| pass2.set(event_target_value(&ev)) /></label>
            <Show when=move || error.get().is_some()><p class="form-error" role="alert">{icon("alert")}{move || error.get().unwrap_or_default()}</p></Show>
            <div class="dialog-actions">
                <button type="button" class="btn" on:click=move |_| close(app)>"Cancel"</button>
                <button type="submit" class="btn primary" disabled=move || busy.get()>{move || if busy.get() { "Encrypting…" } else { "Encrypt & download" }}</button>
            </div>
        </form>
    }
}

#[component]
fn RestoreBody() -> impl IntoView {
    let app = app();
    let file = RwSignal::new_local(None::<web_sys::File>);
    let pass = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let pick = move |_| {
        spawn_local(async move {
            if let Ok(v) = js::pick_file(".wireshock,application/json").await {
                if let Ok(f) = v.dyn_into::<web_sys::File>() {
                    let _ = file.try_set(Some(f));
                }
            }
        });
    };
    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(f) = file.get_untracked() else {
            error.set(Some("Choose your .wireshock backup file.".into()));
            return;
        };
        error.set(None);
        busy.set(true);
        let p = pass.get_untracked();
        spawn_local(async move {
            let res: Result<usize, String> = async {
                let text = js::file_text(&f).await.map_err(|e| js::err_msg(&e))?.as_string().unwrap_or_default();
                let plain = js::decrypt_backup(&text, &p).await.map_err(|e| js::err_msg(&e))?.as_string().unwrap_or_default();
                let export: AccountsExport = serde_json::from_str(&plain).map_err(|_| "The backup's contents aren't readable.".to_string())?;
                let created: Vec<Account> = api::post("/api/accounts/import", &export).await.map_err(|e| e.message())?;
                Ok(created.len())
            }
            .await;
            let visible = busy.try_set(false).is_none();
            match res {
                Ok(n) => {
                    if visible { close(app); }
                    app.toast_ok(format!("Restored {n} account{}", if n == 1 { "" } else { "s" }));
                    spawn_local(async move {
                        sync::refresh_accounts(app).await;
                        sync::pull(app).await;
                    });
                }
                Err(e) if visible => error.set(Some(e)),
                Err(e) => app.toast_err(e),
            }
        });
    };
    view! {
        <form class="dialog-form" on:submit=submit novalidate>
            <button type="button" class="file-pick" on:click=pick>
                {icon("upload")}
                <span>{move || file.get().map(|f| f.name()).unwrap_or_else(|| "Choose backup file (.wireshock)".into())}</span>
            </button>
            <label class="field"><span>"Passphrase"</span>
                <input type="password" autocomplete="current-password" prop:value=move || pass.get() on:input=move |ev| pass.set(event_target_value(&ev)) /></label>
            <Show when=move || error.get().is_some()><p class="form-error" role="alert">{icon("alert")}{move || error.get().unwrap_or_default()}</p></Show>
            <div class="dialog-actions">
                <button type="button" class="btn" on:click=move |_| close(app)>"Cancel"</button>
                <button type="submit" class="btn primary" disabled=move || busy.get()>{move || if busy.get() { "Decrypting…" } else { "Restore accounts" }}</button>
            </div>
        </form>
    }
}

#[derive(Clone)]
struct Cmd {
    label: String,
    hint: String,
    icon: &'static str,
    color: Option<String>,
    run: std::sync::Arc<dyn Fn(App) + Send + Sync>,
}

impl PartialEq for Cmd {
    fn eq(&self, o: &Self) -> bool {
        self.label == o.label
    }
}

#[component]
fn Palette() -> impl IntoView {
    let app = app();
    let q = RwSignal::new(String::new());
    let sel = RwSignal::new(0usize);
    let input = NodeRef::<html::Input>::new();
    restore_focus_on_cleanup();
    Effect::new(move |_| {
        if let Some(i) = input.get() {
            let _ = i.focus();
        }
    });
    let all = move || -> Vec<Cmd> {
        let go = |r: Route| -> std::sync::Arc<dyn Fn(App) + Send + Sync> { std::sync::Arc::new(move |a: App| a.navigate(r.clone())) };
        let mut v = vec![
            Cmd { label: "Compose new message".into(), hint: "C".into(), icon: "pencil", color: None, run: std::sync::Arc::new(|a: App| a.open_compose(ComposeInit::blank())) },
            Cmd { label: "All inboxes".into(), hint: String::new(), icon: "layers", color: None, run: go(Route::Mail { mailbox: Mailbox::All, open: None }) },
            Cmd { label: "Snoozed".into(), hint: String::new(), icon: "clock", color: None, run: go(Route::Mail { mailbox: Mailbox::Snoozed, open: None }) },
            Cmd { label: "Pinned".into(), hint: String::new(), icon: "pin", color: None, run: go(Route::Mail { mailbox: Mailbox::Pinned, open: None }) },
            Cmd { label: "Sent".into(), hint: String::new(), icon: "send", color: None, run: go(Route::Mail { mailbox: Mailbox::Role(FolderRole::Sent), open: None }) },
            Cmd { label: "Drafts".into(), hint: String::new(), icon: "pencil", color: None, run: go(Route::Mail { mailbox: Mailbox::Role(FolderRole::Drafts), open: None }) },
            Cmd { label: "Archive".into(), hint: String::new(), icon: "archive", color: None, run: go(Route::Mail { mailbox: Mailbox::Role(FolderRole::Archive), open: None }) },
            Cmd { label: "Signatures".into(), hint: String::new(), icon: "signature", color: None, run: go(Route::Settings("signatures".into())) },
            Cmd { label: "Re-categorize Smart Inbox".into(), hint: String::new(), icon: "wand", color: None, run: std::sync::Arc::new(|a: App| {
                spawn_local(async move {
                    match sync::recategorize_inbox(a).await {
                        Ok(result) => a.toast_ok(sync::recategorize_notice(result)),
                        Err(e) => a.toast_err(e),
                    }
                });
            }) },
            Cmd { label: "Settings".into(), hint: String::new(), icon: "settings", color: None, run: go(Route::Settings(String::new())) },
            Cmd { label: "Add account".into(), hint: String::new(), icon: "plus", color: None, run: go(Route::AddAccount) },
            Cmd { label: "Back up accounts".into(), hint: String::new(), icon: "download", color: None, run: std::sync::Arc::new(|a: App| a.open_overlay(Overlay::Backup)) },
            Cmd { label: "Toggle dark mode".into(), hint: String::new(), icon: "sun", color: None, run: std::sync::Arc::new(|a: App| {
                let dark = a.dark.get_untracked();
                sync::save_settings(a, |s| s.theme = if dark { Theme::Light } else { Theme::Dark });
            }) },
            Cmd {
                label: if app.sidebar_collapsed.get_untracked() { "Expand sidebar".into() } else { "Collapse sidebar".into() },
                hint: "[".into(),
                icon: if app.sidebar_collapsed.get_untracked() { "panel-left-open" } else { "panel-left-close" },
                color: None,
                run: std::sync::Arc::new(|a: App| a.toggle_sidebar()),
            },
            Cmd {
                label: if app.reader_fullscreen.get_untracked() { "Exit fullscreen reader".into() } else { "Fullscreen reader".into() },
                hint: "Z".into(),
                icon: if app.reader_fullscreen.get_untracked() { "shrink" } else { "maximize" },
                color: None,
                run: std::sync::Arc::new(|a: App| {
                    if matches!(a.route.get_untracked(), Route::Mail { open: Some(_), .. }) {
                        a.toggle_fullscreen();
                    } else {
                        a.toast("Open a conversation first to read in fullscreen");
                    }
                }),
            },
            Cmd {
                label: if app.settings.with_untracked(|s| s.density == Density::Compact) { "Switch to comfortable density".into() } else { "Switch to compact density".into() },
                hint: String::new(),
                icon: "layers",
                color: None,
                run: std::sync::Arc::new(|a: App| {
                    let compact = a.settings.with_untracked(|s| s.density == Density::Compact);
                    sync::save_settings(a, |s| s.density = if compact { Density::Comfortable } else { Density::Compact });
                }),
            },
            Cmd { label: "Sync now".into(), hint: String::new(), icon: "refresh", color: None, run: std::sync::Arc::new(sync::sync_now) },
            Cmd { label: "Keyboard shortcuts".into(), hint: "?".into(), icon: "keyboard", color: None, run: std::sync::Arc::new(|a: App| a.open_overlay(Overlay::Help)) },
        ];
        for a in app.accounts.get_untracked() {
            v.push(Cmd {
                label: format!("Inbox — {}", a.email),
                hint: String::new(),
                icon: "inbox",
                color: Some(a.color.clone()),
                run: go(Route::Mail { mailbox: Mailbox::Account(a.id.clone()), open: None }),
            });
        }
        v
    };
    let commands = StoredValue::new(all());
    let reader_unsubscribe = expect_context::<super::reader::ReaderUnsubscribe>();
    let filtered = Memo::new(move |_| {
        let t = q.get().to_lowercase();
        let mut matches = commands.with_value(|c| c.iter().filter(|x| t.is_empty() || x.label.to_lowercase().contains(&t)).cloned().collect::<Vec<_>>());
        if "unsubscribe".contains(&t) && reader_unsubscribe.target(app).is_some() {
            matches.push(Cmd {
                label: "Unsubscribe".into(),
                hint: String::new(),
                icon: "unsubscribe",
                color: None,
                run: std::sync::Arc::new(move |app| reader_unsubscribe.run(app)),
            });
        }
        matches
    });
    let run = move |i: usize| {
        let c = filtered.with_untracked(|f| f.get(i).cloned());
        let search = q.get_untracked();
        if let Some(c) = c {
            (c.run)(app);
        } else if !search.trim().is_empty() {
            app.navigate(Route::Mail { mailbox: Mailbox::Search(search), open: None });
        }
        if app.overlay.get_untracked() == Overlay::Palette {
            close(app);
        }
    };
    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        if ev.is_composing() {
            return;
        }
        let n = filtered.with_untracked(|f| f.len()).max(1);
        match ev.key().as_str() {
            "ArrowDown" => {
                ev.prevent_default();
                sel.update(|s| *s = (*s + 1) % n);
            }
            "ArrowUp" => {
                ev.prevent_default();
                sel.update(|s| *s = (*s + n - 1) % n);
            }
            "Enter" => {
                ev.prevent_default();
                run(sel.get_untracked());
            }
            "Escape" => {
                ev.stop_propagation();
                close(app);
            }
            "Tab" => ev.prevent_default(),
            _ => {}
        }
    };
    view! {
        <div class="overlay top" on:click=move |ev| if ev.target() == ev.current_target() { close(app) }>
            <div class="palette" role="dialog" aria-modal="true" aria-label="Command palette">
                <div class="palette-input">
                    {icon("command")}
                    <input node_ref=input type="text" placeholder="Type a command, or search mail…" aria-label="Command"
                        role="combobox" aria-expanded="true" aria-controls="palette-list"
                        aria-activedescendant=move || if filtered.with(|f| f.is_empty()) { "palette-search-mail".into() } else { format!("palette-option-{}", sel.get()) }
                        on:input=move |ev| { q.set(event_target_value(&ev)); sel.set(0); } on:keydown=on_key />
                </div>
                <ul class="palette-list" id="palette-list" role="listbox">
                    {move || {
                        let f = filtered.get();
                        if f.is_empty() {
                            return view! { <li class="palette-empty" id="palette-search-mail" role="option" aria-selected="true"
                                on:click=move |_| run(0)>{icon("search")}{format!("Search mail for “{}”", q.get())}</li> }.into_any();
                        }
                        f.into_iter().enumerate().map(|(i, c)| view! {
                            <li id=format!("palette-option-{i}") role="option" aria-selected=move || (sel.get() == i).to_string() class:sel=move || sel.get() == i
                                on:mousemove=move |_| sel.set(i) on:click=move |_| run(i)>
                                {match c.color.clone() { Some(col) => dot(col).into_any(), None => icon(c.icon).into_any() }}
                                <span>{c.label.clone()}</span>
                                {(!c.hint.is_empty()).then(|| view! { <kbd>{c.hint.clone()}</kbd> })}
                            </li>
                        }).collect_view().into_any()
                    }}
                </ul>
            </div>
        </div>
    }
}

fn inbox_target(app: App, message: &MessageSummary) -> bool {
    !message.search_only && app.folder_role(message.folder_id) == FolderRole::Inbox
}

pub(super) fn has_snoozable(app: App, ids: &[MessageId]) -> bool {
    app.messages.with(|messages| ids.iter().any(|id| messages.get(id).is_some_and(|m| inbox_target(app, m))))
}

pub(super) fn open_snooze(app: App, mut ids: Vec<MessageId>) {
    app.messages.with_untracked(|messages| ids.retain(|id| messages.get(id).is_some_and(|m| inbox_target(app, m))));
    if !ids.is_empty() {
        app.open_overlay(Overlay::Snooze(ids));
    }
}

#[component]
fn SnoozeBody(ids: Vec<MessageId>) -> impl IntoView {
    let app = app();
    let current = app.messages.with_untracked(|messages| {
        ids.iter().filter_map(|id| messages.get(id)?.snoozed_until).min()
    });
    let already_snoozed = current.is_some();
    let current = current.filter(|_| ids.len() == 1);
    let ids = StoredValue::new(ids);
    let custom = RwSignal::new(String::new());
    let pending = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let parsed = Memo::new(move |_| {
        let now = js::now();
        custom.with(|value| {
            let at = js::parse_snooze_time(value, now);
            (at.is_finite() && at > now).then_some(at as i64)
        })
    });
    let set_custom = move |value| {
        custom.set(value);
        error.set(None);
    };
    let submit = move |until: Option<i64>| {
        if pending.get_untracked() {
            return;
        }
        if until.is_some_and(|at| at <= js::now() as i64) {
            error.set(Some("Choose a date and time in the future.".into()));
            return;
        }
        error.set(None);
        pending.set(true);
        let request = SnoozeRequest { ids: ids.get_value(), until };
        let route = app.route.get_untracked();
        spawn_local(async move {
            match api::post::<_, OkResponse>("/api/messages/snooze", &request).await {
                Ok(_) => {
                    match route {
                        Route::Mail { ref mailbox, open: Some(id) }
                            if app.route.get_untracked() == route && request.ids.contains(&id)
                                && (until.is_none() || *mailbox != Mailbox::Snoozed) =>
                        {
                            crate::router::close_to_route(Route::Mail { mailbox: mailbox.clone(), open: None });
                        }
                        _ if app.overlay.get_untracked() == Overlay::Snooze(request.ids.clone()) => close(app),
                        _ => {}
                    }
                    app.clear_selection();
                    app.toast_ok(match until {
                        Some(at) => format!("Snoozed until {}", js::fmt_full(at as f64)),
                        None => "Returned to inbox".into(),
                    });
                    sync::pull(app).await;
                }
                Err(err) => {
                    let message = if err.is_offline() {
                        "Connect to the internet and try again.".into()
                    } else {
                        err.message()
                    };
                    if error.try_set(Some(message.clone())).is_some() {
                        app.toast_err(message);
                    }
                    let _ = pending.try_set(false);
                }
            }
        });
    };
    view! {
        {current.map(|until| view! {
            <p class="snooze-current muted">{format!("Returns {}", js::fmt_full(until as f64))}</p>
        })}
        <form class="snooze-custom" on:submit=move |ev| {
            ev.prevent_default();
            if let Some(at) = parsed.get_untracked() {
                submit(Some(at));
            } else {
                error.set(Some("Enter a future time, such as “in 2 hours” or “tomorrow at noon”.".into()));
            }
        }>
            <label for="snooze-time">"When should this return?"</label>
            <input id="snooze-time" type="text" data-initial-focus="" autocomplete="off"
                enterkeyhint="go" aria-describedby="snooze-preview"
                placeholder="e.g. tomorrow at noon" disabled=move || pending.get()
                prop:value=move || custom.get()
                on:input=move |ev| set_custom(event_target_value(&ev)) />
            <details class="snooze-picker">
                <summary>"Use a date picker"</summary>
                <input type="datetime-local" aria-label="Choose a local date and time"
                    disabled=move || pending.get() on:input=move |ev| set_custom(event_target_value(&ev)) />
            </details>
            <p id="snooze-preview" class="snooze-preview" role="status">
                {move || parsed.get().map(|at| format!("Returns {}", js::fmt_full(at as f64)))}
            </p>
            <button class="btn primary" type="submit" disabled=move || pending.get()>"Snooze"</button>
        </form>
        <ul class="pick-list snooze-presets" aria-label="Quick snooze times">
            <li><button type="button" disabled=move || pending.get()
                on:click=move |_| submit(Some(js::now() as i64 + 3_600_000))>{icon("clock")}"In one hour"</button></li>
            <li><button type="button" disabled=move || pending.get()
                on:click=move |_| submit(Some(js::local_at(1, 8, 0) as i64))>{icon("sun")}"Tomorrow at 8:00 AM"</button></li>
            <li><button type="button" disabled=move || pending.get()
                on:click=move |_| submit(Some(js::local_at(7, 8, 0) as i64))>{icon("schedule")}"In one week at 8:00 AM"</button></li>
        </ul>
        {already_snoozed.then(|| view! {
            <button class="btn ghost block" type="button" disabled=move || pending.get()
                on:click=move |_| submit(None)>{icon("inbox")}"Return to inbox now"</button>
        })}
        <p class="snooze-status" role="status">{move || if pending.get() { Some("Saving…".into()) } else { error.get() }}</p>
    }
}
