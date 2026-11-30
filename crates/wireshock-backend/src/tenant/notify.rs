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
    // A focused app shows in-app toasts instead of system notifications.
    if eligible.is_empty() || ctx.has_foreground_client() {
        return;
    }
    let unread_total = ctx.store.unread_inbox_total().unwrap_or(0);
    if let Some(p) = payload(account, &eligible, unread_total) {
        send_all(ctx, &p, "high").await;
    }
}

/// Send a payload to every subscription, pruning dead ones. Returns
/// (delivered, failed) counts.
pub async fn send_all(ctx: &TenantCtx, payload: &PushPayload, urgency: &str) -> (usize, usize) {
    let Some(vapid) = ctx.env.vapid() else {
        return (0, 0);
    };
    let subs = ctx.store.push_subs().unwrap_or_default();
    let body = serde_json::to_vec(payload).unwrap_or_default();
    let futures = subs.iter().map(|s| {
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
