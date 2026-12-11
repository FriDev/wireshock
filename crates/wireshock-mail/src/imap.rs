//! IMAP4rev1 / IMAP4rev2 client (RFC 3501, 9051) with the extensions WireShock
//! relies on: CONDSTORE/QRESYNC (RFC 7162) for cheap change detection,
//! MOVE (RFC 6851), UIDPLUS (RFC 4315), SPECIAL-USE (RFC 6154), ENABLE,
//! LITERAL+, ID, SASL-IR + XOAUTH2, and Gmail X-GM-EXT-1 (X-GM-THRID).
//!
//! INTERFACE CONTRACT: the API worker codes against these signatures. Keep
//! them stable; add new methods rather than changing existing ones.

use crate::imap_proto::{self, BodyPart, RespText, Response, Status, Value};
use crate::io::{write_all, ReadBuf};
use crate::{MailError, Result};
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Debug, Clone, Default)]
pub struct Capabilities {
    /// Upper-cased capability atoms, e.g. "IMAP4REV1", "CONDSTORE", "AUTH=XOAUTH2".
    pub atoms: Vec<String>,
}

impl Capabilities {
    pub fn has(&self, cap: &str) -> bool {
        self.atoms.iter().any(|a| a.eq_ignore_ascii_case(cap))
    }
}

#[derive(Debug, Clone)]
pub struct MailboxInfo {
    /// Decoded (UTF-8) full mailbox name.
    pub name: String,
    /// Raw name as sent by the server (modified UTF-7), use for commands.
    pub raw_name: String,
    pub delimiter: Option<String>,
    /// e.g. "\\HasNoChildren", "\\Noselect", "\\Sent", "\\Trash"...
    pub attributes: Vec<String>,
}

impl MailboxInfo {
    pub fn selectable(&self) -> bool {
        !self
            .attributes
            .iter()
            .any(|a| a.eq_ignore_ascii_case("\\Noselect") || a.eq_ignore_ascii_case("\\NonExistent"))
    }
}

#[derive(Debug, Clone, Default)]
pub struct MailboxState {
    pub exists: u32,
    pub unseen: Option<u32>,
    pub uid_validity: Option<u32>,
    pub uid_next: Option<u32>,
    /// Present when the server supports CONDSTORE.
    pub highest_modseq: Option<u64>,
    /// UIDs reported VANISHED (QRESYNC SELECT only).
    pub vanished: Vec<u32>,
    /// Flag changes the server reported during a QRESYNC SELECT (messages
    /// changed since the given modseq). Empty otherwise.
    pub changed_flags: Vec<FlagUpdate>,
}

#[derive(Debug, Clone)]
pub struct FetchedMessage {
    pub uid: u32,
    /// Raw IMAP flags, e.g. "\\Seen", "\\Flagged", "$Forwarded".
    pub flags: Vec<String>,
    /// INTERNALDATE as unix ms.
    pub internal_date: Option<i64>,
    pub size: u32,
    pub modseq: Option<u64>,
    /// Gmail thread id (X-GM-THRID) when available.
    pub gm_thrid: Option<u64>,
    /// Raw header block (BODY.PEEK[HEADER]).
    pub header: Vec<u8>,
    /// From BODYSTRUCTURE: any non-inline part with a filename / attachment disposition.
    pub has_attachments: bool,
    /// From BODYSTRUCTURE: section of the best text part for the snippet
    /// (prefer text/plain, else text/html), e.g. "1", "1.1", or "TEXT".
    pub text_section: Option<String>,
    /// Charset + transfer encoding of that part so callers can decode the
    /// preview bytes returned by `fetch_previews`.
    pub text_charset: Option<String>,
    pub text_encoding: Option<String>,
    pub text_is_html: bool,
}

#[derive(Debug, Clone)]
pub struct FlagUpdate {
    pub uid: u32,
    pub flags: Vec<String>,
    pub modseq: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreOp {
    Add,
    Remove,
    Replace,
}

/// Compact UID set, rendered as IMAP sequence-set ("1:5,9,12:*").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UidSet(pub Vec<u32>);

impl UidSet {
    pub fn to_imap(&self) -> String {
        let mut v = self.0.clone();
        v.sort_unstable();
        v.dedup();
        let mut out = String::new();
        let mut i = 0;
        while i < v.len() {
            let start = v[i];
            let mut end = start;
            while i + 1 < v.len() && v[i + 1] == end + 1 {
                i += 1;
                end = v[i];
            }
            if !out.is_empty() {
                out.push(',');
            }
            if start == end {
                out.push_str(&start.to_string());
            } else {
                out.push_str(&format!("{start}:{end}"));
            }
            i += 1;
        }
        out
    }
}

pub struct ImapClient<S> {
    stream: S,
    caps: Capabilities,
    tag: u32,
    rbuf: ReadBuf,
    /// Untagged responses received while waiting for a continuation.
    pending: Vec<Response>,
    /// Extensions confirmed by `* ENABLED`.
    enabled: Vec<String>,
    /// Raw name of the selected mailbox.
    selected: Option<String>,
    /// Set whenever the server sent fresh capabilities.
    caps_seen: bool,
    bye: Option<String>,
    /// Tag of the running IDLE command.
    idle_tag: Option<String>,
    /// A change notification arrived before `idle_wait` was called.
    idle_changed: bool,
}

/// What the server reported while idling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdleEvent {
    /// `* n EXISTS`
    Exists(u32),
    /// `* n EXPUNGE`, `* VANISHED`, `* n FETCH` (flags) or `* n RECENT`.
    Changed,
    /// `* BYE`: the server is closing the connection.
    Bye(String),
    /// Anything else (`* OK Still here` keep-alives, …).
    Other,
}

impl IdleEvent {
    fn from_response(r: &Response) -> Self {
        match r {
            Response::Numbered { num, kind } if kind == "EXISTS" => IdleEvent::Exists(*num),
            Response::Numbered { kind, .. } if kind == "EXPUNGE" || kind == "RECENT" => IdleEvent::Changed,
            Response::Fetch { .. } => IdleEvent::Changed,
            Response::Data { keyword, .. } if keyword == "VANISHED" => IdleEvent::Changed,
            Response::Condition { status: Status::Bye, text } => IdleEvent::Bye(describe(text)),
            _ => IdleEvent::Other,
        }
    }

    /// True for mailbox changes worth a sync.
    pub fn is_change(&self) -> bool {
        matches!(self, IdleEvent::Exists(_) | IdleEvent::Changed)
    }
}

/// One command argument.
enum Arg {
    Raw(String),
    Lit(Vec<u8>),
}

struct Done {
    untagged: Vec<Response>,
    status: Status,
    text: RespText,
}

impl Done {
    fn ok(&self) -> bool {
        self.status == Status::Ok
    }
    fn into_result(self) -> Result<Vec<Response>> {
        if self.ok() {
            Ok(self.untagged)
        } else {
            Err(MailError::Server(describe(&self.text)))
        }
    }
}

fn describe(t: &RespText) -> String {
    match &t.code {
        Some(c) if t.text.is_empty() => format!("[{c}]"),
        Some(c) => format!("[{c}] {}", t.text),
        None => t.text.clone(),
    }
}

/// Response codes that indicate a transient server-side problem rather than
/// bad credentials (RFC 5530).
fn is_transient_code(t: &RespText) -> bool {
    matches!(
        t.code.as_deref(),
        Some("UNAVAILABLE") | Some("SERVERBUG") | Some("LIMIT") | Some("INUSE") | Some("OVERQUOTA")
    )
}

/// Encode a string as an IMAP astring argument: quoted string with escapes
/// when possible, literal for 8-bit / CR / LF / NUL content.
fn astring(s: &str) -> Arg {
    let needs_literal = s.bytes().any(|b| b >= 0x80 || b == b'\r' || b == b'\n' || b == 0);
    if needs_literal {
        return Arg::Lit(s.as_bytes().to_vec());
    }
    let mut q = String::with_capacity(s.len() + 2);
    q.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            q.push('\\');
        }
        q.push(c);
    }
    q.push('"');
    Arg::Raw(q)
}

