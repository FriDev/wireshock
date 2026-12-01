//! Settings → Plan & usage (every user) and Administration (admins only):
//! users list and signup invites.
use super::icon;
use crate::api::{self, enc};
use crate::js;
use crate::state::*;
use crate::sync;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wireshock_types::*;

fn fmt_bytes(b: u64) -> String {
    let b = b as f64;
    if b >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} GB", b / 1024.0 / 1024.0 / 1024.0)
    } else if b >= 1024.0 * 1024.0 {
        format!("{:.0} MB", b / 1024.0 / 1024.0)
    } else if b >= 1024.0 {
        format!("{:.0} KB", b / 1024.0)
    } else {
        format!("{b} B")
    }
}

fn fmt_interval(secs: u32) -> String {
    match secs {
        0 => "Continuously".into(),
        s if s < 120 => format!("Every {s} seconds"),
        s if s < 7200 => format!("Every {} minutes", s / 60),
        s => format!("Every {} hours", s / 3600),
    }
}

fn plan_label(p: Plan) -> &'static str {
    match p {
        Plan::Free => "Free",
        Plan::Pro => "Pro",
    }
}

/// Plan limits use 0 (or, on self-hosted servers, very large values) for
/// "no limit".
fn limit<T: Copy + PartialEq + Default + Into<u64>>(v: T, unlimited_from: u64) -> Option<T> {
    let n: u64 = v.into();
    (n != 0 && n < unlimited_from).then_some(v)
}
const NO_LIMIT_ACCOUNTS: u64 = 1000;
const NO_LIMIT_BYTES: u64 = 1 << 40;
const NO_LIMIT_SECS: u64 = u32::MAX as u64;

#[component]
fn Meter(label: &'static str, used: String, limit: Option<String>, frac: Option<f64>) -> impl IntoView {
    let pct = frac.map(|f| (f * 100.0).clamp(0.0, 100.0));
    let level = match pct {
        Some(p) if p >= 100.0 => "full",
        Some(p) if p >= 80.0 => "high",
        _ => "",
    };
    view! {
        <div class="set-row meter-row">
            <div class="set-text">
                <span class="set-label">{label}</span>
                <p>{match &limit { Some(l) => format!("{used} of {l}"), None => format!("{used} · no limit") }}</p>
            </div>
            {pct.map(|p| view! {
                <div class=format!("meter {level}") role="meter" aria-label=label aria-valuemin="0" aria-valuemax="100" aria-valuenow=format!("{p:.0}")>
                    <span style=format!("width:{p:.1}%")></span>
                </div>
            })}
        </div>
    }
}

#[derive(Clone, serde::Deserialize)]
struct BillingStatus {
    manageable: bool,
    accounts: u32,
}

#[component]
fn HostedBilling() -> impl IntoView {
    let status = RwSignal::new(None::<Result<BillingStatus, api::ApiErr>>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let app = app();
    let load = move || spawn_local(async move {
        status.set(Some(api::get("/api/billing").await));
        sync::refresh_usage(app).await;
    });
    load();

    let open = move |_| {
        let Some(Ok(billing)) = status.get_untracked() else { return };
        if busy.get_untracked() { return; }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            #[derive(serde::Deserialize)]
            struct BillingLink { url: String }
            let path = if billing.manageable { "/api/billing/portal" } else { "/api/billing/checkout" };
            match api::post::<_, BillingLink>(path, &serde_json::json!({})).await {
                Ok(link) if web_sys::window().is_some_and(|w| w.location().set_href(&link.url).is_ok()) => return,
                Ok(_) => error.set(Some("Could not open Stripe. Please try again.".into())),
                Err(err) => error.set(Some(err.message())),
            }
            busy.set(false);
        });
    };

    let hosted = web_sys::window()
        .and_then(|w| w.location().hostname().ok())
        .is_some_and(|host| host == "app.wireshock.com");
    view! {
        {move || match status.get() {
            Some(Ok(billing)) => view! {
                <div class="set-card">
                    <div class="set-row">
                        <div class="set-text">
                            <h3 class="set-label">"WireShock Pro"</h3>
                            <p>"$5/month for five mail accounts. Each additional account is $1/month."</p>
                            { (billing.accounts > 0).then(|| view! {
                                <p>{format!("Your subscription includes {} mail accounts.", billing.accounts)}</p>
                            }) }
                        </div>
                        <button type="button" class="btn primary" disabled=move || busy.get() on:click=open>
                            {move || if busy.get() { "Opening Stripe…" } else if billing.manageable { "Manage subscription" } else { "Upgrade to Pro" }}
                        </button>
                    </div>
                    <div class="set-row">
                        <div class="set-text">
                            <p>"Your subscription helps pay for hosting and ongoing WireShock development."</p>
                            <p><a href="https://wireshock.com/self-hosting">"Self-host WireShock for free"</a>" on hardware you own."</p>
                        </div>
                    </div>
                    {move || error.get().map(|message| view! {
                        <div class="set-row" role="alert"><p>{message}</p></div>
                    })}
                </div>
            }.into_any(),
            Some(Err(err)) if hosted => view! {
                <div class="set-row"><p role="status">{err.message()}</p>
                <button type="button" class="btn" on:click=move |_| load()>"Retry billing"</button></div>
            }.into_any(),
            _ => ().into_any(),
        }}
    }
}

