//! Add-account onboarding: autoconfig, IMAP/POP3 form with connection test,
//! Gmail and Outlook / Microsoft 365 via the server's OAuth with
//! bring-your-own-client guides, notifications prompt.
use super::{icon, logo};
use crate::api::{self, enc};
use crate::js;
use crate::router::{self, Mailbox, OnboardingStep as Step, Route};
use crate::state::*;
use crate::sync;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wireshock_types::*;

fn security_str(s: Security) -> &'static str {
    match s {
        Security::Tls => "tls",
        Security::Starttls => "starttls",
        Security::None => "none",
    }
}
fn parse_security(s: &str) -> Security {
    match s {
        "starttls" => Security::Starttls,
        "none" => Security::None,
        _ => Security::Tls,
    }
}

/// Outcome of a connection test for the IMAP/POP3 form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestVerdict {
    /// Incoming and outgoing both work.
    Ready,
    /// Mail can be read, but sending failed.
    ReceiveOnly,
    /// Incoming failed: the mailbox cannot be read, so it must not be created.
    Blocked,
}

fn test_verdict(t: &TestAccountResult) -> TestVerdict {
    match (t.incoming_ok, t.outgoing_ok) {
        (true, true) => TestVerdict::Ready,
        (true, false) => TestVerdict::ReceiveOnly,
        (false, _) => TestVerdict::Blocked,
    }
}

/// What the add action may do for the current form contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddDecision {
    NeedsTest,
    Add,
    AddReceiveOnly,
    Blocked,
}

/// Identifies one test run: its sequence number and the input revision it started from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TestTicket {
    seq: u32,
    rev: u32,
}

/// The latest connection test. `rev` counts input edits (every edit bumps it,
/// including a change that is later reverted), so a result is only honoured
/// while no edit has happened since the test started. No form values are kept.
#[derive(Default)]
struct TestGate {
    seq: u32,
    rev: u32,
    stored: Option<TestAccountResult>,
}
impl TestGate {
    /// Any edit to a field the test depends on: drops the stored result.
    fn touch(&mut self) {
        self.rev = self.rev.wrapping_add(1);
        self.stored = None;
    }
    /// Start a test, superseding any earlier one.
    fn begin(&mut self) -> TestTicket {
        self.seq = self.seq.wrapping_add(1);
        self.stored = None;
        TestTicket {
            seq: self.seq,
            rev: self.rev,
        }
    }
    /// No newer test has started, so this run still owns the pending state.
    fn is_latest(&self, t: TestTicket) -> bool {
        t.seq == self.seq
    }
    /// Latest test and no edit since it started: its outcome (result or error) applies.
    fn is_current(&self, t: TestTicket) -> bool {
        t.seq == self.seq && t.rev == self.rev
    }
    /// Record a successful response; dropped when superseded or the form was edited.
    fn finish(&mut self, t: TestTicket, result: TestAccountResult) -> bool {
        if self.is_current(t) {
            self.stored = Some(result);
            true
        } else {
            false
        }
    }
    fn result(&self) -> Option<&TestAccountResult> {
        self.stored.as_ref()
    }
    fn decision(&self) -> AddDecision {
        match self.result().map(test_verdict) {
            None => AddDecision::NeedsTest,
            Some(TestVerdict::Ready) => AddDecision::Add,
            Some(TestVerdict::ReceiveOnly) => AddDecision::AddReceiveOnly,
            Some(TestVerdict::Blocked) => AddDecision::Blocked,
        }
    }
}

/// An input the connection test depends on. Every `set` invalidates the test
/// result synchronously, before the new value is visible. That covers user
/// edits, programmatic changes and change-then-revert, with no effect delay and
/// no copy of the value kept.
struct Touched<T: Send + Sync + 'static> {
    sig: RwSignal<T>,
    gate: RwSignal<TestGate>,
}
// Handles are Copy whatever `T` is (derive would demand `T: Copy`).
impl<T: Send + Sync + 'static> Clone for Touched<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: Send + Sync + 'static> Copy for Touched<T> {}
impl<T: Clone + Send + Sync + 'static> Touched<T> {
    fn new(value: T, gate: RwSignal<TestGate>) -> Self {
        Self {
            sig: RwSignal::new(value),
            gate,
        }
    }
    fn set(&self, value: T) {
        self.gate.update(|g| g.touch());
        self.sig.set(value);
    }
    fn get(&self) -> T {
        self.sig.get()
    }
    fn get_untracked(&self) -> T {
        self.sig.get_untracked()
    }
    fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        self.sig.with(f)
    }
}

#[derive(Clone, Copy)]
struct ServerForm {
    host: Touched<String>,
    port: Touched<String>,
    security: Touched<Security>,
}
impl ServerForm {
    fn new(gate: RwSignal<TestGate>) -> Self {
        Self {
            host: Touched::new(String::new(), gate),
            port: Touched::new(String::new(), gate),
            security: Touched::new(Security::Tls, gate),
        }
    }
    fn set(&self, c: &ServerConfig) {
        self.host.set(c.host.clone());
        self.port.set(c.port.to_string());
        self.security.set(c.security);
    }
    fn get(&self) -> ServerConfig {
        ServerConfig { host: self.host.get_untracked().trim().to_string(), port: self.port.get_untracked().trim().parse().unwrap_or(0), security: self.security.get_untracked() }
    }
}

pub async fn enable_push(app: App) -> Result<bool, String> {
    if !js::push_supported() {
        return Err("This browser doesn't support push notifications.".into());
    }
    let perm = js::request_notif_permission().await.map_err(|e| js::err_msg(&e))?.as_string().unwrap_or_default();
    if perm != "granted" {
        return Ok(false);
    }
    if app.demo.get_untracked() {
        return Ok(true);
    }
    register_push().await?;
    Ok(true)
}

/// Refresh a granted device subscription without prompting again.
pub(crate) async fn register_push() -> Result<(), String> {
    let key: VapidKey = api::get("/api/push/vapid").await.map_err(|e| e.message())?;
    let sub = js::push_subscribe(&key.public_key).await.map_err(|e| js::err_msg(&e))?;
    let sub: PushSubscription = serde_json::from_str(&sub.as_string().unwrap_or_default()).map_err(|e| e.to_string())?;
    let _: OkResponse = api::post("/api/push/subscribe", &sub).await.map_err(|e| e.message())?;
    Ok(())
}

#[component]
fn CopyField(label: &'static str, value: String) -> impl IntoView {
    let copied = RwSignal::new(false);
    let v = value.clone();
    view! {
        <div class="copy-field">
            <span class="copy-label">{label}</span>
            <code>{value.clone()}</code>
            <button class="btn sm" on:click=move |_| {
                let v = v.clone();
                spawn_local(async move {
                    let _ = js::copy_text(&v).await;
                    copied.set(true);
                    set_timeout(move || copied.set(false), std::time::Duration::from_millis(1600));
                });
            }>{move || if copied.get() { view!{ {icon("check")}"Copied" }.into_any() } else { view!{ {icon("copy")}"Copy" }.into_any() }}</button>
        </div>
    }
}

/// What the onboarding view reads to decide what to draw: the step and whether the plan limit
/// is reached. `at_limit` itself depends on `step`, and `step` MUST be read first: with the
/// memo first, a later step change did not re-run the view when an account already existed, so
/// the second-mailbox form never advanced past the email step. The regression test below runs
/// this helper inside a render effect, so changing the order fails it.
fn view_state(step: Memo<Step>, at_limit: Memo<bool>) -> (Step, bool) {
    let current = step.get();
    let limited = at_limit.get();
    (current, limited)
}

