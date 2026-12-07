//! Global database access (D1 `wireshock-global` on Cloudflare, `global.db`
//! natively): users, passkeys, sessions, magic links / email codes, invites,
//! OAuth states, WebAuthn challenges and rate limits.

use std::rc::Rc;

use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::error::{ApiErr, ApiResult};
use crate::platform::{GlobalSql, SqlValue};
use crate::sql::decode_all;
use crate::util::{b64url, new_id, now_ms, random_bytes};

pub const SESSION_TTL_MS: i64 = 30 * 24 * 3600 * 1000;
pub const MAGIC_LINK_TTL_MS: i64 = 15 * 60 * 1000;
pub const CHALLENGE_TTL_MS: i64 = 5 * 60 * 1000;
pub const OAUTH_STATE_TTL_MS: i64 = 15 * 60 * 1000;
/// Wrong guesses allowed per emailed sign-in code.
pub const EMAIL_CODE_MAX_ATTEMPTS: i64 = 10;

/// Global database handle (D1 on Cloudflare, `global.db` natively).
#[derive(Clone)]
pub struct Db {
    sql: Rc<dyn GlobalSql>,
}

impl Db {
    pub fn new(sql: Rc<dyn GlobalSql>) -> Self {
        Self { sql }
    }

    pub async fn first<T: DeserializeOwned>(&self, sql: &str, params: Vec<SqlValue>) -> ApiResult<Option<T>> {
        Ok(self.all(sql, params).await?.into_iter().next())
    }

    pub async fn all<T: DeserializeOwned>(&self, sql: &str, params: Vec<SqlValue>) -> ApiResult<Vec<T>> {
        let rows = self.sql.query(sql, &params).await?;
        Ok(decode_all(rows)?)
    }

    pub async fn run(&self, sql: &str, params: Vec<SqlValue>) -> ApiResult<()> {
        Ok(self.sql.execute(sql, &params).await?)
    }

    /// Apply [`crate::GLOBAL_MIGRATIONS`] that have not run yet (native
    /// adapter; Cloudflare uses `wrangler d1 migrations apply`).
    pub async fn migrate(&self) -> ApiResult<()> {
        self.run(
            "CREATE TABLE IF NOT EXISTS schema_migrations (name TEXT PRIMARY KEY, applied_at INTEGER NOT NULL)",
            p![],
        )
        .await?;
        #[derive(Deserialize)]
        struct R {
            name: String,
        }
        let done: Vec<String> = self
            .all::<R>("SELECT name FROM schema_migrations", p![])
            .await?
            .into_iter()
            .map(|r| r.name)
            .collect();
        for (name, sql) in crate::GLOBAL_MIGRATIONS {
            if done.iter().any(|d| d == name) {
                continue;
            }
            for stmt in split_sql(sql) {
                self.run(&stmt, p![]).await?;
            }
            self.run(
                "INSERT INTO schema_migrations (name, applied_at) VALUES (?1, ?2)",
                p![*name, now_ms()],
            )
            .await?;
            log::info!("applied global migration {name}");
        }
        Ok(())
    }

    // -- users ------------------------------------------------------------

    pub async fn user_by_id(&self, id: &str) -> ApiResult<Option<UserRow>> {
        self.first("SELECT * FROM users WHERE id = ?1", p![id]).await
    }

    pub async fn user_by_email(&self, email: &str) -> ApiResult<Option<UserRow>> {
        self.first("SELECT * FROM users WHERE email = ?1 COLLATE NOCASE", p![email]).await
    }

    pub async fn user_count(&self) -> ApiResult<i64> {
        #[derive(Deserialize)]
        struct R {
            n: i64,
        }
        Ok(self.first::<R>("SELECT COUNT(*) AS n FROM users", p![]).await?.map(|r| r.n).unwrap_or(0))
    }

