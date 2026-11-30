//! IMAP response parsing (RFC 3501 / 9051 grammar, tolerant of real-world
//! server quirks) and BODYSTRUCTURE analysis.
//!
//! A complete response (first line plus every literal and continuation
//! line) is read into one buffer by the client; literals stay in place as
//! `{n}\r\n<n bytes>` and are sliced out here without re-scanning.

use crate::{MailError, Result};

/// A parsed IMAP data item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// Atom or number (also flags like `\Seen` and section keys like
    /// `BODY[HEADER.FIELDS (FROM)]<0>`).
    Atom(String),
    /// Quoted string or literal.
    Str(Vec<u8>),
    List(Vec<Value>),
    Nil,
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Atom(a) => Some(a),
            Value::Str(s) => std::str::from_utf8(s).ok(),
            _ => None,
        }
    }

    /// String content (atom, quoted or literal), lossy UTF-8.
    pub fn to_string_lossy(&self) -> Option<String> {
        match self {
            Value::Atom(a) => Some(a.clone()),
            Value::Str(s) => Some(String::from_utf8_lossy(s).into_owned()),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Atom(a) => Some(a.as_bytes()),
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Atom(a) => a.parse().ok(),
            Value::Str(s) => std::str::from_utf8(s).ok()?.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        self.as_u64().and_then(|v| u32::try_from(v).ok())
    }

    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Value::List(l) => Some(l),
            _ => None,
        }
    }

    pub fn is_nil(&self) -> bool {
        matches!(self, Value::Nil)
    }

    pub fn into_bytes(self) -> Option<Vec<u8>> {
        match self {
            Value::Atom(a) => Some(a.into_bytes()),
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// Status of a tagged / untagged condition response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    No,
    Bad,
    Bye,
    PreAuth,
}

/// `resp-text`: optional `[CODE args]` plus human readable text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RespText {
    /// Upper-cased response code atom, e.g. "UIDVALIDITY".
    pub code: Option<String>,
    /// Raw arguments of the response code (after the atom).
    pub code_args: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Response {
    /// `+ text` continuation request.
    Continue(String),
    /// `tag OK|NO|BAD ...`
    Tagged { tag: String, status: Status, text: RespText },
    /// `* OK|NO|BAD|BYE|PREAUTH ...`
    Condition { status: Status, text: RespText },
    /// `* <n> EXISTS|RECENT|EXPUNGE`
    Numbered { num: u32, kind: String },
    /// `* <n> FETCH (...)`
    Fetch { seq: u32, items: Vec<Value> },
    /// Any other untagged response: keyword + remaining values
    /// (CAPABILITY, LIST, LSUB, STATUS, SEARCH, ESEARCH, FLAGS, ENABLED,
    /// VANISHED, ID, NAMESPACE...).
    Data { keyword: String, values: Vec<Value> },
}

struct Lexer<'a> {
    b: &'a [u8],
    p: usize,
}

fn perr(msg: &str, b: &[u8], p: usize) -> MailError {
    let start = p.saturating_sub(20);
    let end = (p + 40).min(b.len());
    MailError::Protocol(format!(
        "{msg} at {p}: {:?}",
        String::from_utf8_lossy(&b[start..end])
    ))
}

