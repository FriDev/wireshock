//! Settings: preferences, accounts, notifications, backup/restore, security.
use super::onboarding::enable_push;
use super::{dot, icon};
use crate::api::{self, enc};
use crate::js;
use crate::router::Route;
use crate::state::*;
use crate::sync;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wireshock_types::*;

const SECTIONS: [(&str, &str, &str); 12] = [
    ("general", "General", "settings"),
    ("accounts", "Accounts", "users"),
    ("signatures", "Signatures", "signature"),
    ("ai", "AI", "sparkles"),
    ("categories", "Inbox categories", "layers"),
    ("tags", "Tags", "tag"),
    ("plan", "Plan & usage", "gauge"),
    ("notifications", "Notifications", "bell"),
    ("backup", "Backup", "download"),
    ("security", "Security", "key"),
    ("shortcuts", "Shortcuts", "keyboard"),
    ("admin", "Administration", "shield"),
];

#[component]
pub fn SettingsPage() -> impl IntoView {
    let app = app();
    let section = Memo::new(move |_| match app.route.get() {
        Route::Settings(s) => s,
        _ => String::new(),
    });
    let active = Memo::new(move |_| {
        let s = section.get();
        if s.starts_with("account-") { "accounts".to_string() } else { s }
    });
    let instance_admin = move || app.user.with(|u| u.as_ref().is_some_and(|u| u.is_admin))
        && app.server_info.with(|info| info.as_ref().is_some_and(|info| !info.standalone_admin));
    let body = NodeRef::<html::Div>::new();
    Effect::new(move |previous: Option<String>| {
        let current = section.get();
        if previous.as_ref().is_some_and(|previous| previous != &current) {
            if let Some(body) = body.get_untracked() {
                body.set_scroll_top(0);
            }
            if current.is_empty() {
                js::focus_el(".settings-nav h1");
            } else {
                js::focus_el(".settings .set-section h2");
            }
        }
        current
    });
    view! {
        <main class="pane settings" id="main" class:has-section=move || !section.get().is_empty()>
            <nav class="settings-nav" aria-label="Settings sections">
                <div class="settings-nav-head">
                    <button type="button" class="icon-btn only-mobile-tablet" aria-label="Open navigation" on:click=move |_| crate::router::open_panel(crate::router::Panel::Drawer)>{icon("menu")}</button>
                    <h1 tabindex="-1">"Settings"</h1>
                </div>
                <div class="settings-nav-items">
                    {move || SECTIONS.iter().filter(|(id, _, _)| *id != "admin" || instance_admin()).map(|(id, label, ic)| {
                        let id = id.to_string();
                        let id2 = id.clone();
                        let selected = move || active.get() == id2 || (active.get().is_empty() && id2 == "general");
                        view! {
                            <a class="nav-item" href=format!("#/settings/{id}") class:active=selected.clone() aria-current=move || selected().then_some("page")>
                                {icon(ic)}<span class="nav-label">{*label}</span>{icon("chevron-right")}
                            </a>
                        }
                    }).collect_view()}
                    {js::is_android_wrapper().then(|| view! {
                        <button type="button" class="nav-item" on:click=move |_| js::open_android_connection()>
                            {icon("settings")}<span class="nav-label">"Android connection"</span>{icon("chevron-right")}
                        </button>
                    })}
                    <button type="button" class="nav-item settings-sign-out danger-text" on:click=move |_| sign_out(app)>{icon("logout")}<span class="nav-label">"Sign out"</span></button>
                </div>
            </nav>
            <div class="settings-body" node_ref=body>
                <div class="settings-section-header">
                    <a class="btn ghost only-mobile settings-back" href="#/settings" data-history-back="">{icon("chevron-left")}"Settings"</a>
                </div>
                {move || match active.get().as_str() {
                    "accounts" => view! { <AccountsSection /> }.into_any(),
                    "ai" => view! { <super::ai_reply::AiSettings /> }.into_any(),
                    "tags" => view! { <super::tags::TagsSettings /> }.into_any(),
                    "categories" => view! { <super::categories::CategoriesSettings /> }.into_any(),
                    "signatures" => view! { <SignaturesSection /> }.into_any(),
                    "notifications" => view! { <NotificationsSection /> }.into_any(),
                    "backup" => view! { <BackupSection /> }.into_any(),
                    "security" => view! { <SecuritySection /> }.into_any(),
                    "shortcuts" => view! { <ShortcutsSection /> }.into_any(),
                    "plan" => view! { <super::admin::PlanSection /> }.into_any(),
                    "admin" if instance_admin() => view! { <super::admin::AdminSection /> }.into_any(),
                    _ => view! { <GeneralSection /> }.into_any(),
                }}
            </div>
        </main>
    }
}

fn sign_out(app: App) {
    spawn_local(async move {
        if let Some(endpoint) = js::push_endpoint().await.ok().and_then(|v| v.as_string()) {
            let _ = api::post::<_, OkResponse>("/api/push/unsubscribe", &serde_json::json!({ "endpoint": endpoint })).await;
        }
        let _ = js::push_unsubscribe().await;
        let _ = api::raw("POST", "/api/auth/logout", Some("{}".into())).await;
        sync::wipe_local(app).await;
        app.phase.set(Phase::SignedOut);
        crate::router::replace(&Route::default());
    });
}

#[component]
fn Toggle(label: &'static str, hint: &'static str, value: Signal<bool>, on_change: Callback<bool>) -> impl IntoView {
    let id = format!("t-{}", label.to_lowercase().replace(' ', "-"));
    view! {
        <div class="set-row">
            <div class="set-text"><label for=id.clone()>{label}</label><p>{hint}</p></div>
            <div class="setting-switch">
                <input id=id.clone() type="checkbox" role="switch" class="switch" prop:checked=move || value.get()
                    on:change=move |ev| on_change.run(event_target_checked(&ev)) />
                <label for=id aria-hidden="true"></label>
            </div>
        </div>
    }
}

fn swipe_options() -> Vec<(SwipeAction, &'static str)> {
    vec![
        (SwipeAction::Archive, "Archive"),
        (SwipeAction::Trash, "Trash"),
        (SwipeAction::ToggleRead, "Read / unread"),
        (SwipeAction::Pin, "Pin"),
        (SwipeAction::None, "Nothing"),
    ]
}

