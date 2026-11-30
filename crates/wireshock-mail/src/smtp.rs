//! SMTP submission client (RFC 5321 / 6409) with ESMTP, STARTTLS, PIPELINING,
//! 8BITMIME, SMTPUTF8, and AUTH PLAIN / LOGIN / XOAUTH2.
//!
//! INTERFACE CONTRACT: the API worker codes against these signatures.

use crate::io::{normalize_crlf, trim_eol, write_all, ReadBuf};
use crate::{MailError, Result};
use base64::Engine;
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Debug, Clone, Default)]
pub struct EhloInfo {
    /// Upper-cased extension keywords with params, e.g. "AUTH PLAIN LOGIN", "SIZE 35882577".
    pub extensions: Vec<String>,
}

impl EhloInfo {
    pub fn has(&self, kw: &str) -> bool {
        self.extensions
            .iter()
            .any(|e| e.split_whitespace().next().is_some_and(|k| k.eq_ignore_ascii_case(kw)))
    }

    /// Parameters of an extension line, e.g. `params("AUTH")` -> ["PLAIN", "LOGIN"].
    pub fn params(&self, kw: &str) -> Vec<String> {
        self.extensions
            .iter()
            .find(|e| e.split_whitespace().next().is_some_and(|k| k.eq_ignore_ascii_case(kw)))
            .map(|e| e.split_whitespace().skip(1).map(str::to_string).collect())
            .unwrap_or_default()
    }

    /// Advertised SASL mechanisms (upper-case).
    pub fn auth_mechanisms(&self) -> Vec<String> {
        self.params("AUTH")
    }
}

pub struct SmtpClient<S> {
    stream: S,
    ehlo: EhloInfo,
    rbuf: ReadBuf,
}

/// One SMTP reply: code plus the text of every line.
#[derive(Debug, Clone)]
pub struct Reply {
    pub code: u16,
    pub lines: Vec<String>,
}

impl Reply {
    pub fn text(&self) -> String {
        self.lines.join(" ")
    }
    fn describe(&self) -> String {
        format!("{} {}", self.code, self.text()).trim().to_string()
    }
    fn is_positive(&self) -> bool {
        (200..400).contains(&self.code)
    }
    /// Whether a failure reply means "bad / missing credentials".
    fn is_auth_failure(&self) -> bool {
        matches!(self.code, 530 | 534 | 535 | 538)
            || (self.code >= 500 && self.lines.first().is_some_and(|l| l.starts_with("5.7.8") || l.starts_with("5.7.9")))
    }
}

fn sanitize_helo(name: &str) -> String {
    let n = name.trim();
    let ok = !n.is_empty()
        && n.len() <= 255
        && (n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            || (n.starts_with('[') && n.ends_with(']') && !n.contains(char::is_whitespace)));
    if ok {
        n.to_string()
    } else {
        "localhost".to_string()
    }
}

fn check_addr(a: &str) -> Result<&str> {
    let a = a.trim().trim_start_matches('<').trim_end_matches('>');
    if a.bytes().any(|b| b == b'\r' || b == b'\n' || b == b'<' || b == b'>' || b == b' ' || b == 0) {
        return Err(MailError::Protocol(format!("invalid address {a:?}")));
    }
    Ok(a)
}

