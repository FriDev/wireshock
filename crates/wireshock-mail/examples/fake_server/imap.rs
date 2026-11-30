//! Fake IMAP4rev1 server session (plain TCP, single user).

use crate::mime;
use crate::proto::{imap_datetime, now_secs, parse_imap_date, parse_imap_datetime, qstr, tokenize, trailing_literal, Tok};
use crate::store::{norm, Folder, Message, Shared, PASS, USER};
use base64::Engine;
use std::io;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::TcpStream;

pub const CAPS: &str = "IMAP4rev1 LITERAL+ SASL-IR AUTH=PLAIN ID ENABLE IDLE NAMESPACE UNSELECT CHILDREN SPECIAL-USE MOVE UIDPLUS CONDSTORE";
const MAX_LITERAL: usize = 64 * 1024 * 1024;

type Reader = BufReader<OwnedReadHalf>;

struct Selected {
    name: String,
    read_only: bool,
    /// EXISTS count last reported to the client.
    known_exists: usize,
}

struct Session {
    store: Shared,
    peer: String,
    authed: bool,
    sel: Option<Selected>,
    condstore: bool,
}

#[derive(PartialEq)]
enum Flow {
    Continue,
    Close,
}

/// Tagged completion: Ok(text) → `tag OK text`, Err(text) → `tag text`
/// (text starts with NO or BAD).
type Done = Result<String, String>;

fn bad(s: &str) -> String {
    format!("BAD {s}")
}
fn no(s: &str) -> String {
    format!("NO {s}")
}

pub async fn serve(stream: TcpStream, store: Shared) {
    let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    eprintln!("[imap {peer}] connected");
    let (rd, mut wr) = stream.into_split();
    let mut rd = BufReader::new(rd);
    let greeting = format!("* OK [CAPABILITY {CAPS}] WireShock fake IMAP ready\r\n");
    if wr.write_all(greeting.as_bytes()).await.is_err() {
        return;
    }
    let mut s = Session {
        store,
        peer: peer.clone(),
        authed: false,
        sel: None,
        condstore: false,
    };
    loop {
        let cmd = match read_command(&mut rd, &mut wr).await {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(e) => {
                eprintln!("[imap {peer}] read error: {e}");
                break;
            }
        };
        if cmd.is_empty() {
            continue;
        }
        log_command(&peer, &cmd);
        match s.dispatch(&cmd, &mut rd, &mut wr).await {
            Ok(Flow::Continue) => {}
            Ok(Flow::Close) => break,
            Err(e) => {
                eprintln!("[imap {peer}] write error: {e}");
                break;
            }
        }
    }
    eprintln!("[imap {peer}] disconnected");
}

/// Read one command, inlining literals as `{n}\r\n<bytes>` and sending a
/// continuation request for synchronizing literals.
async fn read_command<W: AsyncWrite + Unpin>(rd: &mut Reader, wr: &mut W) -> io::Result<Option<Vec<u8>>> {
    let mut cmd = Vec::new();
    loop {
        let mut line = Vec::new();
        if rd.read_until(b'\n', &mut line).await? == 0 {
            return Ok(None);
        }
        let content = line.strip_suffix(b"\n").unwrap_or(&line);
        let content = content.strip_suffix(b"\r").unwrap_or(content);
        cmd.extend_from_slice(content);
        match trailing_literal(content) {
            Some((n, _)) if n > MAX_LITERAL => {
                wr.write_all(b"* BAD Literal too large\r\n").await?;
                return Ok(Some(Vec::new()));
            }
            Some((n, nonsync)) => {
                cmd.extend_from_slice(b"\r\n");
                if !nonsync {
                    wr.write_all(b"+ Ready for literal data\r\n").await?;
                    wr.flush().await?;
                }
                let start = cmd.len();
                cmd.resize(start + n, 0);
                rd.read_exact(&mut cmd[start..]).await?;
            }
            None => return Ok(Some(cmd)),
        }
    }
}

fn log_command(peer: &str, cmd: &[u8]) {
    let first = cmd.split(|&c| c == b'\n').next().unwrap_or_default();
    let text = String::from_utf8_lossy(first);
    let text = text.trim_end();
    let mut words = text.split(' ');
    let tag = words.next().unwrap_or("");
    let verb = words.next().unwrap_or("").to_ascii_uppercase();
    let shown = match verb.as_str() {
        "LOGIN" => format!("{tag} LOGIN {} ****", words.next().unwrap_or("")),
        "AUTHENTICATE" => format!("{tag} AUTHENTICATE {} ****", words.next().unwrap_or("")),
        _ => {
            let mut t: String = text.chars().take(200).collect();
            if cmd.len() > first.len() + 1 {
                t.push_str(&format!(" <+{} bytes>", cmd.len() - first.len()));
            }
            t
        }
    };
    eprintln!("[imap {peer}] C: {shown}");
}

fn flags_str(m: &Message) -> String {
    format!("({})", m.flags.join(" "))
}

/// Parse a sequence set into inclusive ranges; `*` = `max`.
fn parse_set(s: &str, max: u32) -> Option<Vec<(u32, u32)>> {
    let num = |x: &str| -> Option<u32> {
        if x == "*" {
            Some(max)
        } else {
            x.parse().ok().filter(|&n| n > 0)
        }
    };
    let mut out = Vec::new();
    for piece in s.split(',') {
        let (a, b) = match piece.split_once(':') {
            Some((a, b)) => (num(a)?, num(b)?),
            None => {
                let n = num(piece)?;
                (n, n)
            }
        };
        out.push((a.min(b), a.max(b)));
    }
    Some(out)
}

fn in_set(ranges: &[(u32, u32)], n: u32) -> bool {
    ranges.iter().any(|&(a, b)| n >= a && n <= b)
}

/// Message indices addressed by a sequence/UID set.
fn targets(f: &Folder, set: &str, uid: bool) -> Option<Vec<usize>> {
    if uid {
        let max = f.messages.last().map_or(0, |m| m.uid);
        let r = parse_set(set, max)?;
        Some((0..f.messages.len()).filter(|&i| in_set(&r, f.messages[i].uid)).collect())
    } else {
        let r = parse_set(set, f.messages.len() as u32)?;
        Some((0..f.messages.len()).filter(|&i| in_set(&r, i as u32 + 1)).collect())
    }
}

