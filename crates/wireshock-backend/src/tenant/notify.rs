//! New-mail notifications: in-app over the event socket, Web Push otherwise.

use wireshock_types::{Account, Category, MessageSummary, NotifyMode, PushPayload, ServerEvent};

use super::store::MsgRow;
use super::TenantCtx;
use crate::push::{self, PushOutcome};

fn sender(m: &MessageSummary) -> String {
    m.from
        .name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| m.from.email.clone())
}

pub fn payload(account: &Account, msgs: &[MessageSummary], unread_total: u32) -> Option<PushPayload> {
    let first = msgs.first()?;
    let (title, body, url, message_id) = if msgs.len() == 1 {
        let subject = if first.subject.trim().is_empty() { "(no subject)" } else { first.subject.trim() };
        let body = if first.snippet.is_empty() {
            subject.to_string()
        } else {
            format!("{subject}\n{}", first.snippet.chars().take(140).collect::<String>())
        };
        (sender(first), body, format!("/#/message/{}", first.id), Some(first.id))
    } else {
        let mut names: Vec<String> = Vec::new();
        for m in msgs {
            let s = sender(m);
            if !names.contains(&s) {
                names.push(s);
            }
        }
        let shown = names.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        let extra = names.len().saturating_sub(3);
        let body = if extra > 0 { format!("{shown} and {extra} more") } else { shown };
        (format!("{} new messages", msgs.len()), body, "/#/inbox".to_string(), None)
    };
    Some(PushPayload {
        title,
        body,
        tag: format!("account-{}", account.id),
        url,
        account_id: account.id.clone(),
        message_id,
        unread_total,
    })
}

/// Fan out a new-mail event for freshly synced inbox messages.
pub async fn new_mail(ctx: &TenantCtx, account: &Account, ids: &[i64]) {
    let rows: Vec<MsgRow> = ctx.store.messages_by_ids(ids).unwrap_or_default();
    let mut msgs: Vec<MessageSummary> = rows.iter().filter(|r| r.seen == 0).map(MsgRow::summary).collect();
    if msgs.is_empty() {
        return;
    }
    msgs.sort_by_key(|m| std::cmp::Reverse(m.date));
    ctx.broadcast(&ServerEvent::NewMail {
        account_id: account.id.clone(),
        messages: msgs.clone(),
    });

    let eligible: Vec<MessageSummary> = match account.notify {
        NotifyMode::Off => return,
        NotifyMode::All => msgs,
        NotifyMode::People => msgs.into_iter().filter(|m| m.category == Category::People).collect(),
    };
    if eligible.is_empty() {
        return;
    }
    let unread_total = ctx.store.unread_inbox_total().unwrap_or(0);
    let android = eligible.iter().filter_map(|mail| {
        let push = payload(account, std::slice::from_ref(mail), unread_total)?;
        Some(serde_json::json!({
            "title": push.title.chars().take(100).collect::<String>(),
            "body": push.body.chars().take(180).collect::<String>(),
            "subject": mail.subject.chars().take(100).collect::<String>(),
            "message_id": mail.id,
            "account": mail.account_id,
            "folder": mail.folder_id,
            "category": mail.category,
            "unread": unread_total,
        }))
    }).collect::<Vec<_>>();
    use futures_util::StreamExt;
    let web = futures_util::stream::iter(eligible.iter().filter_map(|mail| {
        let mut push = payload(account, std::slice::from_ref(mail), unread_total)?;
        push.tag = format!("message-{}", mail.id);
        Some(push)
    }))
    .map(|push| async move { send(ctx, &push, "high", None).await })
    .buffer_unordered(6)
    .collect::<Vec<_>>();
    futures_util::join!(web, send_android(ctx, &android, None));
}

