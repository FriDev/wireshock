//! Cloudflare implementations of the core platform traits.

use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{future::LocalBoxFuture, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use wireshock_backend::db::Db;
use wireshock_backend::http::{Request as CoreRequest, Response as CoreResponse};
use wireshock_backend::mailer::{parse_from, Email, ResendMailer, SmtpMailer, DEFAULT_FROM};
use wireshock_backend::platform::{
    BoxStream, GlobalSql, HttpClient, HttpRequest, HttpResponse, JsonRow, MailStream, Mailer, Net, Runtime, SqlError,
    SqlResult, SqlValue, TenantSql, Tenants, Transport,
};
use wireshock_types::{Security, ServerConfig};
use worker::wasm_bindgen::{JsCast, JsValue};
use worker::{D1Database, Fetch, Headers, Method, RequestInit, SecureTransport, Socket, SqlStorage, SqlStorageValue};

use crate::config::{self, env_str};

fn sql_err(e: worker::Error) -> SqlError {
    SqlError(e.to_string())
}

// -- SQL -----------------------------------------------------------------------

/// Durable Object SQLite (synchronous).
pub struct DoSql(pub SqlStorage);

fn do_values(params: &[SqlValue]) -> Vec<SqlStorageValue> {
    params
        .iter()
        .map(|p| match p {
            SqlValue::Null => SqlStorageValue::Null,
            SqlValue::Integer(i) => SqlStorageValue::Integer(*i),
            SqlValue::Real(f) => SqlStorageValue::Float(*f),
            SqlValue::Text(s) => SqlStorageValue::String(s.clone()),
        })
        .collect()
}

impl TenantSql for DoSql {
    fn query(&self, sql: &str, params: &[SqlValue]) -> SqlResult<Vec<JsonRow>> {
        self.0
            .exec(sql, do_values(params))
            .and_then(|c| c.to_array::<JsonRow>())
            .map_err(sql_err)
    }
    fn execute(&self, sql: &str, params: &[SqlValue]) -> SqlResult<()> {
        self.0.exec(sql, do_values(params)).map(|_| ()).map_err(sql_err)
    }
}

/// D1 (asynchronous).
pub struct D1Global(pub D1Database);

fn js_values(params: &[SqlValue]) -> Vec<JsValue> {
    params
        .iter()
        .map(|p| match p {
            SqlValue::Null => JsValue::NULL,
            SqlValue::Integer(i) => JsValue::from_f64(*i as f64),
            SqlValue::Real(f) => JsValue::from_f64(*f),
            SqlValue::Text(s) => JsValue::from_str(s),
        })
        .collect()
}

#[async_trait(?Send)]
impl GlobalSql for D1Global {
    async fn query(&self, sql: &str, params: &[SqlValue]) -> SqlResult<Vec<JsonRow>> {
        let stmt = self.0.prepare(sql).bind(&js_values(params)).map_err(sql_err)?;
        stmt.all().await.map_err(sql_err)?.results::<JsonRow>().map_err(sql_err)
    }
    async fn execute(&self, sql: &str, params: &[SqlValue]) -> SqlResult<()> {
        let stmt = self.0.prepare(sql).bind(&js_values(params)).map_err(sql_err)?;
        stmt.run().await.map(|_| ()).map_err(sql_err)
    }
}

// -- HTTP ----------------------------------------------------------------------

pub struct WorkerRuntime;

#[async_trait(?Send)]
impl Runtime for WorkerRuntime {
    async fn sleep(&self, ms: u64) {
        worker::Delay::from(Duration::from_millis(ms.max(1))).await;
    }
}

pub struct FetchHttp;

fn method(m: &http::Method) -> Method {
    Method::from(m.as_str().to_string())
}

#[async_trait(?Send)]
impl HttpClient for FetchHttp {
    async fn fetch(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let url = url::Url::parse(&req.url).map_err(|_| "Invalid outbound URL")?;
        let service = matches!(url.host_str(),
            Some("accounts.google.com" | "api.resend.com" | "api.stripe.com" |
                 "autoconfig.thunderbird.net" | "cloudflare-dns.com" |
                 "gmail.googleapis.com" | "login.microsoftonline.com" |
                 "oauth2.googleapis.com" | "www.googleapis.com"));
        if url.scheme() != "https" || url.port_or_known_default() != Some(443)
            || !url.username().is_empty() || url.password().is_some()
            || !(service || wireshock_backend::push::supported_endpoint(&req.url))
        {
            return Err("HTTP destination is unavailable".into());
        }
        self.request(req).await
    }

    async fn fetch_image(&self, req: HttpRequest) -> Result<wireshock_backend::image_proxy::ImageFetch, String> {
        use wireshock_backend::image_proxy::{ImageFetch, MAX_IMAGE_BYTES};

        self.send(req, worker::RequestRedirect::Manual, async |mut resp: worker::Response| {
            match resp.status_code() {
                301 | 302 | 303 | 307 | 308 => {
                    return resp.headers().get("location").map_err(|e| e.to_string())?
                        .map(ImageFetch::Redirect).ok_or_else(|| "Missing image redirect".into());
                }
                200 => {}
                _ => return Err("Image request failed".into()),
            }
            let mut body = Vec::new();
            let mut stream = resp.stream().map_err(|e| e.to_string())?;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| e.to_string())?;
                if body.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                    return Err("Image exceeds size limit".into());
                }
                body.extend_from_slice(&chunk);
            }
            Ok(ImageFetch::Body(body))
        }).await
    }

    async fn fetch_unsubscribe(&self, req: HttpRequest) -> Result<u16, String> {
        wireshock_backend::tenant::unsubscribe::endpoint(&req.url)
            .ok_or("Invalid unsubscribe endpoint")?;
        self.send(req, worker::RequestRedirect::Manual, async |response: worker::Response| {
            Ok(response.status_code())
        }).await
    }

    async fn fetch_reply(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        wireshock_backend::tenant::reply::endpoint(&req.url).map_err(|_| "Invalid reply endpoint")?;
        self.request(req).await
    }
}