fn swipe_key(a: SwipeAction) -> &'static str {
    match a {
        SwipeAction::Archive => "archive",
        SwipeAction::Trash => "trash",
        SwipeAction::ToggleRead => "toggle_read",
        SwipeAction::Pin => "pin",
        SwipeAction::None => "none",
    }
}

#[component]
pub(crate) fn OpenTrackingPreference(#[prop(optional)] onboarding: bool) -> impl IntoView {
    let app = app();
    let available = move || app.server_info.with(|info| info.as_ref().is_some_and(|info| info.open_tracking_available));
    view! {
        <Show when=available fallback=move || (!onboarding && app.server_info.with(|info| info.is_some())).then(|| view! {
            <div class="set-row"><div class="set-text">
                <span class="set-label">"Open tracking"</span>
                <p>"This server hasn’t enabled open tracking."</p>
            </div></div>
        })>
            <Toggle label="Track opens by default"
                hint="Adds a tiny remote image to outgoing mail. Image loads can suggest an open. Change this in the composer for mailboxes with a Sent folder."
                value=Signal::derive(move || app.settings.with(|s| s.track_sent_opens))
                on_change=Callback::new(move |value| sync::save_settings(app, |s| s.track_sent_opens = value)) />
        </Show>
    }
}

#[component]
fn GeneralSection() -> impl IntoView {
    let app = app();
    let s = app.settings;
    let theme_btn = move |t: Theme, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || (s.get().theme == t).to_string() class:on=move || s.get().theme == t
                on:click=move |_| sync::save_settings(app, |x| x.theme = t)>{label}</button>
        }
    };
    let density_btn = move |d: Density, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || (s.get().density == d).to_string() class:on=move || s.get().density == d
                on:click=move |_| sync::save_settings(app, |x| x.density = d)>{label}</button>
        }
    };
    let swipe_select = move |left: bool| {
        let current = move || swipe_key(if left { s.get().swipe_left } else { s.get().swipe_right });
        let id = if left { "swipe-left" } else { "swipe-right" };
        view! {
            <select id=id prop:value=current on:change=move |ev| {
                let v = event_target_value(&ev);
                let a = swipe_options().into_iter().find(|(a, _)| swipe_key(*a) == v).map(|x| x.0).unwrap_or(SwipeAction::None);
                sync::save_settings(app, |x| if left { x.swipe_left = a } else { x.swipe_right = a });
            }>
                {swipe_options().into_iter().map(|(a, l)| view! { <option value=swipe_key(a)>{l}</option> }).collect_view()}
            </select>
        }
    };
    let recat_busy = RwSignal::new(false);
    view! {
        <section class="set-section">
            <h2 tabindex="-1">"General"</h2>
            <div class="set-card">
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Appearance"</span><p>"Follow your device, or pick a side."</p></div>
                    <div class="seg" role="group" aria-label="Theme">
                        {theme_btn(Theme::System, "Auto")}{theme_btn(Theme::Light, "Light")}{theme_btn(Theme::Dark, "Dark")}
                    </div>
                </div>
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Density"</span><p>"Compact fits more conversations on screen."</p></div>
                    <div class="seg" role="group" aria-label="Density">
                        {density_btn(Density::Comfortable, "Comfortable")}{density_btn(Density::Compact, "Compact")}
                    </div>
                </div>
                <Toggle label="Smart Inbox" hint="Group your inboxes by category, with pinned mail on top."
                    value=Signal::derive(move || s.get().smart_inbox) on_change=Callback::new(move |v| sync::save_settings(app, |x| x.smart_inbox = v)) />
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Inbox categories"</span>
                        <p>"Manage your categories and automatic sorting."</p>
                    </div>
                    <a class="btn sm" href="#/settings/categories">"Manage categories"</a>
                </div>
                <div class="set-row">
                    <div class="set-text">
                        <span class="set-label">"Re-categorize inbox"</span>
                        <p>"Re-sort cached mail with improved Smart Inbox rules while keeping your per-sender overrides."</p>
                    </div>
                    <button class="btn sm" disabled=move || recat_busy.get() on:click=move |_| {
                        recat_busy.set(true);
                        spawn_local(async move {
                            match sync::recategorize_inbox(app).await {
                                Ok(result) => app.toast_ok(sync::recategorize_notice(result)),
                                Err(e) => app.toast_err(e),
                            }
                            recat_busy.set(false);
                        });
                    }>{icon("wand")}{move || if recat_busy.get() { "Sorting…" } else { "Re-categorize" }}</button>
                </div>
                <Toggle label="Load remote images" hint="Remote images can tell senders when you open their mail. Off keeps you private."
                    value=Signal::derive(move || s.get().load_remote_images) on_change=Callback::new(move |v| sync::save_settings(app, |x| x.load_remote_images = v)) />
                <div class="set-row">
                    <div class="set-text"><label for="undo-send">"Undo send"</label><p>"How long you can take back a message after hitting Send."</p></div>
                    <select id="undo-send" prop:value=move || s.get().undo_send_seconds.to_string()
                        on:change=move |ev| { let v: u32 = event_target_value(&ev).parse().unwrap_or(5); sync::save_settings(app, |x| x.undo_send_seconds = v); }>
                        <option value="0">"Off"</option><option value="5">"5 seconds"</option><option value="10">"10 seconds"</option>
                        <option value="20">"20 seconds"</option><option value="30">"30 seconds"</option>
                    </select>
                </div>
            </div>
            <h3>"Open tracking"</h3>
            <div class="set-card"><OpenTrackingPreference /></div>
            <h3>"Swipe actions"</h3>
            <div class="set-card">
                <div class="set-row"><div class="set-text"><label for="swipe-left">"Swipe left"</label><p>"On touch screens, swipe a conversation to the left."</p></div>{swipe_select(true)}</div>
                <div class="set-row"><div class="set-text"><label for="swipe-right">"Swipe right"</label><p>"Swipe a conversation to the right."</p></div>{swipe_select(false)}</div>
            </div>
            <p class="set-foot">{move || if app.demo.get() {
                "WireShock demo · changes stay in this browser tab.".to_string()
            } else {
                match (app.instance_name(), app.server_info.with(|i| i.as_ref().map(|i| i.version.clone()))) {
                    (Some(n), Some(v)) => format!("{n} · WireShock {v}"),
                    (None, Some(v)) => format!("WireShock {v} · Email at the speed of thought."),
                    _ => "WireShock · Email at the speed of thought.".to_string(),
                }
            }}</p>
        </section>
    }
}

