//! Settings → Plan & usage (every user) and Administration (admins only):
//! operational metrics, user directory and signup invites.
use super::icon;
use crate::api::{self, enc};
use crate::js;
use crate::state::*;
use crate::sync;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wireshock_types::*;

/// Message for a failed checkout or portal request. Only an offline or timed-out
/// request gets billing copy, because billing requests are never retried
/// automatically. Every server-provided error keeps its own message.
fn billing_error_message(err: &api::ApiErr) -> String {
    if err.is_offline() {
        "We couldn't open Stripe. Check your connection and try again.".into()
    } else {
        err.message()
    }
}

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

pub(crate) fn exit_demo_to_signup() {
    js::set_demo(false);
    if let Some(w) = web_sys::window() {
        let _ = w.location().set_href("/#/signup");
    }
}

/// Reusable Free → Pro upgrade card shown when a user hits the account limit
/// (in onboarding `#/add-account` or Settings → Accounts).
#[component]
pub(crate) fn UpgradePaywallCard(
    #[prop(optional)] compact: bool,
) -> impl IntoView {
    let app = app();
    let status = RwSignal::new(None::<Result<BillingStatus, api::ApiErr>>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let demo_notice = RwSignal::new(false);

    spawn_local(async move {
        status.set(Some(api::get("/api/billing").await));
        sync::refresh_usage(app).await;
    });

    let hosted = web_sys::window()
        .and_then(|w| w.location().hostname().ok())
        .is_some_and(|host| host == "app.wireshock.com");

    let start_checkout = move |_| {
        if busy.get_untracked() {
            return;
        }
        error.set(None);
        if app.demo.get_untracked() {
            demo_notice.set(true);
            return;
        }
        busy.set(true);
        let manageable = matches!(status.get_untracked(), Some(Ok(ref b)) if b.manageable);
        spawn_local(async move {
            #[derive(serde::Deserialize)]
            struct BillingLink {
                url: String,
            }
            let path = if manageable {
                "/api/billing/portal"
            } else {
                "/api/billing/checkout"
            };
            match api::post::<_, BillingLink>(path, &serde_json::json!({})).await {
                Ok(link)
                    if web_sys::window()
                        .is_some_and(|w| w.location().set_href(&link.url).is_ok()) =>
                {
                    return;
                }
                Ok(_) => error.set(Some("Could not open Stripe. Please try again.".into())),
                Err(err) => error.set(Some(billing_error_message(&err))),
            }
            busy.set(false);
        });
    };

    let plan_info = Memo::new(move |_| {
        let count = app.accounts.with(|a| a.len() as u32);
        let (plan, max) = app.usage.with(|u| match u {
            Some(u) => (u.plan, u.limits.max_accounts),
            None => (Plan::Free, 2),
        });
        (plan, count, max)
    });

    let billing_available = Memo::new(move |_| {
        app.demo.get() || hosted || matches!(status.get(), Some(Ok(_)))
    });

    let is_manageable = Memo::new(move |_| {
        matches!(status.get(), Some(Ok(ref b)) if b.manageable)
    });

    let card_class = if compact {
        "set-card upgrade-card compact"
    } else {
        "ob-card upgrade-card"
    };

    view! {
        <section class=card_class aria-labelledby="upgrade-paywall-title">
            <div class="upgrade-head">
                <span class="badge upgrade-badge">
                    {icon("sparkles")}
                    {move || if plan_info.get().0 == Plan::Pro { "Pro account limit" } else { "Free plan limit reached" }}
                </span>
                <h1 id="upgrade-paywall-title" tabindex="-1">
                    {move || {
                        let (plan, count, max) = plan_info.get();
                        if plan == Plan::Pro {
                            format!("You've connected {count} of {max} accounts on Pro")
                        } else {
                            format!("You've reached the {max}-account Free limit")
                        }
                    }}
                </h1>
                <p class="ob-lead">
                    {move || if billing_available.get() {
                        if is_manageable.get() {
                            "Add extra account seats for $1/month each in Stripe, or remove an existing account."
                        } else {
                            "Bring all your inboxes into one fast workspace with 10× more cache and 1-minute background sync."
                        }
                    } else {
                        "This server caps connected accounts per user. Remove an existing account in Settings to add another."
                    }}
                </p>
            </div>

            <Show when=move || billing_available.get()>
                <ul class="upgrade-perks" aria-label="WireShock Pro features">
                    <li>{icon("check")}<span><strong>"5 mail accounts included"</strong>" · +$1/mo per extra account"</span></li>
                    <li>{icon("check")}<span><strong>"5 GB mail cache"</strong>" · 10× the Free plan"</span></li>
                    <li>{icon("check")}<span><strong>"1-minute background sync"</strong>" · 5× faster new mail delivery"</span></li>
                    <li>{icon("check")}<span><strong>"35 MB sends & attachments"</strong>" · full MCP & AI workflows"</span></li>
                </ul>

                <div class="upgrade-cta-wrap">
                    <button
                        type="button"
                        class="btn primary lg block upgrade-cta"
                        disabled=move || busy.get()
                        on:click=start_checkout
                    >
                        {icon("zap")}
                        {move || if busy.get() {
                            "Opening Stripe…"
                        } else if is_manageable.get() {
                            "Add account seats in Stripe ($1/mo each)"
                        } else {
                            "Upgrade to Pro ($5/mo · 5 accounts · 5 GB cache · 1-min sync)"
                        }}
                    </button>
                </div>
            </Show>

            <Show when=move || demo_notice.get()>
                <div class="callout upgrade-demo-note" role="status">
                    {icon("sparkles")}
                    <div>
                        <strong>"You're in interactive demo mode."</strong>
                        " Create a free WireShock account to connect your real inboxes and upgrade to Pro anytime."
                        <div class="upgrade-demo-actions">
                            <button type="button" class="btn primary sm" on:click=move |_| exit_demo_to_signup()>
                                "Create Free Account"
                            </button>
                        </div>
                    </div>
                </div>
            </Show>

            {move || error.get().map(|msg| view! {
                <p class="form-error" role="alert">{icon("alert")}{msg}</p>
            })}

            <div class="upgrade-secondary">
                <a class="link sm" href="https://wireshock.com/self-hosting" target="_blank" rel="noopener">
                    "Self-host WireShock free (unlimited accounts)"{icon("external")}
                </a>
                <span class="upgrade-sep" aria-hidden="true">"·"</span>
                <a class="link sm" href="#/settings/accounts">"Manage connected accounts"</a>
            </div>
        </section>
    }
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
        if app.demo.get_untracked() {
            app.toast("Demo mode — create a free WireShock account to start a Pro subscription.");
            return;
        }
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            #[derive(serde::Deserialize)]
            struct BillingLink { url: String }
            let path = if billing.manageable { "/api/billing/portal" } else { "/api/billing/checkout" };
            match api::post::<_, BillingLink>(path, &serde_json::json!({})).await {
                Ok(link) if web_sys::window().is_some_and(|w| w.location().set_href(&link.url).is_ok()) => return,
                Ok(_) => error.set(Some("Could not open Stripe. Please try again.".into())),
                Err(err) => error.set(Some(billing_error_message(&err))),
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
                            <p>"$5/month for 5 mail accounts, 5 GB cache, 1-min background sync, and 35 MB sends. Each additional account is $1/month."</p>
                            { (billing.accounts > 0).then(|| view! {
                                <p>{format!("Your subscription includes {} mail accounts.", billing.accounts)}</p>
                            }) }
                        </div>
                        <button type="button" class="btn primary" disabled=move || busy.get() on:click=open>
                            {move || if busy.get() { "Opening Stripe…" } else if billing.manageable { "Manage subscription" } else { "Upgrade to Pro ($5/mo)" }}
                        </button>
                    </div>
                    <div class="set-row">
                        <div class="set-text">
                            <p>"Your subscription helps pay for hosting and ongoing WireShock development."</p>
                            <p><a href="https://wireshock.com/self-hosting" target="_blank" rel="noopener">"Self-host WireShock for free"</a>" on hardware you own."</p>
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
    let load_users = move || {
        users.set(None);
        spawn_local(async move {
            users.try_set(Some(api::get::<Vec<AdminUser>>("/api/admin/users").await.map_err(|e| e.message())));
        });
    };
    let load_invites = move || {
        invites.set(None);
        spawn_local(async move {
            invites.try_set(Some(api::get::<Vec<Invite>>("/api/admin/invites").await.map_err(|e| e.message())));
        });
    };
    load_users();
    load_invites();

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

    let load_state = Memo::new(move |_| users.with(|state| match state {
        None => None,
        Some(Err(err)) => Some(Err(err.clone())),
        Some(Ok(_)) => Some(Ok(())),
    }));
    let signup_policy = move || match app.server_info.with(|i| i.as_ref().map(|i| i.signups.clone())).as_deref() {
        Some("open") => "Open signups",
        Some("closed") => "Signups closed",
        Some("invite") => "Invite-only signups",
        _ => "Signups",
    };

    view! {
        <section class="set-section admin-dashboard">
            <header class="admin-heading">
                <div>
                    <h2 tabindex="-1">"Administration"</h2>
                    <p>"User growth and account activity for this WireShock instance."</p>
                </div>
                <span class="plan-badge">{signup_policy}</span>
            </header>

            {move || match load_state.get() {
                None => view! { <div class="set-card set-row" role="status"><super::ai_reply::FlowLoading label="Loading administration…" /></div> }.into_any(),
                Some(Err(err)) => view! {
                    <div class="set-card set-row"><p role="alert">{err}</p><button type="button" class="btn" on:click=move |_| load_users()>"Try again"</button></div>
                }.into_any(),
                Some(Ok(())) => view! { <AdminOverview users /><UserDirectory users /> }.into_any(),
            }}

            <details class="set-card admin-invites">
                <summary>"Signup invites"</summary>
                <div class="admin-invite-body">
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
                            Some(Err(e)) => view! { <div class="set-row"><p role="alert">{e}</p><button type="button" class="btn sm" on:click=move |_| load_invites()>"Try again"</button></div> }.into_any(),
                            Some(Ok(list)) if list.is_empty() => view! { <div class="set-row"><p class="muted">"No invites yet. Create one above and send the link to the person you're inviting."</p></div> }.into_any(),
                            Some(Ok(list)) => list.into_iter().map(|inv| view! { <InviteRow inv fresh invites /> }).collect_view().into_any(),
                        }}
                    </div>

                </div>
            </details>
        </section>
    }
}

