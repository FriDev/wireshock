//! Tenant SQLite schema (Durable Object storage / per-user file) and migrations.

use super::store::{SqlResult, Store};

pub const SCHEMA_VERSION: i64 = 8;

const V1: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT)",
    "CREATE TABLE IF NOT EXISTS accounts (
        id TEXT PRIMARY KEY,
        data TEXT NOT NULL,              -- Account JSON (status/sort/last_sync live in columns)
        creds TEXT,                      -- AES-256-GCM blob (base64), see crypto.rs
        status TEXT NOT NULL,            -- AccountStatus JSON
        seq INTEGER NOT NULL,
        sort_order INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        last_sync_at INTEGER
    )",
    "CREATE INDEX IF NOT EXISTS accounts_seq ON accounts(seq)",
    "CREATE TABLE IF NOT EXISTS account_sync (
        account_id TEXT PRIMARY KEY,
        last_list_at INTEGER NOT NULL DEFAULT 0,
        errors INTEGER NOT NULL DEFAULT 0,
        retry_at INTEGER NOT NULL DEFAULT 0,
        token TEXT,                      -- encrypted OAuth access token
        token_expires_at INTEGER NOT NULL DEFAULT 0
    )",
    "CREATE TABLE IF NOT EXISTS folders (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id TEXT NOT NULL,
        path TEXT NOT NULL,
        raw_path TEXT NOT NULL,
        name TEXT NOT NULL,
        delimiter TEXT,
        role TEXT NOT NULL,
        selectable INTEGER NOT NULL DEFAULT 1,
        unread INTEGER NOT NULL DEFAULT 0,
        total INTEGER NOT NULL DEFAULT 0,
        uid_validity INTEGER,
        uid_next INTEGER,
        highest_modseq INTEGER,
        synced_until INTEGER,
        initial_done INTEGER NOT NULL DEFAULT 0,
        oldest_reached INTEGER NOT NULL DEFAULT 0,
        last_synced_at INTEGER NOT NULL DEFAULT 0,
        seq INTEGER NOT NULL,
        UNIQUE(account_id, raw_path)
    )",
    "CREATE INDEX IF NOT EXISTS folders_seq ON folders(seq)",
    "CREATE TABLE IF NOT EXISTS messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id TEXT NOT NULL,
        folder_id INTEGER NOT NULL,
        uid INTEGER NOT NULL,            -- IMAP UID; POP3 local counter; <0 = pending move placeholder
        pop_uidl TEXT,
        thread_id TEXT NOT NULL,
        message_id_hdr TEXT,
        from_json TEXT NOT NULL,
        to_json TEXT NOT NULL,
        cc_json TEXT NOT NULL,
        subject TEXT NOT NULL,
        snippet TEXT NOT NULL,
        date INTEGER NOT NULL,
        seen INTEGER NOT NULL,
        flagged INTEGER NOT NULL,
        answered INTEGER NOT NULL,
        draft INTEGER NOT NULL,
        has_attachments INTEGER NOT NULL,
        category TEXT NOT NULL,
        size INTEGER NOT NULL,
        modseq INTEGER,
        on_demand INTEGER NOT NULL DEFAULT 0,   -- 0 = synced, 1 = older page, 2 = search hit, 3 = retained for tags
        pending_until INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        seq INTEGER NOT NULL,
        UNIQUE(folder_id, uid)
    )",
    "CREATE INDEX IF NOT EXISTS messages_folder_date ON messages(folder_id, date DESC)",
    "CREATE INDEX IF NOT EXISTS messages_seq ON messages(seq)",
    "CREATE INDEX IF NOT EXISTS messages_thread ON messages(account_id, thread_id)",
    "CREATE INDEX IF NOT EXISTS messages_msgid ON messages(account_id, message_id_hdr)",
    "CREATE INDEX IF NOT EXISTS messages_date ON messages(date DESC)",
    "CREATE TABLE IF NOT EXISTS bodies (
        message_id INTEGER PRIMARY KEY,
        detail TEXT NOT NULL,            -- MessageDetail JSON
        raw_size INTEGER NOT NULL,
        fetched_at INTEGER NOT NULL      -- last access (LRU)
    )",
    "CREATE INDEX IF NOT EXISTS bodies_lru ON bodies(fetched_at)",
    "CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
        subject, from_text, to_text, snippet, body,
        content='', contentless_delete=1, tokenize='unicode61 remove_diacritics 2'
    )",
    "CREATE TABLE IF NOT EXISTS tombstones (
        seq INTEGER PRIMARY KEY,
        kind TEXT NOT NULL,              -- account | folder | message
        ref TEXT NOT NULL,
        created_at INTEGER NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS ops (
        client_op_id TEXT PRIMARY KEY,
        result TEXT NOT NULL,
        created_at INTEGER NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS scheduled (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id TEXT NOT NULL,
        request TEXT NOT NULL,           -- ScheduledSend JSON (prebuilt MIME)
        send_at INTEGER NOT NULL,
        attempts INTEGER NOT NULL DEFAULT 0,
        last_error TEXT,
        created_at INTEGER NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS scheduled_due ON scheduled(send_at)",
    "CREATE TABLE IF NOT EXISTS push_subs (
        endpoint TEXT PRIMARY KEY,
        p256dh TEXT NOT NULL,
        auth TEXT NOT NULL,
        device TEXT,
        created_at INTEGER NOT NULL,
        failures INTEGER NOT NULL DEFAULT 0
    )",
    "INSERT OR IGNORE INTO meta (key, value) VALUES ('change_seq', '0')",
    "INSERT OR IGNORE INTO meta (key, value) VALUES ('tombstone_floor', '0')",
];