impl FetchHttp {
    async fn request(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        self.send(req, worker::RequestRedirect::Manual, async |mut resp: worker::Response| {
            let status = resp.status_code();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                return Err("Outbound HTTP request redirected".into());
            }
            let mut body = Vec::new();
            if let Ok(mut stream) = resp.stream() {
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| e.to_string())?;
                    if body.len().saturating_add(chunk.len()) > 2 * 1024 * 1024 {
                        return Err("Outbound HTTP response exceeds 2 MiB".into());
                    }
                    body.extend_from_slice(&chunk);
                }
            }
            Ok(HttpResponse { status, body })
        }).await
    }

    async fn send<T>(
        &self,
        req: HttpRequest,
        redirect: worker::RequestRedirect,
        handle: impl AsyncFnOnce(worker::Response) -> Result<T, String>,
    ) -> Result<T, String> {
        let h = Headers::new();
        for (k, v) in &req.headers {
            h.set(k, v).map_err(|e| e.to_string())?;
        }
        let mut init = RequestInit::new();
        init.with_method(method(&req.method)).with_headers(h).with_redirect(redirect);
        if let Some(b) = &req.body {
            let arr = worker::js_sys::Uint8Array::from(b.as_slice());
            init.with_body(Some(JsValue::from(arr)));
        }
        let wreq = worker::Request::new_with_init(&req.url, &init).map_err(|e| e.to_string())?;
        let fut = async move {
            let response = Fetch::Request(wreq).send().await.map_err(|e| e.to_string())?;
            handle(response).await
        };
        wireshock_backend::util::timeout(&WorkerRuntime, req.timeout_ms as i64, fut)
            .await
            .unwrap_or_else(|| Err("Outbound request timed out".into()))
    }
}

// -- TCP -----------------------------------------------------------------------

/// Workers TCP socket (`connect()`), TLS handled by the runtime.
pub struct CfSocket(Socket);

impl MailStream for CfSocket {
    fn start_tls(self: Box<Self>, _host: String) -> LocalBoxFuture<'static, io::Result<BoxStream>> {
        Box::pin(async move { Ok(Box::new(CfSocket(self.0.start_tls())) as BoxStream) })
    }
}