const DAY_MS: i64 = 86_400_000;
const SIGNUP_DAYS: usize = 30;
const USERS_PER_PAGE: usize = 20;

fn utc_day_label(timestamp: i64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(timestamp as f64));
    format!("{} {}", MONTHS[date.get_utc_month() as usize], date.get_utc_date())
}

#[component]
fn AdminOverview(users: RwSignal<Option<Result<Vec<AdminUser>, String>>>) -> impl IntoView {
    move || {
        let now = js::now() as i64;
        let first_day = now.div_euclid(DAY_MS) - (SIGNUP_DAYS as i64 - 1);
        let mut signups = [0usize; SIGNUP_DAYS];
        let (total, active, paid) = users.with(|state| {
            let Some(Ok(list)) = state else { return (0, 0, 0) };
            let mut active = 0;
            let mut paid = 0;
            for user in list {
                let day = user.created_at.div_euclid(DAY_MS) - first_day;
                if let Ok(index) = usize::try_from(day) {
                    if let Some(count) = signups.get_mut(index) { *count += 1; }
                }
                active += usize::from(user.last_seen_at.is_some_and(|seen| seen >= now - 7 * DAY_MS));
                paid += usize::from(user.paid_accounts > 0);
            }
            (list.len(), active, paid)
        });
        let recent = signups.iter().sum::<usize>();
        let peak = signups.iter().copied().max().unwrap_or(0);
        let date_range = format!("{} – {} · UTC", utc_day_label(first_day * DAY_MS), utc_day_label(now));
        view! {
            <dl class="set-card admin-metrics">
                <div><dt>"Total users"</dt><dd>{total}</dd><dd class="admin-metric-note">"Registered accounts"</dd></div>
                <div><dt>"New signups"</dt><dd>{recent}</dd><dd class="admin-metric-note">"Last 30 calendar days"</dd></div>
                <div><dt>"Recently active"</dt><dd>{active}</dd><dd class="admin-metric-note">"Session seen in the last 7 days"</dd></div>
                <div><dt>"Paid users"</dt><dd>{paid}</dd><dd class="admin-metric-note">"Accounts with a paid subscription"</dd></div>
            </dl>
            <section class="set-card admin-signups" aria-labelledby="admin-signups-title">
                <div class="admin-section-heading">
                    <h3 id="admin-signups-title">"Daily signups"</h3>
                    <span>{date_range}</span>
                </div>
                {if peak == 0 {
                    view! { <p class="admin-empty">"No signups in this period."</p> }.into_any()
                } else {
                    view! {
                        <div class="admin-chart">
                            <span class="admin-chart-scale" aria-hidden="true"><span>{peak}</span><span>"0"</span></span>
                            <div class="admin-chart-bars" role="list" aria-label="Signups by day">
                                {signups.into_iter().enumerate().map(|(index, count)| {
                                    let date = utc_day_label((first_day + index as i64) * DAY_MS);
                                    let label = format!("{date}: {count} signups");
                                    view! {
                                        <div role="listitem" aria-label=label.clone() title=label>
                                            <span style=format!("height: {}%", 100.0 * count as f64 / peak as f64)></span>
                                        </div>
                                    }
                                }).collect_view()}
                            </div>
                        </div>
                        <div class="admin-chart-dates" aria-hidden="true">
                            <span>{utc_day_label(first_day * DAY_MS)}</span>
                            <span>{utc_day_label((first_day + 14) * DAY_MS)}</span>
                            <span>{utc_day_label(now)}</span>
                        </div>
                    }.into_any()
                }}
            </section>
        }
    }
}

