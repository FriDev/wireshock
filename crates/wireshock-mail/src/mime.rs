//! MIME parsing / building, snippets, threading and smart-inbox categories.
//!
//! INTERFACE CONTRACT: the API worker codes against these signatures.
//!
//! Notes for callers:
//! * `ParsedHeaders::list_id`, `list_unsubscribe`, `precedence` and
//!   `auto_submitted` hold the raw (unfolded, trimmed) header values, e.g.
//!   `"Rust Users <rust-users.lists.example.org>"`. Use [`list_id_token`] to
//!   get just the `rust-users.lists.example.org` part.
//! * `thread_key` returns `"gm:<decimal X-GM-THRID>"` for Gmail and
//!   `"t:<16 lowercase hex>"` (64-bit FNV-1a) otherwise. Stable across runs
//!   and platforms.
//! * `snippet` returns at most [`SNIPPET_CHARS`] characters; when the text
//!   was cut, the last character is `…` (counted in the limit).
//! * `build_message` is deterministic apart from a process-wide counter that
//!   is mixed into the Message-ID (and MIME boundaries).

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};

use mail_builder::headers::address::Address as BAddress;
use mail_builder::headers::content_type::ContentType as BContentType;
use mail_builder::headers::date::Date as BDate;
use mail_builder::headers::message_id::MessageId as BMessageId;
use mail_builder::mime::{BodyPart, MimePart};
use mail_builder::MessageBuilder;
use mail_parser::{AddressList, Charset, Headers, MessageParser, MessagePart, MessageRef, PartKind};
use wireshock_types::{Address, Attachment, CalendarInvite, Category};

/// Maximum snippet length in characters.
pub const SNIPPET_CHARS: usize = 200;

#[derive(Debug, Clone, Default)]
pub struct ParsedHeaders {
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub subject: String,
    pub from: Option<Address>,
    pub sender: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub reply_to: Vec<Address>,
    /// Date header as unix ms.
    pub date: Option<i64>,
    pub list_unsubscribe: Option<String>,
    pub list_id: Option<String>,
    pub precedence: Option<String>,
    pub auto_submitted: Option<String>,
    /// Lower-cased names of all headers present (for classifier heuristics,
    /// e.g. "x-mailchimp-id", "feedback-id", "x-campaign").
    pub header_names: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedMessage {
    pub headers: ParsedHeaders,
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    pub snippet: String,
    pub invite: Option<CalendarInvite>,
}

// ---------------------------------------------------------------------------
// Header parsing
// ---------------------------------------------------------------------------

/// Parse a raw header block (or full message) into structured headers,
/// decoding RFC 2047 encoded words.
pub fn parse_headers(raw: &[u8]) -> ParsedHeaders {
    let parser = MessageParser::new();
    match parser.parse_headers(raw) {
        Some(msg) => headers_from(&msg.root().headers()),
        None => ParsedHeaders::default(),
    }
}

fn unfold_raw(raw: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c != '\r' && c != '\n' {
            out.push(c);
        }
    }
    let t = out.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn raw_header(h: &Headers<'_>, name: &str) -> Option<String> {
    h.get(name).and_then(|hd| unfold_raw(hd.raw_value()))
}

fn conv_mailbox(name: Option<&str>, email: Option<&str>) -> Option<Address> {
    let email = email?.trim();
    if email.is_empty() {
        return None;
    }
    let name = name
        .map(|n| n.trim().trim_matches('"').trim())
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    Some(Address { name, email: email.to_string() })
}

fn conv_list(list: Option<AddressList<'_>>) -> Vec<Address> {
    match list {
        Some(l) => l.mailboxes().filter_map(|m| conv_mailbox(m.name(), m.address())).collect(),
        None => Vec::new(),
    }
}

fn conv_first(list: Option<AddressList<'_>>) -> Option<Address> {
    list.and_then(|l| l.mailboxes().find_map(|m| conv_mailbox(m.name(), m.address())))
}

fn clean_id(s: &str) -> Option<String> {
    let t = s.trim().trim_start_matches('<').trim_end_matches('>').trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn headers_from(h: &Headers<'_>) -> ParsedHeaders {
    let mut names: Vec<String> = Vec::new();
    for hd in h.iter() {
        let n = hd.raw_name().trim().to_ascii_lowercase();
        if !n.is_empty() && !names.contains(&n) {
            names.push(n);
        }
    }
    let date = h
        .date()
        .filter(|d| d.is_valid())
        .map(|d| d.to_timestamp() * 1000);
    ParsedHeaders {
        message_id: h.message_id().and_then(clean_id),
        in_reply_to: h.in_reply_to().and_then(|l| l.first().and_then(clean_id)),
        references: h
            .references()
            .map(|l| l.iter().filter_map(clean_id).collect())
            .unwrap_or_default(),
        subject: h.subject().map(|s| s.trim().to_string()).unwrap_or_default(),
        from: conv_first(h.from()),
        sender: conv_first(h.sender()),
        to: conv_list(h.to()),
        cc: conv_list(h.cc()),
        bcc: conv_list(h.bcc()),
        reply_to: conv_list(h.reply_to()),
        date,
        list_unsubscribe: raw_header(h, "list-unsubscribe"),
        list_id: raw_header(h, "list-id"),
        precedence: raw_header(h, "precedence"),
        auto_submitted: raw_header(h, "auto-submitted"),
        header_names: names,
    }
}

/// The identifier inside a List-Id value: `"Foo <foo.example.com>"` →
/// `"foo.example.com"` (lower-cased).
pub fn list_id_token(list_id: &str) -> String {
    let s = match (list_id.rfind('<'), list_id.rfind('>')) {
        (Some(a), Some(b)) if b > a => &list_id[a + 1..b],
        _ => list_id,
    };
    s.trim().to_ascii_lowercase()
}

// ---------------------------------------------------------------------------
// Part enumeration (IMAP section numbering)
// ---------------------------------------------------------------------------

struct Section<'m> {
    id: String,
    part: MessagePart<'m>,
    /// 0 = top-level message, >0 = inside an attached message/rfc822.
    depth: usize,
}

fn join_section(prefix: &str, n: usize) -> String {
    if prefix.is_empty() {
        n.to_string()
    } else {
        format!("{prefix}.{n}")
    }
}

fn walk_message<'m>(msg: MessageRef<'m>, prefix: &str, depth: usize, out: &mut Vec<Section<'m>>) {
    if depth > 16 {
        return;
    }
    let root = msg.root_part();
    if root.is_multipart() {
        walk_children(root, prefix, depth, out);
    } else {
        visit_leaf(root, join_section(prefix, 1), depth, out);
    }
}

fn walk_children<'m>(mp: MessagePart<'m>, prefix: &str, depth: usize, out: &mut Vec<Section<'m>>) {
    for (i, child) in mp.children().enumerate() {
        let sec = join_section(prefix, i + 1);
        if child.is_multipart() {
            out.push(Section { id: sec.clone(), part: child, depth });
            walk_children(child, &sec, depth, out);
        } else {
            visit_leaf(child, sec, depth, out);
        }
    }
}

fn visit_leaf<'m>(p: MessagePart<'m>, sec: String, depth: usize, out: &mut Vec<Section<'m>>) {
    out.push(Section { id: sec.clone(), part: p, depth });
    if let Some(nested) = p.nested() {
        walk_message(nested, &sec, depth + 1, out);
    }
}

fn sections<'m>(msg: MessageRef<'m>) -> Vec<Section<'m>> {
    let mut out = Vec::new();
    walk_message(msg, "", 0, &mut out);
    out
}

fn part_mime_type(p: &MessagePart<'_>) -> String {
    match p.content_type() {
        Some(ct) => {
            let t = ct.ctype().trim().to_ascii_lowercase();
            match ct.subtype() {
                Some(st) => format!("{}/{}", t, st.trim().to_ascii_lowercase()),
                None if t == "text" => "text/plain".into(),
                None => format!("{t}/octet-stream"),
            }
        }
        None => match p.kind() {
            PartKind::Message(_) => "message/rfc822".into(),
            _ => "text/plain".into(),
        },
    }
}

fn disposition_is_attachment(p: &MessagePart<'_>) -> bool {
    p.content_disposition().is_some_and(|d| d.is_attachment())
}

fn part_filename(p: &MessagePart<'_>) -> Option<String> {
    if let Some(n) = p.attachment_name() {
        let n = n.trim();
        if !n.is_empty() {
            return Some(n.to_string());
        }
    }
    if let Some(nested) = p.nested() {
        let subj = nested.headers().subject().unwrap_or("").trim().to_string();
        let base = if subj.is_empty() { "message".to_string() } else { sanitize_filename(&subj) };
        return Some(format!("{base}.eml"));
    }
    None
}

fn sanitize_filename(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c })
        .collect();
    if out.chars().count() > 100 {
        out = out.chars().take(100).collect();
    }
    out
}

fn is_body_candidate(p: &MessagePart<'_>) -> bool {
    matches!(p.kind(), PartKind::Text | PartKind::Html)
        && !disposition_is_attachment(p)
        && p.attachment_name().is_none()
}

fn part_content_id(p: &MessagePart<'_>) -> Option<String> {
    p.content_id().and_then(clean_id)
}

// ---------------------------------------------------------------------------
// Message parsing
// ---------------------------------------------------------------------------

/// Parse a full RFC 822 message. `part_id`s in `attachments` are IMAP section
/// numbers ("2", "1.2") so the worker can lazily fetch them with
/// `ImapClient::fetch_section`.
pub fn parse_message(raw: &[u8]) -> ParsedMessage {
    let parser = MessageParser::new();
    let Some(msg) = parser.parse(raw) else {
        return ParsedMessage::default();
    };
    let root = msg.root();
    let headers = headers_from(&root.headers());

    let mut text_parts: Vec<String> = Vec::new();
    for p in root.text_body() {
        if matches!(p.kind(), PartKind::Text) && !disposition_is_attachment(&p) {
            if let Some(t) = p.text() {
                text_parts.push(t.into_owned());
            }
        }
    }
    let mut html_parts: Vec<String> = Vec::new();
    for p in root.html_body() {
        if matches!(p.kind(), PartKind::Html) && !disposition_is_attachment(&p) {
            if let Some(t) = p.html_utf8() {
                html_parts.push(t.into_owned());
            }
        }
    }
    let text = if text_parts.is_empty() { None } else { Some(text_parts.join("\n")) };
    let html = if html_parts.is_empty() { None } else { Some(html_parts.join("\n")) };

    let mut attachments = Vec::new();
    let mut invite = None;
    for s in sections(root) {
        if s.depth != 0 || s.part.is_multipart() || is_body_candidate(&s.part) {
            continue;
        }
        let p = s.part;
        let content_id = part_content_id(&p);
        let explicit_attachment = disposition_is_attachment(&p);
        let inline = content_id.is_some() && !explicit_attachment && !p.is_message();
        let mime_type = part_mime_type(&p);
        let filename = part_filename(&p).unwrap_or_else(|| default_filename(&s.id, &mime_type));
        if invite.is_none()
            && (mime_type == "text/calendar"
                || mime_type == "application/ics"
                || filename.to_ascii_lowercase().ends_with(".ics"))
        {
            let text = p.text().map(|t| t.into_owned()).unwrap_or_else(|| {
                String::from_utf8_lossy(&p.decoded()).into_owned()
            });
            invite = crate::ical::parse_invite(&text, &s.id);
        }
        attachments.push(Attachment {
            part_id: s.id,
            filename,
            mime_type,
            size: p.decoded_len().min(u32::MAX as usize) as u32,
            inline,
            content_id,
        });
    }

    let snippet = match (&text, &html) {
        (Some(t), _) if !snippet(t, false).is_empty() => snippet(t, false),
        (_, Some(h)) => snippet(h, true),
        (Some(t), None) => snippet(t, false),
        _ => String::new(),
    };

    ParsedMessage { headers, text, html, attachments, snippet, invite }
}

fn default_filename(part_id: &str, mime: &str) -> String {
    let ext = match mime {
        "image/png" => ".png",
        "image/jpeg" | "image/jpg" => ".jpg",
        "image/gif" => ".gif",
        "application/pdf" => ".pdf",
        "text/calendar" => ".ics",
        "text/plain" => ".txt",
        "text/html" => ".html",
        "message/rfc822" => ".eml",
        _ => "",
    };
    format!("part-{part_id}{ext}")
}

/// Extract one attachment by `part_id` from a full raw message:
/// returns (filename, mime_type, decoded bytes).
pub fn extract_part(raw: &[u8], part_id: &str) -> Option<(String, String, Vec<u8>)> {
    let parser = MessageParser::new();
    let msg = parser.parse(raw)?;
    let want = part_id.trim();
    let s = sections(msg.root()).into_iter().find(|s| s.id == want)?;
    let mime = part_mime_type(&s.part);
    let name = part_filename(&s.part).unwrap_or_else(|| default_filename(want, &mime));
    let bytes = if s.part.is_multipart() { s.part.raw_body().to_vec() } else { s.part.decoded().into_owned() };
    Some((name, mime, bytes))
}

