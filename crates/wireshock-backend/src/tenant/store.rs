//! Typed access to the tenant SQLite database.
//!
//! Invariants:
//! * every insert/update of an account, folder or message stamps the row
//!   with a fresh, unique `seq` from `meta.change_seq`;
//! * every delete records a tombstone with its own unique `seq`;
//! * SQL calls are synchronous (DO SQL / rusqlite on the tenant's thread), so
//!   a sequence of calls with no `.await` in between is atomic with respect
//!   to other events.

use std::rc::Rc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use wireshock_types::*;

use crate::platform::{SqlValue as V, TenantSql};
use crate::sql::{decode, decode_all};
use crate::util::now_ms;

pub use crate::platform::SqlResult;

pub const MAX_IN: usize = 90;
const SENT_PLACEHOLDER_UID_BOUND: i64 = -(1 << 32);

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(",")
}

/// Hide folder copies of the same mail when its inbox copy has a reminder.
pub const NO_SNOOZED_COPY: &str = "NOT EXISTS (
    SELECT 1 FROM messages AS hidden
    WHERE hidden.snoozed_until IS NOT NULL AND hidden.account_id = messages.account_id
      AND hidden.message_id_hdr = messages.message_id_hdr
      AND hidden.folder_id IN (SELECT id FROM folders WHERE role = 'inbox')
)";

pub fn inbox_stream_filter(grouping: &InboxGrouping) -> (String, Vec<V>) {
    let keys = grouping.bundles().map(|group| V::Text(group.category.key())).collect::<Vec<_>>();
    if keys.is_empty() {
        ("1 = 1".into(), keys)
    } else {
        (format!("category NOT IN ({})", placeholders(keys.len())), keys)
    }
}

// ---------------------------------------------------------------------------
// Row types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct AccountRow {
    pub id: String,
    pub data: String,
    pub creds: Option<String>,
    pub status: String,
    pub seq: i64,
    pub sort_order: i64,
    pub created_at: i64,
    pub last_sync_at: Option<i64>,
}

impl AccountRow {
    pub fn status(&self) -> AccountStatus {
        serde_json::from_str(&self.status).unwrap_or(AccountStatus::Ok)
    }