    /// Insert a user. The very first user of an instance becomes admin
    /// (decided atomically inside the INSERT). Signup policy is enforced by
    /// the caller ([`crate::auth::policy`]).
    pub async fn create_user(
        &self,
        email: &str,
        name: Option<&str>,
        avatar_url: Option<&str>,
        verified: bool,
        webauthn_handle: Option<&str>,
        first_only: bool,
    ) -> ApiResult<UserRow> {
        let id = new_id("usr");
        let handle = webauthn_handle
            .map(str::to_string)
            .unwrap_or_else(|| b64url(&random_bytes::<16>()));
        self.run(
            "INSERT INTO users (id, email, name, avatar_url, email_verified, webauthn_handle, created_at, is_admin)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, NOT EXISTS (SELECT 1 FROM users)
             WHERE NOT ?8 OR NOT EXISTS (SELECT 1 FROM users)",
            p![id.as_str(), email, name, avatar_url, verified, handle, now_ms(), first_only],
        )
        .await?;
        self.user_by_id(&id)
            .await?
            .ok_or_else(|| {
                if first_only {
                    ApiErr::conflict("Instance setup is complete. Reload the page to sign in.")
                } else {
                    ApiErr::internal("user insert failed")
                }
            })
    }

    /// The existing user owning a *verified* email address, if any.
    ///
    /// Pre-hijacking defence: if the account existed but its email had never
    /// been verified (created via passkey signup by whoever typed the
    /// address), the first verification revokes all previously registered
    /// passkeys and sessions, so only the mailbox owner keeps access.
    pub async fn existing_user_for_verified_email(
        &self,
        email: &str,
        name: Option<&str>,
        avatar_url: Option<&str>,
    ) -> ApiResult<Option<UserRow>> {
        match self.user_by_email(email).await? {
            Some(u) if u.email_verified != 0 => {
                if u.avatar_url.is_none() && avatar_url.is_some() {
                    self.run(
                        "UPDATE users SET avatar_url = ?2, name = COALESCE(name, ?3) WHERE id = ?1",
                        p![u.id.as_str(), avatar_url, name],
                    )
                    .await?;
                }
                Ok(Some(u))
            }
            Some(u) => {
                self.run(
                    "UPDATE users SET email_verified = 1, auth_generation = auth_generation + 1,
                     name = COALESCE(name, ?2), avatar_url = COALESCE(avatar_url, ?3)
                     WHERE id = ?1 AND email_verified = 0",
                    p![u.id.as_str(), name, avatar_url],
                )
                .await?;
                self.user_by_id(&u.id).await
            }
            None => Ok(None),
        }
    }

    pub async fn delete_user(&self, id: &str) -> ApiResult<()> {
        for sql in [
            "DELETE FROM passkeys WHERE user_id = ?1",
            "DELETE FROM sessions WHERE user_id = ?1",
            "DELETE FROM oauth_states WHERE user_id = ?1",
            "DELETE FROM webauthn_challenges WHERE user_id = ?1",
            "DELETE FROM users WHERE id = ?1",
        ] {
            self.run(sql, p![id]).await?;
        }
        Ok(())
    }

    // -- admin ------------------------------------------------------------

    const ADMIN_USER_SELECT: &str =
        "SELECT u.id, u.email, u.name, u.is_admin, u.email_verified, u.plan, u.paid_accounts, u.created_at,
                (SELECT MAX(last_seen_at) FROM sessions s
                 WHERE s.user_id = u.id AND s.auth_generation = u.auth_generation) AS last_seen_at,
                (SELECT COUNT(*) FROM passkeys k
                 WHERE k.user_id = u.id AND k.auth_generation = u.auth_generation) AS passkeys
         FROM users u";

    pub async fn admin_users(&self) -> ApiResult<Vec<AdminUserRow>> {
        self.all(&format!("{} ORDER BY u.created_at DESC, u.id DESC", Self::ADMIN_USER_SELECT), p![]).await
    }

    pub async fn admin_user(&self, id: &str) -> ApiResult<Option<AdminUserRow>> {
        self.first(&format!("{} WHERE u.id = ?1", Self::ADMIN_USER_SELECT), p![id]).await
    }