#[component]
pub fn Onboarding() -> impl IntoView {
    let app = app();
    let connected = Memo::new(move |_| match app.route.get() {
        Route::Connected(id) => Some(id),
        _ => None,
    });
    let first_run = app.accounts.with_untracked(|a| a.is_empty());
    let step = Memo::new(move |_| match app.route.get() {
        Route::AddAccountStep(step) => step,
        Route::Connected(_) => Step::Notify,
        _ => Step::Email,
    });
    let go = move |step| app.navigate(Route::AddAccountStep(step));
    let gate = RwSignal::new(TestGate::default());
    let test = Memo::new(move |_| gate.with(|g| g.result().cloned()));
    let email = Touched::new(String::new(), gate);
    let display_name = RwSignal::new(app.user.with_untracked(|u| u.as_ref().and_then(|u| u.name.clone())).unwrap_or_default());
    let pending = RwSignal::new(None::<&'static str>);
    let busy = Signal::derive(move || pending.get().is_some());
    let error = RwSignal::new(None::<String>);
    let auto = RwSignal::new(None::<AutoConfig>);
    let protocol = Touched::new(Protocol::Imap, gate);
    let incoming = ServerForm::new(gate);
    let outgoing = ServerForm::new(gate);
    let username = Touched::new(String::new(), gate);
    let password = Touched::new(String::new(), gate);
    let advanced = RwSignal::new(false);
    let client_id = RwSignal::new(String::new());
    let client_secret = RwSignal::new(String::new());
    let tenant = RwSignal::new(String::new());
    let saved_oauth = RwSignal::new(SavedOauthClients::default());
    let use_saved_google = RwSignal::new(true);
    let use_saved_microsoft = RwSignal::new(true);
    let new_account = RwSignal::new(None::<AccountId>);
    let notify_state = RwSignal::new(js::notif_permission());
    let limit_hit = RwSignal::new(false);
    // Set when the mailbox was added although sending failed its test.
    let receive_only = RwSignal::new(false);
    let show_manual_email = RwSignal::new(false);

    // Load saved bring-your-own OAuth clients and latest plan usage.
    spawn_local(async move {
        if let Ok(clients) = api::get::<SavedOauthClients>("/api/accounts/oauth-clients").await {
            saved_oauth.set(clients);
        }
        sync::refresh_usage(app).await;
    });

    let at_account_limit = Memo::new(move |_| {
        if matches!(step.get(), Step::Notify) {
            return false;
        }
        if limit_hit.get() {
            return true;
        }
        if first_run {
            return false;
        }
        let count = app.accounts.with(|a| a.len() as u32);
        app.usage.with(|u| {
            u.as_ref().is_some_and(|u| {
                u.limits.max_accounts > 0
                    && u.limits.max_accounts < 1000
                    && count >= u.limits.max_accounts
            })
        })
    });

    Effect::new(move |_| {
        if let Some(id) = connected.get() {
            new_account.set(Some(id));
            spawn_local(async move {
                sync::refresh_accounts(app).await;
                sync::pull(app).await;
            });
        }
    });
    // Moving between steps clears stale errors and scrolls to the top.
    Effect::new(move |previous: Option<Step>| {
        let current = step.get();
        error.set(None);
        if let Some(el) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.query_selector(".onboard").ok().flatten()) {
            el.set_scroll_top(0);
        }
        if previous.is_some_and(|previous| previous != current) {
            js::focus_el(".onboard .ob-card h1");
        }
        current
    });

    Effect::new(move |_| {
        if error.with(Option::is_some) {
            js::focus_el("#onboard-error");
        }
    });

    let apply_protocol = move |p: Protocol| {
        protocol.set(p);
        if let Some(a) = auto.get_untracked() {
            let c = if p == Protocol::Imap { a.imap } else { a.pop3 };
            if let Some(c) = c {
                incoming.set(&c);
            }
        }
    };

    let lookup = move || {
        if busy.get_untracked() { return; }
        let em = email.get_untracked().trim().to_string();
        if !em.contains('@') || em.ends_with('@') {
            error.set(Some("Enter a full email address, like you@example.com.".into()));
            return;
        }
        error.set(None);
        let route = app.route.get_untracked();
        pending.set(Some("Finding mailbox settings…"));
        spawn_local(async move {
            let result = api::get::<AutoConfig>(&format!("/api/autoconfig?email={}", enc(&em))).await;
            if pending.try_set(None).is_some() || app.route.get_untracked() != route {
                return;
            }
            match result {
                Ok(a) => {
                    username.set(a.username.clone());
                    if let Some(c) = &a.imap {
                        incoming.set(c);
                        protocol.set(Protocol::Imap);
                    } else if let Some(c) = &a.pop3 {
                        incoming.set(c);
                        protocol.set(Protocol::Pop3);
                    } else {
                        let domain = em.split('@').nth(1).unwrap_or("");
                        incoming.set(&ServerConfig { host: format!("imap.{domain}"), port: 993, security: Security::Tls });
                        advanced.set(true);
                    }
                    match &a.smtp {
                        Some(c) => outgoing.set(c),
                        None => {
                            let domain = em.split('@').nth(1).unwrap_or("");
                            outgoing.set(&ServerConfig { host: format!("smtp.{domain}"), port: 465, security: Security::Tls });
                            advanced.set(true);
                        }
                    }
                    let next = match a.provider {
                        Provider::Gmail => Step::GmailChoice,
                        Provider::Outlook => Step::OutlookChoice,
                        _ => Step::Manual,
                    };
                    auto.set(Some(a));
                    go(next);
                }
                Err(e) => {
                    if e.is_offline() {
                        error.set(Some(e.message()));
                    } else {
                        let domain = em.split('@').nth(1).unwrap_or("").to_string();
                        username.set(em.clone());
                        incoming.set(&ServerConfig { host: format!("imap.{domain}"), port: 993, security: Security::Tls });
                        outgoing.set(&ServerConfig { host: format!("smtp.{domain}"), port: 465, security: Security::Tls });
                        advanced.set(true);
                        go(Step::Manual);
                    }
                }
            }
        });
    };

    let build = move |creds: AccountCredentials| -> NewAccount {
        let em = email.get_untracked().trim().to_string();
        let provider = match &creds {
            AccountCredentials::GmailOauth { .. } => Provider::Gmail,
            AccountCredentials::MicrosoftOauth { .. } => Provider::Outlook,
            _ => auto.get_untracked().map(|a| a.provider).unwrap_or(Provider::Other),
        };
        let n = app.accounts.with_untracked(|a| a.len());
        let (inc, out) = match &creds {
            AccountCredentials::GmailOauth { .. } => (
                ServerConfig { host: "imap.gmail.com".into(), port: 993, security: Security::Tls },
                ServerConfig { host: "smtp.gmail.com".into(), port: 465, security: Security::Tls },
            ),
            AccountCredentials::MicrosoftOauth { .. } => (
                ServerConfig { host: "outlook.office365.com".into(), port: 993, security: Security::Tls },
                ServerConfig { host: "smtp.office365.com".into(), port: 587, security: Security::Starttls },
            ),
            _ => (incoming.get(), outgoing.get()),
        };
        NewAccount {
            email: em.clone(),
            display_name: {
                let d = display_name.get_untracked().trim().to_string();
                if d.is_empty() { em.split('@').next().unwrap_or("").to_string() } else { d }
            },
            color: Some(ACCOUNT_COLORS[n % ACCOUNT_COLORS.len()].to_string()),
            provider,
            protocol: if matches!(creds, AccountCredentials::GmailOauth { .. } | AccountCredentials::MicrosoftOauth { .. }) { Protocol::Imap } else { protocol.get_untracked() },
            incoming: inc,
            outgoing: out,
            username: {
                let u = username.get_untracked().trim().to_string();
                if u.is_empty() { em } else { u }
            },
            credentials: creds,
            notify: None,
            signature: None,
            signature_sync: None,
        }
    };

    let start_gmail_app_password = move || {
        let em = email.get_untracked().trim().to_string();
        show_manual_email.set(em.is_empty());
        let imap = ServerConfig { host: "imap.gmail.com".into(), port: 993, security: Security::Tls };
        let smtp = ServerConfig { host: "smtp.gmail.com".into(), port: 465, security: Security::Tls };
        incoming.set(&imap);
        outgoing.set(&smtp);
        protocol.set(Protocol::Imap);
        if !em.is_empty() {
            username.set(em.clone());
        }
        auto.set(Some(AutoConfig {
            provider: Provider::Gmail,
            imap: Some(imap),
            pop3: Some(ServerConfig { host: "pop.gmail.com".into(), port: 995, security: Security::Tls }),
            smtp: Some(smtp),
            username: em,
            oauth_available: true,
            note: Some("Requires 2-Step Verification on your Google account. Create a 16-character App Password and paste it below — no Google Cloud setup needed.".into()),
        }));
        advanced.set(false);
        go(Step::Manual);
    };

    let start_standard_imap = move || {
        let em = email.get_untracked().trim().to_string();
        show_manual_email.set(em.is_empty());
        let domain = em.split('@').nth(1).unwrap_or("");
        if incoming.host.get_untracked().trim().is_empty() {
            let host = if domain.is_empty() { String::new() } else { format!("imap.{domain}") };
            incoming.set(&ServerConfig { host, port: 993, security: Security::Tls });
        }
        if outgoing.host.get_untracked().trim().is_empty() {
            let host = if domain.is_empty() { String::new() } else { format!("smtp.{domain}") };
            outgoing.set(&ServerConfig { host, port: 465, security: Security::Tls });
        }
        if !em.is_empty() && username.get_untracked().trim().is_empty() {
            username.set(em);
        }
        protocol.set(Protocol::Imap);
        auto.set(None);
        advanced.set(true);
        go(Step::Manual);
    };

    let run_test = move || {
        if busy.get_untracked() { return; }
        error.set(None);
        let em = email.get_untracked().trim().to_string();
        if !em.contains('@') || em.ends_with('@') {
            error.set(Some("Enter a full email address, like you@example.com.".into()));
            return;
        }
        if password.get_untracked().is_empty() {
            error.set(Some("Enter your password or app password.".into()));
            return;
        }
        let route = app.route.get_untracked();
        pending.set(Some("Testing your connection…"));
        let acc = build(AccountCredentials::Password { password: password.get_untracked() });
        let ticket = gate.try_update(|g| g.begin()).unwrap_or(TestTicket { seq: 0, rev: 0 });
        spawn_local(async move {
            let result = api::post::<_, TestAccountResult>("/api/accounts/test", &acc).await;
            // A newer test owns the pending state; leave it alone.
            if !gate.try_with_untracked(|g| g.is_latest(ticket)).unwrap_or(false) { return; }
            if pending.try_set(None).is_some() || app.route.get_untracked() != route { return; }
            match result {
                Ok(r) => { gate.try_update(|g| g.finish(ticket, r)); }
                // Ignore errors for input that has since been edited.
                Err(e) => if gate.with_untracked(|g| g.is_current(ticket)) { error.set(Some(e.message())) },
            }
        });
    };

    // Server account creation (self-hosted / demo).
    // `receive_only_add` marks an add the user explicitly accepted although sending
    // failed its test; it only takes effect once the account was really created.
    let create_with = move |acc: NewAccount, receive_only_add: bool| {
        if busy.get_untracked() { return; }
        error.set(None);
        let route = app.route.get_untracked();
        pending.set(Some("Connecting your mailbox…"));
        spawn_local(async move {
            let result = api::post::<_, CreateAccountResponse>("/api/accounts", &acc).await;
            let still_here = pending.try_set(None).is_none() && app.route.get_untracked() == route;
            match result {
                Ok(r) => {
                    // Only for the flow that is still on screen: a late completion after
                    // navigating away must not change another flow's confirmation.
                    if still_here {
                        let _ = receive_only.try_set(receive_only_add);
                    }
                    if let Some(url) = r.authorize_url {
                        if !still_here { return; }
                        if url.starts_with("/#") || url.starts_with('#') {
                            // Demo shortcut: no real OAuth round-trip.
                            router::replace(&router::parse(url.trim_start_matches('/')));
                        } else {
                            if let Some(w) = web_sys::window() { let _ = w.location().set_href(&url); }
                        }
                        return;
                    }
                    app.accounts.update(|a| {
                        if !a.iter().any(|x| x.id == r.account.id) {
                            a.push(r.account.clone());
                        }
                    });
                    spawn_local(sync::pull(app));
                    if still_here {
                        router::replace(&Route::Connected(r.account.id));
                    }
                }
                Err(e) if still_here => match &e {
                    api::ApiErr::Http { code, .. } if code == "limit_reached" => {
                        limit_hit.set(true);
                        spawn_local(sync::refresh_usage(app));
                    }
                    api::ApiErr::Http { code, message, .. } if code == "auth_failed" => {
                        error.set(Some(format!("Sign-in was rejected: {message}")));
                    }
                    _ => error.set(Some(e.message())),
                },
                Err(_) => {}
            }
        });
    };
    let create = move |creds: AccountCredentials| create_with(build(creds), false);

    // Add from the IMAP/POP3 form. Re-checks the gate at click time, so a failed
    // incoming test can never create a mailbox whatever the button state.
    let add_tested = move || {
        if busy.get_untracked() { return; }
        match gate.with_untracked(|g| g.decision()) {
            decision @ (AddDecision::Add | AddDecision::AddReceiveOnly) => {
                let creds = AccountCredentials::Password { password: password.get_untracked() };
                create_with(build(creds), decision == AddDecision::AddReceiveOnly);
            }
            AddDecision::NeedsTest => error.set(Some("Test the connection first.".into())),
            AddDecision::Blocked => error.set(Some("The incoming server check failed, so this mailbox wasn't added. Fix the details and test again.".into())),
        }
    };

    let finish = move || {
        if busy.get_untracked() { return; }
        let target = match new_account.get_untracked() {
            Some(id) => Route::Mail { mailbox: Mailbox::Account(id), open: None },
            None => Route::default(),
        };
        crate::router::replace(&target);
    };

    let origin = web_sys::window().and_then(|w| w.location().origin().ok()).unwrap_or_default();
    let public_url = app
        .server_info
        .with_untracked(|i| i.as_ref().map(|i| i.public_url.trim_end_matches('/').to_string()))
        .filter(|u| !u.is_empty())
        .unwrap_or(origin);
    let public_url = StoredValue::new(public_url);

    let back = move || match step.get_untracked() {
        Step::Notify => finish(),
        Step::Email => router::back_or_replace(Route::Settings("accounts".into())),
        _ => router::back_or_replace(Route::AddAccount),
    };
    let show_back = move || !first_run || !matches!(step.get(), Step::Email | Step::Notify);

    view! {
        <main class="pane onboard" id="main">
            <div class="onboard-inner">
                <div class="onboard-top">
                    <Show when=show_back>
                        <button class="btn ghost" disabled=move || busy.get() on:click=move |_| back()>{icon("chevron-left")}"Back"</button>
                    </Show>
                    {first_run.then(|| view! { <button class="icon-btn only-mobile-tablet" aria-label="Open navigation" disabled=move || busy.get() on:click=move |_| crate::router::open_panel(crate::router::Panel::Drawer)>{icon("menu")}</button> })}
                </div>
                <div class="onboard-progress" role="status">
                    {move || pending.get().map(|label| view! { <super::ai_reply::FlowLoading label /> })}
                </div>
                {move || { let (current_step, limited) = view_state(step, at_account_limit); if limited {
                    view! { <super::admin::UpgradePaywallCard /> }.into_any()
                } else { match current_step {
                    Step::Email => view! {
                        <section class="ob-card">
                            {logo("ob-logo")}
                            <h1 tabindex="-1">{if first_run { "Let's bring in your mail" } else { "Add an account" }}</h1>
                            <p class="ob-lead">"Gmail, Outlook, iCloud, Fastmail, or any IMAP or POP3 mailbox. We'll find the settings for you."</p>
                            <form class="ob-form" on:submit=move |ev| { ev.prevent_default(); show_manual_email.set(false); lookup(); } novalidate>
                                <label class="field">
                                    <span>"Email address"</span>
                                    <input type="email" inputmode="email" autocomplete="email" placeholder="you@example.com" autofocus readonly=move || busy.get()
                                        prop:value=move || email.get() on:input=move |ev| email.set(event_target_value(&ev)) />
                                </label>
                                <label class="field">
                                    <span>"Your name "<em class="muted">"(shown to people you email)"</em></span>
                                    <input type="text" autocomplete="name" placeholder="Alex Rivera"
                                        prop:value=move || display_name.get() on:input=move |ev| display_name.set(event_target_value(&ev)) />
                                </label>
                                <button class="btn primary lg block" type="submit" disabled=move || busy.get()>
                                    {move || if busy.get() { "Looking up settings…" } else { "Continue" }}
                                </button>
                            </form>
                            <div class="divider"><span>"or pick a fast setup"</span></div>
                            <div class="choice-list compact">
                                <button class="choice" disabled=move || busy.get() on:click=move |_| start_gmail_app_password()>
                                    <span class="choice-ic">{icon("key")}</span>
                                    <span class="choice-text">
                                        <strong>"Gmail App Password "<span class="badge">"Fast · 2 min"</span></strong>
                                        <span>"Skip Google Cloud Console. Paste a 16-character app password and sync right away."</span>
                                    </span>
                                    {icon("chevron-right")}
                                </button>
                                <button class="choice" disabled=move || busy.get() on:click=move |_| start_standard_imap()>
                                    <span class="choice-ic">{icon("server")}</span>
                                    <span class="choice-text">
                                        <strong>"Standard IMAP / POP3"</strong>
                                        <span>"iCloud, Fastmail, Yahoo, Zoho, Proton Bridge, or any custom domain."</span>
                                    </span>
                                    {icon("chevron-right")}
                                </button>
                                <button class="choice" disabled=move || busy.get() on:click=move |_| go(Step::GoogleGuide)>
                                    <span class="choice-ic brand"><svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-google"></use></svg></span>
                                    <span class="choice-text">
                                        <strong>"Gmail or Google Workspace (Own OAuth)"</strong>
                                        <span>{move || if saved_oauth.get().gmail.is_some() { "Use your saved Google OAuth client — 1-click sign-in." } else { "Bring your own Google Cloud OAuth client (5–10 min, once)." }}</span>
                                    </span>
                                    {icon("chevron-right")}
                                </button>
                                <button class="choice" disabled=move || busy.get() on:click=move |_| go(Step::MicrosoftGuide)>
                                    <span class="choice-ic brand"><svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-microsoft"></use></svg></span>
                                    <span class="choice-text">
                                        <strong>"Outlook or Microsoft 365"</strong>
                                        <span>{move || if saved_oauth.get().microsoft.is_some() { "Use your saved Microsoft app — 1-click sign-in." } else { "Microsoft sign-in with your own app registration." }}</span>
                                    </span>
                                    {icon("chevron-right")}
                                </button>
                            </div>
                            <p class="ob-fine">{icon("lock")}"Credentials are encrypted at rest and only used to sync your mail."</p>
                        </section>
                    }.into_any(),

                    Step::GmailChoice => view! {
                        <section class="ob-card">
                            <h1 tabindex="-1">"Connect Gmail"</h1>
                            <p class="ob-lead">{move || email.get()}</p>
                            <div class="choice-list">
                                {move || if saved_oauth.get().gmail.is_some() {
                                    view! {
                                        <button class="choice" disabled=move || busy.get() on:click=move |_| go(Step::GoogleGuide)>
                                            <span class="choice-ic brand"><svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-google"></use></svg></span>
                                            <span class="choice-text">
                                                <strong>"Google sign-in "<span class="badge">"Saved · 1 click"</span></strong>
                                                <span>"Uses your saved Google OAuth client — sign in right away."</span>
                                            </span>
                                            {icon("chevron-right")}
                                        </button>
                                        <button class="choice" disabled=move || busy.get() on:click=move |_| { advanced.set(false); go(Step::Manual); }>
                                            <span class="choice-ic">{icon("key")}</span>
                                            <span class="choice-text">
                                                <strong>"App password "<span class="badge">"Fast · 2 min"</span></strong>
                                                <span>"Use a 16-character Google App Password (requires 2-Step Verification)."</span>
                                            </span>
                                            {icon("chevron-right")}
                                        </button>
                                    }.into_any()
                                } else {
                                    view! {
                                        <button class="choice" disabled=move || busy.get() on:click=move |_| { advanced.set(false); go(Step::Manual); }>
                                            <span class="choice-ic">{icon("key")}</span>
                                            <span class="choice-text">
                                                <strong>"Gmail App Password "<span class="badge">"Fastest · 2 min"</span></strong>
                                                <span>"Skip Google Cloud Console. Turn on 2-Step Verification, generate a 16-character app password, and connect right away."</span>
                                            </span>
                                            {icon("chevron-right")}
                                        </button>
                                        <button class="choice" disabled=move || busy.get() on:click=move |_| go(Step::GoogleGuide)>
                                            <span class="choice-ic brand"><svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-google"></use></svg></span>
                                            <span class="choice-text">
                                                <strong>"Google OAuth (Own client)"</strong>
                                                <span>"About 5–10 minutes in Google Cloud Console, once. Reuse it across all your Gmail and Workspace accounts."</span>
                                            </span>
                                            {icon("chevron-right")}
                                        </button>
                                    }.into_any()
                                }}
                            </div>
                        </section>
                    }.into_any(),

                    Step::OutlookChoice => view! {
                        <section class="ob-card">
                            <h1 tabindex="-1">"Connect Outlook"</h1>
                            <p class="ob-lead">{move || email.get()}</p>
                            <div class="choice-list">
                                <button class="choice" disabled=move || busy.get() on:click=move |_| go(Step::MicrosoftGuide)>
                                    <span class="choice-ic brand"><svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-microsoft"></use></svg></span>
                                    <span class="choice-text">
                                        <strong>"Microsoft sign-in "<span class="badge">"Recommended"</span></strong>
                                        <span>{move || if saved_oauth.get().microsoft.is_some() {
                                            "Uses your saved Microsoft app — sign in right away."
                                        } else {
                                            "Use your own free Microsoft app registration. About 5 minutes, once. Works for Outlook.com, Hotmail and Microsoft 365."
                                        }}</span>
                                    </span>
                                    {icon("chevron-right")}
                                </button>
                                <button class="choice" disabled=move || busy.get() on:click=move |_| { advanced.set(false); go(Step::Manual); }>
                                    <span class="choice-ic">{icon("lock")}</span>
                                    <span class="choice-text">
                                        <strong>"Password"</strong>
                                        <span>"Only works where your organization still allows basic IMAP sign-in. Most Microsoft accounts need Microsoft sign-in."</span>
                                    </span>
                                    {icon("chevron-right")}
                                </button>
                            </div>
                        </section>
                    }.into_any(),

                    Step::GoogleGuide => {
                        let saved = saved_oauth.get().gmail;
                        if let (Some(saved_client), true) = (saved.clone(), use_saved_google.get()) {
                            let saved_id = saved_client.client_id.clone();
                            let saved_id_submit = saved_id.clone();
                            return view! {
                                <section class="ob-card">
                                    {logo("ob-logo")}
                                    <h1 tabindex="-1">"Connect with Google"</h1>
                                    <p class="ob-lead">"Your Google OAuth client is already saved. Enter any Gmail or Google Workspace address to connect it."</p>
                                    <div class="saved-oauth-pill">
                                        <svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-google"></use></svg>
                                        <div class="saved-oauth-meta">
                                            <span>"Saved OAuth client"</span>
                                            <code>{saved_id}</code>
                                        </div>
                                        <button type="button" class="btn ghost sm" disabled=move || busy.get() on:click=move |_| use_saved_google.set(false)>"Change"</button>
                                    </div>
                                    <form class="ob-form" on:submit=move |ev| {
                                        ev.prevent_default();
                                        if !email.get_untracked().contains('@') {
                                            error.set(Some("Enter the Gmail or Google Workspace address you're connecting.".into()));
                                            return;
                                        }
                                        create(AccountCredentials::GmailOauth {
                                            client_id: saved_id_submit.clone(),
                                            client_secret: String::new(),
                                            refresh_token: None,
                                        });
                                    } novalidate>
                                        <EmailField email />
                                        <button class="btn primary lg block" type="submit" disabled=move || busy.get()>
                                            <svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-google"></use></svg>
                                            {move || if busy.get() { "Opening Google…" } else { "Connect with Google" }}
                                        </button>
                                    </form>
                                    <p class="ob-fine">{icon("shield")}"Make sure your Google OAuth app is published (“In production”) so multiple Google accounts can sign in."</p>
                                </section>
                            }.into_any();
                        }
                        let has_saved = saved.is_some();
                        let redirect = format!("{}/api/oauth/gmail/callback", public_url.get_value());
                        view! {
                        <section class="ob-card wide">
                            {has_saved.then(|| view! {
                                <button type="button" class="btn ghost sm saved-back" disabled=move || busy.get() on:click=move |_| use_saved_google.set(true)>
                                    {icon("chevron-left")}"Use my saved Google OAuth client instead"
                                </button>
                            })}
                            <h1 tabindex="-1">"Create your Google OAuth client"</h1>
                            <p class="ob-lead">"Google lets you connect Gmail through your own private OAuth app. Follow these steps in the Google Cloud console, then come back to this tab. Once saved, you can reuse it for all your Google accounts."</p>
                            <ol class="guide">
                                <li>
                                    <h3>"Create a project"</h3>
                                    <p>"Open the Cloud console and create a new project."</p>
                                    <CopyField label="Project name" value="WireShock Mail".to_string() />
                                    <a class="btn sm" href="https://console.cloud.google.com/projectcreate" target="_blank" rel="noopener">"Open Cloud console"{icon("external")}</a>
                                </li>
                                <li>
                                    <h3>"Set up the consent screen"</h3>
                                    <p>"Go to "<b>"Google Auth Platform → Branding"</b>" and click "<b>"Get started"</b>". Use any app name, pick your own email as the support and developer contact, and choose "<b>"External"</b>" as the audience."</p>
                                    <CopyField label="App name" value="WireShock Mail".to_string() />
                                    <a class="btn sm" href="https://console.cloud.google.com/auth/branding" target="_blank" rel="noopener">"Open Branding"{icon("external")}</a>
                                </li>
                                <li>
                                    <h3>"Publish the app"</h3>
                                    <p>"In "<b>"Audience"</b>", click "<b>"Publish app"</b>" so the status reads "<b>"In production"</b>"."</p>
                                    <div class="callout warn">{icon("alert")}<div><b>"Don't skip this."</b>" Apps left in “Testing” have their access revoked by Google after 7 days, and you'd have to reconnect every week."</div></div>
                                    <div class="callout">{icon("shield")}<div>"When you connect, Google will say "<b>"“Google hasn't verified this app”"</b>". That's expected for a personal client: it's your own app and only you use it. Click "<b>"Advanced → Go to WireShock Mail (unsafe)"</b>" to continue."</div></div>
                                    <a class="btn sm" href="https://console.cloud.google.com/auth/audience" target="_blank" rel="noopener">"Open Audience"{icon("external")}</a>
                                </li>
                                <li>
                                    <h3>"Allow Gmail access"</h3>
                                    <p>"In "<b>"Data access"</b>", click "<b>"Add or remove scopes"</b>", paste this scope under “Manually add scopes”, then "<b>"Add to table → Update → Save"</b>"."</p>
                                    <CopyField label="Scope" value="https://mail.google.com/".to_string() />
                                    <a class="btn sm" href="https://console.cloud.google.com/auth/scopes" target="_blank" rel="noopener">"Open Data access"{icon("external")}</a>
                                </li>
                                <li>
                                    <h3>"Create the client"</h3>
                                    <p>"In "<b>"Clients"</b>", click "<b>"Create client"</b>", choose "<b>"Web application"</b>", and add this "<b>"Authorized redirect URI"</b>". Then click "<b>"Create"</b>"."</p>
                                    <CopyField label="Redirect URI" value=redirect.clone() />
                                    <a class="btn sm" href="https://console.cloud.google.com/auth/clients" target="_blank" rel="noopener">"Open Clients"{icon("external")}</a>
                                </li>
                                <li>
                                    <h3>"Paste your credentials"</h3>
                                    <p>"Google shows a Client ID and Client secret. Paste both here."</p>
                                    <form class="ob-form" on:submit=move |ev| {
                                        ev.prevent_default();
                                        if !email.get_untracked().contains('@') { error.set(Some("Enter the Gmail address you're connecting.".into())); return; }
                                        let (id, sec) = (client_id.get_untracked().trim().to_string(), client_secret.get_untracked().trim().to_string());
                                        if let Err(e) = validate_client(Provider::Gmail, &id, &sec) { error.set(Some(e)); return; }
                                        create(AccountCredentials::GmailOauth { client_id: id, client_secret: sec, refresh_token: None });
                                    } novalidate>
                                        <EmailField email />
                                        <label class="field"><span>"Client ID"</span>
                                            <input type="text" autocomplete="off" spellcheck="false" placeholder="1234-abc.apps.googleusercontent.com"
                                                prop:value=move || client_id.get() on:input=move |ev| client_id.set(event_target_value(&ev)) /></label>
                                        <label class="field"><span>"Client secret"</span>
                                            <input type="password" autocomplete="off" spellcheck="false" placeholder="GOCSPX-…"
                                                prop:value=move || client_secret.get() on:input=move |ev| client_secret.set(event_target_value(&ev)) /></label>
                                        <button class="btn primary lg block" type="submit" disabled=move || busy.get()>
                                            <svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-google"></use></svg>
                                            {move || if busy.get() { "Opening Google…" } else { "Connect with Google" }}
                                        </button>
                                    </form>
                                </li>
                            </ol>
                        </section>
                    }.into_any()},

                    Step::MicrosoftGuide => {
                        let saved = saved_oauth.get().microsoft;
                        if let (Some(saved_client), true) = (saved.clone(), use_saved_microsoft.get()) {
                            let saved_id = saved_client.client_id.clone();
                            let saved_id_submit = saved_id.clone();
                            let saved_tenant = saved_client.tenant.clone().unwrap_or_else(|| "common".into());
                            let saved_tenant_submit = saved_tenant.clone();
                            return view! {
                                <section class="ob-card">
                                    {logo("ob-logo")}
                                    <h1 tabindex="-1">"Connect with Microsoft"</h1>
                                    <p class="ob-lead">"Your Microsoft app registration is already saved. Enter any Outlook or Microsoft 365 address to connect it."</p>
                                    <div class="saved-oauth-pill">
                                        <svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-microsoft"></use></svg>
                                        <div class="saved-oauth-meta">
                                            <span>"Saved Microsoft app"</span>
                                            <code>{saved_id}</code>
                                        </div>
                                        <button type="button" class="btn ghost sm" disabled=move || busy.get() on:click=move |_| use_saved_microsoft.set(false)>"Change"</button>
                                    </div>
                                    <form class="ob-form" on:submit=move |ev| {
                                        ev.prevent_default();
                                        if !email.get_untracked().contains('@') {
                                            error.set(Some("Enter the Outlook or Microsoft 365 address you're connecting.".into()));
                                            return;
                                        }
                                        create(AccountCredentials::MicrosoftOauth {
                                            client_id: saved_id_submit.clone(),
                                            tenant: saved_tenant_submit.clone(),
                                            client_secret: None,
                                            refresh_token: None,
                                        });
                                    } novalidate>
                                        <EmailField email />
                                        <button class="btn primary lg block" type="submit" disabled=move || busy.get()>
                                            <svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-microsoft"></use></svg>
                                            {move || if busy.get() { "Opening Microsoft…" } else { "Connect with Microsoft" }}
                                        </button>
                                    </form>
                                </section>
                            }.into_any();
                        }
                        let has_saved = saved.is_some();
                        let redirect = format!("{}/api/oauth/microsoft/callback", public_url.get_value());
                        view! {
                        <section class="ob-card wide">
                            {has_saved.then(|| view! {
                                <button type="button" class="btn ghost sm saved-back" disabled=move || busy.get() on:click=move |_| use_saved_microsoft.set(true)>
                                    {icon("chevron-left")}"Use my saved Microsoft app instead"
                                </button>
                            })}
                            <h1 tabindex="-1">"Register your Microsoft app"</h1>
                            <p class="ob-lead">"Outlook.com, Hotmail and Microsoft 365 connect through your own free app registration. Follow these steps in the Microsoft Entra admin center, then come back to this tab."</p>
                            <ol class="guide">
                                <li>
                                    <h3>"Create an app registration"</h3>
                                    <p>"Sign in to the Entra admin center and open "<b>"App registrations → New registration"</b>". Give it a name and, under "<b>"Supported account types"</b>", choose "<b>"Accounts in any organizational directory and personal Microsoft accounts"</b>"."</p>
                                    <CopyField label="Name" value="WireShock Mail".to_string() />
                                    <p>"Under "<b>"Redirect URI"</b>", pick the platform "<b>"Web"</b>" and paste this address. Then click "<b>"Register"</b>"."</p>
                                    <CopyField label="Redirect URI" value=redirect.clone() />
                                    <a class="btn sm" href="https://entra.microsoft.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade" target="_blank" rel="noopener">"Open App registrations"{icon("external")}</a>
                                </li>
                                <li>
                                    <h3>"Add mail permissions"</h3>
                                    <p>"Open "<b>"API permissions → Add a permission → Microsoft Graph → Delegated permissions"</b>", search for each of these, tick it, then click "<b>"Add permissions"</b>"."</p>
                                    {["IMAP.AccessAsUser.All", "SMTP.Send", "offline_access", "User.Read"].into_iter().map(|p| view! { <CopyField label="Permission" value=p.to_string() /> }).collect_view()}
                                    <div class="callout">{icon("shield")}<div>"Work or school accounts: if your organization restricts apps, an administrator may need to click "<b>"Grant admin consent"</b>" on this page."</div></div>
                                </li>
                                <li>
                                    <h3>"Create a client secret"</h3>
                                    <p>"Open "<b>"Certificates & secrets → New client secret"</b>", add it, and copy the "<b>"Value"</b>" right away. Microsoft only shows it once."</p>
                                    <div class="callout">{icon("clock")}<div>"Secrets expire (up to 24 months). Set a reminder: when it expires, create a new one and reconnect the account."</div></div>
                                </li>
                                <li>
                                    <h3>"Paste your app details"</h3>
                                    <p>"On the app's "<b>"Overview"</b>" page, copy the "<b>"Application (client) ID"</b>". Leave the tenant as "<b>"common"</b>" unless your organization asks you to use its "<b>"Directory (tenant) ID"</b>"."</p>
                                    <form class="ob-form" on:submit=move |ev| {
                                        ev.prevent_default();
                                        if !email.get_untracked().contains('@') { error.set(Some("Enter the Outlook or Microsoft 365 address you're connecting.".into())); return; }
                                        let id = client_id.get_untracked().trim().to_string();
                                        let sec = client_secret.get_untracked().trim().to_string();
                                        if let Err(e) = validate_client(Provider::Outlook, &id, &sec) { error.set(Some(e)); return; }
                                        let t = tenant.get_untracked().trim().to_string();
                                        create(AccountCredentials::MicrosoftOauth { client_id: id, tenant: if t.is_empty() { "common".into() } else { t }, client_secret: Some(sec), refresh_token: None });
                                    } novalidate>
                                        <EmailField email />
                                        <label class="field"><span>"Application (client) ID"</span>
                                            <input type="text" autocomplete="off" spellcheck="false" placeholder="00000000-0000-0000-0000-000000000000"
                                                prop:value=move || client_id.get() on:input=move |ev| client_id.set(event_target_value(&ev)) /></label>
                                        <label class="field"><span>"Client secret value"</span>
                                            <input type="password" autocomplete="off" spellcheck="false"
                                                prop:value=move || client_secret.get() on:input=move |ev| client_secret.set(event_target_value(&ev)) /></label>
                                        <label class="field"><span>"Tenant"</span>
                                            <input type="text" autocomplete="off" spellcheck="false" placeholder="common"
                                                prop:value=move || tenant.get() on:input=move |ev| tenant.set(event_target_value(&ev)) /></label>
                                        <button class="btn primary lg block" type="submit" disabled=move || busy.get()>
                                            <svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-microsoft"></use></svg>
                                            {move || if busy.get() { "Opening Microsoft…" } else { "Connect with Microsoft" }}
                                        </button>
                                    </form>
                                </li>
                            </ol>
                        </section>
                    }.into_any()},

                    Step::Manual => view! {
                        <section class="ob-card">
                            <h1 tabindex="-1">{move || auto.get().map(|a| format!("Connect {}", provider_label(a.provider))).unwrap_or_else(|| "Connect via IMAP / POP3".into())}</h1>
                            <Show when=move || !email.with(|e| e.trim().is_empty()) && !show_manual_email.get()>
                                <p class="ob-lead">{move || email.get()}</p>
                            </Show>
                            {move || {
                                let is_gmail = auto.get().is_some_and(|a| a.provider == Provider::Gmail);
                                let note = auto.get().and_then(|a| a.note);
                                if is_gmail {
                                    Some(view! {
                                        <div class="callout gmail-app-pw-callout">
                                            {icon("key")}
                                            <div>
                                                <strong>"Fast 2-minute Gmail setup: "</strong>
                                                {note.unwrap_or_else(|| "Turn on 2-Step Verification on your Google account, create a 16-character App Password, and paste it below.".into())}
                                                <div class="callout-actions">
                                                    <a class="btn sm" href="https://myaccount.google.com/apppasswords" target="_blank" rel="noopener">
                                                        "Open Google App Passwords"{icon("external")}
                                                    </a>
                                                </div>
                                            </div>
                                        </div>
                                    }.into_any())
                                } else {
                                    note.map(|n| view! { <div class="callout">{icon("key")}<div>{n}</div></div> }.into_any())
                                }
                            }}
                            <form class="ob-form" on:submit=move |ev| { ev.prevent_default(); run_test(); } novalidate>
                                <fieldset class="ob-connection-fields" disabled=move || busy.get()>
                                <Show when=move || show_manual_email.get() || email.with(|email| email.trim().is_empty())>
                                    <EmailField email />
                                </Show>
                                <label class="field"><span>"Password or app password"</span>
                                    <input type="password" autocomplete="current-password" prop:value=move || password.get()
                                        on:input=move |ev| password.set(event_target_value(&ev)) /></label>
                                <button type="button" class="disclosure" aria-expanded=move || advanced.get().to_string() on:click=move |_| advanced.update(|a| *a = !*a)>
                                    {icon("server")}"Server settings"<span class="chev" class:open=move || advanced.get()>{icon("chevron-down")}</span>
                                </button>
                                <Show when=move || advanced.get()>
                                    <div class="adv">
                                        <div class="seg" role="group" aria-label="Incoming protocol">
                                            <button type="button" aria-pressed=move || (protocol.get() == Protocol::Imap).to_string() class:on=move || protocol.get() == Protocol::Imap on:click=move |_| apply_protocol(Protocol::Imap)>"IMAP"</button>
                                            <button type="button" aria-pressed=move || (protocol.get() == Protocol::Pop3).to_string() class:on=move || protocol.get() == Protocol::Pop3 on:click=move |_| apply_protocol(Protocol::Pop3)>"POP3"</button>
                                        </div>
                                        <ServerFields title="Incoming" form=incoming />
                                        <ServerFields title="Outgoing (SMTP)" form=outgoing />
                                        <label class="field"><span>"Username"</span>
                                            <input type="text" autocomplete="username" autocapitalize="off" spellcheck="false" prop:value=move || username.get() on:input=move |ev| username.set(event_target_value(&ev)) /></label>
                                    </div>
                                </Show>
                                </fieldset>
                                {move || test.get().map(|t| {
                                    let row = |ok: bool, label: &'static str, err: Option<String>| view! {
                                        <li class:ok=ok class:bad=!ok>
                                            {icon(if ok { "check" } else { "x" })}
                                            <span><b>{label}</b>{if ok { " connected".to_string() } else { format!(" — {}", err.unwrap_or_else(|| "failed".into())) }}</span>
                                        </li>
                                    };
                                    view! {
                                        <ul class="test-result" role="status">
                                            {row(t.incoming_ok, "Incoming", t.incoming_error.clone())}
                                            {row(t.outgoing_ok, "Outgoing", t.outgoing_error.clone())}
                                        </ul>
                                    }
                                })}
                                {move || {
                                    let retry_label = move || if busy.get() { "Testing connection…" } else if test.with(Option::is_some) { "Test again" } else { "Test connection" };
                                    match test.get().map(|t| test_verdict(&t)) {
                                        Some(TestVerdict::Ready) => view! {
                                            <button type="button" class="btn primary lg block" disabled=move || busy.get() on:click=move |_| add_tested()>{icon("check")}"Add account"</button>
                                        }.into_any(),
                                        // Mail can be read; sending cannot. Only add on an explicit choice.
                                        Some(TestVerdict::ReceiveOnly) => view! {
                                            <div class="callout warn" role="alert">{icon("alert")}<div>
                                                <b>"Sending isn't working with these settings."</b>
                                                " You can still add this mailbox to read mail, but replies and new messages will fail until the outgoing server or password is corrected."
                                            </div></div>
                                            <button type="button" class="btn primary lg block" disabled=move || busy.get() on:click=move |_| add_tested()>{icon("check")}"Add for receiving only"</button>
                                            <button type="submit" class="btn lg block" disabled=move || busy.get()>{retry_label}</button>
                                        }.into_any(),
                                        // Incoming failed: nothing is created. Offer a retry only.
                                        Some(TestVerdict::Blocked) => view! {
                                            <div class="callout warn" role="alert">{icon("alert")}<div>
                                                <b>"This mailbox wasn't added."</b>
                                                " We couldn't sign in to the incoming server. Check the password and server settings, then test again. If the error mentions a timeout or a busy server, wait a minute and retry."
                                            </div></div>
                                            <button type="submit" class="btn primary lg block" disabled=move || busy.get()>{retry_label}</button>
                                        }.into_any(),
                                        None => view! {
                                            <button type="submit" class="btn primary lg block" disabled=move || busy.get()>{retry_label}</button>
                                        }.into_any(),
                                    }
                                }}
                            </form>
                        </section>
                    }.into_any(),

                    Step::Notify => {
                        let ios_hint = js::is_ios() && !js::is_standalone();
                        view! {
                        <section class="ob-card">
                            <div class="ob-success">{icon("check")}</div>
                            <h1 tabindex="-1">{move || if receive_only.get() { "Added for receiving only" } else { "You're connected" }}</h1>
                            <p class="ob-lead">{move || if receive_only.get() {
                                "We’re pulling in your recent mail now. Sending isn’t working with these settings, so replies and new messages will fail until the outgoing server or password is corrected."
                            } else {
                                "We’re pulling in your recent mail now. You can set these preferences before heading to your inbox."
                            }}</p>
                            <Show when=move || (first_run || (connected.get().is_some() && app.accounts.with(|accounts| accounts.len() <= 1))) && app.server_info.with(|info| info.as_ref().is_some_and(|i| i.open_tracking_available))>
                                <div class="set-card ob-mail-preferences">
                                    <super::settings::OpenTrackingPreference onboarding=true />
                                </div>
                            </Show>
                            {if ios_hint {
                                view! {
                                    <div class="callout">{icon("share")}<div>"On iPhone and iPad, notifications work once WireShock is on your Home Screen. Tap "<b>"Share"</b>", then "<b>"Add to Home Screen"</b>", and open it from there."</div></div>
                                    <button class="btn primary lg block" on:click=move |_| finish()>"Go to inbox"</button>
                                }.into_any()
                            } else {
                                view! {
                                    <div class="notify-pitch">
                                        <div>{icon("bell")}<span><b>"All new mail"</b>" is the default. You can change it for each account in Settings."</span></div>
                                    </div>
                                    {move || if notify_state.get() == "granted" {
                                        view! { <p class="ok-line">{icon("check")}"Notifications are on."</p> }.into_any()
                                    } else if notify_state.get() == "denied" {
                                        view! { <p class="muted">"Notifications are blocked in your browser settings. You can turn them on there later."</p> }.into_any()
                                    } else {
                                        view! { <button class="btn primary lg block" disabled=move || busy.get() on:click=move |_| {
                                            pending.set(Some("Waiting for notification permission…"));
                                            spawn_local(async move {
                                                match enable_push(app).await {
                                                    Ok(true) => { notify_state.set("granted".into()); app.toast_ok("Notifications enabled"); }
                                                    Ok(false) => notify_state.set(js::notif_permission()),
                                                    Err(e) => app.toast_err(e),
                                                }
                                                pending.set(None);
                                            });
                                        }>{icon("bell")}"Turn on notifications"</button> }.into_any()
                                    }}
                                    <button class="btn lg block" disabled=move || busy.get() on:click=move |_| finish()>{move || if notify_state.get() == "granted" { "Go to inbox" } else { "Not now" }}</button>
                                }.into_any()
                            }}
                        </section>
                    }.into_any()},
                }}}}
                <Show when=move || error.get().is_some()>
                    <p id="onboard-error" class="form-error" role="alert" tabindex="-1">{icon("alert")}{move || error.get().unwrap_or_default()}</p>
                </Show>
            </div>
        </main>
    }
}