fn wildmatch(p: &[u8], n: &[u8]) -> bool {
    match p.first() {
        None => n.is_empty(),
        Some(b'*') => (0..=n.len()).any(|k| wildmatch(&p[1..], &n[k..])),
        Some(b'%') => {
            for k in 0..=n.len() {
                if wildmatch(&p[1..], &n[k..]) {
                    return true;
                }
                if k < n.len() && n[k] == b'/' {
                    break;
                }
            }
            false
        }
        Some(&c) => n.first() == Some(&c) && wildmatch(&p[1..], &n[1..]),
    }
}

#[derive(Debug, Clone)]
enum Item {
    Uid,
    Flags,
    InternalDate,
    Size,
    Envelope,
    BodyStructure,
    Body,
    Rfc822,
    Rfc822Header,
    Rfc822Text,
    Modseq,
    Section {
        peek: bool,
        section: String,
        partial: Option<(usize, Option<usize>)>,
    },
}

fn parse_item(a: &str) -> Option<Vec<Item>> {
    use Item::*;
    let up = a.to_ascii_uppercase();
    let simple = match up.as_str() {
        "ALL" => Some(vec![Flags, InternalDate, Size, Envelope]),
        "FAST" => Some(vec![Flags, InternalDate, Size]),
        "FULL" => Some(vec![Flags, InternalDate, Size, Envelope, Body]),
        "UID" => Some(vec![Uid]),
        "FLAGS" => Some(vec![Flags]),
        "INTERNALDATE" => Some(vec![InternalDate]),
        "RFC822.SIZE" => Some(vec![Size]),
        "ENVELOPE" => Some(vec![Envelope]),
        "BODYSTRUCTURE" => Some(vec![BodyStructure]),
        "BODY" => Some(vec![Body]),
        "RFC822" => Some(vec![Rfc822]),
        "RFC822.HEADER" => Some(vec![Rfc822Header]),
        "RFC822.TEXT" => Some(vec![Rfc822Text]),
        "MODSEQ" => Some(vec![Modseq]),
        _ => None,
    };
    if simple.is_some() {
        return simple;
    }
    let peek = if up.starts_with("BODY.PEEK[") || up.starts_with("BINARY.PEEK[") {
        true
    } else if up.starts_with("BODY[") || up.starts_with("BINARY[") {
        false
    } else {
        return None;
    };
    let open = a.find('[')?;
    let close = a.rfind(']')?;
    let section = a[open + 1..close].to_string();
    let rest = &a[close + 1..];
    let partial = if rest.is_empty() {
        None
    } else {
        let inner = rest.strip_prefix('<')?.strip_suffix('>')?;
        match inner.split_once('.') {
            Some((o, l)) => Some((o.parse().ok()?, Some(l.parse().ok()?))),
            None => Some((inner.parse().ok()?, None)),
        }
    };
    Some(vec![Section { peek, section, partial }])
}

#[derive(Debug)]
enum Key {
    All,
    Flag(String, bool),
    Recent,
    Uid(String),
    Seq(String),
    Since(i64),
    Before(i64),
    On(i64),
    Larger(usize),
    Smaller(usize),
    Header(String, String),
    Body(String),
    Text(String),
    Not(Box<Key>),
    Or(Box<Key>, Box<Key>),
    And(Vec<Key>),
    Modseq(u64),
}

fn search_key(t: &[Tok], i: &mut usize) -> Result<Key, String> {
    let tok = t.get(*i).ok_or("missing search key")?;
    *i += 1;
    let arg = |i: &mut usize| -> Result<String, String> {
        let a = t.get(*i).and_then(|x| x.text()).ok_or("missing search argument")?;
        *i += 1;
        Ok(a)
    };
    if let Tok::List(inner) = tok {
        let mut j = 0;
        let mut keys = Vec::new();
        while j < inner.len() {
            keys.push(search_key(inner, &mut j)?);
        }
        return Ok(Key::And(keys));
    }
    let word = tok.upper();
    let date = |s: String| parse_imap_date(&s).ok_or_else(|| format!("bad date {s}"));
    Ok(match word.as_str() {
        "ALL" | "OLD" => Key::All,
        "NEW" | "UNSEEN" => Key::Flag("\\Seen".into(), false),
        "RECENT" => Key::Recent,
        "SEEN" => Key::Flag("\\Seen".into(), true),
        "ANSWERED" => Key::Flag("\\Answered".into(), true),
        "UNANSWERED" => Key::Flag("\\Answered".into(), false),
        "DELETED" => Key::Flag("\\Deleted".into(), true),
        "UNDELETED" => Key::Flag("\\Deleted".into(), false),
        "DRAFT" => Key::Flag("\\Draft".into(), true),
        "UNDRAFT" => Key::Flag("\\Draft".into(), false),
        "FLAGGED" => Key::Flag("\\Flagged".into(), true),
        "UNFLAGGED" => Key::Flag("\\Flagged".into(), false),
        "KEYWORD" => Key::Flag(arg(i)?, true),
        "UNKEYWORD" => Key::Flag(arg(i)?, false),
        "UID" => Key::Uid(arg(i)?),
        "SINCE" | "SENTSINCE" => Key::Since(date(arg(i)?)?),
        "BEFORE" | "SENTBEFORE" => Key::Before(date(arg(i)?)?),
        "ON" | "SENTON" => Key::On(date(arg(i)?)?),
        "LARGER" => Key::Larger(arg(i)?.parse().map_err(|_| "bad number")?),
        "SMALLER" => Key::Smaller(arg(i)?.parse().map_err(|_| "bad number")?),
        "FROM" | "TO" | "CC" | "BCC" | "SUBJECT" => Key::Header(word.to_ascii_lowercase(), arg(i)?),
        "HEADER" => {
            let name = arg(i)?;
            Key::Header(name.to_ascii_lowercase(), arg(i)?)
        }
        "BODY" => Key::Body(arg(i)?),
        "TEXT" => Key::Text(arg(i)?),
        "NOT" => Key::Not(Box::new(search_key(t, i)?)),
        "OR" => {
            let a = search_key(t, i)?;
            let b = search_key(t, i)?;
            Key::Or(Box::new(a), Box::new(b))
        }
        "MODSEQ" => {
            // MODSEQ [<entry-name> <entry-type>] <mod-sequence>
            if matches!(t.get(*i), Some(Tok::Str(_))) {
                *i += 2;
            }
            Key::Modseq(arg(i)?.parse().map_err(|_| "bad modseq")?)
        }
        _ if word.bytes().all(|c| c.is_ascii_digit() || c == b':' || c == b',' || c == b'*') => Key::Seq(word),
        _ => return Err(format!("unknown search key {word}")),
    })
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    hay.to_lowercase().contains(&needle.to_lowercase())
}