impl AsyncRead for CfSocket {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for CfSocket {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

pub struct SocketNet;

#[async_trait(?Send)]
impl Net for SocketNet {
    async fn connect(&self, host: &str, port: u16, transport: Transport) -> io::Result<BoxStream> {
        let allowed_port = match transport {
            Transport::Tls => matches!(port, 465 | 993 | 995),
            Transport::StartTls => matches!(port, 110 | 143 | 587 | 2525),
            Transport::Plain => false,
        };
        let allowed_host = host.contains('.') && host.len() <= 253
            && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            && !host.trim_end_matches('.').to_ascii_lowercase().ends_with(".local")
            && host.parse::<std::net::IpAddr>().is_err();
        if !allowed_port || !allowed_host {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Use a public mail hostname, standard port and TLS"));
        }
        let t = if transport == Transport::Tls { SecureTransport::On } else { SecureTransport::StartTls };
        Socket::builder()
            .secure_transport(t)
            .connect(host.to_string(), port)
            .map(|s| Box::new(CfSocket(s)) as BoxStream)
            .map_err(|e| io::Error::other(e.to_string()))
    }
}

// -- Mail ------------------------------------------------------------------------

/// Cloudflare Email Service (`send_email` binding).
pub struct CloudflareMailer {
    binding: worker::SendEmail,
    from: String,
}

#[async_trait(?Send)]
impl Mailer for CloudflareMailer {
    fn kind(&self) -> &'static str {
        "cloudflare-email"
    }

