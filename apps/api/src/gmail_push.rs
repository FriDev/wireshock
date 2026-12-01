//! Hosted Gmail mailbox events wake the existing IMAP inbox sync.
use std::{cell::RefCell, collections::HashMap, rc::Rc};

use rsa::{
    pkcs1v15::{Signature, VerifyingKey},
    signature::Verifier,
    sha2::Sha256,
};
use serde::Deserialize;
use wireshock_backend::{
    platform::HttpRequest,
    router::USER_HEADER,
    sync::{self, SyncRequest},
    tenant::TenantCtx,
    util::{b64url, b64url_decode, now_ms, sha256},
};
use wireshock_types::{AccountCredentials, AccountStatus, AuthKind, FolderRole};
use worker::{Env, Error, Headers, Method, Request, RequestInit, Response, Result};

use crate::{config::env_str, platform::tenant_stub};

const DAY: i64 = 86_400_000;
const HOOK: &str = "/api/hooks/gmail";
pub const SYNC_PATH: &str = "/internal/gmail/inbox";

fn mailbox_key(email: &str) -> String {
    b64url(&sha256(email.trim().to_ascii_lowercase().as_bytes()))
}

#[derive(Deserialize)]
struct Profile {
    #[serde(rename = "emailAddress")]
    email: String,
}

#[derive(Deserialize)]
struct Watch {
    expiration: String,
}

async fn gmail<T: serde::de::DeserializeOwned>(
    ctx: &TenantCtx,
    path: &str,
    token: &str,
    body: Option<Vec<u8>>,
) -> Result<T> {
    let response = ctx
        .env
        .http
        .fetch(HttpRequest {
            method: if body.is_some() {
                http::Method::POST
            } else {
                http::Method::GET
            },
            url: format!("https://gmail.googleapis.com/gmail/v1/users/me/{path}"),
            headers: vec![
                ("Authorization".into(), format!("Bearer {token}")),
                ("Content-Type".into(), "application/json".into()),
            ],
            body,
            timeout_ms: 5_000,
        })
        .await
        .map_err(|_| Error::RustError(format!("Gmail {path} request failed")))?;
    if response.status != 200 {
        return Err(Error::RustError(format!(
            "Gmail {path} returned {}",
            response.status
        )));
    }
    Ok(serde_json::from_slice(&response.body)?)
}

