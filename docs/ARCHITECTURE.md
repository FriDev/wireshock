# WireShock — Architecture

WireShock is a fast, free (AGPL-3.0), multi-account webmail client: one
Leptos PWA (`apps/web`) plus one Rust backend **core** (`crates/wireshock-backend`)
that runs on two platforms through thin adapters:

* **Hosted** — `app.wireshock.com` on Cloudflare Workers (`apps/api`):
  Durable Object per user + D1, alarm-driven sync, open signups.
* **Self-hosted** — the native `wireshock` binary (`apps/server`): tokio +
  axum + rusqlite, IMAP IDLE, single binary / Docker. See
  [SELF_HOSTING.md](SELF_HOSTING.md).

Both expose the same HTTP API and features (IMAP/POP3/SMTP, Gmail and
Outlook via XOAUTH2, Web Push, search, offline delta sync).

```
Browser (Leptos/WASM PWA) ──HTTPS/JSON + WS events──▶ adapter ──▶ wireshock-backend (core)
                                                       │            ├─ router: auth, sessions, CSRF, admin
 apps/api (Cloudflare)                                 │            ├─ tenant actor: store, sync, actions, send, push
   Worker: /api/* → core router, assets binding         │            └─ platform traits (below)
   DO `Tenant`: core tenant actor, alarms, hib. WS      │
   D1: global DB                                        │
 apps/server (native)                                  │
   axum: /api/* → core router on a LocalSet pool,       ▼
   /api/events WS, /healthz, embedded PWA          IMAP / POP3 / SMTP servers, Google & Microsoft OAuth, Web Push
   one thread + current-thread runtime per tenant
   rusqlite: data/global.db, data/tenants/<user>.db
```

## Repository layout (monorepo, `FriDev/wireshock`)

| Path | What |
|---|---|
| `crates/wireshock-types` | Shared serde API contract (web ⇄ backend). **Source of truth for JSON shapes.** |
| `crates/wireshock-mail` | Runtime-agnostic IMAP (incl. IDLE) / POP3 / SMTP clients over any `AsyncRead + AsyncWrite`, MIME, threading, smart-inbox classifier, autoconfig, OAuth URL/body helpers. Compiles to wasm32. |
| `crates/wireshock-backend` | Backend core: router + handlers, auth (passkeys, magic link + 6-digit code, Google, signup policy), admin, tenant actor + SQL schema/store, sync engine, Web Push crypto, search, autoconfig, mailer templates. Compiles to wasm32 and native. Global SQL migrations in `migrations/global/`. |
| `apps/api` | Cloudflare adapter (workers-rs): Worker entry, `Tenant` Durable Object, D1 / DO SQL / `connect()` / `fetch` / Email Service bindings. |
| `apps/server` | Native adapter: `wireshock` binary (axum, rusqlite, tokio-rustls, reqwest), config/secrets, tenant actor threads, static PWA, CLI. |
| `apps/web` | Leptos 0.8 CSR app built with Trunk; PWA (manifest, service worker, offline). |
| `Dockerfile`, `docker-compose.yml`, `deploy/` | Self-hosting packaging (image, Caddy, systemd). |
| `docs` | Spec, architecture, editions, self-hosting. |

## Platform abstraction

The core is written against `!Send` traits (`crates/wireshock-backend/src/platform.rs`);
futures run single-threaded per tenant on both platforms.

| Trait | Cloudflare (`apps/api`) | Native (`apps/server`) |
|---|---|---|
| `TenantSql` (sync) | DO `storage().sql()` | rusqlite, `tenants/<user>.db` (WAL) |
| `GlobalSql` (async) | D1 `wireshock-global` | rusqlite `global.db` behind a mutex |
| `HttpClient` | `Fetch` | reqwest (rustls, webpki roots) |
| `Net` / `MailStream` | `connect()` Socket, `start_tls()` | tokio TCP + tokio-rustls (STARTTLS upgrade) |
| `Runtime` (timers) | `Delay` | tokio |
| `TenantHost` (alarm, broadcast, spawn, sync slot, destroy) | DO alarm, hibernatable WebSockets, `wait_until` | actor thread: timer loop, axum WebSockets via broadcast channel, `spawn_local`, global semaphore |
| `Tenants` (router → tenant) | DO stub fetch + `X-WS-User` | mpsc to the actor thread |
| `Mailer` | Email Service binding (or core SMTP / Resend) | core SMTP (`[smtp]` config) |

