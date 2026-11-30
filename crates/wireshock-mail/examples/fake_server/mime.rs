//! Minimal MIME structure parser for the fake server: enough to produce
//! RFC 3501 BODYSTRUCTURE / ENVELOPE and to resolve `BODY[section]`s with
//! exact byte offsets into the raw message.

use crate::proto::{nstr, qstr};

#[derive(Debug, Clone)]
pub struct Part {
    /// Offset of the first header byte.
    pub start: usize,
    /// Offset of the first body byte (after the blank line).
    pub body_start: usize,
    /// Offset one past the last body byte.
    pub end: usize,
    pub headers: Vec<(String, String)>,
    pub ctype: String,
    pub subtype: String,
    pub params: Vec<(String, String)>,
    pub id: Option<String>,
    pub description: Option<String>,
    pub encoding: String,
    pub md5: Option<String>,
    pub disposition: Option<(String, Vec<(String, String)>)>,
    pub language: Option<String>,
    pub location: Option<String>,
    pub children: Vec<Part>,
    /// Embedded message for message/rfc822 parts.
    pub message: Option<Box<Part>>,
}

impl Part {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn is_multipart(&self) -> bool {
        self.ctype == "multipart" && !self.children.is_empty()
    }
}

pub fn parse(raw: &[u8]) -> Part {
    parse_part(raw, 0, raw.len(), ("text", "plain"), 0)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Returns the offset where the body starts.
fn header_end(raw: &[u8], start: usize, end: usize) -> usize {
    let region = &raw[start..end];
    if region.starts_with(b"\r\n") {
        return start + 2;
    }
    if region.starts_with(b"\n") {
        return start + 1;
    }
    let crlf = find(region, b"\r\n\r\n").map(|p| p + 4);
    let lf = find(region, b"\n\n").map(|p| p + 2);
    match (crlf, lf) {
        (Some(a), Some(b)) => start + a.min(b),
        (Some(a), None) => start + a,
        (None, Some(b)) => start + b,
        (None, None) => end,
    }
}

/// Unfolded headers of a header block.
pub fn parse_headers(block: &[u8]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in block.split(|&c| c == b'\n') {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(last) = out.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
            continue;
        }
        if let Some((n, v)) = line.split_once(':') {
            out.push((n.trim().to_string(), v.trim().to_string()));
        }
    }
    out
}

/// Split `type/subtype; a=b; c="d"` into (value, params).
pub fn parse_params(v: &str) -> (String, Vec<(String, String)>) {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut esc = false;
    for c in v.chars() {
        if esc {
            cur.push(c);
            esc = false;
            continue;
        }
        match c {
            '\\' if in_q => esc = true,
            '"' => in_q = !in_q,
            ';' if !in_q => items.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    items.push(cur);
    let mut it = items.into_iter();
    let value = it.next().unwrap_or_default().trim().to_string();
    let params = it
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .filter(|(k, _)| !k.is_empty())
        .collect();
    (value, params)
}

fn parse_part(raw: &[u8], start: usize, end: usize, default: (&str, &str), depth: usize) -> Part {
    let body_start = header_end(raw, start, end);
    let headers = parse_headers(&raw[start..body_start]);
    let get = |n: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.clone())
    };
    let (mut ctype, mut subtype, mut params) = (default.0.to_string(), default.1.to_string(), Vec::new());
    if let Some(ct) = get("content-type") {
        let (v, p) = parse_params(&ct);
        if let Some((t, s)) = v.split_once('/') {
            ctype = t.trim().to_ascii_lowercase();
            subtype = s.trim().to_ascii_lowercase();
            params = p;
        }
    }
    if ctype == "text" && !params.iter().any(|(k, _)| k == "charset") {
        params.push(("charset".into(), "us-ascii".into()));
    }
    let disposition = get("content-disposition").map(|d| {
        let (v, p) = parse_params(&d);
        (v.to_ascii_lowercase(), p)
    });
    let mut part = Part {
        start,
        body_start,
        end,
        ctype,
        subtype,
        params,
        id: get("content-id"),
        description: get("content-description"),
        encoding: get("content-transfer-encoding")
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_else(|| "7bit".into()),
        md5: get("content-md5"),
        disposition,
        language: get("content-language"),
        location: get("content-location"),
        headers,
        children: Vec::new(),
        message: None,
    };
    if depth > 16 {
        return part;
    }
    if part.ctype == "multipart" {
        let boundary = part
            .params
            .iter()
            .find(|(k, _)| k == "boundary")
            .map(|(_, v)| v.clone());
        if let Some(b) = boundary {
            let child_default = if part.subtype == "digest" {
                ("message", "rfc822")
            } else {
                ("text", "plain")
            };
            for (s, e) in split_multipart(raw, body_start, end, &b) {
                part.children.push(parse_part(raw, s, e, child_default, depth + 1));
            }
        }
    } else if part.ctype == "message" && part.subtype == "rfc822" {
        part.message = Some(Box::new(parse_part(raw, body_start, end, ("text", "plain"), depth + 1)));
    }
    part
}