// ---------------------------------------------------------------------------
// Transfer / charset decoding
// ---------------------------------------------------------------------------

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Tolerant quoted-printable decoder (handles truncated input).
pub fn decode_qp(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let n = input.len();
    let mut i = 0;
    while i < n {
        let b = input[i];
        if b != b'=' {
            out.push(b);
            i += 1;
            continue;
        }
        // '=' escape or soft line break.
        let mut j = i + 1;
        while j < n && (input[j] == b' ' || input[j] == b'\t') {
            j += 1;
        }
        if j >= n {
            // Truncated at "=" (or "=   "): drop.
            break;
        }
        if input[j] == b'\r' || input[j] == b'\n' {
            if input[j] == b'\r' && j + 1 < n && input[j + 1] == b'\n' {
                j += 1;
            }
            i = j + 1;
            continue;
        }
        if j == i + 1 {
            if i + 2 >= n {
                // "=X" at end of truncated input.
                if hex_val(input[i + 1]).is_some() {
                    break;
                }
                out.push(b'=');
                i += 1;
                continue;
            }
            if let (Some(h), Some(l)) = (hex_val(input[i + 1]), hex_val(input[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(b'=');
        i += 1;
    }
    out
}

/// Tolerant base64 decoder: skips whitespace/invalid characters and padding,
/// decodes a trailing partial quantum as far as it is determined.
pub fn decode_base64(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3 + 3);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for &b in input {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// Decode transfer encoding only.
pub fn decode_transfer(bytes: &[u8], encoding: Option<&str>) -> Vec<u8> {
    let enc = encoding.map(|e| e.trim().trim_matches('"').to_ascii_lowercase()).unwrap_or_default();
    match enc.as_str() {
        "base64" | "b" => decode_base64(bytes),
        "quoted-printable" | "q" => decode_qp(bytes),
        _ => bytes.to_vec(),
    }
}

/// Length of `bytes` without an incomplete trailing UTF-8 sequence.
fn utf8_complete_len(bytes: &[u8]) -> usize {
    let n = bytes.len();
    for back in 1..=3.min(n) {
        let b = bytes[n - back];
        if b & 0xC0 == 0x80 {
            continue; // continuation byte
        }
        let need = if b & 0xE0 == 0xC0 {
            2
        } else if b & 0xF0 == 0xE0 {
            3
        } else if b & 0xF8 == 0xF0 {
            4
        } else {
            return n;
        };
        return if need > back { n - back } else { n };
    }
    n
}

/// Convert bytes in `charset` to UTF-8 (lossy). No/unknown charset: UTF-8,
/// falling back to windows-1252 when the bytes are not valid UTF-8.
pub fn decode_charset(bytes: &[u8], charset: Option<&str>) -> String {
    let label = charset.map(|c| c.trim().trim_matches('"').trim()).filter(|c| !c.is_empty());
    let cs = label.and_then(|l| Charset::from_label(l.as_bytes()));
    match cs {
        Some(cs) if cs != Charset::Utf8 => cs.decode(bytes).into_owned(),
        _ => {
            let cut = &bytes[..utf8_complete_len(bytes)];
            match std::str::from_utf8(cut) {
                Ok(s) => s.to_string(),
                Err(_) if cs.is_none() => Charset::Windows1252.decode(bytes).into_owned(),
                Err(_) => String::from_utf8_lossy(cut).into_owned(),
            }
        }
    }
}

/// Decode a body section given its transfer encoding ("base64",
/// "quoted-printable", "7bit"…) and charset to UTF-8 text.
pub fn decode_text(bytes: &[u8], encoding: Option<&str>, charset: Option<&str>) -> String {
    let decoded = decode_transfer(bytes, encoding);
    decode_charset(&decoded, charset)
}

// ---------------------------------------------------------------------------
// Snippets
// ---------------------------------------------------------------------------

const BLOCK_TAGS: &[&str] = &[
    "br", "p", "div", "tr", "li", "ul", "ol", "h1", "h2", "h3", "h4", "h5", "h6", "table", "tbody", "thead",
    "section", "article", "header", "footer", "hr", "pre", "center", "dd", "dt", "dl", "address", "form",
];
const SKIP_TAGS: &[&str] = &["style", "script", "head", "title", "noscript", "xml", "template", "svg", "blockquote"];

fn starts_with_ci(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && hay[..needle.len()].eq_ignore_ascii_case(needle)
}

fn find_ci(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| hay[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

/// Parse a tag starting at `i` (pointing at '<'). Returns (name lowercased,
/// is_closing, index after '>').
fn parse_tag(b: &[u8], i: usize) -> (String, bool, usize) {
    let mut j = i + 1;
    let closing = j < b.len() && b[j] == b'/';
    if closing {
        j += 1;
    }
    let start = j;
    while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b':' || b[j] == b'-') {
        j += 1;
    }
    let name = String::from_utf8_lossy(&b[start..j]).to_ascii_lowercase();
    // find '>' respecting quotes
    let mut quote: Option<u8> = None;
    while j < b.len() {
        let c = b[j];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'>' => return (name, closing, j + 1),
            None => {}
        }
        j += 1;
    }
    (name, closing, b.len())
}

/// Convert HTML to plain text lines for snippets (drops head/style/script,
/// comments and quoted blockquotes; block tags become newlines).
pub fn html_to_plain(html: &str) -> String {
    html_text_and_images(html).0
}

/// Return visible text and whether the HTML contains an image element.
pub fn html_text_and_images(html: &str) -> (String, bool) {
    let mut has_image = false;
    let b = html.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'<' {
            if starts_with_ci(&b[i..], b"<!--") {
                i = match find_ci(b, i + 4, b"-->") {
                    Some(e) => e + 3,
                    None => b.len(),
                };
                continue;
            }
            if i + 1 < b.len() && (b[i + 1] == b'!' || b[i + 1] == b'?') {
                // doctype / processing instruction / CDATA
                let (_, _, end) = parse_tag(b, i);
                i = end;
                continue;
            }
            if i + 1 < b.len() && !(b[i + 1].is_ascii_alphabetic() || b[i + 1] == b'/') {
                out.push(c);
                i += 1;
                continue;
            }
            let (name, closing, end) = parse_tag(b, i);
            if !closing && SKIP_TAGS.contains(&name.as_str()) && !b[i..end].ends_with(b"/>") {
                // Skip to the matching close tag (with nesting depth).
                let open = format!("<{name}");
                let close = format!("</{name}");
                let mut depth = 1;
                let mut k = end;
                loop {
                    let next_close = find_ci(b, k, close.as_bytes());
                    let next_open = find_ci(b, k, open.as_bytes()).filter(|&o| {
                        b.get(o + open.len()).is_some_and(|ch| !ch.is_ascii_alphanumeric())
                    });
                    match (next_open, next_close) {
                        (Some(o), Some(cl)) if o < cl => {
                            depth += 1;
                            k = o + open.len();
                        }
                        (_, Some(cl)) => {
                            depth -= 1;
                            let (_, _, e) = parse_tag(b, cl);
                            k = e;
                            if depth == 0 {
                                break;
                            }
                        }
                        (_, None) => {
                            k = b.len();
                            break;
                        }
                    }
                }
                i = k;
                out.push(b'\n');
                continue;
            }
            has_image |= !closing && name == "img";
            if BLOCK_TAGS.contains(&name.as_str()) {
                out.push(b'\n');
            } else if name == "td" || name == "th" || name == "img" {
                out.push(b' ');
            }
            i = end;
            continue;
        }
        if c == b'\r' || c == b'\n' || c == b'\t' {
            out.push(b' ');
        } else {
            out.push(c);
        }
        i += 1;
    }
    (decode_entities(&String::from_utf8_lossy(&out)), has_image)
}

fn named_entity(name: &str) -> Option<String> {
    let c = match name {
        "nbsp" | "ensp" | "emsp" | "thinsp" => ' ',
        "amp" | "AMP" => '&',
        "lt" | "LT" => '<',
        "gt" | "GT" => '>',
        "quot" | "QUOT" => '"',
        "apos" => '\'',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "hellip" => '…',
        "mdash" => '—',
        "ndash" => '–',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "bull" => '•',
        "middot" => '·',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "laquo" => '«',
        "raquo" => '»',
        "zwnj" | "zwj" | "shy" | "lrm" | "rlm" => '\u{200C}',
        _ => {
            if name.is_empty() || name.len() > 32 || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            let decoded = mail_parser::html_to_text(&format!("&{name};"));
            let t = decoded.trim_matches(|c: char| c == '\n' || c == '\r');
            if t.is_empty() || t == format!("&{name};") || t.contains('&') {
                return None;
            }
            return Some(t.to_string());
        }
    };
    Some(c.to_string())
}

/// Decode HTML character references (named and numeric).
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        let end = after.char_indices().take(34).find(|(_, c)| *c == ';').map(|(i, _)| i);
        let mut handled = false;
        if let Some(e) = end {
            let ent = &after[..e];
            let rep = if let Some(num) = ent.strip_prefix('#') {
                let v = if let Some(h) = num.strip_prefix(['x', 'X']) {
                    u32::from_str_radix(h, 16).ok()
                } else {
                    num.parse::<u32>().ok()
                };
                v.map(|v| char::from_u32(v).unwrap_or('\u{FFFD}').to_string())
            } else {
                named_entity(ent)
            };
            if let Some(r) = rep {
                out.push_str(&r);
                rest = &after[e + 1..];
                handled = true;
            }
        }
        if !handled {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn is_filler(c: char) -> bool {
    matches!(
        c,
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{200E}' | '\u{200F}' | '\u{034F}' | '\u{00AD}' | '\u{FEFF}' | '\u{2060}' | '\u{180E}'
    )
}

const REPLY_HEADER_SUFFIXES: &[&str] = &[
    "wrote:",
    "schrieb:",
    "a écrit :",
    "a écrit:",
    "escribió:",
    "ha scritto:",
    "schreef:",
    "napisał:",
    "skrev:",
    "kirjoitti:",
    "написал:",
    "написала:",
    "escreveu:",
    "yazdı:",
];

const SEPARATOR_LINES: &[&str] = &[
    "-----original message-----",
    "----- original message -----",
    "-----ursprüngliche nachricht-----",
    "----- ursprüngliche nachricht -----",
    "-----message d'origine-----",
    "-----mensaje original-----",
    "-----messaggio originale-----",
    "-----oorspronkelijk bericht-----",
];

fn is_reply_header_line(line: &str, next: Option<&str>) -> bool {
    let l = line.trim().to_lowercase();
    // "Am 05.01.2026 um 10:00 schrieb Max <m@x.de>:" (verb before the name)
    if l.ends_with(':') && l.len() < 300 {
        let verbs = [" schrieb ", " a écrit ", " escribió ", " ha scritto ", " schreef ", " skrev ", " wrote "];
        let starts = ["on ", "am ", "le ", "el ", "il ", "op ", "den ", "em ", "dne "];
        if starts.iter().any(|s| l.starts_with(s)) && verbs.iter().any(|v| l.contains(v)) {
            return true;
        }
    }
    if REPLY_HEADER_SUFFIXES.iter().any(|s| l.ends_with(s)) {
        // Require some context so a sentence ending in "wrote:" mid-paragraph
        // at least looks like an attribution line.
        return l.len() < 300;
    }
    // "On Mon, Jan 5, 2026 at 10:00 AM Jane <jane@x.com>" + "wrote:" on next line.
    if let Some(n) = next {
        let n = n.trim().to_lowercase();
        let starts = ["on ", "am ", "le ", "el ", "il ", "op ", "den ", "em "];
        if starts.iter().any(|s| l.starts_with(s))
            && REPLY_HEADER_SUFFIXES.iter().any(|s| n.ends_with(s))
            && n.len() < 120
        {
            return true;
        }
    }
    false
}

fn is_outlook_header_block(lines: &[&str], idx: usize) -> bool {
    let l = lines[idx].trim();
    let lower = l.to_lowercase();
    let from_like = ["from:", "von:", "de :", "de:", "da:", "van:", "från:", "fra:", "*from:*"];
    if !from_like.iter().any(|p| lower.starts_with(p)) {
        return false;
    }
    let sent_like = ["sent:", "date:", "gesendet:", "envoyé :", "envoyé:", "enviado:", "inviato:", "datum:", "verzonden:", "skickat:", "*sent:*", "to:", "an:"];
    lines
        .iter()
        .skip(idx + 1)
        .take(3)
        .any(|n| {
            let n = n.trim().to_lowercase();
            sent_like.iter().any(|p| n.starts_with(p))
        })
}

fn cut_quotes(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept: Vec<&str> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_end();
        let tt = t.trim_start();
        if t == "--" || t == "-- " || line.trim_end_matches('\r') == "-- " {
            break;
        }
        if tt.starts_with('>') {
            continue;
        }
        let lower = tt.to_lowercase();
        if SEPARATOR_LINES.iter().any(|s| lower.starts_with(s)) {
            break;
        }
        if tt.len() >= 10 && tt.chars().all(|c| c == '_') {
            break;
        }
        if is_reply_header_line(tt, lines.get(i + 1).copied()) {
            break;
        }
        if is_outlook_header_block(&lines, i) && !kept.iter().all(|k| k.trim().is_empty()) {
            break;
        }
        kept.push(tt);
    }
    kept.join("\n")
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for c in s.chars() {
        if is_filler(c) {
            continue;
        }
        if c.is_whitespace() || c == '\u{00A0}' {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(c);
    }
    out
}

fn truncate_chars(s: String, max: usize) -> String {
    if s.chars().count() <= max {
        return s;
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
    out.push('…');
    out
}

/// Build a ~200 char single-line snippet from a (possibly truncated, possibly
/// HTML) preview. Strips quoted replies ("On … wrote:"), signatures, tags,
/// entities and collapses whitespace.
pub fn snippet(text: &str, is_html: bool) -> String {
    let plain: Cow<'_, str> = if is_html { Cow::Owned(html_to_plain(text)) } else { Cow::Borrowed(text) };
    let plain = plain.replace("\r\n", "\n").replace('\r', "\n");
    let cut = collapse_ws(&cut_quotes(&plain));
    let result = if cut.is_empty() {
        // Everything was quoted (e.g. a bare forward): fall back to all text.
        collapse_ws(&plain)
    } else {
        cut
    };
    truncate_chars(result, SNIPPET_CHARS)
}

/// Convenience: decode + snippet a preview returned by `fetch_previews`.
pub fn decode_preview(bytes: &[u8], encoding: Option<&str>, charset: Option<&str>, is_html: bool) -> String {
    snippet(&decode_text(bytes, encoding, charset), is_html)
}

// ---------------------------------------------------------------------------
// Threading
// ---------------------------------------------------------------------------

/// 64-bit FNV-1a.
#[derive(Clone, Copy)]
pub struct Fnv64(u64);

impl Default for Fnv64 {
    fn default() -> Self {
        Self::new()
    }
}

impl Fnv64 {
    pub const fn new() -> Self {
        Fnv64(0xcbf2_9ce4_8422_2325)
    }
    pub fn write(&mut self, bytes: &[u8]) -> &mut Self {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self
    }
    /// Write with a separator byte so ("ab","c") != ("a","bc").
    pub fn field(&mut self, bytes: &[u8]) -> &mut Self {
        self.write(bytes).write(&[0xff])
    }
    pub fn finish(&self) -> u64 {
        self.0
    }
}

/// FNV-1a 64 of `bytes`.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    Fnv64::new().write(bytes).finish()
}

/// Strip reply/forward prefixes ("Re:", "Fwd:", "AW:", "RE[2]:", "[list]"…),
/// lower-case and collapse whitespace.
pub fn normalize_subject(subject: &str) -> String {
    const PREFIXES: &[&str] = &[
        "re", "fwd", "fw", "aw", "wg", "sv", "vs", "antw", "antwort", "tr", "rv", "ref", "odp", "res", "enc", "vb", "r",
        "rif", "i", "fs", "doorst", "ynt", "ilt", "πρθ", "απ", "回复", "转发", "答复",
    ];
    let mut s = subject.trim().to_string();
    loop {
        let before = s.len();
        // [list-tag] prefix
        if s.starts_with('[') {
            if let Some(e) = s.find(']') {
                if e < 40 {
                    s = s[e + 1..].trim_start().to_string();
                }
            }
        }
        if let Some(colon) = s.find([':', '：']) {
            let head = s[..colon].trim();
            // allow "RE[2]" / "Re(3)" / "Re^2"
            let base: String = head
                .trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, '[' | ']' | '(' | ')' | '^'))
                .to_lowercase();
            if !head.is_empty() && PREFIXES.contains(&base.as_str()) {
                let skip = s[colon..].chars().next().map_or(1, char::len_utf8);
                s = s[colon + skip..].trim_start().to_string();
            }
        }
        if s.len() == before {
            break;
        }
    }
    collapse_ws(&s.to_lowercase())
}

fn norm_id(id: &str) -> String {
    id.trim().trim_start_matches('<').trim_end_matches('>').trim().to_ascii_lowercase()
}

/// Conversation key: Gmail thread id when available, otherwise a stable hash
/// of the first Message-ID in References (or In-Reply-To, or own Message-ID),
/// falling back to normalised subject + participants.
///
/// Format: `"gm:<decimal>"` or `"t:<16 hex>"`.
pub fn thread_key(headers: &ParsedHeaders, gm_thrid: Option<u64>) -> String {
    if let Some(t) = gm_thrid {
        return format!("gm:{t}");
    }
    let root = headers
        .references
        .iter()
        .map(|r| norm_id(r))
        .find(|r| !r.is_empty())
        .or_else(|| headers.in_reply_to.as_deref().map(norm_id).filter(|r| !r.is_empty()))
        .or_else(|| headers.message_id.as_deref().map(norm_id).filter(|r| !r.is_empty()));
    let mut h = Fnv64::new();
    match root {
        Some(r) => {
            h.field(b"id").field(r.as_bytes());
        }
        None => {
            let mut people: Vec<String> = headers
                .from
                .iter()
                .chain(headers.to.iter())
                .chain(headers.cc.iter())
                .map(|a| a.email.trim().to_ascii_lowercase())
                .collect();
            people.sort();
            people.dedup();
            h.field(b"subj").field(normalize_subject(&headers.subject).as_bytes());
            for p in people {
                h.field(p.as_bytes());
            }
        }
    }
    format!("t:{:016x}", h.finish())
}

// ---------------------------------------------------------------------------
// Smart inbox classification
// ---------------------------------------------------------------------------

const NOTIFY_LOCALPARTS: &[&str] = &[
    "notifications", "notification", "notify", "notifier", "alerts", "alert", "mailer-daemon", "postmaster", "bounce",
    "bounces", "automated", "system", "robot", "daemon", "calendar-notification", "security-noreply",
    "account-security", "accountprotection", "shipment", "shipment-tracking", "ship-confirm",
    "order-update", "order-updates", "receipts", "receipt", "auto-reply", "autoreply", "billing", "invoice",
    "invoices", "payments", "payment", "orders", "order", "shipping", "delivery", "tracking", "security",
    "verify", "verification", "auth", "login", "signin", "confirm", "confirmation", "booking", "bookings",
    "reservation", "reservations", "statements", "statement", "calendar", "invites", "invitation", "invitations",
    "reminders", "reminder", "status", "builds", "ci", "deploy", "monitoring", "errors", "crash", "ticket",
    "tickets", "helpdesk", "customercare", "customerservice", "auto", "bot", "dispatch", "accounts", "account",
];
const NOREPLY_LOCALPARTS: &[&str] = &[
    "noreply", "no-reply", "no_reply", "no.reply", "donotreply", "do-not-reply", "do_not_reply", "dontreply",
    "dont-reply", "noresponse", "no-response", "mailer", "auto-confirm", "autoconfirm", "unmonitored",
];
const ROLE_LOCALPARTS: &[&str] = &[
    "info", "hello", "hi", "support", "team", "billing", "receipts", "receipt", "orders", "order", "account",
    "accounts", "security", "service", "services", "admin", "updates", "update", "news", "newsletter", "newsletters",
    "marketing", "promo", "promotions", "offers", "deals", "digest", "community", "contact", "help", "store", "shop",
    "sales", "events", "invoice", "invoices", "payments", "statements", "mail", "email", "membership", "rewards",
    "editorial", "edition", "brief", "briefing", "roundup", "bulletin", "announce", "announcements", "blog", "press",
    "care", "feedback", "survey", "loyalty", "concierge", "reply",
];
const NEWSLETTER_LOCALPARTS: &[&str] = &[
    "newsletter", "newsletters", "news", "digest", "marketing", "promo", "promotions", "offers", "deals", "weekly",
    "daily", "monthly", "editorial", "edition", "brief", "briefing", "roundup", "bulletin", "announce",
    "announcements", "blog", "updates", "community", "events",
];

const BULK_SUBDOMAINS: &[&str] = &[
    "mail.", "email.", "e.", "em.", "em1.", "em2.", "m.", "go.", "news.", "newsletter.", "newsletters.",
    "marketing.", "promo.", "promotions.", "comms.", "digest.", "mkt.", "mailer.", "mg.", "sg.", "send.", "post.",
    "campaign.", "updates.", "info.", "messages.",
];
const NOTIFY_SUBDOMAINS: &[&str] = &[
    "notify.", "notifications.", "notification.", "alerts.", "alert.", "noreply.", "no-reply.", "bounce.", "bounces.",
    "transactional.", "billing.", "accounts.", "account.", "auth.", "id.", "security.", "support.", "status.",
    "calendar.", "reply.", "replies.", "orders.", "shipping.", "receipts.", "mail-noreply.",
];
const NEWSLETTER_DOMAINS: &[&str] = &[
    "substack.com", "beehiiv.com", "convertkit.com", "buttondown.email", "revue.email", "ghost.io", "medium.com",
    "campaign-archive.com", "mailchimp.com", "mailerlite.com", "constantcontact.com", "klaviyo.com", "brevo.com",
    "sendinblue.com", "hubspotemail.net", "rsgsv.net", "mcsv.net", "cmail19.com", "cmail20.com", "kit.com",
    "morningbrew.com", "tldrnewsletter.com",
];

const ESP_HEADER_PREFIXES: &[&str] = &[
    "x-mailchimp", "x-mc-", "x-campaign", "x-campaignid", "x-sg-eid", "x-sg-id", "x-sfmc", "x-mailgun",
    "x-mailjet", "x-sendgrid", "x-ses-outgoing", "x-ses-", "x-amz-ses-", "x-pm-message-id", "x-postmark",
    "x-mandrill", "x-mktmail", "x-marketo", "x-hubspot", "x-hs-", "x-klaviyo", "x-ems", "x-emarsys", "x-brevo",
    "x-sib-id", "x-sendinblue", "x-csa-complaints", "x-rpcampaign", "x-listmonk", "x-mailerlite", "x-cm-",
    "x-constant-contact", "x-roving", "x-ac-", "x-convertkit", "x-substack", "x-beehiiv", "x-ymlp", "x-sparkpost",
    "x-msys-api", "x-mailin-campaign", "x-msfbl", "x-iterable", "x-braze", "x-customerio", "x-cio", "x-job",
    "x-resend", "resend-id", "x-ghost", "x-medium", "x-newsletter", "x-bulk", "x-salesforce", "x-sailthru",
    "x-autopilot", "x-drip", "x-omnisend", "x-activecampaign", "x-intercom", "x-zendesk", "x-freshdesk",
];
const TRANSACTIONAL_HEADERS: &[&str] = &[
    "x-github-reason", "x-github-sender", "x-gitlab-project", "x-gitlab-notificationreason", "x-jira-fingerprint",
    "x-atlassian-token", "x-bitbucket-", "x-linear-", "x-asana-", "x-trello-", "x-notion-", "x-figma-",
    "x-slack-", "x-launchpad-", "x-phabricator-", "x-redmine-", "x-bugzilla-", "x-circleci-", "x-sentry-",
    "x-stripe-", "x-vercel-", "x-shopify-", "x-twilio-", "x-pagerduty-", "x-datadog-", "x-cloudflare-",
    "x-auto-response-suppress", "x-autoreply", "x-autorespond", "x-notifications-", "x-linkedin-",
    "x-facebook-", "x-twitter-", "x-google-calendar",
];
const ESP_MAILERS: &[&str] = &[
    "mailchimp", "sendgrid", "mailgun", "mailjet", "constant contact", "campaign monitor", "hubspot", "marketo",
    "klaviyo", "sendinblue", "brevo", "mailerlite", "convertkit", "substack", "beehiiv", "salesforce marketing",
    "exacttarget", "acoustic", "emarsys", "phplist", "listmonk", "mautic", "sparkpost", "customer.io", "iterable",
    "amazon ses", "postmark", "resend", "braze", "sailthru", "activecampaign", "omnisend", "ghost", "klaviyo",
];

const NOTIFY_SUBJECT_PHRASES: &[&str] = &[
    "verification code", "security code", "one-time password", "one-time code", "passcode", "login code",
    "sign-in code", "2fa code", "two-factor", "confirm your email", "verify your email", "verify your account",
    "reset your password", "password reset", "security alert", "new sign-in", "new login", "unusual sign-in",
    "suspicious login", "your receipt", "receipt from", "receipt for", "invoice #", "your invoice",
    "payment received", "payment confirmation", "payment failed", "order confirmation", "order confirmed",
    "order #", "has shipped", "out for delivery", "your package", "tracking number", "delivery update",
    "flight confirmation", "booking confirmation", "reservation confirmed", "statement is ready",
    "monthly statement", "billing statement", "automatic reply", "out of office", "delivery status notification",
];
const NEWSLETTER_SUBJECT_PHRASES: &[&str] = &[
    "weekly digest", "daily digest", "monthly digest", "newsletter", "weekly roundup", "monthly roundup",
    "daily briefing", "weekly briefing", "issue #", "edition #",
];

fn localpart(addr: &Address) -> String {
    addr.email.split('@').next().unwrap_or("").trim().to_ascii_lowercase()
}

fn localpart_matches(lp: &str, list: &[&str]) -> bool {
    if list.contains(&lp) {
        return true;
    }
    // "noreply-12345", "noreply+abc", "account-noreply", "jira.noreply", "order-update"
    lp.split(['+', '-', '.', '_'])
        .filter(|seg| !seg.is_empty())
        .any(|seg| list.contains(&seg) && seg.len() >= 5)
}

fn localpart_contains_noreply(lp: &str) -> bool {
    lp.contains("noreply")
        || lp.contains("no-reply")
        || lp.contains("no_reply")
        || lp.contains("donotreply")
        || lp.contains("do-not-reply")
        || lp.contains("do_not_reply")
        || lp.contains("dontreply")
        || lp.contains("notifications")
        || lp.contains("autoreply")
        || lp.contains("auto-reply")
        || lp.contains("mailer-daemon")
}

fn domain_is_or_sub(domain: &str, list: &[&str]) -> bool {
    list.iter().any(|d| domain == *d || domain.ends_with(&format!(".{d}")))
}

fn domain_has_sub_prefix(domain: &str, prefixes: &[&str]) -> bool {
    // Only match subdomains (require at least 2 dots, e.g. mail.example.com).
    domain.matches('.').count() >= 2 && prefixes.iter().any(|p| domain.starts_with(p))
}

fn has_header(h: &ParsedHeaders, name: &str) -> bool {
    h.header_names.iter().any(|n| n == name)
}

fn has_header_prefix(h: &ParsedHeaders, prefixes: &[&str]) -> bool {
    h.header_names.iter().any(|n| prefixes.iter().any(|p| n.starts_with(p)))
}

fn has_http_unsubscribe(unsub: Option<&str>) -> bool {
    unsub.is_some_and(|u| {
        let l = u.to_ascii_lowercase();
        l.contains("http://") || l.contains("https://")
    })
}

/// Spark-style smart inbox classification.
/// * Newsletter: List-Unsubscribe (HTTP/one-click) / List-Id / Precedence bulk|list /
///   ESP headers / newsletter platforms & subdomains.
/// * Notification: Auto-Submitted != no, no-reply / notifications@ / billing@ /
///   receipts@ / security@ style senders, transactional headers & subjects.
/// * People: everything else (especially human replies and discussion lists).
pub fn categorize(headers: &ParsedHeaders) -> Category {
    let from = headers.from.as_ref().or(headers.sender.as_ref());
    let lp = from.map(localpart).unwrap_or_default();
    let domain = from
        .and_then(|a| a.email.rsplit('@').next())
        .unwrap_or("")
        .to_ascii_lowercase();
    let subj = headers.subject.to_ascii_lowercase();

    let auto_submitted = headers
        .auto_submitted
        .as_deref()
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| !v.is_empty() && !v.starts_with("no"));
    let precedence = headers.precedence.as_deref().map(|p| p.trim().to_ascii_lowercase()).unwrap_or_default();
    let bulk_prec = precedence == "bulk" || precedence == "junk" || precedence == "auto_reply";
    let list_prec = precedence == "list";
    let has_unsub = headers.list_unsubscribe.is_some();
    let http_unsub = has_http_unsubscribe(headers.list_unsubscribe.as_deref());
    let has_list_id = headers.list_id.is_some();
    let one_click = has_header(headers, "list-unsubscribe-post");
    let esp = has_header_prefix(headers, ESP_HEADER_PREFIXES)
        || has_header(headers, "feedback-id")
        || has_header(headers, "x-feedback-id");
    let transactional = has_header_prefix(headers, TRANSACTIONAL_HEADERS);
    let is_reply = headers.in_reply_to.is_some() || !headers.references.is_empty();

    let notify_lp = localpart_matches(&lp, NOTIFY_LOCALPARTS);
    let noreply_lp = localpart_matches(&lp, NOREPLY_LOCALPARTS) || localpart_contains_noreply(&lp);
    let role_lp = ROLE_LOCALPARTS.contains(&lp.as_str());
    let newsletter_lp = localpart_matches(&lp, NEWSLETTER_LOCALPARTS);
    let bulk_sub = domain_has_sub_prefix(&domain, BULK_SUBDOMAINS);
    let notify_sub = domain_has_sub_prefix(&domain, NOTIFY_SUBDOMAINS);
    let newsletter_dom = domain_is_or_sub(&domain, NEWSLETTER_DOMAINS);
    let notify_subj = NOTIFY_SUBJECT_PHRASES.iter().any(|p| subj.contains(p));
    let newsletter_subj = NEWSLETTER_SUBJECT_PHRASES.iter().any(|p| subj.contains(p));
    let person_like = !notify_lp && !noreply_lp && !role_lp && !newsletter_lp && !lp.is_empty();

    // 1. Strong automation / transactional markers.
    if auto_submitted || transactional {
        return Category::Notification;
    }
    if lp == "mailer-daemon" || lp == "postmaster" || domain.starts_with("bounce") {
        return Category::Notification;
    }
    if notify_lp && !is_reply {
        return Category::Notification;
    }

    // 2. Human discussion on a mailing list (mailman, Google Groups, lists.*):
    //    keep as People when the sender looks like a person and there are no
    //    marketing-platform markers.
    let discussion_list = has_list_id
        && (has_header(headers, "x-mailman-version")
            || has_header(headers, "x-beenthere")
            || has_header(headers, "x-google-group-id")
            || headers.list_id.as_deref().is_some_and(|l| {
                let t = list_id_token(l);
                t.contains("googlegroups.com") || t.contains(".lists.") || t.starts_with("lists.") || t.contains("groups.io")
            })
            || list_prec);
    if discussion_list && person_like && !esp && !one_click && !bulk_prec {
        return Category::People;
    }
    if is_reply && person_like && !esp && !bulk_prec && !newsletter_dom {
        return Category::People;
    }

    // 3. Newsletter / marketing / bulk mail.
    if newsletter_dom && !is_reply {
        return Category::Newsletter;
    }
    let bulk_signals = [
        has_list_id,
        bulk_prec || list_prec,
        esp,
        one_click,
        newsletter_lp,
        bulk_sub,
        newsletter_subj,
    ]
    .iter()
    .filter(|b| **b)
    .count();
    if (has_unsub && (http_unsub || bulk_signals >= 1 || role_lp || noreply_lp)) || bulk_signals >= 2 {
        // Transactional notifications that happen to include List-Unsubscribe
        // (e.g. bank/order alerts or noreply security mails) stay Notification.
        if notify_subj || (notify_sub && (noreply_lp || notify_lp)) {
            return Category::Notification;
        }
        if noreply_lp && !has_unsub && !esp && !newsletter_lp && !bulk_sub {
            return Category::Notification;
        }
        return Category::Newsletter;
    }

    // 4. Transactional / notification markers.
    if noreply_lp || notify_sub {
        return Category::Notification;
    }
    if !is_reply && notify_subj {
        return Category::Notification;
    }
    if esp && (role_lp || !person_like) {
        return Category::Notification;
    }
    if bulk_sub && (role_lp || newsletter_lp) {
        return if newsletter_lp || newsletter_subj {
            Category::Newsletter
        } else {
            Category::Notification
        };
    }

    Category::People
}

/// Classify with access to the raw header block (adds X-Mailer ESP checks).
pub fn categorize_raw(raw_headers: &[u8]) -> Category {
    let h = parse_headers(raw_headers);
    let cat = categorize(&h);
    if cat != Category::People {
        return cat;
    }
    if let Some(msg) = MessageParser::new().parse_headers(raw_headers) {
        let hdrs = msg.root().headers();
        if let Some(m) = hdrs.get("x-mailer").and_then(|x| unfold_raw(x.raw_value())) {
            let m = m.to_ascii_lowercase();
            if ESP_MAILERS.iter().any(|e| m.contains(e)) {
                return if h.list_unsubscribe.is_some() { Category::Newsletter } else { Category::Notification };
            }
        }
        if let Some(p) = hdrs.get("x-precedence").and_then(|x| unfold_raw(x.raw_value())) {
            let p = p.trim().to_ascii_lowercase();
            if p == "bulk" || p == "junk" || p == "list" {
                return Category::Newsletter;
            }
        }
    }
    cat
}

/// Re-classify an already-cached message summary when full raw headers are no
/// longer stored (uses sender address, subject and optional cached List-Unsubscribe).
pub fn categorize_summary(from: &Address, subject: &str, list_unsubscribe: Option<&str>) -> Category {
    let h = ParsedHeaders {
        from: Some(from.clone()),
        subject: subject.to_string(),
        list_unsubscribe: list_unsubscribe.map(str::to_string),
        ..Default::default()
    };
    categorize(&h)
}

/// Convert a stored signature (plain text or rich HTML) into HTML suitable for
/// provider APIs (such as Gmail `users.settings.sendAs`) that expect HTML.
pub fn signature_to_html(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    let looks_html = ["<br", "<p", "<div", "<b", "<strong", "<i", "<em", "<u", "<a ", "<span", "<table", "<img"]
        .iter()
        .any(|t| lower.contains(t));
    if looks_html {
        trimmed.to_string()
    } else {
        let mut out = String::with_capacity(trimmed.len() + 16);
        for ch in trimmed.replace("\r\n", "\n").replace('\r', "\n").chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\n' => out.push_str("<br>"),
                c => out.push(c),
            }
        }
        out
    }
}