pub fn migrate(store: &Store) -> SqlResult<()> {
    store.exec("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT)", p![])?;
    let current = store.meta_i64("schema_version")?;
    if current >= SCHEMA_VERSION {
        return Ok(());
    }
    if current < 1 {
        for stmt in V1 {
            store.exec(stmt, p![])?;
        }
    }
    if current < 2 {
        store.exec(
            "CREATE TABLE IF NOT EXISTS assistant_reviews (
                id TEXT PRIMARY KEY,
                expires_at INTEGER NOT NULL,
                provider TEXT NOT NULL,
                action TEXT NOT NULL
            )",
            p![],
        )?;
        store.exec(
            "CREATE TABLE IF NOT EXISTS assistant_connections (
                provider TEXT PRIMARY KEY,
                token_hash TEXT NOT NULL,
                auth_generation INTEGER NOT NULL
            )",
            p![],
        )?;
    }
    if current < 3 {
        store.exec(
            "CREATE TABLE IF NOT EXISTS android_push (
                installation TEXT PRIMARY KEY,
                token TEXT NOT NULL,
                key TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            )",
            p![],
        )?;
    }
    if current < 4 {
        if store.count("SELECT COUNT(decision_due) AS n FROM messages WHERE 0", p![]).is_err() {
            store.exec("ALTER TABLE messages ADD COLUMN decision_due INTEGER NOT NULL DEFAULT 0", p![])?;
        }
        store.exec(
            "CREATE INDEX IF NOT EXISTS messages_decision_due ON messages(decision_due) WHERE decision_due > 0",
            p![],
        )?;
    }
    // Local tag builds reached version 6 before the snooze migration was merged.
    {
        for column in ["snoozed_until", "resurfaced_at"] {
            if store.count(&format!("SELECT COUNT({column}) AS n FROM messages WHERE 0"), p![]).is_err() {
                store.exec(&format!("ALTER TABLE messages ADD COLUMN {column} INTEGER"), p![])?;
            }
        }
        store.exec(
            "CREATE INDEX IF NOT EXISTS messages_snoozed_until ON messages(snoozed_until)
             WHERE snoozed_until IS NOT NULL",
            p![],
        )?;
    }
    if current < 6 {
        for (name, definition) in [("tag_ids", "TEXT NOT NULL DEFAULT '[]'"), ("tag_due", "INTEGER NOT NULL DEFAULT 0")] {
            if store.count(&format!("SELECT COUNT({name}) AS n FROM messages WHERE 0"), p![]).is_err() {
                store.exec(&format!("ALTER TABLE messages ADD COLUMN {name} {definition}"), p![])?;
            }
        }
        store.exec(
            "CREATE TABLE IF NOT EXISTS mail_tag_assignments (
                account_id TEXT NOT NULL,
                message_id_hdr TEXT NOT NULL,
                date INTEGER NOT NULL,
                tag_ids TEXT NOT NULL,
                PRIMARY KEY (account_id, message_id_hdr, date)
            )",
            p![],
        )?;
        store.exec("CREATE INDEX IF NOT EXISTS messages_tag_due ON messages(tag_due) WHERE tag_due > 0", p![])?;
    }
    if current < 7 && store.count("SELECT COUNT(decision_requested_at) AS n FROM messages WHERE 0", p![]).is_err() {
        store.exec("ALTER TABLE messages ADD COLUMN decision_requested_at INTEGER NOT NULL DEFAULT 0", p![])?;
    }
    if current < 8 && store.count("SELECT COUNT(result) AS n FROM assistant_reviews WHERE 0", p![]).is_err() {
        store.exec("ALTER TABLE assistant_reviews ADD COLUMN result TEXT", p![])?;
    }
    store.meta_set("schema_version", &SCHEMA_VERSION.to_string())
}
