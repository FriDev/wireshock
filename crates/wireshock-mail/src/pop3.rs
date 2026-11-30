//! POP3 client (RFC 1939, 2449 CAPA, 2595 STLS, 5034 SASL).
//!
//! INTERFACE CONTRACT: the API worker codes against these signatures.
//! POP3 accounts are synced as a single INBOX folder; UIDL values are mapped
//! to tenant-local message ids by the worker.

use crate::io::{trim_eol, write_all, ReadBuf, MAX_LITERAL};
use crate::{MailError, Result};
use base64::Engine;
use tokio::io::{AsyncRead, AsyncWrite};

pub struct Pop3Client<S> {
    stream: S,
    capa: Vec<String>,
    rbuf: ReadBuf,
}

/// Single-line status reply.
enum Status {
    Ok(String),
    Err(String),
    /// SASL continuation (`+ <base64>`).
    Cont(String),
}

/// RFC 2449 / 3206 response codes that indicate a transient problem rather
/// than wrong credentials.
fn is_transient(text: &str) -> bool {
    let t = text.trim_start().to_ascii_uppercase();
    t.starts_with("[IN-USE]") || t.starts_with("[SYS/TEMP]") || t.starts_with("[LOGIN-DELAY]")
}

impl<S: AsyncRead + AsyncWrite + Unpin> Pop3Client<S> {
    fn new(stream: S) -> Self {
        Pop3Client { stream, capa: Vec::new(), rbuf: ReadBuf::new() }
    }

    /// Read +OK greeting, then CAPA (ignore failure).
    pub async fn connect(stream: S) -> Result<Self> {
        let mut c = Self::new(stream);
        match c.read_status().await? {
            Status::Ok(_) => {}
            Status::Err(t) | Status::Cont(t) => return Err(MailError::Server(t)),
        }
        c.load_capa().await?;
        Ok(c)
    }

    /// STLS, returns the stream for the runtime TLS upgrade.
    pub async fn stls(mut self) -> Result<S> {
        match self.command("STLS").await? {
            Status::Ok(_) => {}
            Status::Err(t) | Status::Cont(t) => return Err(MailError::Server(t)),
        }
        if self.rbuf.pending() > 0 {
            return Err(MailError::Protocol("unexpected data after STLS".into()));
        }
        Ok(self.stream)
    }

    pub async fn after_tls(stream: S) -> Result<Self> {
        let mut c = Self::new(stream);
        c.load_capa().await?;
        Ok(c)
    }

    pub fn capabilities(&self) -> &[String] {
        &self.capa
    }

    fn has_capa(&self, cap: &str) -> bool {
        self.capa
            .iter()
            .any(|c| c.split_whitespace().next().is_some_and(|k| k.eq_ignore_ascii_case(cap)))
    }

    fn sasl_mechs(&self) -> Vec<String> {
        self.capa
            .iter()
            .find(|c| c.split_whitespace().next().is_some_and(|k| k.eq_ignore_ascii_case("SASL")))
            .map(|c| c.split_whitespace().skip(1).map(|s| s.to_ascii_uppercase()).collect())
            .unwrap_or_default()
    }

    async fn load_capa(&mut self) -> Result<()> {
        match self.command("CAPA").await? {
            Status::Ok(_) => {
                let body = self.read_multiline().await?;
                self.capa = String::from_utf8_lossy(&body)
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
            }
            _ => self.capa.clear(),
        }
        Ok(())
    }

    /// USER/PASS (falls back to AUTH PLAIN). -ERR => `MailError::Auth`.
    pub async fn login(&mut self, username: &str, password: &str) -> Result<()> {
        if username.contains(['\r', '\n']) || password.contains(['\r', '\n']) {
            return Err(MailError::Auth("invalid characters in credentials".into()));
        }
        let plain = self.sasl_mechs().iter().any(|m| m == "PLAIN");
        let user_ok = self.capa.is_empty() || self.has_capa("USER");
        if user_ok {
            match self.command(&format!("USER {username}")).await? {
                Status::Ok(_) => match self.command(&format!("PASS {password}")).await? {
                    Status::Ok(_) => return Ok(()),
                    Status::Err(t) | Status::Cont(t) => {
                        return Err(if is_transient(&t) { MailError::Server(t) } else { MailError::Auth(t) })
                    }
                },
                Status::Err(t) | Status::Cont(t) => {
                    if !plain {
                        return Err(if is_transient(&t) { MailError::Server(t) } else { MailError::Auth(t) });
                    }
                }
            }
        }
        let ir = base64::engine::general_purpose::STANDARD.encode(format!("\0{username}\0{password}"));
        self.sasl("PLAIN", &ir).await
    }

    pub async fn authenticate_xoauth2(&mut self, username: &str, access_token: &str) -> Result<()> {
        let ir = crate::oauth::xoauth2(username, access_token);
        self.sasl("XOAUTH2", &ir).await
    }