    async fn send(&self, email: &Email) -> Result<(), String> {
        let builder: worker::SendEmailBuilder = worker::js_sys::Object::new().unchecked_into();
        builder.set_from(&self.from);
        builder.set_to(&email.to);
        builder.set_subject(&email.subject);
        builder.set_text(&email.text);
        builder.set_html(&email.html);
        self.binding
            .send_with_builder(&builder)
            .await
            .map(|_| ())
            .map_err(|e| format!("Cloudflare Email send failed: {e:?}"))
    }
}

/// Delivery order: Email Service binding → SMTP (`SMTP_*`) → Resend.
fn mailer(env: &worker::Env, ehlo: &str, net: Rc<SocketNet>, http: Rc<FetchHttp>) -> Option<Rc<dyn Mailer>> {
    let from = env_str(env, "MAIL_FROM").unwrap_or_else(|| DEFAULT_FROM.to_string());
    if let Ok(binding) = env.send_email("EMAIL") {
        return Some(Rc::new(CloudflareMailer { binding, from }));
    }
    if let Some(host) = env_str(env, "SMTP_HOST") {
        let port: u16 = env_str(env, "SMTP_PORT").and_then(|p| p.parse().ok()).unwrap_or(465);
        let security = match env_str(env, "SMTP_SECURITY").as_deref() {
            Some("tls") => Security::Tls,
            Some("starttls") => Security::Starttls,
            Some("none") => Security::None,
            _ if port == 465 => Security::Tls,
            _ => Security::Starttls,
        };
        return Some(Rc::new(SmtpMailer {
            net,
            rt: Rc::new(WorkerRuntime),
            ehlo: ehlo.to_string(),
            server: ServerConfig { host, port, security },
            username: env_str(env, "SMTP_USER"),
            password: env_str(env, "SMTP_PASS"),
            from: parse_from(&from),
        }));
    }
    if let Some(api_key) = env_str(env, "RESEND_API_KEY") {
        return Some(Rc::new(ResendMailer { http, api_key, from }));
    }
    None
}

/// Core services for this invocation (router or Durable Object).
pub fn core_env(env: &worker::Env) -> worker::Result<wireshock_backend::Env> {
    let cfg = config::from_env(env);
    let net = Rc::new(SocketNet);
    let http = Rc::new(FetchHttp);
    let mailer = mailer(env, &cfg.ehlo_name, net.clone(), http.clone());
    Ok(wireshock_backend::Env {
        cfg: Rc::new(cfg),
        db: Db::new(Rc::new(D1Global(env.d1("DB")?))),
        http,
        net,
        rt: Rc::new(WorkerRuntime),
        mailer,
    })
}

// -- Request / response conversion ---------------------------------------------------

pub const BODY_LIMIT_ERROR: &str = "Request body exceeds size limit";

pub async fn bounded_request_body(req: &mut worker::Request, limit: usize) -> worker::Result<Vec<u8>> {
    let mut stream = match req.stream() {
        Err(worker::Error::RustError(message)) if message == "no body for request" => return Ok(Vec::new()),
        result => result?,
    };
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if body.len().saturating_add(chunk.len()) > limit {
            return Err(worker::Error::RustError(BODY_LIMIT_ERROR.into()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub async fn to_core(req: &mut worker::Request) -> worker::Result<CoreRequest> {
    let url = req.url()?;
    let method = http::Method::from_bytes(req.method().as_ref().as_bytes()).unwrap_or(http::Method::GET);
    let mut headers = http::HeaderMap::new();
    for (k, v) in req.headers().entries() {
        if let (Ok(k), Ok(v)) = (http::HeaderName::try_from(k.as_str()), http::HeaderValue::from_str(&v)) {
            headers.append(k, v);
        }
    }
    let body = if matches!(method, http::Method::GET | http::Method::HEAD) {
        Vec::new()
    } else {
        bounded_request_body(req, wireshock_backend::http::MAX_BODY_BYTES).await?
    };
    Ok(CoreRequest {
        ip: req.headers().get("CF-Connecting-IP").ok().flatten().unwrap_or_else(|| "unknown".into()),
        method,
        path: url.path().to_string(),
        query: url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect(),
        headers,
        body,
    })
}

pub fn to_worker(r: CoreResponse) -> worker::Response {
    let headers = Headers::new();
    for (k, v) in r.headers.iter() {
        if let Ok(v) = v.to_str() {
            let _ = headers.append(k.as_str(), v);
        }
    }
    let response = match r.stream {
        Some(stream) => {
            use futures_util::TryStreamExt;
            worker::Response::from_stream(stream.map_err(|e| worker::Error::RustError(e.to_string())))
        }
        None => worker::Response::from_bytes(r.body),
    };
    response.map(|resp| resp.with_status(r.status).with_headers(headers))
        .unwrap_or_else(|_| worker::Response::empty().unwrap().with_status(500))
}

pub async fn from_worker(mut r: worker::Response) -> CoreResponse {
    #[cfg(target_arch = "wasm32")]
    use futures_util::TryStreamExt;
    let mut out = CoreResponse::new(r.status_code(), Vec::new());
    #[cfg(target_arch = "wasm32")]
    if r.headers().get("content-type").ok().flatten().as_deref() == Some(wireshock_backend::http::EVENT_STREAM) {
        if let Ok(stream) = r.stream() {
            out.stream = Some(Box::pin(stream.map_err(|e| io::Error::other(e.to_string()))));
        }
    } else {
        out.body = r.bytes().await.unwrap_or_default();
    }
    #[cfg(not(target_arch = "wasm32"))]
    { out.body = r.bytes().await.unwrap_or_default(); }
    for (k, v) in r.headers().entries() {
        out.append_header(&k, &v);
    }
    out
}

// -- Tenants ---------------------------------------------------------------------------

/// Name of the tenant DO for a user.
pub fn tenant_name(user_id: &str) -> String {
    format!("user:{user_id}")
}

pub fn tenant_stub(env: &worker::Env, user_id: &str) -> worker::Result<worker::Stub> {
    env.durable_object("TENANT")?.id_from_name(&tenant_name(user_id))?.get_stub()
}

/// Router → tenant Durable Object, with the trusted user header.
pub struct CfTenants(pub worker::Env);

#[async_trait(?Send)]
impl Tenants for CfTenants {
    async fn fetch(&self, user_id: &str, req: CoreRequest) -> CoreResponse {
        let result = async {
            let headers = Headers::new();
            for (k, v) in req.headers.iter() {
                if let Ok(v) = v.to_str() {
                    headers.append(k.as_str(), v)?;
                }
            }
            headers.set(wireshock_backend::router::USER_HEADER, user_id)?;
            let mut init = RequestInit::new();
            init.with_method(method(&req.method)).with_headers(headers);
            if !req.body.is_empty() {
                let arr = worker::js_sys::Uint8Array::from(req.body.as_slice());
                init.with_body(Some(JsValue::from(arr)));
            }
            let mut url = format!("https://tenant{}", req.path);
            if !req.query.is_empty() {
                let mut ser = worker::Url::parse("https://x/").expect("static url");
                ser.query_pairs_mut().extend_pairs(req.query.iter());
                url.push('?');
                url.push_str(ser.query().unwrap_or(""));
            }
            let wreq = worker::Request::new_with_init(&url, &init)?;
            let resp = tenant_stub(&self.0, user_id)?.fetch_with_request(wreq).await?;
            Ok::<_, worker::Error>(from_worker(resp).await)
        }
        .await;
        result.unwrap_or_else(|e| {
            log::error!("tenant call failed: {e}");
            wireshock_backend::http::error_response(&wireshock_backend::ApiErr::internal("Internal error"))
        })
    }
}
