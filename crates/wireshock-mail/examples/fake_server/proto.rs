//! IMAP command tokenizer, string quoting and small date helpers shared by
//! the fake IMAP and SMTP servers.

use std::time::{SystemTime, UNIX_EPOCH};

/// One token of an IMAP command line.
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    /// Atom (also NIL, numbers, sequence sets, `BODY.PEEK[HEADER]<0.10>`).
    Atom(String),
    /// Quoted string or literal.
    Str(Vec<u8>),
    /// Parenthesised list.
    List(Vec<Tok>),
}

impl Tok {
    /// Atom or string contents as UTF-8 (lossy).
    pub fn text(&self) -> Option<String> {
        match self {
            Tok::Atom(a) => Some(a.clone()),
            Tok::Str(s) => Some(String::from_utf8_lossy(s).into_owned()),
            Tok::List(_) => None,
        }
    }

    pub fn upper(&self) -> String {
        self.text().unwrap_or_default().to_ascii_uppercase()
    }

    pub fn is_atom(&self, s: &str) -> bool {
        matches!(self, Tok::Atom(a) if a.eq_ignore_ascii_case(s))
    }
}

/// Tokenize a full command (literals already inlined as `{n}\r\n<bytes>`).
pub fn tokenize(buf: &[u8]) -> Result<Vec<Tok>, String> {
    let mut p = Parser { b: buf, i: 0 };
    p.seq(false)
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn seq(&mut self, in_list: bool) -> Result<Vec<Tok>, String> {
        let mut out = Vec::new();
        loop {
            while self.i < self.b.len() && self.b[self.i] == b' ' {
                self.i += 1;
            }
            if self.i >= self.b.len() {
                return if in_list { Err("unterminated list".into()) } else { Ok(out) };
            }
            match self.b[self.i] {
                b')' => {
                    if in_list {
                        self.i += 1;
                        return Ok(out);
                    }
                    return Err("unexpected ')'".into());
                }
                b'(' => {
                    self.i += 1;
                    out.push(Tok::List(self.seq(true)?));
                }
                b'"' => out.push(self.quoted()?),
                b'{' => match self.literal() {
                    Some(t) => out.push(t),
                    None => out.push(self.atom()),
                },
                _ => out.push(self.atom()),
            }
        }
    }

    fn quoted(&mut self) -> Result<Tok, String> {
        self.i += 1;
        let mut s = Vec::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            match c {
                b'\\' if self.i < self.b.len() => {
                    s.push(self.b[self.i]);
                    self.i += 1;
                }
                b'"' => return Ok(Tok::Str(s)),
                _ => s.push(c),
            }
        }
        Err("unterminated quoted string".into())
    }

    fn literal(&mut self) -> Option<Tok> {
        let rest = &self.b[self.i..];
        let close = rest.iter().position(|&c| c == b'}')?;
        let inner = std::str::from_utf8(&rest[1..close]).ok()?;
        let n: usize = inner.trim_end_matches('+').parse().ok()?;
        let mut j = self.i + close + 1;
        if self.b.get(j) == Some(&b'\r') {
            j += 1;
        }
        if self.b.get(j) != Some(&b'\n') {
            return None;
        }
        j += 1;
        let data = self.b.get(j..j + n)?.to_vec();
        self.i = j + n;
        Some(Tok::Str(data))
    }

    fn atom(&mut self) -> Tok {
        let start = self.i;
        let mut depth = 0usize;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            match c {
                b'[' => depth += 1,
                b']' => depth = depth.saturating_sub(1),
                b' ' | b'(' | b')' | b'\r' | b'\n' if depth == 0 => break,
                _ => {}
            }
            self.i += 1;
        }
        if self.i == start {
            // Lone unexpected byte: consume it so we always make progress.
            self.i += 1;
        }
        Tok::Atom(String::from_utf8_lossy(&self.b[start..self.i]).into_owned())
    }
}