    pub async fn admin_user_page(&self, search: &str, offset: u32, limit: u32) -> ApiResult<Vec<AdminUserRow>> {
        self.all(
            &format!("{} WHERE ?1 = '' OR instr(lower(u.email), ?1) > 0 OR instr(lower(u.name), ?1) > 0
                      ORDER BY u.created_at DESC, u.id DESC LIMIT ?2 OFFSET ?3", Self::ADMIN_USER_SELECT),
            p![search, limit, offset],
        ).await
    }

    pub async fn all_user_ids(&self) -> ApiResult<Vec<String>> {
        #[derive(Deserialize)]
        struct R {
            id: String,
        }
        Ok(self.all::<R>("SELECT id FROM users", p![]).await?.into_iter().map(|r| r.id).collect())
    }

    pub async fn set_plan(&self, user_id: &str, plan: wireshock_types::Plan) -> ApiResult<bool> {
        #[derive(Deserialize)]
        struct R {
            #[allow(dead_code)]
            id: String,
        }
        Ok(self
            .first::<R>(
                "UPDATE users SET plan = ?2 WHERE id = ?1 RETURNING id",
                p![user_id, plan_str(plan)],
            )
            .await?
            .is_some())
    }

    pub async fn set_admin(&self, user_id: &str, admin: bool) -> ApiResult<()> {
        self.run("UPDATE users SET is_admin = ?2 WHERE id = ?1", p![user_id, admin]).await
    }

    // -- invites ----------------------------------------------------------

    pub async fn insert_invite(&self, inv: &InviteRow) -> ApiResult<()> {
        self.run(
            "INSERT INTO invites (code, note, email, created_by, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            p![
                inv.code.as_str(),
                inv.note.as_deref(),
                inv.email.as_deref(),
                inv.created_by.as_deref(),
                inv.created_at,
                inv.expires_at
            ],
        )
        .await
    }

    pub async fn invites(&self) -> ApiResult<Vec<InviteRow>> {
        self.all("SELECT * FROM invites ORDER BY created_at DESC LIMIT 500", p![]).await
    }

    pub async fn invite(&self, code: &str) -> ApiResult<Option<InviteRow>> {
        self.first("SELECT * FROM invites WHERE code = ?1", p![code]).await
    }

    pub async fn delete_invite(&self, code: &str) -> ApiResult<bool> {
        #[derive(Deserialize)]
        struct R {
            #[allow(dead_code)]
            code: String,
        }
        Ok(self
            .first::<R>("DELETE FROM invites WHERE code = ?1 RETURNING code", p![code])
            .await?
            .is_some())
    }

    /// Atomically mark a usable invite as used. False when it is unknown,
    /// expired, already used or bound to another address.
    pub async fn consume_invite(&self, code: &str, email: &str, used_by: &str) -> ApiResult<bool> {
        #[derive(Deserialize)]
        struct R {
            #[allow(dead_code)]
            code: String,
        }
        let now = now_ms();
        Ok(self
            .first::<R>(
                "UPDATE invites SET used_by = ?3, used_at = ?4
                 WHERE code = ?1 AND used_at IS NULL AND (expires_at IS NULL OR expires_at > ?4)
                   AND (email IS NULL OR email = ?2 COLLATE NOCASE)
                 RETURNING code",
                p![code, email, used_by, now],
            )
            .await?
            .is_some())
    }

    pub async fn set_invite_user(&self, code: &str, user_id: &str) -> ApiResult<()> {
        self.run("UPDATE invites SET used_by = ?2 WHERE code = ?1", p![code, user_id]).await
    }

    // -- sessions ---------------------------------------------------------

    pub async fn insert_session(&self, hash: &str, user_id: &str, ua: Option<&str>, auth_generation: i64) -> ApiResult<()> {
        let now = now_ms();
        self.run(
            "INSERT INTO sessions (id, user_id, created_at, expires_at, last_seen_at, user_agent, auth_generation)
             VALUES (?1, ?2, ?3, ?4, ?3, ?5, ?6)",
            p![hash, user_id, now, now + SESSION_TTL_MS, ua, auth_generation],
        )
        .await
    }

    pub async fn session(&self, hash: &str) -> ApiResult<Option<SessionRow>> {
        self.first(
            "SELECT sessions.* FROM sessions JOIN users ON users.id = sessions.user_id
             WHERE sessions.id = ?1 AND sessions.expires_at > ?2
               AND sessions.auth_generation = users.auth_generation",
            p![hash, now_ms()],
        )
        .await
    }

    pub async fn session_is_active(&self, hash: &str, user_id: &str) -> bool {
        matches!(self.session(hash).await, Ok(Some(session)) if session.user_id == user_id)
    }

    pub async fn touch_session(&self, hash: &str) -> ApiResult<()> {
        let now = now_ms();
        self.run(
            "UPDATE sessions SET last_seen_at = ?2, expires_at = ?3 WHERE id = ?1",
            p![hash, now, now + SESSION_TTL_MS],
        )
        .await
    }

    pub async fn delete_session(&self, hash: &str) -> ApiResult<()> {
        self.run("DELETE FROM sessions WHERE id = ?1", p![hash]).await
    }

    // -- magic links / email codes ----------------------------------------