impl<'a> Lexer<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.p).copied()
    }
    fn at_end(&self) -> bool {
        matches!(self.peek(), None | Some(b'\r') | Some(b'\n'))
    }
    fn skip_sp(&mut self) {
        while matches!(self.peek(), Some(b' ') | Some(b'\t')) {
            self.p += 1;
        }
    }
    /// Rest of the current line (without CRLF), consuming it.
    fn rest_of_line(&mut self) -> String {
        let start = self.p;
        while !self.at_end() {
            self.p += 1;
        }
        let s = String::from_utf8_lossy(&self.b[start..self.p]).into_owned();
        self.skip_eol();
        s
    }
    fn skip_eol(&mut self) {
        if self.peek() == Some(b'\r') {
            self.p += 1;
        }
        if self.peek() == Some(b'\n') {
            self.p += 1;
        }
    }

    /// Read a plain token up to the next space (used for tags / keywords).
    fn token(&mut self) -> String {
        let start = self.p;
        while let Some(c) = self.peek() {
            if c == b' ' || c == b'\r' || c == b'\n' {
                break;
            }
            self.p += 1;
        }
        String::from_utf8_lossy(&self.b[start..self.p]).into_owned()
    }

    fn atom(&mut self) -> String {
        let start = self.p;
        while let Some(c) = self.peek() {
            match c {
                b' ' | b'(' | b')' | b'"' | b'\r' | b'\n' | b'{' => break,
                b'[' => {
                    // Section spec: consume up to the matching ']' including
                    // spaces and parentheses ("BODY[HEADER.FIELDS (A B)]").
                    let mut depth = 0usize;
                    while let Some(c) = self.peek() {
                        if c == b'\r' || c == b'\n' {
                            break;
                        }
                        self.p += 1;
                        if c == b'[' {
                            depth += 1;
                        } else if c == b']' {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                    }
                }
                b']' => {
                    // Stray ']' (e.g. end of a resp-text code); stop here
                    // unless it is the first char.
                    if self.p == start {
                        self.p += 1;
                    }
                    break;
                }
                _ => self.p += 1,
            }
        }
        // Partial fetch origin "<0>" is part of the atom chars already.
        String::from_utf8_lossy(&self.b[start..self.p]).into_owned()
    }

    fn quoted(&mut self) -> Result<Vec<u8>> {
        debug_assert_eq!(self.peek(), Some(b'"'));
        self.p += 1;
        let mut out = Vec::new();
        loop {
            match self.peek() {
                None | Some(b'\r') | Some(b'\n') => {
                    return Err(perr("unterminated quoted string", self.b, self.p))
                }
                Some(b'\\') => {
                    self.p += 1;
                    if let Some(c) = self.peek() {
                        if c == b'\r' || c == b'\n' {
                            continue;
                        }
                        out.push(c);
                        self.p += 1;
                    }
                }
                Some(b'"') => {
                    self.p += 1;
                    return Ok(out);
                }
                Some(c) => {
                    out.push(c);
                    self.p += 1;
                }
            }
        }
    }

    fn literal(&mut self) -> Result<Vec<u8>> {
        if self.peek() == Some(b'~') {
            self.p += 1;
        }
        debug_assert_eq!(self.peek(), Some(b'{'));
        let open = self.p;
        self.p += 1;
        let start = self.p;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.p += 1;
        }
        let n: usize = std::str::from_utf8(&self.b[start..self.p])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| perr("bad literal length", self.b, open))?;
        if self.peek() == Some(b'+') || self.peek() == Some(b'-') {
            self.p += 1;
        }
        if self.peek() != Some(b'}') {
            return Err(perr("bad literal", self.b, open));
        }
        self.p += 1;
        self.skip_eol();
        if self.p + n > self.b.len() {
            return Err(perr("truncated literal", self.b, open));
        }
        let v = self.b[self.p..self.p + n].to_vec();
        self.p += n;
        Ok(v)
    }

    fn value(&mut self) -> Result<Value> {
        self.skip_sp();
        match self.peek() {
            None | Some(b'\r') | Some(b'\n') => Err(perr("unexpected end of response", self.b, self.p)),
            Some(b'(') => {
                self.p += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_sp();
                    match self.peek() {
                        Some(b')') => {
                            self.p += 1;
                            break;
                        }
                        None => return Err(perr("unterminated list", self.b, self.p)),
                        Some(b'\r') | Some(b'\n') => {
                            // Tolerate a line break inside a list (some
                            // servers wrap long FETCH responses).
                            self.skip_eol();
                            if self.peek().is_none() {
                                return Err(perr("unterminated list", self.b, self.p));
                            }
                        }
                        _ => items.push(self.value()?),
                    }
                }
                Ok(Value::List(items))
            }
            Some(b'"') => Ok(Value::Str(self.quoted()?)),
            Some(b'{') => Ok(Value::Str(self.literal()?)),
            Some(b'~') if self.b.get(self.p + 1) == Some(&b'{') => Ok(Value::Str(self.literal()?)),
            Some(b')') => {
                // Unbalanced ')' — skip it to stay tolerant.
                self.p += 1;
                self.value()
            }
            _ => {
                let a = self.atom();
                if a.is_empty() {
                    let c = self.peek();
                    return Err(perr(&format!("unexpected byte {c:?}"), self.b, self.p));
                }
                if a.eq_ignore_ascii_case("NIL") {
                    Ok(Value::Nil)
                } else {
                    Ok(Value::Atom(a))
                }
            }
        }
    }

    fn values_to_end(&mut self) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        loop {
            self.skip_sp();
            if self.at_end() {
                break;
            }
            out.push(self.value()?);
        }
        self.skip_eol();
        Ok(out)
    }

    fn resp_text(&mut self) -> RespText {
        self.skip_sp();
        let mut rt = RespText::default();
        if self.peek() == Some(b'[') {
            self.p += 1;
            let start = self.p;
            let mut depth = 0i32;
            while let Some(c) = self.peek() {
                if c == b'\r' || c == b'\n' {
                    break;
                }
                if c == b'[' || c == b'(' {
                    depth += 1;
                } else if c == b')' {
                    depth -= 1;
                } else if c == b']' {
                    if depth <= 0 {
                        break;
                    }
                    depth -= 1;
                }
                self.p += 1;
            }
            let inner = String::from_utf8_lossy(&self.b[start..self.p]).into_owned();
            if self.peek() == Some(b']') {
                self.p += 1;
            }
            let inner = inner.trim();
            let (code, args) = match inner.find(' ') {
                Some(i) => (&inner[..i], inner[i + 1..].trim()),
                None => (inner, ""),
            };
            rt.code = Some(code.to_ascii_uppercase());
            rt.code_args = args.to_string();
            self.skip_sp();
        }
        rt.text = self.rest_of_line();
        rt
    }
}

