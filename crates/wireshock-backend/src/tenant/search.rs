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
    pub pinned: bool,
    pub has_attachment: bool,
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
                ("has", "attachment" | "attachments" | "file") => out.has_attachment = true,
                ("is", "unread") => out.unread = Some(!neg),
                ("is", "read") => out.unread = Some(neg),
                ("is", "pinned" | "starred" | "flagged") => out.pinned = true,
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
        assert!(p.has_attachment);
        assert!(!p.pinned);
    }

    #[test]
    fn filters_only() {
        let p = parse("is:pinned");
        assert_eq!(p.fts, None);
        assert!(p.pinned);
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
    fn to_maps_to_recipients() {
        assert_eq!(parse("to:bob").fts.as_deref(), Some("to_text : \"bob\"*"));
        assert_eq!(parse("cc:bob").fts.as_deref(), Some("to_text : \"bob\"*"));
    }
}