    pub async fn insert_magic_link(&self, hash: &str, email: &str, code_hash: &str, invite: Option<&str>) -> ApiResult<()> {
        let now = now_ms();
        self.run(
            "INSERT INTO magic_links (token_hash, email, created_at, expires_at, code_hash, attempts, invite)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
            p![hash, email, now, now + MAGIC_LINK_TTL_MS, code_hash, invite],
        )
        .await
    }

    /// Atomically consume a magic link; returns (email, invite) when valid.
    pub async fn consume_magic_link(&self, hash: &str) -> ApiResult<Option<(String, Option<String>)>> {
        #[derive(Deserialize)]
        struct R {
            email: String,
            invite: Option<String>,
        }
        let now = now_ms();
        let r: Option<R> = self
            .first(
                "UPDATE magic_links SET used_at = ?2
                 WHERE token_hash = ?1 AND used_at IS NULL AND expires_at > ?2
                 RETURNING email, invite",
                p![hash, now],
            )
            .await?;
        Ok(r.map(|r| (r.email, r.invite)))
    }

    /// Check a 6-digit sign-in code against the newest outstanding link for
    /// `email`. Wrong guesses are counted; after
    /// [`EMAIL_CODE_MAX_ATTEMPTS`] the code is dead.
    pub async fn verify_email_code(&self, email: &str, code_hash: &str) -> ApiResult<EmailCodeOutcome> {
        #[derive(Deserialize)]
        struct R {
            token_hash: String,
            code_hash: Option<String>,
            attempts: i64,
            invite: Option<String>,
        }
        let now = now_ms();
        let latest = "SELECT token_hash FROM magic_links WHERE email = ?1 AND code_hash IS NOT NULL
                      ORDER BY created_at DESC, rowid DESC LIMIT 1";
        let reserve = format!(
            "UPDATE magic_links SET attempts = attempts + 1
             WHERE token_hash = ({latest}) AND used_at IS NULL AND expires_at > ?2
               AND attempts < ?3
             RETURNING token_hash, code_hash, attempts, invite"
        );
        let Some(r) = self
            .first::<R>(&reserve, p![email, now, EMAIL_CODE_MAX_ATTEMPTS])
            .await?
        else {
            let status = format!(
                "SELECT token_hash, code_hash, attempts, invite FROM magic_links
                 WHERE token_hash = ({latest}) AND used_at IS NULL AND expires_at > ?2"
            );
            return Ok(match self.first::<R>(&status, p![email, now]).await? {
                Some(r) if r.attempts >= EMAIL_CODE_MAX_ATTEMPTS => EmailCodeOutcome::TooManyAttempts,
                _ => EmailCodeOutcome::Expired,
            });
        };
        let expected = r.code_hash.unwrap_or_default();
        if !crate::util::ct_eq(expected.as_bytes(), code_hash.as_bytes()) {
            return Ok(if r.attempts >= EMAIL_CODE_MAX_ATTEMPTS {
                EmailCodeOutcome::TooManyAttempts
            } else {
                EmailCodeOutcome::Wrong
            });
        }
        Ok(match self.consume_magic_link(&r.token_hash).await? {
            Some((_, invite)) => EmailCodeOutcome::Ok { invite: invite.or(r.invite) },
            None => EmailCodeOutcome::Expired,
        })
    }

    // -- WebAuthn challenges ----------------------------------------------