fn matches(k: &Key, m: &Message, seq: u32, f: &Folder) -> bool {
    let max_uid = f.messages.last().map_or(0, |x| x.uid);
    match k {
        Key::All => true,
        Key::Flag(fl, on) => m.has_flag(fl) == *on,
        Key::Recent => false,
        Key::Uid(s) => parse_set(s, max_uid).is_some_and(|r| in_set(&r, m.uid)),
        Key::Seq(s) => parse_set(s, f.messages.len() as u32).is_some_and(|r| in_set(&r, seq)),
        Key::Since(d) => m.internal_date >= *d,
        Key::Before(d) => m.internal_date < *d,
        Key::On(d) => m.internal_date >= *d && m.internal_date < d + 86400,
        Key::Larger(n) => m.raw.len() > *n,
        Key::Smaller(n) => m.raw.len() < *n,
        Key::Header(name, needle) => m
            .mime
            .headers
            .iter()
            .any(|(n, v)| n.eq_ignore_ascii_case(name) && contains_ci(v, needle)),
        Key::Body(s) => contains_ci(&String::from_utf8_lossy(&m.raw[m.mime.body_start..]), s),
        Key::Text(s) => contains_ci(&String::from_utf8_lossy(&m.raw), s),
        Key::Not(k) => !matches(k, m, seq, f),
        Key::Or(a, b) => matches(a, m, seq, f) || matches(b, m, seq, f),
        Key::And(ks) => ks.iter().all(|k| matches(k, m, seq, f)),
        Key::Modseq(n) => m.modseq >= *n,
    }
}

fn uses_modseq(k: &Key) -> bool {
    match k {
        Key::Modseq(_) => true,
        Key::Not(k) => uses_modseq(k),
        Key::Or(a, b) => uses_modseq(a) || uses_modseq(b),
        Key::And(ks) => ks.iter().any(uses_modseq),
        _ => false,
    }
}

fn join_nums(v: &[u32]) -> String {
    v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",")
}

impl Session {
    async fn dispatch<W: AsyncWrite + Unpin>(&mut self, cmd: &[u8], rd: &mut Reader, wr: &mut W) -> io::Result<Flow> {
        let toks = match tokenize(cmd) {
            Ok(t) => t,
            Err(e) => {
                wr.write_all(format!("* BAD Parse error: {e}\r\n").as_bytes()).await?;
                return Ok(Flow::Continue);
            }
        };
        let tag = toks.first().and_then(|t| t.text()).unwrap_or_else(|| "*".into());
        if toks.len() < 2 {
            wr.write_all(format!("{tag} BAD Missing command\r\n").as_bytes()).await?;
            return Ok(Flow::Continue);
        }
        let name = toks[1].upper();
        let args = &toks[2..];
        match name.as_str() {
            "AUTHENTICATE" => return self.authenticate(&tag, args, rd, wr).await,
            "IDLE" if self.authed => return self.idle(&tag, rd, wr).await,
            _ => {}
        }
        let mut out = Vec::new();
        let (done, flow) = self.exec(&name, args, &mut out);
        match done {
            Ok(t) => out.extend_from_slice(format!("{tag} OK {t}\r\n").as_bytes()),
            Err(t) => out.extend_from_slice(format!("{tag} {t}\r\n").as_bytes()),
        }
        wr.write_all(&out).await?;
        wr.flush().await?;
        Ok(flow)
    }