/// Byte ranges of the body parts of a multipart body.
fn split_multipart(raw: &[u8], start: usize, end: usize, boundary: &str) -> Vec<(usize, usize)> {
    let delim = format!("--{boundary}");
    let delim = delim.as_bytes();
    let mut out = Vec::new();
    let mut cur: Option<usize> = None;
    let mut pos = start;
    // The CRLF preceding a delimiter line belongs to the delimiter.
    let before = |line_start: usize, part_start: usize| -> usize {
        let mut e = line_start;
        if e > part_start && raw[e - 1] == b'\n' {
            e -= 1;
            if e > part_start && raw[e - 1] == b'\r' {
                e -= 1;
            }
        }
        e.max(part_start)
    };
    while pos < end {
        let line_end = raw[pos..end].iter().position(|&c| c == b'\n').map_or(end, |p| pos + p);
        let next = (line_end + 1).min(end);
        let line = &raw[pos..line_end];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.starts_with(delim) {
            let rest = &line[delim.len()..];
            if rest.starts_with(b"--") {
                if let Some(s) = cur.take() {
                    out.push((s, before(pos, s)));
                }
                return out;
            }
            if rest.iter().all(|c| c.is_ascii_whitespace()) {
                if let Some(s) = cur {
                    out.push((s, before(pos, s)));
                }
                cur = Some(next);
            }
        }
        if line_end >= end {
            break;
        }
        pos = next;
    }
    if let Some(s) = cur {
        out.push((s, end));
    }
    out
}

fn line_count(body: &[u8]) -> usize {
    let n = body.iter().filter(|&&c| c == b'\n').count();
    if !body.is_empty() && body.last() != Some(&b'\n') {
        n + 1
    } else {
        n
    }
}

fn params_list(p: &[(String, String)]) -> String {
    if p.is_empty() {
        return "NIL".into();
    }
    let items: Vec<String> = p.iter().map(|(k, v)| format!("{} {}", qstr(k), qstr(v))).collect();
    format!("({})", items.join(" "))
}

fn disposition(p: &Part) -> String {
    match &p.disposition {
        Some((v, params)) if !v.is_empty() => format!("({} {})", qstr(v), params_list(params)),
        _ => "NIL".into(),
    }
}

/// BODYSTRUCTURE (`ext = true`) or BODY (`ext = false`).
pub fn bodystructure(raw: &[u8], p: &Part, ext: bool) -> String {
    if p.is_multipart() {
        let mut s = String::from("(");
        for c in &p.children {
            s.push_str(&bodystructure(raw, c, ext));
        }
        s.push(' ');
        s.push_str(&qstr(&p.subtype));
        if ext {
            s.push_str(&format!(
                " {} {} {} {}",
                params_list(&p.params),
                disposition(p),
                nstr(p.language.as_deref()),
                nstr(p.location.as_deref())
            ));
        }
        s.push(')');
        return s;
    }
    // A multipart without parts is rendered as an empty text/plain part.
    let (ctype, subtype) = if p.ctype == "multipart" {
        ("text".to_string(), "plain".to_string())
    } else {
        (p.ctype.clone(), p.subtype.clone())
    };
    let body = &raw[p.body_start..p.end];
    let mut s = format!(
        "({} {} {} {} {} {} {}",
        qstr(&ctype),
        qstr(&subtype),
        params_list(&p.params),
        nstr(p.id.as_deref()),
        nstr(p.description.as_deref()),
        qstr(&p.encoding.to_ascii_uppercase()),
        body.len()
    );
    if let Some(m) = &p.message {
        s.push_str(&format!(" {} {} {}", envelope(m), bodystructure(raw, m, ext), line_count(body)));
    } else if ctype == "text" {
        s.push_str(&format!(" {}", line_count(body)));
    }
    if ext {
        s.push_str(&format!(
            " {} {} {} {}",
            nstr(p.md5.as_deref()),
            disposition(p),
            nstr(p.language.as_deref()),
            nstr(p.location.as_deref())
        ));
    }
    s.push(')');
    s
}

