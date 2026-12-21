//! Sign in / sign up: passkeys, emailed 6-digit code (or link), Google.
//! Invite links (`#/signup?invite=…`) prefill the invite code.
use super::{icon, logo};
use crate::api::{self, ApiErr};
use crate::js;
use crate::router::Route;
use crate::state::*;
use crate::sync;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wireshock_types::*;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    SignIn,
    SignUp,
    /// Email sent: enter the 6-digit code (or click the link).
    CodeSent,
}

fn passkey_error(e: &wasm_bindgen::JsValue) -> String {
    match js::err_name(e).as_str() {
        "NotAllowedError" | "AbortError" => "The passkey request was cancelled or timed out.".into(),
        "InvalidStateError" => "This device already has a passkey for that account. Try signing in instead.".into(),
        "SecurityError" => "Passkeys aren't available on this address. Use an email code instead.".into(),
        "NotSupportedError" => "This browser doesn't support passkeys. Use an email code instead.".into(),
        _ => js::err_msg(e),
    }
}

/// Friendly text for signup-policy errors (also used for `#/login?error=`).
fn policy_message(code: &str, fallback: &str) -> String {
    match code {
        "setup_code_required" => "Enter the setup code printed by the WireShock installer.".into(),
        "invalid_invite" => "That invite code isn't valid anymore. It may have expired or already been used. Ask for a new one.".into(),
        "invite_required" if fallback.contains("invalid") || fallback.contains("expired") || fallback.contains("used") => {
            "That invite code isn't valid anymore. It may have expired or already been used. Ask for a new one.".into()
        }
        "invite_required" => "This server is invite-only. Enter the invite code from your invite link.".into(),
        "signups_closed" => "This server isn't accepting new accounts. Ask its administrator to add you.".into(),
        "link_expired" => "That sign-in link has expired or was already used. Request a new one.".into(),
        "link_invalid" => "That sign-in link isn't valid. Request a new one.".into(),
        "rate_limited" => "Too many attempts. Wait a few minutes and try again.".into(),
        _ => fallback.to_string(),
    }
}

fn api_error(e: ApiErr) -> String {
    policy_message(e.code(), &e.message())
}

async fn finish_sign_in(app: App, s: SessionInfo) {
    if let Some(u) = s.user {
        sync::use_session(app, u).await;
        app.server_info.update(|info| if let Some(info) = info {
            info.setup_required = false;
            info.setup_code_required = false;
        });
    }
}