    pub async fn insert_challenge(&self, c: &ChallengeRow) -> ApiResult<()> {
        self.run(
            "INSERT INTO webauthn_challenges (id, challenge, kind, user_id, email, name, user_handle, created_at, expires_at, invite)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            p![
                c.id.as_str(),
                c.challenge.as_str(),
                c.kind.as_str(),
                c.user_id.as_deref(),
                c.email.as_deref(),
                c.name.as_deref(),
                c.user_handle.as_deref(),
                c.created_at,
                c.expires_at,
                c.invite.as_deref()
            ],
        )
        .await
    }

    /// Single-use: deletes the challenge and returns it if unexpired.
    pub async fn take_challenge(&self, id: &str, kind: &str) -> ApiResult<Option<ChallengeRow>> {
        let row: Option<ChallengeRow> = self
            .first(
                "DELETE FROM webauthn_challenges WHERE id = ?1 AND kind = ?2 RETURNING *",
                p![id, kind],
            )
            .await?;
        Ok(row.filter(|r| r.expires_at > now_ms()))
    }

    // -- passkeys ---------------------------------------------------------

    pub async fn passkeys_for_user(&self, user_id: &str) -> ApiResult<Vec<PasskeyRow>> {
        self.all("SELECT passkeys.* FROM passkeys JOIN users ON users.id = passkeys.user_id
                  WHERE passkeys.user_id = ?1 AND passkeys.auth_generation = users.auth_generation
                  ORDER BY passkeys.created_at", p![user_id])
            .await
    }

    pub async fn passkey(&self, id: &str) -> ApiResult<Option<PasskeyRow>> {
        self.first("SELECT passkeys.* FROM passkeys JOIN users ON users.id = passkeys.user_id
                    WHERE passkeys.id = ?1 AND passkeys.auth_generation = users.auth_generation", p![id]).await
    }

    pub async fn insert_passkey(&self, k: &PasskeyRow) -> ApiResult<()> {
        self.run(
            "INSERT INTO passkeys (id, user_id, public_key, alg, sign_count, transports, name,
                                   backup_eligible, backed_up, created_at, last_used_at, auth_generation)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            p![
                k.id.as_str(),
                k.user_id.as_str(),
                k.public_key.as_str(),
                k.alg,
                k.sign_count,
                k.transports.as_deref(),
                k.name.as_str(),
                k.backup_eligible,
                k.backed_up,
                k.created_at,
                k.last_used_at,
                k.auth_generation
            ],
        )
        .await
    }

    pub async fn update_passkey_use(&self, id: &str, sign_count: i64, backed_up: bool) -> ApiResult<()> {
        self.run(
            "UPDATE passkeys SET sign_count = ?2, backed_up = ?3, last_used_at = ?4 WHERE id = ?1",
            p![id, sign_count, backed_up, now_ms()],
        )
        .await
    }

    pub async fn delete_passkey(&self, user_id: &str, id: &str) -> ApiResult<bool> {
        #[derive(Deserialize)]
        struct R {
            #[allow(dead_code)]
            id: String,
        }
        let r: Option<R> = self
            .first(
                "DELETE FROM passkeys WHERE id = ?1 AND user_id = ?2 RETURNING id",
                p![id, user_id],
            )
            .await?;
        Ok(r.is_some())
    }

    // -- OAuth states -----------------------------------------------------

    pub async fn insert_oauth_state(&self, s: &OAuthStateRow) -> ApiResult<()> {
        self.run(
            "INSERT INTO oauth_states (state, kind, user_id, account_id, verifier, nonce, created_at, expires_at, invite)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            p![
                s.state.as_str(),
                s.kind.as_str(),
                s.user_id.as_deref(),
                s.account_id.as_deref(),
                s.verifier.as_str(),
                s.nonce.as_deref(),
                s.created_at,
                s.expires_at,
                s.invite.as_deref()
            ],
        )
        .await
    }

    pub async fn take_oauth_state(&self, state: &str, kind: &str) -> ApiResult<Option<OAuthStateRow>> {
        let row: Option<OAuthStateRow> = self
            .first(
                "DELETE FROM oauth_states WHERE state = ?1 AND kind = ?2 RETURNING *",
                p![state, kind],
            )
            .await?;
        Ok(row.filter(|r| r.expires_at > now_ms()))
    }

    pub async fn take_android_code(&self, hash: &str, challenge: &str) -> ApiResult<Option<OAuthStateRow>> {
        self.first(
            "DELETE FROM oauth_states WHERE state = ?1 AND kind = 'android_code'
                AND verifier = ?2 AND expires_at > ?3 RETURNING *",
            p![hash, challenge, now_ms()],
        ).await
    }

    // -- rate limiting ----------------------------------------------------

    /// Fixed-window counter. Returns `true` while the caller is within `limit`
    /// requests per `window_ms`.
    pub async fn rate_limit(&self, key: &str, limit: i64, window_ms: i64) -> ApiResult<bool> {
        #[derive(Deserialize)]
        struct R {
            count: i64,
        }
        let now = now_ms();
        let r: Option<R> = self
            .first(
                "INSERT INTO rate_limits (key, window_start, count) VALUES (?1, ?2, 1)
                 ON CONFLICT(key) DO UPDATE SET
                   count = CASE WHEN window_start <= ?2 - ?3 THEN 1 ELSE count + 1 END,
                   window_start = CASE WHEN window_start <= ?2 - ?3 THEN ?2 ELSE window_start END
                 RETURNING count",
                p![key, now, window_ms],
            )
            .await?;
        Ok(r.map(|r| r.count <= limit).unwrap_or(true))
    }

    /// Daily cleanup (cron trigger / native timer).
    pub async fn cleanup(&self) -> ApiResult<()> {
        let now = now_ms();
        let day = 24 * 3600 * 1000;
        self.run("DELETE FROM sessions WHERE expires_at < ?1", p![now]).await?;
        self.run("DELETE FROM magic_links WHERE expires_at < ?1", p![now - day]).await?;
        self.run("DELETE FROM oauth_states WHERE expires_at < ?1", p![now]).await?;
        self.run("DELETE FROM webauthn_challenges WHERE expires_at < ?1", p![now]).await?;
        self.run("DELETE FROM rate_limits WHERE window_start < ?1", p![now - day]).await?;
        self.run("DELETE FROM open_tracking WHERE expires_at <= ?1", p![now]).await?;
        Ok(())
    }
}

