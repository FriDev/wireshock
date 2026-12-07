//! Message-scoped remote image signals. The public route accepts only opaque
//! tokens and never serves mailbox data.
use http::Method;
use wireshock_types::{FolderRole, OpenTrackingActivity};

use crate::env::{Config, Env};
use crate::error::{ApiErr, ApiResult};
use crate::http::{Request, Response};
use crate::tenant::TenantCtx;
use crate::util::{now_ms, token_hash};

pub const PIXEL_PATH: &str = "/api/open-tracking/pixel/";
const DAY: i64 = 86_400_000;
const RETENTION: i64 = 30 * DAY;

pub fn available(cfg: &Config) -> bool {
    cfg.open_tracking_enabled && cfg.app_origin.starts_with("https://")
}

pub fn pixel_html(cfg: &Config, token: &str) -> String {
    format!(
        "<img src=\"{}{PIXEL_PATH}{token}.gif\" width=\"1\" height=\"1\" alt=\"\">",
        cfg.app_origin
    )
}

pub async fn reserve(
    ctx: &TenantCtx,
    account_id: &str,
    message_id: &str,
    token: &str,
) -> ApiResult<()> {
    let user = ctx
        .tenant_id()
        .ok_or_else(|| ApiErr::internal("tenant not bound"))?;
    let now = now_ms();
    ctx.env
        .db
        .run(
            "INSERT INTO open_tracking (token_hash, user_id, account_id, message_id, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (token_hash) DO UPDATE SET
             expires_at = excluded.expires_at, first_fetch_at = NULL, first_automatic_at = NULL
         WHERE open_tracking.sent_at IS NULL AND open_tracking.expires_at <= ?6",
            p![
                token_hash(token),
                user,
                account_id,
                message_id,
                now + DAY,
                now
            ],
        )
        .await
}

/// SMTP has already accepted the message. A tracking failure must never
/// turn that success into a send error or trigger another delivery.
pub async fn mark_sent(env: &Env, token: &str) {
    let now = now_ms();
    if env
        .db
        .run(
            "UPDATE open_tracking SET sent_at = ?2, expires_at = ?3 WHERE token_hash = ?1",
            p![token_hash(token), now, now + RETENTION],
        )
        .await
        .is_err()
    {
        log::warn!("Could not confirm open tracking after SMTP acceptance");
    }
}

pub async fn activity(ctx: &TenantCtx, id: i64) -> ApiResult<Option<OpenTrackingActivity>> {
    let user = ctx
        .tenant_id()
        .ok_or_else(|| ApiErr::internal("tenant not bound"))?;
    let row = ctx
        .store
        .message(id)?
        .ok_or_else(|| ApiErr::not_found("Message"))?;
    let Some(message_id) = row.message_id_hdr.as_deref() else {
        return Ok(None);
    };
    if !ctx
        .store
        .folder(row.folder_id)?
        .is_some_and(|folder| folder.role() == FolderRole::Sent)
    {
        return Ok(None);
    }
    ctx.env.db.first(
        "SELECT first_fetch_at, first_automatic_at, expires_at FROM open_tracking
         WHERE user_id = ?1 AND account_id = ?2 AND message_id = ?3 AND sent_at IS NOT NULL AND expires_at > ?4",
        p![user, row.account_id, message_id, now_ms()],
    ).await
}

fn valid_token(segment: &str) -> Option<&str> {
    let token = segment.strip_suffix(".gif")?;
    (token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then_some(token)
}

fn automatic(req: &Request) -> bool {
    ["sec-purpose", "purpose", "x-purpose"].iter().any(|name| {
        req.header(name).is_some_and(|value| {
            value
                .split(|ch: char| !ch.is_ascii_alphanumeric())
                .any(|part| {
                    part.eq_ignore_ascii_case("prefetch") || part.eq_ignore_ascii_case("preview")
                })
        })
    })
}

pub async fn pixel(env: &Env, req: &Request, segment: &str) -> Response {
    // An identical image is returned for expired/unknown tokens and failures.
    // HEAD and previews from this app must never promote a possible open.
    if available(&env.cfg)
        && req.method == Method::GET
        && req.header("sec-fetch-site").as_deref() != Some("same-origin")
    {
        if let Some(token) = valid_token(segment) {
            let sql = if automatic(req) {
                "UPDATE open_tracking SET first_automatic_at = ?2
                 WHERE token_hash = ?1 AND expires_at > ?2 AND first_automatic_at IS NULL"
            } else {
                "UPDATE open_tracking SET first_fetch_at = ?2
                 WHERE token_hash = ?1 AND expires_at > ?2 AND first_fetch_at IS NULL"
            };
            if env
                .db
                .run(sql, p![token_hash(token), now_ms()])
                .await
                .is_err()
            {
                log::warn!("Could not record a tracking image fetch");
            }
        }
    }
    let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff\x21\xf9\x04\x01\x00\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b";
    let mut response = Response::new(
        200,
        if req.method == Method::HEAD {
            vec![]
        } else {
            gif.to_vec()
        },
    );
    crate::http::apply_security_headers(&mut response.headers);
    response.set_header("content-type", "image/gif");
    response.set_header("content-length", &gif.len().to_string());
    response.set_header("cache-control", "private, no-store, max-age=0");
    response.set_header("cdn-cache-control", "no-store");
    response.set_header("cross-origin-resource-policy", "cross-origin");
    response
}