#[component]
pub fn PlanSection() -> impl IntoView {
    let app = app();
    let loaded = RwSignal::new(false);
    spawn_local(async move {
        sync::refresh_usage(app).await;
        loaded.set(true);
    });
    view! {
        <section class="set-section">
            <h2 tabindex="-1">"Plan & usage"</h2>
            {move || match app.usage.get() {
                None if !loaded.get() => view! { <div class="set-card"><div class="set-row"><p role="status"><super::ai_reply::FlowLoading label="Loading usage…" /></p></div></div> }.into_any(),
                None => view! { <div class="set-card"><div class="set-row"><p class="muted">"This server doesn't report plan usage."</p></div></div> }.into_any(),
                Some(u) => {
                    let l = u.limits;
                    view! {
                        <div class="set-card">
                            <div class="set-row">
                                <div class="set-text"><span class="set-label">"Your plan"</span><p>"Included with your WireShock account."</p></div>
                                <span class="plan-badge">{plan_label(u.plan)}</span>
                            </div>
                            <Meter label="Accounts" used=u.accounts.to_string() limit=limit(l.max_accounts, NO_LIMIT_ACCOUNTS).map(|m| m.to_string())
                                frac=limit(l.max_accounts, NO_LIMIT_ACCOUNTS).map(|m| u.accounts as f64 / m as f64) />
                            <Meter label="Mail cache" used=fmt_bytes(u.cache_bytes) limit=limit(l.cache_bytes, NO_LIMIT_BYTES).map(fmt_bytes)
                                frac=limit(l.cache_bytes, NO_LIMIT_BYTES).map(|m| u.cache_bytes as f64 / m as f64) />
                            {limit(l.background_sync_secs, NO_LIMIT_SECS).map(|s| view! {
                                <div class="set-row"><div class="set-text"><span class="set-label">"Background sync"</span><p>"How often mail is checked while WireShock is closed."</p></div><span class="set-value">{fmt_interval(s)}</span></div>
                            })}
                            {limit(l.max_send_bytes, NO_LIMIT_BYTES).map(|b| view! {
                                <div class="set-row"><div class="set-text"><span class="set-label">"Largest message you can send"</span><p>"Including attachments."</p></div><span class="set-value">{fmt_bytes(b)}</span></div>
                            })}
                        </div>
                        {(u.accounts > l.max_accounts).then(|| view! {
                            <p class="callout">"Your existing mail accounts stay connected. To add another, increase your account limit or remove enough accounts to make room."</p>
                        })}
                    }.into_any()
                }
            }}
            <HostedBilling />
        </section>
    }
}

