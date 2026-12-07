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

const RUNNING: &str = r#"{"status":"running"}"#;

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
    if ctx.store.count(
        "SELECT COUNT(*) AS n FROM assistant_reviews WHERE result IS NULL OR result = ?",
        p![RUNNING],
    )? >= 20
    {
        return Err(ApiErr::limit_reached(
            "Review a pending AI action before requesting another",
        ));
    }
    ctx.store.exec(
        "DELETE FROM assistant_reviews WHERE id IN (
            SELECT id FROM assistant_reviews WHERE provider = ? AND result != ?
            ORDER BY expires_at DESC LIMIT -1 OFFSET 19
        )",
        p![provider, RUNNING],
    )?;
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
    ctx.store.rows(
        "SELECT id, expires_at, provider, action FROM assistant_reviews WHERE result IS NULL ORDER BY expires_at DESC",
        p![],
    )?.into_iter().map(|row: ReviewRow| row.decode()).collect()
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
    ctx.store.exec(
        "UPDATE assistant_reviews SET action = '', result = ? WHERE id = ? AND result IS NULL",
        p![r#"{"status":"dismissed"}"#, id],
    )?;
    http::ok()
}

pub async fn approve(ctx: &Rc<TenantCtx>, id: &str, generation: i64) -> ApiResult<Response> {
    expire(ctx)?;
    let row = ctx
        .store
        .row::<ReviewRow>(
            "SELECT id, expires_at, provider, action FROM assistant_reviews WHERE id = ? AND result IS NULL",
            p![id],
        )?
        .ok_or_else(|| ApiErr::not_found("Pending AI action"))?;
    let review = row.decode()?;
    if !connected(ctx, &review.provider, generation)? {
        return Err(ApiErr::forbidden("This agent is no longer connected"));
    }
    let op = format!("ai:{id}");
    let name = match &review.action {
        AssistantAction::Tool { name, .. } => name.as_str(),
        AssistantAction::Send { .. } => "request_send",
        AssistantAction::Schedule { .. } => "request_schedule",
        AssistantAction::Delete { .. } => "request_delete",
    };
    if super::mcp::permissions(ctx, &review.provider)?.get(name)
        != wireshock_types::McpPermission::Ask
    {
        return Err(ApiErr::conflict(
            "Permissions changed. Ask the agent to try again.",
        ));
    }
    // Claim synchronously before I/O. A second approval cannot execute this call.
    ctx.store.exec(
        "UPDATE assistant_reviews SET action = '', result = ? WHERE id = ?",
        p![RUNNING, id],
    )?;
    let result = match review.action {
        AssistantAction::Tool {
            name,
            arguments,
            preview,
        } => match check_locations(ctx, preview.message_locations) {
            Ok(()) => super::mcp::execute(ctx, &name, arguments, op).await,
            Err(err) => Err(err),
        },
        legacy => execute_legacy(ctx, legacy, op)
            .await
            .and_then(|response| Ok(serde_json::from_slice(&response.body)?)),
    };
    let outcome = match &result {
        Ok(value) if value.to_string().len() <= 768 * 1024 => {
            serde_json::json!({"status":"completed", "result":value})
        }
        Ok(_) => {
            serde_json::json!({"status":"failed", "message":"Result is too large. Narrow the request and try again."})
        }
        Err(err) => serde_json::json!({
            "status":"failed", "message":super::mcp::public_error(err)
        }),
    };
    // UPDATE deliberately cannot restore a request removed by a policy change or revocation.
    ctx.store.exec(
        "UPDATE assistant_reviews SET action = '', result = ? WHERE id = ?",
        p![outcome.to_string(), id],
    )?;
    result.and_then(|_| http::ok())
}

fn check_locations(
    ctx: &TenantCtx,
    locations: std::collections::BTreeMap<i64, i64>,
) -> ApiResult<()> {
    for (id, folder_id) in locations {
        if ctx
            .store
            .message(id)?
            .is_none_or(|row| row.folder_id != folder_id)
        {
            return Err(ApiErr::conflict(
                "A message moved or was removed after the agent requested this action",
            ));
        }
    }
    Ok(())
}

pub(super) async fn execute_legacy(
    ctx: &Rc<TenantCtx>,
    action: AssistantAction,
    op: String,
) -> ApiResult<Response> {
    match action {
        AssistantAction::Tool { .. } => Err(ApiErr::internal("Expected a legacy review")),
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
        track_open: None,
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
    super::mcp::initialize_permissions(ctx, provider, connected(ctx, provider, generation)?)?;
    clear_reviews(ctx, provider)?;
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
    clear_reviews(ctx, provider)?;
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

pub(super) fn clear_reviews(ctx: &TenantCtx, provider: &str) -> ApiResult<()> {
    ctx.store.exec(
        "DELETE FROM assistant_reviews WHERE provider = ?",
        p![provider],
    )?;
    Ok(())
}

pub(super) fn connected(ctx: &TenantCtx, provider: &str, generation: i64) -> ApiResult<bool> {
    Ok(ctx.store.count(
        "SELECT COUNT(*) AS n FROM assistant_connections WHERE provider = ? AND auth_generation = ?",
        p![provider, generation],
    )? > 0)
}

pub(super) fn request_status(
    ctx: &TenantCtx,
    provider: &str,
    id: &str,
) -> ApiResult<serde_json::Value> {
    expire(ctx)?;
    #[derive(serde::Deserialize)]
    struct Status {
        result: Option<String>,
    }
    let row = ctx.store.row::<Status>(
        "SELECT result FROM assistant_reviews WHERE id = ? AND provider = ?",
        p![id, provider],
    )?;
    match row {
        Some(Status {
            result: Some(result),
        }) => Ok(serde_json::from_str(&result)?),
        Some(_) => Ok(serde_json::json!({"status":"pending_user_confirmation"})),
        None => Ok(serde_json::json!({"status":"unavailable"})),
    }
}
