//! Transactional email (sign-in links + 6-digit codes).
//!
//! Delivery is a [`Mailer`] provided by the adapter: SMTP submission via our
//! own `wireshock-mail` client ([`SmtpMailer`], both platforms), the Resend
//! HTTP API ([`ResendMailer`]), or Cloudflare's Email Service binding
//! (`apps/api`). With none configured, the link is logged and, in dev mode,
//! returned to the client.

use async_trait::async_trait;
use serde_json::json;
use wireshock_types::{Address, ServerConfig};

use std::rc::Rc;

use crate::platform::{HttpClient, HttpRequest, Mailer, Net, Runtime};
use crate::util::{html_escape, now_ms};

pub const DEFAULT_FROM: &str = "WireShock <noreply@wireshock.com>";

#[derive(Debug, Clone)]
pub struct Email {
    pub to: String,
    pub subject: String,
    pub text: String,
    pub html: String,
}

/// Parse `Name <addr@host>` or a bare address.
pub fn parse_from(from: &str) -> Address {
    match (from.find('<'), from.rfind('>')) {
        (Some(l), Some(r)) if l < r => Address {
            name: Some(from[..l].trim().trim_matches('"').to_string()).filter(|n| !n.is_empty()),
            email: from[l + 1..r].trim().to_string(),
        },
        _ => Address {
            name: None,
            email: from.trim().to_string(),
        },
    }
}

/// Build the RFC 5322 message for an [`Email`] (text + HTML alternative).
pub fn build_raw(from: &Address, email: &Email) -> Vec<u8> {
    use wireshock_mail::mime::{build_message, OutgoingMessage};
    let to = [Address {
        name: None,
        email: email.to.clone(),
    }];
    let domain = crate::util::email_domain(&from.email).unwrap_or_else(|| "wireshock.com".into());
    let (raw, _) = build_message(&OutgoingMessage {
        from,
        to: &to,
        cc: &[],
        bcc: &[],
        subject: &email.subject,
        text: &email.text,
        html: Some(&email.html),
        in_reply_to: None,
        references: &[],
        attachments: &[],
        message_id_domain: &domain,
        date: now_ms(),
    });
    raw
}

// ---------------------------------------------------------------------------
// SMTP submission (any platform with a [`crate::platform::Net`])
// ---------------------------------------------------------------------------

pub struct SmtpMailer {
    pub net: Rc<dyn Net>,
    pub rt: Rc<dyn Runtime>,
    /// EHLO name.
    pub ehlo: String,
    pub server: ServerConfig,
    pub username: Option<String>,
    pub password: Option<String>,
    pub from: Address,
}

#[async_trait(?Send)]
impl Mailer for SmtpMailer {
    fn kind(&self) -> &'static str {
        "smtp"
    }

    async fn send(&self, email: &Email) -> Result<(), String> {
        let raw = build_raw(&self.from, email);
        let fut = async {
            let mut client = crate::net::smtp_connect(&*self.net, &self.ehlo, &self.server).await?;
            if let (Some(u), Some(p)) = (&self.username, &self.password) {
                client.login(u, p).await?;
            }
            client.send(&self.from.email, std::slice::from_ref(&email.to), &raw).await?;
            let _ = client.quit().await;
            Ok::<_, wireshock_mail::MailError>(())
        };
        match crate::util::timeout(&*self.rt, 20_000, fut).await {
            Some(Ok(())) => Ok(()),
            Some(Err(e)) => Err(format!("SMTP: {e}")),
            None => Err("SMTP: timed out".into()),
        }
    }
}

// ---------------------------------------------------------------------------
// Resend HTTP API
// ---------------------------------------------------------------------------

pub struct ResendMailer {
    pub http: Rc<dyn HttpClient>,
    pub api_key: String,
    pub from: String,
}

#[async_trait(?Send)]
impl Mailer for ResendMailer {
    fn kind(&self) -> &'static str {
        "resend"
    }

    async fn send(&self, email: &Email) -> Result<(), String> {
        let body = json!({
            "from": self.from,
            "to": [email.to],
            "subject": email.subject,
            "text": email.text,
            "html": email.html,
        });
        let resp = self
            .http
            .fetch(HttpRequest {
                method: ::http::Method::POST,
                url: "https://api.resend.com/emails".into(),
                headers: vec![
                    ("Authorization".into(), format!("Bearer {}", self.api_key)),
                    ("Content-Type".into(), "application/json".into()),
                ],
                body: Some(body.to_string().into_bytes()),
                timeout_ms: 15_000,
            })
            .await?;
        if (200..300).contains(&resp.status) {
            Ok(())
        } else {
            Err(format!("Resend HTTP {}: {}", resp.status, String::from_utf8_lossy(&resp.body)))
        }
    }
}

// ---------------------------------------------------------------------------
// Templates
// ---------------------------------------------------------------------------

const ACCENT: &str = "#6D5CFF";

