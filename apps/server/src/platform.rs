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
}

#[async_trait(?Send)]
impl Net for NativeNet {
    async fn connect(&self, host: &str, port: u16, transport: Transport) -> io::Result<BoxStream> {
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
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

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("WireShock/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
        .expect("HTTP client")
}

#[async_trait(?Send)]
impl HttpClient for ReqwestHttp {
    async fn fetch(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let mut b = self
            .0
            .request(req.method, &req.url)
            .timeout(Duration::from_millis(req.timeout_ms.max(1)));
        for (k, v) in &req.headers {
            b = b.header(k, v);
        }
        if let Some(body) = req.body {
            b = b.body(body);
        }
        let resp = b.send().await.map_err(|e| {
            if e.is_timeout() {
                format!("request to {} timed out", req.url)
            } else {
                format!("request to {} failed: {e}", req.url)
            }
        })?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
        Ok(HttpResponse { status, body })
    }
}

pub struct TokioRuntime;

#[async_trait(?Send)]
impl Runtime for TokioRuntime {
    async fn sleep(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}
