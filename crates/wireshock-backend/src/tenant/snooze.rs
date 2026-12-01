//! Inbox reminders, stored with messages and released by the tenant alarm.

use wireshock_types::{FolderRole, ServerEvent, SnoozeRequest};

use super::TenantCtx;
use crate::error::{ApiErr, ApiResult};
use crate::util::now_ms;

pub async fn set(ctx: &TenantCtx, mut request: SnoozeRequest) -> ApiResult<()> {
    let now = now_ms();
    if request
        .until
        .is_some_and(|until| until <= now || until > 8_640_000_000_000_000)
    {
        return Err(ApiErr::bad_request("Choose a valid future time."));
    }
    request.ids.sort_unstable();
    request.ids.dedup();
    if request.ids.is_empty() || request.ids.len() > 500 {
        return Err(ApiErr::bad_request("Select between 1 and 500 messages."));
    }
    let rows = ctx.store.messages_by_ids(&request.ids)?;
    if rows.len() != request.ids.len() {
        return Err(ApiErr::not_found("Message"));
    }
    if request.until.is_some() {
        for row in &rows {
            if row.on_demand == 2
                || !ctx
                    .store
                    .folder(row.folder_id)?
                    .is_some_and(|f| f.role() == FolderRole::Inbox)
            {
                return Err(ApiErr::bad_request("Only inbox messages can be snoozed."));
            }
        }
    }
    ctx.store.set_snooze(&request.ids, request.until, now)?;
    if let Some(until) = request.until {
        ctx.ensure_alarm_within(until.saturating_sub(now_ms()))
            .await;
    }
    ctx.broadcast_changed();
    Ok(())
}

pub async fn wake_due(ctx: &TenantCtx) -> ApiResult<()> {
    let rows = ctx.store.release_snoozes(now_ms())?;
    if rows.is_empty() {
        return Ok(());
    }
    ctx.broadcast_changed();
    let messages = rows
        .iter()
        .filter(|row| {
            ctx.store
                .folder(row.folder_id)
                .ok()
                .flatten()
                .is_some_and(|f| f.role() == FolderRole::Inbox)
        })
        .map(|row| row.summary())
        .collect::<Vec<_>>();
    if !messages.is_empty() {
        ctx.broadcast(&ServerEvent::SnoozeEnded {
            messages: messages.clone(),
        });
        super::notify::snooze_ended(ctx, &messages).await;
    }
    Ok(())
}