/// True when `plain` is only a default mobile/client promo footer (e.g.
/// "Sent from my iPhone", "Get Outlook for iOS") rather than a user's real
/// signature, so Sent-folder scanning keeps looking for an actual signature.
fn is_boilerplate_signature(plain: &str) -> bool {
    let norm: String = plain
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let stripped = norm.trim_end_matches(['.', '!', ' ']);
    const BOILERPLATE: &[&str] = &[
        "sent from my iphone",
        "sent from my ipad",
        "sent from my ipod",
        "sent from my apple watch",
        "sent from my galaxy",
        "sent from my android",
        "sent from my mobile",
        "sent from mail for windows",
        "sent from mail for windows 10",
        "sent from outlook for ios",
        "sent from outlook for android",
        "get outlook for ios",
        "get outlook for android",
        "sent with proton mail secure email",
        "sent with protonmail secure email",
        "sent with proton mail",
        "sent with protonmail",
        "sent from yahoo mail on android",
        "sent from yahoo mail for iphone",
        "sent from yahoo mail on ios",
        "sent from aol mobile mail",
    ];
    if BOILERPLATE.contains(&stripped) {
        return true;
    }
    // Mobile footers sometimes include a trailing URL like "Get Outlook for iOS <https://aka.ms/...>"
    for prefix in [
        "get outlook for ios",
        "get outlook for android",
        "sent from outlook for ios",
        "sent from outlook for android",
        "sent with proton mail",
        "sent with protonmail",
    ] {
        if let Some(rest) = stripped.strip_prefix(prefix) {
            let r = rest.trim();
            if r.is_empty()
                || r.starts_with("http://")
                || r.starts_with("https://")
                || r.starts_with("<http://")
                || r.starts_with("<https://")
                || r.starts_with("(http://")
                || r.starts_with("(https://")
            {
                return true;
            }
        }
    }
    false
}