#[component]
pub fn AdminSection() -> impl IntoView {
    let app = app();
    let users = RwSignal::new(None::<Result<Vec<AdminUser>, String>>);
    let invites = RwSignal::new(None::<Result<Vec<Invite>, String>>);
    let fresh = RwSignal::new(None::<String>);
    let load = move || {
        users.set(None);
        invites.set(None);
        spawn_local(async move {
            users.try_set(Some(api::get::<Vec<AdminUser>>("/api/admin/users").await.map_err(|e| e.message())));
        });
        spawn_local(async move {
            invites.try_set(Some(api::get::<Vec<Invite>>("/api/admin/invites").await.map_err(|e| e.message())));
        });
    };
    load();

    let note = RwSignal::new(String::new());
    let email = RwSignal::new(String::new());
    let days = RwSignal::new("7".to_string());
    let busy = RwSignal::new(false);
    let create = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() { return; }
        let n = note.get_untracked().trim().to_string();
        let e = email.get_untracked().trim().to_string();
        if !e.is_empty() && !e.contains('@') {
            app.toast_err("Enter a full email address, or leave it empty.");
            return;
        }
        busy.set(true);
        let body = NewInvite { note: Some(n).filter(|x| !x.is_empty()), email: Some(e).filter(|x| !x.is_empty()), expires_in_days: days.get_untracked().parse().ok() };
        spawn_local(async move {
            match api::post::<_, Invite>("/api/admin/invites", &body).await {
                Ok(inv) => {
                    fresh.set(Some(inv.code.clone()));
                    note.set(String::new());
                    email.set(String::new());
                    let message = match js::copy_text(&inv.url).await {
                        Ok(_) => "Invite created. Link copied.",
                        Err(_) => "Invite created. Use Copy link to share it.",
                    };
                    app.toast_ok(message);
                    invites.update(|l| {
                        if let Some(Ok(l)) = l {
                            if !l.iter().any(|item| item.code == inv.code) {
                                l.insert(0, inv);
                            }
                        } else {
                            *l = Some(Ok(vec![inv]));
                        }
                    });
                }
                Err(e) => app.toast_err(format!("Couldn't create the invite: {}", e.message())),
            }
            busy.set(false);
        });
    };

    let policy = move || match app.server_info.with(|i| i.as_ref().map(|i| i.signups.clone())).as_deref() {
        Some("open") => "Open: anyone who can reach this server can create an account.",
        Some("closed") => "Closed: no new accounts can be created.",
        _ => "Invite only: new people need an invite from an administrator.",
    };

    view! {
        <section class="set-section">
            <h2 tabindex="-1">"Administration"</h2>
            <p class="set-intro">{policy}" The policy is set by the server's configuration ("<code>"signups"</code>")."</p>

            <h3>"Invite someone"</h3>
            <div class="set-card">
                <form class="invite-form" on:submit=create novalidate>
                    <label class="field"><span>"Note "<em class="muted">"(optional)"</em></span>
                        <input type="text" placeholder="For Sam" prop:value=move || note.get() on:input=move |ev| note.set(event_target_value(&ev)) /></label>
                    <label class="field"><span>"Only for email "<em class="muted">"(optional)"</em></span>
                        <input type="email" inputmode="email" placeholder="sam@example.com" prop:value=move || email.get() on:input=move |ev| email.set(event_target_value(&ev)) /></label>
                    <label class="field"><span>"Expires"</span>
                        <select prop:value=move || days.get() on:change=move |ev| days.set(event_target_value(&ev))>
                            <option value="1">"In 1 day"</option>
                            <option value="7">"In 7 days"</option>
                            <option value="30">"In 30 days"</option>
                            <option value="0">"Never"</option>
                        </select></label>
                    <button class="btn primary" type="submit" disabled=move || busy.get()>{icon("user-plus")}{move || if busy.get() { "Creating invite…" } else { "Create invite link" }}</button>
                </form>
            </div>

            <h3>"Invites"</h3>
            <div class="set-card">
                {move || match invites.get() {
                    None => view! { <div class="set-row"><p role="status"><super::ai_reply::FlowLoading label="Loading invites…" /></p></div> }.into_any(),
                    Some(Err(e)) => view! { <div class="set-row"><p role="alert">{e}</p><button type="button" class="btn sm" on:click=move |_| load()>"Try again"</button></div> }.into_any(),
                    Some(Ok(list)) if list.is_empty() => view! { <div class="set-row"><p class="muted">"No invites yet. Create one above and send the link to the person you're inviting."</p></div> }.into_any(),
                    Some(Ok(list)) => list.into_iter().map(|inv| view! { <InviteRow inv fresh invites /> }).collect_view().into_any(),
                }}
            </div>

            <h3>"Users"</h3>
            <div class="set-card">
                {move || match users.get() {
                    None => view! { <div class="set-row"><p role="status"><super::ai_reply::FlowLoading label="Loading users…" /></p></div> }.into_any(),
                    Some(Err(e)) => view! { <div class="set-row"><p role="alert">{e}</p><button type="button" class="btn sm" on:click=move |_| load()>"Try again"</button></div> }.into_any(),
                    Some(Ok(list)) if list.is_empty() => view! { <div class="set-row"><p class="muted">"No users found."</p></div> }.into_any(),
                    Some(Ok(list)) => list.into_iter().map(|u| {
                        let meta = format!(
                            "Joined {}{} · {} passkey{}",
                            js::fmt_date(u.created_at as f64, true),
                            u.last_seen_at.map(|t| format!(" · active {}", short_time(t))).unwrap_or_default(),
                            u.passkeys,
                            if u.passkeys == 1 { "" } else { "s" }
                        );
                        let addr = Address { name: u.name.clone(), email: u.email.clone() };
                        view! {
                            <div class="set-row user-row">
                                <super::Avatar addr size=32 />
                                <div class="set-text">
                                    <span class="set-label">{u.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| u.email.clone())}
                                        {u.is_admin.then(|| view! { <span class="role-chip">"Admin"</span> })}</span>
                                    <p>{u.email.clone()}" · "{meta}</p>
                                </div>
                                <PlanSelect id=u.id.clone() plan=u.plan users />
                            </div>
                        }
                    }).collect_view().into_any(),
                }}
            </div>
        </section>
    }
}