/// Parsed address: (display name, mailbox, host).
pub fn parse_addresses(v: &str) -> Vec<(Option<String>, String, String)> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let (mut in_q, mut in_angle, mut paren) = (false, false, 0usize);
    for c in v.chars() {
        match c {
            '"' if paren == 0 => in_q = !in_q,
            '<' if !in_q && paren == 0 => in_angle = true,
            '>' if !in_q && paren == 0 => in_angle = false,
            '(' if !in_q => paren += 1,
            ')' if !in_q => paren = paren.saturating_sub(1),
            ',' if !in_q && !in_angle && paren == 0 => {
                items.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    items.push(cur);
    let mut out = Vec::new();
    for item in items {
        let item = item.trim();
        // Strip group syntax "name: a, b;" (best effort).
        let item = match item.split_once(':') {
            Some((_, rest)) if !item.contains('<') || item.find(':') < item.find('<') => rest,
            _ => item,
        };
        let item = item.trim().trim_end_matches(';').trim();
        if item.is_empty() {
            continue;
        }
        let (name, addr) = if let (Some(l), Some(r)) = (item.find('<'), item.rfind('>')) {
            let name = item[..l].trim().trim_matches('"').trim().to_string();
            (if name.is_empty() { None } else { Some(name) }, item[l + 1..r].trim().to_string())
        } else {
            // Strip a trailing "(comment)".
            let a = item.split('(').next().unwrap_or(item).trim();
            (None, a.to_string())
        };
        let (mailbox, host) = match addr.rsplit_once('@') {
            Some((m, h)) => (m.to_string(), h.to_string()),
            None => (addr.clone(), String::new()),
        };
        if !mailbox.is_empty() {
            out.push((name, mailbox, host));
        }
    }
    out
}

fn addr_list(v: Option<&str>) -> String {
    let Some(v) = v else { return "NIL".into() };
    let list = parse_addresses(v);
    if list.is_empty() {
        return "NIL".into();
    }
    let items: Vec<String> = list
        .iter()
        .map(|(n, m, h)| format!("({} NIL {} {})", nstr(n.as_deref()), qstr(m), qstr(h)))
        .collect();
    format!("({})", items.join(""))
}

/// ENVELOPE of a message part (root or embedded message/rfc822).
pub fn envelope(m: &Part) -> String {
    let from = m.header("from");
    let sender = m.header("sender").or(from);
    let reply_to = m.header("reply-to").or(from);
    format!(
        "({} {} {} {} {} {} {} {} {} {})",
        nstr(m.header("date")),
        nstr(m.header("subject")),
        addr_list(from),
        addr_list(sender),
        addr_list(reply_to),
        addr_list(m.header("to")),
        addr_list(m.header("cc")),
        addr_list(m.header("bcc")),
        nstr(m.header("in-reply-to")),
        nstr(m.header("message-id")),
    )
}

/// Resolve a section path ("1.2") starting from the root message.
fn resolve<'a>(root: &'a Part, nums: &[usize]) -> Option<&'a Part> {
    // Step into a "message-like" node (root or embedded message).
    fn descend(msg: &Part, n: usize) -> Option<&Part> {
        if msg.is_multipart() {
            msg.children.get(n.checked_sub(1)?)
        } else if n == 1 {
            Some(msg)
        } else {
            None
        }
    }
    let mut cur = descend(root, *nums.first()?)?;
    for &n in &nums[1..] {
        cur = if let Some(m) = &cur.message {
            descend(m, n)?
        } else if cur.is_multipart() {
            cur.children.get(n.checked_sub(1)?)?
        } else if n == 1 {
            cur
        } else {
            return None;
        };
    }
    Some(cur)
}