    pub fn account(&self) -> Option<Account> {
        let mut a: Account = serde_json::from_str(&self.data).ok()?;
        a.status = self.status();
        a.sort_order = self.sort_order as i32;
        a.last_sync_at = self.last_sync_at;
        Some(a)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SyncStateRow {
    pub account_id: String,
    pub last_list_at: i64,
    pub errors: i64,
    pub retry_at: i64,
    pub token: Option<String>,
    pub token_expires_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FolderRow {
    pub id: i64,
    pub account_id: String,
    pub path: String,
    pub raw_path: String,
    pub name: String,
    pub delimiter: Option<String>,
    pub role: String,
    pub selectable: i64,
    pub unread: i64,
    pub total: i64,
    pub uid_validity: Option<i64>,
    pub uid_next: Option<i64>,
    pub highest_modseq: Option<i64>,
    pub synced_until: Option<i64>,
    pub initial_done: i64,
    pub oldest_reached: i64,
    pub last_synced_at: i64,
    pub seq: i64,
}

pub fn role_str(r: FolderRole) -> &'static str {
    match r {
        FolderRole::Inbox => "inbox",
        FolderRole::Sent => "sent",
        FolderRole::Drafts => "drafts",
        FolderRole::Archive => "archive",
        FolderRole::Trash => "trash",
        FolderRole::Spam => "spam",
        FolderRole::All => "all",
        FolderRole::Other => "other",
    }
}

pub fn parse_role(s: &str) -> FolderRole {
    serde_json::from_value(serde_json::Value::String(s.to_string())).unwrap_or(FolderRole::Other)
}

impl FolderRow {
    pub fn role(&self) -> FolderRole {
        parse_role(&self.role)
    }

    pub fn to_api(&self) -> Folder {
        Folder {
            id: self.id,
            account_id: self.account_id.clone(),
            path: self.path.clone(),
            name: self.name.clone(),
            delimiter: self.delimiter.clone(),
            role: self.role(),
            unread: self.unread.max(0) as u32,
            total: self.total.max(0) as u32,
            selectable: self.selectable != 0,
        }
    }

    /// Cache window: newest N messages per folder.
    pub fn cache_cap(&self) -> usize {
        match self.role() {
            FolderRole::Inbox | FolderRole::Sent | FolderRole::Archive | FolderRole::All => 1500,
            _ => 300,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MsgRow {
    pub id: i64,
    pub account_id: String,
    pub folder_id: i64,
    pub uid: i64,
    pub pop_uidl: Option<String>,
    pub thread_id: String,
    pub message_id_hdr: Option<String>,
    pub from_json: String,
    pub to_json: String,
    pub cc_json: String,
    pub subject: String,
    pub snippet: String,
    pub date: i64,
    pub seen: i64,
    pub flagged: i64,
    pub answered: i64,
    pub draft: i64,
    pub has_attachments: i64,
    pub category: String,
    pub size: i64,
    pub modseq: Option<i64>,
    pub on_demand: i64,
    pub pending_until: i64,
    pub created_at: i64,
    pub seq: i64,
    pub decision_due: i64,
    #[serde(default)]
    pub decision_requested_at: i64,
    #[serde(default)]
    pub snoozed_until: Option<i64>,
    #[serde(default)]
    pub resurfaced_at: Option<i64>,
    pub tag_due: i64,
    pub tag_ids: String,
}

impl MsgRow {
    pub fn flags(&self) -> Flags {
        Flags {
            seen: self.seen != 0,
            flagged: self.flagged != 0,
            answered: self.answered != 0,
            draft: self.draft != 0,
        }
    }

    pub fn from_addr(&self) -> Address {
        serde_json::from_str(&self.from_json).unwrap_or(Address {
            name: None,
            email: String::new(),
        })
    }

    pub fn to_addrs(&self) -> Vec<Address> {
        serde_json::from_str(&self.to_json).unwrap_or_default()
    }

    pub fn cc_addrs(&self) -> Vec<Address> {
        serde_json::from_str(&self.cc_json).unwrap_or_default()
    }

    pub fn category(&self) -> Category {
        Category::parse(&self.category).unwrap_or_default()
    }

    pub fn inbox_date(&self) -> i64 {
        self.resurfaced_at.unwrap_or(self.date)
    }

    // Negative entries keep an automatic decision from reapplying a manually removed tag.
    pub fn tag_values(&self) -> Vec<i64> {
        serde_json::from_str(&self.tag_ids).unwrap_or_default()
    }

    pub fn summary(&self) -> MessageSummary {
        MessageSummary {
            snoozed_until: self.snoozed_until,
            resurfaced_at: self.resurfaced_at,
            tag_ids: self.tag_values().into_iter().filter(|id| *id >= 0).map(|id| id as u32).collect(),
            search_only: self.on_demand >= 2,
            id: self.id,
            account_id: self.account_id.clone(),
            folder_id: self.folder_id,
            message_id_header: self.message_id_hdr.clone(),
            thread_id: self.thread_id.clone(),
            from: self.from_addr(),
            to: self.to_addrs(),
            cc: self.cc_addrs(),
            subject: self.subject.clone(),
            snippet: self.snippet.clone(),
            date: self.date,
            flags: self.flags(),
            has_attachments: self.has_attachments != 0,
            category: self.category(),
            size: self.size.max(0) as u32,
        }
    }
}

/// A message to insert (from a sync or an on-demand fetch).
#[derive(Debug, Clone)]
pub struct NewMsg {
    pub account_id: String,
    pub folder_id: i64,
    pub uid: i64,
    pub pop_uidl: Option<String>,
    pub thread_id: String,
    pub message_id_hdr: Option<String>,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: String,
    pub snippet: String,
    pub date: i64,
    pub flags: Flags,
    pub has_attachments: bool,
    pub category: Category,
    pub size: u32,
    pub modseq: Option<u64>,
    pub on_demand: bool,
}

fn addr_text(a: &Address) -> String {
    match &a.name {
        Some(n) => format!("{n} {}", a.email),
        None => a.email.clone(),
    }
}

fn addrs_text(list: &[Address]) -> String {
    list.iter().map(addr_text).collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, Deserialize)]
pub struct PushSubRow {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub device: Option<String>,
    pub created_at: i64,
    pub failures: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScheduledRow {
    pub id: i64,
    pub account_id: String,
    pub request: String,
    pub send_at: i64,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Store {
    pub sql: Rc<dyn TenantSql>,
}

#[derive(Deserialize)]
struct IdRow {
    id: i64,
}

#[derive(Deserialize)]
struct CountRow {
    n: i64,
}

impl Store {
    pub fn new(sql: Rc<dyn TenantSql>) -> Self {
        Self { sql }
    }

    pub fn exec(&self, q: &str, params: Vec<V>) -> SqlResult<()> {
        self.sql.execute(q, &params)
    }

    pub fn rows<T: DeserializeOwned>(&self, q: &str, params: Vec<V>) -> SqlResult<Vec<T>> {
        decode_all(self.sql.query(q, &params)?)
    }

    pub fn row<T: DeserializeOwned>(&self, q: &str, params: Vec<V>) -> SqlResult<Option<T>> {
        match self.sql.query(q, &params)?.into_iter().next() {
            Some(r) => Ok(Some(decode(r)?)),
            None => Ok(None),
        }
    }

    pub fn count(&self, q: &str, params: Vec<V>) -> SqlResult<i64> {
        Ok(self.row::<CountRow>(q, params)?.map(|r| r.n).unwrap_or(0))
    }

    // -- meta / sequence ----------------------------------------------------

    pub fn meta_get(&self, key: &str) -> SqlResult<Option<String>> {
        #[derive(Deserialize)]
        struct R {
            value: Option<String>,
        }
        Ok(self
            .row::<R>("SELECT value FROM meta WHERE key = ?", p![key])?
            .and_then(|r| r.value))
    }

    pub fn meta_set(&self, key: &str, value: &str) -> SqlResult<()> {
        self.exec(
            "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            p![key, value],
        )
    }

    pub fn meta_i64(&self, key: &str) -> SqlResult<i64> {
        // Tolerate values written as REAL text ("5.0").
        Ok(self
            .meta_get(key)?
            .and_then(|v| v.parse::<i64>().ok().or_else(|| v.parse::<f64>().ok().map(|f| f as i64)))
            .unwrap_or(0))
    }

    pub fn current_seq(&self) -> SqlResult<i64> {
        self.meta_i64("change_seq")
    }

    /// Reserve `n` consecutive sequence numbers; returns the first.
    pub fn alloc_seqs(&self, n: i64) -> SqlResult<i64> {
        #[derive(Deserialize)]
        struct R {
            v: i64,
        }
        let r = self.row::<R>(
            "UPDATE meta SET value = CAST(CAST(value AS INTEGER) + CAST(? AS INTEGER) AS TEXT) WHERE key = 'change_seq'
             RETURNING CAST(value AS INTEGER) AS v",
            p![n.max(1)],
        )?;
        Ok(r.map(|r| r.v - n.max(1) + 1).unwrap_or(1))
    }

    pub fn next_seq(&self) -> SqlResult<i64> {
        self.alloc_seqs(1)
    }

    pub fn tombstone(&self, kind: &str, r: &str) -> SqlResult<()> {
        let seq = self.next_seq()?;
        self.exec(
            "INSERT INTO tombstones (seq, kind, ref, created_at) VALUES (?, ?, ?, ?)",
            p![seq, kind, r, now_ms()],
        )
    }

    // -- settings -----------------------------------------------------------

    pub fn settings(&self) -> SqlResult<Settings> {
        Ok(self
            .meta_get("settings")?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default())
    }

    pub fn set_settings(&self, s: &Settings) -> SqlResult<()> {
        let seq = self.next_seq()?;
        self.exec(
            "INSERT INTO meta (key, value) VALUES ('settings', ?), ('settings_seq', ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            p![serde_json::to_string(s).unwrap_or_default(), seq.to_string()],
        )?;
        Ok(())
    }

    // -- sender category rules ------------------------------------------------

    pub fn sender_categories(&self) -> SqlResult<std::collections::HashMap<String, Category>> {
        let mut rules: std::collections::HashMap<String, Category> = self
            .meta_get("sender_categories")?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if !rules.is_empty() {
            let grouping = self.settings()?.inbox_grouping;
            rules.retain(|_, category| grouping.effective(*category) == *category);
        }
        Ok(rules)
    }

    pub fn sender_category(&self, email: &str) -> SqlResult<Option<Category>> {
        let key = email.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Ok(None);
        }
        Ok(self.sender_categories()?.get(&key).copied())
    }

    pub fn set_sender_category(&self, email: &str, cat: Category) -> SqlResult<()> {
        let key = email.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Ok(());
        }
        let mut map = self.sender_categories()?;
        map.insert(key, cat);
        self.meta_set("sender_categories", &serde_json::to_string(&map).unwrap_or_default())
    }

    pub fn set_category(&self, id: i64, cat: Category) -> SqlResult<bool> {
        let Some(m) = self.message(id)? else {
            return Ok(false);
        };
        let s = cat.key();
        if m.category == s {
            self.exec("UPDATE messages SET decision_due = -1 WHERE id = ?", p![id])?;
            return Ok(false);
        }
        let seq = self.next_seq()?;
        self.exec("UPDATE messages SET category = ?, seq = ?, decision_due = -1 WHERE id = ?", p![s, seq, id])?;
        Ok(true)
    }

    /// Update the category of all cached messages sent by `email`.
    pub fn set_sender_messages_category(&self, email: &str, cat: Category) -> SqlResult<u32> {
        let target = email.trim().to_ascii_lowercase();
        if target.is_empty() {
            return Ok(0);
        }
        let cat_s = cat.key();
        #[derive(Deserialize)]
        struct R {
            id: i64,
            from_json: String,
            category: String,
        }
        let rows = self.rows::<R>("SELECT id, from_json, category FROM messages", p![])?;
        let mut updated = 0u32;
        for r in rows {
            let Ok(from) = serde_json::from_str::<Address>(&r.from_json) else { continue };
            if from.email.trim().eq_ignore_ascii_case(&target) {
                if r.category != cat_s {
                    let seq = self.next_seq()?;
                    self.exec("UPDATE messages SET category = ?, seq = ?, decision_due = -1 WHERE id = ?", p![&cat_s, seq, r.id])?;
                    updated += 1;
                } else {
                    self.exec("UPDATE messages SET decision_due = -1 WHERE id = ?", p![r.id])?;
                }
            }
        }
        Ok(updated)
    }

    /// Re-classify cached messages using user sender overrides + updated heuristics.
    pub fn recategorize_all(&self) -> SqlResult<u32> {
        let overrides = self.sender_categories()?;
        #[derive(Deserialize)]
        struct R {
            id: i64,
            from_json: String,
            subject: String,
            category: String,
            detail: Option<String>,
        }
        let rows = self.rows::<R>(
            "SELECT m.id, m.from_json, m.subject, m.category, b.detail
             FROM messages m LEFT JOIN bodies b ON b.message_id = m.id
             WHERE m.on_demand < 2 AND m.decision_due >= 0",
            p![],
        )?;
        let mut updated = 0u32;
        for r in rows {
            let Ok(from) = serde_json::from_str::<Address>(&r.from_json) else { continue };
            let key = from.email.trim().to_ascii_lowercase();
            let next = if let Some(&ov) = overrides.get(&key) {
                ov
            } else {
                let unsub = r
                    .detail
                    .as_deref()
                    .and_then(|j| serde_json::from_str::<MessageDetail>(j).ok())
                    .and_then(|d| d.list_unsubscribe);
                wireshock_mail::mime::categorize_summary(&from, &r.subject, unsub.as_deref())
            };
            let next_s = next.key();
            if r.category != next_s {
                let seq = self.next_seq()?;
                self.exec("UPDATE messages SET category = ?, seq = ? WHERE id = ?", p![next_s, seq, r.id])?;
                updated += 1;
            }
        }
        Ok(updated)
    }

    /// Queue cached inbox mail, preserving manual and legacy assignments (-1).
    /// Model results written by the current classifier use -2 and can be queued again.
    pub fn queue_recategorization(&self, now: i64) -> SqlResult<u32> {
        #[derive(Deserialize)]
        struct Candidate {
            id: i64,
            from_json: String,
        }
        let overrides = self.sender_categories()?;
        let candidates = self.rows::<Candidate>(
            "SELECT id, from_json FROM messages WHERE on_demand < 2 AND decision_due <> -1
             AND folder_id IN (SELECT id FROM folders WHERE role = 'inbox')",
            p![],
        )?;
        let mut queued = 0;
        for row in candidates {
            let Ok(from) = serde_json::from_str::<Address>(&row.from_json) else { continue };
            if overrides.contains_key(&from.email.trim().to_ascii_lowercase()) {
                continue;
            }
            self.exec(
                "UPDATE messages SET decision_due = ?, decision_requested_at = MAX(?, decision_requested_at + 1)
                 WHERE id = ?",
                p![now, now, row.id],
            )?;
            queued += 1;
        }
        Ok(queued)
    }

    pub fn next_recategorization_at(&self) -> SqlResult<Option<i64>> {
        self.row::<IdRow>(
            "SELECT decision_due AS id FROM messages WHERE decision_due > 0 AND decision_requested_at > 0
             AND folder_id IN (SELECT id FROM folders WHERE role = 'inbox')
             ORDER BY decision_due LIMIT 1",
            p![],
        ).map(|row| row.map(|row| row.id))
    }

    // -- ops (idempotency) ----------------------------------------------------

    pub fn op_result(&self, id: &str) -> SqlResult<Option<String>> {
        #[derive(Deserialize)]
        struct R {
            result: String,
        }
        Ok(self
            .row::<R>("SELECT result FROM ops WHERE client_op_id = ?", p![id])?
            .map(|r| r.result))
    }

    pub fn put_op(&self, id: &str, result: &str) -> SqlResult<()> {
        self.exec(
            "INSERT OR REPLACE INTO ops (client_op_id, result, created_at) VALUES (?, ?, ?)",
            p![id, result, now_ms()],
        )
    }

    // -- accounts -------------------------------------------------------------

    pub fn account_rows(&self) -> SqlResult<Vec<AccountRow>> {
        self.rows("SELECT * FROM accounts ORDER BY sort_order, created_at", p![])
    }

    pub fn account_row(&self, id: &str) -> SqlResult<Option<AccountRow>> {
        self.row("SELECT * FROM accounts WHERE id = ?", p![id])
    }

    pub fn accounts(&self) -> SqlResult<Vec<Account>> {
        Ok(self.account_rows()?.iter().filter_map(AccountRow::account).collect())
    }

    pub fn insert_account(&self, a: &Account, creds: &str) -> SqlResult<()> {
        let seq = self.next_seq()?;
        self.exec(
            "INSERT INTO accounts (id, data, creds, status, seq, sort_order, created_at, last_sync_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, NULL)",
            p![
                &a.id,
                serde_json::to_string(a).unwrap_or_default(),
                creds,
                serde_json::to_string(&a.status).unwrap_or_default(),
                seq,
                a.sort_order,
                a.created_at
            ],
        )?;
        self.exec("INSERT OR IGNORE INTO account_sync (account_id) VALUES (?)", p![&a.id])
    }

    pub fn update_account(&self, a: &Account, creds: Option<&str>) -> SqlResult<()> {
        let seq = self.next_seq()?;
        self.exec(
            "UPDATE accounts SET data = ?, sort_order = ?, seq = ?, creds = COALESCE(?, creds) WHERE id = ?",
            p![serde_json::to_string(a).unwrap_or_default(), a.sort_order, seq, creds, &a.id],
        )
    }

    /// Replace the encrypted credentials without touching `seq` (token rotation).
    pub fn update_creds(&self, id: &str, creds: &str) -> SqlResult<()> {
        self.exec("UPDATE accounts SET creds = ? WHERE id = ?", p![creds, id])
    }

    /// Returns true when the status actually changed (row re-stamped).
    pub fn set_account_status(&self, id: &str, status: &AccountStatus) -> SqlResult<bool> {
        let json = serde_json::to_string(status).unwrap_or_default();
        let Some(row) = self.account_row(id)? else {
            return Ok(false);
        };
        if row.status == json {
            return Ok(false);
        }
        let seq = self.next_seq()?;
        self.exec("UPDATE accounts SET status = ?, seq = ? WHERE id = ?", p![json, seq, id])?;
        Ok(true)
    }

    pub fn set_last_sync(&self, id: &str, ts: i64, restamp: bool) -> SqlResult<()> {
        if restamp {
            let seq = self.next_seq()?;
            self.exec("UPDATE accounts SET last_sync_at = ?, seq = ? WHERE id = ?", p![ts, seq, id])
        } else {
            self.exec("UPDATE accounts SET last_sync_at = ? WHERE id = ?", p![ts, id])
        }
    }

    pub fn delete_account(&self, id: &str) -> SqlResult<()> {
        let folder_ids: Vec<i64> = self
            .rows::<IdRow>("SELECT id FROM folders WHERE account_id = ?", p![id])?
            .into_iter()
            .map(|r| r.id)
            .collect();
        for f in folder_ids {
            self.delete_folder(f)?;
        }
        self.exec("DELETE FROM accounts WHERE id = ?", p![id])?;
        self.exec("DELETE FROM account_sync WHERE account_id = ?", p![id])?;
        self.exec("DELETE FROM scheduled WHERE account_id = ?", p![id])?;
        self.exec("DELETE FROM mail_tag_assignments WHERE account_id = ?", p![id])?;
        self.tombstone("account", id)
    }

    pub fn sync_state(&self, id: &str) -> SqlResult<SyncStateRow> {
        Ok(self
            .row::<SyncStateRow>("SELECT * FROM account_sync WHERE account_id = ?", p![id])?
            .unwrap_or(SyncStateRow {
                account_id: id.to_string(),
                ..Default::default()
            }))
    }

    pub fn save_sync_state(&self, s: &SyncStateRow) -> SqlResult<()> {
        self.exec(
            "INSERT INTO account_sync (account_id, last_list_at, errors, retry_at, token, token_expires_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(account_id) DO UPDATE SET last_list_at = excluded.last_list_at,
               errors = excluded.errors, retry_at = excluded.retry_at, token = excluded.token,
               token_expires_at = excluded.token_expires_at",
            p![&s.account_id, s.last_list_at, s.errors, s.retry_at, s.token.clone(), s.token_expires_at],
        )
    }

    // -- folders --------------------------------------------------------------

    pub fn folders(&self, account_id: &str) -> SqlResult<Vec<FolderRow>> {
        self.rows("SELECT * FROM folders WHERE account_id = ? ORDER BY id", p![account_id])
    }

    pub fn folder(&self, id: i64) -> SqlResult<Option<FolderRow>> {
        self.row("SELECT * FROM folders WHERE id = ?", p![id])
    }

    pub fn folder_by_role(&self, account_id: &str, role: FolderRole) -> SqlResult<Option<FolderRow>> {
        self.row(
            "SELECT * FROM folders WHERE account_id = ? AND role = ? AND selectable = 1 ORDER BY id LIMIT 1",
            p![account_id, role_str(role)],
        )
    }

    /// Insert or update folder metadata from LIST; returns the folder id.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_folder(
        &self,
        account_id: &str,
        path: &str,
        raw_path: &str,
        name: &str,
        delimiter: Option<&str>,
        role: FolderRole,
        selectable: bool,
    ) -> SqlResult<i64> {
        let existing: Option<FolderRow> = self.row(
            "SELECT * FROM folders WHERE account_id = ? AND raw_path = ?",
            p![account_id, raw_path],
        )?;
        match existing {
            Some(f) => {
                let changed = f.path != path
                    || f.name != name
                    || f.delimiter.as_deref() != delimiter
                    || f.role != role_str(role)
                    || (f.selectable != 0) != selectable;
                if changed {
                    let seq = self.next_seq()?;
                    self.exec(
                        "UPDATE folders SET path = ?, name = ?, delimiter = ?, role = ?, selectable = ?, seq = ? WHERE id = ?",
                        p![path, name, delimiter, role_str(role), selectable, seq, f.id],
                    )?;
                }
                Ok(f.id)
            }
            None => {
                let seq = self.next_seq()?;
                let r = self.row::<IdRow>(
                    "INSERT INTO folders (account_id, path, raw_path, name, delimiter, role, selectable, seq)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
                    p![account_id, path, raw_path, name, delimiter, role_str(role), selectable, seq],
                )?;
                Ok(r.map(|r| r.id).unwrap_or(0))
            }
        }
    }

    /// Update server counters; re-stamps only when visible values change.
    pub fn set_folder_counts(&self, id: i64, unread: i64, total: i64) -> SqlResult<bool> {
        let Some(f) = self.folder(id)? else {
            return Ok(false);
        };
        if f.unread == unread && f.total == total {
            return Ok(false);
        }
        let seq = self.next_seq()?;
        self.exec(
            "UPDATE folders SET unread = ?, total = ?, seq = ? WHERE id = ?",
            p![unread.max(0), total.max(0), seq, id],
        )?;
        Ok(true)
    }

    pub fn adjust_folder_unread(&self, id: i64, delta: i64) -> SqlResult<()> {
        if delta == 0 {
            return Ok(());
        }
        let seq = self.next_seq()?;
        self.exec(
            "UPDATE folders SET unread = MAX(0, unread + ?), seq = ? WHERE id = ?",
            p![delta, seq, id],
        )
    }

    pub fn save_folder_sync(
        &self,
        id: i64,
        uid_validity: Option<i64>,
        uid_next: Option<i64>,
        highest_modseq: Option<i64>,
        initial_done: bool,
    ) -> SqlResult<()> {
        self.exec(
            "UPDATE folders SET uid_validity = ?, uid_next = ?, highest_modseq = ?, initial_done = ?,
             last_synced_at = ? WHERE id = ?",
            p![uid_validity, uid_next, highest_modseq, initial_done, now_ms(), id],
        )
    }

    pub fn touch_folder(&self, id: i64) -> SqlResult<()> {
        self.exec("UPDATE folders SET last_synced_at = ? WHERE id = ?", p![now_ms(), id])
    }

    pub fn set_oldest_reached(&self, id: i64, reached: bool) -> SqlResult<()> {
        self.exec("UPDATE folders SET oldest_reached = ? WHERE id = ?", p![reached, id])
    }

    /// Drop a folder's cached messages (UIDVALIDITY change) keeping the folder.
    pub fn reset_folder(&self, id: i64) -> SqlResult<()> {
        self.delete_messages_where("folder_id = ?", p![id])?;
        self.exec(
            "UPDATE folders SET uid_validity = NULL, uid_next = NULL, highest_modseq = NULL,
             initial_done = 0, oldest_reached = 0 WHERE id = ?",
            p![id],
        )
    }

    pub fn delete_folder(&self, id: i64) -> SqlResult<()> {
        self.delete_messages_where("folder_id = ?", p![id])?;
        self.exec("DELETE FROM folders WHERE id = ?", p![id])?;
        self.tombstone("folder", &id.to_string())
    }

    // -- messages -------------------------------------------------------------

    pub fn message(&self, id: i64) -> SqlResult<Option<MsgRow>> {
        self.row("SELECT * FROM messages WHERE id = ?", p![id])
    }

    pub fn messages_by_ids(&self, ids: &[i64]) -> SqlResult<Vec<MsgRow>> {
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(MAX_IN) {
            let q = format!("SELECT * FROM messages WHERE id IN ({})", placeholders(chunk.len()));
            out.extend(self.rows::<MsgRow>(&q, chunk.iter().map(|i| V::Integer(*i)).collect())?);
        }
        Ok(out)
    }

    /// Positive (server-confirmed) UIDs cached for a folder, ascending.
    pub fn folder_uids(&self, folder_id: i64) -> SqlResult<Vec<i64>> {
        #[derive(Deserialize)]
        struct R {
            uid: i64,
        }
        Ok(self
            .rows::<R>("SELECT uid FROM messages WHERE folder_id = ? AND uid > 0 ORDER BY uid", p![folder_id])?
            .into_iter()
            .map(|r| r.uid)
            .collect())
    }

    pub fn oldest_page_uid(&self, folder_id: i64) -> SqlResult<Option<i64>> {
        #[derive(Deserialize)]
        struct R { uid: i64 }
        Ok(self.row::<R>(
            "SELECT uid FROM messages WHERE folder_id = ? AND uid > 0 AND on_demand < 2 ORDER BY uid LIMIT 1",
            p![folder_id],
        )?.map(|r| r.uid))
    }

    pub fn message_by_uid(&self, folder_id: i64, uid: i64) -> SqlResult<Option<MsgRow>> {
        self.row("SELECT * FROM messages WHERE folder_id = ? AND uid = ?", p![folder_id, uid])
    }

    fn fts_insert(&self, id: i64, subject: &str, from: &str, to: &str, snippet: &str, body: &str) -> SqlResult<()> {
        self.exec(
            "INSERT INTO messages_fts (rowid, subject, from_text, to_text, snippet, body) VALUES (?, ?, ?, ?, ?, ?)",
            p![id, subject, from, to, snippet, body],
        )
    }

    fn fts_delete(&self, ids: &[i64]) -> SqlResult<()> {
        for chunk in ids.chunks(MAX_IN) {
            let q = format!("DELETE FROM messages_fts WHERE rowid IN ({})", placeholders(chunk.len()));
            self.exec(&q, chunk.iter().map(|i| V::Integer(*i)).collect())?;
        }
        Ok(())
    }

    /// Re-index a message including (cached) body text.
    pub fn fts_reindex(&self, m: &MsgRow, body: &str) -> SqlResult<()> {
        if m.on_demand != 0 {
            return Ok(());
        }
        self.fts_delete(&[m.id])?;
        let mut to = m.to_addrs();
        to.extend(m.cc_addrs());
        let body: String = body.chars().take(32 * 1024).collect();
        self.fts_insert(m.id, &m.subject, &addr_text(&m.from_addr()), &addrs_text(&to), &m.snippet, &body)
    }

    /// Insert a message; adopts a local placeholder (uid < 0) with the
    /// same Message-ID in the folder so client ids stay stable. Returns the
    /// message id and whether it was newly created.
    pub fn insert_message(&self, m: &NewMsg) -> SqlResult<(i64, bool)> {
        self.insert_synced_message(m, false, false)
    }

    /// Cache a delivered message while waiting for its provider UID.
    pub fn insert_sent_placeholder(&self, mut m: NewMsg, now: i64) -> SqlResult<Option<MsgRow>> {
        if self.row::<IdRow>(
            "SELECT id FROM messages WHERE folder_id = ? AND message_id_hdr = ? LIMIT 1",
            p![m.folder_id, m.message_id_hdr.clone()],
        )?.is_some() {
            return Ok(None);
        }
        // Keep these UIDs far below the -id values used by optimistic moves.
        m.uid = self.row::<IdRow>(
            "SELECT COALESCE(MIN(uid), ?) - 1 AS id FROM messages WHERE folder_id = ? AND uid < ?",
            p![SENT_PLACEHOLDER_UID_BOUND, m.folder_id, SENT_PLACEHOLDER_UID_BOUND],
        )?.map_or(SENT_PLACEHOLDER_UID_BOUND - 1, |row| row.id);
        let (id, _) = self.insert_message(&m)?;
        self.set_flags(id, m.flags, now)?;
        self.message(id)
    }

    pub fn insert_synced_message(&self, m: &NewMsg, decide: bool, auto_tag: bool) -> SqlResult<(i64, bool)> {
        self.insert_message_with_scope(m, i64::from(m.on_demand), decide, auto_tag)
    }

    /// Keep search hits available by ID without extending the paginated window.
    pub fn insert_search_hit(&self, m: &NewMsg) -> SqlResult<i64> {
        self.insert_message_with_scope(m, 2, false, false).map(|(id, _)| id)
    }

    fn insert_message_with_scope(&self, m: &NewMsg, scope: i64, decide: bool, auto_tag: bool) -> SqlResult<(i64, bool)> {
        if let Some(mid) = &m.message_id_hdr {
            let placeholder: Option<IdRow> = self.row(
                "SELECT id FROM messages WHERE folder_id = ? AND uid < 0 AND message_id_hdr = ? LIMIT 1",
                p![m.folder_id, mid],
            )?;
            if let Some(ph) = placeholder {
                let seq = self.next_seq()?;
                if self.folder(m.folder_id)?.is_some_and(|f| f.role() == FolderRole::Sent) {
                    self.exec(
                        "UPDATE messages SET uid = ?, modseq = ?, seq = ?, pending_until = 0,
                         thread_id = ?, date = ?, size = ? WHERE id = ?",
                        p![m.uid, m.modseq, seq, &m.thread_id, m.date, m.size, ph.id],
                    )?;
                } else {
                    self.exec(
                        "UPDATE messages SET uid = ?, modseq = ?, seq = ?, pending_until = 0 WHERE id = ?",
                        p![m.uid, m.modseq, seq, ph.id],
                    )?;
                }
                return Ok((ph.id, false));
            }
        }
        let tag_due = if auto_tag { now_ms() } else { 0 };
        let decision_due = if decide { now_ms() } else { 0 };
        if let Some(mut existing) = self.message_by_uid(m.folder_id, m.uid)? {
            if existing.on_demand >= 2 && scope < 2 {
                let seq = self.next_seq()?;
                self.exec(
                    "UPDATE messages SET on_demand = ?, snippet = ?, created_at = ?, seq = ?,
                     decision_due = CASE WHEN decision_due = 0 THEN ? ELSE decision_due END,
                     tag_due = ? WHERE id = ?",
                    p![scope, &m.snippet, now_ms(), seq, decision_due, tag_due, existing.id],
                )?;
                existing.on_demand = scope;
                existing.snippet = m.snippet.clone();
                let body = self.body(existing.id)?
                    .and_then(|json| serde_json::from_str::<wireshock_types::MessageDetail>(&json).ok())
                    .and_then(|detail| {
                        detail.text.or_else(|| detail.html.as_deref().map(|html| wireshock_mail::mime::snippet(html, true)))
                    })
                    .unwrap_or_default();
                self.fts_reindex(&existing, &body)?;
            } else if existing.on_demand == 2 && scope == 2 {
                self.exec("UPDATE messages SET created_at = ? WHERE id = ?", p![now_ms(), existing.id])?;
            }
            return Ok((existing.id, false));
        }
        #[derive(Deserialize)]
        struct StoredTags {
            tag_ids: String,
        }
        let tag_ids = match m.message_id_hdr.as_deref().filter(|mid| !mid.is_empty()) {
            Some(mid) => self.row::<StoredTags>(
                "SELECT tag_ids FROM mail_tag_assignments WHERE account_id = ? AND message_id_hdr = ? AND date = ?",
                p![&m.account_id, mid, m.date],
            )?.map(|tags| tags.tag_ids).unwrap_or_else(|| "[]".into()),
            None => "[]".into(),
        };
        let seq = self.next_seq()?;
        let r = self.row::<IdRow>(
            "INSERT INTO messages (account_id, folder_id, uid, pop_uidl, thread_id, message_id_hdr, from_json,
               to_json, cc_json, subject, snippet, date, seen, flagged, answered, draft, has_attachments,
               category, size, modseq, on_demand, created_at, seq, decision_due, tag_due, tag_ids)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
            p![
                &m.account_id,
                m.folder_id,
                m.uid,
                m.pop_uidl.clone(),
                &m.thread_id,
                m.message_id_hdr.clone(),
                serde_json::to_string(&m.from).unwrap_or_default(),
                serde_json::to_string(&m.to).unwrap_or_default(),
                serde_json::to_string(&m.cc).unwrap_or_default(),
                &m.subject,
                &m.snippet,
                m.date,
                m.flags.seen,
                m.flags.flagged,
                m.flags.answered,
                m.flags.draft,
                m.has_attachments,
                m.category.key(),
                m.size,
                m.modseq,
                scope,
                now_ms(),
                seq,
                decision_due,
                tag_due,
                tag_ids,
            ],
        )?;
        let id = r.map(|r| r.id).unwrap_or(0);
        if scope == 0 {
            let mut to = m.to.clone();
            to.extend(m.cc.iter().cloned());
            self.fts_insert(id, &m.subject, &addr_text(&m.from), &addrs_text(&to), &m.snippet, "")?;
        }
        Ok((id, true))
    }

    /// Apply server flags to a cached message; re-stamps only on change and
    /// leaves rows with a pending optimistic action alone.
    pub fn apply_server_flags(&self, folder_id: i64, uid: i64, f: Flags, modseq: Option<u64>) -> SqlResult<Option<i64>> {
        let Some(m) = self.message_by_uid(folder_id, uid)? else {
            return Ok(None);
        };
        if m.pending_until > now_ms() || m.flags() == f {
            if modseq.is_some() {
                self.exec("UPDATE messages SET modseq = ? WHERE id = ?", p![modseq, m.id])?;
            }
            return Ok(None);
        }
        let seq = self.next_seq()?;
        self.exec(
            "UPDATE messages SET seen = ?, flagged = ?, answered = ?, draft = ?, modseq = ?, seq = ? WHERE id = ?",
            p![f.seen, f.flagged, f.answered, f.draft, modseq, seq, m.id],
        )?;
        Ok(Some(m.id))
    }

    pub fn set_flags(&self, id: i64, f: Flags, pending_until: i64) -> SqlResult<()> {
        let seq = self.next_seq()?;
        self.exec(
            "UPDATE messages SET seen = ?, flagged = ?, answered = ?, draft = ?, pending_until = ?, seq = ?,
             on_demand = CASE WHEN ? AND flagged = 0 AND on_demand >= 2 THEN 1 ELSE on_demand END WHERE id = ?",
            p![f.seen, f.flagged, f.answered, f.draft, pending_until, seq, f.flagged, id],
        )
    }

    /// Optimistic move: re-home the row with a placeholder uid (-id) until the
    /// destination folder sync adopts it.
    pub fn move_local(&self, id: i64, folder_id: i64, pending_until: i64) -> SqlResult<()> {
        let seq = self.next_seq()?;
        self.exec(
            "UPDATE messages SET folder_id = ?, uid = -id, pending_until = ?, seq = ? WHERE id = ?",
            p![folder_id, pending_until, seq, id],
        )
    }

    /// Restore a row snapshot (revert of an optimistic action).
    pub fn restore_message(&self, m: &MsgRow) -> SqlResult<()> {
        let seq = self.next_seq()?;
        if self.message(m.id)?.is_some() {
            // Free the original (folder, uid) slot if something took it meanwhile.
            self.exec(
                "UPDATE messages SET folder_id = ?, uid = ?, seen = ?, flagged = ?, answered = ?, draft = ?,
                 pending_until = 0, seq = ?, on_demand = ? WHERE id = ?",
                p![m.folder_id, m.uid, m.seen, m.flagged, m.answered, m.draft, seq, m.on_demand, m.id],
            )?;
        } else {
            self.exec("DELETE FROM tombstones WHERE kind = 'message' AND ref = ?", p![m.id.to_string()])?;
            self.exec(
                "INSERT OR IGNORE INTO messages (id, account_id, folder_id, uid, pop_uidl, thread_id, message_id_hdr,
                   from_json, to_json, cc_json, subject, snippet, date, seen, flagged, answered, draft,
                   has_attachments, category, size, modseq, on_demand, pending_until, created_at, seq, decision_due,
                   decision_requested_at, snoozed_until, resurfaced_at, tag_due, tag_ids)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?, ?, ?, ?, ?)",
                p![
                    m.id,
                    &m.account_id,
                    m.folder_id,
                    m.uid,
                    m.pop_uidl.clone(),
                    &m.thread_id,
                    m.message_id_hdr.clone(),
                    &m.from_json,
                    &m.to_json,
                    &m.cc_json,
                    &m.subject,
                    &m.snippet,
                    m.date,
                    m.seen,
                    m.flagged,
                    m.answered,
                    m.draft,
                    m.has_attachments,
                    &m.category,
                    m.size,
                    m.modseq,
                    m.on_demand,
                    m.created_at,
                    seq,
                    m.decision_due,
                    m.decision_requested_at,
                    m.snoozed_until,
                    m.resurfaced_at,
                    m.tag_due,
                    &m.tag_ids,
                ],
            )?;
            self.fts_reindex(m, "")?;
        }
        Ok(())
    }