#[component]
fn AccountsSection() -> impl IntoView {
    let app = app();
    spawn_local(sync::refresh_usage(app));
    let at_limit = Memo::new(move |_| {
        let count = app.accounts.with(|a| a.len() as u32);
        app.usage.with(|u| {
            u.as_ref().is_some_and(|u| {
                u.limits.max_accounts > 0
                    && u.limits.max_accounts < 1000
                    && count >= u.limits.max_accounts
            })
        })
    });
    view! {
        <section class="set-section">
            <div class="set-head-row">
                <h2 tabindex="-1">"Accounts"</h2>
                <a class="btn primary sm" href="#/add-account">{icon("plus")}"Add account"</a>
            </div>

            // Shown from first paint, independent of the mailboxes loading or failing to load.
            <Show when=move || app.demo.get()>
                <super::admin::DemoSignupCard compact=true />
            </Show>
            <Show when=move || at_limit.get() && !app.demo.get()>
                <super::admin::UpgradePaywallCard compact=true />
            </Show>

            <Show when=move || app.accounts.with(|a| a.is_empty())>
                <div class="set-card empty-card"><p>"No accounts yet."</p></div>
            </Show>
            <For each=move || app.accounts.with(|a| a.iter().map(|x| x.id.clone()).collect::<Vec<_>>())
                 key=|id| id.clone() let:acc_id>
                <AccountCard acc_id />
            </For>
        </section>
    }
}

fn patch(app: App, id: String, upd: UpdateAccount) {
    spawn_local(async move {
        if let Err(e) = sync::update_account(app, &id, upd).await {
            app.toast_err(format!("Couldn't save: {e}"));
        }
    });
}

#[component]
fn AccountCard(acc_id: AccountId) -> impl IntoView {
    let app = app();
    let id_sv = StoredValue::new(acc_id.clone());
    let acc_memo = Memo::new(move |_| {
        let id = id_sv.get_value();
        app.accounts.with(|list| {
            let total = list.len();
            list.iter().enumerate().find(|(_, a)| a.id == id).map(|(i, a)| (i, total, a.clone()))
        })
    });
    let init_acc = acc_memo.get_untracked().map(|(_, _, a)| a);
    let open = RwSignal::new(false);
    let name = RwSignal::new(init_acc.as_ref().map(|a| a.display_name.clone()).unwrap_or_default());
    let sig = RwSignal::new(init_acc.as_ref().and_then(|a| a.signature.clone()).unwrap_or_default());
    let sig_saving = RwSignal::new(false);

    // Keep local draft inputs synced when remote updates arrive while untouched.
    Effect::new(move |_| {
        if let Some((_, _, a)) = acc_memo.get() {
            if a.display_name != name.get_untracked() {
                name.set(a.display_name);
            }
            let remote_sig = a.signature.unwrap_or_default();
            if remote_sig != sig.get_untracked() {
                sig.set(remote_sig);
            }
        }
    });

    let move_by = move |delta: i32| {
        let id = id_sv.get_value();
        let mut list = app.accounts.get_untracked();
        let Some(i) = list.iter().position(|x| x.id == id) else { return };
        let j = i as i32 + delta;
        if j < 0 || j as usize >= list.len() {
            return;
        }
        list.swap(i, j as usize);
        for (k, a) in list.iter_mut().enumerate() {
            if a.sort_order != k as i32 {
                a.sort_order = k as i32;
                patch(app, a.id.clone(), UpdateAccount { sort_order: Some(k as i32), ..Default::default() });
            }
        }
        app.accounts.set(list);
    };

    view! {
        {move || {
            let Some((index, count, acc)) = acc_memo.get() else { return ().into_any() };
            let status = match &acc.status {
                AccountStatus::Ok => ("Synced", "ok"),
                AccountStatus::Syncing => ("Syncing", "ok"),
                AccountStatus::AuthError { .. } => ("Needs reconnecting", "bad"),
                AccountStatus::Error { .. } => ("Sync problem", "warn"),
            };
            let status_msg = match &acc.status {
                AccountStatus::AuthError { message } | AccountStatus::Error { message } => Some(message.clone()),
                _ => None,
            };
            let needs_reauth = matches!(acc.status, AccountStatus::AuthError { .. });
            let cur_color = acc.color.clone();
            let cur_notify = acc.notify;
            let email = acc.email.clone();
            let email_rm = email.clone();
            view! {
                <div class="set-card acc-card">
                    <div class="acc-card-head">
                        {dot(acc.color.clone())}
                        <div class="acc-id">
                            <strong>{if acc.display_name.is_empty() { email.clone() } else { acc.display_name.clone() }}</strong>
                            <span class="muted">{email.clone()}" · "{provider_label(acc.provider)}</span>
                        </div>
                        <span class=format!("status {}", status.1)>{status.0}</span>
                        <div class="reorder">
                            <button class="icon-btn sm" aria-label="Move up" disabled=index == 0 on:click=move |_| move_by(-1)>{icon("chevron-up")}</button>
                            <button class="icon-btn sm" aria-label="Move down" disabled={index + 1 >= count} on:click=move |_| move_by(1)>{icon("chevron-down")}</button>
                        </div>
                        <button class="icon-btn sm acc-expand-btn" aria-label="Edit account" aria-expanded=move || open.get().to_string() on:click=move |_| open.update(|o| *o = !*o)>
                            <span class="chev" class:open=move || open.get()>{icon("chevron-down")}</span>
                        </button>
                    </div>
                    {status_msg.map(|m| view! { <p class="acc-msg">{m}</p> })}
                    {needs_reauth.then(|| view! {
                        <button class="btn sm" on:click=move |_| {
                            let id = id_sv.get_value();
                            spawn_local(async move {
                                match sync::reconnect(app, &id).await {
                                    Ok(()) => {}
                                    Err(e) if e == "password" => app.toast("Update the password below to reconnect."),
                                    Err(e) => app.toast_err(e),
                                }
                            });
                        }>{icon("refresh")}"Reconnect"</button>
                    })}
                    <Show when=move || open.get()>
                        <div class="acc-edit">
                            <label class="field"><span>"Sender name"</span>
                                <input type="text" prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev))
                                    on:change=move |_| patch(app, id_sv.get_value(), UpdateAccount { display_name: Some(name.get_untracked()), ..Default::default() }) />
                            </label>
                            <div class="field"><span>"Color"</span>
                                <div class="swatches" role="radiogroup" aria-label="Account color">
                                    {ACCOUNT_COLORS.iter().map(|c| {
                                        let c = c.to_string();
                                        let c2 = c.clone();
                                        let on = cur_color.eq_ignore_ascii_case(&c);
                                        view! { <button type="button" aria-pressed=on.to_string() class="swatch" class:on=on style=format!("--c:{c}") aria-label=c.clone()
                                            on:click=move |_| patch(app, id_sv.get_value(), UpdateAccount { color: Some(c2.clone()), ..Default::default() })></button> }
                                    }).collect_view()}
                                </div>
                            </div>
                            <div class="field"><span>"Notify me about"</span>
                                <div class="seg" role="radiogroup" aria-label="Notifications for this account">
                                    {[(NotifyMode::All, "All mail"), (NotifyMode::People, "People only"), (NotifyMode::Off, "Nothing")].into_iter().map(|(m, l)| {
                                        view! { <button type="button" aria-pressed=(cur_notify == m).to_string() class:on=cur_notify == m
                                            on:click=move |_| patch(app, id_sv.get_value(), UpdateAccount { notify: Some(m), ..Default::default() })>{l}</button> }
                                    }).collect_view()}
                                </div>
                            </div>
                            <div class="field">
                                <div class="field-head">
                                    <span>"Signature"</span>
                                    <a class="link sm" href="#/settings/signatures">"Rich editor & preview →"</a>
                                </div>
                                <textarea rows="3" placeholder="Best,\nAlex" prop:value=move || sig.get()
                                    on:input=move |ev| sig.set(event_target_value(&ev))></textarea>
                                <div class="sig-inline-bar">
                                    <button type="button" class="btn sm" disabled=move || sig_saving.get() on:click=move |_| {
                                        sig_saving.set(true);
                                        let id = id_sv.get_value();
                                        let v = sig.get_untracked().trim().to_string();
                                        spawn_local(async move {
                                            match sync::update_account(app, &id, UpdateAccount { signature: Some(Some(v)), ..Default::default() }).await {
                                                Ok(_) => app.toast_ok("Signature saved & synced"),
                                                Err(e) => app.toast_err(format!("Couldn't save: {e}")),
                                            }
                                            sig_saving.set(false);
                                        });
                                    }>{icon("check")}{move || if sig_saving.get() { "Saving…" } else { "Save signature" }}</button>
                                </div>
                            </div>
                            <div class="acc-actions">
                                <button class="btn danger sm" on:click={
                                    let email_rm = email_rm.clone();
                                    move |_| {
                                        let ok = web_sys::window().and_then(|w| w.confirm_with_message(&format!("Remove {email_rm}? Mail stays on your provider; WireShock forgets this account and its cached mail.")).ok()).unwrap_or(false);
                                        if !ok { return; }
                                        let id = id_sv.get_value();
                                        spawn_local(async move {
                                            match sync::delete_account(app, &id).await {
                                                Ok(()) => app.toast_ok("Account removed"),
                                                Err(e) => app.toast_err(e),
                                            }
                                        });
                                    }
                                }>{icon("trash")}"Remove account"</button>
                            </div>
                        </div>
                    </Show>
                </div>
            }.into_any()
        }}
    }
}