/// Slice an HTML body to the sender's own written portion, excluding quoted
/// reply/forward containers so we never extract another person's signature.
fn strip_quoted_html(html: &str) -> &str {
    let b = html.as_bytes();
    let mut cutoff = html.len();
    for marker in [
        b"gmail_quote".as_slice(),
        b"divrplyfwdmsg",
        b"appendonsend",
        b"yahoo_quoted",
        b"protonmail_quote",
        b"<blockquote",
    ] {
        if let Some(pos) = find_ci(b, 0, marker) {
            let start = if marker.starts_with(b"<") {
                pos
            } else {
                html[..pos].rfind('<').unwrap_or(pos)
            };
            cutoff = cutoff.min(start);
        }
    }
    &html[..cutoff]
}

/// Check whether an opening HTML tag's attribute slice contains `attr="...val..."`
/// (exact value for `id`/`data-*`, whitespace-delimited token for `class`).
fn tag_has_attr(tag_slice: &str, attr: &str, val: &str, is_class: bool) -> bool {
    let b = tag_slice.as_bytes();
    let needle = attr.as_bytes();
    let mut i = 0;
    while let Some(pos) = find_ci(b, i, needle) {
        // Must be preceded by whitespace (not part of another attribute name).
        let prev_ok = pos > 0 && b[pos - 1].is_ascii_whitespace();
        let after = pos + needle.len();
        if prev_ok {
            let mut k = after;
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < b.len() && b[k] == b'=' {
                k += 1;
                while k < b.len() && b[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < b.len() {
                    let (v_start, v_end) = if b[k] == b'"' || b[k] == b'\'' {
                        let q = b[k];
                        let s = k + 1;
                        let e = b[s..].iter().position(|&c| c == q).map(|p| s + p).unwrap_or(b.len());
                        (s, e)
                    } else {
                        let s = k;
                        let e = b[s..]
                            .iter()
                            .position(|&c| c.is_ascii_whitespace() || c == b'>' || c == b'/')
                            .map(|p| s + p)
                            .unwrap_or(b.len());
                        (s, e)
                    };
                    let raw_val = &tag_slice[v_start..v_end];
                    if is_class {
                        if raw_val.split_whitespace().any(|tok| tok.eq_ignore_ascii_case(val)) {
                            return true;
                        }
                    } else if raw_val.trim().eq_ignore_ascii_case(val) {
                        return true;
                    }
                }
            }
        }
        i = after;
    }
    false
}

/// Extract inner HTML of the balanced element starting at `<` byte offset `open`.
fn extract_element_inner(html: &str, open: usize) -> Option<&str> {
    let b = html.as_bytes();
    let (tag, self_close, content_start) = parse_tag(b, open);
    if tag.is_empty() || self_close || content_start > b.len() {
        return None;
    }
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}");
    let mut depth = 1usize;
    let mut k = content_start;
    while k < b.len() {
        let next_close = find_ci(b, k, close_pat.as_bytes());
        let next_open = find_ci(b, k, open_pat.as_bytes()).filter(|&o| {
            b.get(o + open_pat.len())
                .is_some_and(|ch| !ch.is_ascii_alphanumeric())
        });
        match (next_open, next_close) {
            (Some(o), Some(cl)) if o < cl => {
                let (_, sc, after) = parse_tag(b, o);
                if !sc {
                    depth += 1;
                }
                k = after.max(o + open_pat.len());
            }
            (_, Some(cl)) => {
                depth -= 1;
                if depth == 0 {
                    return Some(&html[content_start..cl]);
                }
                let (_, _, after) = parse_tag(b, cl);
                k = after.max(cl + close_pat.len());
            }
            (_, None) => break,
        }
    }
    None
}

