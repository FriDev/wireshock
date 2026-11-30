//! Live smoke test against Gmail (greeting + capabilities only, no login).
//! Run with: `cargo test -p wireshock-mail --test live_smoke -- --ignored --nocapture`

use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_rustls::rustls::{pki_types::ServerName, ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;
use wireshock_mail::imap::ImapClient;
use wireshock_mail::pop3::Pop3Client;
use wireshock_mail::smtp::SmtpClient;

async fn tls(host: &'static str, port: u16) -> tokio_rustls::client::TlsStream<TcpStream> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = TcpStream::connect((host, port)).await.expect("connect");
    TlsConnector::from(Arc::new(cfg))
        .connect(ServerName::try_from(host).unwrap(), tcp)
        .await
        .expect("tls")
}

#[tokio::test]
#[ignore = "network: connects to Gmail"]
async fn gmail_imap_smtp_pop3_greetings() {
    let imap = ImapClient::connect(tls("imap.gmail.com", 993).await).await.unwrap();
    println!("IMAP caps: {:?}", imap.capabilities().atoms);
    assert!(imap.capabilities().has("IMAP4REV1"));
    assert!(imap.capabilities().has("AUTH=XOAUTH2"));
    imap.logout().await.unwrap();

    // Real XOAUTH2 failure flow (bogus token): `+ <base64 json>` -> empty line -> NO.
    let mut imap = ImapClient::connect(tls("imap.gmail.com", 993).await).await.unwrap();
    let e = imap.authenticate_xoauth2("wireshock.smoke@gmail.com", "bogus").await.unwrap_err();
    println!("IMAP XOAUTH2 failure: {e}");
    assert!(e.is_auth());
    let mut smtp = SmtpClient::connect(tls("smtp.gmail.com", 465).await, "wireshock.com").await.unwrap();
    let e = smtp.authenticate_xoauth2("wireshock.smoke@gmail.com", "bogus").await.unwrap_err();
    println!("SMTP XOAUTH2 failure: {e}");
    assert!(e.is_auth());

    let smtp = SmtpClient::connect(tls("smtp.gmail.com", 465).await, "wireshock.com").await.unwrap();
    println!("SMTP ext: {:?}", smtp.ehlo().extensions);
    assert!(smtp.ehlo().auth_mechanisms().iter().any(|m| m == "XOAUTH2"));
    smtp.quit().await.unwrap();

    let pop = Pop3Client::connect(tls("pop.gmail.com", 995).await).await.unwrap();
    println!("POP3 capa: {:?}", pop.capabilities());
    assert!(pop.capabilities().iter().any(|c| c == "UIDL"));
    pop.quit().await.unwrap();

    // Plain-port STARTTLS on submission: only check the handoff point.
    let tcp = TcpStream::connect(("smtp.gmail.com", 587)).await.unwrap();
    let smtp = SmtpClient::connect(tcp, "wireshock.com").await.unwrap();
    assert!(smtp.ehlo().has("STARTTLS"));
    let _plain = smtp.starttls().await.unwrap();
}