#[component]
pub fn AuthScreen() -> impl IntoView {
    let app = app();
    let setup = move || app.server_info.with(|info| info.as_ref().is_some_and(|i| i.setup_required));
    let setup_code_required = move || app.server_info.with(|info| info.as_ref().is_some_and(|i| i.setup_code_required));
    let mode = RwSignal::new(if setup() { Mode::SignUp } else { Mode::SignIn });
    let email = RwSignal::new(String::new());
    let name = RwSignal::new(String::new());
    let code = RwSignal::new(String::new());
    let pending = RwSignal::new(None::<&'static str>);
    let busy = Signal::derive(move || pending.get().is_some());
    let error = RwSignal::new(None::<String>);
    let dev = RwSignal::new(None::<(Option<String>, Option<String>)>);
    let invite = RwSignal::new(String::new());
    let from = RwSignal::new(Mode::SignIn);
    let code_for = RwSignal::new(None::<String>);
    // Invite links (`#/signup?invite=`) and server redirects after a failed
    // link / Google sign-in (`#/login?error=`), also on in-page navigation.
    Effect::new(move |_| match app.route.get() {
        Route::Signup(code) => {
            error.set(None);
            invite.set(code.unwrap_or_default());
            mode.set(Mode::SignUp);
        }
        Route::Login(e) => {
            error.set(e.map(|e| policy_message(&e, "Sign-in didn't complete. Please try again.")));
            mode.set(if setup() { Mode::SignUp } else { Mode::SignIn });
        }
        Route::SignInCode if code_for.with_untracked(Option::is_some) => {
            email.set(code_for.get_untracked().unwrap_or_default());
            error.set(None);
            mode.set(Mode::CodeSent);
            request_animation_frame(|| js::focus_el("#auth-code"));
        }
        Route::SignInCode => crate::router::replace(&Route::Login(None)),
        _ => {
            error.set(None);
            mode.set(if setup() { Mode::SignUp } else { Mode::SignIn });
        }
    });
    let methods = app.methods;
    let demo = app.demo;
    let signups = move || app.server_info.with(|i| i.as_ref().map(|i| i.signups.clone()).unwrap_or_else(|| "open".into()));
    let invite_only = move || signups() == "invite";
    let closed = move || signups() == "closed";
    let invite_code = move || Some(invite.get_untracked().trim().to_string()).filter(|c| !c.is_empty());

    let passkey_login = move |_| {
        if busy.get_untracked() { return; }
        error.set(None);
        pending.set(Some("Waiting for your passkey…"));
        spawn_local(async move {
            let res: Result<(), String> = async {
                let opts: PasskeyOptions = api::post("/api/auth/passkey/login/options", &serde_json::json!({})).await.map_err(api_error)?;
                let cred = if demo.get_untracked() {
                    serde_json::json!({"demo": true})
                } else {
                    let pk = serde_json::to_string(&opts.public_key).unwrap_or_default();
                    let c = js::passkey_get(&pk).await.map_err(|e| passkey_error(&e))?;
                    serde_json::from_str(&c.as_string().unwrap_or_default()).unwrap_or_default()
                };
                let s: SessionInfo = api::post("/api/auth/passkey/login/finish", &PasskeyFinish { challenge_id: opts.challenge_id, credential: cred })
                    .await
                    .map_err(api_error)?;
                finish_sign_in(app, s).await;
                Ok(())
            }
            .await;
            if let Err(e) = res {
                error.set(Some(e));
            }
            pending.set(None);
        });
    };

    let check_signup = move |em: &str| -> bool {
        if !em.contains('@') {
            error.set(Some("Enter the email address you'd like to use.".into()));
            js::focus_el("#auth-email");
            return false;
        }
        if setup_code_required() && invite_code().is_none() {
            error.set(Some("Enter the setup code printed by the installer.".into()));
            js::focus_el("#setup-code");
            return false;
        }
        true
    };

    let passkey_signup = move || {
        error.set(None);
        let em = email.get_untracked().trim().to_string();
        if !check_signup(&em) {
            return;
        }
        pending.set(Some("Creating your passkey…"));
        spawn_local(async move {
            let res: Result<(), String> = async {
                let nm = name.get_untracked().trim().to_string();
                let req = PasskeySignupRequest { email: em, name: if nm.is_empty() { None } else { Some(nm) }, invite_code: invite_code() };
                let opts: PasskeyOptions = api::post("/api/auth/passkey/signup/options", &req).await.map_err(api_error)?;
                let cred = if demo.get_untracked() {
                    serde_json::json!({"demo": true})
                } else {
                    let pk = serde_json::to_string(&opts.public_key).unwrap_or_default();
                    let c = js::passkey_create(&pk).await.map_err(|e| passkey_error(&e))?;
                    serde_json::from_str(&c.as_string().unwrap_or_default()).unwrap_or_default()
                };
                let s: SessionInfo = api::post("/api/auth/passkey/signup/finish", &PasskeyFinish { challenge_id: opts.challenge_id, credential: cred })
                    .await
                    .map_err(api_error)?;
                finish_sign_in(app, s).await;
                Ok(())
            }
            .await;
            if let Err(e) = res {
                error.set(Some(e));
            }
            pending.set(None);
        });
    };

    let send_email = move || {
        if busy.get_untracked() { return; }
        error.set(None);
        let request_route = app.route.get_untracked();
        let em = email.get_untracked().trim().to_string();
        let requested_from = match mode.get_untracked() {
            Mode::CodeSent => from.get_untracked(),
            current => current,
        };
        let signup = requested_from == Mode::SignUp;
        if signup && !check_signup(&em) {
            return;
        }
        if !em.contains('@') {
            error.set(Some("Enter your email address to get a sign-in code.".into()));
            js::focus_el("#auth-email");
            return;
        }
        pending.set(Some("Sending a code…"));
        spawn_local(async move {
            match api::post::<_, serde_json::Value>("/api/auth/magic-link", &MagicLinkRequest { email: em.clone(), invite_code: invite_code() }).await {
                Ok(v) => {
                    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
                    let (l, c) = (s("dev_link"), s("dev_code"));
                    dev.set(if l.is_some() || c.is_some() { Some((l, c)) } else { None });
                    code.set(String::new());
                    from.set(requested_from);
                    code_for.set(Some(em));
                    if app.route.get_untracked() == request_route {
                        app.navigate(Route::SignInCode);
                    }
                    if request_route == Route::SignInCode {
                        request_animation_frame(|| js::focus_el("#auth-code"));
                    }
                }
                Err(e) => error.set(Some(api_error(e))),
            }
            pending.set(None);
        });
    };

    let verify_code = move || {
        let c: String = code.get_untracked().chars().filter(|c| c.is_ascii_digit()).collect();
        if c.len() != 6 {
            error.set(Some("Enter the 6-digit code from the email.".into()));
            return;
        }
        if busy.get_untracked() {
            return;
        }
        error.set(None);
        pending.set(Some("Signing in…"));
        let em = email.get_untracked().trim().to_string();
        spawn_local(async move {
            match api::post::<_, SessionInfo>("/api/auth/email-code/verify", &EmailCodeVerify { email: em, code: c }).await {
                Ok(s) if s.user.is_some() => finish_sign_in(app, s).await,
                Ok(_) => error.set(Some("That code didn't work. Check it and try again.".into())),
                Err(e) => {
                    error.set(Some(match e.code() {
                        "bad_request" | "auth_failed" | "not_found" | "unauthorized" => "That code is wrong or has expired. Check the latest email, or request a new code.".into(),
                        _ => api_error(e),
                    }));
                    js::focus_el("#auth-code");
                }
            }
            pending.set(None);
        });
    };

    let on_code_input = move |ev: leptos::ev::Event| {
        let digits: String = event_target_value(&ev).chars().filter(|c| c.is_ascii_digit()).take(6).collect();
        code.set(digits.clone());
        if digits.len() == 6 {
            verify_code();
        }
    };

    let on_submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() { return; }
        match mode.get_untracked() {
            Mode::SignUp if !methods.get_untracked().magic_link && methods.get_untracked().passkey && js::passkey_supported() => passkey_signup(),
            Mode::CodeSent => verify_code(),
            _ => send_email(),
        }
    };

    let switch = move |to: Mode| {
        if busy.get_untracked() { return; }
        error.set(None);
        let target = match to {
            Mode::SignUp => Route::Signup(invite_code()),
            _ => Route::Login(None),
        };
        if mode.get_untracked() == Mode::CodeSent {
            crate::router::back_or_replace(target);
        } else {
            app.navigate(target);
        }
    };

    let setup_address = move || app.server_info.with(|info| info.as_ref().map(|i| i.public_url.clone()).unwrap_or_default());
    let setup_origin_matches = move || web_sys::window()
        .and_then(|window| window.location().origin().ok())
        .is_some_and(|origin| origin == setup_address());

    let google_href = move || match invite.get().trim() {
        c if !c.is_empty() && mode.get() == Mode::SignUp => format!("/api/auth/google/start?invite={}", api::enc(c)),
        _ => "/api/auth/google/start".to_string(),
    };

    view! {
        <main class="auth" class:instance-setup=setup>
            <Show when=setup>
                <div class="setup-brand">
                    <div class="setup-brand-inner">
                        <div class="setup-lockup">
                            {logo("setup-logo")}
                            <span>"WireShock"</span>
                        </div>
                        <div class="setup-brand-story">
                            <p class="setup-brand-headline">"Every inbox. One fast place."</p>
                            <ul class="setup-brand-features">
                                <li>
                                    {icon("server")}
                                    <div><strong>"Your own server"</strong><span>"Keep your mail cache and settings on hardware you control."</span></div>
                                </li>
                                <li>
                                    {icon("inbox")}
                                    <div><strong>"One inbox for all your accounts"</strong><span>"Connect your mailboxes and read them together."</span></div>
                                </li>
                            </ul>
                        </div>
                    </div>
                </div>
            </Show>
            <div class="auth-card" class:setup-content=setup>
                <Show when=move || !setup()><div class="auth-brand">
                    {logo("auth-logo")}
                    <span class="auth-word">"WireShock"</span>
                    {move || app.instance_name().map(|n| view! { <span class="auth-instance" title="This WireShock server">{n}</span> })}
                </div></Show>
                {move || match mode.get() {
                    Mode::CodeSent => view! {
                        <div class="auth-sent">
                            <div class="auth-sent-ic">{icon("mail")}</div>
                            <h1>"Check your inbox"</h1>
                            <p>"We sent a 6-digit code to "<strong>{email.get()}</strong>". Enter it below, or click the link in the same email. Both expire in 15 minutes."</p>
                            <form class="auth-form code-form" on:submit=on_submit novalidate>
                                <label class="field">
                                    <span class="sr-only">"Sign-in code"</span>
                                    <input id="auth-code" class="code-input" type="text" inputmode="numeric" pattern="[0-9]*" autocomplete="one-time-code"
                                        maxlength="6" placeholder="000000" aria-label="6-digit sign-in code"
                                        readonly=move || busy.get() prop:value=move || code.get() on:input=on_code_input />
                                </label>
                                <button class="btn primary lg block" type="submit" disabled=move || busy.get() || code.get().len() != 6>
                                    {move || if pending.get() == Some("Signing in…") { "Signing in…" } else { "Sign in" }}
                                </button>
                            </form>
                            <Show when=move || error.get().is_some()>
                                <p class="form-error" role="alert">{icon("alert")}{move || error.get().unwrap_or_default()}</p>
                            </Show>
                            {move || dev.get().map(|(l, c)| view! {
                                <div class="dev-link">
                                    <span>"Development mode — no mailer configured."</span>
                                    {c.map(|c| view! { <span>"Code: "<strong class="mono">{c}</strong></span> })}
                                    {l.map(|l| view! { <a class="btn" href=l>"Open sign-in link"</a> })}
                                </div>
                            })}
                            <div class="auth-sent-actions">
                                <button class="link" disabled=move || busy.get() on:click=move |_| send_email()>{move || if pending.get() == Some("Sending a code…") { "Sending…" } else { "Send a new code" }}</button>
                                <button class="btn ghost" disabled=move || busy.get() on:click=move |_| switch(from.get_untracked())>{icon("chevron-left")}"Use a different method"</button>
                            </div>
                        </div>
                    }.into_any(),
                    _ if setup() => {
                        let origin_matches = setup_origin_matches();
                        let methods = methods.get();
                        let passkey = methods.passkey && js::passkey_supported();
                        let email_available = methods.magic_link;
                        let can_signup = origin_matches && (email_available || passkey);
                        view! {
                            <h1 id="setup-title" class="auth-title">"Set up WireShock"</h1>
                            <p class="auth-sub">"Create the administrator account for this server. Once you’re signed in, you can connect your first mailbox."</p>
                            {(!origin_matches).then(|| view! {
                                <p class="form-error" role="alert">"Open WireShock at its configured address to finish setup: "<strong>{setup_address()}</strong></p>
                            })}
                            {(origin_matches && !can_signup).then(|| view! {
                                <p class="form-error" role="alert">"Open this page in a browser that supports passkeys. If you’re connecting remotely, use HTTPS or a localhost tunnel."</p>
                            })}
                            {can_signup.then(|| view! {
                                <form class="auth-form setup-form" on:submit=on_submit>
                                    {setup_code_required().then(|| view! {
                                        <label class="field">
                                            <span id="setup-code-label">"Setup code"</span>
                                            <input id="setup-code" type="password" autocomplete="off" spellcheck="false"
                                                aria-labelledby="setup-code-label" aria-describedby="setup-code-help" required
                                                prop:value=move || invite.get() on:input=move |ev| invite.set(event_target_value(&ev)) />
                                            <small id="setup-code-help">"Use the code printed in the terminal on your server."</small>
                                        </label>
                                    })}
                                    {(!email_available).then(|| view! {
                                        <label class="field">
                                            <span>"Name "<small>"(optional)"</small></span>
                                            <input type="text" autocomplete="name" maxlength="80"
                                                prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev)) />
                                        </label>
                                    })}
                                    <label class="field">
                                        <span>"Administrator email"</span>
                                        <input id="auth-email" type="email" inputmode="email" autocomplete="email" required
                                            prop:value=move || email.get() on:input=move |ev| email.set(event_target_value(&ev)) />
                                    </label>
                                    <Show when=move || error.get().is_some()>
                                        <p class="form-error" role="alert">{icon("alert")}{move || error.get().unwrap_or_default()}</p>
                                    </Show>
                                    <button class="btn primary lg block" type="submit" disabled=move || busy.get()>
                                        {icon(if email_available { "mail" } else { "key" })}
                                        {move || if busy.get() { if email_available { "Sending verification code…" } else { "Continue in your browser…" } } else if email_available {
                                            "Email me a verification code"
                                        } else { "Create administrator passkey" }}
                                    </button>
                                    {(!email_available).then(|| view! {
                                        <p class="setup-help">"Use your device or password manager to save the passkey you’ll sign in with."</p>
                                    })}
                                </form>
                            })}
                        }.into_any()
                    }
                    m => {
                        let signup = m == Mode::SignUp;
                        let pk = methods.get().passkey && js::passkey_supported();
                        view! {
                            <h1 class="auth-title">{if signup { "Create your account" } else { "Email at the speed of thought." }}</h1>
                            <p class="auth-sub">{if signup {
                                // Describe only the actions the form below actually shows:
                                // Google, an emailed code (preferred when enabled), or a passkey
                                // (only offered when emailed codes are off).
                                let email = methods.get().magic_link;
                                let google = methods.get().google;
                                match (email, pk, google) {
                                    (true, _, true) => "Continue with Google, or we'll email you a code to confirm.",
                                    (true, _, false) => "All your inboxes, one calm place. We'll email you a code to confirm.",
                                    (false, true, true) => "Use a passkey or Google. No password to remember.",
                                    (false, true, false) => "One passkey, all your inboxes. No password to remember.",
                                    (false, false, true) => "Continue with Google to get started.",
                                    // Passkeys are enabled on the server but this browser can't use them.
                                    (false, false, false) if methods.get().passkey => "This browser doesn't support passkeys. Open WireShock in a browser that does.",
                                    (false, false, false) => "Sign-up isn't available here right now.",
                                }
                            } else {
                                "Every inbox you have, in one fast, calm place. Sign in to continue."
                            }}</p>
                            {(signup && !invite.get_untracked().is_empty()).then(|| view! {
                                <div class="callout">{icon("sparkles")}<div>"You've been invited. Finish creating your account below."</div></div>
                            })}
                            {(!signup && (pk || demo.get())).then(|| view! {
                                <button class="btn primary lg block" disabled=move || busy.get() on:click=passkey_login>{icon("key")}"Sign in with a passkey"</button>
                            })}
                            {methods.get().google.then(|| view! {
                                <a class="btn lg block google" href=google_href rel="external">
                                    <svg class="i-raw" aria-hidden="true" viewBox="0 0 24 24"><use href="#i-google"></use></svg>"Continue with Google"
                                </a>
                            })}
                            {((!signup && (pk || demo.get())) || methods.get().google).then(|| view! { <div class="divider"><span>"or"</span></div> })}
                            <form class="auth-form" on:submit=on_submit novalidate>
                                {signup.then(|| view! {
                                    <label class="field">
                                        <span>"Your name"</span>
                                        <input type="text" autocomplete="name" placeholder="Alex Rivera" prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev)) />
                                    </label>
                                })}
                                {(signup && (invite_only() || !invite.get_untracked().is_empty())).then(|| view! {
                                    <label class="field">
                                        <span>"Invite code"</span>
                                        <input id="auth-invite" type="text" autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="From the person who runs this server"
                                            prop:value=move || invite.get() on:input=move |ev| invite.set(event_target_value(&ev)) />
                                    </label>
                                })}
                                <label class="field">
                                    <span>"Email"</span>
                                    <input id="auth-email" type="email" inputmode="email" autocomplete="username webauthn" placeholder="you@example.com" required
                                        prop:value=move || email.get() on:input=move |ev| email.set(event_target_value(&ev)) />
                                </label>
                                {if signup && pk && !methods.get().magic_link {
                                    view! { <button class="btn primary lg block" type="submit" disabled=move || busy.get()>{icon("key")}"Create account with a passkey"</button> }.into_any()
                                } else if signup && methods.get().magic_link {
                                    view! { <button class="btn primary lg block" type="submit" disabled=move || busy.get()>{icon("mail")}"Email me a code"</button> }.into_any()
                                } else if methods.get().magic_link {
                                    view! { <button class="btn lg block" class:primary=move || !pk && !methods.get().google type="submit" disabled=move || busy.get()>{icon("mail")}{move || if pending.get() == Some("Sending a code…") { "Sending…" } else { "Email me a sign-in code" }}</button> }.into_any()
                                } else {
                                    ().into_any()
                                }}
                            </form>
                            <Show when=move || error.get().is_some()>
                                <p class="form-error" role="alert">{icon("alert")}{move || error.get().unwrap_or_default()}</p>
                            </Show>
                            {if closed() && !signup {
                                view! { <p class="auth-switch">"New accounts on this server are created by its administrator."</p> }.into_any()
                            } else {
                                view! {
                                    <p class="auth-switch">
                                        {if signup { "Already have an account? " } else if invite_only() { "Have an invite? " } else { "New here? " }}
                                        <button class="link" disabled=move || busy.get() on:click=move |_| switch(if signup { Mode::SignIn } else { Mode::SignUp })>
                                            {if signup { "Sign in" } else { "Create an account" }}
                                        </button>
                                    </p>
                                }.into_any()
                            }}
                        }.into_any()
                    }
                }}
                <div class="auth-progress" role="status">
                    {move || pending.get().map(|label| view! { <super::ai_reply::FlowLoading label /> })}
                </div>
            </div>
            <Show when=move || !setup()><footer class="auth-foot">
                <p>{icon("lock")}"Free, fast, and private. We never sell or read your mail."</p>
                {js::is_android_wrapper().then(|| view! {
                    <button class="link" type="button" on:click=move |_| js::open_android_connection()>"Connection settings"</button>
                })}
                <Show when=move || !demo.get()>
                    <a class="link" href="/?demo">"Try the demo"</a>
                </Show>
            </footer></Show>
        </main>
    }
}
