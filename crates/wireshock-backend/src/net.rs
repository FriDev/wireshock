//! Mail protocol connections over the platform [`Net`]: implicit TLS,
//! STARTTLS upgrade, or plaintext.

use std::io;

use wireshock_mail::imap::ImapClient;
use wireshock_mail::pop3::Pop3Client;
use wireshock_mail::smtp::SmtpClient;
use wireshock_mail::{MailError, Result};
use wireshock_types::{Security, ServerConfig};

use crate::platform::{BoxStream, Net, Transport};

/// Reject local, shared, special-purpose and non-unicast IP ranges.
pub fn public_address(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => !matches!(ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0 | 168, ..]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
        ),
        std::net::IpAddr::V6(ip) => {
            if let Some(ip) = ip.to_ipv4_mapped() {
                return public_address(ip.into());
            }
            let [first, second, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&first)
                && first != 0x2002
                && !(first == 0x2001 && (second <= 0x01ff || second == 0x0db8))
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::public_address;

    #[test]
    fn egress_classification_rejects_private_and_translated_addresses() {
        for host in ["127.0.0.1", "10.0.0.1", "169.254.169.254", "100.64.0.1",
                     "::1", "::ffff:10.0.0.1", "64:ff9b::a00:1", "fd00::1", "fe80::1"] {
            assert!(!public_address(host.parse().unwrap()), "{host}");
        }
        for host in ["1.1.1.1", "2001:4860:4860::8888"] {
            assert!(public_address(host.parse().unwrap()), "{host}");
        }
    }
}