#[component]
fn SignaturesSection() -> impl IntoView {
    let app = app();
    view! {
        <section class="set-section">
            <div class="set-head-row">
                <h2 tabindex="-1">"Signatures"</h2>
                <span class="sig-sync-pill">{icon("check")}"Synced across devices"</span>
            </div>
            <p class="set-intro">"WireShock automatically pulls existing signatures from Gmail, Outlook, and your Sent mail whenever possible. Edit or preview each account's signature below, or sync directly with your provider when available."</p>
            <Show when=move || app.accounts.with(|a| a.is_empty())>
                <div class="set-card empty-card"><p>"Add an account first to configure its signature."</p></div>
            </Show>
            <For each=move || app.accounts.with(|a| a.iter().map(|x| x.id.clone()).collect::<Vec<_>>())
                 key=|id| id.clone() let:acc_id>
                <SignatureEditorCard acc_id />
            </For>
        </section>
    }
}

#[component]
fn SignatureEditorCard(acc_id: AccountId) -> impl IntoView {
    let app = app();
    let id_sv = StoredValue::new(acc_id);
    let acc_memo = Memo::new(move |_| {
        let id = id_sv.get_value();
        app.accounts.with(|list| list.iter().find(|a| a.id == id).cloned())
    });
    let init_sig = acc_memo.get_untracked().and_then(|a| a.signature).unwrap_or_default();
    let draft_val = RwSignal::new(init_sig.clone());
    let saved_val = RwSignal::new(init_sig);
    let html_mode = RwSignal::new(false);
    let saving = RwSignal::new(false);
    let detecting = RwSignal::new(false);
    let provider_syncing = RwSignal::new(false);
    let reauth_notice = RwSignal::new(None::<String>);
    let rich_ref = NodeRef::<html::Div>::new();
    let preview_ref = NodeRef::<html::Div>::new();

    // Live remote sync: update editor if another device or provider sync changes this account's signature while untouched.
    Effect::new(move |_| {
        if let Some(acc) = acc_memo.get() {
            let remote = acc.signature.unwrap_or_default();
            if remote != saved_val.get_untracked() {
                let was_clean = draft_val.get_untracked().trim() == saved_val.get_untracked().trim();
                saved_val.set(remote.clone());
                if was_clean {
                    draft_val.set(remote.clone());
                    if let Some(el) = rich_ref.get_untracked() {
                        el.set_inner_html(&signature_body_html(&remote));
                    }
                }
            }
        }
    });

    // Sync rich editor when switching back from HTML mode or first mounting.
    Effect::new(move |_| {
        let is_html = html_mode.get();
        if !is_html {
            if let Some(el) = rich_ref.get() {
                let current = draft_val.get_untracked();
                el.set_inner_html(&signature_body_html(&current));
            }
        }
    });

    // Live preview updates reactively on every keystroke!
    Effect::new(move |_| {
        let v = draft_val.get();
        if let Some(el) = preview_ref.get() {
            let rendered = signature_body_html(&v);
            if rendered.is_empty() {
                el.set_inner_html("<span class=\"muted\">No signature — outgoing mail won't append one.</span>");
            } else {
                el.set_inner_html(&format!("<div class=\"ws-sig\">{rendered}</div>"));
            }
        }
    });

    let dirty = Memo::new(move |_| draft_val.get().trim() != saved_val.get().trim());

    let fmt = move |cmd: &'static str| {
        move |ev: leptos::ev::MouseEvent| {
            ev.prevent_default();
            if cmd == "createLink" {
                let url = web_sys::window()
                    .and_then(|w| w.prompt_with_message("Link URL (https://…)").ok().flatten())
                    .unwrap_or_default();
                if !url.trim().is_empty() {
                    let u = if url.contains("://") || url.starts_with("mailto:") { url } else { format!("https://{url}") };
                    js::exec_format("createLink", Some(u));
                }
            } else {
                js::exec_format(cmd, None);
            }
            if let Some(el) = rich_ref.get_untracked() {
                draft_val.set(el.inner_html());
            }
        }
    };

    let save = move || {
        saving.set(true);
        reauth_notice.set(None);
        let id = id_sv.get_value();
        let val = draft_val.get_untracked().trim().to_string();
        let should_push = acc_memo
            .get_untracked()
            .is_some_and(|a| a.signature_sync && a.supports_provider_signature_sync());
        spawn_local(async move {
            if should_push {
                match sync::sync_signature(
                    app,
                    &id,
                    SyncSignatureRequest {
                        enabled: None,
                        push_signature: Some(val),
                    },
                )
                .await
                {
                    Ok(resp) => {
                        let s = resp.account.signature.unwrap_or_default();
                        saved_val.set(s.clone());
                        draft_val.set(s.clone());
                        if let Some(el) = rich_ref.get_untracked() {
                            el.set_inner_html(&signature_body_html(&s));
                        }
                        if resp.pushed {
                            app.toast_ok("Signature saved & synced with Gmail");
                        } else if resp.needs_reauth {
                            reauth_notice.set(resp.notice.clone());
                            app.toast("Saved in WireShock — reconnect Google to also update Gmail.");
                        } else if let Some(msg) = resp.notice {
                            app.toast(msg);
                        } else {
                            app.toast_ok("Signature saved & synced");
                        }
                    }
                    Err(e) => app.toast_err(format!("Couldn't save signature: {e}")),
                }
            } else {
                match sync::update_account(app, &id, UpdateAccount { signature: Some(Some(val)), ..Default::default() }).await {
                    Ok(updated) => {
                        let s = updated.signature.unwrap_or_default();
                        saved_val.set(s.clone());
                        draft_val.set(s);
                        app.toast_ok("Signature saved & synced");
                    }
                    Err(e) => app.toast_err(format!("Couldn't save signature: {e}")),
                }
            }
            saving.set(false);
        });
    };

    let toggle_provider_sync = move |enabled: bool| {
        provider_syncing.set(true);
        reauth_notice.set(None);
        let id = id_sv.get_value();
        spawn_local(async move {
            match sync::sync_signature(
                app,
                &id,
                SyncSignatureRequest {
                    enabled: Some(enabled),
                    push_signature: None,
                },
            )
            .await
            {
                Ok(resp) => {
                    let s = resp.account.signature.unwrap_or_default();
                    saved_val.set(s.clone());
                    draft_val.set(s.clone());
                    if let Some(el) = rich_ref.get_untracked() {
                        el.set_inner_html(&signature_body_html(&s));
                    }
                    if !enabled {
                        app.toast("Provider signature sync turned off");
                    } else if resp.pulled {
                        let via = if resp.source.as_deref() == Some("gmail_api") {
                            "Gmail"
                        } else {
                            "Sent mail"
                        };
                        app.toast_ok(format!("Synced signature from {via}"));
                    } else if let Some(msg) = resp.notice {
                        app.toast(msg);
                    } else {
                        app.toast_ok("Provider signature sync turned on");
                    }
                }
                Err(e) => app.toast_err(format!("Couldn't update signature sync: {e}")),
            }
            provider_syncing.set(false);
        });
    };

    let sync_now = move |_| {
        provider_syncing.set(true);
        reauth_notice.set(None);
        let id = id_sv.get_value();
        spawn_local(async move {
            match sync::sync_signature(app, &id, SyncSignatureRequest::default()).await {
                Ok(resp) => {
                    let s = resp.account.signature.unwrap_or_default();
                    saved_val.set(s.clone());
                    draft_val.set(s.clone());
                    if let Some(el) = rich_ref.get_untracked() {
                        el.set_inner_html(&signature_body_html(&s));
                    }
                    if resp.pulled {
                        let via = if resp.source.as_deref() == Some("gmail_api") {
                            "Gmail"
                        } else {
                            "Sent mail"
                        };
                        app.toast_ok(format!("Signature pulled from {via}"));
                    } else if let Some(msg) = resp.notice {
                        app.toast(msg);
                    } else {
                        app.toast("Signature is up to date");
                    }
                }
                Err(e) => app.toast_err(format!("Couldn't sync signature: {e}")),
            }
            provider_syncing.set(false);
        });
    };

    let detect = move |_| {
        detecting.set(true);
        let id = id_sv.get_value();
        spawn_local(async move {
            match sync::detect_signature(&id).await {
                Ok(res) => match res.signature {
                    Some(sig) => {
                        draft_val.set(sig.clone());
                        if let Some(el) = rich_ref.get_untracked() {
                            el.set_inner_html(&signature_body_html(&sig));
                        }
                        let from = if res.source.as_deref() == Some("gmail_api") {
                            "Gmail"
                        } else {
                            "Sent mail"
                        };
                        app.toast_ok(format!(
                            "Signature pulled from {from} — review the preview and click Save."
                        ));
                    }
                    None => app.toast("No signature found in recent Sent messages."),
                },
                Err(e) => app.toast_err(format!("Couldn't pull signature: {e}")),
            }
            detecting.set(false);
        });
    };

    view! {
        {move || {
            let Some(acc) = acc_memo.get() else { return ().into_any() };
            let from_line = if acc.display_name.is_empty() { acc.email.clone() } else { format!("{} <{}>", acc.display_name, acc.email) };
            let can_provider_sync = acc.supports_provider_signature_sync();
            let sig_sync_on = acc.signature_sync;
            let sig_source = acc.signature_source.clone();
            let has_sent = acc.protocol != Protocol::Pop3;
            let provider_name = provider_label(acc.provider);
            let switch_id = format!("sig-sync-{}", acc.id);
            let status_text = move || {
                if dirty.get() {
                    "Unsaved"
                } else if saved_val.get().trim().is_empty() {
                    "None"
                } else if can_provider_sync && sig_sync_on {
                    "Synced with Gmail"
                } else {
                    match sig_source.as_deref() {
                        Some("gmail_api") => "From Gmail",
                        Some("sent_mail") => "From Sent mail",
                        _ => "Synced",
                    }
                }
            };
            view! {
                <div class="set-card sig-card">
                    <div class="sig-card-head">
                        {dot(acc.color.clone())}
                        <div class="acc-id">
                            <strong>{if acc.display_name.is_empty() { acc.email.clone() } else { acc.display_name.clone() }}</strong>
                            <span class="muted">{acc.email.clone()}" · "{provider_name}</span>
                        </div>
                        <span class="status" class:ok=move || !dirty.get() && !saved_val.get().trim().is_empty()
                              class:warn=move || dirty.get()>
                            {status_text}
                        </span>
                    </div>

                    {can_provider_sync.then(|| view! {
                        <div class="sig-provider-row">
                            <div class="set-text">
                                <label class="set-label" for=switch_id.clone()>"Sync with Gmail"</label>
                                <p>"Automatically pull your Gmail signature and push edits back to Gmail."</p>
                            </div>
                            <div class="sig-provider-actions">
                                <button type="button" class="btn ghost sm"
                                    disabled=move || provider_syncing.get() || saving.get()
                                    on:click=sync_now>
                                    {icon("refresh")}{move || if provider_syncing.get() { "Syncing…" } else { "Sync now" }}
                                </button>
                                <input id=switch_id type="checkbox" role="switch" class="switch"
                                    disabled=move || provider_syncing.get()
                                    prop:checked=sig_sync_on
                                    on:change=move |ev| toggle_provider_sync(event_target_checked(&ev)) />
                            </div>
                        </div>
                    })}

                    {move || reauth_notice.get().map(|msg| view! {
                        <div class="callout sig-reauth-callout">
                            {icon("alert")}
                            <div class="sig-reauth-body">
                                <span>{msg}</span>
                                <button type="button" class="btn sm" on:click=move |_| {
                                    let id = id_sv.get_value();
                                    spawn_local(async move {
                                        if let Err(e) = sync::reconnect(app, &id).await {
                                            app.toast_err(e);
                                        }
                                    });
                                }>{icon("refresh")}"Reconnect Google"</button>
                            </div>
                        </div>
                    })}

                    <div class="sig-toolbar">
                        <Show when=move || !html_mode.get()>
                            <div class="fmt" role="toolbar" aria-label="Signature formatting">
                                <button type="button" class="icon-btn sm" title="Bold" aria-label="Bold" on:mousedown=fmt("bold")>{icon("bold")}</button>
                                <button type="button" class="icon-btn sm" title="Italic" aria-label="Italic" on:mousedown=fmt("italic")>{icon("italic")}</button>
                                <button type="button" class="icon-btn sm" title="Underline" aria-label="Underline" on:mousedown=fmt("underline")>{icon("underline")}</button>
                                <button type="button" class="icon-btn sm" title="Insert link" aria-label="Insert link" on:mousedown=fmt("createLink")>{icon("link")}</button>
                                <button type="button" class="icon-btn sm" title="Clear formatting" aria-label="Clear formatting" on:mousedown=fmt("removeFormat")>{icon("eraser")}</button>
                            </div>
                        </Show>
                        <div class="sig-toolbar-right">
                            {(!can_provider_sync && has_sent).then(|| view! {
                                <button type="button" class="btn ghost sm" disabled=move || detecting.get() on:click=detect>
                                    {icon("wand")}{move || if detecting.get() { "Scanning Sent…" } else { "Pull from Sent" }}
                                </button>
                            })}
                            <button type="button" class="btn ghost sm" on:click=move |_| html_mode.update(|m| *m = !*m)>
                                {move || if html_mode.get() { "Visual editor" } else { "HTML / Plain" }}
                            </button>
                        </div>
                    </div>

                    {move || if html_mode.get() {
                        view! {
                            <textarea class="sig-raw" rows="4" placeholder="Alex Rivera\nProduct Designer · Company"
                                prop:value=move || draft_val.get()
                                on:input=move |ev| draft_val.set(event_target_value(&ev))></textarea>
                        }.into_any()
                    } else {
                        view! {
                            <div class="sig-editor" node_ref=rich_ref contenteditable="true" role="textbox"
                                 aria-multiline="true" aria-label="Signature editor"
                                 data-placeholder="Type your signature…"
                                 on:input=move |_| {
                                     if let Some(el) = rich_ref.get_untracked() {
                                         let txt = el.inner_text();
                                         if txt.trim().is_empty() && el.query_selector("img[src]").ok().flatten().is_none() {
                                             draft_val.set(String::new());
                                         } else {
                                             draft_val.set(el.inner_html());
                                         }
                                     }
                                 }></div>
                        }.into_any()
                    }}

                    <div class="sig-preview-wrap">
                        <div class="sig-preview-label">{icon("eye")}"Live preview"</div>
                        <div class="sig-preview-mail">
                            <div class="sig-preview-meta"><span>"From: "</span><strong>{from_line}</strong></div>
                            <p class="sig-preview-sample">"Hi there — sounds great, I'll send the updated files this afternoon."</p>
                            <div class="sig-preview-body" node_ref=preview_ref></div>
                        </div>
                    </div>

                    <div class="sig-card-foot">
                        <button type="button" class="btn ghost sm" disabled=move || draft_val.get().trim().is_empty() on:click=move |_| {
                            draft_val.set(String::new());
                            if let Some(el) = rich_ref.get_untracked() {
                                el.set_inner_html("");
                            }
                        }>"Clear"</button>
                        <button type="button" class="btn primary sm" disabled=move || saving.get() || !dirty.get() on:click=move |_| save()>
                            {icon("check")}{move || if saving.get() { "Saving…" } else if can_provider_sync && sig_sync_on { "Save & sync with Gmail" } else { "Save & sync" }}
                        </button>
                    </div>
                </div>
            }.into_any()
        }}
    }
}