fn status_of(s: &str) -> Option<Status> {
    Some(match s.to_ascii_uppercase().as_str() {
        "OK" => Status::Ok,
        "NO" => Status::No,
        "BAD" => Status::Bad,
        "BYE" => Status::Bye,
        "PREAUTH" => Status::PreAuth,
        _ => return None,
    })
}

/// Parse one complete response (as assembled by the client's reader).
pub fn parse_response(buf: &[u8]) -> Result<Response> {
    let mut lx = Lexer::new(buf);
    match lx.peek() {
        Some(b'+') => {
            lx.p += 1;
            lx.skip_sp();
            Ok(Response::Continue(lx.rest_of_line()))
        }
        Some(b'*') => {
            lx.p += 1;
            lx.skip_sp();
            let first = lx.token();
            if let Some(st) = status_of(&first) {
                return Ok(Response::Condition { status: st, text: lx.resp_text() });
            }
            if let Ok(num) = first.parse::<u32>() {
                lx.skip_sp();
                let kind = lx.token().to_ascii_uppercase();
                if kind == "FETCH" {
                    lx.skip_sp();
                    let v = lx.value()?;
                    let items = match v {
                        Value::List(l) => l,
                        _ => return Err(perr("FETCH without list", buf, lx.p)),
                    };
                    return Ok(Response::Fetch { seq: num, items });
                }
                return Ok(Response::Numbered { num, kind });
            }
            let keyword = first.to_ascii_uppercase();
            // Capability-like responses are plain atom lists; parse them
            // permissively so odd tokens never fail the whole response.
            let values = match lx.values_to_end() {
                Ok(v) => v,
                Err(e) if keyword == "CAPABILITY" || keyword == "SEARCH" => {
                    let _ = e;
                    let mut l2 = Lexer::new(buf);
                    l2.p = buf.iter().position(|&b| b == b' ').unwrap_or(0);
                    l2.rest_of_line()
                        .split_whitespace()
                        .skip(1)
                        .map(|s| Value::Atom(s.to_string()))
                        .collect()
                }
                Err(e) => return Err(e),
            };
            Ok(Response::Data { keyword, values })
        }
        Some(_) => {
            let tag = lx.token();
            lx.skip_sp();
            let st = lx.token();
            let status = status_of(&st).ok_or_else(|| perr("bad tagged status", buf, lx.p))?;
            Ok(Response::Tagged { tag, status, text: lx.resp_text() })
        }
        None => Err(MailError::Protocol("empty response".into())),
    }
}

/// If a line (as received, with CRLF) ends with a literal header `{n}` /
/// `{n+}` / `~{n}`, return n.
pub fn trailing_literal(line: &[u8]) -> Option<usize> {
    let l = crate::io::trim_eol(line);
    if l.last() != Some(&b'}') {
        return None;
    }
    let open = l.iter().rposition(|&b| b == b'{')?;
    let mut inner = &l[open + 1..l.len() - 1];
    if inner.last() == Some(&b'+') || inner.last() == Some(&b'-') {
        inner = &inner[..inner.len() - 1];
    }
    if inner.is_empty() || !inner.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Must not be inside a quoted string: count unescaped quotes before it.
    let mut in_q = false;
    let mut i = 0;
    while i < open {
        match l[i] {
            b'\\' if in_q => i += 1,
            b'"' => in_q = !in_q,
            _ => {}
        }
        i += 1;
    }
    if in_q {
        return None;
    }
    std::str::from_utf8(inner).ok()?.parse().ok()
}