Clock and RNG are `cfg`-selected in `util` (`js_sys::Date` / `getrandom` with
`js` on wasm32). `/api/events` is authorised by the core router, which
returns `Upgrade::Events{user_id}`; each adapter accepts the socket itself.

Platform-specific policy is configuration (`Config`, `SyncPolicy`):

| | Cloudflare | Native |
|---|---|---|
| Held mail sockets | never (a DO with an open socket can't hibernate) | IMAP IDLE on every IMAP inbox |
| Pass cadence | 60 s foreground / 5 min with push subs / 15 min idle | 60 s foreground / 5 min otherwise |
| Pass budget | 25 s | 60 s |
| Concurrency | 4 accounts per DO (6 sockets/invocation) | 4 per tenant + global `sync_concurrency` |
| Signups | `open` | `invite` by default (first user = admin) |
| Plan limits | free 2 accounts / 500 MB cache / 300 s background / 25 MB send; pro 5 plus purchased accounts / 5 GB / 60 s / 35 MB (vars `PLAN_FREE`, `PLAN_PRO`) | effectively unlimited (`[plans.*]`) |

## Plans and limits

Users have a `plan` (`free` default, `pro` reserved; `users.plan`, migration
`0003_plans.sql`). `Config::plans` maps each plan to `PlanLimits`
(`max_accounts`, `cache_bytes`, `background_sync_secs`, `max_send_bytes`).
The tenant actor caches its owner's plan (re-read every 60 s) and enforces:
account creation/import (`max_accounts`), body-cache LRU cap
(`cache_bytes`, after each fetch and every alarm), the background cadence
when no client is in the foreground (with push subscriptions; never faster
than the platform's idle cadence without them), and outgoing size
(`max_send_bytes`, text + attachments). Violations → 403 `limit_reached`.

## Storage

Global DB (D1 / `global.db`): `users` (incl. `is_admin`), `passkeys`,
`sessions`, `magic_links` (+ `code_hash`, `attempts`, `invite`),
`oauth_states`, `webauthn_challenges`, `rate_limits`, `invites`. Migrations:
`crates/wireshock-backend/migrations/global/*.sql` (wrangler applies them on
Cloudflare — it tracks applied files by name in `d1_migrations`, so the move
from `apps/api/migrations/` is transparent; the server applies them at
start-up, tracked in `schema_migrations`).

One private SQLite database per user (tenant id == user id): a Durable Object
(`user:<id>`) on Cloudflare, `data/tenants/<user_id>.db` natively. Each tenant
is served by a single-threaded actor, so store calls without an `.await` in
between are atomic.

Credentials are encrypted with AES-256-GCM using a key derived via
HKDF-SHA256 from the master key (`MASTER_KEY` secret / `secrets.toml`) and the
tenant id, with the account id as AAD. Never logged, never returned except by
`/api/accounts/export`.

## Tenant schema (SQLite)

```
meta(key TEXT PRIMARY KEY, value TEXT)            -- change_seq, schema_version, settings JSON
accounts(id TEXT PK, data TEXT /*Account JSON sans status*/, creds BLOB /*AES-GCM*/,
         status TEXT, seq INTEGER, sort_order INTEGER)
folders(id INTEGER PK, account_id, path, raw_path, name, delimiter, role, selectable,
        unread, total, uid_validity, uid_next, highest_modseq, synced_until /*oldest cached date*/,
        seq INTEGER, UNIQUE(account_id, raw_path))
messages(id INTEGER PK, account_id, folder_id, uid INTEGER /*IMAP UID; POP3: rowid*/,
         pop_uidl TEXT, thread_id, message_id_hdr, from_json, to_json, cc_json, subject,
         snippet, date, seen, flagged, answered, draft, has_attachments, category, size,
         modseq, seq INTEGER, UNIQUE(folder_id, uid))
bodies(message_id INTEGER PK, detail TEXT /*MessageDetail JSON*/, raw_size, fetched_at)  -- LRU capped
messages_fts USING fts5(subject, from_text, to_text, snippet, body, content='')
tombstones(seq INTEGER PK, kind TEXT, ref TEXT)    -- pruned after 30 days → client reset
ops(client_op_id TEXT PK, result TEXT, created_at)  -- idempotency, pruned after 7 days
scheduled(id INTEGER PK, account_id, request TEXT /*SendRequest*/, send_at)
push_subs(endpoint TEXT PK, p256dh, auth, device, created_at, failures)
```

Every write bumps `change_seq` and stamps `seq`; `GET /api/changes?since=`
returns rows with `seq > since` plus tombstones.

Cache window: newest **1,500 messages or 60 days** per folder for Inbox,
Sent, Archive/All; 300 for others. Older pages are fetched on demand via
`GET /api/messages?before=` (not stored in FTS). Bodies are cached on first
open (and prefetched for the newest 50 inbox messages); body cache capped at
~150 MB per tenant with LRU eviction.

Credentials are encrypted with AES-256-GCM using a key derived via
HKDF-SHA256 from secret `MASTER_KEY` and the tenant id. Never logged, never
returned except by `/api/accounts/export`.

## Sync algorithm (IMAP)

Per account per sync pass (tenant alarm, on demand, or triggered by IDLE):
1. Connect via the platform `Net` (implicit TLS or STARTTLS upgrade), auth
   (LOGIN or XOAUTH2 with a fresh access token — refreshed at the Google /
   Microsoft token endpoint when expiring, cached in memory and encrypted in
   `account_sync`; rotated Microsoft refresh tokens are persisted).
2. `ENABLE CONDSTORE QRESYNC` when available. `LIST` once per hour or when
   unknown folders appear; map roles via SPECIAL-USE + names.
3. Folder pass for Inbox (+ Sent, Drafts, Archive/All, Trash, Spam less often,
   other folders every 30 min): `STATUS`/`SELECT` with QRESYNC. If
   `uid_validity` changed → drop folder cache. New UIDs ≥ stored `uid_next` →
   `fetch_summaries` in batches of 100, previews in batches → insert.
   Flags: `CHANGEDSINCE highest_modseq` (or full FLAGS scan of cached UIDs
   without CONDSTORE, capped). Vanished: QRESYNC `VANISHED` or `UID SEARCH ALL`
   diff.
4. New unseen inbox messages → `ServerEvent::NewMail` to sockets + Web Push
   (respecting account `notify` mode: `people` only notifies Category::People).
5. Stay under limits: time-box a pass (`SyncPolicy::pass_budget_ms`);
   continue on the next alarm. A trigger arriving during a pass re-runs it.

IMAP IDLE (native only, `sync/idle.rs`): one watcher per IMAP account holds a
connection parked on INBOX (EXAMINE + IDLE), re-issues IDLE every 25 min with a
NOOP in between, reconnects with exponential backoff (5 s → 10 min), stops
on auth errors / servers without IDLE, and restarts when the account's
server settings change. `EXISTS`/`EXPUNGE`/`FETCH` → an inbox pass →
`ServerEvent::NewMail` + Web Push within ~1 s.

POP3: single INBOX folder, `UIDL` diff → `TOP n 30` for summaries →
`RETR` on open. Never deletes from server unless the user deletes.

Microsoft: IMAP + XOAUTH2 at `outlook.office365.com:993` / SMTP
`smtp.office365.com:587` (STARTTLS).

Gmail: IMAP + XOAUTH2 at `imap.gmail.com:993` / `smtp.gmail.com:465`; uses
`X-GM-THRID` for threads; Archive = move to `[Gmail]/All Mail`
(remove from INBOX); Sent is auto-saved by Gmail (don't APPEND).

Actions (`POST /api/messages/actions` and `POST /api/messages/actions/batch`)
apply optimistically in SQLite (bump seq), then execute coalesced remote
commands per account in one session through the unified provider adapter
framework (`crates/wireshock-backend/src/providers/`); on failure they revert
and emit `Changed`. On the client (`apps/web/src/sync.rs`), mutations apply
immediately to reactive state and are coalesced + debounced (updating the Undo
toast in place for destructive bursts like rapid `e` archiving, flushing
immediately on tab hide/`pagehide`, and coalescing queued outbox actions) so
rapid triage sends a single batched request instead of one request per press.

## Unified email provider adapter framework

`crates/wireshock-backend/src/providers/` defines two traits implemented by all
email backends:

* **`MailProvider`** (`sync`, `test_connection`, `fetch_older`, `fetch_raw`,
  `execute_actions`, `send_message`, `after_send`, `save_draft`, `search`) plus
  declarative **`ProviderCapabilities`** (`folders`, `drafts`, `fetch_older`,
  `server_search`, `idle`, `archive_via_all_mail`, `auto_saves_sent`,
  `deduplicates_all_mail`, `supports_gmail_raw_search`).
* **`OAuthProvider`** (`kind`, `default_servers`, `validate_creds`,
  `extract_client` / `merge_saved_client`, `authorize_url`,
  `code_exchange_request`, `finish_creds`, `refresh_request`,
  `rotate_refresh_token`).

Built-in adapters: `gmail` (IMAP+SMTP + Google OAuth + All Mail / Sent /
`X-GM-RAW` semantics), `outlook` (IMAP+SMTP + Microsoft Entra OAuth with
refresh-token rotation), `imap` (standard IMAP+SMTP for Fastmail, iCloud,
Yahoo, Zoho, custom servers), and `pop3` (POP3+SMTP). Core subsystems resolve
providers via `providers::for_account` / `providers::oauth_by_kind` /
`providers::oauth_for_creds`.

## HTTP API (all JSON, types in `wireshock-types`)

Auth cookie: `ws_session` (HttpOnly, Secure on https, SameSite=Lax, 30 days, rolling).
All `/api/*` except info/auth/push-vapid require a session → 401
`ApiError{code:"unauthorized"}`. CSRF: mutating requests must send
`X-WireShock: 1` header (custom header ⇒ preflight-protected) and
same-origin.

| Method & path | Body → Response |
|---|---|
| `GET /api/info` | → `ServerInfo` (no auth; edition detection) |
| `GET /api/auth/session` | → `SessionInfo` (`user.is_admin`) |
| `POST /api/auth/magic-link` | `MagicLinkRequest` (`invite_code`) → `OkResponse` (rate-limited; email has link + 6-digit code) |
| `GET /api/auth/magic/verify?token=` | sets cookie, 302 → `/` |
| `POST /api/auth/email-code/verify` | `EmailCodeVerify` → `SessionInfo` (sets cookie; 15 min, 10 attempts) |
| `POST /api/auth/passkey/signup/options` | `PasskeySignupRequest` (`invite_code`) → `PasskeyOptions` |
| `POST /api/auth/passkey/signup/finish` | `PasskeyFinish` → `SessionInfo` |
| `POST /api/auth/passkey/login/options` | `{}` → `PasskeyOptions` (discoverable creds) |
| `POST /api/auth/passkey/login/finish` | `PasskeyFinish` → `SessionInfo` |
| `POST /api/auth/passkey/register/options` / `finish` | signed-in add passkey |
| `GET /api/auth/passkeys` / `DELETE /api/auth/passkeys/:id` | `Vec<PasskeyInfo>` |
| `GET /api/auth/google/start?invite=` | 302 to Google (instance's own client, openid email profile) |
| `GET /api/auth/google/callback` | sets cookie, 302 → `/` |
| `POST /api/auth/logout` | → `OkResponse` |
| `DELETE /api/me` | delete user + tenant storage |
| `GET /api/me/usage` | → `Usage {plan, limits, accounts, cache_bytes}` |
| `GET /api/admin/users` · `PATCH /api/admin/users/:id` · `GET/POST /api/admin/invites` · `DELETE /api/admin/invites/:code` | admin only: `AdminUser`, `UpdateUser {plan}`, `Invite`, `NewInvite` |
| `GET /api/autoconfig?email=` | → `AutoConfig` |
| `GET /api/accounts` | → `Vec<Account>` |
| `POST /api/accounts/test` | `NewAccount` → `TestAccountResult` |
| `POST /api/accounts` | `NewAccount` → `CreateAccountResponse` (403 `limit_reached` beyond `max_accounts`) |
| `PATCH /api/accounts/:id` | `UpdateAccount` → `Account` |
| `DELETE /api/accounts/:id` | → `OkResponse` |
| `POST /api/accounts/:id/reauth` | → `CreateAccountResponse` (new Google/Microsoft authorize_url) |
| `GET /api/accounts/export` | → `AccountsExport` |
| `POST /api/accounts/import` | `AccountsExport` → `Vec<Account>` (duplicates skipped) |
| `GET /api/oauth/{gmail,microsoft}/callback?code&state` | finishes the OAuth connect, 302 → `/#/accounts/<id>?connected=1` |
| `GET /api/changes?since=&limit=` | → `Changes` |
| `GET /api/messages?folder_id=\|view=&before=&limit=` | → `MessagePage` |
| `GET /api/messages/:id` | → `MessageDetail` (fetches+caches body) |
| `GET /api/messages/:id/attachments/:part_id` | binary, `Content-Disposition` |
| `GET /api/threads/:thread_id` | → `Thread` |
| `POST /api/messages/actions` | `ActionRequest` → `OkResponse` |
| `POST /api/messages/actions/batch` | `BatchActionRequest` → `OkResponse` |
| `POST /api/send` | `SendRequest` → `SendResponse` |
| `GET /api/search?q=&account_id=&limit=` | → `SearchResults` |
| `POST /api/sync?account_id=` | trigger sync → `OkResponse` |
| `GET /api/events` | WebSocket upgrade → `ServerEvent` stream, accepts `ClientEvent` |
| `GET /api/settings` / `PUT /api/settings` | `Settings` |
| `GET /api/push/vapid` | → `VapidKey` |
| `POST /api/push/subscribe` / `unsubscribe` | `PushSubscription` → `OkResponse` |
| `POST /api/push/test` | sends a test notification |

The core router forwards tenant-scoped requests through `Tenants`; on
Cloudflare that is the DO `user:<id>` with the authenticated user id in an
internal header (`X-WS-User`; client-supplied `x-ws-*` headers are stripped),
natively a channel to the user's actor thread. Mutating requests may carry
`X-Client-Op-Id` for idempotent replay.

## Auth

* **Passkeys** (WebAuthn L3), verified in Rust: attestation `none`;
  `clientDataJSON` (type, challenge, origin == `app_origin`),
  `authenticatorData` (rpIdHash of the RP ID, UP/UV flags, signCount), COSE
  keys ES256 (p256), EdDSA (ed25519-dalek), RS256 (rsa). Discoverable
  credentials for username-less login. RP ID: `wireshock.com` hosted; the
  public URL host self-hosted.
* **Magic link + code**: one email carries a 15-minute single-use link and a
  6-digit code (`POST /api/auth/email-code/verify`, max 10 wrong attempts per
  code; SHA-256 hashes stored). Delivered by the adapter's `Mailer` (Email
  Service binding / SMTP / Resend). Email sign-in requires a mailer outside development. In
  dev mode it is also returned (`dev_link`, `dev_code`).
* **Sign in with Google**: the instance's own OAuth client, scopes
  `openid email profile`. Hidden when unset.
* Accounts are linked by verified email (first verification of an unverified
  passkey-created account revokes earlier passkeys/sessions).
* **Signup policy** (`open` / `invite` / `closed`): the first user can always
  sign up and becomes admin; in `invite` mode new users need an unused,
  unexpired invite (optionally bound to an email), consumed atomically at
  account creation (passkey, magic link/code, Google).

## OAuth for mail accounts (bring-your-own client)

* **Gmail**: Google Cloud OAuth client (Web application), redirect URI
  `<origin>/api/oauth/gmail/callback`, scope `https://mail.google.com/`,
  code flow + PKCE, offline access. Publish the app to avoid 7-day refresh
  token expiry. App-password IMAP also works.
* **Microsoft** (Outlook.com / Microsoft 365): Entra app, platform Web,
  redirect URI `<origin>/api/oauth/microsoft/callback`, client secret, scopes
  `offline_access https://outlook.office.com/IMAP.AccessAsUser.All
  https://outlook.office.com/SMTP.Send`, code flow + PKCE. Autoconfig marks
  Outlook domains `oauth_available`.
* Every account syncs through a backend (hosted or self-hosted); the PWA
  never talks to mail providers directly.

Step-by-step setup: [SELF_HOSTING.md](SELF_HOSTING.md#mail-accounts-on-the-server).

## Notifications

* **Web Push** (RFC 8030/8291/8292): VAPID keypair (Cloudflare secrets
  `VAPID_PRIVATE_KEY` + `VAPID_SUBJECT`; self-hosted: generated into
  `secrets.toml`). Payload `PushPayload` encrypted with
  aes128gcm in Rust (p256 ECDH + HKDF + AES-GCM). Remove subscription on
  404/410.
* Service worker `push` → `showNotification(title,{body, tag, data.url,
  badge, icon, renotify})`, `notificationclick` focuses/opens the URL.
  App badge via `navigator.setAppBadge(unread_total)` where supported.
* Each subscribed device receives eligible Web Push. A focused client shows
  an in-app toast from the event socket, and its service worker displays a
  short-lived silent notification. The Settings test sends an alert to the
  browser subscription that requested it.

### Hosted Gmail mailbox events

For each Google Cloud project whose Gmail OAuth accounts should receive
near-real-time updates, enable the Gmail and Pub/Sub APIs, create a topic in
that project, and grant the topic's Pub/Sub Publisher role to
`gmail-api-push@system.gserviceaccount.com`. Set `GMAIL_PUSH_TOPICS` to a JSON
object mapping the number at the start of the OAuth client ID to the full
topic path, for example
`{"1234567890":"projects/example-project/topics/wireshock-gmail"}`.

Create a wrapped, authenticated push subscription on each topic. Use
`<app-origin>/api/hooks/gmail` as both the endpoint and the token audience.
Configure the same push service account for these subscriptions and set
`GMAIL_PUSH_SERVICE_ACCOUNT` to its email. Apply global database migrations
before deploying. The Worker verifies the signed token and uses the event to
wake an inbox sync. It renews watches daily during the tenant's scheduled
sync. Existing accounts on matching OAuth projects pick up the watch on a
scheduled pass. Scheduled sync also covers accounts without a configured
topic and recovers from delayed or dropped events. Self-hosted installations
use IMAP IDLE for immediate inbox changes.

[Google's Gmail watch setup](https://developers.google.com/workspace/gmail/api/guides/push) ·
[Authenticated Pub/Sub push](https://cloud.google.com/pubsub/docs/authenticate-push-subscriptions)
* iOS: Web Push only works for PWAs added to the Home Screen (iOS ≥16.4);
  onboarding shows an "Add to Home Screen" hint on iOS Safari.

## Offline / PWA

* Service worker (`apps/web/public/sw.js`, plain JS): precache app shell
  (index.html, wasm, js, css, icons, fonts — list injected at build with
  content hashes), stale-while-revalidate for shell, network-only for `/api`
  (the app handles API caching itself), offline fallback to cached shell.
* App data cache in **IndexedDB** (`wireshock` DB): `accounts`, `folders`,
  `messages` (by id; indexes on `[folder_id+date]`, `thread_id`,
  `account_id`), `bodies` (LRU ~50 MB), `meta` (cursor, settings),
  `outbox` (queued `ActionRequest` / `SendRequest` with `client_op_id`),
  `drafts`.
* UI renders from IndexedDB first (instant start), then applies
  `/api/changes` deltas. Mutations apply locally + enqueue; the outbox drains
  when online (`online` event, Background Sync `sync` event where supported,
  and on app start). Offline banner + "queued" chips on pending items.

## Performance budget

* First load (cold, 4G): < 1.5 s to interactive shell; wasm < 900 KB brotli.
* Warm start: inbox rendered from IndexedDB < 150 ms.
* Message list virtualized (windowed rendering) — smooth 60 fps on 10k rows.
* API p50 < 50 ms for cached reads (tenant SQLite).

## Environments

| | Runs | URL | Global DB |
|---|---|---|---|
| dev (Cloudflare) | `cd apps/api && npx wrangler dev` (local DO/D1; `npx wrangler d1 migrations apply wireshock-global --local` first) | http://localhost:8787 | local D1 |
| dev (native) | `WIRESHOCK_DEV=1 cargo run -p wireshock-server -- serve --web-dir apps/web/dist` | http://localhost:8080 | `./data/global.db` |
| production (hosted) | Worker `wireshock-app` (`worker-build --release`) | app.wireshock.com | D1 `wireshock-global` |
| self-hosted | `wireshock` binary / Docker image | operator's domain | `<data>/global.db` |

End-to-end testing against `cargo run -p wireshock-mail --example fake_server -- --imap 1143 --smtp 1025 --no-smtp-sent`
(user `test@example.com` / `test`, security `none`) works with both adapters.