    fn exec(&mut self, name: &str, args: &[Tok], o: &mut Vec<u8>) -> (Done, Flow) {
        let r = match name {
            "CAPABILITY" => {
                o.extend_from_slice(format!("* CAPABILITY {CAPS}\r\n").as_bytes());
                Ok("CAPABILITY completed".into())
            }
            "NOOP" | "CHECK" => {
                self.report_exists(o);
                Ok(format!("{name} completed"))
            }
            "LOGOUT" => {
                o.extend_from_slice(b"* BYE WireShock fake IMAP logging out\r\n");
                return (Ok("LOGOUT completed".into()), Flow::Close);
            }
            "STARTTLS" => Err(no("TLS is not available on the fake server")),
            "ID" => {
                o.extend_from_slice(b"* ID (\"name\" \"WireShock fake IMAP\" \"version\" \"1.0\")\r\n");
                Ok("ID completed".into())
            }
            "LOGIN" => self.login(args),
            _ if !self.authed => Err(bad("Command requires authentication")),
            "ENABLE" => {
                let mut enabled = Vec::new();
                for a in args {
                    if a.upper() == "CONDSTORE" {
                        self.condstore = true;
                        enabled.push("CONDSTORE");
                    }
                }
                o.extend_from_slice(format!("* ENABLED {}\r\n", enabled.join(" ")).trim_end().as_bytes());
                o.extend_from_slice(b"\r\n");
                Ok("ENABLE completed".into())
            }
            "NAMESPACE" => {
                o.extend_from_slice(b"* NAMESPACE ((\"\" \"/\")) NIL NIL\r\n");
                Ok("NAMESPACE completed".into())
            }
            "LIST" => self.list(args, o, false),
            "LSUB" => self.list(args, o, true),
            "STATUS" => self.status(args, o),
            "SELECT" | "EXAMINE" => self.select(args, o, name == "EXAMINE"),
            "CREATE" => self.create(args),
            "DELETE" => self.delete(args),
            "RENAME" => self.rename(args),
            "SUBSCRIBE" | "UNSUBSCRIBE" => Ok(format!("{name} completed")),
            "APPEND" => self.append(args, o),
            _ if self.sel.is_none() => Err(bad("No mailbox selected")),
            "CLOSE" => {
                if !self.sel.as_ref().is_some_and(|s| s.read_only) {
                    let mut sink = Vec::new();
                    let _ = self.expunge(None, &mut sink);
                }
                self.sel = None;
                Ok("CLOSE completed".into())
            }
            "UNSELECT" => {
                self.sel = None;
                Ok("UNSELECT completed".into())
            }
            "EXPUNGE" => self.expunge(None, o),
            "SEARCH" => self.search(args, false, o),
            "FETCH" => self.fetch(args, false, o),
            "STORE" => self.store(args, false, o),
            "COPY" => self.copy(args, false, false, o),
            "MOVE" => self.copy(args, false, true, o),
            "UID" => {
                let sub = args.first().map(|t| t.upper()).unwrap_or_default();
                let rest = args.get(1..).unwrap_or_default();
                match sub.as_str() {
                    "FETCH" => self.fetch(rest, true, o),
                    "SEARCH" => self.search(rest, true, o),
                    "STORE" => self.store(rest, true, o),
                    "COPY" => self.copy(rest, true, false, o),
                    "MOVE" => self.copy(rest, true, true, o),
                    "EXPUNGE" => match rest.first().and_then(|t| t.text()) {
                        Some(set) => self.expunge(Some(&set), o),
                        None => Err(bad("UID EXPUNGE needs a UID set")),
                    },
                    _ => Err(bad("Unknown UID command")),
                }
            }
            _ => Err(bad("Unknown command")),
        };
        (r, Flow::Continue)
    }

    fn report_exists(&mut self, o: &mut Vec<u8>) {
        let Some(sel) = self.sel.as_mut() else { return };
        let st = self.store.lock().unwrap();
        if let Some(f) = st.folder(&sel.name) {
            if f.messages.len() != sel.known_exists {
                sel.known_exists = f.messages.len();
                o.extend_from_slice(format!("* {} EXISTS\r\n", f.messages.len()).as_bytes());
            }
        }
    }

    fn login(&mut self, args: &[Tok]) -> Done {
        let (Some(u), Some(p)) = (args.first().and_then(|t| t.text()), args.get(1).and_then(|t| t.text())) else {
            return Err(bad("LOGIN needs user and password"));
        };
        if u.eq_ignore_ascii_case(USER) && p == PASS {
            self.authed = true;
            Ok(format!("[CAPABILITY {CAPS}] Logged in"))
        } else {
            Err(no("[AUTHENTICATIONFAILED] Invalid credentials"))
        }
    }

    async fn authenticate<W: AsyncWrite + Unpin>(&mut self, tag: &str, args: &[Tok], rd: &mut Reader, wr: &mut W) -> io::Result<Flow> {
        let reply = |s: String| format!("{tag} {s}\r\n");
        let mech = args.first().map(|t| t.upper()).unwrap_or_default();
        if self.authed {
            wr.write_all(reply(bad("Already authenticated")).as_bytes()).await?;
            return Ok(Flow::Continue);
        }
        if mech != "PLAIN" {
            wr.write_all(reply(no("[CANNOT] Unsupported SASL mechanism")).as_bytes()).await?;
            return Ok(Flow::Continue);
        }
        let resp = match args.get(1).and_then(|t| t.text()) {
            Some(ir) => ir,
            None => {
                wr.write_all(b"+ \r\n").await?;
                wr.flush().await?;
                let mut line = String::new();
                if rd.read_line(&mut line).await? == 0 {
                    return Ok(Flow::Close);
                }
                line.trim().to_string()
            }
        };
        if resp == "*" {
            wr.write_all(reply(bad("Authentication cancelled")).as_bytes()).await?;
            return Ok(Flow::Continue);
        }
        let decoded = if resp == "=" {
            Vec::new()
        } else {
            base64::engine::general_purpose::STANDARD.decode(resp.as_bytes()).unwrap_or_default()
        };
        let parts: Vec<&[u8]> = decoded.split(|&c| c == 0).collect();
        let ok = parts.len() == 3
            && String::from_utf8_lossy(parts[1]).eq_ignore_ascii_case(USER)
            && parts[2] == PASS.as_bytes();
        if ok {
            self.authed = true;
            wr.write_all(format!("{tag} OK [CAPABILITY {CAPS}] Authenticated\r\n").as_bytes()).await?;
        } else {
            eprintln!("[imap {}] AUTHENTICATE PLAIN failed", self.peer);
            wr.write_all(reply(no("[AUTHENTICATIONFAILED] Invalid credentials")).as_bytes()).await?;
        }
        wr.flush().await?;
        Ok(Flow::Continue)
    }

