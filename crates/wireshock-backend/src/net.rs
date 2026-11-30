//! Mail protocol connections over the platform [`Net`]: implicit TLS,
//! STARTTLS upgrade, or plaintext.

use std::io;

use wireshock_mail::imap::ImapClient;
use wireshock_mail::pop3::Pop3Client;
use wireshock_mail::smtp::SmtpClient;
use wireshock_mail::{MailError, Result};
use wireshock_types::{Security, ServerConfig};

use crate::platform::{BoxStream, Net, Transport};

pub type Imap = ImapClient<BoxStream>;
pub type Pop3 = Pop3Client<BoxStream>;
pub type Smtp = SmtpClient<BoxStream>;

fn transport(s: Security) -> Transport {
    match s {
        Security::Tls => Transport::Tls,
        Security::Starttls => Transport::StartTls,
        Security::None => Transport::Plain,
    }
}

async fn open(net: &dyn Net, cfg: &ServerConfig) -> Result<BoxStream> {
    let host = cfg.host.trim();
    if host.is_empty() || cfg.port == 0 {
        return Err(MailError::Unsupported("server host and port are required".into()));
    }
    net.connect(host, cfg.port, transport(cfg.security))
        .await
        .map_err(|e| MailError::Io(io::Error::new(e.kind(), format!("connect {host}:{}: {e}", cfg.port))))
}

async fn upgrade(stream: BoxStream, cfg: &ServerConfig) -> Result<BoxStream> {
    stream
        .start_tls(cfg.host.trim().to_string())
        .await
        .map_err(|e| MailError::Io(io::Error::new(e.kind(), format!("TLS with {}: {e}", cfg.host))))
}

pub async fn imap_connect(net: &dyn Net, cfg: &ServerConfig) -> Result<Imap> {
    let client = ImapClient::connect(open(net, cfg).await?).await?;
    match cfg.security {
        Security::Starttls => {
            let plain = client.starttls().await?;
            ImapClient::after_tls(upgrade(plain, cfg).await?).await
        }
        _ => Ok(client),
    }
}

pub async fn pop3_connect(net: &dyn Net, cfg: &ServerConfig) -> Result<Pop3> {
    let client = Pop3Client::connect(open(net, cfg).await?).await?;
    match cfg.security {
        Security::Starttls => {
            let plain = client.stls().await?;
            Pop3Client::after_tls(upgrade(plain, cfg).await?).await
        }
        _ => Ok(client),
    }
}

pub async fn smtp_connect(net: &dyn Net, ehlo: &str, cfg: &ServerConfig) -> Result<Smtp> {
    let client = SmtpClient::connect(open(net, cfg).await?, ehlo).await?;
    match cfg.security {
        Security::Starttls => {
            let plain = client.starttls().await?;
            SmtpClient::after_tls(upgrade(plain, cfg).await?, ehlo).await
        }
        _ => Ok(client),
    }
}
