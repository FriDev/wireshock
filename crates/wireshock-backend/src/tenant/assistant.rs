//! An assistant can propose a mail action. Only the signed-in mailbox UI can
//! consume that exact payload, once, through the review endpoints.

use std::rc::Rc;

use wireshock_types::{
    ActionRequest, Address, AssistantAction, AssistantMail, AssistantReview, MessageAction,
    SendRequest,
};

use super::{actions, send, TenantCtx};
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, Response};
use crate::util::{now_ms, random_token};

fn expire(ctx: &TenantCtx) -> ApiResult<()> {
    ctx.store.exec(
        "DELETE FROM assistant_reviews WHERE expires_at <= ?",
        p![now_ms()],
    )?;
    Ok(())
}

pub fn propose(
    ctx: &TenantCtx,
    provider: &str,
    action: AssistantAction,
) -> ApiResult<AssistantReview> {
    expire(ctx)?;
    if ctx
        .store
        .count("SELECT COUNT(*) AS n FROM assistant_reviews", p![])?
        >= 20
    {
        return Err(ApiErr::limit_reached(
            "Review a pending AI action before requesting another",
        ));
    }
    let id = random_token();
    let expires_at = now_ms() + 30 * 60 * 1000;
    let payload = serde_json::to_string(&action).map_err(|e| ApiErr::internal(e.to_string()))?;
    ctx.store.exec(
        "INSERT INTO assistant_reviews (id, expires_at, provider, action) VALUES (?, ?, ?, ?)",
        p![id.clone(), expires_at, provider, payload],
    )?;
    Ok(AssistantReview {
        id,
        provider: provider.into(),
        expires_at,
        action,
    })
}

pub fn reviews(ctx: &TenantCtx) -> ApiResult<Vec<AssistantReview>> {
    expire(ctx)?;
    Ok(ctx.store.rows(
        "SELECT id, expires_at, provider, action FROM assistant_reviews ORDER BY expires_at DESC",
        p![],
    )?.into_iter().map(|row: ReviewRow| row.decode()).collect::<ApiResult<_>>()?)
}

#[derive(serde::Deserialize)]
struct ReviewRow {
    id: String,
    expires_at: i64,
    provider: String,
    action: String,
}

impl ReviewRow {
    fn decode(self) -> ApiResult<AssistantReview> {
        let action =
            serde_json::from_str(&self.action).map_err(|e| ApiErr::internal(e.to_string()))?;
        Ok(AssistantReview {
            id: self.id,
            provider: self.provider,
            expires_at: self.expires_at,
            action,
        })
    }
}

pub fn dismiss(ctx: &TenantCtx, id: &str) -> ApiResult<Response> {
    ctx.store
        .exec("DELETE FROM assistant_reviews WHERE id = ?", p![id])?;
    http::ok()
}

pub async fn approve(ctx: &Rc<TenantCtx>, id: &str) -> ApiResult<Response> {
    expire(ctx)?;
    let row = ctx
        .store
        .row::<ReviewRow>(
            "SELECT id, expires_at, provider, action FROM assistant_reviews WHERE id = ?",
            p![id],
        )?
        .ok_or_else(|| ApiErr::not_found("Pending AI action"))?;
    let review = row.decode()?;
    // Consume synchronously before any I/O so parallel requests and retries
    // cannot repeat a send whose delivery status might be ambiguous.
    ctx.store
        .exec("DELETE FROM assistant_reviews WHERE id = ?", p![id])?;
    let op = format!("ai:{id}");
    match review.action {
        AssistantAction::Send { mail } => {
            http::json(&send::handle(ctx, outgoing(op, mail, None)).await?)
        }
        AssistantAction::Schedule { mail, send_at } => {
            http::json(&send::handle_scheduled(ctx, outgoing(op, mail, Some(send_at))).await?)
        }
        AssistantAction::Delete { message, permanent } => {
            let current = ctx
                .store
                .message(message.id)?
                .ok_or_else(|| ApiErr::not_found("Message"))?;
            if current.folder_id != message.folder_id {
                return Err(ApiErr::conflict(
                    "The message moved after the AI requested deletion",
                ));
            }
            http::json(
                &actions::handle(
                    ctx,
                    ActionRequest {
                        client_op_id: op,
                        ids: vec![message.id],
                        action: if permanent {
                            MessageAction::Delete
                        } else {
                            MessageAction::Trash
                        },
                    },
                )
                .await?,
            )
        }
    }
}

pub(super) fn outgoing(
    client_op_id: String,
    mail: AssistantMail,
    send_at: Option<i64>,
) -> SendRequest {
    SendRequest {
        client_op_id,
        account_id: mail.account_id,
        to: mail
            .to
            .into_iter()
            .map(|email| Address { name: None, email })
            .collect(),
        cc: vec![],
        bcc: vec![],
        subject: mail.subject,
        text: mail.text,
        html: None,
        reply_to_id: None,
        forward_of_id: None,
        attachments: vec![],
        send_at,
        draft_message_id: None,
    }
}

pub const PROVIDERS: &[&str] = &[
    "claude-code",
    "codex",
    "antigravity",
    "cursor",
    "grok-build",
    "google-adk",
];

pub fn connections(ctx: &TenantCtx, generation: i64) -> ApiResult<Response> {
    #[derive(serde::Deserialize)]
    struct Connection {
        provider: String,
    }
    let rows = ctx.store.rows::<Connection>(
        "SELECT provider FROM assistant_connections WHERE auth_generation = ?",
        p![generation],
    )?;
    http::json(&rows.into_iter().map(|row| row.provider).collect::<Vec<_>>())
}

pub fn connect(ctx: &TenantCtx, provider: &str, generation: i64) -> ApiResult<Response> {
    if !PROVIDERS.contains(&provider) {
        return Err(ApiErr::not_found("AI client"));
    }
    let owner = ctx.tenant_id().ok_or_else(ApiErr::unauthorized)?;
    let secret = random_token();
    ctx.store.exec(
        "INSERT OR REPLACE INTO assistant_connections (provider, token_hash, auth_generation) VALUES (?, ?, ?)",
        p![provider, crate::util::token_hash(&secret), generation],
    )?;
    let mut response = http::json(&serde_json::json!({
        "endpoint": format!("{}/api/mcp", ctx.env.cfg.app_origin.trim_end_matches('/')),
        "token": format!("{owner}.{provider}.{secret}"),
    }))?;
    response.headers.insert(
        ::http::header::CACHE_CONTROL,
        ::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

pub fn disconnect(ctx: &TenantCtx, provider: &str) -> ApiResult<Response> {
    ctx.store.exec(
        "DELETE FROM assistant_connections WHERE provider = ?",
        p![provider],
    )?;
    http::ok()
}

pub fn authenticate(
    ctx: &TenantCtx,
    provider: &str,
    secret: &str,
    generation: i64,
) -> ApiResult<()> {
    #[derive(serde::Deserialize)]
    struct Connection {
        token_hash: String,
    }
    let row = ctx.store.row::<Connection>(
        "SELECT token_hash FROM assistant_connections WHERE provider = ? AND auth_generation = ?",
        p![provider, generation],
    )?;
    if row.is_some_and(|row| {
        crate::util::ct_eq(
            row.token_hash.as_bytes(),
            crate::util::token_hash(secret).as_bytes(),
        )
    }) {
        Ok(())
    } else {
        Err(ApiErr::unauthorized())
    }
}
