//! Settings: preferences, accounts, notifications, backup/restore, security.
use super::onboarding::enable_push;
use super::{dot, icon};
use crate::api::{self, enc};
use crate::js;
use crate::router::Route;
use crate::state::*;
use crate::sync;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wireshock_types::*;

const SECTIONS: [(&str, &str, &str); 8] = [
    ("general", "General", "settings"),
    ("accounts", "Accounts", "users"),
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
    view! {
        <main class="pane settings" id="main" class:has-section=move || !section.get().is_empty()>
            <nav class="settings-nav" aria-label="Settings sections">
                <div class="settings-nav-head">
                    <button class="icon-btn only-mobile-tablet" aria-label="Open navigation" on:click=move |_| app.drawer.set(true)>{icon("menu")}</button>
                    <h1>"Settings"</h1>
                </div>
                {move || SECTIONS.iter().filter(|(id, _, _)| *id != "admin" || app.user.with(|u| u.as_ref().is_some_and(|u| u.is_admin))).map(|(id, label, ic)| {
                    let id = id.to_string();
                    let id2 = id.clone();
                    view! {
                        <a class="nav-item" href=format!("#/settings/{id}") class:active=move || active.get() == id2 || (active.get().is_empty() && id2 == "general")>
                            {icon(ic)}<span class="nav-label">{*label}</span>{icon("chevron-right")}
                        </a>
                    }
                }).collect_view()}
                <button class="nav-item danger-text" on:click=move |_| sign_out(app)>{icon("logout")}<span class="nav-label">"Sign out"</span></button>
            </nav>
            <div class="settings-body">
                <a class="btn ghost only-mobile settings-back" href="#/settings">{icon("chevron-left")}"Settings"</a>
                {move || match active.get().as_str() {
                    "accounts" => view! { <AccountsSection /> }.into_any(),
                    "notifications" => view! { <NotificationsSection /> }.into_any(),
                    "backup" => view! { <BackupSection /> }.into_any(),
                    "security" => view! { <SecuritySection /> }.into_any(),
                    "shortcuts" => view! { <ShortcutsSection /> }.into_any(),
                    "plan" => view! { <super::admin::PlanSection /> }.into_any(),
                    "admin" => view! { <super::admin::AdminSection /> }.into_any(),
                    _ => view! { <GeneralSection /> }.into_any(),
                }}
            </div>
        </main>
    }
}

