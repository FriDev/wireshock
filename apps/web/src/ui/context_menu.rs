//! Right-click context menus for message rows and sidebar mailboxes.
use super::compose::open_compose_draft;
use super::icon;
use super::reader::open_compose_reply;
use crate::js;
use crate::router::{Mailbox, Route};
use crate::state::*;
use crate::sync;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wireshock_types::*;

fn clamp_pos(x: f64, y: f64, menu_w: f64, menu_h: f64) -> (f64, f64) {
    let (vw, vh) = web_sys::window()
        .map(|w| {
            (
                w.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(1280.0),
                w.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(800.0),
            )
        })
        .unwrap_or((1280.0, 800.0));
    let left = x.min((vw - menu_w - 10.0).max(8.0)).max(8.0);
    let top = y.min((vh - menu_h - 10.0).max(8.0)).max(8.0);
    (left, top)
}

#[component]
pub fn ContextMenuHost() -> impl IntoView {
    let app = app();
    let close = move || app.context_menu.set(None);

    // Close on scroll or window blur.
    let blur_h = window_event_listener(leptos::ev::blur, move |_| close());
    on_cleanup(move || blur_h.remove());

    view! {
        {move || match app.context_menu.get() {
            None => ().into_any(),
            Some(menu) => view! { <ContextMenuPopup menu /> }.into_any(),
        }}
    }
}