#[component]
fn NotificationActionPicker() -> impl IntoView {
    let Some(owner) = app().user.get_untracked().map(|user| user.id) else {
        return ().into_any();
    };
    let owner = StoredValue::new(owner);
    let pair = RwSignal::new("reply,archive".to_string());
    let busy = RwSignal::new(true);
    let app = app();
    spawn_local(async move {
        if let Ok(value) = js::notification_action_pair(&owner.get_value()).await {
            if let Some(value) = value.as_string() {
                pair.set(value);
            }
        }
        busy.set(false);
    });
    view! {
        <label class="set-row account-notification-row">
            <div class="set-text">
                <span class="set-label">"Notification actions"</span>
                <p>"Choose which two actions appear on mail notifications on this device."</p>
            </div>
            <select prop:value=move || pair.get() disabled=move || busy.get()
                on:change=move |event| {
                    let value = event_target_value(&event);
                    busy.set(true);
                    spawn_local(async move {
                        match js::set_notification_action_pair(&owner.get_value(), &value).await {
                            Ok(_) => pair.set(value),
                            Err(_) => app.toast_err("Couldn’t save notification actions."),
                        }
                        busy.set(false);
                    });
                }>
                <option value="reply,archive">"Reply and Archive"</option>
                <option value="reply,mark_read">"Reply and Mark as read"</option>
                <option value="archive,mark_read">"Archive and Mark as read"</option>
            </select>
        </label>
    }.into_any()
}