/// Parse an IMAP sequence-set of UIDs ("1:3,7,9:10"), expanding ranges.
/// `*` is not meaningful here and is skipped. Expansion is capped at
/// `cap` UIDs to protect against hostile ranges.
pub fn parse_uid_set(s: &str, cap: usize) -> Vec<u32> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((a, b)) = part.split_once(':') {
            let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>()) else {
                continue;
            };
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            let mut u = lo;
            loop {
                if out.len() >= cap {
                    return out;
                }
                out.push(u);
                if u == hi {
                    break;
                }
                u += 1;
            }
        } else if let Ok(u) = part.parse::<u32>() {
            if out.len() >= cap {
                return out;
            }
            out.push(u);
        }
    }
    out
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parse INTERNALDATE `"17-Jul-1996 02:44:25 -0700"` into unix ms.
pub fn parse_internal_date(s: &str) -> Option<i64> {
    let s = s.trim();
    let mut it = s.split_whitespace();
    let date = it.next()?;
    let time = it.next()?;
    let zone = it.next().unwrap_or("+0000");
    let mut dp = date.split('-');
    let day: u32 = dp.next()?.trim().parse().ok()?;
    let mon = dp.next()?.to_ascii_lowercase();
    let month = MONTHS.iter().position(|m| *m == mon)? as u32 + 1;
    let year: i64 = dp.next()?.parse().ok()?;
    let mut tp = time.split(':');
    let hh: i64 = tp.next()?.parse().ok()?;
    let mm: i64 = tp.next()?.parse().ok()?;
    let ss: i64 = tp.next().unwrap_or("0").parse().ok()?;
    let (sign, zd) = match zone.as_bytes().first()? {
        b'-' => (-1, &zone[1..]),
        b'+' => (1, &zone[1..]),
        _ => (1, zone),
    };
    let zn: i64 = zd.parse().unwrap_or(0);
    let off = sign * ((zn / 100) * 3600 + (zn % 100) * 60);
    let days = days_from_civil(year, month, day);
    Some(((days * 86400 + hh * 3600 + mm * 60 + ss) - off) * 1000)
}

/// Format a unix-ms timestamp as an IMAP search date ("1-Jan-2026").
pub fn imap_date(unix_ms: i64) -> String {
    let days = unix_ms.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let mon = MONTHS[(m - 1) as usize];
    let mut c = mon.chars();
    let first = c.next().unwrap_or('j').to_ascii_uppercase();
    format!("{d}-{first}{}-{y}", c.as_str())
}

pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ---------------------------------------------------------------------------
// BODYSTRUCTURE
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BodyPart {
    /// IMAP section number ("1", "1.2"...). Multipart containers carry the
    /// number they would be addressed with ("" for the root multipart).
    pub section: String,
    /// Lower-cased media type / subtype.
    pub mtype: String,
    pub subtype: String,
    /// Lower-cased parameter names.
    pub params: Vec<(String, String)>,
    pub id: Option<String>,
    pub encoding: Option<String>,
    pub size: u32,
    /// Lower-cased disposition type and its parameters.
    pub disposition: Option<String>,
    pub disposition_params: Vec<(String, String)>,
    pub children: Vec<BodyPart>,
    /// For message/rfc822: the encapsulated message's body.
    pub message: Option<Box<BodyPart>>,
}