#[component]
fn InviteRow(inv: Invite, fresh: RwSignal<Option<String>>, invites: RwSignal<Option<Result<Vec<Invite>, String>>>) -> impl IntoView {
    let app = app();
    let now = js::now() as i64;
    let expired = inv.expires_at.is_some_and(|t| t < now);
    let status = if let Some(t) = inv.used_at {
        format!("Used {}{}", short_time(t), inv.used_by.as_ref().map(|u| format!(" by {u}")).unwrap_or_default())
    } else if expired {
        "Expired".to_string()
    } else {
        match inv.expires_at {
            Some(t) => format!("Active · expires {}", js::fmt_date(t as f64, false)),
            None => "Active · never expires".to_string(),
        }
    };
    let active = inv.used_at.is_none() && !expired;
    let code = inv.code.clone();
    let is_fresh = move || fresh.get().as_deref() == Some(code.as_str());
    let url = inv.url.clone();
    let code_rm = inv.code.clone();
    let copied = RwSignal::new(false);
    let label = [inv.note.clone(), inv.email.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
    view! {
        <div class="set-row invite-row" class:fresh=is_fresh class:inactive=!active>
            <div class="set-text">
                <span class="set-label"><code class="invite-code">{inv.code.clone()}</code>{(!label.is_empty()).then(|| view! { <span class="muted">" "{label.clone()}</span> })}</span>
                <p>{status}</p>
            </div>
            {active.then(|| {
                let url = url.clone();
                view! {
                    <button class="btn sm" on:click=move |_| {
                        let u = url.clone();
                        spawn_local(async move {
                            match js::copy_text(&u).await {
                                Ok(_) => {
                                    copied.try_set(true);
                                    set_timeout(move || { copied.try_set(false); }, std::time::Duration::from_millis(1600));
                                }
                                Err(_) => app.toast_err("Could not copy the invite link."),
                            }
                        });
                    }>{move || if copied.get() { view! { {icon("check")}"Copied" }.into_any() } else { view! { {icon("link")}"Copy link" }.into_any() }}</button>
                }
            })}
            {inv.used_at.is_none().then(|| {
                let code = code_rm.clone();
                view! {
                    <button class="btn ghost sm" on:click=move |_| {
                        let code = code.clone();
                        spawn_local(async move {
                            match api::delete::<serde_json::Value>(&format!("/api/admin/invites/{}", enc(&code))).await {
                                Ok(_) => {
                                    invites.update(|l| if let Some(Ok(l)) = l { l.retain(|i| i.code != code) });
                                    app.toast("Invite revoked");
                                }
                                Err(e) => app.toast_err(e.message()),
                            }
                        });
                    }>{if active { "Revoke" } else { "Remove" }}</button>
                }
            })}
        </div>
    }
}

/// Admin: change a user's plan (`PATCH /api/admin/users/:id`).
#[component]
fn PlanSelect(id: String, plan: Plan, users: RwSignal<Option<Result<Vec<AdminUser>, String>>>) -> impl IntoView {
    let app = app();
    let key = |p: Plan| if p == Plan::Pro { "pro" } else { "free" };
    let selected = RwSignal::new(plan);
    let saving = RwSignal::new(false);
    view! {
        <select class="plan-select" aria-label="Plan" aria-busy=move || saving.get().to_string()
            prop:value=move || key(selected.get()) disabled=move || saving.get() on:change=move |ev| {
            if saving.get_untracked() { return; }
            let p = if event_target_value(&ev) == "pro" { Plan::Pro } else { Plan::Free };
            saving.set(true);
            selected.set(p);
            let id = id.clone();
            spawn_local(async move {
                match api::send::<_, AdminUser>("PATCH", &format!("/api/admin/users/{}", enc(&id)), &UpdateUser { plan: Some(p) }).await {
                    Ok(u) => {
                        users.update(|l| if let Some(Ok(l)) = l { if let Some(x) = l.iter_mut().find(|x| x.id == u.id) { *x = u; } });
                        app.toast_ok(format!("Plan changed to {}", plan_label(p)));
                        if app.user.with_untracked(|me| me.as_ref().is_some_and(|me| me.id == id)) {
                            spawn_local(sync::refresh_usage(app));
                        }
                    }
                    Err(e) => {
                        selected.try_set(plan);
                        app.toast_err(e.message());
                    }
                }
                saving.try_set(false);
            });
        }>
            <option value="free">"Free"</option>
            <option value="pro">"Pro"</option>
        </select>
    }
}