#[component]
fn NotificationsSection() -> impl IntoView {
    let app = app();
    let perm = RwSignal::new(if js::push_supported() { js::notif_permission() } else { "unsupported".into() });
    let subscribed = RwSignal::new(false);
    let busy = RwSignal::new(false);
    spawn_local(async move {
        subscribed.set(js::push_endpoint().await.ok().and_then(|v| v.as_string()).is_some());
    });
    let ios_hint = js::is_ios() && !js::is_standalone();
    view! {
        <section class="set-section">
            <h2 tabindex="-1">"Notifications"</h2>
            {if js::is_android_wrapper() {
                view! {
                    <div class="set-card">
                        <div class="set-row">
                            <div class="set-text">
                                <span class="set-label">"Android notifications"</span>
                                <p>"Manage notification delivery or send a test to this device."</p>
                            </div>
                            <button type="button" class="btn sm" on:click=move |_| js::open_android_connection()>"Manage"</button>
                        </div>
                    </div>
                }.into_any()
            } else {
                view! {
            <div class="set-card">
                <div class="set-row">
                    <div class="set-text">
                        <span class="set-label">"Push notifications on this device"</span>
                        <p>{move || match perm.get().as_str() {
                            "granted" => if subscribed.get() || app.demo.get() { "On. New mail reaches you even when WireShock is closed." } else { "Allowed — finish setup to receive push." },
                            "denied" => "Blocked in your browser settings. Allow notifications for this site, then come back.",
                            "unsupported" => "This browser doesn't support web push.",
                            _ => "Off. Turn on to hear about new mail.",
                        }}</p>
                    </div>
                    <button class="btn primary sm" disabled=move || busy.get() || perm.get() == "denied" || perm.get() == "unsupported" on:click=move |_| {
                        busy.set(true);
                        spawn_local(async move {
                            match enable_push(app).await {
                                Ok(true) => { subscribed.set(true); app.toast_ok("Notifications are on"); }
                                Ok(false) => {}
                                Err(e) => app.toast_err(e),
                            }
                            perm.set(js::notif_permission());
                            busy.set(false);
                        });
                    }>{move || if perm.get() == "granted" && (subscribed.get() || app.demo.get()) { "Re-subscribe" } else { "Turn on" }}</button>
                </div>
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Test"</span><p>"Send a test notification to this device."</p></div>
                    <button class="btn sm" disabled=move || perm.get() != "granted" on:click=move |_| {
                        spawn_local(async move {
                            if app.demo.get_untracked() {
                                let _ = js::local_notify("WireShock", "Notifications are working. New mail will show up like this.", "/#/all").await;
                                return;
                            }
                            if let Err(error) = super::onboarding::register_push().await {
                                subscribed.set(false);
                                app.toast_err(error);
                                return;
                            }
                            let Some(endpoint) = js::push_endpoint().await.ok().and_then(|v| v.as_string()) else {
                                subscribed.set(false);
                                app.toast_err("Turn on notifications on this device before testing.");
                                return;
                            };
                            match api::post::<_, OkResponse>("/api/push/test", &serde_json::json!({ "endpoint": endpoint })).await {
                                Ok(_) => {
                                    subscribed.set(true);
                                    app.toast("Test sent. Waiting for this browser to receive it.");
                                }
                                Err(e) => app.toast_err(e.message()),
                            }
                        });
                    }>{icon("bell")}"Send test notification"</button>
                </div>
                {js::push_supported().then(|| view! { <NotificationActionPicker /> })}
            </div>
                }.into_any()
            }}
            {ios_hint.then(|| view! { <div class="callout">{icon("share")}<div>"On iPhone and iPad, add WireShock to your Home Screen (Share → Add to Home Screen) to receive notifications."</div></div> })}
            <h3>"Per account"</h3>
            <div class="set-card">
                <For each=move || app.accounts.get() key=|a| format!("{}{:?}", a.id, a.notify) let:a>
                    {
                        let id = a.id.clone();
                        let current = a.notify;
                        view! {
                            <label class="set-row account-notification-row">
                                <span class="set-label">{dot(a.color.clone())}<span>{a.email.clone()}</span></span>
                                <select prop:value=match current { NotifyMode::All => "all", NotifyMode::People => "people", NotifyMode::Off => "off" }
                                    on:change=move |ev| {
                                        let m = match event_target_value(&ev).as_str() { "all" => NotifyMode::All, "off" => NotifyMode::Off, _ => NotifyMode::People };
                                        patch(app, id.clone(), UpdateAccount { notify: Some(m), ..Default::default() });
                                    }>
                                    <option value="all">"All new mail"</option>
                                    <option value="people">"People only"</option>
                                    <option value="off">"Off"</option>
                                </select>
                            </label>
                        }
                    }
                </For>
            </div>
        </section>
    }
}

