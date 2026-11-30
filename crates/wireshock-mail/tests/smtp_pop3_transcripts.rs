//! SMTP and POP3 client tests replaying realistic server transcripts.

mod support;

use base64::Engine;
use support::*;
use wireshock_mail::pop3::Pop3Client;
use wireshock_mail::smtp::SmtpClient;
use wireshock_mail::MailError;

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

const GMAIL_EHLO: &str = concat!(
    "250-smtp.gmail.com at your service, [203.0.113.9]\r\n",
    "250-SIZE 35882577\r\n",
    "250-8BITMIME\r\n",
    "250-AUTH LOGIN PLAIN XOAUTH2 PLAIN-CLIENTTOKEN OAUTHBEARER XOAUTH\r\n",
    "250-ENHANCEDSTATUSCODES\r\n",
    "250-PIPELINING\r\n",
    "250-CHUNKING\r\n",
    "250 SMTPUTF8\r\n"
);

#[tokio::test]
async fn gmail_smtp_xoauth2_and_pipelined_send() {
    let ir = wireshock_mail::oauth::xoauth2("ann@gmail.com", "tok");
    let msg = b"From: ann@gmail.com\nTo: bob@example.com\nSubject: dots\n\n.one dot\n..two dots\nend";
    let data = b"From: ann@gmail.com\r\nTo: bob@example.com\r\nSubject: dots\r\n\r\n..one dot\r\n...two dots\r\nend\r\n.\r\n";
    let script = vec![
        s("220 smtp.gmail.com ESMTP d9443c01a7336-21c3b2f9a1bsm12345pfb.42 - gsmtp\r\n"),
        c("EHLO app.wireshock.com"),
        s(GMAIL_EHLO),
        c(&format!("AUTH XOAUTH2 {ir}")),
        s("235 2.7.0 Accepted\r\n"),
        // Pipelined MAIL + RCPTs arrive together.
        c(&format!("MAIL FROM:<ann@gmail.com> SIZE={}", msg.len())),
        c("RCPT TO:<bob@example.com>"),
        c("RCPT TO:<carol@example.net>"),
        s("250 2.1.0 OK d9443c01a7336-21c3b2f9a1bsm12345pfb.42 - gsmtp\r\n250 2.1.5 OK d9443c01 - gsmtp\r\n250 2.1.5 OK d9443c01 - gsmtp\r\n"),
        c("DATA"),
        s("354 Go ahead d9443c01a7336-21c3b2f9a1bsm12345pfb.42 - gsmtp\r\n"),
        cb(data),
        s("250 2.0.0 OK  1732900000 d9443c01a7336-21c3b2f9a1bsm12345pfb.42 - gsmtp\r\n"),
        c("QUIT"),
        s("221 2.0.0 closing connection d9443c01 - gsmtp\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = SmtpClient::connect(stream, "app.wireshock.com").await.unwrap();
        assert!(c.ehlo().has("PIPELINING"));
        assert!(c.ehlo().has("smtputf8"));
        assert_eq!(c.ehlo().auth_mechanisms()[2], "XOAUTH2");
        c.authenticate_xoauth2("ann@gmail.com", "tok").await.unwrap();
        let reply = c
            .send("ann@gmail.com", &["bob@example.com".into(), "<carol@example.net>".into()], msg)
            .await
            .unwrap();
        assert!(reply.starts_with("2.0.0 OK"));
        c.quit().await.unwrap();
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn gmail_smtp_xoauth2_failure() {
    let ir = wireshock_mail::oauth::xoauth2("ann@gmail.com", "expired");
    let script = vec![
        s("220 smtp.gmail.com ESMTP x - gsmtp\r\n"),
        c("EHLO localhost"),
        s(GMAIL_EHLO),
        c(&format!("AUTH XOAUTH2 {ir}")),
        s("334 eyJzdGF0dXMiOiI0MDAiLCJzY2hlbWVzIjoiQmVhcmVyIiwic2NvcGUiOiJodHRwczovL21haWwuZ29vZ2xlLmNvbS8ifQ==\r\n"),
        c(""),
        s("535-5.7.8 Username and Password not accepted. For more information, go to\r\n535 5.7.8  https://support.google.com/mail/?p=BadCredentials x - gsmtp\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        // Invalid HELO name is replaced by "localhost".
        let mut c = SmtpClient::connect(stream, "bad name!").await.unwrap();
        let e = c.authenticate_xoauth2("ann@gmail.com", "expired").await.unwrap_err();
        assert!(e.is_auth(), "{e:?}");
        let m = e.to_string();
        assert!(m.contains("535") && m.contains("BadCredentials") && m.contains("\"status\":\"400\""), "{m}");
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn outlook_starttls_auth_login_and_rejected_recipient() {
    let script = vec![
        s("220 AM0PR02CA0001.outlook.office365.com Microsoft ESMTP MAIL Service ready at Sun, 29 Nov 2026 10:00:00 +0000\r\n"),
        c("EHLO wireshock.com"),
        s("250-AM0PR02CA0001.outlook.office365.com Hello [203.0.113.9]\r\n250-SIZE 157286400\r\n250-PIPELINING\r\n250-DSN\r\n250-ENHANCEDSTATUSCODES\r\n250-STARTTLS\r\n250-8BITMIME\r\n250-BINARYMIME\r\n250-CHUNKING\r\n250 SMTPUTF8\r\n"),
        c("STARTTLS"),
        s("220 2.0.0 SMTP server ready\r\n"),
        // (TLS) then EHLO again
        c("EHLO wireshock.com"),
        s("250-AM0PR02CA0001.outlook.office365.com Hello [203.0.113.9]\r\n250-SIZE 157286400\r\n250-DSN\r\n250-ENHANCEDSTATUSCODES\r\n250-AUTH LOGIN XOAUTH2\r\n250-8BITMIME\r\n250 SMTPUTF8\r\n"),
        c("AUTH LOGIN"),
        s("334 VXNlcm5hbWU6\r\n"),
        c(&b64("someone@contoso.com")),
        s("334 UGFzc3dvcmQ6\r\n"),
        c(&b64("pw")),
        s("235 2.7.0 Authentication successful\r\n"),
        // No PIPELINING after TLS: sequential, 8-bit body.
        c("MAIL FROM:<someone@contoso.com> SIZE=17 BODY=8BITMIME"),
        s("250 2.1.0 Sender OK\r\n"),
        c("RCPT TO:<ok@contoso.com>"),
        s("250 2.1.5 Recipient OK\r\n"),
        c("RCPT TO:<nobody@contoso.com>"),
        s("550 5.1.10 RESOLVER.ADR.RecipientNotFound; Recipient not found by SMTP address lookup\r\n"),
        c("RSET"),
        s("250 2.0.0 Resetting\r\n"),
        // Next attempt: auth required on MAIL FROM -> Auth error
        c("MAIL FROM:<someone@contoso.com> SIZE=6"),
        s("530 5.7.57 Client not authenticated to send mail. [AM0PR02CA0001]\r\n"),
        c("RSET"),
        s("250 2.0.0 Resetting\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let c = SmtpClient::connect(stream, "wireshock.com").await.unwrap();
        assert!(c.ehlo().has("STARTTLS"));
        let raw = c.starttls().await.unwrap();
        let mut c = SmtpClient::after_tls(raw, "wireshock.com").await.unwrap();
        assert!(!c.ehlo().has("PIPELINING"));
        c.login("someone@contoso.com", "pw").await.unwrap();
        let e = c
            .send("someone@contoso.com", &["ok@contoso.com".into(), "nobody@contoso.com".into()], "Subject: é\r\n\r\nhi".as_bytes())
            .await
            .unwrap_err();
        assert!(matches!(e, MailError::Server(ref m) if m.contains("nobody@contoso.com") && m.contains("5.1.10")), "{e:?}");
        let e = c.send("someone@contoso.com", &["ok@contoso.com".into()], b"x\r\n\r\ny").await.unwrap_err();
        assert!(e.is_auth(), "{e:?}");
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn smtp_auth_plain_failure_and_helo_fallback() {
    let script = vec![
        s("220-mail.example.org ESMTP Postfix\r\n220 welcome\r\n"),
        c("EHLO localhost"),
        s("502 5.5.2 Error: command not recognized\r\n"),
        c("HELO localhost"),
        s("250 mail.example.org\r\n"),
        c(&format!("AUTH PLAIN {}", b64("\0joe\0wrong"))),
        s("535 5.7.8 Error: authentication failed: authentication failure\r\n"),
        c(&format!("AUTH PLAIN {}", b64("\0joe\0right"))),
        s("334 \r\n"),
        c(&b64("\0joe\0right")),
        s("235 2.7.0 Authentication successful\r\n"),
        c("MAIL FROM:<joe@example.org>"),
        s("250 2.1.0 Ok\r\n"),
        c("RCPT TO:<x@example.org>"),
        s("250 2.1.5 Ok\r\n"),
        c("DATA"),
        s("354 End data with <CR><LF>.<CR><LF>\r\n"),
        cb(b"Subject: t\r\n\r\n..\r\n.\r\n"),
        s("250 2.0.0 Ok: queued as 4ZXyz12abc\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = SmtpClient::connect(stream, "").await.unwrap();
        assert!(c.ehlo().extensions.is_empty());
        let e = c.login("joe", "wrong").await.unwrap_err();
        assert!(e.is_auth());
        c.login("joe", "right").await.unwrap();
        // Message consisting of a lone "." line is stuffed to "..".
        let r = c.send("joe@example.org", &["x@example.org".into()], b"Subject: t\r\n\r\n.").await.unwrap();
        assert!(r.contains("queued as"));
        assert!(c.send("joe@example.org", &["bad\r\nRCPT TO:<x>".into()], b"x").await.is_err());
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn gmail_pop3_session() {
    let top = "Return-Path: <bob@example.com>\r\nSubject: hello\r\nFrom: bob@example.com\r\n\r\n..dot line\r\nsecond\r\n";
    let script = vec![
        s("+OK Gpop ready for requests from 203.0.113.9 a1mb12345xyz\r\n"),
        c("CAPA"),
        s("+OK Capability list follows\r\nUSER\r\nRESP-CODES\r\nEXPIRE 0\r\nLOGIN-DELAY 300\r\nTOP\r\nUIDL\r\nX-GOOGLE-RICO\r\nSASL PLAIN XOAUTH2 OAUTHBEARER\r\n.\r\n"),
        c("USER recent:ann@gmail.com"),
        s("+OK send PASS\r\n"),
        c("PASS app pass word"),
        s("+OK Welcome.\r\n"),
        c("STAT"),
        s("+OK 2 7212\r\n"),
        c("UIDL"),
        s("+OK\r\n1 GmailId18c2f1a2b3c4d5e6\r\n2 GmailId18c2f1a2b3c4d5e7\r\n.\r\n"),
        c("LIST"),
        s("+OK 2 messages (7212 octets)\r\n1 3606\r\n2 3606\r\n.\r\n"),
        c("TOP 1 2"),
        s(&format!("+OK message follows\r\n{top}.\r\n")),
        c("RETR 2"),
        s("+OK message follows\r\nSubject: x\r\n\r\nbody\r\n.\r\n"),
        c("DELE 2"),
        s("+OK marked for deletion\r\n"),
        c("DELE 9"),
        s("-ERR no such message\r\n"),
        c("QUIT"),
        s("+OK Farewell.\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = Pop3Client::connect(stream).await.unwrap();
        assert!(c.capabilities().iter().any(|l| l == "UIDL"));
        c.login("recent:ann@gmail.com", "app pass word").await.unwrap();
        assert_eq!(c.stat().await.unwrap(), (2, 7212));
        let u = c.uidl().await.unwrap();
        assert_eq!(u[1], (2, "GmailId18c2f1a2b3c4d5e7".to_string()));
        assert_eq!(c.list().await.unwrap(), vec![(1, 3606), (2, 3606)]);
        let t = c.top(1, 2).await.unwrap();
        assert_eq!(String::from_utf8(t).unwrap(), top.replace("..dot", ".dot"));
        assert_eq!(c.retr(2).await.unwrap(), b"Subject: x\r\n\r\nbody\r\n");
        c.dele(2).await.unwrap();
        assert!(matches!(c.dele(9).await, Err(MailError::Server(_))));
        c.quit().await.unwrap();
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn pop3_failures_and_fallbacks() {
    let ir = wireshock_mail::oauth::xoauth2("ann@gmail.com", "expired");
    let script = vec![
        s("+OK POP3 server ready <1896.697170952@dbc.mtview.ca.us>\r\n"),
        c("CAPA"),
        s("+OK\r\nSASL PLAIN XOAUTH2\r\nSTLS\r\n.\r\n"),
        // No USER capability -> AUTH PLAIN directly
        c(&format!("AUTH PLAIN {}", b64("\0joe\0bad"))),
        s("-ERR [AUTH] Authentication failed.\r\n"),
        c(&format!("AUTH PLAIN {}", b64("\0joe\0busy"))),
        s("-ERR [IN-USE] Mailbox locked by another session\r\n"),
        c(&format!("AUTH XOAUTH2 {ir}")),
        s("+ eyJzdGF0dXMiOiI0MDAiLCJzY2hlbWVzIjoiQmVhcmVyIn0=\r\n"),
        c(""),
        s("-ERR [AUTH] Invalid credentials.\r\n"),
        c("STLS"),
        s("+OK Begin TLS negotiation\r\n"),
        // (TLS) after_tls issues CAPA again
        c("CAPA"),
        s("-ERR unknown command\r\n"),
        c("USER joe"),
        s("-ERR USER disabled, use SASL\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = Pop3Client::connect(stream).await.unwrap();
        let e = c.login("joe", "bad").await.unwrap_err();
        assert!(e.is_auth(), "{e:?}");
        let e = c.login("joe", "busy").await.unwrap_err();
        assert!(matches!(e, MailError::Server(_)), "{e:?}");
        let e = c.authenticate_xoauth2("ann@gmail.com", "expired").await.unwrap_err();
        assert!(e.is_auth() && e.to_string().contains("\"status\":\"400\""), "{e:?}");
        let raw = c.stls().await.unwrap();
        let mut c = Pop3Client::after_tls(raw).await.unwrap();
        assert!(c.capabilities().is_empty());
        // CAPA unsupported -> try USER; rejected and no SASL known -> Auth
        let e = c.login("joe", "pw").await.unwrap_err();
        assert!(e.is_auth());
    };
    tokio::join!(client, server);
}
