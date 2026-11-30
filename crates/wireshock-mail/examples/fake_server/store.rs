//! In-memory mailbox store shared by all IMAP and SMTP sessions.

use crate::mime::{self, Part};
use std::sync::{Arc, Mutex};

pub type Shared = Arc<Mutex<Store>>;

pub const USER: &str = "test@example.com";
pub const PASS: &str = "test";

#[derive(Debug, Clone)]
pub struct Message {
    pub uid: u32,
    pub flags: Vec<String>,
    /// INTERNALDATE, unix seconds.
    pub internal_date: i64,
    pub raw: Vec<u8>,
    pub modseq: u64,
    pub mime: Part,
}

impl Message {
    pub fn has_flag(&self, f: &str) -> bool {
        self.flags.iter().any(|x| x.eq_ignore_ascii_case(f))
    }

    /// Returns true when the flag set changed.
    pub fn set_flag(&mut self, f: &str, on: bool) -> bool {
        let has = self.has_flag(f);
        if on && !has {
            self.flags.push(f.to_string());
            true
        } else if !on && has {
            self.flags.retain(|x| !x.eq_ignore_ascii_case(f));
            true
        } else {
            false
        }
    }
}

#[derive(Debug)]
pub struct Folder {
    pub name: String,
    pub special_use: Option<&'static str>,
    pub uid_validity: u32,
    pub uid_next: u32,
    pub highest_modseq: u64,
    pub messages: Vec<Message>,
}

impl Folder {
    pub fn unseen(&self) -> usize {
        self.messages.iter().filter(|m| !m.has_flag("\\Seen")).count()
    }
}

#[derive(Debug, Default)]
pub struct Store {
    pub folders: Vec<Folder>,
    pub modseq: u64,
    next_validity: u32,
}

/// INBOX is case-insensitive; everything else is matched exactly.
pub fn norm(name: &str) -> String {
    let name = name.trim_end_matches('/');
    if name.eq_ignore_ascii_case("INBOX") {
        "INBOX".into()
    } else {
        name.to_string()
    }
}

impl Store {
    pub fn new() -> Self {
        Store {
            folders: Vec::new(),
            modseq: 1,
            next_validity: 1_700_000_001,
        }
    }

    pub fn create(&mut self, name: &str, special_use: Option<&'static str>) -> bool {
        let name = norm(name);
        if name.is_empty() || self.folder(&name).is_some() {
            return false;
        }
        let uv = self.next_validity;
        self.next_validity += 1;
        self.folders.push(Folder {
            name,
            special_use,
            uid_validity: uv,
            uid_next: 1,
            highest_modseq: self.modseq,
            messages: Vec::new(),
        });
        true
    }

    pub fn folder(&self, name: &str) -> Option<&Folder> {
        let n = norm(name);
        self.folders.iter().find(|f| f.name == n)
    }

    pub fn folder_mut(&mut self, name: &str) -> Option<&mut Folder> {
        let n = norm(name);
        self.folders.iter_mut().find(|f| f.name == n)
    }

    pub fn next_modseq(&mut self) -> u64 {
        self.modseq += 1;
        self.modseq
    }

    /// Append a message; returns (uidvalidity, uid).
    pub fn append(&mut self, folder: &str, flags: &[String], date: i64, raw: Vec<u8>) -> Option<(u32, u32)> {
        let modseq = self.next_modseq();
        let f = self.folder_mut(folder)?;
        let uid = f.uid_next;
        f.uid_next += 1;
        f.highest_modseq = modseq;
        let mut fl: Vec<String> = Vec::new();
        for x in flags {
            if !x.eq_ignore_ascii_case("\\Recent") && !fl.iter().any(|y| y.eq_ignore_ascii_case(x)) {
                fl.push(x.clone());
            }
        }
        let mime = mime::parse(&raw);
        f.messages.push(Message {
            uid,
            flags: fl,
            internal_date: date,
            raw,
            modseq,
            mime,
        });
        Some((f.uid_validity, uid))
    }
}