#[component]
fn BackupSection() -> impl IntoView {
    let app = app();
    view! {
        <section class="set-section">
            <h2 tabindex="-1">"Backup"</h2>
            <p class="set-intro">"Save your account logins to an encrypted file, so you can restore everything in one step on a new device or after starting fresh. The file is locked with a passphrase only you know. We can't recover it if you forget."</p>
            <div class="set-card">
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Back up accounts"</span><p>"Downloads wireshock-backup-DATE.wireshock, encrypted with AES-256-GCM."</p></div>
                    <button class="btn primary sm" on:click=move |_| app.open_overlay(Overlay::Backup)>{icon("download")}"Back up"</button>
                </div>
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Restore from backup"</span><p>"Adds the accounts from a .wireshock file to this WireShock."</p></div>
                    <button class="btn sm" on:click=move |_| app.open_overlay(Overlay::Restore)>{icon("upload")}"Restore"</button>
                </div>
            </div>
        </section>
    }
}

#[component]
fn SecuritySection() -> impl IntoView {
    let app = app();
    let keys = RwSignal::new(None::<Result<Vec<PasskeyInfo>, String>>);
    let adding = RwSignal::new(false);
    let load = move || {
        keys.set(None);
        spawn_local(async move {
            keys.try_set(Some(api::get::<Vec<PasskeyInfo>>("/api/auth/passkeys").await.map_err(|e| e.message())));
        })
    };
    load();
    let add = move |_| {
        if adding.get_untracked() { return; }
        let Some(u) = app.user.get_untracked() else { return };
        adding.set(true);
        spawn_local(async move {
            let res: Result<(), String> = async {
                let opts: PasskeyOptions = api::post("/api/auth/passkey/register/options", &PasskeySignupRequest { email: u.email.clone(), name: u.name.clone(), invite_code: None })
                    .await
                    .map_err(|e| e.message())?;
                let cred = if app.demo.get_untracked() {
                    serde_json::json!({"demo": true})
                } else {
                    let c = js::passkey_create(&serde_json::to_string(&opts.public_key).unwrap_or_default()).await.map_err(|e| js::err_msg(&e))?;
                    serde_json::from_str(&c.as_string().unwrap_or_default()).unwrap_or_default()
                };
                let _: serde_json::Value = api::post("/api/auth/passkey/register/finish", &PasskeyFinish { challenge_id: opts.challenge_id, credential: cred })
                    .await
                    .map_err(|e| e.message())?;
                Ok(())
            }
            .await;
            if adding.try_set(false).is_some() { return; }
            match res {
                Ok(()) => {
                    app.toast_ok("Passkey added");
                    load();
                }
                Err(e) => app.toast_err(e),
            }
        });
    };
    view! {
        <section class="set-section">
            <h2 tabindex="-1">"Security"</h2>
            <div class="set-card">
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Signed in as"</span><p>{move || app.user.get().map(|u| u.email).unwrap_or_default()}</p></div>
                    <button class="btn sm" on:click=move |_| sign_out(app)>{icon("logout")}"Sign out"</button>
                </div>
            </div>
            <div class="set-head-row">
                <h3>"Passkeys"</h3>
                <button class="btn sm" disabled=move || adding.get() || !js::passkey_supported() on:click=add>{icon("plus")}{move || if adding.get() { "Waiting for your passkey…" } else { "Add a passkey" }}</button>
            </div>
            <div class="set-card">
                {move || match keys.get() {
                    None => view! { <div class="set-row"><p role="status"><super::ai_reply::FlowLoading label="Loading passkeys…" /></p></div> }.into_any(),
                    Some(Err(error)) => view! { <div class="set-row"><p role="alert">{error}</p><button type="button" class="btn sm" on:click=move |_| load()>"Try again"</button></div> }.into_any(),
                    Some(Ok(k)) if k.is_empty() => view! { <div class="set-row"><p class="muted">"No passkeys yet. Add one to sign in with Face ID, Touch ID, Windows Hello or a security key."</p></div> }.into_any(),
                    Some(Ok(k)) => k.into_iter().map(|p| {
                        let id = p.id.clone();
                        view! {
                            <div class="set-row">
                                <div class="set-text"><span class="set-label">{icon("key")}" "{p.name.clone()}</span>
                                    <p>{format!("Added {}", js::fmt_date(p.created_at as f64, true))}{p.last_used_at.map(|t| format!(" · last used {}", short_time(t))).unwrap_or_default()}</p></div>
                                <button class="btn ghost sm" on:click=move |_| {
                                    let id = id.clone();
                                    spawn_local(async move {
                                        match api::delete::<serde_json::Value>(&format!("/api/auth/passkeys/{}", enc(&id))).await {
                                            Ok(_) => load(),
                                            Err(e) => app.toast_err(e.message()),
                                        }
                                    });
                                }>"Remove"</button>
                            </div>
                        }
                    }).collect_view().into_any(),
                }}
            </div>
            <h3>"Danger zone"</h3>
            <div class="set-card">
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Delete WireShock account"</span><p>"Removes your user, all connected accounts and cached mail from our servers. Your mail stays with your providers."</p></div>
                    <button class="btn danger sm" on:click=move |_| {
                        let ok = web_sys::window().and_then(|w| w.prompt_with_message("Type DELETE to permanently delete your WireShock account.").ok().flatten()).unwrap_or_default();
                        if ok != "DELETE" { return; }
                        spawn_local(async move {
                            match api::delete::<OkResponse>("/api/me").await {
                                Ok(_) => { sync::wipe_local(app).await; app.phase.set(Phase::SignedOut); }
                                Err(e) => app.toast_err(e.message()),
                            }
                        });
                    }>"Delete account"</button>
                </div>
            </div>
        </section>
    }
}