/// Send a payload to every subscription, pruning dead ones. Returns
/// (delivered, failed) counts.
pub async fn send(ctx: &TenantCtx, payload: &PushPayload, urgency: &str, endpoint: Option<&str>) -> (usize, usize) {
    let Some(vapid) = ctx.env.vapid() else {
        return (0, 0);
    };
    let subs = ctx.store.push_subs().unwrap_or_default();
    let mut data = serde_json::to_value(payload).unwrap_or_default();
    if let (Some(object), Some(owner)) = (data.as_object_mut(), ctx.tenant_id()) {
        object.insert("owner".into(), owner.into());
    }
    let body = serde_json::to_vec(&data).unwrap_or_default();
    let futures = subs.iter().filter(|s| endpoint.is_none_or(|e| s.endpoint == e)).map(|s| {
        let vapid = &vapid;
        let body = &body;
        let http = &*ctx.env.http;
        async move { (s, push::send(http, vapid, &s.endpoint, &s.p256dh, &s.auth, body, urgency).await) }
    });
    let results = futures_util::future::join_all(futures).await;
    let (mut ok, mut failed) = (0, 0);
    for (s, outcome) in results {
        match outcome {
            PushOutcome::Delivered => {
                ok += 1;
                let _ = ctx.store.push_sub_ok(&s.endpoint);
            }
            PushOutcome::Gone => {
                failed += 1;
                let _ = ctx.store.delete_push_sub(&s.endpoint);
            }
            PushOutcome::Failed(e) => {
                failed += 1;
                log::warn!("web push failed: {e}");
                let _ = ctx.store.push_sub_failed(&s.endpoint);
            }
        }
    }
    (ok, failed)
}

/// Use the same new-mail decisions as Web Push, with one actionable payload
/// per message. An explicit installation is used for the Android test.
pub async fn send_android(ctx: &TenantCtx, messages: &[serde_json::Value], installation: Option<&str>) -> usize {
    use futures_util::StreamExt;

    let Some(config) = &ctx.env.cfg.android_push else { return 0 };
    let Some(owner) = ctx.tenant_id() else { return 0 };
    let subs = ctx.store.android_push_subs(installation).unwrap_or_default();
    if subs.is_empty() || messages.is_empty() {
        return 0;
    }
    let http = &*ctx.env.http;
    let bearer = match config.token(http).await {
        Ok(token) => token,
        Err(error) => {
            log::warn!("{error}");
            return 0;
        }
    };
    let payloads = messages.iter().map(|message| {
        let mut message = message.clone();
        message["origin"] = serde_json::json!(ctx.env.cfg.app_origin);
        message["owner"] = serde_json::json!(owner);
        message
    }).collect::<Vec<_>>();
    let sends = subs.iter().flat_map(|sub| payloads.iter().map(move |payload| (sub, payload)));
    let bearer = &bearer;
    let retry = installation.is_none().then_some(ctx.env.rt.as_ref());
    let results = futures_util::stream::iter(sends)
        .map(|(sub, payload)| async move { (sub, config.send(http, bearer, sub, payload, retry).await) })
        .buffer_unordered(12)
        .collect::<Vec<_>>().await;
    let mut delivered = 0;
    for (sub, outcome) in results {
        match outcome {
            PushOutcome::Delivered => delivered += 1,
            PushOutcome::Gone => {
                let _ = ctx.store.delete_android_push_token(&sub.token, &sub.key);
            }
            PushOutcome::Failed(error) => log::warn!("{error}"),
        }
    }
    delivered
}

/// Snooze reminders are explicitly requested, including for already-read mail.
pub async fn snooze_ended(ctx: &TenantCtx, messages: &[MessageSummary]) {
    let Some(first) = messages.first() else { return };
    let unread_total = ctx.store.unread_inbox_total().unwrap_or(0);
    let single = messages.len() == 1;
    let subject = |m: &MessageSummary| {
        if m.subject.trim().is_empty() { "(no subject)".to_string() } else { m.subject.clone() }
    };
    let push = PushPayload {
        title: if single { "Snoozed email is back".into() } else { format!("{} snoozed emails are back", messages.len()) },
        body: if single { subject(first) } else { "Open your inbox to see them.".into() },
        tag: format!("snooze-{}", first.id),
        url: if single { format!("/#/message/{}", first.id) } else { "/#/all".into() },
        account_id: first.account_id.clone(),
        message_id: single.then_some(first.id),
        unread_total,
    };
    let android = messages.iter().map(|m| serde_json::json!({
        "title": "Snoozed email is back",
        "body": subject(m).chars().take(180).collect::<String>(),
        "subject": subject(m).chars().take(100).collect::<String>(),
        "message_id": m.id,
        "account": m.account_id,
        "folder": m.folder_id,
        "category": m.category,
        "unread": unread_total,
    })).collect::<Vec<_>>();
    futures_util::join!(send(ctx, &push, "high", None), send_android(ctx, &android, None));
}
