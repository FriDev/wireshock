//! Compose sheet: From picker, recipient chips with suggestions, rich text,
//! attachments (click & drag-and-drop), signature switcher, synced drafts,
//! minimize bar, undo send and scheduled send.
use super::{dot, icon};
use crate::js;
use crate::router::{self, Panel, Route};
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
        parts.next().is_none()
            && !local.is_empty()
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
            && !email.contains(' ')
    };
    valid.then_some(Address { name, email })
}

/// Open the composer immediately, then load the saved draft into it.
pub fn open_compose_draft(app: App, id: MessageId) {
    if sync::hidden_drafts(app).contains(&id) {
        return;
    }
    let key = format!("draft-{id}");
    if app.location.with_untracked(|location| location.compose_id() == Some(key.as_str())) {
        router::set_compose_minimized(false);
    } else {
        router::open_compose(key);
    }
}

async fn load_compose(app: App, key: &str) -> Result<ComposeInit, String> {
    if let Some(draft) = sync::draft_get(key).await {
        if sync::draft_is_sending(app, &draft.id) {
            return Err("This message is already being sent.".into());
        }
        return Ok(draft.into());
    }
    // If this draft synced during an earlier edit, use its replacement ID.
    let message = web_sys::window().and_then(|window| window.session_storage().ok().flatten())
        .and_then(|storage| storage.get_item(&format!("ws-compose:{key}")).ok().flatten())
        .and_then(|id| id.parse().ok())
        .or_else(|| key.strip_prefix("draft-").and_then(|id| id.parse().ok()));
    let Some(id) = message else { return Ok(ComposeInit::blank()) };
    if sync::hidden_drafts(app).contains(&id) {
        return Err("This message is already being sent.".into());
    }
    if let Some(draft) = sync::drafts_all().await.into_iter().find(|draft| draft.draft_message_id == Some(id)) {
        return Ok(draft.into());
    }
    let detail = sync::load_body(app, id).await.map_err(|error| error.message())?;
    let m = detail.summary;
    if !m.flags.draft && app.folder_role(m.folder_id) != FolderRole::Drafts {
        return Err("This message is no longer a draft.".into());
    }
    let mut init = ComposeInit::blank();
    init.account_id = Some(m.account_id);
    init.to = m.to;
    init.cc = m.cc;
    init.bcc = detail.bcc;
    init.subject = m.subject;
    init.draft_message_id = Some(id);
    init.html = match detail.html {
        Some(html) if !html.trim().is_empty() => sanitize_rich_html(&html),
        _ => sync::html_escape(detail.text.as_deref().unwrap_or(&m.snippet)).replace('\n', "<br>"),
    };
    Ok(init)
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

fn commit_addr_text(text: RwSignal<String>, list: RwSignal<Vec<Address>>) -> Option<String> {
    let t = text.get_untracked();
    if t.trim().is_empty() {
        return None;
    }
    let mut bad: Option<String> = None;
    for part in t.split([',', ';']) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        match parse_addr(p) {
            Some(a) => list.update(|l| {
                if !l.iter().any(|x| x.email.eq_ignore_ascii_case(&a.email)) {
                    l.push(a);
                }
            }),
            None => bad = Some(p.to_string()),
        }
    }
    text.set(bad.clone().unwrap_or_default());
    bad
}