/// Dot-stuff and terminate a message for DATA (input is normalised to CRLF
/// first).
pub fn dot_stuff(message: &[u8]) -> Vec<u8> {
    let msg = normalize_crlf(message);
    let mut out = Vec::with_capacity(msg.len() + msg.len() / 64 + 5);
    let mut at_line_start = true;
    for &b in &msg {
        if at_line_start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        at_line_start = b == b'\n';
    }
    if !out.is_empty() && !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

impl<S: AsyncRead + AsyncWrite + Unpin> SmtpClient<S> {
    fn new(stream: S) -> Self {
        SmtpClient { stream, ehlo: EhloInfo::default(), rbuf: ReadBuf::new() }
    }

    /// Read the 220 greeting and send EHLO `client_name` (fallback HELO).
    pub async fn connect(stream: S, client_name: &str) -> Result<Self> {
        let mut c = Self::new(stream);
        let greeting = c.read_reply().await?;
        if greeting.code != 220 {
            return Err(MailError::Server(greeting.describe()));
        }
        c.hello(client_name).await?;
        Ok(c)
    }

    /// Send STARTTLS and hand back the stream for the runtime TLS upgrade.
    pub async fn starttls(mut self) -> Result<S> {
        let r = self.command("STARTTLS").await?;
        if r.code != 220 {
            return Err(MailError::Server(r.describe()));
        }
        if self.rbuf.pending() > 0 {
            return Err(MailError::Protocol("unexpected data after STARTTLS".into()));
        }
        Ok(self.stream)
    }

    /// Wrap an upgraded stream and re-send EHLO (no greeting is expected).
    pub async fn after_tls(stream: S, client_name: &str) -> Result<Self> {
        let mut c = Self::new(stream);
        c.hello(client_name).await?;
        Ok(c)
    }

    pub fn ehlo(&self) -> &EhloInfo {
        &self.ehlo
    }

    async fn hello(&mut self, client_name: &str) -> Result<()> {
        let name = sanitize_helo(client_name);
        let r = self.command(&format!("EHLO {name}")).await?;
        if r.code == 250 {
            let mut exts: Vec<String> = r.lines.iter().skip(1).map(|l| l.trim().to_ascii_uppercase()).collect();
            // Old servers advertise "AUTH=LOGIN PLAIN".
            if !exts.iter().any(|e| e.split_whitespace().next() == Some("AUTH")) {
                if let Some(old) = exts.iter().find(|e| e.starts_with("AUTH=")).cloned() {
                    exts.push(format!("AUTH {}", &old[5..]));
                }
            }
            self.ehlo = EhloInfo { extensions: exts };
            return Ok(());
        }
        if r.code >= 500 {
            let r = self.command(&format!("HELO {name}")).await?;
            if r.code == 250 {
                self.ehlo = EhloInfo::default();
                return Ok(());
            }
            return Err(MailError::Server(r.describe()));
        }
        Err(MailError::Server(r.describe()))
    }

    fn auth_error(r: &Reply) -> MailError {
        if r.is_auth_failure() || (500..600).contains(&r.code) {
            MailError::Auth(r.describe())
        } else {
            MailError::Server(r.describe())
        }
    }

    /// AUTH PLAIN, falling back to AUTH LOGIN. 535 etc => `MailError::Auth`.
    pub async fn login(&mut self, username: &str, password: &str) -> Result<()> {
        let mechs = self.ehlo.auth_mechanisms();
        let has = |m: &str| mechs.iter().any(|x| x == m);
        let use_plain = has("PLAIN") || !has("LOGIN");
        if use_plain {
            let ir = base64::engine::general_purpose::STANDARD.encode(format!("\0{username}\0{password}"));
            let mut r = self.command(&format!("AUTH PLAIN {ir}")).await?;
            if r.code == 334 {
                // Server wants the response on its own line.
                r = self.command(&ir).await?;
                if r.code == 334 {
                    r = self.command("*").await?;
                }
            }
            if r.code == 235 {
                return Ok(());
            }
            // Mechanism not supported -> try LOGIN.
            if !(matches!(r.code, 502 | 504) && !has("PLAIN")) {
                return Err(Self::auth_error(&r));
            }
        }
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let r = self.command("AUTH LOGIN").await?;
        if r.code != 334 {
            return Err(Self::auth_error(&r));
        }
        let r = self.command(&b64(username)).await?;
        if r.code == 235 {
            return Ok(());
        }
        if r.code != 334 {
            return Err(Self::auth_error(&r));
        }
        let r = self.command(&b64(password)).await?;
        if r.code == 235 {
            return Ok(());
        }
        if r.code == 334 {
            let _ = self.command("*").await;
        }
        Err(Self::auth_error(&r))
    }

    /// AUTH XOAUTH2. On 334 challenge, send empty line and map to `MailError::Auth`.
    pub async fn authenticate_xoauth2(&mut self, username: &str, access_token: &str) -> Result<()> {
        let ir = crate::oauth::xoauth2(username, access_token);
        let r = self.command(&format!("AUTH XOAUTH2 {ir}")).await?;
        if r.code == 235 {
            return Ok(());
        }
        if r.code == 334 {
            // Error details as base64 JSON: {"status":"400","schemes":"Bearer",...}
            let detail = base64::engine::general_purpose::STANDARD
                .decode(r.text().trim())
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_else(|| r.text());
            let fin = self.command("").await?;
            if fin.code == 235 {
                return Ok(());
            }
            let mut msg = fin.describe();
            if !detail.is_empty() {
                msg = format!("{msg} ({detail})");
            }
            return Err(if fin.is_auth_failure() || fin.code >= 500 {
                MailError::Auth(msg)
            } else {
                MailError::Server(msg)
            });
        }
        Err(Self::auth_error(&r))
    }

    /// MAIL FROM / RCPT TO (each) / DATA with dot-stuffing. Returns server reply text.
    ///
    /// Fails (after RSET) if any recipient is rejected, so the caller never
    /// silently delivers to a subset of recipients.
    pub async fn send(&mut self, from: &str, recipients: &[String], message: &[u8]) -> Result<String> {
        if recipients.is_empty() {
            return Err(MailError::Protocol("no recipients".into()));
        }
        let from = check_addr(from)?;
        let rcpts: Vec<&str> = recipients.iter().map(|r| check_addr(r)).collect::<Result<_>>()?;
        let data = dot_stuff(message);
        let mut params = String::new();
        if self.ehlo.has("SIZE") {
            params.push_str(&format!(" SIZE={}", message.len()));
        }
        if self.ehlo.has("8BITMIME") && message.iter().any(|&b| b >= 0x80) {
            params.push_str(" BODY=8BITMIME");
        }
        let utf8_addrs = !from.is_ascii() || rcpts.iter().any(|r| !r.is_ascii());
        if utf8_addrs {
            if !self.ehlo.has("SMTPUTF8") {
                return Err(MailError::Unsupported("server does not support internationalized addresses (SMTPUTF8)".into()));
            }
            params.push_str(" SMTPUTF8");
        }

        let mail_cmd = format!("MAIL FROM:<{from}>{params}");
        let rcpt_cmds: Vec<String> = rcpts.iter().map(|r| format!("RCPT TO:<{r}>")).collect();
        let (mail_reply, rcpt_replies) = if self.ehlo.has("PIPELINING") {
            // Pipeline MAIL + RCPTs (not DATA, so a rejected recipient never
            // leads to a partial send).
            let mut batch = String::new();
            batch.push_str(&mail_cmd);
            batch.push_str("\r\n");
            for c in &rcpt_cmds {
                batch.push_str(c);
                batch.push_str("\r\n");
            }
            write_all(&mut self.stream, batch.as_bytes()).await?;
            let m = self.read_reply().await?;
            let mut rs = Vec::with_capacity(rcpt_cmds.len());
            for _ in &rcpt_cmds {
                rs.push(self.read_reply().await?);
            }
            (m, rs)
        } else {
            let m = self.command(&mail_cmd).await?;
            let mut rs = Vec::new();
            if m.is_positive() {
                for c in &rcpt_cmds {
                    rs.push(self.command(c).await?);
                }
            }
            (m, rs)
        };
        if !mail_reply.is_positive() {
            let _ = self.command("RSET").await;
            return Err(if mail_reply.code == 530 || mail_reply.is_auth_failure() {
                MailError::Auth(mail_reply.describe())
            } else {
                MailError::Server(format!("MAIL FROM rejected: {}", mail_reply.describe()))
            });
        }
        let rejected: Vec<String> = rcpts
            .iter()
            .zip(&rcpt_replies)
            .filter(|(_, r)| !r.is_positive())
            .map(|(a, r)| format!("{a}: {}", r.describe()))
            .collect();
        if !rejected.is_empty() {
            let _ = self.command("RSET").await;
            let auth = rcpt_replies.iter().any(|r| r.code == 530);
            let msg = format!("recipient rejected: {}", rejected.join("; "));
            return Err(if auth { MailError::Auth(msg) } else { MailError::Server(msg) });
        }
        let r = self.command("DATA").await?;
        if r.code != 354 {
            let _ = self.command("RSET").await;
            return Err(MailError::Server(format!("DATA rejected: {}", r.describe())));
        }
        write_all(&mut self.stream, &data).await?;
        let r = self.read_reply().await?;
        if r.code != 250 {
            return Err(MailError::Server(format!("message rejected: {}", r.describe())));
        }
        Ok(r.text())
    }

    pub async fn quit(mut self) -> Result<()> {
        match self.command("QUIT").await {
            Ok(_) | Err(MailError::Closed) => Ok(()),
            Err(MailError::Io(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Send one command line and read the reply.
    pub async fn command(&mut self, line: &str) -> Result<Reply> {
        let mut buf = Vec::with_capacity(line.len() + 2);
        buf.extend_from_slice(line.as_bytes());
        buf.extend_from_slice(b"\r\n");
        write_all(&mut self.stream, &buf).await?;
        self.read_reply().await
    }

    /// Read a (possibly multi-line) reply.
    async fn read_reply(&mut self) -> Result<Reply> {
        let mut lines = Vec::new();
        let mut code = 0u16;
        loop {
            let mut raw = Vec::new();
            self.rbuf.read_line(&mut self.stream, &mut raw).await?;
            let l = trim_eol(&raw);
            if l.len() < 3 || !l[..3].iter().all(|b| b.is_ascii_digit()) {
                return Err(MailError::Protocol(format!(
                    "bad SMTP reply line: {:?}",
                    String::from_utf8_lossy(l)
                )));
            }
            let c: u16 = std::str::from_utf8(&l[..3]).unwrap_or("0").parse().unwrap_or(0);
            if code == 0 {
                code = c;
            }
            let sep = l.get(3).copied();
            let text = if l.len() > 4 { String::from_utf8_lossy(&l[4..]).into_owned() } else { String::new() };
            lines.push(text);
            if sep != Some(b'-') {
                break;
            }
            if lines.len() > 1000 {
                return Err(MailError::Protocol("SMTP reply too long".into()));
            }
        }
        Ok(Reply { code, lines })
    }
}
