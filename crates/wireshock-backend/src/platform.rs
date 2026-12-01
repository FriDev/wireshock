//! Platform abstraction. The core never names a runtime: each adapter
//! (`apps/api` on Cloudflare Workers, `apps/server` natively) implements
//! these traits. Futures are `!Send` (Workers are single-threaded; natively
//! every tenant runs on its own current-thread runtime / `LocalSet`).
//!
//! | Trait | Cloudflare | Native |
//! |---|---|---|
//! | [`TenantSql`] (sync) | Durable Object `storage().sql()` | rusqlite file per user |
//! | [`GlobalSql`] (async) | D1 | rusqlite `global.db` |
//! | [`HttpClient`] | `Fetch` | reqwest (rustls) |
//! | [`Net`] / [`MailStream`] | `connect()` Socket (+ `start_tls`) | tokio TCP + rustls |
//! | [`Runtime`] | `Delay` | tokio timers |
//! | [`TenantHost`] | DO alarm, hibernatable WebSockets, `wait_until` | actor thread: timers, axum ws, `spawn_local` |
//! | [`Tenants`] | DO stub `fetch` | actor registry |
//! | [`Mailer`] | Email Service binding (or core SMTP) | core SMTP ([`crate::mailer::SmtpMailer`]) |
//!
//! Clock and randomness are trivially portable and live in [`crate::util`]
//! (`js_sys::Date` / `getrandom` with the `js` feature on wasm32).

use std::any::Any;
use std::io;

use async_trait::async_trait;
use futures_util::future::LocalBoxFuture;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::http::{Request, Response};
use crate::mailer::Email;

/// One result row, keyed by column name.
pub type JsonRow = serde_json::Map<String, serde_json::Value>;

/// SQL bind value.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
}

#[derive(Debug, Clone)]
pub struct SqlError(pub String);

impl std::fmt::Display for SqlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SqlError {}

impl From<serde_json::Error> for SqlError {
    fn from(e: serde_json::Error) -> Self {
        SqlError(format!("row decode: {e}"))
    }
}

pub type SqlResult<T> = Result<T, SqlError>;

/// The per-tenant SQLite database. Calls are synchronous, so a sequence of
/// calls with no `.await` in between is atomic w.r.t. other tenant events.
pub trait TenantSql {
    fn query(&self, sql: &str, params: &[SqlValue]) -> SqlResult<Vec<JsonRow>>;
    fn execute(&self, sql: &str, params: &[SqlValue]) -> SqlResult<()>;
}

/// The cross-tenant database (users, sessions, passkeys, invites…).
#[async_trait(?Send)]
pub trait GlobalSql {
    async fn query(&self, sql: &str, params: &[SqlValue]) -> SqlResult<Vec<JsonRow>>;
    async fn execute(&self, sql: &str, params: &[SqlValue]) -> SqlResult<()>;
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: ::http::Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Outbound HTTPS (OAuth token endpoints, ISPDB / DoH, Web Push).
#[async_trait(?Send)]
pub trait HttpClient {
    async fn fetch(&self, req: HttpRequest) -> Result<HttpResponse, String>;
    async fn fetch_image(&self, _req: HttpRequest) -> Result<crate::image_proxy::ImageFetch, String> {
        Err("Image proxy is unavailable".into())
    }
    async fn fetch_unsubscribe(&self, _req: HttpRequest) -> Result<u16, String> {
        Err("One-click unsubscribe is unavailable".into())
    }
    async fn fetch_reply(&self, _req: HttpRequest) -> Result<HttpResponse, String> {
        Err("Reply generation is unavailable".into())
    }
}

/// How a mail connection is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// TLS from the first byte (993 / 995 / 465).
    Tls,
    /// Plain now, upgraded later with [`MailStream::start_tls`].
    StartTls,
    /// Plain text (explicit user opt-in, or local test servers).
    Plain,
}

/// A TCP connection to a mail server.
pub trait MailStream: AsyncRead + AsyncWrite + Unpin {
    /// Upgrade after STARTTLS / STLS (the protocol client handed the stream back).
    fn start_tls(self: Box<Self>, host: String) -> LocalBoxFuture<'static, io::Result<Box<dyn MailStream>>>;
}

pub type BoxStream = Box<dyn MailStream>;

#[async_trait(?Send)]
pub trait Net {
    async fn connect(&self, host: &str, port: u16, transport: Transport) -> io::Result<BoxStream>;
}

#[async_trait(?Send)]
pub trait Runtime {
    async fn sleep(&self, ms: u64);
}

/// Transactional email (sign-in links / codes).
#[async_trait(?Send)]
pub trait Mailer {
    fn kind(&self) -> &'static str;
    async fn send(&self, email: &Email) -> Result<(), String>;
}

/// Routes authenticated, tenant-scoped requests to the user's tenant actor
/// (and the internal `/internal/*` calls of the router).
#[async_trait(?Send)]
pub trait Tenants {
    async fn fetch(&self, user_id: &str, req: Request) -> Response;
}

/// Services the tenant actor gets from its host.
#[async_trait(?Send)]
pub trait TenantHost {
    /// Send a text frame to every connected event socket.
    fn broadcast(&self, text: &str);
    fn has_clients(&self) -> bool;
    /// Any socket reported `ClientEvent::Foreground` (and not `Background`).
    fn has_foreground_client(&self) -> bool;
    fn close_sockets(&self, reason: &str);
    async fn get_alarm(&self) -> Option<i64>;
    async fn set_alarm(&self, at_ms: i64);
    async fn delete_alarm(&self);
    /// Run `fut` in the background (after the response is sent).
    fn spawn(&self, fut: LocalBoxFuture<'static, ()>);
    /// Global (cross-tenant) sync concurrency slot; dropped when done.
    async fn sync_permit(&self) -> Box<dyn Any>;
    /// Delete all of this tenant's storage (the store has been wiped).
    async fn destroy(&self) -> Result<(), String>;
}