impl BodyPart {
    pub fn is_multipart(&self) -> bool {
        self.mtype == "multipart"
    }
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    pub fn disposition_param(&self, name: &str) -> Option<&str> {
        self.disposition_params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    /// File name from Content-Disposition filename / Content-Type name
    /// (RFC 2231 `filename*` variants included, value not decoded).
    pub fn filename(&self) -> Option<&str> {
        self.disposition_param("filename")
            .or_else(|| self.disposition_param("filename*"))
            .or_else(|| self.disposition_param("filename*0"))
            .or_else(|| self.disposition_param("filename*0*"))
            .or_else(|| self.param("name"))
            .or_else(|| self.param("name*"))
            .or_else(|| self.param("name*0"))
            .or_else(|| self.param("name*0*"))
            .filter(|s| !s.trim().is_empty())
    }
    fn is_signature(&self) -> bool {
        self.mtype == "application"
            && matches!(
                self.subtype.as_str(),
                "pgp-signature" | "pkcs7-signature" | "x-pkcs7-signature" | "pgp-keys"
            )
    }
    fn is_message(&self) -> bool {
        self.mtype == "message" && matches!(self.subtype.as_str(), "rfc822" | "global")
    }

    /// Whether this leaf should be shown to the user as an attachment.
    pub fn is_attachment(&self) -> bool {
        if self.is_multipart() || self.is_signature() {
            return false;
        }
        if self.disposition.as_deref() == Some("attachment") {
            return true;
        }
        if self.is_message() {
            return true;
        }
        let inline = self.disposition.as_deref() == Some("inline");
        if self.filename().is_some() {
            // Inline images referenced from HTML (multipart/related, cid:)
            // are not attachments.
            if inline && self.id.is_some() {
                return false;
            }
            if self.mtype == "text" && inline {
                return false;
            }
            return !(self.mtype == "image" && self.id.is_some() && self.disposition.is_none());
        }
        // Unnamed binary payloads (e.g. application/pdf without name).
        self.mtype == "application" && self.disposition.as_deref() != Some("inline")
    }

    fn walk<'a>(&'a self, out: &mut Vec<&'a BodyPart>) {
        if self.is_multipart() {
            for c in &self.children {
                c.walk(out);
            }
        } else {
            out.push(self);
        }
    }

    /// All leaves in document order (not descending into message/rfc822).
    pub fn leaves(&self) -> Vec<&BodyPart> {
        let mut v = Vec::new();
        self.walk(&mut v);
        v
    }

    pub fn has_attachments(&self) -> bool {
        self.leaves().iter().any(|p| p.is_attachment())
    }

    /// Best part for the snippet: first non-attachment text/plain, else
    /// first non-attachment text/html.
    pub fn best_text(&self) -> Option<&BodyPart> {
        let leaves = self.leaves();
        let ok = |p: &&&BodyPart| p.mtype == "text" && !p.is_attachment();
        leaves
            .iter()
            .filter(ok)
            .find(|p| p.subtype == "plain")
            .or_else(|| leaves.iter().filter(ok).find(|p| p.subtype == "html"))
            .copied()
    }
}

fn lc(v: &Value) -> String {
    v.to_string_lossy().unwrap_or_default().to_ascii_lowercase()
}

fn params_of(v: Option<&Value>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(Value::List(l)) = v {
        let mut it = l.iter();
        while let (Some(k), Some(val)) = (it.next(), it.next()) {
            out.push((lc(k), val.to_string_lossy().unwrap_or_default()));
        }
    }
    out
}

fn disposition_of(v: Option<&Value>) -> (Option<String>, Vec<(String, String)>) {
    match v {
        Some(Value::List(l)) if !l.is_empty() => {
            let d = lc(&l[0]);
            (if d.is_empty() { None } else { Some(d) }, params_of(l.get(1)))
        }
        // Some servers (old Exchange) send a bare string.
        Some(v @ (Value::Str(_) | Value::Atom(_))) => (Some(lc(v)), Vec::new()),
        _ => (None, Vec::new()),
    }
}

fn child_section(prefix: &str, i: usize) -> String {
    if prefix.is_empty() {
        (i + 1).to_string()
    } else {
        format!("{prefix}.{}", i + 1)
    }
}

/// Parse a BODYSTRUCTURE value. `section` is the section number of this
/// part ("" for the message root).
pub fn parse_bodystructure(v: &Value) -> Result<BodyPart> {
    parse_body(v, "", true)
}