fn clean_extracted_html_sig(inner: &str) -> Option<String> {
    let mut s = inner.trim();
    // Strip leading Gmail/RFC/WireShock "-- " prefix wrappers.
    for prefix in [
        "-- <br>",
        "-- <br/>",
        "-- <br />",
        "--<br>",
        "--<br/>",
        "--<br />",
        "-- \n",
        "--\n",
    ] {
        if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
            s = s[prefix.len()..].trim();
        }
    }
    if s.is_empty() || s.len() > 12_000 {
        return None;
    }
    let (plain, has_image) = html_text_and_images(s);
    let plain = plain.trim();
    if (plain.is_empty() && !has_image) || plain.len() > 1000 || is_boilerplate_signature(plain) {
        return None;
    }
    Some(s.to_string())
}

/// Best-effort signature extraction from a user's sent message (HTML or plain text).
/// Recognizes Gmail (`.gmail_signature`), Outlook (`#Signature`, `#x_Signature`,
/// `#owa-signature`, `#ms-outlook-mobile-signature`), Apple Mail / iCloud
/// (`.AppleMailSignature`), Proton Mail (`.protonmail_signature_block-user`),
/// Thunderbird (`.moz-signature`), Zoho, Spark, Superhuman, Yahoo, Fastmail,
/// WireShock (`.ws-sig`), and RFC 3676 `-- \n` delimiters while ignoring quoted
/// reply blocks and default mobile boilerplate footers.
pub fn extract_signature(html: Option<&str>, text: Option<&str>) -> Option<String> {
    if let Some(h) = html {
        let own = strip_quoted_html(h);
        let b = own.as_bytes();
        // Ordered from most specific provider markers to generic class/id names.
        const RULES: &[(&str, &str, bool)] = &[
            ("class", "gmail_signature", true),
            ("data-smartmail", "gmail_signature", false),
            ("class", "ws-sig", true),
            ("id", "Signature", false),
            ("id", "x_Signature", false),
            ("id", "owa-signature", false),
            ("id", "ms-outlook-mobile-signature", false),
            ("class", "ms-outlook-mobile-signature", true),
            ("class", "AppleMailSignature", true),
            ("id", "AppleMailSignature", false),
            ("data-smartmail", "apple_mail_signature", false),
            ("class", "protonmail_signature_block-user", true),
            ("class", "moz-signature", true),
            ("class", "zmail_signature", true),
            ("id", "zoho_signature", false),
            ("class", "spark-signature", true),
            ("id", "spark-signature", false),
            ("class", "sh-sig", true),
            ("class", "yahoo_signature", true),
            ("data-smartmail", "signature", false),
            ("data-test-id", "signature", false),
            ("class", "signature", true),
        ];
        for &(attr, val, is_class) in RULES {
            let mut search_from = 0;
            while let Some(pos) = find_ci(b, search_from, val.as_bytes()) {
                search_from = pos + val.len();
                let Some(open) = own[..pos].rfind('<') else {
                    continue;
                };
                // Make sure `pos` is inside the opening tag (before its `>`).
                let Some(tag_end_rel) = own[open..].find('>') else {
                    continue;
                };
                let tag_end = open + tag_end_rel + 1;
                if pos >= tag_end {
                    continue;
                }
                let tag_slice = &own[open..tag_end];
                if !tag_has_attr(tag_slice, attr, val, is_class) {
                    continue;
                }
                if let Some(inner) = extract_element_inner(own, open) {
                    if let Some(cleaned) = clean_extracted_html_sig(inner) {
                        return Some(cleaned);
                    }
                }
            }
        }
    }
    if let Some(t) = text {
        let normalized = t.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<&str> = normalized.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with('>')
                || SEPARATOR_LINES.iter().any(|s| trimmed.to_lowercase().starts_with(s))
                || is_reply_header_line(trimmed, lines.get(i + 1).copied())
            {
                break;
            }
            if *line == "-- " || *line == "--" {
                let mut sig_lines = Vec::new();
                for (j, next) in lines.iter().enumerate().skip(i + 1) {
                    let tt = next.trim();
                    if tt.starts_with('>')
                        || SEPARATOR_LINES.iter().any(|s| tt.to_lowercase().starts_with(s))
                        || is_reply_header_line(tt, lines.get(j + 1).copied())
                    {
                        break;
                    }
                    sig_lines.push(*next);
                }
                let sig = sig_lines.join("\n").trim().to_string();
                if !sig.is_empty() && sig.len() <= 1000 && !is_boilerplate_signature(&sig) {
                    return Some(sig);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Building
// ---------------------------------------------------------------------------

pub struct OutgoingMessage<'a> {
    pub from: &'a Address,
    pub to: &'a [Address],
    pub cc: &'a [Address],
    pub bcc: &'a [Address],
    pub subject: &'a str,
    pub text: &'a str,
    pub html: Option<&'a str>,
    pub in_reply_to: Option<&'a str>,
    pub references: &'a [String],
    /// (filename, mime_type, bytes)
    pub attachments: &'a [(String, String, Vec<u8>)],
    /// Domain used for the generated Message-ID.
    pub message_id_domain: &'a str,
    /// Unix ms for the Date header.
    pub date: i64,
}

static MESSAGE_COUNTER: AtomicU64 = AtomicU64::new(1);

fn crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
}

/// Standard base64 folded at 76 columns with CRLF.
fn base64_lines(bytes: &[u8]) -> String {
    use base64::Engine;
    let enc = base64::engine::general_purpose::STANDARD.encode(bytes);
    let mut out = String::with_capacity(enc.len() + enc.len() / 38 + 2);
    for chunk in enc.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push_str("\r\n");
    }
    out
}

fn baddr(a: &Address) -> BAddress<'static> {
    let name = a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(|n| n.to_string());
    BAddress::new_address(name, a.email.trim().to_string())
}

fn baddr_list(list: &[Address]) -> BAddress<'static> {
    if list.len() == 1 {
        baddr(&list[0])
    } else {
        BAddress::new_list(list.iter().map(baddr).collect())
    }
}

fn mime_type_or_default(m: &str) -> String {
    let m = m.trim().to_ascii_lowercase();
    if m.contains('/') && !m.contains(['\r', '\n', ';', '"']) {
        m
    } else {
        "application/octet-stream".into()
    }
}

/// Build an RFC 5322 message. Returns (raw bytes, Message-ID header value
/// without angle brackets). Bcc is NOT written into the headers.
pub fn build_message(msg: &OutgoingMessage<'_>) -> (Vec<u8>, String) {
    build_message_inner(msg, false)
}

/// Build an RFC 5322 draft message for IMAP APPEND to Drafts (preserves Bcc
/// and allows empty recipients).
pub fn build_draft_message(msg: &OutgoingMessage<'_>) -> (Vec<u8>, String) {
    build_message_inner(msg, true)
}

fn build_message_inner(msg: &OutgoingMessage<'_>, include_bcc: bool) -> (Vec<u8>, String) {
    let counter = MESSAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut h = Fnv64::new();
    h.field(&msg.date.to_le_bytes())
        .field(msg.from.email.as_bytes())
        .field(msg.subject.as_bytes())
        .field(&(msg.text.len() as u64).to_le_bytes())
        .field(&(msg.html.map_or(0, str::len) as u64).to_le_bytes());
    for a in msg.to.iter().chain(msg.cc.iter()).chain(msg.bcc.iter()) {
        h.field(a.email.as_bytes());
    }
    for (name, _, bytes) in msg.attachments {
        h.field(name.as_bytes()).field(&(bytes.len() as u64).to_le_bytes());
    }
    let hash = h.finish();
    let domain = {
        let d = msg.message_id_domain.trim().trim_start_matches('@');
        if d.is_empty() || d.contains(['<', '>', ' ', '@']) {
            "wireshock.local".to_string()
        } else {
            d.to_ascii_lowercase()
        }
    };
    let message_id = format!("{hash:016x}.{counter:x}@{domain}");
    let boundary = |n: u64| format!("=_ws{:016x}{n}", fnv1a64(&[hash.to_le_bytes(), counter.to_le_bytes()].concat()) ^ n);

    let mut b = MessageBuilder::new()
        .from(baddr(msg.from))
        .date(BDate::new(msg.date.div_euclid(1000)))
        .message_id(message_id.clone());
    if !msg.to.is_empty() {
        b = b.to(baddr_list(msg.to));
    } else if msg.cc.is_empty() && !include_bcc {
        b = b.to(BAddress::new_group(Some("undisclosed-recipients"), Vec::new()));
    }
    if !msg.cc.is_empty() {
        b = b.cc(baddr_list(msg.cc));
    }
    if include_bcc && !msg.bcc.is_empty() {
        b = b.bcc(baddr_list(msg.bcc));
    }
    b = b.subject(msg.subject.to_string());

    let irt = msg.in_reply_to.and_then(clean_id);
    if let Some(ref i) = irt {
        b = b.in_reply_to(BMessageId::new(i.clone()));
    }
    let mut refs: Vec<String> = msg.references.iter().filter_map(|r| clean_id(r)).collect();
    if let Some(ref i) = irt {
        if !refs.iter().any(|r| r == i) {
            refs.push(i.clone());
        }
    }
    if !refs.is_empty() {
        b = b.references(BMessageId::from(refs));
    }

    let text_part = MimePart::new(
        BContentType::new("text/plain").attribute("charset", "utf-8"),
        BodyPart::Text(crlf(msg.text).into()),
    );
    let mut main = match msg.html {
        Some(html) => MimePart::new(
            BContentType::new("multipart/alternative").attribute("boundary", boundary(1)),
            BodyPart::Multipart(vec![
                text_part,
                MimePart::new(
                    BContentType::new("text/html").attribute("charset", "utf-8"),
                    BodyPart::Text(crlf(html).into()),
                ),
            ]),
        ),
        None => text_part,
    };
    if !msg.attachments.is_empty() {
        let mut parts = vec![main];
        for (name, mime, bytes) in msg.attachments {
            let fname = {
                let f = sanitize_filename(name.trim());
                if f.is_empty() { "attachment".to_string() } else { f }
            };
            parts.push(
                MimePart::new(
                    BContentType::new(mime_type_or_default(mime)).attribute("name", fname.clone()),
                    BodyPart::Text(base64_lines(bytes).into()),
                )
                .transfer_encoding("base64")
                .attachment(fname),
            );
        }
        main = MimePart::new(
            BContentType::new("multipart/mixed").attribute("boundary", boundary(2)),
            BodyPart::Multipart(parts),
        );
    }
    b = b.body(main);
    let raw = b.write_to_vec().unwrap_or_default();
    (raw, message_id)
}