    /// RFC 5034 AUTH with initial response; a challenge after the initial
    /// response is an error report (XOAUTH2 JSON) answered with an empty line.
    async fn sasl(&mut self, mech: &str, ir: &str) -> Result<()> {
        let mut st = self.command(&format!("AUTH {mech} {ir}")).await?;
        let mut detail = None;
        let mut rounds = 0;
        loop {
            match st {
                Status::Ok(_) => return Ok(()),
                Status::Err(t) => {
                    let msg = match detail {
                        Some(d) => format!("{t} ({d})"),
                        None => t,
                    };
                    return Err(if is_transient(&msg) { MailError::Server(msg) } else { MailError::Auth(msg) });
                }
                Status::Cont(c) => {
                    rounds += 1;
                    if rounds > 3 {
                        st = self.command("*").await?;
                        continue;
                    }
                    if c.trim().is_empty() && rounds == 1 {
                        // Server ignored the initial response; send it now.
                        st = self.command(ir).await?;
                        continue;
                    }
                    detail = base64::engine::general_purpose::STANDARD
                        .decode(c.trim())
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                        .or(Some(c));
                    st = self.command("").await?;
                }
            }
        }
    }

    async fn ok_or_server(&mut self, cmd: &str) -> Result<String> {
        match self.command(cmd).await? {
            Status::Ok(t) => Ok(t),
            Status::Err(t) | Status::Cont(t) => Err(MailError::Server(t)),
        }
    }

    /// STAT -> (message count, total octets).
    pub async fn stat(&mut self) -> Result<(u32, u64)> {
        let t = self.ok_or_server("STAT").await?;
        let mut it = t.split_whitespace();
        let n = it.next().and_then(|s| s.parse().ok());
        let sz = it.next().and_then(|s| s.parse().ok());
        match (n, sz) {
            (Some(n), Some(sz)) => Ok((n, sz)),
            _ => Err(MailError::Protocol(format!("bad STAT reply: {t}"))),
        }
    }

    async fn listing(&mut self, cmd: &str) -> Result<Vec<(u32, String)>> {
        self.ok_or_server(cmd).await?;
        let body = self.read_multiline().await?;
        Ok(String::from_utf8_lossy(&body)
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let n = it.next()?.parse().ok()?;
                let v = it.next()?.to_string();
                Some((n, v))
            })
            .collect())
    }

    /// UIDL -> (message number, unique id).
    pub async fn uidl(&mut self) -> Result<Vec<(u32, String)>> {
        self.listing("UIDL").await
    }

    /// LIST -> (message number, size).
    pub async fn list(&mut self) -> Result<Vec<(u32, u32)>> {
        Ok(self
            .listing("LIST")
            .await?
            .into_iter()
            .filter_map(|(n, s)| Some((n, s.parse().ok()?)))
            .collect())
    }

    /// TOP n lines — headers plus the first `lines` body lines (dot-unstuffed).
    pub async fn top(&mut self, msg: u32, lines: u32) -> Result<Vec<u8>> {
        self.ok_or_server(&format!("TOP {msg} {lines}")).await?;
        self.read_multiline().await
    }

    /// RETR — full message (dot-unstuffed).
    pub async fn retr(&mut self, msg: u32) -> Result<Vec<u8>> {
        self.ok_or_server(&format!("RETR {msg}")).await?;
        self.read_multiline().await
    }

    pub async fn dele(&mut self, msg: u32) -> Result<()> {
        self.ok_or_server(&format!("DELE {msg}")).await?;
        Ok(())
    }

    pub async fn quit(mut self) -> Result<()> {
        match self.command("QUIT").await {
            Ok(_) | Err(MailError::Closed) | Err(MailError::Io(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    // -- plumbing -----------------------------------------------------------

    async fn command(&mut self, line: &str) -> Result<Status> {
        let mut buf = Vec::with_capacity(line.len() + 2);
        buf.extend_from_slice(line.as_bytes());
        buf.extend_from_slice(b"\r\n");
        write_all(&mut self.stream, &buf).await?;
        self.read_status().await
    }

    async fn read_status(&mut self) -> Result<Status> {
        let mut raw = Vec::new();
        self.rbuf.read_line(&mut self.stream, &mut raw).await?;
        let l = String::from_utf8_lossy(trim_eol(&raw)).into_owned();
        if let Some(rest) = l.strip_prefix("+OK") {
            Ok(Status::Ok(rest.trim().to_string()))
        } else if let Some(rest) = l.strip_prefix("-ERR") {
            Ok(Status::Err(rest.trim().to_string()))
        } else if let Some(rest) = l.strip_prefix('+') {
            Ok(Status::Cont(rest.trim().to_string()))
        } else {
            Err(MailError::Protocol(format!("bad POP3 reply: {l}")))
        }
    }

    /// Read a dot-terminated multi-line body, dot-unstuffing lines and
    /// keeping CRLF line endings.
    async fn read_multiline(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            self.rbuf.read_line(&mut self.stream, &mut line).await?;
            let content = trim_eol(&line);
            if content == b"." {
                return Ok(out);
            }
            let content = if content.first() == Some(&b'.') { &content[1..] } else { content };
            out.extend_from_slice(content);
            out.extend_from_slice(b"\r\n");
            if out.len() > MAX_LITERAL {
                return Err(MailError::Protocol("multi-line response too large".into()));
            }
        }
    }
}
