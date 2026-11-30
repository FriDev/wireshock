//! WireShock mail engine.
//!
//! Runtime-agnostic protocol clients that work over any
//! `tokio::io::AsyncRead + AsyncWrite + Unpin` stream. In production the
//! stream is a Cloudflare Workers TCP `Socket` (TLS handled by the runtime via
//! `SecureTransport::On` or `Socket::start_tls()` for STARTTLS); in tests it is
//! a `tokio::io::duplex` pipe or a `TcpStream`.
//!
//! No `tokio` runtime, timers, threads or OS APIs may be used outside of
//! `#[cfg(test)]` — this crate must compile for `wasm32-unknown-unknown`.
//!
//! STARTTLS pattern (the stream is consumed by the TLS upgrade):
//! ```ignore
//! let client = ImapClient::connect(plain_socket).await?;   // reads greeting
//! let plain = client.starttls().await?;                    // sends STARTTLS, returns stream
//! let tls = plain.start_tls();                             // runtime upgrade
//! let mut client = ImapClient::after_tls(tls).await?;      // re-reads CAPABILITY
//! ```

pub mod autoconfig;
pub mod error;
pub mod ical;
pub mod imap;
pub mod imap_proto;
mod io;
pub mod mime;
pub mod oauth;
pub mod pop3;
pub mod smtp;

pub use error::{MailError, Result};
