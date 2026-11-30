//! rusqlite implementations of the core SQL traits.
//!
//! * [`TenantDb`]: one file per user (`<data>/tenants/<user_id>.db`), owned
//!   by that user's tenant thread — synchronous like Durable Object SQL.
//! * [`GlobalDb`]: `<data>/global.db`, shared behind a mutex. Statements are
//!   tiny (sessions, users…), so they run inline on the caller's thread.

use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, OpenFlags};
use wireshock_backend::platform::{GlobalSql, JsonRow, SqlError, SqlResult, SqlValue, TenantSql};

fn err(e: rusqlite::Error) -> SqlError {
    SqlError(e.to_string())
}

/// Open (or create) a database file with the pragmas we rely on.
pub fn open(path: &Path) -> SqlResult<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(err)?;
    conn.busy_timeout(std::time::Duration::from_secs(10)).map_err(err)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;",
    )
    .map_err(err)?;
    conn.set_prepared_statement_cache_capacity(128);
    Ok(conn)
}

fn bind(params: &[SqlValue]) -> Vec<Value> {
    params
        .iter()
        .map(|p| match p {
            SqlValue::Null => Value::Null,
            SqlValue::Integer(i) => Value::Integer(*i),
            SqlValue::Real(f) => Value::Real(*f),
            SqlValue::Text(s) => Value::Text(s.clone()),
        })
        .collect()
}

fn to_json(v: ValueRef<'_>) -> serde_json::Value {
    match v {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(i) => serde_json::Value::from(i),
        ValueRef::Real(f) => serde_json::Value::from(f),
        ValueRef::Text(t) | ValueRef::Blob(t) => serde_json::Value::String(String::from_utf8_lossy(t).into_owned()),
    }
}

pub fn query(conn: &Connection, sql: &str, params: &[SqlValue]) -> SqlResult<Vec<JsonRow>> {
    let mut stmt = conn.prepare_cached(sql).map_err(err)?;
    let names: Vec<String> = stmt.column_names().into_iter().map(str::to_string).collect();
    let mut rows = stmt.query(rusqlite::params_from_iter(bind(params))).map_err(err)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().map_err(err)? {
        let mut obj = JsonRow::new();
        for (i, n) in names.iter().enumerate() {
            obj.insert(n.clone(), to_json(r.get_ref(i).map_err(err)?));
        }
        out.push(obj);
    }
    Ok(out)
}

pub fn execute(conn: &Connection, sql: &str, params: &[SqlValue]) -> SqlResult<()> {
    let mut stmt = conn.prepare_cached(sql).map_err(err)?;
    // `execute` rejects statements that return rows (e.g. RETURNING); step
    // through them instead.
    if stmt.column_count() > 0 {
        let mut rows = stmt.query(rusqlite::params_from_iter(bind(params))).map_err(err)?;
        while rows.next().map_err(err)?.is_some() {}
    } else {
        stmt.execute(rusqlite::params_from_iter(bind(params))).map_err(err)?;
    }
    Ok(())
}

/// A tenant's database (owned by its tenant thread).
pub struct TenantDb(pub Connection);

impl TenantSql for TenantDb {
    fn query(&self, sql: &str, params: &[SqlValue]) -> SqlResult<Vec<JsonRow>> {
        query(&self.0, sql, params)
    }
    fn execute(&self, sql: &str, params: &[SqlValue]) -> SqlResult<()> {
        execute(&self.0, sql, params)
    }
}

/// The shared global database.
#[derive(Clone)]
pub struct GlobalDb(pub Arc<Mutex<Connection>>);