#[component]
fn AddrField(
    label: &'static str,
    list: RwSignal<Vec<Address>>,
    text: RwSignal<String>,
    book: StoredValue<Vec<Address>>,
    #[prop(optional)] autofocus: bool,
    #[prop(optional)] trailing: Option<AnyView>,
) -> impl IntoView {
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
        let _ = commit_addr_text(text, list);
    };
    let pick = move |a: Address| {
        list.update(|l| {
            if !l.iter().any(|x| x.email.eq_ignore_ascii_case(&a.email)) {
                l.push(a);
            }
        });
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
                        let shown = a.name.as_deref()
                            .map(|name| name.trim().trim_matches('"').trim())
                            .filter(|name| !name.is_empty())
                            .unwrap_or(&a.email)
                            .to_owned();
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum DraftStatus {
    Idle,
    Saving,
    SavedLocal,
    Synced,
}

/// Replace, insert, or remove the `.ws-sig` signature element inside `editor`.
fn apply_signature_to_editor(el: &web_sys::HtmlDivElement, sig_raw: Option<&str>) {
    let existing = el.query_selector(".ws-sig").ok().flatten();
    let inner = sig_raw.map(signature_body_html).unwrap_or_default();
    if inner.is_empty() {
        if let Some(node) = existing {
            node.remove();
        }
        return;
    }
    if let Some(node) = existing {
        node.set_inner_html(&inner);
        return;
    }
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
    let Ok(div) = doc.create_element("div") else { return };
    let _ = div.set_attribute("class", "ws-sig");
    div.set_inner_html(&inner);
    let spacer = doc.create_element("div").ok();
    if let Some(sp) = &spacer {
        sp.set_inner_html("<br>");
    }
    if let Ok(Some(quote)) = el.query_selector(".ws-quote") {
        if let Some(sp) = spacer {
            let _ = el.insert_before(&sp, Some(&quote));
        }
        let _ = el.insert_before(&div, Some(&quote));
    } else {
        if let Some(sp) = spacer {
            let _ = el.append_child(&sp);
        }
        let _ = el.append_child(&div);
    }
}

#[component]
pub fn Compose(init: ComposeInit) -> impl IntoView {
    js::init_compose_viewport();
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
    let to_text = RwSignal::new(String::new());
    let cc_text = RwSignal::new(String::new());
    let bcc_text = RwSignal::new(String::new());
    let show_cc = RwSignal::new(!init.cc.is_empty() || !init.bcc.is_empty());
    let subject = RwSignal::new(init.subject.clone());
    let attachments = RwSignal::new(init.attachments.clone());
    let attaching = RwSignal::new(0u32);
    let schedule_open = Signal::derive(move || app.location.with(|location| location.panels.contains(&Panel::ScheduleSend)));
    let tracking = RwSignal::new(init.track_open);
    let tracking_available = move || app.server_info.with(|info| {
        info.as_ref().is_some_and(|info| info.open_tracking_available)
    }) && app.role_folder(&from.get(), FolderRole::Sent).is_some();
    let track_message = move || tracking.get().unwrap_or_else(|| app.settings.with(|s| s.track_sent_opens));
    let sig_menu_open = RwSignal::new(false);
    let link_open = RwSignal::new(false);
    let link_url = RwSignal::new(String::new());
    let dragging = RwSignal::new(false);
    let resumed = init.draft_message_id.is_some() || init.draft_id.is_some();
    let custom_when = RwSignal::new(String::new());
    let draft_id = init.draft_id.clone().or_else(|| app.location.with_untracked(|location| {
        location.compose_id().filter(|id| !id.is_empty()).map(str::to_string)
    })).unwrap_or_else(js::random_id);
    let draft_id = StoredValue::new(draft_id);
    let server_draft_id = RwSignal::new(init.draft_message_id);
    let syncing_draft = StoredValue::new(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let submitting = StoredValue::new(false);
    let editor = NodeRef::<html::Div>::new();
    let book = StoredValue::new(contacts(app));
    let dirty = StoredValue::new(false);
    let save_timer = StoredValue::new(None::<TimeoutHandle>);
    let sync_timer = StoredValue::new(None::<TimeoutHandle>);
    let status = RwSignal::new(if init.draft_message_id.is_some() { DraftStatus::Synced } else { DraftStatus::Idle });
    let ai_open = RwSignal::new(false);
    let ai_mounted = RwSignal::new(false);
    let fullscreen = Signal::derive(move || app.location.with(|location| location.panels.contains(&Panel::ComposeFullscreen)));
    let panel = NodeRef::<html::Div>::new();
    let phone_layout = || web_sys::window()
        .and_then(|w| w.match_media("(max-width: 767px)").ok().flatten())
        .is_some_and(|query| query.matches());
    let phone = RwSignal::new(phone_layout());
    let resize = window_event_listener(leptos::ev::resize, move |_| phone.set(phone_layout()));
    on_cleanup(move || resize.remove());
    let modal = Memo::new(move |_| fullscreen.get() || phone.get());
    super::overlays::restore_focus_on_cleanup();
    let ai_toggle = NodeRef::<html::Button>::new();
    let reply_to_id = init.reply_to_id;
    let forward_of_id = init.forward_of_id;
    let mode = init.mode.clone();
    let mode_sv = StoredValue::new(mode.clone());
    let title = match mode {
        ComposeMode::New => if init.draft_message_id.is_some() || init.draft_id.is_some() { "Draft" } else { "New message" },
        ComposeMode::Reply => "Reply",
        ComposeMode::ReplyAll => "Reply all",
        ComposeMode::Forward => "Forward",
    };

    let account_sig = move |acc_id: &str| -> Option<String> {
        app.account(acc_id).and_then(|a| a.signature).filter(|s| !s.trim().is_empty())
    };
    let active_sig_acc = RwSignal::new(
        if init.draft_id.is_none() && init.draft_message_id.is_none() {
            account_sig(&from.get_untracked()).map(|_| from.get_untracked())
        } else {
            None
        },
    );

    // Initial editor content.
    let initial_html = {
        let mut h = String::new();
        h.push_str(if init.html.is_empty() { "<div><br></div>" } else { &init.html });
        if init.draft_id.is_none() && init.draft_message_id.is_none() {
            if let Some(sig) = account_sig(&from.get_untracked()) {
                let block = signature_block_html(&sig);
                if !block.is_empty() {
                    h.push_str("<div><br></div>");
                    h.push_str(&block);
                }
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
        el.set_inner_html(&sanitize_rich_html(&initial_html));
        if to.get_untracked().is_empty() {
            js::focus_el("#addr-to");
        } else {
            let _ = el.focus();
        }
        true
    });

    let html_now = move || editor.get_untracked().map(|e| e.inner_html()).unwrap_or_default();
    let text_now = move || editor.get_untracked().map(|e| e.inner_text()).unwrap_or_default();
    let has_content = move || {
        !to.get_untracked().is_empty()
            || !cc.get_untracked().is_empty()
            || !bcc.get_untracked().is_empty()
            || !to_text.get_untracked().trim().is_empty()
            || !subject.get_untracked().trim().is_empty()
            || !attachments.get_untracked().is_empty()
            || !text_now().trim().is_empty()
    };

    let save_local = move || {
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
            draft_message_id: server_draft_id.get_untracked(),
            attachments: attachments.get_untracked(),
            track_open: tracking.get_untracked(),
            updated_at: js::now(),
        };
        spawn_local(async move {
            sync::draft_put(&d).await;
            sync::refresh_local_drafts_count(app).await;
            if status.try_get_untracked().is_some_and(|current| current != DraftStatus::Synced) {
                status.try_set(DraftStatus::SavedLocal);
            }
        });
    };

    let sync_draft_remote = move |toast_on_done: bool| {
        if !app.online.get_untracked() || !has_content() || syncing_draft.with_value(|saving| saving.load(std::sync::atomic::Ordering::Relaxed)) {
            return;
        }
        let acc_id = from.get_untracked();
        if acc_id.is_empty() {
            return;
        }
        if app.account(&acc_id).is_some_and(|a| a.protocol != Protocol::Imap) {
            return;
        }
        let saving = syncing_draft.get_value();
        saving.store(true, std::sync::atomic::Ordering::Relaxed);
        status.set(DraftStatus::Saving);
        let req = SaveDraftRequest {
            client_op_id: js::random_id(),
            account_id: acc_id,
            to: to.get_untracked(),
            cc: cc.get_untracked(),
            bcc: bcc.get_untracked(),
            subject: subject.get_untracked(),
            text: text_now(),
            html: Some(html_now()),
            reply_to_id,
            forward_of_id,
            attachments: attachments.get_untracked(),
            replace_message_id: server_draft_id.get_untracked(),
        };
        let local_id = draft_id.get_value();
        spawn_local(async move {
            let res = sync::save_server_draft(app, req, &local_id).await;
            match res {
                Ok(msg) => {
                    server_draft_id.try_set(Some(msg.id));
                    // Keep only a reference for reloading this tab after server sync.
                    if let Some(storage) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) {
                        let _ = storage.set_item(&format!("ws-compose:{local_id}"), &msg.id.to_string());
                    }
                    if !sync::draft_is_sending(app, &local_id) {
                        sync::draft_delete(&local_id).await;
                    }
                    sync::refresh_local_drafts_count(app).await;
                    status.try_set(DraftStatus::Synced);
                    if toast_on_done {
                        app.toast("Draft saved to Drafts folder");
                    }
                }
                Err(_) => {
                    status.try_set(DraftStatus::SavedLocal);
                    if toast_on_done {
                        app.toast("Draft saved on this device");
                    }
                }
            }
            saving.store(false, std::sync::atomic::Ordering::Relaxed);
        });
    };

    let touch = move || {
        dirty.set_value(true);
        status.set(DraftStatus::Saving);
        if let Some(h) = save_timer.get_value() {
            h.clear();
        }
        if let Some(h) = sync_timer.get_value() {
            h.clear();
        }
        save_timer.set_value(set_timeout_with_handle(save_local, Duration::from_millis(900)).ok());
        sync_timer.set_value(set_timeout_with_handle(move || sync_draft_remote(false), Duration::from_millis(3500)).ok());
    };
    Effect::new(move |first: Option<()>| {
        to.track();
        cc.track();
        bcc.track();
        subject.track();
        from.track();
        attachments.track();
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
        track_open: tracking.get_untracked(),
        draft_message_id: server_draft_id.get_untracked(),
        attachments: attachments.get_untracked(),
    };

    let save_before_close = move || {
        if let Some(h) = save_timer.get_value() {
            h.clear();
        }
        if let Some(h) = sync_timer.get_value() {
            h.clear();
        }
        let _ = commit_addr_text(to_text, to);
        let _ = commit_addr_text(cc_text, cc);
        let _ = commit_addr_text(bcc_text, bcc);
        let snap = snapshot();
        if dirty.get_value() && has_content() {
            save_local();
            if app.online.get_untracked() {
                sync_draft_remote(true);
            } else {
                app.toast("Draft saved on this device");
            }
        }
        snap
    };
    app.compose_save.set_value(Some(std::rc::Rc::new(save_before_close)));

    let close = move |keep: bool| {
        if !keep {
            if let Some(h) = save_timer.get_value() {
                h.clear();
            }
            if let Some(h) = sync_timer.get_value() {
                h.clear();
            }
            app.finish_compose();
            let id = draft_id.get_value();
            let srv_id = server_draft_id.get_untracked();
            spawn_local(async move {
                sync::draft_delete(&id).await;
                sync::refresh_local_drafts_count(app).await;
            });
            if let Some(mid) = srv_id {
                sync::act(app, vec![mid], MessageAction::Delete);
            }
            if has_content() {
                let mut restore_snap = snapshot();
                restore_snap.draft_message_id = None;
                app.toast_action("Draft discarded", "Undo", 5000, move || {
                    app.open_compose(restore_snap.clone());
                });
            }
        }
        router::close_compose();
    };

    let do_send = move |send_at: Option<i64>| {
        if submitting.get_value() {
            return;
        }
        if let Some(bad) = commit_addr_text(to_text, to) {
            app.toast_err(format!("Check the recipient address: “{bad}”"));
            js::focus_el("#addr-to");
            return;
        }
        if let Some(bad) = commit_addr_text(cc_text, cc) {
            app.toast_err(format!("Check the Cc address: “{bad}”"));
            js::focus_el("#addr-cc");
            return;
        }
        if let Some(bad) = commit_addr_text(bcc_text, bcc) {
            app.toast_err(format!("Check the Bcc address: “{bad}”"));
            js::focus_el("#addr-bcc");
            return;
        }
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
        let srv_draft = server_draft_id.get_untracked();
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
            track_open: tracking_available().then(&track_message),
            send_at,
            draft_message_id: srv_draft,
        };
        let snap = snapshot();
        if let Some(h) = save_timer.get_value() {
            h.clear();
        }
        if let Some(h) = sync_timer.get_value() {
            h.clear();
        }
        submitting.set_value(true);
        let draft = LocalDraft {
            id: draft_id.get_value(),
            account_id: snap.account_id.clone(),
            to: snap.to.clone(),
            cc: snap.cc.clone(),
            bcc: snap.bcc.clone(),
            subject: snap.subject.clone(),
            html: snap.html.clone(),
            reply_to_id: snap.reply_to_id,
            forward_of_id: snap.forward_of_id,
            draft_message_id: srv_draft,
            attachments: snap.attachments.clone(),
            track_open: snap.track_open,
            updated_at: js::now(),
        };
        let send = sync::Outgoing::new(req, Some(draft.id.clone()), draft.updated_at as i64);
        let op = send.request.client_op_id.clone();
        let saving = syncing_draft.get_value();
        let owner = app.user.with_untracked(|u| u.as_ref().map(|u| u.id.clone()));
        batch(|| {
            sync::replace_outgoing(app, send);
            app.finish_compose();
            router::close_compose();
        });

        let secs = app.settings.with_untracked(|s| s.undo_send_seconds);
        let undo = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if secs == 0 && reply_to_id.is_none() && forward_of_id.is_none() {
            app.toast(match send_at {
                Some(_) => "Scheduling…",
                None if !app.online.get_untracked() => "Queued",
                None => "Sending…",
            });
        }
        if secs > 0 {
            let undo = undo.clone();
            let label = match send_at {
                Some(t) => format!("Scheduling for {}", js::fmt_full(t as f64)),
                None => "Sending…".into(),
            };
            app.toast_action(label, "Undo", secs * 1000, move || {
                undo.store(true, std::sync::atomic::Ordering::Relaxed);
            });
        }
        spawn_local(async move {
            // Persist the current text even if the tab closes during the undo window.
            sync::draft_put(&draft).await;
            sync::refresh_local_drafts_count(app).await;
            let deadline = draft.updated_at + f64::from(secs) * 1000.0;
            while (js::now() < deadline && !undo.load(std::sync::atomic::Ordering::Relaxed))
                || saving.load(std::sync::atomic::Ordering::Relaxed)
            {
                sync::sleep(50).await;
            }
            if app.user.with_untracked(|u| u.as_ref().map(|u| u.id.clone())) != owner {
                return;
            }
            let Some(send) = app.outgoing.with_untracked(|items| {
                items.iter().find(|send| send.request.client_op_id == op).cloned()
            }) else { return };
            let mut draft = draft;
            draft.draft_message_id = send.request.draft_message_id;
            if undo.load(std::sync::atomic::Ordering::Relaxed) {
                sync::remove_outgoing(app, &op);
                let mut snap = snap;
                snap.draft_message_id = draft.draft_message_id;
                sync::draft_put(&draft).await;
                if app.location.with_untracked(|location| location.compose_id().is_none()) {
                    app.open_compose(snap);
                } else {
                    app.toast("Message saved to Drafts");
                }
                sync::refresh_local_drafts_count(app).await;
            } else {
                sync::enqueue_send(app, send, draft).await;
            }
        });
    };

    let attach_files = move |files: web_sys::FileList| {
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
    };

    let on_files = move |ev: leptos::ev::Event| {
        let Some(input) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) else { return };
        if let Some(files) = input.files() {
            attach_files(files);
        }
        input.set_value("");
    };

    let on_dragover = move |ev: leptos::ev::DragEvent| {
        ev.prevent_default();
        dragging.set(true);
    };
    let on_dragleave = move |ev: leptos::ev::DragEvent| {
        if ev.target() == ev.current_target() {
            dragging.set(false);
        }
    };
    let on_drop = move |ev: leptos::ev::DragEvent| {
        ev.prevent_default();
        dragging.set(false);
        if let Some(dt) = ev.data_transfer() {
            if let Some(files) = dt.files() {
                if files.length() > 0 {
                    attach_files(files);
                }
            }
        }
    };

    let fmt = move |cmd: &'static str| {
        move |ev: leptos::ev::MouseEvent| {
            ev.prevent_default();
            if cmd != "createLink" {
                if let Some(el) = editor.get_untracked() {
                    let _ = el.focus();
                }
            }
            if cmd == "createLink" {
                link_url.set(String::new());
                link_open.update(|o| *o = !*o);
                return;
            } else if cmd == "blockquote" {
                js::exec_format("formatBlock", Some("blockquote".into()));
            } else {
                js::exec_format(cmd, None);
            }
            touch();
        }
    };

    let insert_link = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let raw = link_url.get_untracked().trim().to_string();
        link_open.set(false);
        if raw.is_empty() {
            return;
        }
        let u = if raw.contains("://") || raw.starts_with("mailto:") {
            raw
        } else {
            format!("https://{raw}")
        };
        if let Some(el) = editor.get_untracked() {
            let _ = el.focus();
            js::exec_format("createLink", Some(u.clone()));
            // If there was no selection, insert clickable anchor text.
            if !el.inner_html().contains(&u) {
                let a_html = format!("<a href=\"{}\" target=\"_blank\" rel=\"noopener\">{}</a>", sync::html_escape(&u), sync::html_escape(&u));
                js::exec_format("insertHTML", Some(a_html));
            }
        }
        touch();
    };

    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        if ev.is_composing() {
            return;
        }
        if (ev.meta_key() || ev.ctrl_key()) && ev.key() == "Enter" {
            ev.prevent_default();
            if !ai_open.get_untracked() {
                do_send(None);
            }
        } else if ev.key() == "Escape" {
            ev.prevent_default();
            if link_open.get_untracked() {
                link_open.set(false);
            } else if sig_menu_open.get_untracked() {
                sig_menu_open.set(false);
            } else if schedule_open.get_untracked() {
                router::close_panel(&Panel::ScheduleSend);
            } else if ai_open.get_untracked() {
                ai_open.set(false);
                if let Some(button) = ai_toggle.get_untracked() {
                    let _ = button.focus();
                }
            } else if fullscreen.get_untracked() && !app.compose_minimized.get_untracked() {
                router::close_panel(&Panel::ComposeFullscreen);
            } else {
                close(true);
            }
        } else if modal.get_untracked() && !app.compose_minimized.get_untracked() {
            if let Some(panel) = panel.get_untracked() {
                super::overlays::trap_tab(&ev, &panel);
            }
        }
    };

    let total_size = Memo::new(move |_| attachments.with(|a| a.iter().map(|x| x.data.len() * 3 / 4).sum::<usize>()));
    let multi = accounts.len() > 1;
    let minimized = app.compose_minimized;

    view! {
        <div class="compose-layer" class:minimized=move || minimized.get() on:keydown=on_key>
            <Show when=move || minimized.get()>
                <div class="compose-dock" role="region" aria-label="Minimized draft">
                    <button class="compose-dock-open" on:click=move |_| router::set_compose_minimized(false)>
                        {icon("pencil")}
                        <span class="compose-dock-title">
                            {move || {
                                let s = subject.get();
                                if s.trim().is_empty() { title.to_string() } else { s }
                            }}
                        </span>
                        <span class="compose-dock-status">
                            {move || match status.get() {
                                DraftStatus::Saving => "Saving…",
                                DraftStatus::Synced => "Synced",
                                DraftStatus::SavedLocal => "Draft",
                                DraftStatus::Idle => "",
                            }}
                        </span>
                    </button>
                    <button class="icon-btn sm" aria-label="Expand draft" title="Expand" on:click=move |_| router::set_compose_minimized(false)>{icon("maximize")}</button>
                    <button class="icon-btn sm" aria-label="Close and save draft" title="Close" on:click=move |_| close(true)>{icon("x")}</button>
                </div>
            </Show>
            <div class="compose" class:draft-resumed=resumed node_ref=panel class:fullscreen=move || fullscreen.get() class:hidden=move || minimized.get() class:dragging=move || dragging.get()
                 role="dialog" aria-modal=move || modal.get().to_string() aria-label=title
                 on:dragover=on_dragover on:dragleave=on_dragleave on:drop=on_drop>
                <Show when=move || dragging.get()>
                    <div class="compose-dropzone" aria-hidden="true">
                        {icon("upload")}<span>"Drop files to attach"</span>
                    </div>
                </Show>
                <header class="compose-head">
                    <button type="button" class="btn ghost only-mobile" aria-label="Close and keep draft" on:click=move |_| close(true)>"Close"</button>
                    <div class="compose-heading">
                        <h2>{title}</h2>
                        <span class="saved" role="status">
                        {move || match status.get() {
                            DraftStatus::Idle => "",
                            DraftStatus::Saving => "Saving…",
                            DraftStatus::SavedLocal => "Saved on device",
                            DraftStatus::Synced => "Draft synced",
                        }}
                        </span>
                    </div>
                    <button type="button" class="icon-btn sm hide-mobile compose-fullscreen-toggle"
                        aria-label="Fullscreen composer" title="Fullscreen composer"
                        aria-pressed=move || fullscreen.get().to_string()
                        on:click=move |_| router::toggle_panel(Panel::ComposeFullscreen)>
                        {move || icon(if fullscreen.get() { "shrink" } else { "maximize" })}
                    </button>
                    <button class="icon-btn sm hide-mobile" aria-label="Minimize draft" title="Minimize" on:click=move |_| router::set_compose_minimized(true)>{icon("minimize")}</button>
                    <button class="icon-btn sm hide-mobile" aria-label="Close and keep draft" title="Close & save draft (Esc)" on:click=move |_| close(true)>{icon("x")}</button>
                    <button type="button" class="btn primary sm only-mobile" disabled={move || attaching.get() > 0} on:click=move |_| do_send(None)>{icon("send")}"Send"</button>
                </header>
                <div class="compose-fields">
                    {multi.then(|| view! {
                        <div class="field-row">
                            <label for="compose-from">"From"</label>
                            <span class="from-dot">{move || dot(app.account(&from.get()).map(|a| a.color).unwrap_or_default())}</span>
                            <select id="compose-from" class="from-select" on:change=move |ev| {
                                let new = event_target_value(&ev);
                                let next_sig = account_sig(&new);
                                if let Some(el) = editor.get_untracked() {
                                    apply_signature_to_editor(&el, next_sig.as_deref());
                                }
                                active_sig_acc.set(next_sig.map(|_| new.clone()));
                                from.set(new);
                            }>
                                {accounts.iter().map(|a| {
                                    let sel = Some(a.id.clone()) == default_acc;
                                    view! { <option value=a.id.clone() selected=sel>{format!("{} <{}>", a.display_name, a.email)}</option> }
                                }).collect_view()}
                            </select>
                        </div>
                    })}
                    <AddrField label="To" list=to text=to_text book autofocus=true trailing=view! {
                        <Show when=move || !show_cc.get()>
                            <button type="button" class="link sm cc-toggle" on:click=move |ev| { ev.stop_propagation(); show_cc.set(true); }>"Cc/Bcc"</button>
                        </Show>
                    }.into_any() />
                    <Show when=move || show_cc.get()>
                        <AddrField label="Cc" list=cc text=cc_text book />
                        <AddrField label="Bcc" list=bcc text=bcc_text book />
                    </Show>
                    <div class="field-row">
                        <label for="compose-subject" class="sr-only">"Subject"</label>
                        <input id="compose-subject" class="subject" type="text" placeholder="Subject" prop:value=move || subject.get()
                            on:input=move |ev| subject.set(event_target_value(&ev)) />
                    </div>
                </div>
                <Show when=move || !app.demo.get()>
                    <div class="compose-ai">
                        <button node_ref=ai_toggle type="button" class="btn ghost sm"
                            aria-expanded=move || ai_open.get().to_string() aria-controls="compose-ai-reply"
                            on:click=move |_| {
                                ai_mounted.set(true);
                                ai_open.update(|open| *open = !*open);
                            }>
                            {icon("sparkles")}"Draft with AI"
                        </button>
                        <div id="compose-ai-reply" hidden=move || !ai_open.get()>
                            <Show when=move || ai_mounted.get()>
                                <super::ai_reply::DraftAssistant message_id=reply_to_id
                                    on_settings=Callback::new(move |()| {
                                        app.navigate(crate::router::Route::Settings("ai".into()));
                                    })
                                    on_insert=Callback::new(move |draft: wireshock_types::GeneratedReply| {
                                        let Some(editor) = editor.get_untracked() else { return };
                                        let html = format!("<div>{}</div><div><br></div>",
                                            sync::html_escape(&draft.text).replace('\n', "<br>"));
                                        if editor.insert_adjacent_html("afterbegin", &html).is_ok() {
                                            if subject.with_untracked(|current| current.trim().is_empty()) {
                                                if let Some(generated_subject) = draft.subject {
                                                    subject.set(generated_subject);
                                                }
                                            }
                                            touch();
                                            ai_open.set(false);
                                            ai_mounted.set(false);
                                            let _ = editor.focus();
                                        }
                                    }) />
                            </Show>
                        </div>
                    </div>
                </Show>
                <div class="editor" node_ref=editor contenteditable="true" role="textbox" aria-multiline="true" aria-label="Message body"
                     on:input=move |_| touch() spellcheck="true"></div>
                <Show when={move || !attachments.get().is_empty() || attaching.get() > 0}>
                    <ul class="compose-atts">
                        {move || attachments.get().into_iter().enumerate().map(|(i, a)| view! {
                            <li class="chip att-chip">
                                {icon("paperclip")}<span>{a.filename.clone()}</span><span class="muted">{fmt_size((a.data.len() * 3 / 4) as u32)}</span>
                                <button type="button" aria-label=format!("Remove {}", a.filename) on:click=move |_| attachments.update(|l| { if i < l.len() { l.remove(i); } })>{icon("x")}</button>
                            </li>
                        }).collect_view()}
                        <Show when={move || attaching.get() > 0}><li class="chip muted">"Attaching…"</li></Show>
                        <Show when={move || total_size.get() > 20 * 1024 * 1024}><li class="chip warn">"Large message — some servers reject over 25 MB"</li></Show>
                    </ul>
                </Show>
                <Show when=tracking_available>
                    <div class="compose-open-tracking">
                        <label title="A remote image may indicate an open in Sent.">
                            <input type="checkbox" prop:checked=track_message on:change=move |ev| {
                                tracking.set(Some(event_target_checked(&ev)));
                                touch();
                            } />
                            {icon("eye")}
                            <span>"Track opens"</span>
                        </label>
                    </div>
                </Show>
                <footer class="compose-foot">
                    <div class="fmt" role="toolbar" aria-label="Formatting">
                        <button type="button" class="icon-btn sm" aria-label="Bold" title="Bold (Ctrl+B)" on:mousedown=move |ev| ev.prevent_default() on:click=fmt("bold")>{icon("bold")}</button>
                        <button type="button" class="icon-btn sm" aria-label="Italic" title="Italic (Ctrl+I)" on:mousedown=move |ev| ev.prevent_default() on:click=fmt("italic")>{icon("italic")}</button>
                        <button type="button" class="icon-btn sm hide-mobile" aria-label="Underline" title="Underline (Ctrl+U)" on:mousedown=move |ev| ev.prevent_default() on:click=fmt("underline")>{icon("underline")}</button>
                        <button type="button" class="icon-btn sm" aria-label="Bulleted list" title="Bulleted list" on:mousedown=move |ev| ev.prevent_default() on:click=fmt("insertUnorderedList")>{icon("list")}</button>
                        <button type="button" class="icon-btn sm hide-mobile" aria-label="Quote" title="Quote" on:mousedown=move |ev| ev.prevent_default() on:click=fmt("blockquote")>{icon("quote")}</button>
                        <div class="pop-anchor">
                            <button type="button" class="icon-btn sm" class:active=move || link_open.get() aria-label="Insert link" title="Insert link" on:mousedown=move |ev| ev.prevent_default() on:click=fmt("createLink")>{icon("link")}</button>
                            <Show when=move || link_open.get()>
                                <form class="menu link-pop" on:submit=insert_link>
                                    <input type="text" placeholder="https://example.com" aria-label="Link URL" autofocus
                                        prop:value=move || link_url.get()
                                        on:input=move |ev| link_url.set(event_target_value(&ev)) />
                                    <button type="submit" class="btn primary sm">"Insert"</button>
                                </form>
                            </Show>
                        </div>
                        <button type="button" class="icon-btn sm hide-mobile" aria-label="Clear formatting" title="Clear formatting" on:mousedown=move |ev| ev.prevent_default() on:click=fmt("removeFormat")>{icon("eraser")}</button>
                        <label class="icon-btn sm" aria-label="Attach files" title="Attach files (or drag & drop)">
                            {icon("paperclip")}
                            <input type="file" multiple class="sr-only" aria-label="Attach files" on:change=on_files />
                        </label>
                        <div class="pop-anchor">
                            <button type="button" class="icon-btn sm" class:active=move || sig_menu_open.get()
                                aria-label="Signature" title="Insert or switch signature" aria-haspopup="menu"
                                aria-expanded=move || sig_menu_open.get().to_string()
                                on:click=move |_| sig_menu_open.update(|o| *o = !*o)>{icon("signature")}</button>
                            <Show when=move || sig_menu_open.get()>
                                <div class="menu sig-menu" role="menu">
                                    <div class="menu-title">"Signature"</div>
                                    <button type="button" role="menuitem" class:on=move || active_sig_acc.get().is_none()
                                        on:click=move |_| {
                                            if let Some(el) = editor.get_untracked() {
                                                apply_signature_to_editor(&el, None);
                                            }
                                            active_sig_acc.set(None);
                                            sig_menu_open.set(false);
                                            touch();
                                        }>
                                        <span>"No signature"</span>
                                    </button>
                                    {move || app.accounts.get().into_iter().filter(|a| a.signature.as_ref().is_some_and(|s| !s.trim().is_empty())).map(|a| {
                                        let aid = a.id.clone();
                                        let aid2 = aid.clone();
                                        let sig = a.signature.clone().unwrap_or_default();
                                        let preview = sig.lines().next().unwrap_or("").chars().take(28).collect::<String>();
                                        view! {
                                            <button type="button" role="menuitem" class:on=move || active_sig_acc.get().as_deref() == Some(aid2.as_str())
                                                on:click=move |_| {
                                                    if let Some(el) = editor.get_untracked() {
                                                        apply_signature_to_editor(&el, Some(&sig));
                                                    }
                                                    active_sig_acc.set(Some(aid.clone()));
                                                    sig_menu_open.set(false);
                                                    touch();
                                                }>
                                                {dot(a.color.clone())}
                                                <span class="sig-menu-txt">
                                                    <span>{a.email.clone()}</span>
                                                    <span class="muted">{preview}</span>
                                                </span>
                                            </button>
                                        }
                                    }).collect_view()}
                                    <div class="ctx-sep" role="separator"></div>
                                    <button type="button" role="menuitem" on:click=move |_| {
                                        sig_menu_open.set(false);
                                        router::set_compose_minimized(true);
                                        app.navigate(Route::Settings("signatures".into()));
                                    }>
                                        {icon("settings")}<span>"Manage signatures…"</span>
                                    </button>
                                </div>
                            </Show>
                        </div>
                    </div>
                    <div class="send-group">
                        <button type="button" class="icon-btn sm" aria-label="Discard draft" title="Discard draft" on:click=move |_| close(false)>{icon("trash")}</button>
                        <div class="split">
                            <button class="btn primary send-btn hide-mobile" disabled={move || attaching.get() > 0} on:click=move |_| do_send(None) title="Send (Ctrl+Enter)">{icon("send")}"Send"</button>
                            <button class="btn primary split-more" disabled={move || attaching.get() > 0} aria-label="Schedule send" aria-haspopup="menu" aria-expanded=move || schedule_open.get().to_string()
                                on:click=move |_| router::toggle_panel(Panel::ScheduleSend)>{icon("schedule")}</button>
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

#[component]
fn OpeningDraft(compose_key: String) -> impl IntoView {
    let app = app();
    let retry = RwSignal::new(0u32);
    let panel = NodeRef::<html::Div>::new();
    let close_button = NodeRef::<html::Button>::new();
    let key = StoredValue::new(compose_key);
    super::overlays::restore_focus_on_cleanup();

    let draft = LocalResource::new(move || {
        let attempt = retry.get();
        let key = key.get_value();
        async move { (attempt, load_compose(app, &key).await) }
    });
    Effect::new(move |_| {
        if let Some((_, Ok(init))) = draft.get() {
            if app.location.with_untracked(|location| location.compose_id() == Some(key.get_value().as_str())) {
                app.compose.set(Some(init));
            }
        }
    });
    Effect::new(move |_| {
        if let Some(button) = close_button.get() {
            let _ = button.focus();
        }
    });
    let on_key = move |event: web_sys::KeyboardEvent| {
        if event.key() == "Escape" {
            event.prevent_default();
            event.stop_propagation();
            router::close_compose();
        } else if super::reader::is_narrow() {
            if let Some(panel) = panel.get_untracked() {
                super::overlays::trap_tab(&event, &panel);
            }
        }
    };
    view! {
        <div class="compose-layer">
            <div class="compose draft-opening" role="dialog" aria-label="Draft"
                 aria-modal=move || super::reader::is_narrow().then_some("true")
                 node_ref=panel on:keydown=on_key>
                <header class="compose-head">
                    <div class="compose-heading"><h2>"Draft"</h2></div>
                    <button type="button" class="icon-btn" aria-label="Close draft" node_ref=close_button
                        on:click=move |_| router::close_compose()>{icon("x")}</button>
                </header>
                <div class="draft-opening-content">
                    {move || {
                        let current_attempt = retry.get();
                        match draft.get() {
                            Some((attempt, Err(message))) if attempt == current_attempt => view! {
                                <p class="form-error" role="alert">{message}</p>
                                <button type="button" class="btn primary" on:click=move |_| {
                                    if let Some(button) = close_button.get_untracked() {
                                        let _ = button.focus();
                                    }
                                    retry.update(|attempt| *attempt = attempt.wrapping_add(1));
                                }>"Try again"</button>
                            }.into_any(),
                            _ => view! {
                                <p role="status"><super::ai_reply::FlowLoading label="Opening draft…" /></p>
                            }.into_any(),
                        }
                    }}
                </div>
            </div>
        </div>
    }
}

#[component]
pub fn ComposeHost() -> impl IntoView {
    let app = app();
    // Minimize and fullscreen changes leave the current load and editor mounted.
    let pending = Memo::new(move |_| {
        app.location.with(|location| location.compose_id().map(str::to_owned))
    });
    view! {
        {move || match app.compose.get() {
            Some(init) => view! { <Compose init /> }.into_any(),
            None => pending.get().map(|compose_key| view! { <OpeningDraft compose_key /> }).into_any(),
        }}
    }
}