/// The sign-in email (HTML + plain text): a link and a 6-digit code.
pub fn magic_link_email(to: &str, link: &str, code: &str) -> Email {
    let text = format!(
        "Sign in to WireShock\n\n\
         Use the link below to sign in as {to}:\n\n\
         {link}\n\n\
         Or enter this code: {code}\n\n\
         The link and code expire in 15 minutes and can only be used once.\n\n\
         If you didn't request this email, you can safely ignore it. Nobody can sign in without the link.\n\n\
         WireShock - fast, free email for all your accounts\n\
         https://wireshock.com\n"
    );
    let link_h = html_escape(link);
    let code_h = html_escape(code);
    let to_h = html_escape(to);
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="color-scheme" content="light dark">
<meta name="supported-color-schemes" content="light dark">
<title>Sign in to WireShock</title>
</head>
<body style="margin:0;padding:0;background:#f4f4f7;-webkit-text-size-adjust:100%;">
<div style="display:none;max-height:0;overflow:hidden;opacity:0;color:transparent;">Your WireShock sign-in code is {code_h}. It expires in 15 minutes.</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="background:#f4f4f7;">
  <tr>
    <td align="center" style="padding:40px 16px;">
      <table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="max-width:480px;">
        <tr>
          <td style="padding:0 8px 24px 8px;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif;">
            <span style="display:inline-block;width:28px;height:28px;border-radius:8px;background:{ACCENT};color:#ffffff;font-weight:800;font-size:16px;line-height:28px;text-align:center;vertical-align:middle;">&#9889;</span>
            <span style="font-size:20px;font-weight:800;letter-spacing:-0.3px;color:#14141f;vertical-align:middle;padding-left:8px;">WireShock</span>
          </td>
        </tr>
        <tr>
          <td style="background:#ffffff;border-radius:16px;padding:36px 32px;box-shadow:0 1px 3px rgba(20,20,31,0.08);font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif;color:#14141f;">
            <h1 style="margin:0 0 12px 0;font-size:24px;line-height:1.25;font-weight:700;letter-spacing:-0.3px;">Sign in to WireShock</h1>
            <p style="margin:0 0 28px 0;font-size:15px;line-height:1.6;color:#4a4a5a;">Click the button below to sign in as <strong style="color:#14141f;">{to_h}</strong>.</p>
            <table role="presentation" cellpadding="0" cellspacing="0" border="0">
              <tr>
                <td align="center" bgcolor="{ACCENT}" style="border-radius:10px;">
                  <a href="{link_h}" target="_blank" style="display:inline-block;padding:14px 28px;font-size:16px;font-weight:600;color:#ffffff;text-decoration:none;border-radius:10px;background:{ACCENT};">Sign in to WireShock</a>
                </td>
              </tr>
            </table>
            <p style="margin:28px 0 8px 0;font-size:15px;line-height:1.6;color:#4a4a5a;">Or enter this code in the app:</p>
            <p style="margin:0;font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:30px;font-weight:700;letter-spacing:6px;color:#14141f;">{code_h}</p>
            <p style="margin:24px 0 0 0;font-size:13px;line-height:1.6;color:#6b6b7b;">The link and code expire in <strong>15 minutes</strong> and can only be used once.</p>
            <p style="margin:16px 0 0 0;font-size:13px;line-height:1.6;color:#6b6b7b;">Button not working? Paste this link into your browser:<br>
              <a href="{link_h}" style="color:{ACCENT};word-break:break-all;">{link_h}</a></p>
            <hr style="border:none;border-top:1px solid #ececf1;margin:28px 0 20px 0;">
            <p style="margin:0;font-size:13px;line-height:1.6;color:#6b6b7b;">If you didn't request this email, you can safely ignore it. Nobody can sign in without this link.</p>
          </td>
        </tr>
        <tr>
          <td align="center" style="padding:24px 8px 0 8px;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif;font-size:12px;line-height:1.6;color:#8e8e9e;">
            WireShock &middot; Fast, free email for all your accounts<br>
            <a href="https://wireshock.com" style="color:#8e8e9e;text-decoration:underline;">wireshock.com</a>
          </td>
        </tr>
      </table>
    </td>
  </tr>
</table>
</body>
</html>"#
    );
    Email {
        to: to.to_string(),
        subject: format!("{code} is your WireShock sign-in code"),
        text,
        html,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_parsing() {
        let a = parse_from("WireShock <noreply@wireshock.com>");
        assert_eq!(a.name.as_deref(), Some("WireShock"));
        assert_eq!(a.email, "noreply@wireshock.com");
        assert_eq!(parse_from("x@y.z").email, "x@y.z");
    }

    #[test]
    fn template_escapes_and_contains_link() {
        let e = magic_link_email("a<b>@x.io", "https://app.wireshock.com/api/auth/magic/verify?token=abc&x=1", "042917");
        assert!(e.html.contains("042917"));
        assert!(e.text.contains("Or enter this code: 042917"));
        assert!(e.subject.starts_with("042917"));
        assert!(e.html.contains("token=abc&amp;x=1"));
        assert!(e.html.contains("a&lt;b&gt;@x.io"));
        assert!(e.text.contains("token=abc&x=1"));
        assert!(e.html.contains("15 minutes"));
    }
}