/// Renew configured watches daily. Ordinary sync continues when Gmail
/// rejects a watch, an event is delayed, or a project has no topic configured.
pub async fn renew(env: &Env, ctx: &TenantCtx) -> Result<()> {
    let (Some(topics), Some(_)) = (
        env_str(env, "GMAIL_PUSH_TOPICS"),
        env_str(env, "GMAIL_PUSH_SERVICE_ACCOUNT"),
    ) else {
        return Ok(());
    };
    let Some(user) = ctx.tenant_id() else {
        return Ok(());
    };
    let topics: HashMap<String, String> = serde_json::from_str(&topics)?;
    let db = env.d1("DB")?;
    let now = now_ms();
    for row in ctx
        .store
        .account_rows()
        .map_err(|e| Error::RustError(e.to_string()))?
    {
        let Some(account) = row.account() else {
            continue;
        };
        if account.auth_kind != AuthKind::GmailOauth || account.status != AccountStatus::Ok {
            continue;
        }
        let key = format!("gmail_watch:{}", account.id);
        if ctx.store.meta_i64(&key).unwrap_or(0) > now {
            continue;
        }
        let Ok(creds @ AccountCredentials::GmailOauth { .. }) =
            sync::session::load_creds(ctx, &row)
        else {
            continue;
        };
        let AccountCredentials::GmailOauth { client_id, .. } = &creds else {
            unreachable!()
        };
        let Some((project, _)) = client_id.split_once('-') else {
            continue;
        };
        let Some(topic) = topics.get(project) else {
            continue;
        };
        let result = async {
            let token = sync::oauth::access_token(ctx, &account.id, &creds).await
                .map_err(|_| Error::RustError("Gmail token refresh failed".into()))?;
            let profile: Profile = gmail(ctx, "profile", &token, None).await?;
            let watch: Watch = gmail(ctx, "watch", &token, Some(serde_json::to_vec(&serde_json::json!({
                "topicName": topic,
                "labelIds": ["INBOX"],
                "labelFilterBehavior": "INCLUDE",
            }))?)).await?;
            let expiration: i64 = watch.expiration.parse().ok().filter(|&ms| ms > now)
                .ok_or_else(|| Error::RustError("Invalid Gmail watch expiration".into()))?;
            db.prepare("INSERT INTO gmail_watches (user_id, account_id, mailbox_key, expires_at) VALUES (?, ?, ?, ?)
                ON CONFLICT(user_id, account_id) DO UPDATE SET mailbox_key=excluded.mailbox_key, expires_at=excluded.expires_at")
                .bind(&[user.clone().into(), account.id.clone().into(), mailbox_key(&profile.email).into(),
                    (expiration as f64).into()])?.run().await?;
            Ok::<_, Error>((now + DAY).min(expiration - 3_600_000).max(now + 60_000))
        }.await;
        let retry = match result {
            Ok(next) => next,
            Err(error) => {
                log::warn!("Gmail watch renewal failed: {error}");
                now + 3_600_000
            }
        };
        ctx.store
            .meta_set(&key, &retry.to_string())
            .map_err(|e| Error::RustError(e.to_string()))?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct TokenHeader {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
struct TokenClaims {
    iss: String,
    aud: String,
    exp: i64,
    email: String,
    email_verified: bool,
}

#[derive(Deserialize)]
struct GoogleKey {
    kid: String,
    n: String,
    e: String,
}

#[derive(Deserialize)]
struct GoogleKeys {
    keys: Vec<GoogleKey>,
}

thread_local! {
    static SIGNING_KEYS: RefCell<Option<(i64, GoogleKeys)>> = const { RefCell::new(None) };
}

async fn authorized(req: &Request, env: &Env, email: &str) -> Result<bool> {
    let Some(authorization) = req.headers().get("Authorization")? else {
        return Ok(false);
    };
    let Some(token) = authorization
        .strip_prefix("Bearer ")
        .filter(|t| t.len() <= 4096)
    else {
        return Ok(false);
    };
    let parts: Vec<_> = token.split('.').collect();
    let [header, claims, signature] = parts.as_slice() else {
        return Ok(false);
    };
    let Some(header) =
        b64url_decode(header).and_then(|b| serde_json::from_slice::<TokenHeader>(&b).ok())
    else {
        return Ok(false);
    };
    let Some(claims) =
        b64url_decode(claims).and_then(|b| serde_json::from_slice::<TokenClaims>(&b).ok())
    else {
        return Ok(false);
    };
    let Some(signature) =
        b64url_decode(signature).and_then(|b| Signature::try_from(b.as_slice()).ok())
    else {
        return Ok(false);
    };
    let audience = format!("{}{HOOK}", crate::config::from_env(env).app_origin);
    if header.alg != "RS256"
        || !matches!(
            claims.iss.as_str(),
            "https://accounts.google.com" | "accounts.google.com"
        )
        || claims.aud != audience
        || claims.exp <= now_ms() / 1000
        || claims.email != email
        || !claims.email_verified
    {
        return Ok(false);
    }
    let refresh = SIGNING_KEYS.with_borrow(|cache| {
        cache
            .as_ref()
            .is_none_or(|(expires, _)| *expires <= now_ms())
    });
    if refresh {
        let mut response = worker::Fetch::Url(worker::Url::parse(
            "https://www.googleapis.com/oauth2/v3/certs",
        )?)
        .send()
        .await?;
        if response.status_code() != 200 {
            return Err(Error::RustError("Google signing keys unavailable".into()));
        }
        let keys: GoogleKeys = response.json().await?;
        SIGNING_KEYS.set(Some((now_ms() + 5 * 60_000, keys)));
    }
    let key = SIGNING_KEYS.with_borrow(|cache| {
        let (_, keys) = cache.as_ref()?;
        let key = keys.keys.iter().find(|key| key.kid == header.kid)?;
        wireshock_backend::util::rsa_public_key(&b64url_decode(&key.n)?, &b64url_decode(&key.e)?)
    });
    let input = &token[..token.rfind('.').expect("three JWT segments")];
    Ok(key.is_some_and(|key| {
        VerifyingKey::<Sha256>::new(key)
            .verify(input.as_bytes(), &signature)
            .is_ok()
    }))
}

#[derive(Deserialize)]
struct Envelope {
    message: PubSubMessage,
}

#[derive(Deserialize)]
struct PubSubMessage {
    data: String,
}

#[derive(Deserialize)]
struct MailboxEvent {
    #[serde(rename = "emailAddress")]
    email: String,
}

#[derive(Deserialize)]
struct Route {
    user_id: String,
    account_id: String,
}

pub async fn webhook(mut req: Request, env: &Env) -> Result<Response> {
    let Some(email) = env_str(env, "GMAIL_PUSH_SERVICE_ACCOUNT") else {
        return Response::error("Not found", 404);
    };
    if req.method() != Method::Post || !authorized(&req, env, &email).await? {
        return Response::error("Not found", 404);
    }
    let Ok(bytes) = crate::platform::bounded_request_body(&mut req, 64 * 1024).await else {
        return Response::error("Invalid request body", 413);
    };
    let Ok(envelope) = serde_json::from_slice::<Envelope>(&bytes) else {
        return Response::empty();
    };
    let Some(data) = b64url_decode(&envelope.message.data) else {
        return Response::empty();
    };
    let Ok(event) = serde_json::from_slice::<MailboxEvent>(&data) else {
        return Response::empty();
    };
    let key = mailbox_key(&event.email);
    let routes = env.d1("DB")?
        .prepare("SELECT user_id, account_id FROM gmail_watches WHERE mailbox_key = ? AND expires_at > ?")
        .bind(&[key.into(), (now_ms() as f64).into()])?.all().await?.results::<Route>()?;
    let deliveries = futures_util::future::join_all(routes.into_iter().map(|route| async move {
        let headers = Headers::new();
        headers.set(USER_HEADER, &route.user_id)?;
        let mut init = RequestInit::new();
        init.with_method(Method::Post)
            .with_headers(headers)
            .with_body(Some(route.account_id.into()));
        let request = Request::new_with_init(&format!("https://tenant{SYNC_PATH}"), &init)?;
        tenant_stub(env, &route.user_id)?
            .fetch_with_request(request)
            .await
    }))
    .await;
    if deliveries
        .into_iter()
        .any(|r| !matches!(r, Ok(response) if response.status_code() < 300))
    {
        return Response::error("Could not deliver mailbox event", 503);
    }
    Response::empty()
}

pub async fn sync_inbox(ctx: Rc<TenantCtx>, user: &str, account_id: &str) -> Result<Response> {
    // Only the Worker can reach this internal endpoint. Check the existing
    // tenant binding so a delayed event cannot recreate a deleted tenant.
    if ctx.tenant_id().as_deref() == Some(user) {
        let account = ctx
            .store
            .account_row(account_id)
            .map_err(|e| Error::RustError(e.to_string()))?;
        if account.and_then(|r| r.account()).is_some_and(|a| {
            a.auth_kind == AuthKind::GmailOauth
                && !matches!(a.status, AccountStatus::AuthError { .. })
        }) {
            let inbox = ctx
                .store
                .folder_by_role(account_id, FolderRole::Inbox)
                .map_err(|e| Error::RustError(e.to_string()))?;
            if let Some(inbox) = inbox {
                let request = SyncRequest::folder(&ctx, account_id, inbox.id);
                sync::run_pass(ctx, request).await;
            }
        }
    }
    Response::empty()
}

pub fn is_webhook(path: &str) -> bool {
    path == HOOK
}
