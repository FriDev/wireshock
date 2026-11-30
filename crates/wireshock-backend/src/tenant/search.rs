//! Search query parsing → SQLite FTS5 MATCH expression + SQL filters.
//!
//! Supported: free text (prefix-matched), `"exact phrase"`, `-exclude`,
//! `from:`, `to:` (also `cc:`), `subject:`, `has:attachment`, `is:unread`,
//! `is:read`, `is:pinned` (`is:starred`, `is:flagged`).

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ParsedQuery {
    /// FTS5 MATCH expression, `None` when only filters were given.
    pub fts: Option<String>,
    pub unread: Option<bool>,
    pub flagged: Option<bool>,
    pub has_attachment: Option<bool>,
}

fn tokenize(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in q.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(c);
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Quote a user term for FTS5. Returns `None` if nothing searchable remains.
fn fts_term(raw: &str, prefix: bool) -> Option<String> {
    let quoted = raw.starts_with('"');
    let inner: String = raw.trim_matches('"').replace('"', "");
    let words: Vec<&str> = inner
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return None;
    }
    let phrase = words.join(" ");
    if prefix && !quoted {
        Some(format!("\"{phrase}\"*"))
    } else {
        Some(format!("\"{phrase}\""))
    }
}

pub fn parse(q: &str) -> ParsedQuery {
    let mut out = ParsedQuery::default();
    let mut positive: Vec<String> = Vec::new();
    let mut negative: Vec<String> = Vec::new();

    for tok in tokenize(q) {
        let (neg, tok) = match tok.strip_prefix('-') {
            Some(rest) if !rest.is_empty() => (true, rest.to_string()),
            _ => (false, tok),
        };
        let lower = tok.to_lowercase();
        if let Some((op, val)) = lower.split_once(':').filter(|(op, _)| {
            matches!(*op, "from" | "to" | "cc" | "subject" | "has" | "is")
        }) {
            let raw_val = &tok[op.len() + 1..];
            match (op, val) {
                ("has", "attachment" | "attachments" | "file") => out.has_attachment = Some(!neg),
                ("is", "unread") => out.unread = Some(!neg),
                ("is", "read") => out.unread = Some(neg),
                ("is", "pinned" | "starred" | "flagged") => out.flagged = Some(!neg),
                ("from" | "to" | "cc" | "subject", _) => {
                    let col = match op {
                        "from" => "from_text",
                        "subject" => "subject",
                        _ => "to_text",
                    };
                    if let Some(t) = fts_term(raw_val, true) {
                        let expr = format!("{col} : {t}");
                        if neg { negative.push(expr) } else { positive.push(expr) }
                    }
                }
                _ => {
                    if let Some(t) = fts_term(&tok, true) {
                        if neg { negative.push(t) } else { positive.push(t) }
                    }
                }
            }
            continue;
        }
        if let Some(t) = fts_term(&tok, true) {
            if neg {
                negative.push(t)
            } else {
                positive.push(t)
            }
        }
    }

    if !positive.is_empty() {
        let mut expr = positive.join(" AND ");
        for n in negative {
            expr = format!("({expr}) NOT {n}");
        }
        out.fts = Some(expr);
    }
    out
}

/// Keep Gmail search syntax while translating WireShock's operator aliases.
pub fn gmail_query(q: &str) -> String {
    tokenize(q).into_iter().map(|token| {
        let (prefix, term) = token.strip_prefix('-').map_or(("", token.as_str()), |t| ("-", t));
        match term.to_ascii_lowercase().as_str() {
            "is:pinned" | "is:flagged" => format!("{prefix}is:starred"),
            "has:attachments" | "has:file" => format!("{prefix}has:attachment"),
            _ => token,
        }
    }).collect::<Vec<_>>().join(" ")
}

/// Compile user operators into trusted IMAP keys and separate string operands.
pub fn imap_terms(q: &str) -> Vec<(&'static str, String)> {
    tokenize(q).into_iter().filter_map(|token| {
        let (negated, term) = token.strip_prefix('-').map_or((false, token.as_str()), |t| (true, t));
        let lower = term.to_ascii_lowercase();
        let (key, value) = match lower.split_once(':') {
            Some(("is", "read" | "unread" | "pinned" | "starred" | "flagged"))
            | Some(("has", "attachment" | "attachments" | "file")) => return None,
            Some(("from", _)) => (if negated { "NOT FROM" } else { "FROM" }, &term[5..]),
            Some(("to", _)) => (if negated { "NOT TO" } else { "TO" }, &term[3..]),
            Some(("cc", _)) => (if negated { "NOT CC" } else { "CC" }, &term[3..]),
            Some(("subject", _)) => (if negated { "NOT SUBJECT" } else { "SUBJECT" }, &term[8..]),
            _ => (if negated { "NOT TEXT" } else { "TEXT" }, term),
        };
        let value = value.trim_matches('"').trim();
        (!value.is_empty()).then(|| (key, value.to_string()))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_text_prefix() {
        let p = parse("invoice march");
        assert_eq!(p.fts.as_deref(), Some("\"invoice\"* AND \"march\"*"));
    }

    #[test]
    fn operators() {
        let p = parse("from:alice@example.com subject:\"quarterly report\" is:unread has:attachment");
        assert_eq!(
            p.fts.as_deref(),
            Some("from_text : \"alice example com\"* AND subject : \"quarterly report\"")
        );
        assert_eq!(p.unread, Some(true));
        assert_eq!(p.has_attachment, Some(true));
        assert_eq!(p.flagged, None);
    }

    #[test]
    fn filters_only() {
        let p = parse("is:pinned");
        assert_eq!(p.fts, None);
        assert_eq!(p.flagged, Some(true));
        assert_eq!(parse("is:read").unread, Some(false));
        assert_eq!(parse("-is:unread").unread, Some(false));
    }

    #[test]
    fn negation_and_injection() {
        let p = parse("hello -world");
        assert_eq!(p.fts.as_deref(), Some("(\"hello\"*) NOT \"world\"*"));
        // FTS syntax characters are neutralised.
        let p = parse("a\" OR b* NEAR(");
        assert!(p.fts.unwrap().chars().filter(|c| *c == '"').count() % 2 == 0);
        // Only negative terms: ignored.
        assert_eq!(parse("-spam").fts, None);
        // Unknown operator falls back to text.
        assert_eq!(parse("foo:bar").fts.as_deref(), Some("\"foo bar\"*"));
    }

    #[test]
    fn gmail_search_preserves_native_operators_and_translates_aliases() {
        assert_eq!(
            gmail_query(r#"newer_than:2y subject:"Café booking" -is:pinned has:file"#),
            r#"newer_than:2y subject:"Café booking" -is:starred has:attachment"#,
        );
    }

    #[test]
    fn imap_search_preserves_values_and_exclusions() {
        assert_eq!(
            imap_terms(r#"from:alex@example.com -cc:team subject:"Café booking" receipt is:unread has:attachment"#),
            vec![
                ("FROM", "alex@example.com".to_string()),
                ("NOT CC", "team".to_string()),
                ("SUBJECT", "Café booking".to_string()),
                ("TEXT", "receipt".to_string()),
            ],
        );
        assert_eq!(parse("-has:attachment -is:pinned").has_attachment, Some(false));
        assert_eq!(parse("-has:attachment -is:pinned").flagged, Some(false));
    }

    #[test]
    fn to_maps_to_recipients() {
        assert_eq!(parse("to:bob").fts.as_deref(), Some("to_text : \"bob\"*"));
        assert_eq!(parse("cc:bob").fts.as_deref(), Some("to_text : \"bob\"*"));
    }
}