pub const SHORTCUTS: [(&str, &str); 21] = [
    ("j / ↓", "Next conversation or category"),
    ("k / ↑", "Previous conversation or category"),
    ("→ / Enter", "Enter category or open conversation"),
    ("← / Esc", "Go back / close conversation"),
    ("e", "Archive"),
    ("#", "Move to Trash"),
    ("!", "Mark as spam"),
    ("r", "Reply"),
    ("a", "Reply all"),
    ("f", "Forward"),
    ("c", "Compose"),
    ("/", "Search"),
    ("u", "Toggle read / unread"),
    ("s", "Snooze"),
    ("p", "Pin / unpin"),
    ("x", "Select conversation"),
    ("v", "Move to folder"),
    ("[", "Collapse / expand sidebar"),
    ("z", "Fullscreen reader"),
    ("Ctrl/⌘ K", "Command palette"),
    ("?", "Show shortcuts"),
];

#[component]
fn ShortcutsSection() -> impl IntoView {
    view! {
        <section class="set-section">
            <h2 tabindex="-1">"Keyboard shortcuts"</h2>
            <div class="set-card">
                <dl class="kbd-list">
                    {SHORTCUTS.iter().map(|(k, d)| view! { <div><dt><kbd>{*k}</kbd></dt><dd>{*d}</dd></div> }).collect_view()}
                </dl>
            </div>
        </section>
    }
}
