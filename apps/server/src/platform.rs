//! Native implementations of the core platform traits: TCP + rustls for mail
//! servers, reqwest for HTTPS, tokio timers.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::LocalBoxFuture;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;
use wireshock_backend::platform::{BoxStream, HttpClient, HttpRequest, HttpResponse, MailStream, Net, Runtime, Transport};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// rustls client config with the Mozilla root store (webpki-roots).
pub fn tls_connector() -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("rustls protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

enum Inner {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

/// A mail server connection (plain or TLS).
pub struct NativeStream {
    inner: Inner,
    tls: TlsConnector,
}

async fn handshake(tls: &TlsConnector, host: &str, tcp: TcpStream) -> io::Result<TlsStream<TcpStream>> {
    let name = ServerName::try_from(host.to_string())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid TLS server name {host:?}")))?;
    tokio::time::timeout(CONNECT_TIMEOUT, tls.connect(name, tcp))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TLS handshake timed out"))?
}

impl MailStream for NativeStream {
    fn start_tls(self: Box<Self>, host: String) -> LocalBoxFuture<'static, io::Result<BoxStream>> {
        Box::pin(async move {
            let NativeStream { inner, tls } = *self;
            match inner {
                Inner::Plain(tcp) => {
                    let s = handshake(&tls, &host, tcp).await?;
                    Ok(Box::new(NativeStream { inner: Inner::Tls(Box::new(s)), tls }) as BoxStream)
                }
                Inner::Tls(_) => Err(io::Error::other("connection is already using TLS")),
            }
        })
    }
}

impl AsyncRead for NativeStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match &mut self.inner {
            Inner::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Inner::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for NativeStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match &mut self.inner {
            Inner::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Inner::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.inner {
            Inner::Plain(s) => Pin::new(s).poll_flush(cx),
            Inner::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.inner {
            Inner::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Inner::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

/// Outbound TCP with implicit TLS / STARTTLS / plaintext.
pub struct NativeNet {
    pub tls: TlsConnector,
    pub allow_private_mail: bool,
    pub allow_plaintext_mail: bool,
}

#[async_trait(?Send)]
impl Net for NativeNet {
    async fn connect(&self, host: &str, port: u16, transport: Transport) -> io::Result<BoxStream> {
        if matches!(transport, Transport::Plain) && !self.allow_plaintext_mail {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Mail transport requires TLS"));
        }
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, async {
            let addresses: Vec<_> = tokio::net::lookup_host((host, port))
                .await?
                .filter(|addr| self.allow_private_mail || wireshock_backend::net::public_address(addr.ip()))
                .collect();
            if addresses.is_empty() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "No allowed mail destination"));
            }
            TcpStream::connect(addresses.as_slice()).await
        })
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connection timed out"))??;
        let _ = tcp.set_nodelay(true);
        let inner = match transport {
            Transport::Tls => Inner::Tls(Box::new(handshake(&self.tls, host, tcp).await?)),
            Transport::StartTls | Transport::Plain => Inner::Plain(tcp),
        };
        Ok(Box::new(NativeStream { inner, tls: self.tls.clone() }))
    }
}

/// reqwest-backed HTTPS client.
pub struct ReqwestHttp(pub reqwest::Client);

struct PublicDns;

impl reqwest::dns::Resolve for PublicDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| wireshock_backend::net::public_address(addr.ip()))
                .collect();
            if addresses.is_empty() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "No allowed HTTP destination").into());
            }
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn allowed_http_url(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && match url.host() {
            Some(url::Host::Domain(_)) => true,
            Some(url::Host::Ipv4(ip)) => wireshock_backend::net::public_address(ip.into()),
            Some(url::Host::Ipv6(ip)) => wireshock_backend::net::public_address(ip.into()),
            None => false,
        }
}

pub fn http_client() -> reqwest::Client {
    build_http_client(reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 3 || !allowed_http_url(attempt.url()) {
            attempt.stop()
        } else {
            attempt.follow()
        }
    }))
}

fn build_http_client(redirect: reqwest::redirect::Policy) -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("WireShock/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .no_proxy()
        .dns_resolver(Arc::new(PublicDns))
        .redirect(redirect)
        .build()
        .expect("HTTP client")
}

#[async_trait(?Send)]
impl HttpClient for ReqwestHttp {
    async fn fetch(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let url = url::Url::parse(&req.url).map_err(|_| "Invalid outbound URL")?;
        if !allowed_http_url(&url) {
            return Err("HTTP destination is unavailable".into());
        }
        request(&self.0, req, url).await
    }

    async fn fetch_image(&self, req: HttpRequest) -> Result<wireshock_backend::image_proxy::ImageFetch, String> {
        use wireshock_backend::image_proxy::{ImageFetch, MAX_IMAGE_BYTES};

        let url = url::Url::parse(&req.url).map_err(|_| "Invalid image URL")?;
        let mut resp = send(no_redirect_client(), req, url).await?;
        match resp.status().as_u16() {
            301 | 302 | 303 | 307 | 308 => {
                return resp.headers().get(reqwest::header::LOCATION)
                    .and_then(|location| location.to_str().ok())
                    .map(|location| ImageFetch::Redirect(location.to_owned()))
                    .ok_or_else(|| "Missing image redirect".into());
            }
            200 => {}
            _ => return Err("Image request failed".into()),
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
            if body.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                return Err("Image exceeds size limit".into());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(ImageFetch::Body(body))
    }

    async fn fetch_unsubscribe(&self, req: HttpRequest) -> Result<u16, String> {
        let url = wireshock_backend::tenant::unsubscribe::endpoint(&req.url)
            .ok_or("Invalid unsubscribe endpoint")?;
        Ok(send(no_redirect_client(), req, url).await?.status().as_u16())
    }

    async fn fetch_reply(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let url = wireshock_backend::tenant::reply::endpoint(&req.url).map_err(|_| "Invalid reply endpoint")?;
        request(no_redirect_client(), req, url).await
    }
}

fn no_redirect_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| build_http_client(reqwest::redirect::Policy::none()))
}

async fn send(client: &reqwest::Client, req: HttpRequest, url: url::Url) -> Result<reqwest::Response, String> {
    let mut b = client
        .request(req.method, url)
        .timeout(Duration::from_millis(req.timeout_ms.max(1)));
    for (k, v) in &req.headers {
        b = b.header(k, v);
    }
    if let Some(body) = req.body {
        b = b.body(body);
    }
    b.send().await.map_err(|e| e.without_url().to_string())
}

async fn request(client: &reqwest::Client, req: HttpRequest, url: url::Url) -> Result<HttpResponse, String> {
    let mut resp = send(client, req, url).await?;
    let status = resp.status().as_u16();
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
        if body.len().saturating_add(chunk.len()) > 2 * 1024 * 1024 {
            return Err("Outbound HTTP response exceeds 2 MiB".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(HttpResponse { status, body })
}

pub struct TokioRuntime;

#[async_trait(?Send)]
impl Runtime for TokioRuntime {
    async fn sleep(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}
