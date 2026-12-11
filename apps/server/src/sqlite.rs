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
    let names: Vec<String> = stmt.column_names().map(str::to_string).collect();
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
    #[tokio::test(flavor = "current_thread")]
    async fn verified_email_retires_the_previous_auth_generation() {
        use std::rc::Rc;
        use wireshock_backend::db::Db;

        let db = Db::new(Rc::new(GlobalDb(Arc::new(Mutex::new(Connection::open_in_memory().unwrap())))));
        db.migrate().await.unwrap();
        let user = db.create_user("user@example.com", None, None, false, None, false).await.unwrap();
        db.insert_session("unverified", &user.id, None, user.auth_generation).await.unwrap();
        assert!(db.session_is_active("unverified", &user.id).await);

        let verified = db.existing_user_for_verified_email(&user.email, None, None).await.unwrap().unwrap();
        assert_eq!(verified.auth_generation, user.auth_generation + 1);
        assert!(!db.session_is_active("unverified", &user.id).await);
        db.insert_session("stale-request", &user.id, None, user.auth_generation).await.unwrap();
        assert!(!db.session_is_active("stale-request", &user.id).await);
        db.insert_session("verified", &verified.id, None, verified.auth_generation).await.unwrap();
        assert!(db.session_is_active("verified", &user.id).await);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn email_codes_only_accept_the_latest_challenge_and_enforce_attempt_budget() {
        use std::rc::Rc;
        use wireshock_backend::db::{Db, EmailCodeOutcome, EMAIL_CODE_MAX_ATTEMPTS};

        let db = Db::new(Rc::new(GlobalDb(Arc::new(Mutex::new(Connection::open_in_memory().unwrap())))));
        db.migrate().await.unwrap();
        let email = "user@example.com";
        db.insert_magic_link("older", email, "old-code", None).await.unwrap();
        db.insert_magic_link("latest", email, "new-code", None).await.unwrap();
        assert!(matches!(db.verify_email_code(email, "new-code").await.unwrap(), EmailCodeOutcome::Ok { .. }));
        assert_eq!(db.verify_email_code(email, "old-code").await.unwrap(), EmailCodeOutcome::Expired);

        db.insert_magic_link("third", email, "fresh-code", None).await.unwrap();
        for _ in 1..EMAIL_CODE_MAX_ATTEMPTS {
            assert_eq!(db.verify_email_code(email, "wrong").await.unwrap(), EmailCodeOutcome::Wrong);
        }
        assert_eq!(db.verify_email_code(email, "wrong").await.unwrap(), EmailCodeOutcome::TooManyAttempts);
        assert_eq!(db.verify_email_code(email, "fresh-code").await.unwrap(), EmailCodeOutcome::TooManyAttempts);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn android_codes_expire_and_only_the_matching_verifier_can_redeem_once() {
        use std::rc::Rc;
        use wireshock_backend::db::{Db, OAuthStateRow};
        use wireshock_backend::util::now_ms;

        let db = Db::new(Rc::new(GlobalDb(Arc::new(Mutex::new(Connection::open_in_memory().unwrap())))));
        db.migrate().await.unwrap();
        let now = now_ms();
        let grant = OAuthStateRow {
            state: "active".into(), kind: "android_code".into(),
            user_id: Some("user".into()), account_id: None, verifier: "s256".into(), nonce: None,
            created_at: now, expires_at: now + 60_000, invite: None,
        };
        db.insert_oauth_state(&grant).await.unwrap();
        assert!(db.take_android_code("active", "other").await.unwrap().is_none());
        assert!(db.take_android_code("active", "s256").await.unwrap().is_some());
        assert!(db.take_android_code("active", "s256").await.unwrap().is_none());

        let expired = OAuthStateRow { state: "expired".into(), expires_at: now - 1, ..grant };
        db.insert_oauth_state(&expired).await.unwrap();
        assert!(db.take_android_code("expired", "s256").await.unwrap().is_none());
    }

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
    fn restores_snooze_columns_for_version_six_workspace_databases() {
        use std::rc::Rc;
        use wireshock_backend::tenant::{schema, store::Store};

        let store = Store::new(Rc::new(TenantDb(Connection::open_in_memory().unwrap())));
        schema::migrate(&store).unwrap();
        store.exec("DROP INDEX messages_snoozed_until", vec![]).unwrap();
        store.exec("ALTER TABLE messages DROP COLUMN snoozed_until", vec![]).unwrap();
        store.exec("ALTER TABLE messages DROP COLUMN resurfaced_at", vec![]).unwrap();
        store.meta_set("schema_version", "6").unwrap();

        schema::migrate(&store).unwrap();

        assert_eq!(store.next_snooze_at().unwrap(), None);
        store.count("SELECT COUNT(resurfaced_at) AS n FROM messages", vec![]).unwrap();
    }

    #[test]
    fn inbox_snoozes_survive_migration_and_release_into_paginated_changes() {
        use std::rc::Rc;
        use wireshock_backend::tenant::{schema, store::Store};
        use wireshock_types::FolderRole;

        let store = Store::new(Rc::new(TenantDb(Connection::open_in_memory().unwrap())));
        schema::migrate(&store).unwrap();
        let fid = store.upsert_folder("acc", "INBOX", "INBOX", "Inbox", None, FolderRole::Inbox, true).unwrap();
        store.exec("DROP INDEX messages_snoozed_until", vec![]).unwrap();
        store.exec("ALTER TABLE messages DROP COLUMN snoozed_until", vec![]).unwrap();
        store.exec("ALTER TABLE messages DROP COLUMN resurfaced_at", vec![]).unwrap();
        store.meta_set("schema_version", "4").unwrap();
        for id in 1..=2 {
            store.exec(
                "INSERT INTO messages (id, account_id, folder_id, uid, thread_id, from_json, to_json, cc_json,
                 subject, snippet, date, seen, flagged, answered, draft, has_attachments, category, size, created_at, seq)
                 VALUES (?1, 'acc', ?2, ?1, CAST(?1 AS TEXT), '{}', '[]', '[]',
                 '', '', ?1 * 1000, 0, 0, 0, 0, 0, 'people', 0, 0, 0)",
                vec![SqlValue::Integer(id), SqlValue::Integer(fid)],
            ).unwrap();
        }
        schema::migrate(&store).unwrap();
        store.set_folder_counts(fid, 2, 2).unwrap();
        let before_snooze = store.current_seq().unwrap();
        store.set_snooze(&[1, 2], Some(10_000), 3_000).unwrap();

        schema::migrate(&store).unwrap();
        assert_eq!(store.next_snooze_at().unwrap(), Some(10_000));
        assert_eq!(store.unread_inbox_total().unwrap(), 0);
        assert!(store.bootstrap_changes(10).unwrap().messages.is_empty());
        let first = store.changes(before_snooze, 1).unwrap();
        assert!(first.more);
        assert_eq!(first.messages[0].snoozed_until, Some(10_000));
        let second = store.changes(first.cursor, 1).unwrap();
        assert_eq!(second.messages[0].snoozed_until, Some(10_000));
        assert_ne!(first.messages[0].id, second.messages[0].id);
        assert!(store.release_snoozes(9_999).unwrap().is_empty());

        let returned = store.release_snoozes(10_000).unwrap();
        assert_eq!(returned.len(), 2);
        assert!(returned.iter().all(|row| row.snoozed_until.is_none() && row.inbox_date() >= 9_999));
        assert!(store.release_snoozes(10_001).unwrap().is_empty());
        assert_eq!(store.next_snooze_at().unwrap(), None);
        assert_eq!(store.unread_inbox_total().unwrap(), 2);
        let inbox = store.bootstrap_changes(10).unwrap().messages;
        assert_eq!(inbox.len(), 2);
        assert_eq!(inbox[0].date, 1000);
        assert_eq!(inbox[0].resurfaced_at, Some(10_000));

        store.set_snooze(&[1], Some(20_000), 12_000).unwrap();
        store.set_snooze(&[1], None, 13_000).unwrap();
        assert_eq!(store.message(1).unwrap().unwrap().inbox_date(), 13_000);
        assert!(store.release_snoozes(20_000).unwrap().is_empty());
    }

    #[test]
    fn sent_placeholder_is_visible_and_adopts_the_provider_copy() {
        use std::rc::Rc;
        use wireshock_backend::tenant::{schema, store::{NewMsg, Store}};
        use wireshock_types::*;

        let store = Store::new(Rc::new(TenantDb(Connection::open_in_memory().unwrap())));
        schema::migrate(&store).unwrap();
        let folder_id = store
            .upsert_folder("acc_1", "Sent", "Sent", "Sent", Some("/"), FolderRole::Sent, true)
            .unwrap();
        let before = store.current_seq().unwrap();
        let mut message = NewMsg {
            account_id: "acc_1".into(),
            folder_id,
            uid: 0,
            pop_uidl: None,
            thread_id: "gm:1".into(),
            message_id_hdr: Some("reply@example.com".into()),
            from: Address { name: None, email: "sender@example.com".into() },
            to: vec![],
            cc: vec![],
            subject: "Re: Hello".into(),
            snippet: "My reply".into(),
            date: 1_000,
            flags: Flags { seen: true, ..Flags::default() },
            has_attachments: false,
            category: Category::People,
            size: 200,
            modseq: None,
            on_demand: false,
        };
        let cached = store.insert_sent_placeholder(message.clone(), 1_000).unwrap().unwrap();
        assert!(cached.uid < 0);
        let changes = store.changes(before, 100).unwrap();
        assert!(changes.messages.iter().any(|row| {
            row.id == cached.id && row.folder_id == folder_id && row.thread_id == "gm:1"
        }));
        assert!(store.insert_sent_placeholder(message.clone(), 1_000).unwrap().is_none());

        message.uid = 42;
        message.thread_id = "gm:2".into();
        message.date = 2_000;
        message.size = 300;
        assert_eq!(store.insert_message(&message).unwrap(), (cached.id, false));
        let adopted = store.message_by_uid(folder_id, 42).unwrap().unwrap();
        assert_eq!(adopted.id, cached.id);
        assert_eq!(adopted.thread_id, "gm:2");
        assert_eq!((adopted.date, adopted.size), (2_000, 300));
        assert!(store.insert_sent_placeholder(message, 2_000).unwrap().is_none());
    }

    #[test]
    fn replacing_a_draft_removes_its_cached_label_copies() {
        use std::rc::Rc;
        use wireshock_backend::tenant::{schema, store::{NewMsg, Store}};
        use wireshock_types::*;

        let store = Store::new(Rc::new(TenantDb(Connection::open_in_memory().unwrap())));
        schema::migrate(&store).unwrap();
        let drafts = store
            .upsert_folder("acc_1", "Drafts", "Drafts", "Drafts", Some("/"), FolderRole::Drafts, true)
            .unwrap();
        let all_mail = store
            .upsert_folder("acc_1", "All", "All", "All", Some("/"), FolderRole::All, true)
            .unwrap();
        let other_account = store
            .upsert_folder("acc_2", "All", "All", "All", Some("/"), FolderRole::All, true)
            .unwrap();
        let original = NewMsg {
            account_id: "acc_1".into(),
            folder_id: drafts,
            uid: 7,
            pop_uidl: None,
            thread_id: "gm:1".into(),
            message_id_hdr: Some("draft@example.com".into()),
            from: Address { name: None, email: "sender@example.com".into() },
            to: vec![],
            cc: vec![],
            subject: "Re: Hello".into(),
            snippet: "My reply".into(),
            date: 1_234,
            flags: Flags { draft: true, ..Flags::default() },
            has_attachments: false,
            category: Category::People,
            size: 200,
            modseq: None,
            on_demand: false,
        };
        let (old_id, _) = store.insert_message(&original).unwrap();
        let (label_id, _) = store.insert_message(&NewMsg {
            folder_id: all_mail,
            uid: 19,
            date: 1_000,
            flags: Flags::default(),
            ..original.clone()
        }).unwrap();
        let (other_account_id, _) = store.insert_message(&NewMsg {
            account_id: "acc_2".into(),
            folder_id: other_account,
            ..original.clone()
        }).unwrap();
        let (replacement_id, _) = store.insert_message(&NewMsg {
            uid: 8,
            message_id_hdr: Some("replacement@example.com".into()),
            ..original
        }).unwrap();

        let before = store.current_seq().unwrap();
        store.delete_replaced_draft(&store.message(old_id).unwrap().unwrap()).unwrap();
        assert!(store.message(old_id).unwrap().is_none());
        assert!(store.message(label_id).unwrap().is_none());
        assert!(store.message(replacement_id).unwrap().is_some());
        assert!(store.message(other_account_id).unwrap().is_some());
        let changes = store.changes(before, 100).unwrap();
        assert!(changes.deleted_messages.contains(&old_id));
        assert!(changes.deleted_messages.contains(&label_id));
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

        // An explicit run queues an earlier model result and keeps sender overrides.
        store.exec("UPDATE messages SET decision_due = -2, created_at = 1 WHERE id = ?", wireshock_backend::p![m2]).unwrap();
        assert_eq!(store.queue_recategorization(10_000).unwrap(), 1);
        assert_eq!(store.next_recategorization_at().unwrap(), Some(10_000));
        let queued = store.message(m2).unwrap().unwrap();
        assert_eq!(queued.decision_requested_at, 10_000);
        assert_eq!(queued.created_at, 1);
        assert_eq!(store.queue_recategorization(10_000).unwrap(), 1);
        assert_eq!(store.message(m2).unwrap().unwrap().decision_requested_at, 10_001);
        store.set_category(m2, Category::People).unwrap();
        assert_eq!(store.queue_recategorization(10_002).unwrap(), 0);
        assert_eq!(store.next_recategorization_at().unwrap(), None);

        // Settings update appears in incremental changes feed.
        let before = store.current_seq().unwrap();
        let mut s = Settings::default();
        s.theme = Theme::Dark;
        store.set_settings(&s).unwrap();
        let ch = store.changes(before, 100).unwrap();
        assert_eq!(ch.settings, Some(s));
    }

    #[test]
    fn batch_actions_apply_sequentially_without_double_unread_and_are_atomic() {
        use std::any::Any;
        use std::cell::RefCell;
        use std::rc::Rc;
        use async_trait::async_trait;
        use futures_util::future::LocalBoxFuture;
        use wireshock_backend::db::Db;
        use wireshock_backend::platform::{GlobalSql, HttpClient, HttpRequest, HttpResponse, Net, Runtime, TenantHost, Transport};
        use wireshock_backend::tenant::store::NewMsg;
        use wireshock_backend::tenant::{actions, Tenant};
        use wireshock_backend::{Config, Env, Plans, Signups, SyncPolicy};
        use wireshock_types::*;

        struct DummyGlobal;
        #[async_trait(?Send)]
        impl GlobalSql for DummyGlobal {
            async fn query(&self, _: &str, _: &[SqlValue]) -> SqlResult<Vec<JsonRow>> { Ok(vec![]) }
            async fn execute(&self, _: &str, _: &[SqlValue]) -> SqlResult<()> { Ok(()) }
        }
        struct DummyHttp;
        #[async_trait(?Send)]
        impl HttpClient for DummyHttp {
            async fn fetch(&self, _: HttpRequest) -> Result<HttpResponse, String> { Err("unused".into()) }
        }
        struct DummyNet;
        #[async_trait(?Send)]
        impl Net for DummyNet {
            async fn connect(&self, _: &str, _: u16, _: Transport) -> std::io::Result<wireshock_backend::platform::BoxStream> {
                Err(std::io::Error::other("unused"))
            }
        }
        struct DummyRt;
        #[async_trait(?Send)]
        impl Runtime for DummyRt {
            async fn sleep(&self, _: u64) {}
        }
        struct TestHost {
            broadcasts: RefCell<Vec<String>>,
            spawned: RefCell<usize>,
        }
        #[async_trait(?Send)]
        impl TenantHost for TestHost {
            fn broadcast(&self, text: &str) { self.broadcasts.borrow_mut().push(text.to_string()); }
            fn has_clients(&self) -> bool { false }
            fn has_foreground_client(&self) -> bool { false }
            fn close_sockets(&self, _: &str) {}
            async fn get_alarm(&self) -> Option<i64> { None }
            async fn set_alarm(&self, _: i64) {}
            async fn delete_alarm(&self) {}
            fn spawn(&self, _: LocalBoxFuture<'static, ()>) { *self.spawned.borrow_mut() += 1; }
            async fn sync_permit(&self) -> Box<dyn Any> { Box::new(()) }
            async fn destroy(&self) -> Result<(), String> { Ok(()) }
        }

        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let local = tokio::task::LocalSet::new();
        local.block_on(&rt, async {
            let cfg = Config {
                app_origin: "http://localhost:8080".into(),
                open_tracking_enabled: false,
                rp_id: "localhost".into(),
                android_signing_sha256: None,
                android_push: None,
                master_key: None,
                dev_mode: true,
                signups: Signups::Open,
                self_hosted: true,
                setup_code: None,
                instance_name: None,
                version: "test".into(),
                ehlo_name: "localhost".into(),
                google_login: None,
                vapid_private_key: None,
                vapid_subject: String::new(),
                sync: SyncPolicy::native(),
                plans: Plans::unlimited(),
            };
            let env = Env {
                cfg: Rc::new(cfg),
                db: Db::new(Rc::new(DummyGlobal)),
                http: Rc::new(DummyHttp),
                net: Rc::new(DummyNet),
                rt: Rc::new(DummyRt),
                mailer: None,
            };
            let host = Rc::new(TestHost { broadcasts: RefCell::new(vec![]), spawned: RefCell::new(0) });
            let c = Connection::open_in_memory().unwrap();
            let tenant = Tenant::new(env, Rc::new(TenantDb(c)), host.clone());
            tenant.ctx.bind_tenant("user_1").unwrap();

            // Standard IMAP account with Inbox + Archive folders
            let acc_imap = Account {
                id: "acc_imap".into(),
                email: "me@fastmail.com".into(),
                display_name: "Me".into(),
                color: "#1D6BF3".into(),
                provider: Provider::Fastmail,
                protocol: Protocol::Imap,
                auth_kind: AuthKind::Password,
                incoming: ServerConfig { host: "imap.fastmail.com".into(), port: 993, security: Security::Tls },
                outgoing: ServerConfig { host: "smtp.fastmail.com".into(), port: 465, security: Security::Tls },
                username: "me@fastmail.com".into(),
                status: AccountStatus::Ok,
                notify: NotifyMode::People,
                signature: None,
                signature_sync: false,
                signature_source: None,
                sort_order: 0,
                last_sync_at: None,
                created_at: 0,
            };
            tenant.ctx.store.insert_account(&acc_imap, "enc").unwrap();
            let inbox = tenant.ctx.store.upsert_folder("acc_imap", "INBOX", "INBOX", "Inbox", Some("/"), FolderRole::Inbox, true).unwrap();
            let archive = tenant.ctx.store.upsert_folder("acc_imap", "Archive", "Archive", "Archive", Some("/"), FolderRole::Archive, true).unwrap();
            tenant.ctx.store.set_folder_counts(inbox, 2, 2).unwrap();
            tenant.ctx.store.set_folder_counts(archive, 0, 0).unwrap();

            // Gmail account with Inbox + All Mail folders
            let acc_gmail = Account {
                id: "acc_gmail".into(),
                email: "me@gmail.com".into(),
                display_name: "Me".into(),
                color: "#10B981".into(),
                provider: Provider::Gmail,
                protocol: Protocol::Imap,
                auth_kind: AuthKind::GmailOauth,
                incoming: ServerConfig { host: "imap.gmail.com".into(), port: 993, security: Security::Tls },
                outgoing: ServerConfig { host: "smtp.gmail.com".into(), port: 465, security: Security::Tls },
                username: "me@gmail.com".into(),
                status: AccountStatus::Ok,
                notify: NotifyMode::People,
                signature: None,
                signature_sync: false,
                signature_source: None,
                sort_order: 1,
                last_sync_at: None,
                created_at: 0,
            };
            tenant.ctx.store.insert_account(&acc_gmail, "enc").unwrap();
            let g_inbox = tenant.ctx.store.upsert_folder("acc_gmail", "INBOX", "INBOX", "Inbox", Some("/"), FolderRole::Inbox, true).unwrap();
            let _g_all = tenant.ctx.store.upsert_folder("acc_gmail", "[Gmail]/All Mail", "[Gmail]/All Mail", "All Mail", Some("/"), FolderRole::All, true).unwrap();
            tenant.ctx.store.set_folder_counts(g_inbox, 1, 1).unwrap();

            let mk = |acc: &str, fid: i64, uid: i64| NewMsg {
                account_id: acc.into(),
                folder_id: fid,
                uid,
                pop_uidl: None,
                thread_id: format!("t:{uid}"),
                message_id_hdr: Some(format!("{uid}@ex")),
                from: Address { name: None, email: "a@b.c".into() },
                to: vec![],
                cc: vec![],
                subject: "Subj".into(),
                snippet: "Snip".into(),
                date: uid * 1000,
                flags: Flags::default(), // unseen
                has_attachments: false,
                category: Category::People,
                size: 100,
                modseq: None,
                on_demand: false,
            };
            let (m1, _) = tenant.ctx.store.insert_message(&mk("acc_imap", inbox, 10)).unwrap();
            let (m2, _) = tenant.ctx.store.insert_message(&mk("acc_imap", inbox, 11)).unwrap();
            let (gm1, _) = tenant.ctx.store.insert_message(&mk("acc_gmail", g_inbox, 20)).unwrap();

            // 1. Validation atomicity: invalid permanent Delete in Inbox must not mutate m1!
            let err = actions::handle_batch(
                &tenant.ctx,
                BatchActionRequest {
                    client_op_id: "op_bad".into(),
                    actions: vec![
                        ActionOp { ids: vec![m1], action: MessageAction::MarkRead },
                        ActionOp { ids: vec![m2], action: MessageAction::Delete },
                    ],
                },
            ).await;
            assert!(err.is_err());
            assert_eq!(tenant.ctx.store.message(m1).unwrap().unwrap().seen, 0);
            assert_eq!(tenant.ctx.store.folder(inbox).unwrap().unwrap().unread, 2);

            // 2. Sequential MarkRead + Archive across standard IMAP and Gmail in ONE batch:
            //    - m1 is marked read AND archived -> Inbox unread drops by 1 (NOT 2!), Archive unread stays 0
            //    - m2 is archived while unread -> Inbox unread drops by 1, Archive unread increases by 1
            //    - gm1 (Gmail) is archived -> local inbox copy deleted (All Mail owns it), g_inbox unread drops to 0
            let ok = actions::handle_batch(
                &tenant.ctx,
                BatchActionRequest {
                    client_op_id: "op_batch_1".into(),
                    actions: vec![
                        ActionOp { ids: vec![m1], action: MessageAction::MarkRead },
                        ActionOp { ids: vec![m1, m2, gm1], action: MessageAction::Archive },
                    ],
                },
            ).await.unwrap();
            assert!(ok.ok);
            let m1_after = tenant.ctx.store.message(m1).unwrap().unwrap();
            assert_eq!(m1_after.folder_id, archive);
            assert_eq!(m1_after.seen, 1);
            let m2_after = tenant.ctx.store.message(m2).unwrap().unwrap();
            assert_eq!(m2_after.folder_id, archive);
            assert_eq!(m2_after.seen, 0);
            assert!(tenant.ctx.store.message(gm1).unwrap().is_none());
            assert_eq!(tenant.ctx.store.folder(inbox).unwrap().unwrap().unread, 0);
            assert_eq!(tenant.ctx.store.folder(archive).unwrap().unwrap().unread, 1);
            assert_eq!(tenant.ctx.store.folder(g_inbox).unwrap().unwrap().unread, 0);
            // One serialized drain worker per touched account (acc_imap + acc_gmail).
            assert_eq!(*host.spawned.borrow(), 2);
            assert_eq!(host.broadcasts.borrow().len(), 1);

            // 3. Replaying the same client_op_id is a strict idempotent no-op.
            let replay = actions::handle_batch(
                &tenant.ctx,
                BatchActionRequest {
                    client_op_id: "op_batch_1".into(),
                    actions: vec![ActionOp { ids: vec![m1], action: MessageAction::MarkUnread }],
                },
            ).await.unwrap();
            assert!(replay.ok);
            assert_eq!(*host.spawned.borrow(), 2);

            // 4. A follow-up batch on an account that already has a queued/running
            //    worker enqueues into its FIFO queue instead of spawning a concurrent worker.
            let (m3, _) = tenant.ctx.store.insert_message(&mk("acc_imap", inbox, 12)).unwrap();
            let ok2 = actions::handle_batch(
                &tenant.ctx,
                BatchActionRequest {
                    client_op_id: "op_batch_2".into(),
                    actions: vec![ActionOp { ids: vec![m3], action: MessageAction::Archive }],
                },
            ).await.unwrap();
            assert!(ok2.ok);
            assert_eq!(*host.spawned.borrow(), 2);
        });
    }

    #[test]
    fn bootstrap_changes_limits_initial_window_to_newest_inbox_and_pinned() {
        use std::rc::Rc;
        use wireshock_backend::tenant::{schema, store::{NewMsg, Store}};
        use wireshock_types::*;

        let c = Connection::open_in_memory().unwrap();
        let store = Store::new(Rc::new(TenantDb(c)));
        schema::migrate(&store).unwrap();
        let inbox = store.upsert_folder("acc_1", "INBOX", "INBOX", "Inbox", Some("/"), FolderRole::Inbox, true).unwrap();
        let sent = store.upsert_folder("acc_1", "Sent", "Sent", "Sent", Some("/"), FolderRole::Sent, true).unwrap();

        for i in 1..=40i64 {
            store.insert_message(&NewMsg {
                account_id: "acc_1".into(),
                folder_id: inbox,
                uid: i,
                pop_uidl: None,
                thread_id: format!("t:{i}"),
                message_id_hdr: Some(format!("{i}@ex")),
                from: Address { name: None, email: "a@b.c".into() },
                to: vec![],
                cc: vec![],
                subject: format!("Inbox {i}"),
                snippet: String::new(),
                date: i * 1000,
                flags: Flags { flagged: i == 1, ..Flags::default() },
                has_attachments: false,
                category: Category::People,
                size: 100,
                modseq: None,
                on_demand: false,
            }).unwrap();
        }
        for i in 1..=15i64 {
            store.insert_message(&NewMsg {
                account_id: "acc_1".into(),
                folder_id: sent,
                uid: i,
                pop_uidl: None,
                thread_id: format!("s:{i}"),
                message_id_hdr: Some(format!("s{i}@ex")),
                from: Address { name: None, email: "me@b.c".into() },
                to: vec![],
                cc: vec![],
                subject: format!("Sent {i}"),
                snippet: String::new(),
                date: (100 + i) * 1000,
                flags: Flags::default(),
                has_attachments: false,
                category: Category::People,
                size: 100,
                modseq: None,
                on_demand: false,
            }).unwrap();
        }

        // Also insert 20 newer newsletters and 10 older notifications to verify
        // newsletters cannot crowd out People or Notifications during bootstrap.
        for i in 1..=20i64 {
            store.insert_message(&NewMsg {
                account_id: "acc_1".into(),
                folder_id: inbox,
                uid: 100 + i,
                pop_uidl: None,
                thread_id: format!("n:{i}"),
                message_id_hdr: Some(format!("n{i}@ex")),
                from: Address { name: None, email: "news@b.c".into() },
                to: vec![],
                cc: vec![],
                subject: format!("News {i}"),
                snippet: String::new(),
                date: (200 + i) * 1000,
                flags: Flags::default(),
                has_attachments: false,
                category: Category::Newsletter,
                size: 100,
                modseq: None,
                on_demand: false,
            }).unwrap();
        }
        for i in 1..=10i64 {
            store.insert_message(&NewMsg {
                account_id: "acc_1".into(),
                folder_id: inbox,
                uid: 200 + i,
                pop_uidl: None,
                thread_id: format!("nt:{i}"),
                message_id_hdr: Some(format!("nt{i}@ex")),
                from: Address { name: None, email: "notif@b.c".into() },
                to: vec![],
                cc: vec![],
                subject: format!("Notif {i}"),
                snippet: String::new(),
                date: (50 + i) * 1000,
                flags: Flags::default(),
                has_attachments: false,
                category: Category::Notification,
                size: 100,
                modseq: None,
                on_demand: false,
            }).unwrap();
        }

        let boot = store.bootstrap_changes(10).unwrap();
        assert!(!boot.more);
        assert!(!boot.reset);
        assert_eq!(boot.cursor, store.current_seq().unwrap());
        assert_eq!(boot.folders.len(), 2);
        // 10 newest People + 6 newest Newsletters + 6 newest Notifications + 1 older pinned People; Sent excluded.
        assert_eq!(boot.messages.len(), 23);
        assert!(boot.messages.iter().all(|m| m.folder_id == inbox));
        assert!(boot.messages.iter().any(|m| m.subject == "Inbox 40"));
        assert!(boot.messages.iter().any(|m| m.subject == "Inbox 1" && m.flags.flagged));
        assert!(boot.messages.iter().any(|m| m.subject == "News 20"));
        assert!(boot.messages.iter().any(|m| m.subject == "Notif 10"));
        assert!(!boot.messages.iter().any(|m| m.subject == "Inbox 15"));

        // Authoritative category/pinned counts reflect ALL cached mail, not just the 23 bootstrapped items.
        let counts = boot.inbox_counts.expect("inbox_counts present");
        assert_eq!(counts.accounts.len(), 1);
        let acc = &counts.accounts[0];
        assert_eq!(acc.account_id, "acc_1");
        assert_eq!(acc.pinned, CategoryCount { total: 1, unread: 1 });
        assert_eq!(acc.people, CategoryCount { total: 39, unread: 39 });
        assert_eq!(acc.newsletter, CategoryCount { total: 20, unread: 20 });
        assert_eq!(acc.notification, CategoryCount { total: 10, unread: 10 });
    }
}
