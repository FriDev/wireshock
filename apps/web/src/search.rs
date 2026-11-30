//! Search query parsing (`from:`, `to:`, `subject:`, `has:attachment`,
//! `is:unread`, `is:pinned`) and local matching over cached summaries.
use wireshock_types::MessageSummary;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Query {
    pub words: Vec<String>,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub subject: Vec<String>,
    pub has_attachment: bool,
    pub unread: bool,
    pub pinned: bool,
}

fn tokens(q: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    for c in q.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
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

pub fn parse(q: &str) -> Query {
    let mut r = Query::default();
    for t in tokens(q) {
        let lower = t.to_lowercase();
        if let Some((k, v)) = lower.split_once(':') {
            match (k, v) {
                ("from", v) if !v.is_empty() => r.from.push(v.into()),
                ("to", v) if !v.is_empty() => r.to.push(v.into()),
                ("subject", v) if !v.is_empty() => r.subject.push(v.into()),
                ("has", "attachment" | "attachments" | "file") => r.has_attachment = true,
                ("is", "unread") => r.unread = true,
                ("is", "pinned" | "starred" | "flagged") => r.pinned = true,
                _ => r.words.push(lower),
            }
        } else {
            r.words.push(lower);
        }
    }
    r
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.from.is_empty() && self.to.is_empty() && self.subject.is_empty() && !self.has_attachment && !self.unread && !self.pinned
    }

    pub fn matches(&self, m: &MessageSummary) -> bool {
        if self.unread && m.flags.seen {
            return false;
        }
        if self.pinned && !m.flags.flagged {
            return false;
        }
        if self.has_attachment && !m.has_attachments {
            return false;
        }
        let from = || format!("{} {}", m.from.name.as_deref().unwrap_or(""), m.from.email).to_lowercase();
        if !self.from.is_empty() {
            let f = from();
            if !self.from.iter().all(|x| f.contains(x)) {
                return false;
            }
        }
        if !self.to.is_empty() {
            let t: String = m.to.iter().chain(m.cc.iter()).map(|a| format!("{} {} ", a.name.as_deref().unwrap_or(""), a.email)).collect::<String>().to_lowercase();
            if !self.to.iter().all(|x| t.contains(x)) {
                return false;
            }
        }
        let subj = m.subject.to_lowercase();
        if !self.subject.iter().all(|x| subj.contains(x)) {
            return false;
        }
        if !self.words.is_empty() {
            let hay = format!("{} {} {}", subj, from(), m.snippet.to_lowercase());
            if !self.words.iter().all(|w| hay.contains(w)) {
                return false;
            }
        }
        true
    }
}