/// Split a migration file into statements (no `;` inside literals/comments).
pub fn split_sql(sql: &str) -> Vec<String> {
    let cleaned: String = sql
        .lines()
        .map(|l| match l.find("--") {
            Some(i) => &l[..i],
            None => l,
        })
        .collect::<Vec<_>>()
        .join("\n");
    cleaned
        .split(';')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn plan_str(p: wireshock_types::Plan) -> &'static str {
    match p {
        wireshock_types::Plan::Free => "free",
        wireshock_types::Plan::Pro => "pro",
    }
}

pub fn parse_plan(s: &str) -> wireshock_types::Plan {
    match s {
        "pro" => wireshock_types::Plan::Pro,
        _ => wireshock_types::Plan::Free,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmailCodeOutcome {
    Ok { invite: Option<String> },
    Wrong,
    TooManyAttempts,
    Expired,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UserRow {
    #[serde(default)]
    pub auth_generation: i64,
    pub id: String,
    pub email: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub email_verified: i64,
    pub webauthn_handle: String,
    pub created_at: i64,
    #[serde(default)]
    pub is_admin: i64,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub stripe_customer: Option<String>,
    #[serde(default)]
    pub paid_accounts: u32,
}

impl UserRow {
    pub fn plan(&self) -> wireshock_types::Plan {
        if self.paid_accounts >= 5 {
            wireshock_types::Plan::Pro
        } else {
            parse_plan(self.plan.as_deref().unwrap_or("free"))
        }
    }

    pub fn to_api(&self) -> wireshock_types::User {
        wireshock_types::User {
            id: self.id.clone(),
            email: self.email.clone(),
            name: self.name.clone(),
            avatar_url: self.avatar_url.clone(),
            created_at: self.created_at,
            is_admin: self.is_admin != 0,
            plan: self.plan(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AdminUserRow {
    pub id: String,
    pub email: String,
    pub name: Option<String>,
    pub is_admin: i64,
    pub email_verified: i64,
    pub paid_accounts: u32,
    #[serde(default)]
    pub plan: Option<String>,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub passkeys: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InviteRow {
    pub code: String,
    pub note: Option<String>,
    pub email: Option<String>,
    pub created_by: Option<String>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub used_by: Option<String>,
    pub used_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionRow {
    #[serde(default)]
    pub auth_generation: i64,
    pub id: String,
    pub user_id: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_seen_at: i64,
    pub user_agent: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChallengeRow {
    pub id: String,
    pub challenge: String,
    pub kind: String,
    pub user_id: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
    pub user_handle: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub invite: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PasskeyRow {
    #[serde(default)]
    pub auth_generation: i64,
    pub id: String,
    pub user_id: String,
    pub public_key: String,
    pub alg: i64,
    pub sign_count: i64,
    pub transports: Option<String>,
    pub name: String,
    pub backup_eligible: i64,
    pub backed_up: i64,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OAuthStateRow {
    pub state: String,
    pub kind: String,
    pub user_id: Option<String>,
    pub account_id: Option<String>,
    pub verifier: String,
    pub nonce: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub invite: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_split() {
        for (name, sql) in crate::GLOBAL_MIGRATIONS {
            let stmts = split_sql(sql);
            assert!(!stmts.is_empty(), "{name}");
            assert!(stmts.iter().all(|s| !s.contains("--")), "{name}");
        }
        assert_eq!(split_sql("A; -- x;y\nB;"), vec!["A", "B"]);
    }
}