impl GlobalDb {
    pub fn open(path: &Path) -> SqlResult<Self> {
        Ok(Self(Arc::new(Mutex::new(open(path)?))))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[async_trait(?Send)]
impl GlobalSql for GlobalDb {
    async fn query(&self, sql: &str, params: &[SqlValue]) -> SqlResult<Vec<JsonRow>> {
        query(&self.lock(), sql, params)
    }
    async fn execute(&self, sql: &str, params: &[SqlValue]) -> SqlResult<()> {
        execute(&self.lock(), sql, params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_returning() {
        let c = Connection::open_in_memory().unwrap();
        let db = TenantDb(c);
        db.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)", &[]).unwrap();
        db.execute("INSERT INTO t (name) VALUES (?)", &[SqlValue::Text("a".into())]).unwrap();
        let r = db.query("INSERT INTO t (name) VALUES (?) RETURNING id", &[SqlValue::Null]).unwrap();
        assert_eq!(r[0]["id"], serde_json::json!(2));
        db.execute("DELETE FROM t WHERE id = ? RETURNING id", &[SqlValue::Integer(1)]).unwrap();
        let rows = db.query("SELECT * FROM t", &[]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], serde_json::Value::Null);
    }

    #[test]
    fn fts5_contentless_delete_available() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE VIRTUAL TABLE f USING fts5(a, content='', contentless_delete=1)").unwrap();
    }

    #[test]
    fn store_sender_category_recategorize_and_settings_sync() {
        use std::rc::Rc;
        use wireshock_backend::tenant::{schema, store::{NewMsg, Store}};
        use wireshock_types::*;

        let c = Connection::open_in_memory().unwrap();
        let store = Store::new(Rc::new(TenantDb(c)));
        schema::migrate(&store).unwrap();
        let fid = store
            .upsert_folder("acc_1", "INBOX", "INBOX", "Inbox", Some("/"), FolderRole::Inbox, true)
            .unwrap();
        let (m1, _) = store
            .insert_message(&NewMsg {
                account_id: "acc_1".into(),
                folder_id: fid,
                uid: 1,
                pop_uidl: None,
                thread_id: "t:1".into(),
                message_id_hdr: Some("1@ex".into()),
                from: Address { name: Some("Stripe".into()), email: "billing@stripe.com".into() },
                to: vec![],
                cc: vec![],
                subject: "Invoice #42".into(),
                snippet: "Your invoice".into(),
                date: 1000,
                flags: Flags::default(),
                has_attachments: false,
                category: Category::People, // stale mis-classification
                size: 100,
                modseq: None,
                on_demand: false,
            })
            .unwrap();
        let (m2, _) = store
            .insert_message(&NewMsg {
                account_id: "acc_1".into(),
                folder_id: fid,
                uid: 2,
                pop_uidl: None,
                thread_id: "t:2".into(),
                message_id_hdr: Some("2@ex".into()),
                from: Address { name: Some("Alice".into()), email: "alice@example.com".into() },
                to: vec![],
                cc: vec![],
                subject: "Hello".into(),
                snippet: "Hi".into(),
                date: 2000,
                flags: Flags::default(),
                has_attachments: false,
                category: Category::People,
                size: 100,
                modseq: None,
                on_demand: false,
            })
            .unwrap();

        // Recategorize fixes billing@stripe.com -> Notification.
        let updated = store.recategorize_all().unwrap();
        assert_eq!(updated, 1);
        assert_eq!(store.message(m1).unwrap().unwrap().category(), Category::Notification);
        assert_eq!(store.message(m2).unwrap().unwrap().category(), Category::People);

        // User override for sender persists across recategorize_all.
        store.set_sender_category("billing@stripe.com", Category::People).unwrap();
        store.set_sender_messages_category("billing@stripe.com", Category::People).unwrap();
        assert_eq!(store.message(m1).unwrap().unwrap().category(), Category::People);
        assert_eq!(store.recategorize_all().unwrap(), 0);
        assert_eq!(store.message(m1).unwrap().unwrap().category(), Category::People);

        // Settings update appears in incremental changes feed.
        let before = store.current_seq().unwrap();
        let mut s = Settings::default();
        s.theme = Theme::Dark;
        store.set_settings(&s).unwrap();
        let ch = store.changes(before, 100).unwrap();
        assert_eq!(ch.settings, Some(s));
    }
}