#[component]
fn UserDirectory(users: RwSignal<Option<Result<Vec<AdminUser>, String>>>) -> impl IntoView {
    let search = RwSignal::new(String::new());
    let page = RwSignal::new(0usize);
    view! {
        <section class="set-card admin-directory" aria-labelledby="admin-users-title">
            <div class="admin-section-heading">
                <h3 id="admin-users-title">"User directory"</h3>
                <input class="admin-search" type="search" aria-label="Search users by name or email"
                    placeholder="Search by name or email" on:input=move |ev| {
                        page.set(0);
                        search.set(event_target_value(&ev));
                    } />
            </div>
            {move || {
                let query = search.get().trim().to_lowercase();
                let current = page.get();
                let (total, entries) = users.with(|state| {
                    let Some(Ok(list)) = state else { return (0, Vec::new()) };
                    let mut total = 0;
                    let mut entries = Vec::new();
                    for user in list.iter().filter(|u| query.is_empty() || u.email.to_lowercase().contains(&query)
                        || u.name.as_ref().is_some_and(|name| name.to_lowercase().contains(&query))) {
                        if (current * USERS_PER_PAGE..(current + 1) * USERS_PER_PAGE).contains(&total) {
                            entries.push(user.clone());
                        }
                        total += 1;
                    }
                    (total, entries)
                });
                let shown = entries.len();
                view! {
                    {if entries.is_empty() {
                        view! { <p class="admin-empty">{if query.is_empty() { "No users yet." } else { "No users match your search." }}</p> }.into_any()
                    } else {
                        view! {
                            <ul class="admin-users">
                                {entries.into_iter().map(|u| {
                                    let name = u.name.as_deref().filter(|n| !n.trim().is_empty());
                                    let addr = Address { name: u.name.clone(), email: u.email.clone() };
                                    let joined = js::fmt_date(u.created_at as f64, true);
                                    let seen = u.last_seen_at.map(|t| format!("Seen {}", short_time(t)));
                                    view! {
                                        <li class="set-row user-row">
                                            <super::Avatar addr size=36 />
                                            <div class="set-text">
                                                <span class="set-label">{name.unwrap_or(&u.email).to_string()}
                                                    {u.is_admin.then(|| view! { <span class="role-chip">"Admin"</span> })}</span>
                                                {name.is_some().then(|| view! { <p>{u.email.clone()}</p> })}
                                                <p class="admin-user-meta">
                                                    <span>{format!("Joined {joined}")}</span>
                                                    {seen.map(|seen| view! { <span>{seen}</span> })}
                                                    <span>{format!("{} passkey{}", u.passkeys, if u.passkeys == 1 { "" } else { "s" })}</span>
                                                    {(u.paid_accounts > 0).then(|| view! { <span>"Paid"</span> })}
                                                </p>
                                            </div>
                                            <PlanSelect id=u.id plan=u.plan users />
                                        </li>
                                    }
                                }).collect_view()}
                            </ul>
                        }.into_any()
                    }}
                    <footer class="admin-directory-footer">
                        <span role="status">{if total == 0 { "0 users".into() } else {
                            format!("{}–{} of {total}", current * USERS_PER_PAGE + 1, current * USERS_PER_PAGE + shown)
                        }}</span>
                        {(total > USERS_PER_PAGE).then(|| view! {
                            <div>
                                <button type="button" class="btn sm" disabled=current == 0 on:click=move |_| page.set(current.saturating_sub(1))>"Previous"</button>
                                <button type="button" class="btn sm" disabled={(current + 1) * USERS_PER_PAGE >= total} on:click=move |_| page.set(current + 1)>"Next"</button>
                            </div>
                        })}
                    </footer>
                }
            }}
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
        <select class="plan-select" aria-label="Assigned plan" aria-busy=move || saving.get().to_string()
            prop:value=move || key(selected.get()) disabled=move || saving.get() on:change=move |ev| {
            if saving.get_untracked() { return; }
            let p = if event_target_value(&ev) == "pro" { Plan::Pro } else { Plan::Free };
            saving.set(true);
            selected.set(p);
            let id = id.clone();
            spawn_local(async move {
                match api::send::<_, AdminUser>("PATCH", &format!("/api/admin/users/{}", enc(&id)), &UpdateUser { plan: Some(p) }).await {
                    Ok(u) => {
                        users.try_update(|l| if let Some(Ok(l)) = l { if let Some(x) = l.iter_mut().find(|x| x.id == u.id) { *x = u; } });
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

#[cfg(test)]
mod billing_error_tests {
    use super::billing_error_message;
    use crate::api::ApiErr;

    fn http(status: u16, code: &str, message: &str) -> ApiErr {
        ApiErr::Http { status, code: code.into(), message: message.into() }
    }

    #[test]
    fn offline_gets_billing_copy() {
        assert_eq!(
            billing_error_message(&ApiErr::Offline),
            "We couldn't open Stripe. Check your connection and try again."
        );
    }

    #[test]
    fn server_errors_keep_their_message() {
        let lock = "A billing request is already in progress. Try again in a moment.";
        let down = "Billing is temporarily unavailable. Please try again.";
        assert_eq!(billing_error_message(&http(409, "conflict", lock)), lock);
        assert_eq!(billing_error_message(&http(503, "billing_unavailable", down)), down);
        assert_eq!(
            billing_error_message(&http(500, "", "")),
            "The server returned an error (500)."
        );
        for err in [ApiErr::Unauthorized, ApiErr::Decode("x".into())] {
            assert_eq!(billing_error_message(&err), err.message());
        }
    }

    #[test]
    fn shared_offline_copy_is_unchanged() {
        assert_eq!(
            ApiErr::Offline.message(),
            "You're offline. We'll retry when the connection is back."
        );
    }
}