    async fn idle<W: AsyncWrite + Unpin>(&mut self, tag: &str, rd: &mut Reader, wr: &mut W) -> io::Result<Flow> {
        wr.write_all(b"+ idling\r\n").await?;
        wr.flush().await?;
        let mut buf = Vec::new();
        loop {
            tokio::select! {
                r = rd.read_until(b'\n', &mut buf) => {
                    if r? == 0 {
                        return Ok(Flow::Close);
                    }
                    let line = String::from_utf8_lossy(&buf).trim().to_ascii_uppercase();
                    buf.clear();
                    if line == "DONE" {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(2)) => {
                    let mut o = Vec::new();
                    self.report_exists(&mut o);
                    if !o.is_empty() {
                        wr.write_all(&o).await?;
                        wr.flush().await?;
                    }
                }
            }
        }
        wr.write_all(format!("{tag} OK IDLE terminated\r\n").as_bytes()).await?;
        wr.flush().await?;
        Ok(Flow::Continue)
    }

    fn list(&mut self, args: &[Tok], o: &mut Vec<u8>, lsub: bool) -> Done {
        let mut i = 0;
        let mut special_only = false;
        if let Some(Tok::List(opts)) = args.first() {
            special_only = opts.iter().any(|t| t.is_atom("SPECIAL-USE"));
            i = 1;
        }
        let reference = args.get(i).and_then(|t| t.text()).ok_or_else(|| bad("Missing reference"))?;
        let patterns: Vec<String> = match args.get(i + 1) {
            Some(Tok::List(l)) => l.iter().filter_map(|t| t.text()).collect(),
            Some(t) => vec![t.text().unwrap_or_default()],
            None => return Err(bad("Missing mailbox pattern")),
        };
        let verb = if lsub { "LSUB" } else { "LIST" };
        if patterns.len() == 1 && patterns[0].is_empty() {
            o.extend_from_slice(format!("* {verb} (\\Noselect) \"/\" \"\"\r\n").as_bytes());
            return Ok(format!("{verb} completed"));
        }
        let st = self.store.lock().unwrap();
        for f in &st.folders {
            if special_only && f.special_use.is_none() {
                continue;
            }
            let hit = patterns.iter().any(|p| {
                let full = format!("{reference}{p}");
                wildmatch(full.as_bytes(), f.name.as_bytes())
                    || (f.name == "INBOX" && wildmatch(full.to_ascii_uppercase().as_bytes(), b"INBOX"))
            });
            if !hit {
                continue;
            }
            let prefix = format!("{}/", f.name);
            let children = st.folders.iter().any(|g| g.name.starts_with(&prefix));
            let mut attrs = vec![if children { "\\HasChildren" } else { "\\HasNoChildren" }];
            if let Some(su) = f.special_use {
                attrs.push(su);
            }
            o.extend_from_slice(format!("* {verb} ({}) \"/\" {}\r\n", attrs.join(" "), qstr(&f.name)).as_bytes());
        }
        Ok(format!("{verb} completed"))
    }

    fn status(&mut self, args: &[Tok], o: &mut Vec<u8>) -> Done {
        let name = args.first().and_then(|t| t.text()).ok_or_else(|| bad("Missing mailbox"))?;
        let Some(Tok::List(items)) = args.get(1) else {
            return Err(bad("Missing status items"));
        };
        let st = self.store.lock().unwrap();
        let f = st.folder(&name).ok_or_else(|| no("[NONEXISTENT] No such mailbox"))?;
        let mut out = Vec::new();
        for it in items {
            let it = it.upper();
            let v: u64 = match it.as_str() {
                "MESSAGES" => f.messages.len() as u64,
                "RECENT" => 0,
                "UIDNEXT" => f.uid_next as u64,
                "UIDVALIDITY" => f.uid_validity as u64,
                "UNSEEN" => f.unseen() as u64,
                "HIGHESTMODSEQ" => f.highest_modseq,
                "SIZE" => f.messages.iter().map(|m| m.raw.len() as u64).sum(),
                _ => return Err(bad(&format!("Unknown status item {it}"))),
            };
            out.push(format!("{it} {v}"));
        }
        o.extend_from_slice(format!("* STATUS {} ({})\r\n", qstr(&f.name), out.join(" ")).as_bytes());
        Ok("STATUS completed".into())
    }

    fn select(&mut self, args: &[Tok], o: &mut Vec<u8>, read_only: bool) -> Done {
        self.sel = None;
        let name = args.first().and_then(|t| t.text()).ok_or_else(|| bad("Missing mailbox"))?;
        if let Some(Tok::List(params)) = args.get(1) {
            if params.iter().any(|t| t.is_atom("CONDSTORE")) {
                self.condstore = true;
            }
        }
        let st = self.store.lock().unwrap();
        let f = st.folder(&name).ok_or_else(|| no("[NONEXISTENT] No such mailbox"))?;
        let mut s = String::new();
        s.push_str("* FLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft $Forwarded $Junk $NotJunk)\r\n");
        s.push_str(&format!("* {} EXISTS\r\n* 0 RECENT\r\n", f.messages.len()));
        if let Some(i) = f.messages.iter().position(|m| !m.has_flag("\\Seen")) {
            s.push_str(&format!("* OK [UNSEEN {}] First unseen\r\n", i + 1));
        }
        s.push_str(&format!("* OK [UIDVALIDITY {}] UIDs valid\r\n", f.uid_validity));
        s.push_str(&format!("* OK [UIDNEXT {}] Predicted next UID\r\n", f.uid_next));
        if read_only {
            s.push_str("* OK [PERMANENTFLAGS ()] Read-only mailbox\r\n");
        } else {
            s.push_str("* OK [PERMANENTFLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft $Forwarded $Junk $NotJunk \\*)] Flags permitted\r\n");
        }
        s.push_str(&format!("* OK [HIGHESTMODSEQ {}] Highest\r\n", f.highest_modseq));
        o.extend_from_slice(s.as_bytes());
        let mode = if read_only { "READ-ONLY" } else { "READ-WRITE" };
        let done = format!("[{mode}] {} completed", if read_only { "EXAMINE" } else { "SELECT" });
        self.sel = Some(Selected {
            name: f.name.clone(),
            read_only,
            known_exists: f.messages.len(),
        });
        Ok(done)
    }

    fn create(&mut self, args: &[Tok]) -> Done {
        let name = args.first().and_then(|t| t.text()).ok_or_else(|| bad("Missing mailbox"))?;
        let mut st = self.store.lock().unwrap();
        // Create missing parents too (RFC 3501 §6.3.3 allows it).
        let clean = norm(&name);
        let mut acc = String::new();
        for seg in clean.split('/') {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            if acc != clean && st.folder(&acc).is_none() {
                st.create(&acc, None);
            }
        }
        if st.create(&clean, None) {
            Ok("CREATE completed".into())
        } else {
            Err(no("[ALREADYEXISTS] Mailbox already exists"))
        }
    }

    fn delete(&mut self, args: &[Tok]) -> Done {
        let name = norm(&args.first().and_then(|t| t.text()).ok_or_else(|| bad("Missing mailbox"))?);
        if name == "INBOX" {
            return Err(no("Cannot delete INBOX"));
        }
        let mut st = self.store.lock().unwrap();
        let before = st.folders.len();
        st.folders.retain(|f| f.name != name);
        if st.folders.len() == before {
            return Err(no("[NONEXISTENT] No such mailbox"));
        }
        if self.sel.as_ref().is_some_and(|s| s.name == name) {
            self.sel = None;
        }
        Ok("DELETE completed".into())
    }

    fn rename(&mut self, args: &[Tok]) -> Done {
        let (Some(from), Some(to)) = (args.first().and_then(|t| t.text()), args.get(1).and_then(|t| t.text())) else {
            return Err(bad("RENAME needs two mailboxes"));
        };
        let (from, to) = (norm(&from), norm(&to));
        if from == "INBOX" {
            return Err(no("Renaming INBOX is not supported by the fake server"));
        }
        let mut st = self.store.lock().unwrap();
        if st.folder(&to).is_some() {
            return Err(no("[ALREADYEXISTS] Target exists"));
        }
        if st.folder(&from).is_none() {
            return Err(no("[NONEXISTENT] No such mailbox"));
        }
        let prefix = format!("{from}/");
        for f in st.folders.iter_mut() {
            if f.name == from {
                f.name = to.clone();
            } else if let Some(rest) = f.name.strip_prefix(&prefix) {
                f.name = format!("{to}/{rest}");
            }
        }
        Ok("RENAME completed".into())
    }

    fn append(&mut self, args: &[Tok], o: &mut Vec<u8>) -> Done {
        let name = args.first().and_then(|t| t.text()).ok_or_else(|| bad("Missing mailbox"))?;
        if args.len() < 2 {
            return Err(bad("Missing message literal"));
        }
        let Some(Tok::Str(raw)) = args.last() else {
            return Err(bad("Message must be a literal"));
        };
        let mut flags = Vec::new();
        let mut date = now_secs();
        for t in &args[1..args.len() - 1] {
            match t {
                Tok::List(l) => flags = l.iter().filter_map(|x| x.text()).collect(),
                other => {
                    let s = other.text().unwrap_or_default();
                    date = parse_imap_datetime(&s).ok_or_else(|| bad("Invalid date-time"))?;
                }
            }
        }
        let mut st = self.store.lock().unwrap();
        let (uv, uid) = st
            .append(&name, &flags, date, raw.clone())
            .ok_or_else(|| no("[TRYCREATE] No such mailbox"))?;
        if let Some(sel) = self.sel.as_mut() {
            if sel.name == norm(&name) {
                let n = st.folder(&name).map_or(0, |f| f.messages.len());
                sel.known_exists = n;
                o.extend_from_slice(format!("* {n} EXISTS\r\n").as_bytes());
            }
        }
        Ok(format!("[APPENDUID {uv} {uid}] APPEND completed"))
    }

    /// EXPUNGE (uid_set None) or UID EXPUNGE <set>.
    fn expunge(&mut self, uid_set: Option<&str>, o: &mut Vec<u8>) -> Done {
        let sel = self.sel.as_mut().ok_or_else(|| bad("No mailbox selected"))?;
        if sel.read_only {
            return Err(no("[READ-ONLY] Mailbox is read-only"));
        }
        let mut st = self.store.lock().unwrap();
        let ms = st.next_modseq();
        let f = st.folder_mut(&sel.name).ok_or_else(|| no("Mailbox vanished"))?;
        let range = match uid_set {
            Some(s) => Some(parse_set(s, f.messages.last().map_or(0, |m| m.uid)).ok_or_else(|| bad("Invalid UID set"))?),
            None => None,
        };
        let mut seqs = Vec::new();
        for (i, m) in f.messages.iter().enumerate() {
            if m.has_flag("\\Deleted") && range.as_ref().is_none_or(|r| in_set(r, m.uid)) {
                seqs.push(i);
            }
        }
        for &i in seqs.iter().rev() {
            f.messages.remove(i);
            o.extend_from_slice(format!("* {} EXPUNGE\r\n", i + 1).as_bytes());
        }
        if !seqs.is_empty() {
            f.highest_modseq = ms;
        }
        sel.known_exists = f.messages.len();
        Ok("EXPUNGE completed".into())
    }

    fn search(&mut self, args: &[Tok], uid: bool, o: &mut Vec<u8>) -> Done {
        let mut i = 0;
        if args.first().is_some_and(|t| t.is_atom("CHARSET")) {
            i = 2;
        }
        // ESEARCH-style "RETURN (...)" is not supported; skip it if present.
        if args.get(i).is_some_and(|t| t.is_atom("RETURN")) {
            i += 2;
        }
        let mut keys = Vec::new();
        while i < args.len() {
            keys.push(search_key(args, &mut i).map_err(|e| bad(&e))?);
        }
        let key = Key::And(keys);
        let sel = self.sel.as_ref().ok_or_else(|| bad("No mailbox selected"))?;
        let st = self.store.lock().unwrap();
        let f = st.folder(&sel.name).ok_or_else(|| no("Mailbox vanished"))?;
        let mut hits = Vec::new();
        let mut max_mod = 0;
        for (idx, m) in f.messages.iter().enumerate() {
            if matches(&key, m, idx as u32 + 1, f) {
                hits.push(if uid { m.uid } else { idx as u32 + 1 });
                max_mod = max_mod.max(m.modseq);
            }
        }
        let mut line = String::from("* SEARCH");
        for h in &hits {
            line.push_str(&format!(" {h}"));
        }
        if uses_modseq(&key) && !hits.is_empty() {
            line.push_str(&format!(" (MODSEQ {max_mod})"));
        }
        line.push_str("\r\n");
        o.extend_from_slice(line.as_bytes());
        Ok("SEARCH completed".into())
    }

    fn fetch(&mut self, args: &[Tok], uid: bool, o: &mut Vec<u8>) -> Done {
        let set = args.first().and_then(|t| t.text()).ok_or_else(|| bad("Missing sequence set"))?;
        let mut items = Vec::new();
        match args.get(1) {
            Some(Tok::List(l)) => {
                for t in l {
                    let a = t.text().ok_or_else(|| bad("Invalid fetch item"))?;
                    items.extend(parse_item(&a).ok_or_else(|| bad(&format!("Unknown fetch item {a}")))?);
                }
            }
            Some(t) => {
                let a = t.text().unwrap_or_default();
                items.extend(parse_item(&a).ok_or_else(|| bad(&format!("Unknown fetch item {a}")))?);
            }
            None => return Err(bad("Missing fetch items")),
        }
        let mut changed_since = None;
        if let Some(Tok::List(mods)) = args.get(2) {
            let mut j = 0;
            while j < mods.len() {
                if mods[j].is_atom("CHANGEDSINCE") {
                    changed_since = mods.get(j + 1).and_then(|t| t.text()).and_then(|s| s.parse::<u64>().ok());
                    j += 1;
                }
                j += 1;
            }
            if changed_since.is_none() {
                return Err(bad("Unsupported FETCH modifier"));
            }
        }
        if uid && !items.iter().any(|i| matches!(i, Item::Uid)) {
            items.insert(0, Item::Uid);
        }
        let want_modseq = changed_since.is_some() || items.iter().any(|i| matches!(i, Item::Modseq));
        if changed_since.is_some() && !items.iter().any(|i| matches!(i, Item::Modseq)) {
            items.push(Item::Modseq);
        }
        let sets_seen = items.iter().any(|i| {
            matches!(i, Item::Rfc822 | Item::Rfc822Text) || matches!(i, Item::Section { peek: false, .. })
        });
        let sel = self.sel.as_ref().ok_or_else(|| bad("No mailbox selected"))?;
        let (fname, read_only) = (sel.name.clone(), sel.read_only);
        let mut guard = self.store.lock().unwrap();
        let store = &mut *guard;
        let fi = store.folders.iter().position(|f| f.name == fname).ok_or_else(|| no("Mailbox vanished"))?;
        let idxs = targets(&store.folders[fi], &set, uid).ok_or_else(|| bad("Invalid sequence set"))?;
        for i in idxs {
            if let Some(cs) = changed_since {
                if store.folders[fi].messages[i].modseq <= cs {
                    continue;
                }
            }
            let mut seen_changed = false;
            if sets_seen && !read_only && !store.folders[fi].messages[i].has_flag("\\Seen") {
                store.modseq += 1;
                let ms = store.modseq;
                let f = &mut store.folders[fi];
                f.messages[i].set_flag("\\Seen", true);
                f.messages[i].modseq = ms;
                f.highest_modseq = ms;
                seen_changed = true;
            }
            let m = &store.folders[fi].messages[i];
            let mut parts: Vec<Vec<u8>> = Vec::new();
            let mut has_flags = false;
            for it in &items {
                let p: Vec<u8> = match it {
                    Item::Uid => format!("UID {}", m.uid).into_bytes(),
                    Item::Flags => {
                        has_flags = true;
                        format!("FLAGS {}", flags_str(m)).into_bytes()
                    }
                    Item::InternalDate => format!("INTERNALDATE \"{}\"", imap_datetime(m.internal_date)).into_bytes(),
                    Item::Size => format!("RFC822.SIZE {}", m.raw.len()).into_bytes(),
                    Item::Envelope => format!("ENVELOPE {}", mime::envelope(&m.mime)).into_bytes(),
                    Item::BodyStructure => format!("BODYSTRUCTURE {}", mime::bodystructure(&m.raw, &m.mime, true)).into_bytes(),
                    Item::Body => format!("BODY {}", mime::bodystructure(&m.raw, &m.mime, false)).into_bytes(),
                    Item::Modseq => format!("MODSEQ ({})", m.modseq).into_bytes(),
                    Item::Rfc822 => literal_item("RFC822", &m.raw),
                    Item::Rfc822Header => literal_item("RFC822.HEADER", &m.raw[m.mime.start..m.mime.body_start]),
                    Item::Rfc822Text => literal_item("RFC822.TEXT", &m.raw[m.mime.body_start..]),
                    Item::Section { section, partial, .. } => {
                        let data = mime::section_bytes(&m.raw, &m.mime, section).unwrap_or_default();
                        let mut name = format!("BODY[{section}]");
                        let slice = match partial {
                            Some((off, len)) => {
                                name.push_str(&format!("<{off}>"));
                                let s = (*off).min(data.len());
                                let e = len.map_or(data.len(), |l| (s + l).min(data.len()));
                                &data[s..e]
                            }
                            None => &data[..],
                        };
                        literal_item(&name, slice)
                    }
                };
                parts.push(p);
            }
            if seen_changed && !has_flags {
                parts.push(format!("FLAGS {}", flags_str(m)).into_bytes());
                if !want_modseq && self.condstore {
                    parts.push(format!("MODSEQ ({})", m.modseq).into_bytes());
                }
            }
            o.extend_from_slice(format!("* {} FETCH (", i + 1).as_bytes());
            o.extend_from_slice(&parts.join(&b' '));
            o.extend_from_slice(b")\r\n");
        }
        Ok("FETCH completed".into())
    }

    fn store(&mut self, args: &[Tok], uid: bool, o: &mut Vec<u8>) -> Done {
        let set = args.first().and_then(|t| t.text()).ok_or_else(|| bad("Missing sequence set"))?;
        let mut idx = 1;
        let mut unchanged_since = None;
        if let Some(Tok::List(mods)) = args.get(1) {
            if mods.first().is_some_and(|t| t.is_atom("UNCHANGEDSINCE")) {
                unchanged_since = mods.get(1).and_then(|t| t.text()).and_then(|s| s.parse::<u64>().ok());
            }
            if unchanged_since.is_none() {
                return Err(bad("Unsupported STORE modifier"));
            }
            idx = 2;
        }
        let op = args.get(idx).map(|t| t.upper()).ok_or_else(|| bad("Missing STORE operation"))?;
        let flags: Vec<String> = match args.get(idx + 1) {
            Some(Tok::List(l)) => l.iter().filter_map(|t| t.text()).collect(),
            Some(_) => args[idx + 1..].iter().filter_map(|t| t.text()).collect(),
            None => return Err(bad("Missing flags")),
        };
        let silent = op.ends_with(".SILENT");
        let mode = match op.trim_end_matches(".SILENT") {
            "+FLAGS" => '+',
            "-FLAGS" => '-',
            "FLAGS" => '=',
            _ => return Err(bad("Invalid STORE operation")),
        };
        let sel = self.sel.as_ref().ok_or_else(|| bad("No mailbox selected"))?;
        if sel.read_only {
            return Err(no("[READ-ONLY] Mailbox is read-only"));
        }
        let fname = sel.name.clone();
        let condstore = self.condstore || unchanged_since.is_some();
        let mut guard = self.store.lock().unwrap();
        let store = &mut *guard;
        let fi = store.folders.iter().position(|f| f.name == fname).ok_or_else(|| no("Mailbox vanished"))?;
        let idxs = targets(&store.folders[fi], &set, uid).ok_or_else(|| bad("Invalid sequence set"))?;
        let mut modified = Vec::new();
        for i in idxs {
            let m = &mut store.folders[fi].messages[i];
            if let Some(u) = unchanged_since {
                if m.modseq > u {
                    modified.push(if uid { m.uid } else { i as u32 + 1 });
                    continue;
                }
            }
            let mut changed = false;
            match mode {
                '+' => {
                    for f in &flags {
                        changed |= m.set_flag(f, true);
                    }
                }
                '-' => {
                    for f in &flags {
                        changed |= m.set_flag(f, false);
                    }
                }
                _ => {
                    let old = m.flags.clone();
                    m.flags.clear();
                    for f in &flags {
                        m.set_flag(f, true);
                    }
                    let mut a: Vec<String> = old.iter().map(|s| s.to_ascii_lowercase()).collect();
                    let mut b: Vec<String> = m.flags.iter().map(|s| s.to_ascii_lowercase()).collect();
                    a.sort();
                    b.sort();
                    changed = a != b;
                }
            }
            if changed {
                store.modseq += 1;
                let ms = store.modseq;
                let f = &mut store.folders[fi];
                f.messages[i].modseq = ms;
                f.highest_modseq = ms;
            }
            let m = &store.folders[fi].messages[i];
            if !silent {
                let mut line = format!("* {} FETCH (FLAGS {}", i + 1, flags_str(m));
                if uid {
                    line.push_str(&format!(" UID {}", m.uid));
                }
                if condstore {
                    line.push_str(&format!(" MODSEQ ({})", m.modseq));
                }
                line.push_str(")\r\n");
                o.extend_from_slice(line.as_bytes());
            }
        }
        if modified.is_empty() {
            Ok("STORE completed".into())
        } else {
            Ok(format!("[MODIFIED {}] Conditional STORE failed", join_nums(&modified)))
        }
    }

    fn copy(&mut self, args: &[Tok], uid: bool, is_move: bool, o: &mut Vec<u8>) -> Done {
        let set = args.first().and_then(|t| t.text()).ok_or_else(|| bad("Missing sequence set"))?;
        let dest = args.get(1).and_then(|t| t.text()).ok_or_else(|| bad("Missing destination"))?;
        let sel = self.sel.as_mut().ok_or_else(|| bad("No mailbox selected"))?;
        if is_move && sel.read_only {
            return Err(no("[READ-ONLY] Mailbox is read-only"));
        }
        let mut st = self.store.lock().unwrap();
        if st.folder(&dest).is_none() {
            return Err(no("[TRYCREATE] No such mailbox"));
        }
        let src = st.folder(&sel.name).ok_or_else(|| no("Mailbox vanished"))?;
        let idxs = targets(src, &set, uid).ok_or_else(|| bad("Invalid sequence set"))?;
        let copies: Vec<(u32, Vec<String>, i64, Vec<u8>)> = idxs
            .iter()
            .map(|&i| {
                let m = &src.messages[i];
                (m.uid, m.flags.clone(), m.internal_date, m.raw.clone())
            })
            .collect();
        let verb = if is_move { "MOVE" } else { "COPY" };
        if copies.is_empty() {
            return Ok(format!("{verb} completed (no messages)"));
        }
        let mut src_uids = Vec::new();
        let mut dst_uids = Vec::new();
        let mut uv = 0;
        for (suid, flags, date, raw) in copies {
            let (v, nuid) = st.append(&dest, &flags, date, raw).ok_or_else(|| no("Copy failed"))?;
            uv = v;
            src_uids.push(suid);
            dst_uids.push(nuid);
        }
        let code = format!("[COPYUID {uv} {} {}]", join_nums(&src_uids), join_nums(&dst_uids));
        let same_folder = norm(&dest) == sel.name;
        if is_move {
            o.extend_from_slice(format!("* OK {code} Moved\r\n").as_bytes());
            let ms = st.next_modseq();
            let f = st.folder_mut(&sel.name).ok_or_else(|| no("Mailbox vanished"))?;
            let mut sorted = idxs.clone();
            sorted.sort_unstable();
            for &i in sorted.iter().rev() {
                f.messages.remove(i);
                o.extend_from_slice(format!("* {} EXPUNGE\r\n", i + 1).as_bytes());
            }
            f.highest_modseq = ms;
            sel.known_exists = f.messages.len();
            if same_folder {
                o.extend_from_slice(format!("* {} EXISTS\r\n", f.messages.len()).as_bytes());
            }
            Ok(format!("{verb} completed"))
        } else {
            if same_folder {
                let n = st.folder(&dest).map_or(0, |f| f.messages.len());
                sel.known_exists = n;
                o.extend_from_slice(format!("* {n} EXISTS\r\n").as_bytes());
            }
            Ok(format!("{code} {verb} completed"))
        }
    }
}

fn literal_item(name: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("{name} {{{}}}\r\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v
}
