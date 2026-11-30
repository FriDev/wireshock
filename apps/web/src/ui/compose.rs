//! Compose sheet: From picker, recipient chips with suggestions, rich text,
//! attachments, autosaved drafts, undo send and scheduled send.
use super::{dot, icon};
use crate::js;
use crate::state::*;
use crate::sync::{self, LocalDraft};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::collections::HashMap;
use std::time::Duration;
use wasm_bindgen::JsCast;
use wireshock_types::*;

pub fn parse_addr(s: &str) -> Option<Address> {
    let s = s.trim().trim_matches(|c| c == ',' || c == ';').trim();
    if s.is_empty() {
        return None;
    }
    let (name, email) = match (s.rfind('<'), s.rfind('>')) {
        (Some(a), Some(b)) if b > a => {
            let n = s[..a].trim().trim_matches('"').trim();
            (if n.is_empty() { None } else { Some(n.to_string()) }, s[a + 1..b].trim().to_string())
        }
        _ => (None, s.to_string()),
    };
    let valid = {
        let mut parts = email.split('@');
        let local = parts.next().unwrap_or("");
        let domain = parts.next().unwrap_or("");
        parts.next().is_none() && !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.') && !email.contains(' ')
    };
    valid.then_some(Address { name, email })
}

fn contacts(app: App) -> Vec<Address> {
    let own: Vec<String> = app.accounts.with_untracked(|a| a.iter().map(|x| x.email.to_lowercase()).collect());
    let mut freq: HashMap<String, (Address, u32)> = HashMap::new();
    app.messages.with_untracked(|m| {
        for x in m.values() {
            let w_from = if x.category == Category::People { 2 } else { 0 };
            let mut add = |a: &Address, w: u32| {
                if w == 0 {
                    return;
                }
                let k = a.email.to_lowercase();
                if own.contains(&k) || k.starts_with("no-reply") || k.starts_with("noreply") || k.starts_with("notifications@") {
                    return;
                }
                let e = freq.entry(k).or_insert_with(|| (a.clone(), 0));
                e.1 += w;
                if e.0.name.is_none() && a.name.is_some() {
                    e.0.name = a.name.clone();
                }
            };
            add(&x.from, w_from);
            for a in x.to.iter().chain(x.cc.iter()) {
                add(a, 1);
            }
        }
    });
    let mut v: Vec<(Address, u32)> = freq.into_values().collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.1));
    v.into_iter().map(|x| x.0).take(500).collect()
}