    pub fn clear_pending(&self, ids: &[i64]) -> SqlResult<()> {
        for chunk in ids.chunks(MAX_IN) {
            let q = format!("UPDATE messages SET pending_until = 0 WHERE id IN ({})", placeholders(chunk.len()));
            self.exec(&q, chunk.iter().map(|i| V::Integer(*i)).collect())?;
        }
        Ok(())
    }

    /// A draft can be cached under several UIDs on label-based providers.
    pub fn delete_replaced_draft(&self, old: &MsgRow) -> SqlResult<()> {
        self.delete_messages_where(
            "account_id = ? AND (id = ? OR message_id_hdr = ?)",
            p![
                &old.account_id,
                old.id,
                old.message_id_hdr.as_deref().filter(|mid| !mid.trim().is_empty())
            ],
        )?;
        Ok(())
    }

    pub fn delete_messages(&self, ids: &[i64]) -> SqlResult<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let start = self.alloc_seqs(ids.len() as i64)?;
        let now = now_ms();
        for chunk in ids.chunks(MAX_IN) {
            let ph = placeholders(chunk.len());
            let vals: Vec<V> = chunk.iter().map(|i| V::Integer(*i)).collect();
            self.exec(&format!("DELETE FROM messages WHERE id IN ({ph})"), vals.clone())?;
            self.exec(&format!("DELETE FROM bodies WHERE message_id IN ({ph})"), vals)?;
        }
        self.fts_delete(ids)?;
        for (i, id) in ids.iter().enumerate() {
            self.exec(
                "INSERT INTO tombstones (seq, kind, ref, created_at) VALUES (?, 'message', ?, ?)",
                p![start + i as i64, id.to_string(), now],
            )?;
        }
        Ok(())
    }

    pub fn delete_messages_where(&self, cond: &str, params: Vec<V>) -> SqlResult<usize> {
        let ids: Vec<i64> = self
            .rows::<IdRow>(&format!("SELECT id FROM messages WHERE {cond}"), params)?
            .into_iter()
            .map(|r| r.id)
            .collect();
        self.delete_messages(&ids)?;
        Ok(ids.len())
    }

    pub fn delete_uids(&self, folder_id: i64, uids: &[i64]) -> SqlResult<usize> {
        let mut n = 0;
        for chunk in uids.chunks(MAX_IN) {
            let mut params = vec![V::Integer(folder_id)];
            params.extend(chunk.iter().map(|u| V::Integer(*u)));
            n += self.delete_messages_where(
                &format!("folder_id = ? AND uid IN ({})", placeholders(chunk.len())),
                params,
            )?;
        }
        Ok(n)
    }

    /// Keep assignments consistent across folder copies and retain their identity
    /// when a move or cache rebuild replaces a message row.
    pub(super) fn write_message_tags(&self, row: &MsgRow, values: &[i64]) -> SqlResult<()> {
        let encoded = serde_json::json!(values).to_string();
        if let Some(mid) = row.message_id_hdr.as_deref().filter(|mid| !mid.is_empty()) {
            if values.is_empty() {
                self.exec(
                    "DELETE FROM mail_tag_assignments WHERE account_id = ? AND message_id_hdr = ? AND date = ?",
                    p![&row.account_id, mid, row.date],
                )?;
            } else {
                self.exec(
                    "INSERT INTO mail_tag_assignments (account_id, message_id_hdr, date, tag_ids) VALUES (?, ?, ?, ?)
                     ON CONFLICT (account_id, message_id_hdr, date) DO UPDATE SET tag_ids = excluded.tag_ids",
                    p![&row.account_id, mid, row.date, &encoded],
                )?;
            }
            let copies = self.rows::<IdRow>(
                "SELECT id FROM messages WHERE account_id = ? AND message_id_hdr = ? AND date = ? AND tag_ids <> ?",
                p![&row.account_id, mid, row.date, &encoded],
            )?;
            for copy in copies {
                let seq = self.next_seq()?;
                self.exec("UPDATE messages SET tag_ids = ?, seq = ? WHERE id = ?", p![&encoded, seq, copy.id])?;
            }
        } else if row.tag_ids != encoded {
            let seq = self.next_seq()?;
            self.exec("UPDATE messages SET tag_ids = ?, seq = ? WHERE id = ?", p![encoded, seq, row.id])?;
        }
        Ok(())
    }

    /// Enforce the per-folder cache window (keeps recent on-demand pages for a day).
    pub fn enforce_cap(&self, folder: &FolderRow) -> SqlResult<usize> {
        let cap = folder.cache_cap() as i64;
        let expired = "(id IN (SELECT id FROM messages WHERE folder_id = ? AND on_demand = 0 AND uid > 0 AND snoozed_until IS NULL
                           ORDER BY COALESCE(resurfaced_at, date) DESC, id DESC LIMIT -1 OFFSET ?)
                         OR (folder_id = ? AND on_demand IN (1, 2) AND created_at < ?
                             AND snoozed_until IS NULL AND (resurfaced_at IS NULL OR resurfaced_at < ?)))";
        let cutoff = now_ms() - 24 * 3600 * 1000;
        let params = p![folder.id, cap, folder.id, cutoff, cutoff];
        let tagged = "EXISTS (SELECT 1 FROM json_each(tag_ids) WHERE value >= 0)";
        // Retained summaries stay available in tag views without extending the
        // normal mailbox window or shifting the IMAP pagination boundary.
        for row in self.rows::<IdRow>(&format!("SELECT id FROM messages WHERE {expired} AND {tagged}"), params.clone())? {
            let seq = self.next_seq()?;
            self.exec("UPDATE messages SET on_demand = 3, seq = ? WHERE id = ?", p![seq, row.id])?;
        }
        let n = self.delete_messages_where(
            &format!("({expired} OR (folder_id = ? AND on_demand = 3 AND snoozed_until IS NULL)) AND NOT {tagged}"),
            [params, p![folder.id]].concat(),
        )?;
        Ok(n)
    }

    pub fn page(&self, cond: &str, params: Vec<V>, before: Option<i64>, limit: usize) -> SqlResult<Vec<MsgRow>> {
        self.page_where(&format!("({cond}) AND on_demand < 2"), params, before, limit)
    }

    pub fn tagged_page(&self, id: u32, before: Option<i64>, limit: usize) -> SqlResult<Vec<MsgRow>> {
        self.page_where("EXISTS (SELECT 1 FROM json_each(tag_ids) WHERE value = ?)", p![id], before, limit)
    }

    fn page_where(&self, cond: &str, mut params: Vec<V>, before: Option<i64>, limit: usize) -> SqlResult<Vec<MsgRow>> {
        let mut q = format!("SELECT * FROM messages WHERE ({cond})");
        if let Some(b) = before {
            q.push_str(" AND COALESCE(resurfaced_at, date) < ?");
            params.push(V::Integer(b));
        }
        q.push_str(" ORDER BY COALESCE(resurfaced_at, date) DESC, id DESC LIMIT ?");
        params.push(V::Integer(limit as i64));
        self.rows(&q, params)
    }

    // -- bodies ---------------------------------------------------------------

    pub fn body(&self, message_id: i64) -> SqlResult<Option<String>> {
        #[derive(Deserialize)]
        struct R {
            detail: String,
        }
        let r = self.row::<R>("SELECT detail FROM bodies WHERE message_id = ?", p![message_id])?;
        if r.is_some() {
            self.exec("UPDATE bodies SET fetched_at = ? WHERE message_id = ?", p![now_ms(), message_id])?;
        }
        Ok(r.map(|r| r.detail))
    }

    pub fn put_body(&self, message_id: i64, detail: &str, raw_size: usize) -> SqlResult<()> {
        self.exec(
            "INSERT OR REPLACE INTO bodies (message_id, detail, raw_size, fetched_at) VALUES (?, ?, ?, ?)",
            p![message_id, detail, raw_size.max(detail.len()), now_ms()],
        )
    }

    /// Bytes used by the body cache.
    pub fn body_cache_bytes(&self) -> SqlResult<i64> {
        self.count("SELECT COALESCE(SUM(raw_size), 0) AS n FROM bodies", p![])
    }

    /// LRU eviction down to `cap_bytes`.
    pub fn evict_bodies(&self, cap_bytes: i64) -> SqlResult<()> {
        let total = self.count("SELECT COALESCE(SUM(raw_size), 0) AS n FROM bodies", p![])?;
        if total <= cap_bytes {
            return Ok(());
        }
        #[derive(Deserialize)]
        struct R {
            message_id: i64,
            raw_size: i64,
        }
        let mut excess = total - cap_bytes * 9 / 10;
        let rows = self.rows::<R>("SELECT message_id, raw_size FROM bodies ORDER BY fetched_at LIMIT 500", p![])?;
        for r in rows {
            if excess <= 0 {
                break;
            }
            self.exec("DELETE FROM bodies WHERE message_id = ?", p![r.message_id])?;
            excess -= r.raw_size;
        }
        Ok(())
    }

    // -- changes feed -----------------------------------------------------------

    /// Authoritative per-account conversation counts for Smart Inbox categories
    /// (unpinned People / Notifications / Newsletters) and Pinned (non-trash/spam).
    pub fn inbox_counts(&self) -> SqlResult<InboxCounts> {
        #[derive(Deserialize)]
        struct InboxRow {
            account_id: String,
            thread_id: String,
            category: String,
            seen: i64,
            flagged: i64,
        }
        #[derive(Deserialize)]
        struct PinnedRow {
            account_id: String,
            thread_id: String,
            seen: i64,
        }
        let mut by_acc: std::collections::BTreeMap<String, AccountInboxCounts> =
            std::collections::BTreeMap::new();

        let grouping = self.settings()?.inbox_grouping;
        let inbox_rows = self.rows::<InboxRow>(
            "SELECT account_id, thread_id, category, seen, flagged
             FROM messages
             WHERE on_demand < 2 AND snoozed_until IS NULL
               AND folder_id IN (SELECT id FROM folders WHERE role = 'inbox')
             ORDER BY COALESCE(resurfaced_at, date) DESC, id DESC",
            p![],
        )?;
        // (account_id, thread_id) -> (latest_category, any_unread, any_flagged)
        let mut threads: std::collections::HashMap<(String, String), (Category, bool, bool)> =
            std::collections::HashMap::new();
        for r in inbox_rows {
            let unread = r.seen == 0;
            let flagged = r.flagged != 0;
            let cat = grouping.effective(Category::parse(&r.category).unwrap_or_default());
            threads
                .entry((r.account_id, r.thread_id))
                .and_modify(|e| {
                    e.1 |= unread;
                    e.2 |= flagged;
                })
                .or_insert((cat, unread, flagged));
        }
        for ((acc, _), (cat, unread, flagged)) in threads {
            if flagged {
                continue;
            }
            let entry = by_acc
                .entry(acc.clone())
                .or_insert_with(|| AccountInboxCounts {
                    account_id: acc,
                    ..Default::default()
                });
            let bucket = entry.bucket_mut(cat);
            bucket.total += 1;
            if unread {
                bucket.unread += 1;
            }
        }

        let pinned_rows = self.rows::<PinnedRow>(
            &format!("SELECT account_id, thread_id, seen
             FROM messages
             WHERE on_demand < 2 AND snoozed_until IS NULL
               AND flagged = 1
               AND folder_id NOT IN (SELECT id FROM folders WHERE role IN ('trash', 'spam'))
               AND {NO_SNOOZED_COPY}"),
            p![],
        )?;
        let mut pinned_threads: std::collections::HashMap<(String, String), bool> =
            std::collections::HashMap::new();
        for r in pinned_rows {
            let unread = r.seen == 0;
            pinned_threads
                .entry((r.account_id, r.thread_id))
                .and_modify(|u| *u |= unread)
                .or_insert(unread);
        }
        for ((acc, _), unread) in pinned_threads {
            let entry = by_acc
                .entry(acc.clone())
                .or_insert_with(|| AccountInboxCounts {
                    account_id: acc,
                    ..Default::default()
                });
            entry.pinned.total += 1;
            if unread {
                entry.pinned.unread += 1;
            }
        }

        #[derive(Deserialize)]
        struct SnoozedUnread {
            folder_id: i64,
            n: u32,
        }
        let snoozed_unread = self.rows::<SnoozedUnread>(
            "SELECT folder_id, COUNT(*) AS n FROM messages
             WHERE snoozed_until IS NOT NULL AND seen = 0
               AND folder_id IN (SELECT id FROM folders WHERE role = 'inbox')
             GROUP BY folder_id",
            p![],
        )?.into_iter().map(|row| (row.folder_id, row.n)).collect();
        Ok(InboxCounts {
            accounts: by_acc.into_values().collect(),
            snoozed_unread,
        })
    }

    /// Lightweight initial bootstrap (`GET /api/changes?since=0&bootstrap=1`):
    /// returns all accounts, folders, settings, the current cursor, and a
    /// category-balanced initial window: newest `limit` People inbox messages,
    /// newest `bundle_cap` Notifications & Newsletters for category previews,
    /// and up to 20 pinned messages. Older mail loads incrementally via `/api/messages`.
    pub fn bootstrap_changes(&self, limit: usize) -> SqlResult<Changes> {
        let current = self.current_seq()?;
        let accounts = self.accounts()?;
        let folders: Vec<Folder> = self
            .rows::<FolderRow>("SELECT * FROM folders ORDER BY id", p![])?
            .into_iter()
            .map(|f| f.to_api())
            .collect();
        let settings = self.settings()?;
        let bundle_cap = (limit / 2).clamp(6, 12);
        let (filter, params) = inbox_stream_filter(&settings.inbox_grouping);
        let inbox = "snoozed_until IS NULL AND folder_id IN (SELECT id FROM folders WHERE role = 'inbox')";
        let mut rows = self.page(&format!("{inbox} AND {filter}"), params, None, limit)?;
        for group in settings.inbox_grouping.bundles() {
            rows.extend(self.page(
                &format!("{inbox} AND category = ?"),
                p![group.category.key()], None, bundle_cap,
            )?);
        }
        let pinned_msgs = self.rows::<MsgRow>(
            &format!("SELECT * FROM messages
             WHERE on_demand < 2 AND flagged = 1 AND snoozed_until IS NULL
               AND folder_id NOT IN (SELECT id FROM folders WHERE role IN ('trash', 'spam'))
               AND {NO_SNOOZED_COPY}
             ORDER BY COALESCE(resurfaced_at, date) DESC, id DESC LIMIT 20"),
            p![],
        )?;
        let cap = rows.len() + pinned_msgs.len();
        let mut seen = std::collections::HashSet::with_capacity(cap);
        let mut messages = Vec::with_capacity(cap);
        for m in rows.into_iter().chain(pinned_msgs) {
            if seen.insert(m.id) {
                messages.push(m.summary());
            }
        }
        Ok(Changes {
            cursor: current,
            more: false,
            reset: false,
            accounts,
            folders,
            messages,
            deleted_accounts: vec![],
            deleted_folders: vec![],
            deleted_messages: vec![],
            settings: Some(settings),
            inbox_counts: Some(self.inbox_counts()?),
        })
    }

    pub fn changes(&self, since: i64, limit: usize) -> SqlResult<Changes> {
        let current = self.current_seq()?;
        let floor = self.meta_i64("tombstone_floor")?;
        let settings_seq = self.meta_i64("settings_seq")?;
        let settings = if since > 0 && settings_seq > since {
            Some(self.settings()?)
        } else {
            None
        };
        let mut out = Changes {
            cursor: current,
            more: false,
            reset: false,
            accounts: vec![],
            folders: vec![],
            messages: vec![],
            deleted_accounts: vec![],
            deleted_folders: vec![],
            deleted_messages: vec![],
            settings,
            inbox_counts: None,
        };
        if since < 0 || since > current || (since > 0 && since < floor) {
            out.reset = true;
            out.cursor = 0;
            return Ok(out);
        }
        let lim = limit as i64 + 1;

        enum Item {
            A(AccountRow),
            F(FolderRow),
            M(MsgRow),
            T(String, String),
        }
        let mut items: Vec<(i64, Item)> = Vec::new();
        for a in self.rows::<AccountRow>("SELECT * FROM accounts WHERE seq > ? ORDER BY seq LIMIT ?", p![since, lim])? {
            items.push((a.seq, Item::A(a)));
        }
        for f in self.rows::<FolderRow>("SELECT * FROM folders WHERE seq > ? ORDER BY seq LIMIT ?", p![since, lim])? {
            items.push((f.seq, Item::F(f)));
        }
        for m in self.rows::<MsgRow>("SELECT * FROM messages WHERE seq > ? ORDER BY seq LIMIT ?", p![since, lim])? {
            items.push((m.seq, Item::M(m)));
        }
        if since > 0 {
            #[derive(Deserialize)]
            struct T {
                seq: i64,
                kind: String,
                r#ref: String,
            }
            for t in self.rows::<T>("SELECT seq, kind, ref FROM tombstones WHERE seq > ? ORDER BY seq LIMIT ?", p![since, lim])? {
                items.push((t.seq, Item::T(t.kind, t.r#ref)));
            }
        }
        items.sort_by_key(|(s, _)| *s);
        if items.len() > limit {
            items.truncate(limit);
            out.more = true;
            out.cursor = items.last().map(|(s, _)| *s).unwrap_or(current);
        }
        for (_, item) in items {
            match item {
                Item::A(a) => {
                    if let Some(acc) = a.account() {
                        out.accounts.push(acc)
                    }
                }
                Item::F(f) => out.folders.push(f.to_api()),
                Item::M(m) => out.messages.push(m.summary()),
                Item::T(kind, r) => match kind.as_str() {
                    "account" => out.deleted_accounts.push(r),
                    "folder" => {
                        if let Ok(id) = r.parse() {
                            out.deleted_folders.push(id)
                        }
                    }
                    _ => {
                        if let Ok(id) = r.parse() {
                            out.deleted_messages.push(id)
                        }
                    }
                },
            }
        }
        if !out.more {
            out.inbox_counts = Some(self.inbox_counts()?);
        }
        Ok(out)
    }

    /// Periodic housekeeping: idempotency keys (7 d), tombstones (30 d).
    pub fn prune(&self) -> SqlResult<()> {
        let now = now_ms();
        self.exec("DELETE FROM ops WHERE created_at < ?", p![now - 7 * 24 * 3600 * 1000])?;
        #[derive(Deserialize)]
        struct R {
            s: Option<i64>,
        }
        let cutoff = now - 30 * 24 * 3600 * 1000;
        let max_pruned = self
            .row::<R>("SELECT MAX(seq) AS s FROM tombstones WHERE created_at < ?", p![cutoff])?
            .and_then(|r| r.s);
        if let Some(s) = max_pruned {
            self.exec("DELETE FROM tombstones WHERE seq <= ?", p![s])?;
            self.meta_set("tombstone_floor", &s.to_string())?;
        }
        Ok(())
    }

    // -- push subscriptions -----------------------------------------------------

    pub fn push_subs(&self) -> SqlResult<Vec<PushSubRow>> {
        self.rows("SELECT * FROM push_subs", p![])
    }

    pub fn has_push_subs(&self) -> SqlResult<bool> {
        Ok(self.count("SELECT (EXISTS(SELECT 1 FROM push_subs)
            OR EXISTS(SELECT 1 FROM android_push WHERE updated_at >= ?)) AS n",
            p![crate::android_push::AndroidPush::active_since()])? > 0)
    }

    pub fn android_push_subs(&self, installation: Option<&str>) -> SqlResult<Vec<crate::android_push::Subscription>> {
        self.rows("SELECT token, key FROM android_push WHERE updated_at >= ?
            AND (? IS NULL OR installation = ?) ORDER BY updated_at DESC LIMIT 20",
            p![crate::android_push::AndroidPush::active_since(), installation, installation])
    }

    pub fn register_android_push(&self, sub: &crate::android_push::Registration) -> SqlResult<()> {
        self.exec(
            "INSERT INTO android_push (installation, token, key, updated_at) VALUES (?, ?, ?, ?)
             ON CONFLICT(installation) DO UPDATE SET token = excluded.token, key = excluded.key,
             updated_at = excluded.updated_at",
            p![&sub.installation, &sub.token, &sub.key, now_ms()],
        )?;
        self.exec("DELETE FROM android_push WHERE installation NOT IN
            (SELECT installation FROM android_push ORDER BY updated_at DESC, installation LIMIT 20)", p![])
    }

    pub fn delete_android_push_token(&self, token: &str, key: &str) -> SqlResult<()> {
        self.exec("DELETE FROM android_push WHERE token = ? AND key = ?", p![token, key])
    }

    pub fn delete_android_push_installation(&self, installation: &str) -> SqlResult<()> {
        self.exec("DELETE FROM android_push WHERE installation = ?", p![installation])
    }

    pub fn upsert_push_sub(&self, s: &PushSubscription) -> SqlResult<()> {
        self.exec(
            "INSERT INTO push_subs (endpoint, p256dh, auth, device, created_at, failures) VALUES (?, ?, ?, ?, ?, 0)
             ON CONFLICT(endpoint) DO UPDATE SET p256dh = excluded.p256dh, auth = excluded.auth,
               device = excluded.device, failures = 0",
            p![&s.endpoint, &s.keys.p256dh, &s.keys.auth, s.device.clone(), now_ms()],
        )
    }

    pub fn delete_push_sub(&self, endpoint: &str) -> SqlResult<()> {
        self.exec("DELETE FROM push_subs WHERE endpoint = ?", p![endpoint])
    }

    pub fn push_sub_failed(&self, endpoint: &str) -> SqlResult<()> {
        self.exec("UPDATE push_subs SET failures = failures + 1 WHERE endpoint = ?", p![endpoint])?;
        self.exec("DELETE FROM push_subs WHERE endpoint = ? AND failures >= 20", p![endpoint])
    }

    pub fn push_sub_ok(&self, endpoint: &str) -> SqlResult<()> {
        self.exec("UPDATE push_subs SET failures = 0 WHERE endpoint = ? AND failures > 0", p![endpoint])
    }

    // -- scheduled sends ----------------------------------------------------------

    pub fn insert_scheduled(&self, account_id: &str, request: &str, send_at: i64) -> SqlResult<()> {
        self.exec(
            "INSERT INTO scheduled (account_id, request, send_at, created_at) VALUES (?, ?, ?, ?)",
            p![account_id, request, send_at, now_ms()],
        )
    }

    pub fn due_scheduled(&self, now: i64) -> SqlResult<Vec<ScheduledRow>> {
        self.rows(
            "SELECT * FROM scheduled WHERE send_at <= ? AND attempts < 6 ORDER BY send_at LIMIT 20",
            p![now],
        )
    }

    pub fn next_scheduled_at(&self) -> SqlResult<Option<i64>> {
        #[derive(Deserialize)]
        struct R {
            t: Option<i64>,
        }
        Ok(self
            .row::<R>("SELECT MIN(send_at) AS t FROM scheduled WHERE attempts < 6", p![])?
            .and_then(|r| r.t))
    }

    pub fn delete_scheduled(&self, id: i64) -> SqlResult<()> {
        self.exec("DELETE FROM scheduled WHERE id = ?", p![id])
    }

    pub fn scheduled_failed(&self, id: i64, error: &str, retry_at: i64) -> SqlResult<()> {
        self.exec(
            "UPDATE scheduled SET attempts = attempts + 1, last_error = ?, send_at = ? WHERE id = ?",
            p![error, retry_at, id],
        )
    }

    pub fn set_snooze(&self, ids: &[i64], until: Option<i64>, now: i64) -> SqlResult<()> {
        let seq = self.alloc_seqs(ids.len() as i64)?;
        let ids = serde_json::to_string(ids).expect("message ids serialize");
        self.exec(
            "UPDATE messages SET snoozed_until = ?1, seq = ?2 + requested.key,
                 resurfaced_at = CASE WHEN ?1 IS NULL AND snoozed_until IS NOT NULL
                                     AND folder_id IN (SELECT id FROM folders WHERE role = 'inbox')
                                     THEN MAX(date, ?3 - requested.key) ELSE resurfaced_at END
             FROM json_each(?4) AS requested
             WHERE messages.id = requested.value",
            p![until, seq, now, ids],
        )
    }

    pub fn next_snooze_at(&self) -> SqlResult<Option<i64>> {
        #[derive(Deserialize)]
        struct Due {
            snoozed_until: i64,
        }
        Ok(self.row::<Due>(
            "SELECT snoozed_until FROM messages WHERE snoozed_until IS NOT NULL ORDER BY snoozed_until LIMIT 1",
            p![],
        )?.map(|row| row.snoozed_until))
    }

    pub fn release_snoozes(&self, now: i64) -> SqlResult<Vec<MsgRow>> {
        // Each returned message needs a distinct change sequence for cursor pagination.
        let due = self.rows::<IdRow>(
            "SELECT id FROM messages WHERE snoozed_until <= ? ORDER BY snoozed_until, id LIMIT 20",
            p![now],
        )?;
        if due.is_empty() {
            return Ok(Vec::new());
        }
        let seq = self.alloc_seqs(due.len() as i64)?;
        let ids = due.into_iter().map(|row| row.id).collect::<Vec<_>>();
        let ids = serde_json::to_string(&ids).expect("message ids serialize");
        self.rows(
            "UPDATE messages
             SET snoozed_until = NULL, seq = ? + requested.key,
                 resurfaced_at = CASE WHEN folder_id IN (SELECT id FROM folders WHERE role = 'inbox')
                                     THEN MAX(date, ? - requested.key) ELSE resurfaced_at END
             FROM json_each(?) AS requested
             WHERE messages.id = requested.value AND snoozed_until <= ?
             RETURNING *",
            p![seq, now, ids, now],
        )
    }

    pub fn unread_inbox_total(&self) -> SqlResult<u32> {
        Ok(self
            .count("SELECT COALESCE(SUM(MAX(0, unread - (
                SELECT COUNT(*) FROM messages WHERE folder_id = folders.id
                AND snoozed_until IS NOT NULL AND seen = 0
            ))), 0) AS n FROM folders WHERE role = 'inbox'", p![])?
            .max(0) as u32)
    }

    pub fn wipe(&self) -> SqlResult<()> {
        for t in [
            "messages_fts", "bodies", "messages", "folders", "accounts", "account_sync", "tombstones", "ops",
            "scheduled", "push_subs", "android_push", "assistant_reviews", "assistant_connections", "mail_tag_assignments",
        ] {
            self.exec(&format!("DELETE FROM {t}"), p![])?;
        }
        self.exec("DELETE FROM meta WHERE key NOT IN ('schema_version')", p![])?;
        self.exec("INSERT OR IGNORE INTO meta (key, value) VALUES ('change_seq', '0')", p![])?;
        self.exec("INSERT OR IGNORE INTO meta (key, value) VALUES ('tombstone_floor', '0')", p![])
    }
}