fn validate_client(provider: Provider, id: &str, secret: &str) -> Result<(), String> {
    match provider {
        Provider::Gmail => {
            if !id.ends_with(".apps.googleusercontent.com") {
                return Err("That doesn't look like a Google Client ID (it ends in .apps.googleusercontent.com).".into());
            }
            if secret.len() < 10 {
                return Err("Paste the Client secret too.".into());
            }
        }
        _ => {
            let ok = id.len() == 36 && id.chars().enumerate().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() });
            if !ok {
                return Err("That doesn't look like an Application (client) ID. It's a GUID like 1a2b3c4d-1234-5678-9abc-1234567890ab, on the app's Overview page.".into());
            }
            if secret.len() < 10 {
                return Err("Paste the client secret Value too (from Certificates & secrets).".into());
            }
        }
    }
    Ok(())
}

/// Email field shown in the OAuth guides (prefilled from the first step).
#[component]
fn EmailField(email: Touched<String>) -> impl IntoView {
    view! {
        <label class="field"><span>"Email address"</span>
            <input type="email" inputmode="email" autocomplete="email" placeholder="you@example.com"
                prop:value=move || email.get() on:input=move |ev| email.set(event_target_value(&ev)) /></label>
    }
}

#[component]
fn ServerFields(title: &'static str, form: ServerForm) -> impl IntoView {
    view! {
        <fieldset class="server">
            <legend>{title}</legend>
            <div class="server-grid">
                <label class="field host"><span>"Server"</span>
                    <input type="text" autocapitalize="off" spellcheck="false" placeholder="imap.example.com" prop:value=move || form.host.get() on:input=move |ev| form.host.set(event_target_value(&ev)) /></label>
                <label class="field port"><span>"Port"</span>
                    <input type="number" inputmode="numeric" prop:value=move || form.port.get() on:input=move |ev| form.port.set(event_target_value(&ev)) /></label>
                <label class="field sec"><span>"Security"</span>
                    <select on:change=move |ev| form.security.set(parse_security(&event_target_value(&ev))) prop:value=move || security_str(form.security.get())>
                        <option value="tls">"SSL/TLS"</option>
                        <option value="starttls">"STARTTLS"</option>
                        <option value="none">"None (unsafe)"</option>
                    </select></label>
            </div>
        </fieldset>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(incoming_ok: bool, outgoing_ok: bool) -> TestAccountResult {
        TestAccountResult {
            incoming_ok,
            outgoing_ok,
            incoming_error: (!incoming_ok).then(|| "synthetic incoming failure".into()),
            outgoing_error: (!outgoing_ok).then(|| "synthetic outgoing failure".into()),
        }
    }

    /// Run a test to completion with no edits in between.
    fn run(g: &mut TestGate, r: TestAccountResult) -> bool {
        let t = g.begin();
        g.finish(t, r)
    }

    #[test]
    fn success_allows_a_normal_add() {
        let mut g = TestGate::default();
        assert_eq!(g.decision(), AddDecision::NeedsTest);
        assert!(run(&mut g, res(true, true)));
        assert_eq!(g.decision(), AddDecision::Add);
    }

    #[test]
    fn incoming_failure_blocks_creation() {
        let mut g = TestGate::default();
        run(&mut g, res(false, true));
        assert_eq!(g.decision(), AddDecision::Blocked);
        assert_eq!(test_verdict(&res(false, true)), TestVerdict::Blocked);
    }

    #[test]
    fn both_failing_blocks_creation() {
        let mut g = TestGate::default();
        run(&mut g, res(false, false));
        assert_eq!(g.decision(), AddDecision::Blocked);
    }

    #[test]
    fn outgoing_only_failure_is_receive_only_never_a_plain_add() {
        let mut g = TestGate::default();
        run(&mut g, res(true, false));
        assert_eq!(g.decision(), AddDecision::AddReceiveOnly);
        assert_ne!(g.decision(), AddDecision::Add);
    }

    #[test]
    fn retry_after_failure_replaces_the_result() {
        let mut g = TestGate::default();
        run(&mut g, res(false, false));
        assert_eq!(g.decision(), AddDecision::Blocked);
        // Starting a retry clears the old verdict immediately.
        let t = g.begin();
        assert_eq!(g.decision(), AddDecision::NeedsTest);
        assert!(g.finish(t, res(true, true)));
        assert_eq!(g.decision(), AddDecision::Add);
    }

    #[test]
    fn any_edit_invalidates_a_stored_pass() {
        let mut g = TestGate::default();
        run(&mut g, res(true, true));
        g.touch();
        assert_eq!(g.decision(), AddDecision::NeedsTest);
        assert!(g.result().is_none());
    }

    #[test]
    fn change_then_revert_still_invalidates() {
        let mut g = TestGate::default();
        run(&mut g, res(true, true));
        g.touch(); // edit
        g.touch(); // revert to the tested value
        assert_eq!(g.decision(), AddDecision::NeedsTest);
    }

    #[test]
    fn pending_success_cannot_validate_edited_input() {
        let mut g = TestGate::default();
        let t = g.begin();
        g.touch(); // user edits while the request is in flight
        assert!(!g.finish(t, res(true, true)));
        assert_eq!(g.decision(), AddDecision::NeedsTest);
    }

    #[test]
    fn pending_success_cannot_validate_after_change_and_revert() {
        let mut g = TestGate::default();
        let t = g.begin();
        g.touch();
        g.touch();
        assert!(!g.finish(t, res(true, true)));
        assert_eq!(g.decision(), AddDecision::NeedsTest);
    }

    #[test]
    fn stale_errors_are_ignored_but_current_ones_apply() {
        let mut g = TestGate::default();
        let stale = g.begin();
        g.touch();
        assert!(
            !g.is_current(stale),
            "error for edited input must be ignored"
        );
        let fresh = g.begin();
        assert!(g.is_current(fresh));
        assert!(!g.is_latest(stale) && g.is_latest(fresh));
    }

    #[test]
    fn superseded_test_cannot_override_or_own_pending_state() {
        let mut g = TestGate::default();
        let first = g.begin();
        let second = g.begin();
        assert!(
            !g.is_latest(first),
            "an older response must not clear pending state"
        );
        assert!(g.finish(second, res(true, true)));
        // The older response arrives last and is dropped.
        assert!(!g.finish(first, res(false, false)));
        assert_eq!(g.decision(), AddDecision::Add);
    }

    #[test]
    fn blocked_decision_stays_blocked_until_retested() {
        let mut g = TestGate::default();
        run(&mut g, res(false, true));
        // Repeated clicks cannot turn a failure into an add.
        for _ in 0..3 {
            assert_eq!(g.decision(), AddDecision::Blocked);
        }
    }
    /// Runs the production `view_state` helper inside a render effect, with a plan-limit memo that
    /// depends on the step like `at_account_limit` does. Returns how many times the effect re-ran
    /// after the step changed, and the last step it saw.
    fn view_after_step_change() -> (u32, Option<Step>) {
        use any_spawner::Executor;
        use leptos::reactive::effect::RenderEffect;
        use leptos::reactive::owner::Owner;
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::{Arc, Mutex};
        let _ = Executor::init_futures_executor();
        let owner = Owner::new();
        owner.set();
        let route = RwSignal::new(Step::Email);
        let accounts = RwSignal::new(vec![1u8]);
        let usage = RwSignal::new(Some(2u32));
        let limit_hit = RwSignal::new(false);
        let step = Memo::new(move |_| route.get());
        let at_limit = Memo::new(move |_| {
            if matches!(step.get(), Step::Notify) {
                return false;
            }
            if limit_hit.get() {
                return true;
            }
            let count = accounts.with(|a| a.len() as u32);
            usage.with(|u| u.is_some_and(|max| count >= max))
        });
        let runs = Arc::new(AtomicU32::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (counter, seen_in_effect) = (runs.clone(), seen.clone());
        let _effect = RenderEffect::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            seen_in_effect
                .lock()
                .unwrap()
                .push(view_state(step, at_limit).0);
        });
        Executor::poll_local();
        let before = runs.load(Ordering::SeqCst);
        route.set(Step::Manual);
        Executor::poll_local();
        let reruns = runs.load(Ordering::SeqCst) - before;
        let last = seen.lock().unwrap().last().copied();
        (reruns, last)
    }

    /// Regression for the second-mailbox stall: the view must re-run, and see the new step, when
    /// the step changes while an account already exists.
    #[test]
    fn view_reruns_and_sees_new_step_with_an_existing_account() {
        let (reruns, last) = view_after_step_change();
        assert_eq!(reruns, 1);
        assert_eq!(last, Some(Step::Manual));
    }
}