/// Build an RFC 6047 calendar RSVP email (`text/calendar; method=REPLY` inside
/// `multipart/alternative` plus an `invite.ics` attachment so Google Calendar,
/// Outlook/Microsoft 365, Apple iCloud, and Fastmail all recognize the reply).
#[allow(clippy::too_many_arguments)]
pub fn build_calendar_reply(
    from: &Address,
    organizer: &Address,
    subject: &str,
    plain_body: &str,
    reply_ics: &str,
    in_reply_to: Option<&str>,
    references: &[String],
    message_id_domain: &str,
    date: i64,
) -> (Vec<u8>, String) {
    let counter = MESSAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut h = Fnv64::new();
    h.field(&date.to_le_bytes())
        .field(from.email.as_bytes())
        .field(organizer.email.as_bytes())
        .field(subject.as_bytes())
        .field(reply_ics.as_bytes());
    let hash = h.finish();
    let domain = {
        let d = message_id_domain.trim().trim_start_matches('@');
        if d.is_empty() || d.contains(['<', '>', ' ', '@']) {
            "wireshock.local".to_string()
        } else {
            d.to_ascii_lowercase()
        }
    };
    let message_id = format!("{hash:016x}.{counter:x}@{domain}");
    let boundary = |n: u64| {
        format!(
            "=_ws{:016x}{n}",
            fnv1a64(&[hash.to_le_bytes(), counter.to_le_bytes()].concat()) ^ n
        )
    };

    let mut b = MessageBuilder::new()
        .from(baddr(from))
        .to(baddr(organizer))
        .date(BDate::new(date.div_euclid(1000)))
        .message_id(message_id.clone())
        .subject(subject.to_string());

    let irt = in_reply_to.and_then(clean_id);
    if let Some(ref i) = irt {
        b = b.in_reply_to(BMessageId::new(i.clone()));
    }
    let mut refs: Vec<String> = references.iter().filter_map(|r| clean_id(r)).collect();
    if let Some(ref i) = irt {
        if !refs.iter().any(|r| r == i) {
            refs.push(i.clone());
        }
    }
    if !refs.is_empty() {
        b = b.references(BMessageId::from(refs));
    }

    let text_part = MimePart::new(
        BContentType::new("text/plain").attribute("charset", "utf-8"),
        BodyPart::Text(crlf(plain_body).into()),
    );
    let cal_part = MimePart::new(
        BContentType::new("text/calendar")
            .attribute("charset", "utf-8")
            .attribute("method", "REPLY"),
        BodyPart::Text(crlf(reply_ics).into()),
    );
    let alt = MimePart::new(
        BContentType::new("multipart/alternative").attribute("boundary", boundary(1)),
        BodyPart::Multipart(vec![text_part, cal_part]),
    );
    let att_part = MimePart::new(
        BContentType::new("application/ics").attribute("name", "invite.ics"),
        BodyPart::Text(base64_lines(crlf(reply_ics).as_bytes()).into()),
    )
    .transfer_encoding("base64")
    .attachment("invite.ics");

    let mixed = MimePart::new(
        BContentType::new("multipart/mixed").attribute("boundary", boundary(2)),
        BodyPart::Multipart(vec![alt, att_part]),
    );
    b = b.body(mixed);
    let raw = b.write_to_vec().unwrap_or_default();
    (raw, message_id)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(name: Option<&str>, email: &str) -> Address {
        Address { name: name.map(str::to_string), email: email.into() }
    }

    fn hdrs(raw: &str) -> ParsedHeaders {
        parse_headers(raw.as_bytes())
    }

    // ---- headers ----

    #[test]
    fn parse_basic_headers() {
        let raw = "From: =?UTF-8?Q?J=C3=BCrgen_M=C3=BCller?= <juergen@example.de>\r\n\
To: Ann <ann@example.com>, bob@example.com\r\n\
Cc: \"Doe, Jane\" <jane@example.com>\r\n\
Subject: =?ISO-8859-1?Q?Gr=FC=DFe?= aus\r\n =?UTF-8?B?QmVybGlu?=\r\n\
Date: Tue, 1 Jul 2025 10:52:37 +0200\r\n\
Message-ID: <abc123@mail.example.de>\r\n\
In-Reply-To: <parent@x.com>\r\n\
References: <root@x.com>\r\n <parent@x.com>\r\n\
List-Unsubscribe: <mailto:u@x.com>,\r\n <https://x.com/u>\r\n\
List-Id: Foo Bar <foo.lists.example.org>\r\n\
Precedence: bulk\r\n\
X-Mailchimp-Id: 1\r\n\r\n";
        let h = hdrs(raw);
        assert_eq!(h.from, Some(addr(Some("Jürgen Müller"), "juergen@example.de")));
        assert_eq!(h.to, vec![addr(Some("Ann"), "ann@example.com"), addr(None, "bob@example.com")]);
        assert_eq!(h.cc, vec![addr(Some("Doe, Jane"), "jane@example.com")]);
        assert_eq!(h.subject, "Grüße aus Berlin");
        assert_eq!(h.date, Some(1_751_359_957_000));
        assert_eq!(h.message_id.as_deref(), Some("abc123@mail.example.de"));
        assert_eq!(h.in_reply_to.as_deref(), Some("parent@x.com"));
        assert_eq!(h.references, vec!["root@x.com".to_string(), "parent@x.com".to_string()]);
        assert_eq!(h.list_unsubscribe.as_deref(), Some("<mailto:u@x.com>, <https://x.com/u>"));
        assert_eq!(h.list_id.as_deref(), Some("Foo Bar <foo.lists.example.org>"));
        assert_eq!(list_id_token(h.list_id.as_deref().unwrap()), "foo.lists.example.org");
        assert_eq!(h.precedence.as_deref(), Some("bulk"));
        assert!(h.header_names.contains(&"x-mailchimp-id".to_string()));
        assert!(h.header_names.contains(&"list-unsubscribe".to_string()));
    }

    #[test]
    fn parse_headers_without_blank_line_and_lf_only() {
        let h = hdrs("From: a@b.c\nSubject: hi\nDate: Mon, 5 Jan 2026 08:00:00 GMT");
        assert_eq!(h.subject, "hi");
        assert_eq!(h.from.unwrap().email, "a@b.c");
        assert_eq!(h.date, Some(1_767_600_000_000));
    }

    #[test]
    fn parse_headers_garbage() {
        let h = parse_headers(b"");
        assert!(h.subject.is_empty());
        let h = parse_headers(b"\xff\xfe garbage");
        assert!(h.from.is_none());
    }

    #[test]
    fn group_addresses_flattened() {
        let h = hdrs("To: team: a@x.com, b@x.com;, c@y.com\r\n\r\n");
        let e: Vec<_> = h.to.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(e, vec!["a@x.com", "b@x.com", "c@y.com"]);
    }

    // ---- message parsing ----

    const NESTED: &str = "From: a@x.com\r\n\
To: b@y.com\r\n\
Subject: nested\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
--outer\r\n\
Content-Type: multipart/alternative; boundary=\"alt\"\r\n\
\r\n\
--alt\r\n\
Content-Type: text/plain; charset=iso-8859-1\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
Hall=F6chen Welt\r\n\
--alt\r\n\
Content-Type: multipart/related; boundary=\"rel\"\r\n\
\r\n\
--rel\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>Hall&ouml;chen <img src=\"cid:logo@x\"></p>\r\n\
--rel\r\n\
Content-Type: image/png\r\n\
Content-ID: <logo@x>\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0KGgo=\r\n\
--rel--\r\n\
--alt--\r\n\
--outer\r\n\
Content-Type: application/pdf; name=\"report.pdf\"\r\n\
Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--outer\r\n\
Content-Type: message/rfc822\r\n\
\r\n\
From: c@z.com\r\n\
Subject: inner mail\r\n\
Content-Type: multipart/mixed; boundary=\"in\"\r\n\
\r\n\
--in\r\n\
Content-Type: text/plain\r\n\
\r\n\
inner body\r\n\
--in\r\n\
Content-Type: text/plain; name=\"notes.txt\"\r\n\
Content-Disposition: attachment; filename=\"notes.txt\"\r\n\
\r\n\
some notes\r\n\
--in--\r\n\
--outer--\r\n";

    #[test]
    fn parse_nested_multipart_sections() {
        let m = parse_message(NESTED.as_bytes());
        assert_eq!(m.headers.subject, "nested");
        assert_eq!(m.text.as_deref().map(str::trim), Some("Hallöchen Welt"));
        assert!(m.html.as_deref().unwrap().contains("Hall&ouml;chen"));
        let ids: Vec<_> = m.attachments.iter().map(|a| (a.part_id.as_str(), a.filename.as_str(), a.inline)).collect();
        assert_eq!(
            ids,
            vec![("1.2.2", "part-1.2.2.png", true), ("2", "report.pdf", false), ("3", "inner mail.eml", false)]
        );
        let logo = &m.attachments[0];
        assert_eq!(logo.content_id.as_deref(), Some("logo@x"));
        assert_eq!(logo.mime_type, "image/png");
        assert_eq!(logo.size, 8);
        assert_eq!(m.attachments[1].size, 9);
        assert_eq!(m.attachments[2].mime_type, "message/rfc822");
        assert_eq!(m.snippet, "Hallöchen Welt");
    }

    #[test]
    fn extract_parts_by_section() {
        let raw = NESTED.as_bytes();
        let (n, t, b) = extract_part(raw, "2").unwrap();
        assert_eq!((n.as_str(), t.as_str()), ("report.pdf", "application/pdf"));
        assert_eq!(b, b"%PDF-1.4\n");
        let (n, t, b) = extract_part(raw, "1.2.2").unwrap();
        assert_eq!(t, "image/png");
        assert_eq!(n, "part-1.2.2.png");
        assert_eq!(&b[..4], b"\x89PNG");
        let (_, t, b) = extract_part(raw, "1.1").unwrap();
        assert_eq!(t, "text/plain");
        assert_eq!(b.trim_ascii(), b"Hall\xf6chen Welt");
        // inside message/rfc822: N.1, N.2
        let (n, _, b) = extract_part(raw, "3.2").unwrap();
        assert_eq!(n, "notes.txt");
        assert_eq!(b.trim_ascii(), b"some notes");
        let (_, _, b) = extract_part(raw, "3.1").unwrap();
        assert_eq!(b.trim_ascii(), b"inner body");
        let (n, t, b) = extract_part(raw, "3").unwrap();
        assert_eq!((n.as_str(), t.as_str()), ("inner mail.eml", "message/rfc822"));
        assert!(b.starts_with(b"From: c@z.com"));
        assert!(extract_part(raw, "9").is_none());
    }

    #[test]
    fn single_part_message_is_section_1() {
        let raw = b"From: a@b.c\r\nSubject: x\r\nContent-Type: application/pdf; name=a.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n";
        let m = parse_message(raw);
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].part_id, "1");
        assert_eq!(m.attachments[0].filename, "a.pdf");
        let (_, _, b) = extract_part(raw, "1").unwrap();
        assert_eq!(b, b"%PDF-1.4\n");

        let raw = b"From: a@b.c\r\nSubject: plain\r\n\r\nJust text.\r\n";
        let m = parse_message(raw);
        assert!(m.attachments.is_empty());
        assert_eq!(m.text.as_deref().map(str::trim), Some("Just text."));
        assert!(m.html.is_none());
        let (_, t, b) = extract_part(raw, "1").unwrap();
        assert_eq!(t, "text/plain");
        assert_eq!(b.trim_ascii(), b"Just text.");
    }

    #[test]
    fn html_only_message() {
        let raw = b"From: a@b.c\r\nContent-Type: text/html; charset=windows-1252\r\n\r\n<html><head><style>p{}</style></head><body><p>Caf\xe9 &amp; more</p></body></html>\r\n";
        let m = parse_message(raw);
        assert!(m.text.is_none());
        assert!(m.html.as_deref().unwrap().contains("Café"));
        assert_eq!(m.snippet, "Café & more");
    }

    #[test]
    fn rfc2231_filename() {
        let raw = "From: a@b.c\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nhi\r\n--b\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename*=UTF-8''%C3%BCbersicht.xlsx\r\n\r\nxx\r\n--b--\r\n";
        let m = parse_message(raw.as_bytes());
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].filename, "übersicht.xlsx");
        assert_eq!(m.attachments[0].part_id, "2");
    }

    // ---- decoding ----

    #[test]
    fn qp_decoding_tolerant() {
        assert_eq!(decode_qp(b"a=3Db=\r\nc"), b"a=bc");
        assert_eq!(decode_qp(b"soft =  \r\nbreak"), b"soft break");
        assert_eq!(decode_qp(b"trunc=C3=A"), b"trunc\xc3");
        assert_eq!(decode_qp(b"trunc="), b"trunc");
        assert_eq!(decode_qp(b"bad=ZZok"), b"bad=ZZok");
        assert_eq!(decode_qp(b"lf=\nonly"), b"lfonly");
    }

    #[test]
    fn base64_decoding_tolerant() {
        assert_eq!(decode_base64(b"SGVsbG8gV29y\r\nbGQ="), b"Hello World");
        assert_eq!(decode_base64(b"SGVsbG8gV29yb"), b"Hello Wor"); // truncated
        assert_eq!(decode_base64(b"SGVs!!bG8="), b"Hello");
        assert_eq!(decode_base64(b""), b"");
    }

    #[test]
    fn decode_text_charsets() {
        assert_eq!(decode_text(b"Gr=FC=DFe", Some("quoted-printable"), Some("iso-8859-1")), "Grüße");
        assert_eq!(decode_text(b"\xc8au", None, Some("ISO-8859-2")), "Čau");
        assert_eq!(decode_text(b"\xcf\xf0\xe8\xe2\xe5\xf2", Some("8bit"), Some("windows-1251")), "Привет");
        assert_eq!(decode_text(b"\x93hi\x94", None, Some("windows-1252")), "\u{201c}hi\u{201d}");
        assert_eq!(decode_text("Grüße".as_bytes(), Some("7bit"), Some("utf-8")), "Grüße");
        assert_eq!(decode_text(b"w4R0ZQ==", Some("BASE64"), Some("\"UTF-8\"")), "Äte");
        // truncated multi-byte sequence at end is dropped, not U+FFFD
        assert_eq!(decode_text(b"caf\xc3", None, Some("utf-8")), "caf");
        assert_eq!(decode_text(b"x=E2=82", Some("quoted-printable"), Some("utf-8")), "x");
        // unknown/no charset with latin1 bytes -> windows-1252 fallback
        assert_eq!(decode_text(b"caf\xe9 ok", None, None), "café ok");
        assert_eq!(decode_text(b"plain", None, Some("x-unknown")), "plain");
        assert_eq!(decode_text(b"\x1b$B$3$s$K$A$O\x1b(B", None, Some("iso-2022-jp")), "こんにちは");
    }

    // ---- snippets ----

    #[test]
    fn snippet_plain_with_quote_and_signature() {
        let t = "Hi Bob,\r\n\r\nSounds   good, see you\tthere.\r\n\r\nOn Mon, Jan 5, 2026 at 10:00 AM Alice <a@x.com> wrote:\r\n> earlier text\r\n> more\r\n";
        assert_eq!(snippet(t, false), "Hi Bob, Sounds good, see you there.");
        let t = "Thanks!\n-- \nJohn Doe\nCEO";
        assert_eq!(snippet(t, false), "Thanks!");
        let t = "Ok\n\nOn Mon, Jan 5, 2026 at 10:00 AM Alice Long Name <alice@example.com>\nwrote:\n> x";
        assert_eq!(snippet(t, false), "Ok");
        let t = "Danke\n\nAm 05.01.2026 um 10:00 schrieb Max <m@x.de>:\n> alt";
        assert_eq!(snippet(t, false), "Danke");
        let t = "Merci\n\nLe lun. 5 janv. 2026 à 10:00, Marie <m@x.fr> a écrit :\n> x";
        assert_eq!(snippet(t, false), "Merci");
    }

    #[test]
    fn snippet_outlook_styles() {
        let t = "See below.\r\n\r\n-----Original Message-----\r\nFrom: X\r\nSent: today\r\n";
        assert_eq!(snippet(t, false), "See below.");
        let t = "Approved.\r\n\r\n________________________________\r\nFrom: Y <y@x.com>\r\nSent: Monday\r\nTo: me\r\n";
        assert_eq!(snippet(t, false), "Approved.");
        let t = "Fine by me\r\n\r\nFrom: Y <y@x.com>\r\nSent: Monday, January 5, 2026 10:00 AM\r\nTo: Z\r\nSubject: q\r\n\r\nold";
        assert_eq!(snippet(t, false), "Fine by me");
    }

    #[test]
    fn snippet_all_quoted_falls_back() {
        let t = "> only quoted text here";
        assert_eq!(snippet(t, false), "> only quoted text here");
    }

    #[test]
    fn snippet_html() {
        let h = "<!DOCTYPE html><html><head><title>T</title><style>.a{color:red}</style><script>var x=1;</script></head>\
<body><!-- hidden --><div style=\"display:none\">\u{200C}&zwnj;\u{034F} </div><p>Hello&nbsp;<b>World</b> &amp; &#8220;friends&#x201D; &eacute;</p>\
<div class=\"gmail_quote\">On Mon wrote:</div><blockquote class=\"gmail_quote\"><blockquote>deep</blockquote>quoted</blockquote><p>after</p></body></html>";
        assert_eq!(snippet(h, true), "Hello World & “friends” é");
    }

    #[test]
    fn snippet_html_truncated_and_attrs() {
        let h = "<p title=\"a > b\">Visible</p><p>More text <a href=\"https://x";
        assert_eq!(snippet(h, true), "Visible More text");
        assert_eq!(snippet("a < b and c > d", true), "a < b and c > d");
        assert_eq!(snippet("AT&T &bogus; &", true), "AT&T &bogus; &");
    }

    #[test]
    fn snippet_length_and_char_boundary() {
        let long = "ä".repeat(500);
        let s = snippet(&long, false);
        assert_eq!(s.chars().count(), SNIPPET_CHARS);
        assert!(s.ends_with('…'));
        let short = "short text";
        assert_eq!(snippet(short, false), "short text");
        let words = "word ".repeat(100);
        let s = snippet(&words, false);
        assert!(s.chars().count() <= SNIPPET_CHARS);
        assert!(s.ends_with("word…") || s.ends_with("wor…") || s.ends_with('…'));
        assert!(!s.contains("  "));
    }

    #[test]
    fn decode_preview_end_to_end() {
        let s = decode_preview(b"PGRpdj5IZWxsbyA8Yj50aGVyZTwvYj48L2Rpdj4=", Some("base64"), Some("utf-8"), true);
        assert_eq!(s, "Hello there");
    }

    // ---- threading ----

    #[test]
    fn thread_key_rules() {
        let mut root = ParsedHeaders { message_id: Some("Root@X.com".into()), subject: "Plan".into(), ..Default::default() };
        let k_root = thread_key(&root, None);
        assert!(k_root.starts_with("t:") && k_root.len() == 18);
        let reply = ParsedHeaders {
            message_id: Some("r1@y.com".into()),
            in_reply_to: Some("<root@x.com>".into()),
            references: vec!["<root@x.com>".into()],
            ..Default::default()
        };
        assert_eq!(thread_key(&reply, None), k_root);
        let reply2 = ParsedHeaders {
            message_id: Some("r2@z.com".into()),
            in_reply_to: Some("r1@y.com".into()),
            references: vec!["root@x.com".into(), "r1@y.com".into()],
            ..Default::default()
        };
        assert_eq!(thread_key(&reply2, None), k_root);
        let only_irt = ParsedHeaders { in_reply_to: Some("root@x.com".into()), ..Default::default() };
        assert_eq!(thread_key(&only_irt, None), k_root);
        assert_eq!(thread_key(&reply2, Some(1_234_567_890_123)), "gm:1234567890123");
        // deterministic
        root.subject = "changed".into();
        assert_eq!(thread_key(&root, None), k_root);
    }

    #[test]
    fn thread_key_subject_fallback() {
        let a = ParsedHeaders {
            subject: "Lunch?".into(),
            from: Some(addr(None, "a@x.com")),
            to: vec![addr(None, "B@x.com")],
            ..Default::default()
        };
        let b = ParsedHeaders {
            subject: "RE: Re[2]: Fwd:  lunch?".into(),
            from: Some(addr(None, "b@x.com")),
            to: vec![addr(None, "a@x.com")],
            ..Default::default()
        };
        assert_eq!(thread_key(&a, None), thread_key(&b, None));
        let c = ParsedHeaders { subject: "Lunch?".into(), from: Some(addr(None, "c@x.com")), ..Default::default() };
        assert_ne!(thread_key(&a, None), thread_key(&c, None));
    }

    #[test]
    fn subject_normalization() {
        assert_eq!(normalize_subject("Re: RE: Fwd: Hello  World"), "hello world");
        assert_eq!(normalize_subject("AW: WG: Termin"), "termin");
        assert_eq!(normalize_subject("[rust-users] Re: Question"), "question");
        assert_eq!(normalize_subject("Re(3): x"), "x");
        assert_eq!(normalize_subject("Meeting: agenda"), "meeting: agenda");
        assert_eq!(normalize_subject("回复：你好"), "你好");
    }

    #[test]
    fn fnv_known_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a64(b"a"), 0xaf63dc4c8601ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x85944171f73967e8);
    }

    // ---- categorize ----

    fn cat(raw: &str) -> Category {
        categorize(&hdrs(raw))
    }

    #[test]
    fn categorize_people() {
        assert_eq!(cat("From: Jane Doe <jane@gmail.com>\r\nTo: me@x.com\r\nSubject: dinner\r\n\r\n"), Category::People);
        // role addresses alone are not notifications
        assert_eq!(cat("From: Acme Support <support@acme.com>\r\nSubject: Re: your ticket\r\nIn-Reply-To: <a@b>\r\n\r\n"), Category::People);
        assert_eq!(cat("From: info@smallbiz.com\r\nSubject: Quote\r\n\r\n"), Category::People);
        // a person with a List-Unsubscribe only (e.g. some corporate gateways) stays People
        assert_eq!(cat("From: Bob <bob@corp.com>\r\nList-Unsubscribe: <mailto:x@corp.com>\r\n\r\n"), Category::People);
        // Auto-Submitted: no
        assert_eq!(cat("From: bob@corp.com\r\nAuto-Submitted: no\r\n\r\n"), Category::People);
    }

    #[test]
    fn categorize_shipping_senders() {
        assert_eq!(cat("From: \"Amazon.com\" <shipment-tracking@amazon.com>\r\nSubject: Shipped\r\n\r\n"), Category::Notification);
        assert_eq!(cat("From: receipts@stripe.com\r\nSubject: Receipt\r\n\r\n"), Category::Notification);
        // a person whose name merely contains the word stays People
        assert_eq!(cat("From: Trackingham <trackingham@gmail.com>\r\n\r\n"), Category::People);
    }

    #[test]
    fn categorize_mailing_list_discussion_is_people() {
        let raw = "From: Alice Smith <alice@uni.edu>\r\nTo: rust-users@googlegroups.com\r\nSubject: Re: borrowck\r\n\
In-Reply-To: <x@y>\r\nReferences: <x@y>\r\nList-Id: <rust-users.googlegroups.com>\r\nList-Unsubscribe: <mailto:rust-users+unsubscribe@googlegroups.com>\r\n\
Precedence: list\r\nMailing-list: list rust-users@googlegroups.com\r\nX-Google-Group-Id: 123\r\n\r\n";
        assert_eq!(cat(raw), Category::People);
        let raw = "From: Bob <bob@example.org>\r\nSubject: [dev] proposal\r\nList-Id: Dev list <dev.lists.example.org>\r\n\
List-Unsubscribe: <https://lists.example.org/unsub>\r\nX-Mailman-Version: 2.1.29\r\nPrecedence: list\r\n\r\n";
        assert_eq!(cat(raw), Category::People);
    }

    #[test]
    fn categorize_newsletters() {
        let raw = "From: Acme News <news@acme.com>\r\nList-Unsubscribe: <https://acme.com/u>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\nX-Mailchimp-Id: x\r\nPrecedence: bulk\r\n\r\n";
        assert_eq!(cat(raw), Category::Newsletter);
        let raw = "From: Weekly Digest <hello@substack.com>\r\nList-Unsubscribe: <https://x/u>\r\nList-Id: <weekly.substack.com>\r\nX-Substack-Id: 1\r\n\r\n";
        assert_eq!(cat(raw), Category::Newsletter);
        let raw = "From: Shop <noreply@shop.com>\r\nList-Unsubscribe: <https://shop/u>\r\nFeedback-ID: 1:2:3\r\n\r\n";
        assert_eq!(cat(raw), Category::Newsletter);
        // Precedence bulk + ESP without unsubscribe
        let raw = "From: deals@store.com\r\nPrecedence: bulk\r\nX-SG-EID: abc\r\n\r\n";
        assert_eq!(cat(raw), Category::Newsletter);
    }

    #[test]
    fn categorize_notifications() {
        let raw = "From: GitHub <notifications@github.com>\r\nList-Id: org/repo <repo.org.github.com>\r\nList-Unsubscribe: <mailto:x@reply.github.com>\r\nPrecedence: list\r\nX-GitHub-Reason: mention\r\nIn-Reply-To: <a@b>\r\n\r\n";
        assert_eq!(cat(raw), Category::Notification);
        assert_eq!(cat("From: no-reply@accounts.google.com\r\nSubject: Security alert\r\n\r\n"), Category::Notification);
        assert_eq!(cat("From: Bank <alerts@bank.com>\r\n\r\n"), Category::Notification);
        assert_eq!(cat("From: Mail Delivery Subsystem <mailer-daemon@googlemail.com>\r\n\r\n"), Category::Notification);
        assert_eq!(cat("From: jane@x.com\r\nAuto-Submitted: auto-replied\r\n\r\n"), Category::Notification);
        assert_eq!(cat("From: Jira <jira@acme.atlassian.net>\r\nX-JIRA-FingerPrint: abc\r\n\r\n"), Category::Notification);
        assert_eq!(cat("From: noreply-12345@service.com\r\n\r\n"), Category::Notification);
        assert_eq!(cat("From: Store <receipts@store.com>\r\nX-SES-Outgoing: 1\r\n\r\n"), Category::Notification);
        assert_eq!(cat("From: Calendar <calendar-notification@google.com>\r\n\r\n"), Category::Notification);
    }

    #[test]
    fn categorize_raw_xmailer() {
        let raw = b"From: Bob <bob@shop.com>\r\nList-Unsubscribe: <https://x/u>\r\nX-Mailer: MailChimp Mailer - **CID123**\r\n\r\n";
        assert_eq!(categorize_raw(raw), Category::Newsletter);
    }

    #[test]
    fn categorize_modern_real_world_mail() {
        // Newsletter with only HTTP List-Unsubscribe (no X-ESP headers)
        assert_eq!(
            cat("From: Founder <hello@example.com>\r\nSubject: March product update\r\nList-Unsubscribe: <https://example.com/unsub/123>\r\n\r\n"),
            Category::Newsletter
        );
        // Substack / Beehiiv newsletter even without List-Id
        assert_eq!(
            cat("From: Stratechery <author@stratechery.substack.com>\r\nSubject: The state of chips\r\n\r\n"),
            Category::Newsletter
        );
        // Marketing subdomain + role address
        assert_eq!(
            cat("From: Acme <hello@mail.acme.com>\r\nSubject: Weekly digest: top stories\r\n\r\n"),
            Category::Newsletter
        );
        // Transactional billing/security without ESP headers
        assert_eq!(
            cat("From: Stripe <billing@stripe.com>\r\nSubject: Invoice #1042\r\n\r\n"),
            Category::Notification
        );
        assert_eq!(
            cat("From: Acme <team@acme.com>\r\nSubject: Your verification code is 482910\r\n\r\n"),
            Category::Notification
        );
        // Transactional receipt with List-Unsubscribe stays Notification
        assert_eq!(
            cat("From: Uber <noreply@uber.com>\r\nSubject: Your receipt from Uber\r\nList-Unsubscribe: <https://uber.com/u>\r\n\r\n"),
            Category::Notification
        );
        // Real human reply stays People even from a company domain
        assert_eq!(
            cat("From: Alice <alice@stripe.com>\r\nSubject: Re: Invoice question\r\nIn-Reply-To: <abc@x.com>\r\n\r\n"),
            Category::People
        );
    }

    #[test]
    fn extract_signature_html_and_plain() {
        let gmail = r#"<div>Hi there</div><div class="gmail_signature"><b>Alex Rivera</b><br>Design Lead</div>"#;
        assert_eq!(extract_signature(Some(gmail), None).as_deref(), Some("<b>Alex Rivera</b><br>Design Lead"));

        let plain = "Sounds good!\n\n-- \nAlex Rivera\nKestrel Works\n\nOn Mon, Jan 5, Maya wrote:\n> Hi";
        assert_eq!(extract_signature(None, Some(plain)).as_deref(), Some("Alex Rivera\nKestrel Works"));

        let ws = r#"<p>Hello</p><div class="ws-sig">-- <br>Best,<br>Alex</div>"#;
        assert_eq!(extract_signature(Some(ws), None).as_deref(), Some("Best,<br>Alex"));
    }

    // ---- building ----

    fn sample<'a>(
        from: &'a Address,
        to: &'a [Address],
        bcc: &'a [Address],
        refs: &'a [String],
        atts: &'a [(String, String, Vec<u8>)],
        html: Option<&'a str>,
    ) -> OutgoingMessage<'a> {
        OutgoingMessage {
            from,
            to,
            cc: &[],
            bcc,
            subject: "Grüße – Bericht",
            text: "Hallo,\nanbei der Bericht.\n.\nGruß",
            html,
            in_reply_to: Some("<parent@x.com>"),
            references: refs,
            attachments: atts,
            message_id_domain: "wireshock.com",
            date: 1_767_600_000_000,
        }
    }

    #[test]
    fn build_roundtrip_with_attachments() {
        let from = addr(Some("Jürgen"), "j@x.de");
        let to = vec![addr(Some("Ann"), "ann@y.com"), addr(None, "bob@y.com")];
        let bcc = vec![addr(None, "secret@z.com")];
        let refs = vec!["root@x.com".to_string()];
        let atts = vec![
            ("report.pdf".to_string(), "application/pdf".to_string(), b"%PDF-1.4\n\x00\x01\xff".to_vec()),
            ("übersicht.txt".to_string(), "text/plain".to_string(), b"a,b\n1,2\n".to_vec()),
        ];
        let m = sample(&from, &to, &bcc, &refs, &atts, Some("<p>Hallo</p>"));
        let (raw, mid) = build_message(&m);
        let s = String::from_utf8_lossy(&raw);
        assert!(mid.ends_with("@wireshock.com"));
        assert!(s.contains(&format!("Message-ID: <{mid}>")));
        assert!(!s.to_ascii_lowercase().contains("bcc"));
        assert!(!s.contains("secret@z.com"));
        assert!(s.contains("Date: Mon, 05 Jan 2026 08:00:00 +0000") || s.contains("Date: Mon, 5 Jan 2026 08:00:00 +0000"), "{s}");
        // every line ends with CRLF
        assert!(!s.replace("\r\n", "").contains('\n'));
        assert!(s.is_ascii());

        let p = parse_message(&raw);
        assert_eq!(p.headers.subject, "Grüße – Bericht");
        assert_eq!(p.headers.from, Some(from.clone()));
        assert_eq!(p.headers.to, to);
        assert_eq!(p.headers.message_id.as_deref(), Some(mid.as_str()));
        assert_eq!(p.headers.in_reply_to.as_deref(), Some("parent@x.com"));
        assert_eq!(p.headers.references, vec!["root@x.com".to_string(), "parent@x.com".to_string()]);
        assert_eq!(p.headers.date, Some(1_767_600_000_000));
        assert_eq!(p.text.as_deref().map(|t| t.replace("\r\n", "\n")).as_deref().map(str::trim_end), Some("Hallo,\nanbei der Bericht.\n.\nGruß"));
        assert!(p.html.as_deref().unwrap().contains("<p>Hallo</p>"));
        let ids: Vec<_> = p.attachments.iter().map(|a| (a.part_id.as_str(), a.filename.as_str(), a.mime_type.as_str())).collect();
        assert_eq!(ids, vec![("2", "report.pdf", "application/pdf"), ("3", "übersicht.txt", "text/plain")]);
        assert_eq!(extract_part(&raw, "2").unwrap().2, b"%PDF-1.4\n\x00\x01\xff");
        assert_eq!(extract_part(&raw, "3").unwrap().2, b"a,b\n1,2\n");
        assert_eq!(extract_part(&raw, "1.1").unwrap().1, "text/plain");
        assert_eq!(extract_part(&raw, "1.2").unwrap().1, "text/html");
    }

    #[test]
    fn build_text_only_and_determinism() {
        let from = addr(None, "a@x.com");
        let to = vec![addr(None, "b@y.com")];
        let m = sample(&from, &to, &[], &[], &[], None);
        let (raw1, mid1) = build_message(&m);
        let (raw2, mid2) = build_message(&m);
        assert_ne!(mid1, mid2); // counter differs
        let h1 = mid1.split('.').next().unwrap();
        let h2 = mid2.split('.').next().unwrap();
        assert_eq!(h1, h2); // hash part is deterministic
        let s = String::from_utf8_lossy(&raw1);
        assert!(s.contains("Content-Type: text/plain; charset=utf-8") || s.contains("Content-Type: text/plain; charset=\"utf-8\""), "{s}");
        assert!(!s.contains("multipart"));
        let p = parse_message(&raw2);
        assert!(p.html.is_none());
        assert!(p.attachments.is_empty());
        assert_eq!(p.headers.references, vec!["parent@x.com".to_string()]);
    }

    #[test]
    fn build_bcc_only_has_undisclosed() {
        let from = addr(None, "a@x.com");
        let bcc = vec![addr(None, "hidden@y.com")];
        let mut m = sample(&from, &[], &bcc, &[], &[], None);
        m.in_reply_to = None;
        m.message_id_domain = "";
        let (raw, mid) = build_message(&m);
        let s = String::from_utf8_lossy(&raw);
        assert!(s.contains("undisclosed-recipients"));
        assert!(!s.contains("hidden@y.com"));
        assert!(!s.contains("In-Reply-To"));
        assert!(mid.ends_with("@wireshock.local"));
    }

    #[test]
    fn crlf_normalization() {
        assert_eq!(crlf("a\nb\r\nc\rd\r"), "a\r\nb\r\nc\r\nd\r\n");
    }

    #[test]
    fn extract_signature_providers_and_isolation() {
        // Gmail multi-class & data-smartmail
        let gmail = r#"<div>Hi there</div><div dir="ltr" class="foo gmail_signature" data-smartmail="gmail_signature"><b>Alex Rivera</b><br>Acme Corp</div>"#;
        assert_eq!(
            extract_signature(Some(gmail), None).as_deref(),
            Some("<b>Alex Rivera</b><br>Acme Corp")
        );

        // Outlook Web / New Outlook with quoted reply below (#divRplyFwdMsg)
        let outlook = r#"<div>Sounds good!</div><div id="Signature"><div>Jordan Lee</div><div>VP Engineering</div></div><div id="divRplyFwdMsg"><div class="gmail_signature">Other Person</div></div>"#;
        assert_eq!(
            extract_signature(Some(outlook), None).as_deref(),
            Some("<div>Jordan Lee</div><div>VP Engineering</div>")
        );

        // Must NOT steal another sender's signature from inside a quoted reply!
        let reply_no_own_sig = r#"<div>Thanks!</div><div class="gmail_quote"><div class="gmail_signature">Colleague Name</div></div>"#;
        assert_eq!(extract_signature(Some(reply_no_own_sig), None), None);

        // Proton Mail user signature (ignoring promo block)
        let proton = r#"<div>Hello</div><div class="protonmail_signature_block"><div class="protonmail_signature_block-user">Sam Patel<br>Design</div><div class="protonmail_signature_block-proton">Sent with Proton Mail secure email.</div></div>"#;
        assert_eq!(
            extract_signature(Some(proton), None).as_deref(),
            Some("Sam Patel<br>Design")
        );

        // Thunderbird moz-signature with leading "-- <br>"
        let tb = r#"<p>Hi</p><div class="moz-signature">-- <br>Chris<br>Ops</div>"#;
        assert_eq!(extract_signature(Some(tb), None).as_deref(), Some("Chris<br>Ops"));

        // Skip default mobile boilerplate so scanning keeps looking
        let iphone = r#"<div>On my way</div><div id="ms-outlook-mobile-signature">Get Outlook for iOS</div>"#;
        assert_eq!(extract_signature(Some(iphone), None), None);
        assert_eq!(
            extract_signature(None, Some("Quick note\n\n-- \nSent from my iPhone\n")),
            None
        );

        // Plain-text RFC 3676 signature stops before quoted text
        let plain = "Hey,\nSounds great.\n\n-- \nTaylor\nCEO\n\n> -- \n> Someone Else\n";
        assert_eq!(extract_signature(None, Some(plain)).as_deref(), Some("Taylor\nCEO"));
    }

    #[test]
    fn signature_to_html_preserves_html_and_escapes_plain() {
        assert_eq!(signature_to_html("<b>Alex</b><br>Co"), "<b>Alex</b><br>Co");
        assert_eq!(signature_to_html("Alex & Co\n<Founder>"), "Alex &amp; Co<br>&lt;Founder&gt;");
        assert_eq!(signature_to_html("   "), "");
    }
}