/// Section specs we are willing to put on the wire ("1", "1.2", "TEXT",
/// "HEADER", "2.MIME").
fn valid_section(s: &str) -> bool {
    !s.is_empty() && s.len() < 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
}

/// Split a UID set into IMAP sequence-set strings no longer than `max`
/// bytes each (servers limit command line length, ~8 KB is safe).
pub fn uid_chunks(set: &UidSet, max: usize) -> Vec<String> {
    let mut v = set.0.clone();
    v.sort_unstable();
    v.dedup();
    let mut chunks = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    while i < v.len() {
        let start = v[i];
        let mut end = start;
        while i + 1 < v.len() && v[i + 1] == end + 1 {
            i += 1;
            end = v[i];
        }
        let piece = if start == end { start.to_string() } else { format!("{start}:{end}") };
        if !cur.is_empty() && cur.len() + 1 + piece.len() > max {
            chunks.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(',');
        }
        cur.push_str(&piece);
        i += 1;
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

const MAX_SET_LEN: usize = 4000;
const VANISHED_CAP: usize = 2_000_000;

/// Parsed FETCH attributes we care about.
#[derive(Default)]
struct FetchItems {
    uid: Option<u32>,
    flags: Option<Vec<String>>,
    internal_date: Option<i64>,
    size: Option<u32>,
    modseq: Option<u64>,
    gm_thrid: Option<u64>,
    /// BODY[...] items: (key upper-cased without "BODY", value).
    bodies: Vec<(String, Vec<u8>)>,
    bodystructure: Option<BodyPart>,
}

fn parse_fetch_items(items: Vec<Value>) -> FetchItems {
    let mut out = FetchItems::default();
    let mut it = items.into_iter();
    while let Some(k) = it.next() {
        let key = match &k {
            Value::Atom(a) => a.to_ascii_uppercase(),
            _ => continue,
        };
        let Some(v) = it.next() else { break };
        match key.as_str() {
            "UID" => out.uid = v.as_u32(),
            "FLAGS" => {
                out.flags = Some(
                    v.as_list()
                        .unwrap_or(&[])
                        .iter()
                        .filter_map(|f| f.to_string_lossy())
                        .collect(),
                )
            }
            "INTERNALDATE" => {
                out.internal_date = v.as_str().and_then(imap_proto::parse_internal_date)
            }
            "RFC822.SIZE" => out.size = v.as_u32(),
            "MODSEQ" => {
                out.modseq = match &v {
                    Value::List(l) => l.first().and_then(|x| x.as_u64()),
                    other => other.as_u64(),
                }
            }
            "X-GM-THRID" => out.gm_thrid = v.as_u64(),
            "BODYSTRUCTURE" | "BODY" => {
                if matches!(v, Value::List(_)) {
                    out.bodystructure = imap_proto::parse_bodystructure(&v).ok();
                }
            }
            k if k.starts_with("BODY[") || k.starts_with("BINARY[") || k.starts_with("RFC822") => {
                let data = match v {
                    Value::Nil => Vec::new(),
                    other => other.into_bytes().unwrap_or_default(),
                };
                out.bodies.push((key, data));
            }
            _ => {}
        }
    }
    out
}

fn section_key_matches(key: &str, section: &str) -> bool {
    // key like "BODY[1.2]<0>" or "BODY[]"
    let inner = key
        .split_once('[')
        .and_then(|(_, r)| r.split_once(']'))
        .map(|(s, _)| s)
        .unwrap_or("");
    inner.eq_ignore_ascii_case(section)
}

impl<S: AsyncRead + AsyncWrite + Unpin> ImapClient<S> {
    fn new(stream: S) -> Self {
        ImapClient {
            stream,
            caps: Capabilities::default(),
            tag: 0,
            rbuf: ReadBuf::new(),
            pending: Vec::new(),
            enabled: Vec::new(),
            selected: None,
            caps_seen: false,
            bye: None,
            idle_tag: None,
            idle_changed: false,
        }
    }

    /// Wrap a freshly opened connection and read the server greeting
    /// (and its CAPABILITY response code, or issue CAPABILITY).
    pub async fn connect(stream: S) -> Result<Self> {
        let mut c = Self::new(stream);
        let greeting = c.read_response().await?;
        match &greeting {
            Response::Condition { status: Status::Ok | Status::PreAuth, .. } => {}
            Response::Condition { status: Status::Bye, text } => {
                return Err(MailError::Server(describe(text)))
            }
            other => {
                return Err(MailError::Protocol(format!("unexpected IMAP greeting: {other:?}")))
            }
        }
        c.note(&greeting);
        if !c.caps_seen {
            c.refresh_capabilities().await?;
        }
        Ok(c)
    }

    /// Issue STARTTLS and hand back the raw stream for the runtime TLS upgrade.
    pub async fn starttls(mut self) -> Result<S> {
        let done = self.run(vec![Arg::Raw("STARTTLS".into())]).await?;
        done.into_result()?;
        if self.rbuf.pending() > 0 {
            // Data after the tagged OK would be processed as if it came over
            // TLS — a classic STARTTLS injection. Refuse.
            return Err(MailError::Protocol("unexpected data after STARTTLS".into()));
        }
        Ok(self.stream)
    }

    /// Wrap a stream that was just upgraded to TLS and refresh capabilities.
    pub async fn after_tls(stream: S) -> Result<Self> {
        let mut c = Self::new(stream);
        c.refresh_capabilities().await?;
        Ok(c)
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    /// Extensions the server confirmed via ENABLE.
    pub fn enabled(&self) -> &[String] {
        &self.enabled
    }

    pub fn is_enabled(&self, ext: &str) -> bool {
        self.enabled.iter().any(|e| e.eq_ignore_ascii_case(ext))
    }

    /// Raw name of the currently selected mailbox.
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub async fn refresh_capabilities(&mut self) -> Result<&Capabilities> {
        let done = self.run(vec![Arg::Raw("CAPABILITY".into())]).await?;
        done.into_result()?;
        Ok(&self.caps)
    }

    /// LOGIN (falls back to AUTHENTICATE PLAIN when LOGINDISABLED). Maps
    /// rejections to `MailError::Auth`.
    pub async fn login(&mut self, username: &str, password: &str) -> Result<()> {
        if self.caps.has("LOGINDISABLED") {
            use base64::Engine;
            let ir = base64::engine::general_purpose::STANDARD
                .encode(format!("\0{username}\0{password}"));
            return self.authenticate("PLAIN", &ir).await;
        }
        self.caps_seen = false;
        let done = self
            .run(vec![
                Arg::Raw("LOGIN ".into()),
                astring(username),
                Arg::Raw(" ".into()),
                astring(password),
            ])
            .await?;
        self.finish_auth(done, None).await
    }

    /// AUTHENTICATE XOAUTH2 (SASL-IR when supported). Maps rejections to `MailError::Auth`.
    pub async fn authenticate_xoauth2(&mut self, username: &str, access_token: &str) -> Result<()> {
        let ir = crate::oauth::xoauth2(username, access_token);
        self.authenticate("XOAUTH2", &ir).await
    }

    /// Generic SASL exchange with a single client message (PLAIN / XOAUTH2).
    /// A server challenge after our message is an error report (XOAUTH2
    /// sends base64 JSON); we answer with an empty line as RFC 7628 asks.
    async fn authenticate(&mut self, mech: &str, initial_b64: &str) -> Result<()> {
        self.caps_seen = false;
        let tag = self.next_tag();
        let sasl_ir = self.caps.has("SASL-IR");
        let line = if sasl_ir {
            format!("{tag} AUTHENTICATE {mech} {initial_b64}\r\n")
        } else {
            format!("{tag} AUTHENTICATE {mech}\r\n")
        };
        write_all(&mut self.stream, line.as_bytes()).await?;
        let mut sent_initial = sasl_ir;
        let mut detail: Option<String> = None;
        let mut untagged = Vec::new();
        loop {
            let r = self.read_response().await?;
            match r {
                Response::Continue(text) => {
                    if !sent_initial {
                        sent_initial = true;
                        write_all(&mut self.stream, format!("{initial_b64}\r\n").as_bytes()).await?;
                    } else {
                        use base64::Engine;
                        let decoded = base64::engine::general_purpose::STANDARD
                            .decode(text.trim())
                            .ok()
                            .and_then(|b| String::from_utf8(b).ok())
                            .unwrap_or(text);
                        if !decoded.is_empty() {
                            detail = Some(decoded);
                        }
                        write_all(&mut self.stream, b"\r\n").await?;
                    }
                }
                Response::Tagged { tag: t, status, text } if t == tag => {
                    self.note_text(&text);
                    let done = Done { untagged, status, text };
                    return self.finish_auth(done, detail).await;
                }
                Response::Tagged { .. } => {}
                other => {
                    self.note(&other);
                    untagged.push(other);
                }
            }
        }
    }

    async fn finish_auth(&mut self, done: Done, detail: Option<String>) -> Result<()> {
        if !done.ok() {
            let mut msg = describe(&done.text);
            if let Some(d) = detail {
                msg = format!("{msg} ({d})");
            }
            return Err(if is_transient_code(&done.text) {
                MailError::Server(msg)
            } else {
                MailError::Auth(msg)
            });
        }
        if !self.caps_seen {
            // Capabilities usually change after authentication.
            self.refresh_capabilities().await?;
        }
        Ok(())
    }

    /// Send ID (RFC 2971) identifying the client; ignore failures.
    pub async fn id(&mut self) -> Result<()> {
        if !self.caps.has("ID") {
            return Ok(());
        }
        let cmd = format!(
            "ID (\"name\" \"WireShock\" \"version\" \"{}\" \"vendor\" \"WireShock\" \"support-url\" \"https://wireshock.com\")",
            env!("CARGO_PKG_VERSION")
        );
        let _ = self.run(vec![Arg::Raw(cmd)]).await?;
        Ok(())
    }

    /// ENABLE the given extensions if advertised (e.g. CONDSTORE, QRESYNC, UTF8=ACCEPT).
    pub async fn enable(&mut self, extensions: &[&str]) -> Result<Vec<String>> {
        if !self.caps.has("ENABLE") {
            return Ok(Vec::new());
        }
        let wanted: Vec<&str> = extensions
            .iter()
            .copied()
            .filter(|e| self.caps.has(e) || (e.eq_ignore_ascii_case("UTF8=ACCEPT") && self.caps.has("UTF8=ONLY")))
            .collect();
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        let done = self.run(vec![Arg::Raw(format!("ENABLE {}", wanted.join(" ")))]).await?;
        if !done.ok() {
            return Ok(Vec::new());
        }
        Ok(wanted
            .iter()
            .filter(|w| self.is_enabled(w))
            .map(|s| s.to_ascii_uppercase())
            .collect())
    }

    fn utf8_mode(&self) -> bool {
        self.is_enabled("UTF8=ACCEPT") || self.caps.has("UTF8=ONLY")
    }

    fn mailbox_arg(&self, raw: &str) -> Arg {
        if self.utf8_mode() && !raw.is_ascii() && !raw.contains(['\r', '\n', '\0']) {
            let mut q = String::from("\"");
            for c in raw.chars() {
                if c == '"' || c == '\\' {
                    q.push('\\');
                }
                q.push(c);
            }
            q.push('"');
            return Arg::Raw(q);
        }
        astring(raw)
    }

    /// LIST "" "*" (with RETURN (SPECIAL-USE) when supported).
    pub async fn list(&mut self) -> Result<Vec<MailboxInfo>> {
        let extended = self.caps.has("SPECIAL-USE") && self.caps.has("LIST-EXTENDED");
        let mut done = if extended {
            let d = self.run(vec![Arg::Raw("LIST \"\" \"*\" RETURN (SPECIAL-USE)".into())]).await?;
            if d.ok() {
                Some(d)
            } else {
                None
            }
        } else {
            None
        };
        if done.is_none() {
            done = Some(self.run(vec![Arg::Raw("LIST \"\" \"*\"".into())]).await?);
        }
        let untagged = done.map(|d| d.into_result()).transpose()?.unwrap_or_default();
        let utf8 = self.utf8_mode();
        let mut out: Vec<MailboxInfo> = Vec::new();
        for r in untagged {
            let Response::Data { keyword, values } = r else { continue };
            if keyword != "LIST" && keyword != "XLIST" {
                continue;
            }
            let mut it = values.into_iter();
            let attrs: Vec<String> = match it.next() {
                Some(Value::List(l)) => l.iter().filter_map(|a| a.to_string_lossy()).collect(),
                _ => continue,
            };
            let delimiter = match it.next() {
                Some(Value::Nil) | None => None,
                Some(v) => v.to_string_lossy(),
            };
            let Some(raw_name) = it.next().and_then(|v| v.to_string_lossy()) else { continue };
            let raw_name = if raw_name.eq_ignore_ascii_case("INBOX") { "INBOX".to_string() } else { raw_name };
            let name = if utf8 { raw_name.clone() } else { decode_utf7(&raw_name) };
            if out.iter().any(|m| m.raw_name == raw_name) {
                continue;
            }
            out.push(MailboxInfo { name, raw_name, delimiter, attributes: attrs });
        }
        Ok(out)
    }

    /// STATUS mailbox (MESSAGES UNSEEN UIDNEXT UIDVALIDITY [HIGHESTMODSEQ]).
    pub async fn status(&mut self, raw_mailbox: &str) -> Result<MailboxState> {
        let mut items = String::from("(MESSAGES UNSEEN UIDNEXT UIDVALIDITY");
        if self.caps.has("CONDSTORE") || self.caps.has("QRESYNC") {
            items.push_str(" HIGHESTMODSEQ");
        }
        items.push(')');
        let mb = self.mailbox_arg(raw_mailbox);
        let untagged = self
            .run(vec![Arg::Raw("STATUS ".into()), mb, Arg::Raw(format!(" {items}"))])
            .await?
            .into_result()?;
        let mut st = MailboxState::default();
        for r in untagged {
            let Response::Data { keyword, values } = r else { continue };
            if keyword != "STATUS" {
                continue;
            }
            let Some(list) = values.iter().rev().find_map(|v| v.as_list()) else { continue };
            let mut it = list.iter();
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                match k.as_str().map(|s| s.to_ascii_uppercase()).as_deref() {
                    Some("MESSAGES") => st.exists = v.as_u32().unwrap_or(0),
                    Some("UNSEEN") => st.unseen = v.as_u32(),
                    Some("UIDNEXT") => st.uid_next = v.as_u32(),
                    Some("UIDVALIDITY") => st.uid_validity = v.as_u32(),
                    Some("HIGHESTMODSEQ") => st.highest_modseq = v.as_u64().filter(|m| *m > 0),
                    _ => {}
                }
            }
        }
        Ok(st)
    }

    /// SELECT / EXAMINE. With `qresync = Some((uidvalidity, modseq))` and
    /// QRESYNC enabled, uses `(QRESYNC (uv modseq))` and fills `vanished`
    /// (and `changed_flags` with the FETCH responses the server sends).
    ///
    /// Note: `unseen` is left `None` here — SELECT's `[UNSEEN n]` is the
    /// sequence number of the first unseen message, not a count; use STATUS.
    pub async fn select(
        &mut self,
        raw_mailbox: &str,
        read_only: bool,
        qresync: Option<(u32, u64)>,
    ) -> Result<MailboxState> {
        let verb = if read_only { "EXAMINE " } else { "SELECT " };
        let mut tail = String::new();
        if let Some((uv, modseq)) = qresync.filter(|_| self.is_enabled("QRESYNC")) {
            if modseq > 0 && uv > 0 {
                tail = format!(" (QRESYNC ({uv} {modseq}))");
            }
        }
        if tail.is_empty() && self.caps.has("CONDSTORE") && !self.is_enabled("CONDSTORE") && !self.is_enabled("QRESYNC") {
            tail = " (CONDSTORE)".into();
        }
        let mb = self.mailbox_arg(raw_mailbox);
        self.selected = None;
        let done = self.run(vec![Arg::Raw(verb.into()), mb, Arg::Raw(tail)]).await?;
        let mut untagged = done.into_result()?;
        // With QRESYNC, everything before [CLOSED] belongs to the previously
        // selected mailbox.
        if let Some(i) = untagged.iter().rposition(|r| {
            matches!(r, Response::Condition { text, .. } if text.code.as_deref() == Some("CLOSED"))
        }) {
            untagged.drain(..=i);
        }
        self.selected = Some(raw_mailbox.to_string());
        let mut st = MailboxState::default();
        let mut nomodseq = false;
        for r in untagged {
            match r {
                Response::Numbered { num, kind } if kind == "EXISTS" => st.exists = num,
                Response::Condition { status: Status::Ok, text } => match text.code.as_deref() {
                    Some("UIDVALIDITY") => st.uid_validity = text.code_args.trim().parse().ok(),
                    Some("UIDNEXT") => st.uid_next = text.code_args.trim().parse().ok(),
                    Some("HIGHESTMODSEQ") => st.highest_modseq = text.code_args.trim().parse().ok(),
                    Some("NOMODSEQ") => nomodseq = true,
                    _ => {}
                },
                Response::Data { keyword, values } if keyword == "VANISHED" => {
                    if let Some(set) = values.iter().rev().find_map(|v| match v {
                        Value::Atom(a) => Some(a.as_str()),
                        _ => None,
                    }) {
                        let cap = VANISHED_CAP.saturating_sub(st.vanished.len());
                        st.vanished.extend(imap_proto::parse_uid_set(set, cap));
                    }
                }
                Response::Fetch { items, .. } => {
                    let f = parse_fetch_items(items);
                    if let (Some(uid), Some(flags)) = (f.uid, f.flags) {
                        st.changed_flags.push(FlagUpdate { uid, flags, modseq: f.modseq });
                    }
                }
                _ => {}
            }
        }
        if nomodseq {
            st.highest_modseq = None;
        }
        st.vanished.sort_unstable();
        st.vanished.dedup();
        Ok(st)
    }

    /// UID SEARCH with raw criteria, e.g. "ALL", "SINCE 1-Jan-2026", "UID 100:*".
    pub async fn uid_search(&mut self, criteria: &str) -> Result<Vec<u32>> {
        let criteria = criteria.trim();
        let cmd = if !criteria.is_ascii() && !criteria.to_ascii_uppercase().starts_with("CHARSET") {
            format!("UID SEARCH CHARSET UTF-8 {criteria}")
        } else {
            format!("UID SEARCH {criteria}")
        };
        self.run_uid_search(vec![Arg::Raw(cmd)]).await
    }

    /// Search with protocol keys supplied by the caller and encoded string operands.
    pub async fn uid_search_terms(&mut self, keys: &str, terms: &[(&str, &str)]) -> Result<Vec<u32>> {
        let prefix = if terms.iter().any(|(_, value)| !value.is_ascii()) {
            "UID SEARCH CHARSET UTF-8"
        } else {
            "UID SEARCH"
        };
        let mut args = vec![Arg::Raw(prefix.into())];
        if !keys.is_empty() {
            args.push(Arg::Raw(format!(" {keys}")));
        }
        for (key, value) in terms {
            args.push(Arg::Raw(format!(" {key} ")));
            args.push(astring(value));
        }
        self.run_uid_search(args).await
    }

    async fn run_uid_search(&mut self, args: Vec<Arg>) -> Result<Vec<u32>> {
        let untagged = self.run(args).await?.into_result()?;
        let mut out = Vec::new();
        for r in untagged {
            match r {
                Response::Data { keyword, values } if keyword == "SEARCH" => {
                    // Trailing "(MODSEQ n)" with CONDSTORE is a list: skipped.
                    out.extend(values.iter().filter_map(|v| match v {
                        Value::Atom(_) => v.as_u32(),
                        _ => None,
                    }));
                }
                Response::Data { keyword, values } if keyword == "ESEARCH" => {
                    let mut it = values.iter();
                    while let Some(v) = it.next() {
                        if v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("ALL")) {
                            if let Some(set) = it.next().and_then(|s| s.as_str()) {
                                out.extend(imap_proto::parse_uid_set(set, VANISHED_CAP));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// Run a UID FETCH over (chunked) `uids` and merge the responses per UID.
    async fn uid_fetch(&mut self, uids: &UidSet, items: &str, modifiers: &str) -> Result<Vec<FetchItems>> {
        let wanted: std::collections::HashSet<u32> = uids.0.iter().copied().collect();
        let mut by_uid: Vec<FetchItems> = Vec::new();
        let mut index: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        for chunk in uid_chunks(uids, MAX_SET_LEN) {
            let done = self
                .run(vec![Arg::Raw(format!("UID FETCH {chunk} {items}{modifiers}"))])
                .await?;
            let ok = done.ok();
            let text = done.text.clone();
            let mut got = 0;
            let mut seq_uid: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
            for r in done.untagged {
                let Response::Fetch { seq, items } = r else { continue };
                let f = parse_fetch_items(items);
                let uid = match f.uid.or_else(|| seq_uid.get(&seq).copied()) {
                    Some(u) => u,
                    None => continue,
                };
                seq_uid.insert(seq, uid);
                if !wanted.contains(&uid) {
                    continue;
                }
                got += 1;
                match index.get(&uid) {
                    Some(&i) => {
                        let e = &mut by_uid[i];
                        if f.flags.is_some() {
                            e.flags = f.flags;
                        }
                        e.internal_date = f.internal_date.or(e.internal_date);
                        e.size = f.size.or(e.size);
                        e.modseq = f.modseq.or(e.modseq);
                        e.gm_thrid = f.gm_thrid.or(e.gm_thrid);
                        if f.bodystructure.is_some() {
                            e.bodystructure = f.bodystructure;
                        }
                        e.bodies.extend(f.bodies);
                    }
                    None => {
                        index.insert(uid, by_uid.len());
                        by_uid.push(FetchItems { uid: Some(uid), ..f });
                    }
                }
            }
            // A NO with partial results (e.g. Gmail "Some messages could not
            // be FETCHed") still returns what we got.
            if !ok && (got == 0 || done.status == Status::Bad) {
                return Err(MailError::Server(describe(&text)));
            }
        }
        by_uid.sort_by_key(|f| f.uid);
        Ok(by_uid)
    }

    /// UID FETCH (UID FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE
    /// BODY.PEEK[HEADER] [MODSEQ] [X-GM-THRID]) for the given UIDs.
    pub async fn fetch_summaries(&mut self, uids: &UidSet) -> Result<Vec<FetchedMessage>> {
        if uids.0.is_empty() {
            return Ok(Vec::new());
        }
        let mut items = String::from("(UID FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE BODY.PEEK[HEADER]");
        if self.caps.has("CONDSTORE") || self.caps.has("QRESYNC") {
            items.push_str(" MODSEQ");
        }
        if self.caps.has("X-GM-EXT-1") {
            items.push_str(" X-GM-THRID");
        }
        items.push(')');
        let fetched = self.uid_fetch(uids, &items, "").await?;
        Ok(fetched
            .into_iter()
            .map(|f| {
                let header = f
                    .bodies
                    .into_iter()
                    .find(|(k, _)| section_key_matches(k, "HEADER") || k == "RFC822.HEADER")
                    .map(|(_, v)| v)
                    .unwrap_or_default();
                let (has_attachments, text) = match &f.bodystructure {
                    Some(b) => (b.has_attachments(), b.best_text().cloned()),
                    None => (false, None),
                };
                FetchedMessage {
                    uid: f.uid.unwrap_or(0),
                    flags: f.flags.unwrap_or_default(),
                    internal_date: f.internal_date,
                    size: f.size.unwrap_or(0),
                    modseq: f.modseq,
                    gm_thrid: f.gm_thrid,
                    header,
                    has_attachments,
                    text_section: text.as_ref().map(|t| t.section.clone()),
                    text_charset: text.as_ref().and_then(|t| t.param("charset").map(str::to_string)),
                    text_encoding: text.as_ref().and_then(|t| t.encoding.clone()),
                    text_is_html: text.as_ref().is_some_and(|t| t.subtype == "html"),
                }
            })
            .collect())
    }

    /// Fetch the first `max_bytes` of each message's text part
    /// (`BODY.PEEK[<section>]<0.max_bytes>`), returns (uid, raw bytes still
    /// transfer-encoded). Use `mime::decode_preview` to get a snippet.
    pub async fn fetch_previews(
        &mut self,
        items: &[(u32, String)],
        max_bytes: u32,
    ) -> Result<Vec<(u32, Vec<u8>)>> {
        // Group by section so each distinct section is one command.
        let mut groups: Vec<(String, Vec<u32>)> = Vec::new();
        for (uid, sec) in items {
            let sec = sec.trim().to_ascii_uppercase();
            if !valid_section(&sec) {
                continue;
            }
            match groups.iter_mut().find(|(s, _)| *s == sec) {
                Some((_, v)) => v.push(*uid),
                None => groups.push((sec, vec![*uid])),
            }
        }
        let mut out = Vec::new();
        let max = max_bytes.max(1);
        for (sec, uids) in groups {
            let fetched = self
                .uid_fetch(&UidSet(uids), &format!("(UID BODY.PEEK[{sec}]<0.{max}>)"), "")
                .await?;
            for f in fetched {
                let data = f
                    .bodies
                    .into_iter()
                    .find(|(k, _)| section_key_matches(k, &sec))
                    .map(|(_, v)| v)
                    .unwrap_or_default();
                out.push((f.uid.unwrap_or(0), data));
            }
        }
        Ok(out)
    }

    fn flag_updates(fetched: Vec<FetchItems>) -> Vec<FlagUpdate> {
        fetched
            .into_iter()
            .filter_map(|f| Some(FlagUpdate { uid: f.uid?, flags: f.flags?, modseq: f.modseq }))
            .collect()
    }

    /// UID FETCH 1:* (FLAGS) (CHANGEDSINCE modseq) — requires CONDSTORE.
    pub async fn fetch_flags_changed_since(&mut self, modseq: u64) -> Result<Vec<FlagUpdate>> {
        Ok(self.fetch_changes_since(modseq).await?.0)
    }

    /// Like `fetch_flags_changed_since`, but with QRESYNC enabled also asks
    /// for `VANISHED` and returns the expunged UIDs as the second element.
    pub async fn fetch_changes_since(&mut self, modseq: u64) -> Result<(Vec<FlagUpdate>, Vec<u32>)> {
        if !(self.caps.has("CONDSTORE") || self.caps.has("QRESYNC")) {
            return Err(MailError::Unsupported("CONDSTORE".into()));
        }
        let vanished = self.is_enabled("QRESYNC");
        let cmd = format!(
            "UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE {modseq}{})",
            if vanished { " VANISHED" } else { "" }
        );
        let untagged = self.run(vec![Arg::Raw(cmd)]).await?.into_result()?;
        let mut updates = Vec::new();
        let mut gone = Vec::new();
        for r in untagged {
            match r {
                Response::Fetch { items, .. } => {
                    let f = parse_fetch_items(items);
                    if let (Some(uid), Some(flags)) = (f.uid, f.flags) {
                        updates.push(FlagUpdate { uid, flags, modseq: f.modseq });
                    }
                }
                Response::Data { keyword, values } if keyword == "VANISHED" => {
                    if let Some(set) = values.iter().rev().find_map(|v| match v {
                        Value::Atom(a) => Some(a.as_str()),
                        _ => None,
                    }) {
                        let cap = VANISHED_CAP.saturating_sub(gone.len());
                        gone.extend(imap_proto::parse_uid_set(set, cap));
                    }
                }
                _ => {}
            }
        }
        updates.sort_by_key(|u| u.uid);
        gone.sort_unstable();
        gone.dedup();
        Ok((updates, gone))
    }

    /// UID FETCH <set> (FLAGS) — fallback for servers without CONDSTORE.
    pub async fn fetch_flags(&mut self, uids: &UidSet) -> Result<Vec<FlagUpdate>> {
        if uids.0.is_empty() {
            return Ok(Vec::new());
        }
        let items = if self.caps.has("CONDSTORE") || self.caps.has("QRESYNC") {
            "(UID FLAGS MODSEQ)"
        } else {
            "(UID FLAGS)"
        };
        Ok(Self::flag_updates(self.uid_fetch(uids, items, "").await?))
    }

    async fn fetch_body(&mut self, uid: u32, section: &str) -> Result<Vec<u8>> {
        let fetched = self
            .uid_fetch(&UidSet(vec![uid]), &format!("(UID BODY.PEEK[{section}])"), "")
            .await?;
        let message = fetched
            .into_iter()
            .find(|f| f.uid == Some(uid))
            .ok_or(MailError::MessageMissing(uid))?;
        message
            .bodies
            .into_iter()
            .find(|(k, _)| section_key_matches(k, section))
            .map(|(_, v)| v)
            .ok_or_else(|| MailError::Server(format!("body section unavailable for message UID {uid}")))
    }

    /// Full RFC 822 message (BODY.PEEK[]).
    pub async fn fetch_raw(&mut self, uid: u32) -> Result<Vec<u8>> {
        self.fetch_body(uid, "").await
    }

    /// One MIME part (BODY.PEEK[<section>]), still transfer-encoded.
    pub async fn fetch_section(&mut self, uid: u32, section: &str) -> Result<Vec<u8>> {
        let sec = section.trim().to_ascii_uppercase();
        if !valid_section(&sec) {
            return Err(MailError::Protocol(format!("invalid section {section:?}")));
        }
        self.fetch_body(uid, &sec).await
    }

    async fn run_chunked(&mut self, uids: &UidSet, f: impl Fn(&str) -> String) -> Result<Vec<Response>> {
        let mut all = Vec::new();
        for chunk in uid_chunks(uids, MAX_SET_LEN) {
            all.extend(self.run(vec![Arg::Raw(f(&chunk))]).await?.into_result()?);
        }
        Ok(all)
    }

    /// UID STORE <set> (+|-)FLAGS.SILENT (<flags>).
    pub async fn store_flags(&mut self, uids: &UidSet, op: StoreOp, flags: &[&str]) -> Result<()> {
        if uids.0.is_empty() || (flags.is_empty() && op != StoreOp::Replace) {
            return Ok(());
        }
        let verb = match op {
            StoreOp::Add => "+FLAGS.SILENT",
            StoreOp::Remove => "-FLAGS.SILENT",
            StoreOp::Replace => "FLAGS.SILENT",
        };
        let list: Vec<&str> = flags
            .iter()
            .copied()
            .filter(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_graphic() && !b"(){\"".contains(&b)))
            .collect();
        let list = list.join(" ");
        self.run_chunked(uids, |set| format!("UID STORE {set} {verb} ({list})")).await?;
        Ok(())
    }

    /// UID MOVE, falling back to UID COPY + \Deleted + UID EXPUNGE (or EXPUNGE).
    pub async fn uid_move(&mut self, uids: &UidSet, raw_dest: &str) -> Result<()> {
        if uids.0.is_empty() {
            return Ok(());
        }
        if self.caps.has("MOVE") {
            for chunk in uid_chunks(uids, MAX_SET_LEN) {
                let mb = self.mailbox_arg(raw_dest);
                self.run(vec![Arg::Raw(format!("UID MOVE {chunk} ")), mb])
                    .await?
                    .into_result()?;
            }
            return Ok(());
        }
        self.uid_copy(uids, raw_dest).await?;
        self.delete_uids(uids).await
    }

    pub async fn uid_copy(&mut self, uids: &UidSet, raw_dest: &str) -> Result<()> {
        if uids.0.is_empty() {
            return Ok(());
        }
        for chunk in uid_chunks(uids, MAX_SET_LEN) {
            let mb = self.mailbox_arg(raw_dest);
            self.run(vec![Arg::Raw(format!("UID COPY {chunk} ")), mb])
                .await?
                .into_result()?;
        }
        Ok(())
    }

    /// Mark \Deleted and expunge only those UIDs (UID EXPUNGE when UIDPLUS).
    /// Without UIDPLUS a plain EXPUNGE is issued, which also removes any
    /// other message already flagged \Deleted in the mailbox.
    pub async fn delete_uids(&mut self, uids: &UidSet) -> Result<()> {
        if uids.0.is_empty() {
            return Ok(());
        }
        self.store_flags(uids, StoreOp::Add, &["\\Deleted"]).await?;
        if self.caps.has("UIDPLUS") {
            self.run_chunked(uids, |set| format!("UID EXPUNGE {set}")).await?;
        } else {
            self.run(vec![Arg::Raw("EXPUNGE".into())]).await?.into_result()?;
        }
        Ok(())
    }

    /// APPEND with flags; returns the new UID when the server supports UIDPLUS.
    pub async fn append(&mut self, raw_mailbox: &str, flags: &[&str], message: &[u8]) -> Result<Option<u32>> {
        let msg = crate::io::normalize_crlf(message);
        let flags: Vec<&str> = flags
            .iter()
            .copied()
            .filter(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_graphic() && !b"(){\"".contains(&b)))
            .collect();
        let mb = self.mailbox_arg(raw_mailbox);
        let mut args = vec![Arg::Raw("APPEND ".into()), mb];
        if !flags.is_empty() {
            args.push(Arg::Raw(format!(" ({})", flags.join(" "))));
        }
        args.push(Arg::Raw(" ".into()));
        args.push(Arg::Lit(msg));
        let done = self.run(args).await?;
        if !done.ok() {
            return Err(MailError::Server(describe(&done.text)));
        }
        if done.text.code.as_deref() == Some("APPENDUID") {
            let mut it = done.text.code_args.split_whitespace();
            let _uv = it.next();
            if let Some(uid) = it.next().and_then(|u| u.parse::<u32>().ok()) {
                return Ok(Some(uid));
            }
        }
        Ok(None)
    }

    pub async fn noop(&mut self) -> Result<()> {
        self.run(vec![Arg::Raw("NOOP".into())]).await?.into_result()?;
        Ok(())
    }

    // -- IDLE (RFC 2177) ----------------------------------------------------
    //
    // Runtime-agnostic split so callers can apply their own timers:
    // ```ignore
    // c.idle_start().await?;
    // loop {
    //     match timeout(25 * 60, c.idle_wait()).await {      // cancel-safe
    //         Err(_elapsed) => break,                          // re-issue IDLE
    //         Ok(r) => { r?; if c.idle_read().await?.is_change() { break } }
    //     }
    // }
    // let changed = c.idle_done().await?;
    // ```

    /// Enter IDLE on the selected mailbox. Fails with `Unsupported` when the
    /// server lacks the IDLE capability, `Server` when it refuses.
    pub async fn idle_start(&mut self) -> Result<()> {
        if !self.caps.has("IDLE") {
            return Err(MailError::Unsupported("server does not support IDLE".into()));
        }
        if self.idle_tag.is_some() {
            return Ok(());
        }
        let tag = self.next_tag();
        write_all(&mut self.stream, format!("{tag} IDLE\r\n").as_bytes()).await?;
        loop {
            let r = self.read_response().await?;
            match r {
                Response::Continue(_) => break,
                Response::Tagged { tag: t, text, .. } if t == tag => {
                    return Err(MailError::Server(describe(&text)));
                }
                other => {
                    self.note(&other);
                    if IdleEvent::from_response(&other).is_change() {
                        self.idle_changed = true;
                    }
                }
            }
        }
        self.idle_tag = Some(tag);
        Ok(())
    }

    /// Wait until the server sends something while idling. Cancel-safe:
    /// dropping this future (e.g. on a timer) loses no data.
    pub async fn idle_wait(&mut self) -> Result<()> {
        if self.idle_changed {
            return Ok(());
        }
        self.rbuf.wait_data(&mut self.stream).await
    }

    /// Read one untagged response while idling (call after `idle_wait`).
    pub async fn idle_read(&mut self) -> Result<IdleEvent> {
        if std::mem::take(&mut self.idle_changed) {
            return Ok(IdleEvent::Changed);
        }
        let r = self.read_response().await?;
        self.note(&r);
        let ev = IdleEvent::from_response(&r);
        if let IdleEvent::Bye(m) = &ev {
            return Err(MailError::Server(format!("server closed IDLE: {m}")));
        }
        Ok(ev)
    }

    /// Whether more server data is already buffered (no I/O).
    pub fn idle_has_buffered(&self) -> bool {
        self.idle_changed || self.rbuf.pending() > 0
    }

    /// Leave IDLE (`DONE`) and wait for the tagged completion. Returns true
    /// when a mailbox change was reported in the meantime.
    pub async fn idle_done(&mut self) -> Result<bool> {
        let Some(tag) = self.idle_tag.take() else {
            return Ok(std::mem::take(&mut self.idle_changed));
        };
        write_all(&mut self.stream, b"DONE\r\n").await?;
        let mut changed = std::mem::take(&mut self.idle_changed);
        loop {
            let r = self.read_response().await?;
            match r {
                Response::Tagged { tag: t, status, text } if t == tag => {
                    self.note_text(&text);
                    if status != Status::Ok {
                        return Err(MailError::Server(describe(&text)));
                    }
                    return Ok(changed);
                }
                other => {
                    self.note(&other);
                    changed |= IdleEvent::from_response(&other).is_change();
                }
            }
        }
    }

    /// LOGOUT. Errors (including the server closing the connection right
    /// after `* BYE`) are ignored: the session is over either way.
    pub async fn logout(mut self) -> Result<()> {
        let _ = self.run(vec![Arg::Raw("LOGOUT".into())]).await;
        Ok(())
    }

    // -- plumbing -----------------------------------------------------------

    fn next_tag(&mut self) -> String {
        self.tag += 1;
        format!("W{:04}", self.tag)
    }

    /// Read one complete response including literals.
    async fn read_response(&mut self) -> Result<Response> {
        let mut buf = Vec::new();
        loop {
            let seg_start = buf.len();
            match self.rbuf.read_line(&mut self.stream, &mut buf).await {
                Ok(()) => {}
                Err(MailError::Closed) => {
                    return Err(match self.bye.take() {
                        Some(b) if buf.is_empty() => MailError::Server(format!("server closed connection: {b}")),
                        _ => MailError::Closed,
                    })
                }
                Err(e) => return Err(e),
            }
            match imap_proto::trailing_literal(&buf[seg_start..]) {
                Some(n) if buf.len().saturating_add(n) <= crate::io::MAX_LITERAL => {
                    self.rbuf.read_exact_into(&mut self.stream, n, &mut buf).await?
                }
                Some(_) => return Err(MailError::Protocol("IMAP response too large".into())),
                None => break,
            }
        }
        imap_proto::parse_response(&buf)
    }

    fn set_caps<I: IntoIterator<Item = String>>(&mut self, atoms: I) {
        self.caps.atoms = atoms
            .into_iter()
            .map(|a| a.to_ascii_uppercase())
            .filter(|a| !a.is_empty())
            .collect();
        self.caps_seen = true;
    }

    fn note_text(&mut self, t: &RespText) {
        if t.code.as_deref() == Some("CAPABILITY") {
            let atoms: Vec<String> = t.code_args.split_whitespace().map(str::to_string).collect();
            self.set_caps(atoms);
        }
    }

    /// Track state carried by untagged responses.
    fn note(&mut self, r: &Response) {
        match r {
            Response::Condition { status, text } => {
                self.note_text(text);
                if *status == Status::Bye {
                    self.bye = Some(describe(text));
                }
            }
            Response::Data { keyword, values } if keyword == "CAPABILITY" => {
                let atoms: Vec<String> = values.iter().filter_map(|v| v.to_string_lossy()).collect();
                self.set_caps(atoms);
            }
            Response::Data { keyword, values } if keyword == "ENABLED" => {
                for v in values {
                    if let Some(s) = v.to_string_lossy() {
                        let s = s.to_ascii_uppercase();
                        if !self.enabled.contains(&s) {
                            self.enabled.push(s.clone());
                        }
                        // QRESYNC implies CONDSTORE.
                        if s == "QRESYNC" && !self.enabled.iter().any(|e| e == "CONDSTORE") {
                            self.enabled.push("CONDSTORE".into());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Send a command (handling literals) and collect responses until its
    /// tagged completion.
    async fn run(&mut self, args: Vec<Arg>) -> Result<Done> {
        let tag = self.next_tag();
        let nonsync_ok = self.caps.has("LITERAL+");
        let nonsync_small = self.caps.has("LITERAL-");
        let mut out: Vec<u8> = Vec::with_capacity(64);
        out.extend_from_slice(tag.as_bytes());
        out.push(b' ');
        let mut early: Option<Response> = None;
        'args: for a in args {
            match a {
                Arg::Raw(s) => out.extend_from_slice(s.as_bytes()),
                Arg::Lit(data) => {
                    if nonsync_ok || (nonsync_small && data.len() <= 4096) {
                        out.extend_from_slice(format!("{{{}+}}\r\n", data.len()).as_bytes());
                        out.extend_from_slice(&data);
                    } else {
                        out.extend_from_slice(format!("{{{}}}\r\n", data.len()).as_bytes());
                        write_all(&mut self.stream, &out).await?;
                        out.clear();
                        loop {
                            let r = self.read_response().await?;
                            match r {
                                Response::Continue(_) => break,
                                Response::Tagged { tag: ref t, .. } if *t == tag => {
                                    early = Some(r);
                                    break 'args;
                                }
                                other => {
                                    self.note(&other);
                                    self.pending.push(other);
                                }
                            }
                        }
                        out.extend_from_slice(&data);
                    }
                }
            }
        }
        if early.is_none() {
            out.extend_from_slice(b"\r\n");
            write_all(&mut self.stream, &out).await?;
        }
        let mut untagged = std::mem::take(&mut self.pending);
        loop {
            let r = match early.take() {
                Some(r) => r,
                None => self.read_response().await?,
            };
            match r {
                Response::Tagged { tag: t, status, text } => {
                    if t == tag {
                        self.note_text(&text);
                        return Ok(Done { untagged, status, text });
                    }
                }
                Response::Continue(_) => {
                    // Not expected outside literals/AUTHENTICATE; ignore.
                }
                other => {
                    self.note(&other);
                    untagged.push(other);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Modified UTF-7 (RFC 3501 §5.1.3)
// ---------------------------------------------------------------------------

const B64_MOD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";

fn b64_mod_val(c: u8) -> Option<u32> {
    B64_MOD.iter().position(|&x| x == c).map(|p| p as u32)
}

/// Decode an IMAP modified UTF-7 mailbox name (RFC 3501 §5.1.3).
/// Malformed sequences are kept verbatim.
pub fn decode_utf7(raw: &str) -> String {
    let b = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'&' {
            // raw is &str so any non-'&' run is valid UTF-8; copy char-wise.
            let ch = raw[i..].chars().next().unwrap_or('\u{FFFD}');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let Some(rel_end) = b[i + 1..].iter().position(|&c| c == b'-') else {
            out.push_str(&raw[i..]);
            break;
        };
        let end = i + 1 + rel_end;
        let enc = &b[i + 1..end];
        if enc.is_empty() {
            out.push('&');
            i = end + 1;
            continue;
        }
        // base64 -> bytes (UTF-16BE)
        let mut bits: u32 = 0;
        let mut nbits = 0;
        let mut bytes = Vec::with_capacity(enc.len());
        let mut ok = true;
        for &c in enc {
            match b64_mod_val(c) {
                Some(v) => {
                    bits = (bits << 6) | v;
                    nbits += 6;
                    if nbits >= 8 {
                        nbits -= 8;
                        bytes.push((bits >> nbits) as u8);
                        bits &= (1 << nbits) - 1;
                    }
                }
                None => {
                    ok = false;
                    break;
                }
            }
        }
        let units: Vec<u16> = bytes
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        match (ok, String::from_utf16(&units)) {
            (true, Ok(s)) if bytes.len() % 2 == 0 => out.push_str(&s),
            _ => out.push_str(&raw[i..=end]),
        }
        i = end + 1;
    }
    out
}

/// Encode a UTF-8 mailbox name to modified UTF-7.
pub fn encode_utf7(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut pending: Vec<u16> = Vec::new();
    fn flush(out: &mut String, pending: &mut Vec<u16>) {
        if pending.is_empty() {
            return;
        }
        out.push('&');
        let mut bits: u32 = 0;
        let mut nbits = 0;
        for u in pending.drain(..) {
            for byte in u.to_be_bytes() {
                bits = (bits << 8) | byte as u32;
                nbits += 8;
                while nbits >= 6 {
                    nbits -= 6;
                    out.push(B64_MOD[((bits >> nbits) & 0x3f) as usize] as char);
                }
            }
        }
        if nbits > 0 {
            out.push(B64_MOD[((bits << (6 - nbits)) & 0x3f) as usize] as char);
        }
        out.push('-');
    }
    for c in name.chars() {
        if ('\u{20}'..='\u{7e}').contains(&c) {
            flush(&mut out, &mut pending);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush(&mut out, &mut pending);
    out
}

// ---------------------------------------------------------------------------
// Folder roles
// ---------------------------------------------------------------------------

const SENT_NAMES: &[&str] = &[
    "sent", "sent items", "sent mail", "sent messages", "sent-mail", "sentmail", "outbox sent",
    "gesendet", "gesendete objekte", "gesendete elemente", "gesendete nachrichten",
    "envoyés", "envoyes", "éléments envoyés", "elements envoyes", "messages envoyés", "mails envoyés",
    "enviados", "elementos enviados", "mensajes enviados", "itens enviados", "enviadas",
    "posta inviata", "inviati", "elementi inviati", "messaggi inviati",
    "verzonden", "verzonden items", "verzonden berichten",
    "skickat", "skickade objekt", "skickade", "sendt", "sendte elementer", "sendte", "sendt post",
    "lähetetyt", "lähetetyt viestit", "wysłane", "elementy wysłane", "odeslané", "odeslaná pošta",
    "elküldött", "elküldött elemek", "trimise", "gönderilenler", "gönderilmiş öğeler",
    "отправленные", "надіслані", "отправленные элементы", "απεσταλμένα",
    "已发送", "已发送邮件", "寄件備份", "送信済み", "送信済みメール", "보낸편지함", "보낸 편지함",
];
const DRAFT_NAMES: &[&str] = &[
    "drafts", "draft", "entwürfe", "entwurf", "brouillons", "brouillon", "borradores", "borrador",
    "rascunhos", "bozze", "concepten", "concept", "utkast", "kladder", "kladde", "luonnokset",
    "kopie robocze", "robocze", "koncepty", "piszkozatok", "ciorne", "taslaklar",
    "черновики", "чернетки", "πρόχειρα", "草稿", "草稿箱", "下書き", "임시보관함", "임시 보관함",
];
const TRASH_NAMES: &[&str] = &[
    "trash", "deleted items", "deleted messages", "deleted", "bin", "rubbish", "wastebasket",
    "papierkorb", "gelöschte objekte", "gelöschte elemente", "gelöscht",
    "corbeille", "éléments supprimés", "elements supprimes", "messages supprimés",
    "papelera", "elementos eliminados", "elementos borrados", "lixeira", "lixo", "itens excluídos",
    "cestino", "elementi eliminati", "posta eliminata",
    "prullenbak", "verwijderde items", "verwijderd",
    "papperskorgen", "borttagna objekt", "papirkurv", "slettede elementer", "slettet", "slettede",
    "roskakori", "poistetut", "kosz", "elementy usunięte", "koš", "odstraněná pošta",
    "törölt elemek", "kuka", "coș de gunoi", "çöp", "çöp kutusu", "silinmiş öğeler",
    "корзина", "удаленные", "удалённые", "кошик", "κάδος απορριμμάτων",
    "已删除", "已删除邮件", "垃圾桶", "刪除的郵件", "ゴミ箱", "削除済みアイテム", "휴지통",
];
const SPAM_NAMES: &[&str] = &[
    "spam", "junk", "junk e-mail", "junk email", "junk mail", "bulk mail", "bulk", "junk-mail",
    "spamverdacht", "unerwünscht", "courrier indésirable", "courrier indesirable", "indésirables",
    "pourriel", "correo no deseado", "no deseado", "lixo eletrônico", "posta indesiderata",
    "ongewenste e-mail", "ongewenst", "skräppost", "uønsket e-post", "uønsket", "søppelpost",
    "roskaposti", "wiadomości-śmieci", "nevyžádaná pošta", "levélszemét", "nedorite",
    "istenmeyen", "спам", "нежелательная почта", "ανεπιθύμητα",
    "垃圾邮件", "垃圾郵件", "迷惑メール", "스팸편지함", "스팸",
];
const ARCHIVE_NAMES: &[&str] = &[
    "archive", "archives", "archived", "archiv", "archivio", "archivo", "archivado", "arquivo",
    "archief", "arkiv", "arkisto", "archiwum", "архив", "архів", "αρχείο", "归档", "存档",
    "アーカイブ", "보관함",
];
const ALL_NAMES: &[&str] = &[
    "all mail", "all", "alle nachrichten", "tous les messages", "todos", "todos los mensajes",
    "tutti i messaggi", "alle berichten", "all e-post", "все сообщения", "所有邮件", "すべてのメール",
];

/// Guess the folder role from SPECIAL-USE attributes, then well-known names
/// (Sent, Sent Items, Sent Mail, Gesendet, Envoyés, Deleted Items, Junk, Bulk Mail…).
///
/// Name heuristics only apply to top-level folders, folders directly under
/// `INBOX` (Courier/Cyrus style `INBOX.Sent`) and Gmail's `[Gmail]` /
/// `[Google Mail]` container, so a user folder like `Projects/Sent` stays
/// `Other`.
pub fn folder_role(info: &MailboxInfo) -> wireshock_types::FolderRole {
    use wireshock_types::FolderRole;
    if info.raw_name.eq_ignore_ascii_case("INBOX") {
        return FolderRole::Inbox;
    }
    for a in &info.attributes {
        let a = a.to_ascii_lowercase();
        let role = match a.as_str() {
            "\\sent" => Some(FolderRole::Sent),
            "\\drafts" => Some(FolderRole::Drafts),
            "\\trash" => Some(FolderRole::Trash),
            "\\junk" | "\\spam" => Some(FolderRole::Spam),
            "\\archive" => Some(FolderRole::Archive),
            "\\all" | "\\allmail" => Some(FolderRole::All),
            "\\inbox" => Some(FolderRole::Inbox),
            _ => None,
        };
        if let Some(r) = role {
            return r;
        }
    }
    let name = info.name.trim();
    let segments: Vec<&str> = match info.delimiter.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => name.split(d).filter(|s| !s.is_empty()).collect(),
        None => vec![name],
    };
    let Some(last) = segments.last() else { return FolderRole::Other };
    let eligible = match segments.len() {
        1 => true,
        2 => {
            let parent = segments[0].to_lowercase();
            parent == "inbox" || parent == "[gmail]" || parent == "[google mail]"
        }
        _ => false,
    };
    if !eligible {
        return FolderRole::Other;
    }
    let l = last.trim().to_lowercase();
    let is = |list: &[&str]| list.contains(&l.as_str());
    if is(SENT_NAMES) {
        FolderRole::Sent
    } else if is(DRAFT_NAMES) {
        FolderRole::Drafts
    } else if is(TRASH_NAMES) {
        FolderRole::Trash
    } else if is(SPAM_NAMES) {
        FolderRole::Spam
    } else if is(ALL_NAMES) && (segments.len() == 2 || l == "all mail") {
        FolderRole::All
    } else if is(ARCHIVE_NAMES) {
        FolderRole::Archive
    } else {
        FolderRole::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wireshock_types::FolderRole;

    #[test]
    fn utf7_roundtrip() {
        let cases = [
            ("INBOX", "INBOX"),
            ("Envoyés", "Envoy&AOk-s"),
            ("Entwürfe", "Entw&APw-rfe"),
            ("A&B", "A&-B"),
            ("~peter/mail/台北/日本語", "~peter/mail/&U,BTFw-/&ZeVnLIqe-"),
            ("Отправленные", "&BB4EQgQ,BEAEMAQyBDsENQQ9BD0ESwQ1-"),
            ("😀 fun", "&2D3eAA- fun"),
            ("", ""),
        ];
        for (dec, enc) in cases {
            assert_eq!(encode_utf7(dec), enc, "encode {dec}");
            assert_eq!(decode_utf7(enc), dec, "decode {enc}");
        }
        // Malformed input is kept verbatim.
        assert_eq!(decode_utf7("Bad&Zz"), "Bad&Zz");
        assert_eq!(decode_utf7("x&!!-y"), "x&!!-y");
    }

    fn mb(name: &str, delim: &str, attrs: &[&str]) -> MailboxInfo {
        MailboxInfo {
            name: name.into(),
            raw_name: encode_utf7(name),
            delimiter: Some(delim.into()),
            attributes: attrs.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn roles() {
        use FolderRole::*;
        let cases: &[(&str, &str, &[&str], FolderRole)] = &[
            ("INBOX", "/", &[], Inbox),
            ("inbox", "/", &[], Inbox),
            ("Whatever", "/", &["\\HasNoChildren", "\\Sent"], Sent),
            ("[Gmail]/Alle Nachrichten", "/", &["\\All"], All),
            ("[Gmail]/All Mail", "/", &[], All),
            ("[Google Mail]/Gesendet", "/", &[], Sent),
            ("[Gmail]/Papierkorb", "/", &[], Trash),
            ("Sent Items", "/", &[], Sent),
            ("Sent Messages", "/", &[], Sent),
            ("INBOX.Sent", ".", &[], Sent),
            ("INBOX.Drafts", ".", &[], Drafts),
            ("INBOX.Trash", ".", &[], Trash),
            ("INBOX.spam", ".", &[], Spam),
            ("Gesendete Objekte", "/", &[], Sent),
            ("Éléments envoyés", "/", &[], Sent),
            ("Elementos enviados", "/", &[], Sent),
            ("Posta inviata", "/", &[], Sent),
            ("Verzonden items", "/", &[], Sent),
            ("Брак", "/", &[], Other),
            ("Отправленные", "/", &[], Sent),
            ("Корзина", "/", &[], Trash),
            ("Bulk Mail", "/", &[], Spam),
            ("Junk E-mail", "/", &[], Spam),
            ("Courrier indésirable", "/", &[], Spam),
            ("Deleted Messages", "/", &[], Trash),
            ("Papierkorb", "/", &[], Trash),
            ("Entwürfe", "/", &[], Drafts),
            ("Brouillons", "/", &[], Drafts),
            ("Archive", "/", &[], Archive),
            ("Archiv", "/", &[], Archive),
            ("All", "/", &[], Other),
            ("Projects/Sent", "/", &[], Other),
            ("Clients/Acme/Trash", "/", &[], Other),
            ("Newsletters", "/", &[], Other),
            ("[Gmail]/Starred", "/", &["\\Flagged"], Other),
            ("Spam", "/", &["\\Junk"], Spam),
        ];
        for (name, d, attrs, want) in cases {
            assert_eq!(folder_role(&mb(name, d, attrs)), *want, "{name}");
        }
        assert!(!mb("[Gmail]", "/", &["\\Noselect"]).selectable());
    }

    #[test]
    fn chunks() {
        let set = UidSet((1..=10).chain([20, 22, 23, 24]).collect());
        assert_eq!(uid_chunks(&set, 100), vec!["1:10,20,22:24"]);
        assert_eq!(uid_chunks(&set, 8), vec!["1:10,20", "22:24"]);
        let big = UidSet((0..5000).map(|i| i * 2).collect());
        let ch = uid_chunks(&big, MAX_SET_LEN);
        assert!(ch.len() > 1 && ch.iter().all(|c| c.len() <= MAX_SET_LEN));
        let total: usize = ch.iter().map(|c| c.split(',').count()).sum();
        assert_eq!(total, 5000);
        assert!(uid_chunks(&UidSet::default(), 10).is_empty());
        assert_eq!(UidSet(vec![5, 3, 4, 9]).to_imap(), "3:5,9");
    }

    #[test]
    fn astring_quoting() {
        assert!(matches!(astring("plain"), Arg::Raw(ref s) if s == "\"plain\""));
        assert!(matches!(astring("a\"b\\c"), Arg::Raw(ref s) if s == r#""a\"b\\c""#));
        assert!(matches!(astring("pä"), Arg::Lit(_)));
        assert!(matches!(astring("a\r\nb"), Arg::Lit(_)));
        assert!(matches!(astring(""), Arg::Raw(ref s) if s == "\"\""));
    }
}