fn sign_out(app: App) {
    spawn_local(async move {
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
            <input id=id type="checkbox" role="switch" class="switch" prop:checked=move || value.get()
                on:change=move |ev| on_change.run(event_target_checked(&ev)) />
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
fn GeneralSection() -> impl IntoView {
    let app = app();
    let s = app.settings;
    let theme_btn = move |t: Theme, label: &'static str| {
        view! {
            <button type="button" role="radio" aria-checked=move || (s.get().theme == t).to_string() class:on=move || s.get().theme == t
                on:click=move |_| sync::save_settings(app, |x| x.theme = t)>{label}</button>
        }
    };
    let density_btn = move |d: Density, label: &'static str| {
        view! {
            <button type="button" role="radio" aria-checked=move || (s.get().density == d).to_string() class:on=move || s.get().density == d
                on:click=move |_| sync::save_settings(app, |x| x.density = d)>{label}</button>
        }
    };
    let swipe_select = move |left: bool| {
        let current = move || swipe_key(if left { s.get().swipe_left } else { s.get().swipe_right });
        view! {
            <select prop:value=current on:change=move |ev| {
                let v = event_target_value(&ev);
                let a = swipe_options().into_iter().find(|(a, _)| swipe_key(*a) == v).map(|x| x.0).unwrap_or(SwipeAction::None);
                sync::save_settings(app, |x| if left { x.swipe_left = a } else { x.swipe_right = a });
            }>
                {swipe_options().into_iter().map(|(a, l)| view! { <option value=swipe_key(a)>{l}</option> }).collect_view()}
            </select>
        }
    };
    view! {
        <section class="set-section">
            <h2>"General"</h2>
            <div class="set-card">
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Appearance"</span><p>"Follow your device, or pick a side."</p></div>
                    <div class="seg" role="radiogroup" aria-label="Theme">
                        {theme_btn(Theme::System, "Auto")}{theme_btn(Theme::Light, "Light")}{theme_btn(Theme::Dark, "Dark")}
                    </div>
                </div>
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Density"</span><p>"Compact fits more conversations on screen."</p></div>
                    <div class="seg" role="radiogroup" aria-label="Density">
                        {density_btn(Density::Comfortable, "Comfortable")}{density_btn(Density::Compact, "Compact")}
                    </div>
                </div>
                <Toggle label="Smart Inbox" hint="Group your inboxes into People, Notifications and Newsletters, with pinned mail on top."
                    value=Signal::derive(move || s.get().smart_inbox) on_change=Callback::new(move |v| sync::save_settings(app, |x| x.smart_inbox = v)) />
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
            <h3>"Swipe actions"</h3>
            <div class="set-card">
                <div class="set-row"><div class="set-text"><span class="set-label">"Swipe left"</span><p>"On touch screens, swipe a conversation to the left."</p></div>{swipe_select(true)}</div>
                <div class="set-row"><div class="set-text"><span class="set-label">"Swipe right"</span><p>"Swipe a conversation to the right."</p></div>{swipe_select(false)}</div>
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
    view! {
        <section class="set-section">
            <div class="set-head-row">
                <h2>"Accounts"</h2>
                <a class="btn primary sm" href="#/add-account">{icon("plus")}"Add account"</a>
            </div>

            <Show when=move || app.accounts.with(|a| a.is_empty())>
                <div class="set-card empty-card"><p>"No accounts yet."</p></div>
            </Show>
            <For each={move || { let a = app.accounts.get(); let n = a.len(); a.into_iter().enumerate().map(move |(i, x)| (i, n, x)).collect::<Vec<_>>() }}
                 key=|(i, n, a)| format!("{i}{n}{}{}{}{:?}{:?}", a.id, a.color, a.display_name, a.notify, a.signature) let:entry>
                {
                    let (i, n, a) = entry;
                    view! { <AccountCard acc=a index=i count=n /> }
                }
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
fn AccountCard(acc: Account, index: usize, count: usize) -> impl IntoView {
    let app = app();
    let open = RwSignal::new(false);
    let name = RwSignal::new(acc.display_name.clone());
    let sig = RwSignal::new(acc.signature.clone().unwrap_or_default());
    let id = acc.id.clone();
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
    let notify = acc.notify;
    let move_by = {
        let id = id.clone();
        move |delta: i32| {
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
        }
    };
    let move_up = move_by.clone();
    let move_down = move_by;
    let id_color = id.clone();
    let id_name = id.clone();
    let id_sig = id.clone();
    let id_notify = id.clone();
    let id_remove = id.clone();
    let id_reauth = id.clone();
    let email = StoredValue::new(acc.email.clone());
    let id_remove = StoredValue::new(id_remove);
    let needs_reauth = matches!(acc.status, AccountStatus::AuthError { .. });
    view! {
        <div class="set-card acc-card">
            <div class="acc-card-head">
                {dot(acc.color.clone())}
                <div class="acc-id">
                    <strong>{if acc.display_name.is_empty() { acc.email.clone() } else { acc.display_name.clone() }}</strong>
                    <span class="muted">{acc.email.clone()}" · "{provider_label(acc.provider)}
                    </span>
                </div>
                <span class=format!("status {}", status.1)>{status.0}</span>
                <div class="reorder">
                    <button class="icon-btn sm" aria-label="Move up" disabled=index == 0 on:click=move |_| move_up(-1)>{icon("chevron-up")}</button>
                    <button class="icon-btn sm" aria-label="Move down" disabled={index + 1 >= count} on:click=move |_| move_down(1)>{icon("chevron-down")}</button>
                </div>
                <button class="icon-btn sm" aria-label="Edit account" aria-expanded=move || open.get().to_string() on:click=move |_| open.update(|o| *o = !*o)>
                    <span class="chev" class:open=move || open.get()>{icon("chevron-down")}</span>
                </button>
            </div>
            {status_msg.map(|m| view! { <p class="acc-msg">{m}</p> })}
            {needs_reauth.then(|| view! {
                <button class="btn sm" on:click=move |_| {
                    let id = id_reauth.clone();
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
                            on:change={ let id = id_name.clone(); move |_| patch(app, id.clone(), UpdateAccount { display_name: Some(name.get_untracked()), ..Default::default() }) } /></label>
                    <div class="field"><span>"Color"</span>
                        <div class="swatches" role="radiogroup" aria-label="Account color">
                            {ACCOUNT_COLORS.iter().map(|c| {
                                let c = c.to_string();
                                let c2 = c.clone();
                                let id = id_color.clone();
                                let on = acc.color.eq_ignore_ascii_case(&c);
                                view! { <button type="button" role="radio" aria-checked=on.to_string() class="swatch" class:on=on style=format!("--c:{c}") aria-label=c.clone()
                                    on:click=move |_| patch(app, id.clone(), UpdateAccount { color: Some(c2.clone()), ..Default::default() })></button> }
                            }).collect_view()}
                        </div>
                    </div>
                    <div class="field"><span>"Notify me about"</span>
                        <div class="seg" role="radiogroup" aria-label="Notifications for this account">
                            {[(NotifyMode::All, "All mail"), (NotifyMode::People, "People only"), (NotifyMode::Off, "Nothing")].into_iter().map(|(m, l)| {
                                let id = id_notify.clone();
                                view! { <button type="button" role="radio" aria-checked=(notify == m).to_string() class:on=notify == m
                                    on:click=move |_| patch(app, id.clone(), UpdateAccount { notify: Some(m), ..Default::default() })>{l}</button> }
                            }).collect_view()}
                        </div>
                    </div>
                    <label class="field"><span>"Signature"</span>
                        <textarea rows="3" placeholder="Best,\nAlex" prop:value=move || sig.get() on:input=move |ev| sig.set(event_target_value(&ev))
                            on:change={ let id = id_sig.clone(); move |_| { let v = sig.get_untracked(); patch(app, id.clone(), UpdateAccount { signature: Some(Some(v.trim().to_string())), ..Default::default() }) } }></textarea></label>
                    <div class="acc-actions">
                        <button class="btn danger sm" on:click=move |_| {
                            let email = email.get_value();
                            let ok = web_sys::window().and_then(|w| w.confirm_with_message(&format!("Remove {email}? Mail stays on your provider; WireShock forgets this account and its cached mail.")).ok()).unwrap_or(false);
                            if !ok { return; }
                            let id = id_remove.get_value();
                            spawn_local(async move {
                                match sync::delete_account(app, &id).await {
                                    Ok(()) => app.toast_ok("Account removed"),
                                    Err(e) => app.toast_err(e),
                                }
                            });
                        }>{icon("trash")}"Remove account"</button>
                    </div>
                </div>
            </Show>
        </div>
    }
}

#[component]
fn NotificationsSection() -> impl IntoView {
    let app = app();
    let perm = RwSignal::new(js::notif_permission());
    let subscribed = RwSignal::new(false);
    let busy = RwSignal::new(false);
    spawn_local(async move {
        subscribed.set(js::push_is_subscribed().await.ok().and_then(|v| v.as_bool()).unwrap_or(false));
    });
    let ios_hint = js::is_ios() && !js::is_standalone();
    view! {
        <section class="set-section">
            <h2>"Notifications"</h2>
            <div class="set-card">
                <div class="set-row">
                    <div class="set-text">
                        <span class="set-label">"Push notifications on this device"</span>
                        <p>{move || match perm.get().as_str() {
                            "granted" => if subscribed.get() || app.demo.get() { "On. New mail reaches you even when WireShock is closed." } else { "Allowed — finish setup to receive push." },
                            "denied" => "Blocked in your browser settings. Allow notifications for this site, then come back.",
                            "unsupported" => "This browser doesn't support web push.",
                            _ => "Off. Turn on to hear about new mail from people.",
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
                                let _ = js::local_notify("WireShock", "Notifications are working. Mail from people will show up like this.", "/#/all").await;
                                return;
                            }
                            match api::post::<_, OkResponse>("/api/push/test", &serde_json::json!({})).await {
                                Ok(_) => app.toast("Test sent — it should arrive in a few seconds."),
                                Err(e) => app.toast_err(e.message()),
                            }
                        });
                    }>{icon("bell")}"Send test notification"</button>
                </div>
            </div>
            {ios_hint.then(|| view! { <div class="callout">{icon("share")}<div>"On iPhone and iPad, add WireShock to your Home Screen (Share → Add to Home Screen) to receive notifications."</div></div> })}
            <h3>"Per account"</h3>
            <div class="set-card">
                <For each=move || app.accounts.get() key=|a| format!("{}{:?}", a.id, a.notify) let:a>
                    {
                        let id = a.id.clone();
                        let current = a.notify;
                        view! {
                            <div class="set-row">
                                <div class="set-text"><span class="set-label">{dot(a.color.clone())}" "{a.email.clone()}</span></div>
                                <select prop:value=match current { NotifyMode::All => "all", NotifyMode::People => "people", NotifyMode::Off => "off" }
                                    on:change=move |ev| {
                                        let m = match event_target_value(&ev).as_str() { "all" => NotifyMode::All, "off" => NotifyMode::Off, _ => NotifyMode::People };
                                        patch(app, id.clone(), UpdateAccount { notify: Some(m), ..Default::default() });
                                    }>
                                    <option value="all">"All new mail"</option>
                                    <option value="people">"People only"</option>
                                    <option value="off">"Off"</option>
                                </select>
                            </div>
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
            <h2>"Backup"</h2>
            <p class="set-intro">"Save your account logins to an encrypted file, so you can restore everything in one step on a new device or after starting fresh. The file is locked with a passphrase only you know. We can't recover it if you forget."</p>
            <div class="set-card">
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Back up accounts"</span><p>"Downloads wireshock-backup-DATE.wireshock, encrypted with AES-256-GCM."</p></div>
                    <button class="btn primary sm" on:click=move |_| app.overlay.set(Overlay::Backup)>{icon("download")}"Back up"</button>
                </div>
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Restore from backup"</span><p>"Adds the accounts from a .wireshock file to this WireShock."</p></div>
                    <button class="btn sm" on:click=move |_| app.overlay.set(Overlay::Restore)>{icon("upload")}"Restore"</button>
                </div>
            </div>
        </section>
    }
}

#[component]
fn SecuritySection() -> impl IntoView {
    let app = app();
    let keys = RwSignal::new(None::<Vec<PasskeyInfo>>);
    let load = move || {
        spawn_local(async move {
            keys.set(api::get::<Vec<PasskeyInfo>>("/api/auth/passkeys").await.ok());
        })
    };
    load();
    let add = move |_| {
        spawn_local(async move {
            let Some(u) = app.user.get_untracked() else { return };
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
            <h2>"Security"</h2>
            <div class="set-card">
                <div class="set-row">
                    <div class="set-text"><span class="set-label">"Signed in as"</span><p>{move || app.user.get().map(|u| u.email).unwrap_or_default()}</p></div>
                    <button class="btn sm" on:click=move |_| sign_out(app)>{icon("logout")}"Sign out"</button>
                </div>
            </div>
            <div class="set-head-row">
                <h3>"Passkeys"</h3>
                <button class="btn sm" disabled=!js::passkey_supported() on:click=add>{icon("plus")}"Add a passkey"</button>
            </div>
            <div class="set-card">
                {move || match keys.get() {
                    None => view! { <div class="set-row"><p class="muted">"Loading…"</p></div> }.into_any(),
                    Some(k) if k.is_empty() => view! { <div class="set-row"><p class="muted">"No passkeys yet. Add one to sign in with Face ID, Touch ID, Windows Hello or a security key."</p></div> }.into_any(),
                    Some(k) => k.into_iter().map(|p| {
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

pub const SHORTCUTS: [(&str, &str); 16] = [
    ("j / ↓", "Next conversation"),
    ("k / ↑", "Previous conversation"),
    ("Enter", "Open conversation"),
    ("Esc", "Close / back to list"),
    ("e", "Archive"),
    ("#", "Move to Trash"),
    ("r", "Reply"),
    ("a", "Reply all"),
    ("f", "Forward"),
    ("c", "Compose"),
    ("/", "Search"),
    ("u", "Toggle read / unread"),
    ("s", "Pin / unpin"),
    ("v", "Move to folder"),
    ("Ctrl/⌘ K", "Command palette"),
    ("?", "Show shortcuts"),
];

#[component]
fn ShortcutsSection() -> impl IntoView {
    view! {
        <section class="set-section">
            <h2>"Keyboard shortcuts"</h2>
            <div class="set-card">
                <dl class="kbd-list">
                    {SHORTCUTS.iter().map(|(k, d)| view! { <div><dt><kbd>{*k}</kbd></dt><dd>{*d}</dd></div> }).collect_view()}
                </dl>
            </div>
        </section>
    }
}