#[component]
fn AddrField(
    label: &'static str,
    list: RwSignal<Vec<Address>>,
    book: StoredValue<Vec<Address>>,
    #[prop(optional)] autofocus: bool,
    #[prop(optional)] trailing: Option<AnyView>,
) -> impl IntoView {
    let text = RwSignal::new(String::new());
    let sel = RwSignal::new(0usize);
    let focused = RwSignal::new(false);
    let input = NodeRef::<html::Input>::new();
    let suggestions = Memo::new(move |_| {
        let t = text.get().trim().to_lowercase();
        if t.is_empty() {
            return vec![];
        }
        let chosen: Vec<String> = list.with(|l| l.iter().map(|a| a.email.to_lowercase()).collect());
        book.with_value(|b| {
            b.iter()
                .filter(|a| !chosen.contains(&a.email.to_lowercase()))
                .filter(|a| a.email.to_lowercase().contains(&t) || a.name.as_deref().unwrap_or("").to_lowercase().contains(&t))
                .take(6)
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let commit = move || {
        let t = text.get_untracked();
        let mut rest = String::new();
        for part in t.split([',', ';']) {
            if part.trim().is_empty() {
                continue;
            }
            match parse_addr(part) {
                Some(a) => list.update(|l| {
                    if !l.iter().any(|x| x.email.eq_ignore_ascii_case(&a.email)) {
                        l.push(a)
                    }
                }),
                None => rest = part.trim().to_string(),
            }
        }
        text.set(rest);
    };
    let pick = move |a: Address| {
        list.update(|l| l.push(a));
        text.set(String::new());
        sel.set(0);
        if let Some(i) = input.get_untracked() {
            let _ = i.focus();
        }
    };
    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        let k = ev.key();
        let n = suggestions.with_untracked(|s| s.len());
        match k.as_str() {
            "ArrowDown" if n > 0 => {
                ev.prevent_default();
                sel.update(|s| *s = (*s + 1) % n);
            }
            "ArrowUp" if n > 0 => {
                ev.prevent_default();
                sel.update(|s| *s = (*s + n - 1) % n);
            }
            "Enter" | "Tab" if n > 0 && !text.get_untracked().trim().is_empty() => {
                ev.prevent_default();
                let a = suggestions.with_untracked(|s| s.get(sel.get_untracked()).cloned());
                if let Some(a) = a {
                    pick(a);
                }
            }
            "Enter" | "," | ";" => {
                if !text.get_untracked().trim().is_empty() {
                    ev.prevent_default();
                    commit();
                }
            }
            "Backspace" if text.get_untracked().is_empty() => {
                list.update(|l| {
                    l.pop();
                });
            }
            _ => {}
        }
    };
    let id = format!("addr-{}", label.to_lowercase());
    let id2 = id.clone();
    view! {
        <div class="field-row addr" on:click=move |_| if let Some(i) = input.get_untracked() { let _ = i.focus(); }>
            <label for=id.clone()>{label}</label>
            <div class="chips">
                <For each={move || list.get().into_iter().enumerate().collect::<Vec<_>>()} key=|(i, a)| format!("{i}{}", a.email) let:entry>
                    {
                        let (i, a) = entry;
                        let shown = display_name(&a);
                        view! {
                            <span class="chip addr-chip" title=a.email.clone()>
                                <span>{shown}</span>
                                <button type="button" aria-label=format!("Remove {}", a.email) on:click=move |ev| { ev.stop_propagation(); list.update(|l| { if i < l.len() { l.remove(i); } }); }>{icon("x")}</button>
                            </span>
                        }
                    }
                </For>
                <input node_ref=input id=id2 type="email" multiple autocomplete="off" autocapitalize="off" spellcheck="false"
                    autofocus=autofocus
                    role="combobox" aria-expanded=move || (!suggestions.get().is_empty() && focused.get()).to_string() aria-autocomplete="list"
                    prop:value=move || text.get()
                    on:input=move |ev| { text.set(event_target_value(&ev)); sel.set(0); }
                    on:keydown=on_key
                    on:focus=move |_| focused.set(true)
                    on:blur=move |_| { set_timeout(move || { focused.set(false); }, Duration::from_millis(150)); commit(); } />
            </div>
            {trailing}
            <Show when=move || focused.get() && !suggestions.get().is_empty()>
                <ul class="suggest" role="listbox">
                    {move || suggestions.get().into_iter().enumerate().map(|(i, a)| {
                        let a2 = a.clone();
                        view! {
                            <li role="option" aria-selected=move || (sel.get() == i).to_string() class:sel=move || sel.get() == i
                                on:mousedown=move |ev| { ev.prevent_default(); pick(a2.clone()); }>
                                <super::Avatar addr=a.clone() size=28 />
                                <span class="sug-name">{display_name(&a)}</span>
                                <span class="sug-email">{a.email.clone()}</span>
                            </li>
                        }
                    }).collect_view()}
                </ul>
            </Show>
        </div>
    }
}

#[component]
pub fn Compose(init: ComposeInit) -> impl IntoView {
    let app = app();
    let accounts = app.accounts.get_untracked();
    let default_acc = init
        .account_id
        .clone()
        .or_else(|| match app.route.get_untracked() {
            crate::router::Route::Mail { mailbox: crate::router::Mailbox::Account(a), .. } => Some(a),
            _ => None,
        })
        .or_else(|| accounts.first().map(|a| a.id.clone()));
    let from = RwSignal::new(default_acc.clone().unwrap_or_default());
    let to = RwSignal::new(init.to.clone());
    let cc = RwSignal::new(init.cc.clone());
    let bcc = RwSignal::new(init.bcc.clone());
    let show_cc = RwSignal::new(!init.cc.is_empty() || !init.bcc.is_empty());
    let subject = RwSignal::new(init.subject.clone());
    let attachments = RwSignal::new(init.attachments.clone());
    let attaching = RwSignal::new(0u32);
    let schedule_open = RwSignal::new(false);
    let custom_when = RwSignal::new(String::new());
    let draft_id = init.draft_id.clone().unwrap_or_else(js::random_id);
    let draft_id = StoredValue::new(draft_id);
    let editor = NodeRef::<html::Div>::new();
    let book = StoredValue::new(contacts(app));
    let dirty = StoredValue::new(false);
    let save_timer = StoredValue::new(None::<TimeoutHandle>);
    let saved = RwSignal::new(false);
    let reply_to_id = init.reply_to_id;
    let forward_of_id = init.forward_of_id;
    let mode = init.mode.clone();
    let mode_sv = StoredValue::new(mode.clone());
    let title = match mode {
        ComposeMode::New => "New message",
        ComposeMode::Reply => "Reply",
        ComposeMode::ReplyAll => "Reply all",
        ComposeMode::Forward => "Forward",
    };

    let signature_html = move |acc_id: &str| -> String {
        app.account(acc_id)
            .and_then(|a| a.signature)
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!("<div class=\"ws-sig\">-- <br>{}</div>", sync::html_escape(&s).replace('\n', "<br>")))
            .unwrap_or_default()
    };

    // Initial editor content.
    let initial_html = {
        let mut h = String::new();
        h.push_str(if init.html.is_empty() { "<div><br></div>" } else { &init.html });
        if init.draft_id.is_none() {
            let sig = signature_html(&from.get_untracked());
            if !sig.is_empty() {
                h.push_str("<div><br></div>");
                h.push_str(&sig);
            }
        }
        if !init.quote_html.is_empty() {
            h.push_str("<div><br></div><div class=\"ws-quote\">");
            h.push_str(&init.quote_html);
            h.push_str("</div>");
        }
        h
    };
    Effect::new(move |done: Option<bool>| {
        if done == Some(true) {
            return true;
        }
        let Some(el) = editor.get() else { return false };
        el.set_inner_html(&initial_html);
        if to.get_untracked().is_empty() {
            js::focus_el("#addr-to");
        } else {
            let _ = el.focus();
        }
        true
    });

    let html_now = move || editor.get_untracked().map(|e| e.inner_html()).unwrap_or_default();
    let text_now = move || editor.get_untracked().map(|e| e.inner_text()).unwrap_or_default();

    let save_draft = move || {
        let d = LocalDraft {
            id: draft_id.get_value(),
            account_id: Some(from.get_untracked()),
            to: to.get_untracked(),
            cc: cc.get_untracked(),
            bcc: bcc.get_untracked(),
            subject: subject.get_untracked(),
            html: html_now(),
            reply_to_id,
            forward_of_id,
            updated_at: js::now(),
        };
        spawn_local(async move {
            sync::draft_put(&d).await;
            saved.set(true);
        });
    };
    let touch = move || {
        dirty.set_value(true);
        saved.set(false);
        if let Some(h) = save_timer.get_value() {
            h.clear();
        }
        save_timer.set_value(set_timeout_with_handle(save_draft, Duration::from_millis(1200)).ok());
    };
    Effect::new(move |first: Option<()>| {
        to.track();
        cc.track();
        bcc.track();
        subject.track();
        from.track();
        if first.is_some() {
            touch();
        }
    });

    let snapshot = move || ComposeInit {
        mode: mode_sv.get_value(),
        account_id: Some(from.get_untracked()),
        to: to.get_untracked(),
        cc: cc.get_untracked(),
        bcc: bcc.get_untracked(),
        subject: subject.get_untracked(),
        html: html_now(),
        quote_html: String::new(),
        reply_to_id,
        forward_of_id,
        draft_id: Some(draft_id.get_value()),
        attachments: attachments.get_untracked(),
    };

    let close = move |keep: bool| {
        if let Some(h) = save_timer.get_value() {
            h.clear();
        }
        let has_content = !to.get_untracked().is_empty() || !subject.get_untracked().trim().is_empty() || !text_now().trim().is_empty();
        if keep && dirty.get_value() && has_content {
            save_draft();
            app.toast("Draft saved on this device");
        } else if !keep {
            let id = draft_id.get_value();
            spawn_local(async move { sync::draft_delete(&id).await });
        }
        app.compose.set(None);
    };

    let do_send = move |send_at: Option<i64>| {
        if to.get_untracked().is_empty() && cc.get_untracked().is_empty() && bcc.get_untracked().is_empty() {
            app.toast_err("Add at least one recipient.");
            js::focus_el("#addr-to");
            return;
        }
        if from.get_untracked().is_empty() {
            app.toast_err("Add an account before sending.");
            return;
        }
        if attaching.get_untracked() > 0 {
            app.toast("Hang on — still attaching files.");
            return;
        }
        let html = html_now();
        let req = SendRequest {
            client_op_id: js::random_id(),
            account_id: from.get_untracked(),
            to: to.get_untracked(),
            cc: cc.get_untracked(),
            bcc: bcc.get_untracked(),
            subject: subject.get_untracked(),
            text: text_now(),
            html: Some(html),
            reply_to_id,
            forward_of_id,
            attachments: attachments.get_untracked(),
            send_at,
        };
        let snap = snapshot();
        if let Some(h) = save_timer.get_value() {
            h.clear();
        }
        let draft = draft_id.get_value();
        app.compose.set(None);
        let secs = app.settings.with_untracked(|s| s.undo_send_seconds);
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let c2 = cancelled.clone();
        let go = move || {
            if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let req = req.clone();
            let draft = draft.clone();
            spawn_local(async move {
                sync::draft_delete(&draft).await;
                sync::enqueue_send(app, req).await;
            });
        };
        let label = match send_at {
            Some(t) => format!("Scheduled for {}", js::fmt_full(t as f64)),
            None => "Sending…".into(),
        };
        if secs == 0 {
            go();
            return;
        }
        app.toast_action(label, "Undo", secs * 1000, move || {
            c2.store(true, std::sync::atomic::Ordering::Relaxed);
            app.compose.set(Some(snap.clone()));
        });
        set_timeout(go, Duration::from_millis(secs as u64 * 1000));
    };

    let on_files = move |ev: leptos::ev::Event| {
        let Some(input) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) else { return };
        let Some(files) = input.files() else { return };
        for i in 0..files.length() {
            let Some(f) = files.get(i) else { continue };
            if f.size() > 25.0 * 1024.0 * 1024.0 {
                app.toast_err(format!("{} is larger than 25 MB.", f.name()));
                continue;
            }
            attaching.update(|a| *a += 1);
            spawn_local(async move {
                if let Ok(v) = js::file_to_base64(&f).await {
                    let mime = f.type_();
                    attachments.update(|a| {
                        a.push(OutgoingAttachment {
                            filename: f.name(),
                            mime_type: if mime.is_empty() { "application/octet-stream".into() } else { mime },
                            data: v.as_string().unwrap_or_default(),
                        })
                    });
                }
                attaching.update(|a| *a -= 1);
            });
        }
        input.set_value("");
    };

    let fmt = move |cmd: &'static str| {
        move |ev: leptos::ev::MouseEvent| {
            ev.prevent_default();
            if cmd == "createLink" {
                let url = web_sys::window().and_then(|w| w.prompt_with_message("Link URL").ok().flatten()).unwrap_or_default();
                if !url.trim().is_empty() {
                    let u = if url.contains("://") || url.starts_with("mailto:") { url } else { format!("https://{url}") };
                    js::exec_format("createLink", Some(u));
                }
            } else if cmd == "blockquote" {
                js::exec_format("formatBlock", Some("blockquote".into()));
            } else {
                js::exec_format(cmd, None);
            }
            touch();
        }
    };

    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        if (ev.meta_key() || ev.ctrl_key()) && ev.key() == "Enter" {
            ev.prevent_default();
            do_send(None);
        } else if ev.key() == "Escape" {
            ev.prevent_default();
            close(true);
        }
    };

    let total_size = Memo::new(move |_| attachments.with(|a| a.iter().map(|x| x.data.len() * 3 / 4).sum::<usize>()));
    let multi = accounts.len() > 1;

    view! {
        <div class="compose-layer" on:keydown=on_key>
            <div class="compose" role="dialog" aria-modal="true" aria-label=title>
                <header class="compose-head">
                    <button class="btn ghost only-mobile" on:click=move |_| close(true)>"Cancel"</button>
                    <h2>{title}</h2>
                    <span class="saved" aria-live="polite">{move || if saved.get() { "Saved" } else { "" }}</span>
                    <button class="icon-btn hide-mobile" aria-label="Close and keep draft" title="Close (Esc)" on:click=move |_| close(true)>{icon("x")}</button>
                    <button class="btn primary sm only-mobile" on:click=move |_| do_send(None)>{icon("send")}"Send"</button>
                </header>
                <div class="compose-fields">
                    {multi.then(|| view! {
                        <div class="field-row">
                            <label for="compose-from">"From"</label>
                            <span class="from-dot">{move || dot(app.account(&from.get()).map(|a| a.color).unwrap_or_default())}</span>
                            <select id="compose-from" class="from-select" on:change=move |ev| {
                                let old = from.get_untracked();
                                let new = event_target_value(&ev);
                                // Swap signature if it's still the untouched default.
                                let (o, n) = (signature_html(&old), signature_html(&new));
                                if let Some(el) = editor.get_untracked() {
                                    if !o.is_empty() {
                                        let h = el.inner_html();
                                        if h.contains(&o) { el.set_inner_html(&h.replacen(&o, &n, 1)); }
                                    }
                                }
                                from.set(new);
                            }>
                                {accounts.iter().map(|a| {
                                    let sel = Some(a.id.clone()) == default_acc;
                                    view! { <option value=a.id.clone() selected=sel>{format!("{} <{}>", a.display_name, a.email)}</option> }
                                }).collect_view()}
                            </select>
                        </div>
                    })}
                    <AddrField label="To" list=to book autofocus=true trailing=view! {
                        <Show when=move || !show_cc.get()>
                            <button type="button" class="link sm cc-toggle" on:click=move |ev| { ev.stop_propagation(); show_cc.set(true); }>"Cc/Bcc"</button>
                        </Show>
                    }.into_any() />
                    <Show when=move || show_cc.get()>
                        <AddrField label="Cc" list=cc book />
                        <AddrField label="Bcc" list=bcc book />
                    </Show>
                    <div class="field-row">
                        <label for="compose-subject" class="sr-only">"Subject"</label>
                        <input id="compose-subject" class="subject" type="text" placeholder="Subject" prop:value=move || subject.get()
                            on:input=move |ev| subject.set(event_target_value(&ev)) />
                    </div>
                </div>
                <div class="editor" node_ref=editor contenteditable="true" role="textbox" aria-multiline="true" aria-label="Message body"
                     on:input=move |_| touch() spellcheck="true"></div>
                <Show when={move || !attachments.get().is_empty() || attaching.get() > 0}>
                    <ul class="compose-atts">
                        {move || attachments.get().into_iter().enumerate().map(|(i, a)| view! {
                            <li class="chip att-chip">
                                {icon("paperclip")}<span>{a.filename.clone()}</span><span class="muted">{fmt_size((a.data.len() * 3 / 4) as u32)}</span>
                                <button type="button" aria-label=format!("Remove {}", a.filename) on:click=move |_| attachments.update(|l| { l.remove(i); })>{icon("x")}</button>
                            </li>
                        }).collect_view()}
                        <Show when={move || attaching.get() > 0}><li class="chip muted">"Attaching…"</li></Show>
                        <Show when={move || total_size.get() > 20 * 1024 * 1024}><li class="chip warn">"Large message — some servers reject over 25 MB"</li></Show>
                    </ul>
                </Show>
                <footer class="compose-foot">
                    <div class="fmt" role="toolbar" aria-label="Formatting">
                        <button type="button" class="icon-btn sm" aria-label="Bold" title="Bold (Ctrl+B)" on:mousedown=fmt("bold")>{icon("bold")}</button>
                        <button type="button" class="icon-btn sm" aria-label="Italic" title="Italic (Ctrl+I)" on:mousedown=fmt("italic")>{icon("italic")}</button>
                        <button type="button" class="icon-btn sm hide-mobile" aria-label="Underline" on:mousedown=fmt("underline")>{icon("underline")}</button>
                        <button type="button" class="icon-btn sm" aria-label="Bulleted list" on:mousedown=fmt("insertUnorderedList")>{icon("list")}</button>
                        <button type="button" class="icon-btn sm hide-mobile" aria-label="Quote" on:mousedown=fmt("blockquote")>{icon("quote")}</button>
                        <button type="button" class="icon-btn sm" aria-label="Insert link" on:mousedown=fmt("createLink")>{icon("link")}</button>
                        <button type="button" class="icon-btn sm hide-mobile" aria-label="Clear formatting" on:mousedown=fmt("removeFormat")>{icon("eraser")}</button>
                        <label class="icon-btn sm" aria-label="Attach files" title="Attach files">
                            {icon("paperclip")}
                            <input type="file" multiple class="sr-only" on:change=on_files />
                        </label>
                    </div>
                    <div class="send-group">
                        <button type="button" class="icon-btn sm" aria-label="Discard draft" title="Discard" on:click=move |_| close(false)>{icon("trash")}</button>
                        <div class="split">
                            <button class="btn primary send-btn hide-mobile" on:click=move |_| do_send(None) title="Send (Ctrl+Enter)">{icon("send")}"Send"</button>
                            <button class="btn primary split-more" aria-label="Schedule send" aria-haspopup="menu" aria-expanded=move || schedule_open.get().to_string()
                                on:click=move |_| schedule_open.update(|s| *s = !*s)>{icon("schedule")}</button>
                            <Show when=move || schedule_open.get()>
                                <div class="menu schedule-menu" role="menu">
                                    <div class="menu-title">"Schedule send"</div>
                                    <button role="menuitem" on:click=move |_| do_send(Some(js::local_at(1, 8, 0) as i64))>"Tomorrow morning"<span class="muted">"8:00"</span></button>
                                    <button role="menuitem" on:click=move |_| do_send(Some(js::local_at(1, 13, 0) as i64))>"Tomorrow afternoon"<span class="muted">"13:00"</span></button>
                                    <button role="menuitem" on:click=move |_| {
                                        let wd = js::local_parts(js::now()).get(5).copied().unwrap_or(1);
                                        let days = ((8 - wd) % 7).max(1);
                                        do_send(Some(js::local_at(days, 8, 0) as i64));
                                    }>"Monday morning"<span class="muted">"8:00"</span></button>
                                    <div class="menu-custom">
                                        <input type="datetime-local" aria-label="Custom send time" on:input=move |ev| custom_when.set(event_target_value(&ev)) />
                                        <button class="btn sm" on:click=move |_| {
                                            let t = js::parse_local_input(&custom_when.get_untracked());
                                            if t > js::now() { do_send(Some(t as i64)); } else { app.toast_err("Pick a time in the future."); }
                                        }>"Schedule"</button>
                                    </div>
                                </div>
                            </Show>
                        </div>
                    </div>
                </footer>
            </div>
        </div>
    }
}

/// Wrapper that mounts the compose sheet when `app.compose` is set.
#[component]
pub fn ComposeHost() -> impl IntoView {
    let app = app();
    view! {
        {move || app.compose.get().map(|init| view! { <Compose init /> })}
    }
}