/// If a command line ends with a literal announcement `{n}` / `{n+}`,
/// return (n, non-synchronizing).
pub fn trailing_literal(line: &[u8]) -> Option<(usize, bool)> {
    if !line.ends_with(b"}") {
        return None;
    }
    let open = line.iter().rposition(|&c| c == b'{')?;
    let inner = std::str::from_utf8(&line[open + 1..line.len() - 1]).ok()?;
    let (digits, plus) = match inner.strip_suffix('+') {
        Some(d) => (d, true),
        None => (inner, false),
    };
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((digits.parse().ok()?, plus))
}

/// Render an IMAP string: quoted when safe, literal otherwise.
pub fn qstr(s: &str) -> String {
    let safe = s.len() < 1000 && s.bytes().all(|c| (0x20..0x7f).contains(&c));
    if safe {
        let mut o = String::with_capacity(s.len() + 2);
        o.push('"');
        for c in s.chars() {
            if c == '"' || c == '\\' {
                o.push('\\');
            }
            o.push(c);
        }
        o.push('"');
        o
    } else {
        format!("{{{}}}\r\n{}", s.len(), s)
    }
}

/// nstring: NIL or string.
pub fn nstr(s: Option<&str>) -> String {
    match s {
        Some(s) => qstr(s),
        None => "NIL".into(),
    }
}

// ---------------------------------------------------------------------------
// Dates (all UTC)
// ---------------------------------------------------------------------------

pub const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const DOW: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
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

fn split(ts: i64) -> (i64, u32, u32, i64, i64, i64, usize) {
    let days = ts.div_euclid(86400);
    let rem = ts.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    (y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60, days.rem_euclid(7) as usize)
}

/// RFC 5322 date, e.g. `Tue, 10 Nov 2026 09:15:00 +0000`.
pub fn rfc2822(ts: i64) -> String {
    let (y, m, d, hh, mm, ss, dow) = split(ts);
    format!(
        "{}, {} {} {} {:02}:{:02}:{:02} +0000",
        DOW[dow],
        d,
        MONTHS[m as usize - 1],
        y,
        hh,
        mm,
        ss
    )
}

/// IMAP date-time (without quotes), e.g. `10-Nov-2026 09:15:00 +0000`.
pub fn imap_datetime(ts: i64) -> String {
    let (y, m, d, hh, mm, ss, _) = split(ts);
    format!("{:02}-{}-{} {:02}:{:02}:{:02} +0000", d, MONTHS[m as usize - 1], y, hh, mm, ss)
}

/// Parse `1-Jan-2026` → unix seconds at 00:00 UTC.
pub fn parse_imap_date(s: &str) -> Option<i64> {
    let mut it = s.trim().split('-');
    let d: u32 = it.next()?.trim().parse().ok()?;
    let mon = it.next()?;
    let m = MONTHS.iter().position(|x| x.eq_ignore_ascii_case(mon))? as u32 + 1;
    let y: i64 = it.next()?.trim().parse().ok()?;
    Some(days_from_civil(y, m, d) * 86400)
}

/// Parse `17-Jul-1996 02:44:25 -0700` → unix seconds.
pub fn parse_imap_datetime(s: &str) -> Option<i64> {
    let mut parts = s.split_whitespace();
    let day = parse_imap_date(parts.next()?)?;
    let mut t = parts.next()?.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let se: i64 = t.next()?.parse().ok()?;
    let zone = parts.next().unwrap_or("+0000");
    let sign = if zone.starts_with('-') { -1 } else { 1 };
    let z: i64 = zone.trim_start_matches(['+', '-']).parse().unwrap_or(0);
    let offset = sign * ((z / 100) * 3600 + (z % 100) * 60);
    Some(day + h * 3600 + mi * 60 + se - offset)
}

/// Convert bare LF line endings to CRLF.
pub fn crlf(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 20);
    let mut prev = 0u8;
    for &c in raw {
        if c == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(c);
        prev = c;
    }
    out
}