/// Bytes of `BODY[section]` (section text without brackets), or None.
pub fn section_bytes(raw: &[u8], root: &Part, section: &str) -> Option<Vec<u8>> {
    let mut nums = Vec::new();
    let mut rest = section.trim();
    loop {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            break;
        }
        let after = &rest[digits.len()..];
        if after.is_empty() || after.starts_with('.') {
            nums.push(digits.parse::<usize>().ok()?);
            rest = after.strip_prefix('.').unwrap_or(after);
        } else {
            break;
        }
    }
    let spec = rest.to_ascii_uppercase();
    let part = if nums.is_empty() { root } else { resolve(root, &nums)? };
    // The message whose HEADER/TEXT is addressed.
    let msg = || -> Option<&Part> {
        if nums.is_empty() {
            Some(root)
        } else {
            part.message.as_deref()
        }
    };
    if spec.is_empty() {
        return Some(if nums.is_empty() {
            raw[root.start..root.end].to_vec()
        } else {
            raw[part.body_start..part.end].to_vec()
        });
    }
    if spec == "MIME" {
        if nums.is_empty() {
            return None;
        }
        return Some(raw[part.start..part.body_start].to_vec());
    }
    if spec == "HEADER" {
        let m = msg()?;
        return Some(raw[m.start..m.body_start].to_vec());
    }
    if spec == "TEXT" {
        let m = msg()?;
        return Some(raw[m.body_start..m.end].to_vec());
    }
    if let Some(list) = spec.strip_prefix("HEADER.FIELDS") {
        let (not, list) = match list.strip_prefix(".NOT") {
            Some(l) => (true, l),
            None => (false, list),
        };
        let names: Vec<String> = list
            .trim()
            .trim_start_matches('(')
            .trim_end_matches(')')
            .split_whitespace()
            .map(|s| s.trim_matches('"').to_ascii_lowercase())
            .collect();
        let m = msg()?;
        return Some(filter_fields(&raw[m.start..m.body_start], &names, not));
    }
    None
}

fn filter_fields(block: &[u8], names: &[String], not: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut keep = false;
    for line in block.split_inclusive(|&c| c == b'\n') {
        let trimmed = line.strip_suffix(b"\n").unwrap_or(line);
        let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
        if trimmed.is_empty() {
            continue;
        }
        if line[0] == b' ' || line[0] == b'\t' {
            if keep {
                out.extend_from_slice(line);
            }
            continue;
        }
        let name = String::from_utf8_lossy(trimmed.split(|&c| c == b':').next().unwrap_or_default())
            .trim()
            .to_ascii_lowercase();
        keep = names.contains(&name) != not;
        if keep {
            out.extend_from_slice(line);
        }
    }
    out.extend_from_slice(b"\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested() {
        let raw = b"Content-Type: multipart/mixed; boundary=a\r\n\r\npre\r\n--a\r\nContent-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\n\r\nplain\r\n--b\r\nContent-Type: text/html\r\n\r\n<b>x</b>\r\n--b--\r\n--a\r\nContent-Type: application/pdf; name=x.pdf\r\nContent-Disposition: attachment; filename=\"x.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nAAAA\r\n--a--\r\n";
        let p = parse(raw);
        assert_eq!(p.children.len(), 2);
        assert_eq!(section_bytes(raw, &p, "1.1").unwrap(), b"plain");
        assert_eq!(section_bytes(raw, &p, "1.2").unwrap(), b"<b>x</b>");
        assert_eq!(section_bytes(raw, &p, "2").unwrap(), b"AAAA");
        let bs = bodystructure(raw, &p, true);
        assert!(bs.contains("\"alternative\""), "{bs}");
        assert!(bs.contains("(\"attachment\" (\"filename\" \"x.pdf\"))"), "{bs}");
    }

    #[test]
    fn rfc822_and_single() {
        let raw = b"Subject: fwd\r\nContent-Type: multipart/mixed; boundary=z\r\n\r\n--z\r\nContent-Type: text/plain\r\n\r\nsee below\r\n--z\r\nContent-Type: message/rfc822\r\n\r\nSubject: inner\r\nFrom: A <a@b.c>\r\nContent-Type: multipart/alternative; boundary=y\r\n\r\n--y\r\n\r\ninner text\r\n--y\r\nContent-Type: text/html\r\n\r\n<p>x</p>\r\n--y--\r\n--z--\r\n";
        let p = parse(raw);
        assert_eq!(section_bytes(raw, &p, "2.1").unwrap(), b"inner text");
        assert_eq!(section_bytes(raw, &p, "2.2").unwrap(), b"<p>x</p>");
        assert!(section_bytes(raw, &p, "2.HEADER").unwrap().starts_with(b"Subject: inner"));
        let bs = bodystructure(raw, &p, true);
        assert!(bs.contains("(\"message\" \"rfc822\" NIL NIL NIL \"7BIT\""), "{bs}");
        assert!(bs.contains("\"inner\" ((\"A\" NIL \"a\" \"b.c\"))"), "{bs}");
        let single = b"Subject: s\r\n\r\nbody\r\n";
        let p = parse(single);
        assert_eq!(section_bytes(single, &p, "1").unwrap(), b"body\r\n");
        assert_eq!(section_bytes(single, &p, "TEXT").unwrap(), b"body\r\n");
    }
}