fn parse_body(v: &Value, section: &str, is_root: bool) -> Result<BodyPart> {
    let l = v
        .as_list()
        .ok_or_else(|| MailError::Protocol("BODYSTRUCTURE is not a list".into()))?;
    if l.is_empty() {
        return Err(MailError::Protocol("empty BODYSTRUCTURE".into()));
    }
    if matches!(l[0], Value::List(_)) {
        // multipart: body+ subtype [params [disposition [language [location]]]]
        let mut children = Vec::new();
        let mut i = 0;
        while i < l.len() {
            if let Value::List(_) = &l[i] {
                let sec = child_section(section, children.len());
                children.push(parse_body(&l[i], &sec, false)?);
                i += 1;
            } else {
                break;
            }
        }
        let subtype = l.get(i).map(lc).unwrap_or_else(|| "mixed".into());
        let params = params_of(l.get(i + 1));
        let (disposition, disposition_params) = disposition_of(l.get(i + 2));
        return Ok(BodyPart {
            section: section.to_string(),
            mtype: "multipart".into(),
            subtype,
            params,
            disposition,
            disposition_params,
            children,
            ..Default::default()
        });
    }
    // Single part. A non-multipart message body is section "1".
    let section = if is_root { "1".to_string() } else { section.to_string() };
    let mut mtype = l.first().map(lc).unwrap_or_default();
    let mut subtype = l.get(1).map(lc).unwrap_or_default();
    if mtype.is_empty() {
        mtype = "application".into();
    }
    if subtype.is_empty() {
        subtype = if mtype == "text" { "plain".into() } else { "octet-stream".into() };
    }
    let params = params_of(l.get(2));
    let id = l.get(3).and_then(|v| v.to_string_lossy());
    let encoding = l.get(5).and_then(|v| v.to_string_lossy()).map(|s| s.to_ascii_lowercase());
    let size = l.get(6).and_then(|v| v.as_u32()).unwrap_or(0);
    let mut idx = 7;
    let mut message = None;
    if mtype == "text" {
        idx += 1; // body-fld-lines
    } else if mtype == "message" && matches!(subtype.as_str(), "rfc822" | "global") {
        // envelope body lines
        if let Some(inner) = l.get(8) {
            if matches!(inner, Value::List(_)) {
                let inner_part = parse_body(inner, &section, false)?;
                // The encapsulated message's own body: if single part it is
                // "<section>.1", if multipart its children are "<section>.N".
                let inner_part = if inner_part.is_multipart() {
                    inner_part
                } else {
                    BodyPart { section: format!("{section}.1"), ..inner_part }
                };
                message = Some(Box::new(inner_part));
            }
        }
        idx = 10;
    }
    // Extension data: md5 disposition language location
    let (disposition, disposition_params) = disposition_of(l.get(idx + 1));
    Ok(BodyPart {
        section,
        mtype,
        subtype,
        params,
        id,
        encoding,
        size,
        disposition,
        disposition_params,
        children: Vec::new(),
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(buf: &[u8]) -> Response {
        parse_response(buf).unwrap()
    }

    #[test]
    fn tagged_and_conditions() {
        let r = data(b"a1 OK [READ-WRITE] SELECT completed\r\n");
        match r {
            Response::Tagged { tag, status, text } => {
                assert_eq!(tag, "a1");
                assert_eq!(status, Status::Ok);
                assert_eq!(text.code.as_deref(), Some("READ-WRITE"));
                assert_eq!(text.text, "SELECT completed");
            }
            _ => panic!(),
        }
        let r = data(b"* OK [UIDVALIDITY 3857529045] UIDs valid\r\n");
        match r {
            Response::Condition { status: Status::Ok, text } => {
                assert_eq!(text.code.as_deref(), Some("UIDVALIDITY"));
                assert_eq!(text.code_args, "3857529045");
            }
            _ => panic!(),
        }
        let r = data(b"* OK [PERMANENTFLAGS (\\Deleted \\Seen \\*)] Limited\r\n");
        match r {
            Response::Condition { text, .. } => {
                assert_eq!(text.code.as_deref(), Some("PERMANENTFLAGS"));
                assert_eq!(text.code_args, "(\\Deleted \\Seen \\*)");
                assert_eq!(text.text, "Limited");
            }
            _ => panic!(),
        }
        // Unbalanced text after code must not break parsing.
        let r = data(b"* NO [ALERT] Don't (do \"this\r\n");
        assert!(matches!(r, Response::Condition { status: Status::No, .. }));
        let r = data(b"+ \r\n");
        assert_eq!(r, Response::Continue(String::new()));
        let r = data(b"+\r\n");
        assert_eq!(r, Response::Continue(String::new()));
        let r = data(b"* 23 EXISTS\r\n");
        assert_eq!(r, Response::Numbered { num: 23, kind: "EXISTS".into() });
    }

    #[test]
    fn fetch_with_literals_and_sections() {
        let buf = b"* 12 FETCH (UID 4827 FLAGS (\\Seen $Forwarded) MODSEQ (624140003) X-GM-THRID 1278455344230334865 BODY[HEADER.FIELDS (FROM SUBJECT)] {26}\r\nFrom: a@b\r\nSubject: hi\r\n\r\n BODY[1]<0> \"x\\\"y\")\r\n";
        match data(buf) {
            Response::Fetch { seq, items } => {
                assert_eq!(seq, 12);
                assert_eq!(items[0], Value::Atom("UID".into()));
                assert_eq!(items[1].as_u32(), Some(4827));
                assert_eq!(items[7].as_u64(), Some(1278455344230334865));
                assert_eq!(items[8], Value::Atom("BODY[HEADER.FIELDS (FROM SUBJECT)]".into()));
                assert_eq!(items[9].as_bytes().unwrap(), b"From: a@b\r\nSubject: hi\r\n\r\n");
                assert_eq!(items[10], Value::Atom("BODY[1]<0>".into()));
                assert_eq!(items[11].as_bytes().unwrap(), b"x\"y");
            }
            _ => panic!(),
        }
    }

    #[test]
    fn list_and_status() {
        match data(b"* LIST (\\HasNoChildren \\All) \"/\" \"[Gmail]/All Mail\"\r\n") {
            Response::Data { keyword, values } => {
                assert_eq!(keyword, "LIST");
                assert_eq!(values[1].as_str(), Some("/"));
                assert_eq!(values[2].as_str(), Some("[Gmail]/All Mail"));
            }
            _ => panic!(),
        }
        match data(b"* LIST (\\Noselect) NIL {8}\r\nfoo\"bar)\r\n") {
            Response::Data { values, .. } => {
                assert!(values[1].is_nil());
                assert_eq!(values[2].as_str(), Some("foo\"bar)"));
            }
            _ => panic!(),
        }
        match data(b"* LIST () \".\" [Gmail]/Sent\r\n") {
            Response::Data { values, .. } => assert_eq!(values[2].as_str(), Some("[Gmail]/Sent")),
            _ => panic!(),
        }
        match data(b"* STATUS \"INBOX\" (MESSAGES 231 UIDNEXT 44292 HIGHESTMODSEQ 7011231777)\r\n") {
            Response::Data { keyword, values } => {
                assert_eq!(keyword, "STATUS");
                assert_eq!(values[1].as_list().unwrap()[5].as_u64(), Some(7011231777));
            }
            _ => panic!(),
        }
    }

    #[test]
    fn trailing_literal_detection() {
        assert_eq!(trailing_literal(b"* 1 FETCH (BODY[] {123}\r\n"), Some(123));
        assert_eq!(trailing_literal(b"a LOGIN {5+}\r\n"), Some(5));
        assert_eq!(trailing_literal(b"* 1 FETCH (BINARY[1] ~{7}\r\n"), Some(7));
        assert_eq!(trailing_literal(b"* OK \"{12}\r\n"), None);
        assert_eq!(trailing_literal(b"* OK done\r\n"), None);
        assert_eq!(trailing_literal(b"* OK {abc}\r\n"), None);
    }

    #[test]
    fn uid_sets() {
        assert_eq!(parse_uid_set("41,43:45,118", 100), vec![41, 43, 44, 45, 118]);
        assert_eq!(parse_uid_set("5:3", 100), vec![3, 4, 5]);
        assert_eq!(parse_uid_set("1:4294967295", 10).len(), 10);
    }

    #[test]
    fn dates() {
        assert_eq!(
            parse_internal_date("17-Jul-1996 02:44:25 -0700"),
            Some(837596665000)
        );
        assert_eq!(parse_internal_date(" 1-Jan-2026 00:00:00 +0000"), Some(1767225600000));
        assert_eq!(imap_date(1767225600000), "1-Jan-2026");
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    }

    fn bs(s: &str) -> BodyPart {
        let line = format!("* 1 FETCH (BODYSTRUCTURE {s})\r\n");
        match parse_response(line.as_bytes()).unwrap() {
            Response::Fetch { items, .. } => parse_bodystructure(&items[1]).unwrap(),
            _ => panic!(),
        }
    }

    #[test]
    fn bodystructure_simple() {
        let b = bs(r#"("TEXT" "PLAIN" ("CHARSET" "iso-8859-1") NIL NIL "QUOTED-PRINTABLE" 1315 42 NIL NIL NIL NIL)"#);
        assert_eq!(b.section, "1");
        assert_eq!(b.param("charset"), Some("iso-8859-1"));
        assert_eq!(b.encoding.as_deref(), Some("quoted-printable"));
        assert!(!b.has_attachments());
        assert_eq!(b.best_text().unwrap().section, "1");
    }

    #[test]
    fn bodystructure_gmail_nested() {
        // mixed( alternative(plain, related(html, inline image)), pdf attachment )
        let b = bs(concat!(
            r#"((("text" "plain" ("charset" "UTF-8") NIL NIL "7bit" 120 4 NIL NIL NIL)"#,
            r#"(("text" "html" ("charset" "UTF-8") NIL NIL "quoted-printable" 900 20 NIL NIL NIL)"#,
            r#"("image" "png" ("name" "logo.png") "<ii_123>" NIL "base64" 5000 NIL ("inline" ("filename" "logo.png")) NIL)"#,
            r#" "related" ("boundary" "r1") NIL NIL)"#,
            r#" "alternative" ("boundary" "a1") NIL NIL)"#,
            r#"("application" "pdf" ("name" "Invoice 42.pdf") "<f_1>" NIL "base64" 81234 NIL ("attachment" ("filename" "Invoice 42.pdf")) NIL)"#,
            r#" "mixed" ("boundary" "m1") NIL NIL)"#
        ));
        assert!(b.is_multipart());
        let leaves = b.leaves();
        let secs: Vec<_> = leaves.iter().map(|p| p.section.as_str()).collect();
        assert_eq!(secs, vec!["1.1", "1.2.1", "1.2.2", "2"]);
        assert!(b.has_attachments());
        assert!(!leaves[2].is_attachment(), "inline cid image is not an attachment");
        assert!(leaves[3].is_attachment());
        assert_eq!(leaves[3].filename(), Some("Invoice 42.pdf"));
        let t = b.best_text().unwrap();
        assert_eq!(t.section, "1.1");
        assert_eq!(t.param("charset"), Some("UTF-8"));
    }

    #[test]
    fn bodystructure_html_only_and_message_rfc822() {
        let b = bs(concat!(
            r#"(("text" "html" ("charset" "windows-1252") NIL NIL "base64" 2000 26 NIL NIL NIL)"#,
            r#"("message" "rfc822" NIL NIL NIL "7bit" 3000 (NIL "Fwd" NIL NIL NIL NIL NIL NIL NIL NIL)"#,
            r#"(("text" "plain" NIL NIL NIL "7bit" 10 1 NIL NIL NIL)("text" "html" NIL NIL NIL "7bit" 20 1 NIL NIL NIL) "alternative" NIL NIL NIL)"#,
            r#" 60 NIL NIL NIL NIL)"#,
            r#" "mixed" NIL NIL NIL)"#
        ));
        let t = b.best_text().unwrap();
        assert_eq!(t.section, "1");
        assert_eq!(t.subtype, "html");
        let leaves = b.leaves();
        assert_eq!(leaves[1].section, "2");
        assert!(leaves[1].is_attachment());
        let inner = leaves[1].message.as_ref().unwrap();
        assert_eq!(inner.children[0].section, "2.1");
        assert_eq!(inner.children[1].section, "2.2");
    }

    #[test]
    fn bodystructure_signed_and_odd() {
        // multipart/signed with pgp signature: no attachment
        let b = bs(concat!(
            r#"(("text" "plain" ("charset" "us-ascii") NIL NIL "7bit" 100 3 NIL NIL NIL NIL)"#,
            r#"("application" "pgp-signature" ("name" "signature.asc") NIL "OpenPGP digital signature" "7bit" 833 NIL ("attachment" ("filename" "signature.asc")) NIL NIL)"#,
            r#" "signed" ("micalg" "pgp-sha256" "protocol" "application/pgp-signature" "boundary" "x") NIL NIL NIL)"#
        ));
        assert!(!b.has_attachments());
        // Exchange-style bare disposition string, NIL subtype
        let b = bs(r#"("application" NIL NIL NIL NIL "base64" 10 NIL "attachment" NIL)"#);
        assert!(b.has_attachments());
        assert_eq!(b.subtype, "octet-stream");
    }
}