#[component]
fn ContextMenuPopup(menu: ContextMenu) -> impl IntoView {
    let app = app();
    let menu_ref = NodeRef::<html::Div>::new();
    super::overlays::restore_focus_on_cleanup();
    let (raw_x, raw_y) = match &menu {
        ContextMenu::Message { x, y, .. } | ContextMenu::Sidebar { x, y, .. } => (*x, *y),
    };
    let est_h = match &menu {
        ContextMenu::Message { draft: true, .. } => 140.0,
        ContextMenu::Message { conv_count, .. } if *conv_count > 1 => 370.0,
        ContextMenu::Message { .. } => 480.0,
        ContextMenu::Sidebar { .. } => 210.0,
    };
    let pos = RwSignal::new(clamp_pos(raw_x, raw_y, 248.0, est_h));
    Effect::new(move |_| {
        if let Some(el) = menu_ref.get() {
            let width = f64::from(el.offset_width());
            let height = f64::from(el.offset_height());
            if width > 0.0 && height > 0.0 {
                pos.set(clamp_pos(raw_x, raw_y, width, height));
            }
            if let Some(item) = el.query_selector("button:not(:disabled)").ok().flatten()
                .and_then(|item| item.dyn_into::<web_sys::HtmlElement>().ok()) {
                let _ = item.focus();
            }
        }
    });

    let close = move || app.context_menu.set(None);

    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        let key = ev.key();
        if key == "Escape" {
            ev.prevent_default();
            ev.stop_propagation();
            close();
            return;
        }
        let Some(el) = menu_ref.get_untracked() else { return };
        if key == "Tab" {
            super::overlays::trap_tab(&ev, &el);
            return;
        }
        if !matches!(key.as_str(), "ArrowDown" | "ArrowUp" | "Home" | "End") {
            return;
        }
        let Ok(nodes) = el.query_selector_all("button:not(:disabled), input:not(:disabled)") else { return };
        let count = nodes.length();
        if count == 0 {
            return;
        }
        let active = el.owner_document().and_then(|d| d.active_element());
        let index = (0..count).find(|&i| nodes.item(i).is_some_and(|n| n.is_same_node(active.as_deref())));
        let next = match key.as_str() {
            "End" => count - 1,
            "ArrowDown" => index.map_or(0, |i| (i + 1) % count),
            "ArrowUp" => index.map_or(count - 1, |i| (i + count - 1) % count),
            _ => 0,
        };
        ev.prevent_default();
        if let Some(item) = nodes.item(next).and_then(|item| item.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = item.focus();
        }
    };

    view! {
        <div class="ctx-backdrop"
             on:mousedown=move |ev| {
                 if ev.target() == ev.current_target() {
                     ev.prevent_default();
                     close();
                 }
             }
             on:contextmenu=move |ev| {
                 ev.prevent_default();
                 close();
             }>
            <div class="ctx-menu" node_ref=menu_ref role="menu" aria-label="Actions"
                 style:left=move || format!("{}px", pos.get().0)
                 style:top=move || format!("{}px", pos.get().1)
                 on:click=move |ev| ev.stop_propagation()
                 on:keydown=on_key
                 on:contextmenu=move |ev| ev.prevent_default()>
                {match menu {
                    ContextMenu::Message {
                        row_id,
                        ids,
                        account_id: _,
                        from,
                        subject,
                        unread,
                        flagged,
                        draft,
                        category,
                        role,
                        conv_count,
                        ..
                    } => {
                        let remember = RwSignal::new(true);
                        let ids_sv = StoredValue::new(ids);
                        let from_sv = StoredValue::new(from);
                        let subj_sv = StoredValue::new(subject);
                        let in_trash_like = matches!(role, FolderRole::Trash | FolderRole::Spam | FolderRole::Drafts);
                        let in_archived = matches!(role, FolderRole::Archive | FolderRole::All | FolderRole::Trash | FolderRole::Spam);
                        let run_act = move |action: MessageAction| {
                            let target = ids_sv.get_value();
                            close();
                            if conv_count > 1 {
                                app.clear_selection();
                            }
                            // If the acting message is currently open and leaves the folder, advance cleanly.
                            let is_open = matches!(app.route.get_untracked(), Route::Mail { open: Some(o), .. } if target.contains(&o));
                            let leaves = matches!(
                                action,
                                MessageAction::Archive
                                    | MessageAction::Trash
                                    | MessageAction::Spam
                                    | MessageAction::Move { .. }
                                    | MessageAction::Delete
                                    | MessageAction::NotSpam
                            );
                            if is_open && leaves && conv_count == 1 {
                                super::reader::act_on_open(app, action);
                            } else {
                                sync::act(app, target, action);
                            }
                        };
                        let last_msg_id = move || {
                            let target = ids_sv.get_value();
                            app.messages
                                .with_untracked(|m| target.iter().filter_map(|i| m.get(i)).max_by_key(|x| x.date).map(|x| x.id))
                                .unwrap_or(row_id)
                        };
                        view! {
                            {(conv_count > 1).then(|| view! {
                                <div class="ctx-head">{format!("{conv_count} conversations selected")}</div>
                            })}
                            {if draft && conv_count == 1 {
                                view! {
                                    <button class="ctx-item" role="menuitem" on:click=move |_| { close(); open_compose_draft(app, row_id); }>
                                        {icon("pencil")}<span>"Edit draft"</span>
                                    </button>
                                    <button class="ctx-item danger" role="menuitem" on:click=move |_| run_act(MessageAction::Delete)>
                                        {icon("trash")}<span>"Discard draft"</span>
                                    </button>
                                }.into_any()
                            } else {
                                view! {
                                    {(conv_count == 1).then(|| view! {
                                        <button class="ctx-item" role="menuitem" on:click=move |_| { close(); open_compose_reply(app, ComposeMode::Reply, last_msg_id()); }>
                                            {icon("reply")}<span>"Reply"</span><kbd>"R"</kbd>
                                        </button>
                                        <button class="ctx-item" role="menuitem" on:click=move |_| { close(); open_compose_reply(app, ComposeMode::ReplyAll, last_msg_id()); }>
                                            {icon("reply-all")}<span>"Reply all"</span><kbd>"A"</kbd>
                                        </button>
                                        <button class="ctx-item" role="menuitem" on:click=move |_| { close(); open_compose_reply(app, ComposeMode::Forward, last_msg_id()); }>
                                            {icon("forward")}<span>"Forward"</span><kbd>"F"</kbd>
                                        </button>
                                        <div class="ctx-sep" role="separator"></div>
                                    })}
                                    <button class="ctx-item" role="menuitem" on:click=move |_| run_act(if flagged { MessageAction::Unpin } else { MessageAction::Pin })>
                                        {icon(if flagged { "pin-off" } else { "pin" })}
                                        <span>{if flagged { "Unpin" } else { "Pin to top" }}</span><kbd>"P"</kbd>
                                    </button>
                                    <button class="ctx-item" role="menuitem" on:click=move |_| run_act(if unread { MessageAction::MarkRead } else { MessageAction::MarkUnread })>
                                        {icon(if unread { "mail-open" } else { "mail" })}
                                        <span>{if unread { "Mark as read" } else { "Mark as unread" }}</span><kbd>"U"</kbd>
                                    </button>
                                    {super::overlays::has_snoozable(app, &ids_sv.get_value()).then(|| view! {
                                        <button class="ctx-item" role="menuitem" on:click=move |_| {
                                            close();
                                            super::overlays::open_snooze(app, ids_sv.get_value());
                                        }>{icon("clock")}<span>{if matches!(app.route.get_untracked(), Route::Mail { mailbox: Mailbox::Snoozed, .. }) { "Manage snooze" } else { "Snooze" }}</span><kbd>"S"</kbd></button>
                                    })}
                                    {if in_archived {
                                        view! {
                                            <button class="ctx-item" role="menuitem" on:click=move |_| run_act(MessageAction::NotSpam)>
                                                {icon("inbox")}<span>"Move to Inbox"</span>
                                            </button>
                                        }.into_any()
                                    } else {
                                        view! {
                                            <button class="ctx-item" role="menuitem" on:click=move |_| run_act(MessageAction::Archive)>
                                                {icon("archive")}<span>"Archive"</span><kbd>"E"</kbd>
                                            </button>
                                        }.into_any()
                                    }}
                                    <button class="ctx-item" role="menuitem" on:click=move |_| {
                                        let target = ids_sv.get_value();
                                        close();
                                        app.overlay.set(Overlay::Move(target));
                                    }>
                                        {icon("move")}<span>"Move to folder…"</span><kbd>"V"</kbd>
                                    </button>
                                    <div class="ctx-sep" role="separator"></div>
                                    <div class="ctx-cat-block">
                                        <div class="ctx-cat-label">{icon("tag")}<span>"Smart category"</span></div>
                                        <div class="ctx-cat-pills" role="group" aria-label="Category">
                                            {crate::state::category_choices(app).into_iter().map(|(cat, lbl)| {
                                                let active = app.settings.with(|s| s.inbox_grouping.effective(category) == cat);
                                                view! {
                                                    <button type="button" class="ctx-cat-pill" class:on=active
                                                        on:click=move |_| run_act(MessageAction::SetCategory { category: cat, remember_sender: remember.get_untracked() })>
                                                        {lbl}
                                                    </button>
                                                }
                                            }).collect_view()}
                                        </div>
                                        <label class="ctx-remember">
                                            <input type="checkbox" prop:checked=move || remember.get()
                                                on:change=move |ev| remember.set(event_target_checked(&ev)) />
                                            <span>"Always for this sender"</span>
                                        </label>
                                    </div>
                                    <div class="ctx-sep" role="separator"></div>
                                    {if role == FolderRole::Spam {
                                        view! {
                                            <button class="ctx-item" role="menuitem" on:click=move |_| run_act(MessageAction::NotSpam)>
                                                {icon("inbox")}<span>"Not spam"</span>
                                            </button>
                                        }.into_any()
                                    } else {
                                        view! {
                                            <button class="ctx-item" role="menuitem" on:click=move |_| run_act(MessageAction::Spam)>
                                                {icon("shield")}<span>"Mark as spam"</span><kbd>"!"</kbd>
                                            </button>
                                        }.into_any()
                                    }}
                                    <button class="ctx-item danger" role="menuitem"
                                        on:click=move |_| run_act(if in_trash_like { MessageAction::Delete } else { MessageAction::Trash })>
                                        {icon("trash")}
                                        <span>{if in_trash_like { "Delete forever" } else { "Move to Trash" }}</span>
                                        {(!in_trash_like).then(|| view! { <kbd>"#"</kbd> })}
                                    </button>
                                    {(conv_count == 1).then(|| view! {
                                        <div class="ctx-sep" role="separator"></div>
                                        <button class="ctx-item" role="menuitem" on:click=move |_| {
                                            let email = from_sv.get_value().email;
                                            close();
                                            spawn_local(async move {
                                                let _ = js::copy_text(&email).await;
                                                app.toast("Copied sender address");
                                            });
                                        }>
                                            {icon("copy")}<span>"Copy sender email"</span>
                                        </button>
                                        <button class="ctx-item" role="menuitem" on:click=move |_| {
                                            let s = subj_sv.get_value();
                                            close();
                                            spawn_local(async move {
                                                let _ = js::copy_text(&s).await;
                                                app.toast("Copied subject");
                                            });
                                        }>
                                            {icon("copy")}<span>"Copy subject"</span>
                                        </button>
                                    })}
                                }.into_any()
                            }}
                        }.into_any()
                    }
                    ContextMenu::Sidebar { mailbox, account_id, label, unread, .. } => {
                        let mb_sv = StoredValue::new(mailbox.clone());
                        let acc_sv = StoredValue::new(account_id.clone());
                        let mark_all_read = move |_| {
                            let mb = mb_sv.get_value();
                            close();
                            let roles = app.folders.with_untracked(|f| f.iter().map(|(k, v)| (*k, v.role)).collect::<std::collections::HashMap<_, _>>());
                            let ids: Vec<MessageId> = app.messages.with_untracked(|m| {
                                m.values()
                                    .filter(|x| !x.flags.seen && !x.search_only)
                                    .filter(|x| {
                                        let r = roles.get(&x.folder_id).copied().unwrap_or(FolderRole::Other);
                                        match &mb {
                                            Mailbox::All => r == FolderRole::Inbox,
                                            Mailbox::Pinned => x.flags.flagged && !matches!(r, FolderRole::Trash | FolderRole::Spam),
                                            Mailbox::Category { account, category } => {
                                                if account.as_ref().is_some_and(|aid| &x.account_id != aid) {
                                                    false
                                                } else {
                                                    match category {
                                                        crate::router::InboxCategory::Pinned => {
                                                            x.flags.flagged && !matches!(r, FolderRole::Trash | FolderRole::Spam)
                                                        }
                                                        category => r == FolderRole::Inbox && !x.flags.flagged
                                                            && category.mail_category() == Some(x.category)
                                                            && app.settings.with_untracked(|s| s.inbox_grouping.effective(x.category) == x.category),

                                                    }
                                                }
                                            }
                                            Mailbox::Role(role) => r == *role,
                                            Mailbox::Account(aid) => r == FolderRole::Inbox && &x.account_id == aid,
                                            Mailbox::Folder(fid) => x.folder_id == *fid,
                                            Mailbox::Snoozed | Mailbox::Search(_) => false,
                                            Mailbox::Tag(id) => x.tag_ids.contains(id),
                                        }
                                    })
                                    .map(|x| x.id)
                                    .collect()
                            });
                            if !ids.is_empty() {
                                sync::act(app, ids, MessageAction::MarkRead);
                                app.toast("Marked all as read");
                            }
                        };
                        let empty_role = move |role: FolderRole, name: &'static str| {
                            close();
                            let roles = app.folders.with_untracked(|f| f.iter().map(|(k, v)| (*k, v.role)).collect::<std::collections::HashMap<_, _>>());
                            let ids: Vec<MessageId> = app.messages.with_untracked(|m| {
                                m.values()
                                    .filter(|x| !x.search_only && roles.get(&x.folder_id).copied() == Some(role))
                                    .map(|x| x.id)
                                    .collect()
                            });
                            if ids.is_empty() {
                                app.toast(format!("{name} is already empty"));
                                return;
                            }
                            let ok = web_sys::window()
                                .and_then(|w| w.confirm_with_message(&format!("Permanently delete {} message{} in {name}?", ids.len(), if ids.len() == 1 { "" } else { "s" })).ok())
                                .unwrap_or(false);
                            if ok {
                                sync::act(app, ids, MessageAction::Delete);
                            }
                        };
                        view! {
                            <div class="ctx-head">{label}</div>
                            {account_id.is_some().then(|| view! {
                                <button class="ctx-item" role="menuitem" on:click=move |_| {
                                    let aid = acc_sv.get_value();
                                    close();
                                    let mut c = ComposeInit::blank();
                                    c.account_id = aid;
                                    app.open_compose(c);
                                }>
                                    {icon("pencil")}<span>"Compose from this account"</span>
                                </button>
                                <button class="ctx-item" role="menuitem" on:click=move |_| { close(); sync::sync_now(app); }>
                                    {icon("refresh")}<span>"Sync now"</span>
                                </button>
                            })}
                            {(unread > 0).then(|| view! {
                                <button class="ctx-item" role="menuitem" on:click=mark_all_read>
                                    {icon("check-all")}<span>{format!("Mark {unread} as read")}</span>
                                </button>
                            })}
                            {(mailbox == Mailbox::Role(FolderRole::Trash)).then(|| view! {
                                <button class="ctx-item danger" role="menuitem" on:click=move |_| empty_role(FolderRole::Trash, "Trash")>
                                    {icon("trash")}<span>"Empty Trash"</span>
                                </button>
                            })}
                            {(mailbox == Mailbox::Role(FolderRole::Spam)).then(|| view! {
                                <button class="ctx-item danger" role="menuitem" on:click=move |_| empty_role(FolderRole::Spam, "Spam")>
                                    {icon("trash")}<span>"Empty Spam"</span>
                                </button>
                            })}
                            {account_id.is_some().then(|| view! {
                                <div class="ctx-sep" role="separator"></div>
                                <button class="ctx-item" role="menuitem" on:click=move |_| { close(); app.navigate(Route::Settings("signatures".into())); }>
                                    {icon("signature")}<span>"Edit signature"</span>
                                </button>
                                <button class="ctx-item" role="menuitem" on:click=move |_| { close(); app.navigate(Route::Settings("accounts".into())); }>
                                    {icon("settings")}<span>"Account settings"</span>
                                </button>
                            })}
                        }.into_any()
                    }
                }}
            </div>
        </div>
    }
}
