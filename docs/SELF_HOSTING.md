# Self-hosting WireShock

The self-hosted edition is a single Rust binary, `wireshock` (crate
`apps/server`). It serves the web app (PWA) and the `/api`, keeps your mail
cache in SQLite, syncs IMAP/POP3 accounts on the server (with IMAP IDLE for
instant new mail) and sends real Web Push notifications. There is no external
database or queue.

```
browser ──HTTPS──▶ reverse proxy (Caddy, nginx…) ──HTTP──▶ wireshock :8080 ──▶ IMAP/POP3/SMTP, Google/Microsoft OAuth, Web Push
                                                         └─ /data: global.db, tenants/<user>.db, secrets.toml
```

## Requirements

* Linux (x86_64 or arm64) with Docker, **or** the `wireshock` binary (build
  it with a recent stable Rust toolchain).
* A domain name and **HTTPS** in front of the server. Passkeys, push
  notifications, service workers and `Secure` cookies all require a secure
  origin. `http://localhost` works for testing only.
* Outbound network access to your mail providers: **993** (IMAPS), **995**
  (POP3S), **465/587** (SMTP), 143/110 if you use STARTTLS on those, and **443**
  (OAuth token endpoints, autoconfig lookups, Web Push services).
* About 50 MB RAM plus ~1–2 MB per connected account; disk for the mail
  cache (headers, snippets, up to 150 MB of message bodies per user).

## One-line Linux installer

On x86-64 or ARM64 Linux with Docker Engine and Docker Compose v2, run this
from an account that can use Docker:

```sh
(tmp=$(mktemp) && trap 'rm -f "$tmp"' EXIT && curl --proto '=https' -fsSL https://raw.githubusercontent.com/FriDev/wireshock/main/install.sh -o "$tmp" && sh "$tmp")
```

1. **Choose where to open WireShock.** For your own domain, enter a hostname
   such as `mail.example.com`. The installer can also take your server’s public
   static IPv4, print the exact DNS A record, and check whether it resolves.
   With a working IPv6 address, create an AAAA record and leave the IPv4 prompt
   blank. Allow inbound TCP ports 80 and 443 through the firewall (and forward
   them to the server if it is behind a router).
2. **Wait for automatic HTTPS.** The installer starts Caddy, which obtains and
   renews a publicly trusted certificate and redirects HTTP to HTTPS. The
   installer confirms when the certificate is ready. If DNS is still
   propagating, Caddy keeps retrying. Check the DNS records and published ports
   if setup stays pending.
3. **Create your administrator account.** Open the printed address and enter the
   setup code, your email, and optionally your name. Save a passkey when
   prompted. You can then connect your first mailbox.

Press Enter at the domain prompt to use `http://localhost:8080`. On a remote
host, forward that port with `ssh -N -L 8080:127.0.0.1:8080 user@server`.

If you already downloaded the installer, you can also supply your domain without
prompts:

```sh
sh install.sh --domain mail.example.com --public-ip 203.0.113.10
```

Replace the hostname and example IP with your own. The IP is optional. Choose
your permanent URL on the first install because browser passkeys belong to the
hostname on which they were created. The installer saves that URL and uses it
for Caddy and WireShock, including passkeys, invites, sign-in links, OAuth
callbacks, and push notifications.

The installer pulls a prebuilt image when available and builds from source
otherwise. It keeps Compose files under
`${XDG_DATA_HOME:-$HOME/.local/share}/wireshock` (override with
`WIRESHOCK_INSTALL_DIR`) and saves mail data and HTTPS certificates in named
Docker volumes. Rerun the same command to update WireShock. It reuses the
saved settings and data.

## Quick start with Docker

```sh
git clone https://github.com/FriDev/wireshock && cd wireshock
export WIRESHOCK_DOMAIN=mail.example.com      # DNS A/AAAA record → this host
export WIRESHOCK_SETUP_CODE=$(openssl rand -hex 24)
docker compose --profile tls up -d --build    # WireShock + Caddy (automatic HTTPS)
docker compose logs -f wireshock
```

Open `https://mail.example.com` and create the first account — **the first
user becomes the instance admin**. Set `WIRESHOCK_SETUP_CODE` before starting
to require a private code during setup. Keep the code available when you open
WireShock. Everyone after that needs an invite (default policy `invite`):

```sh
docker compose exec wireshock wireshock admin invite --note "for Alex"
```

The container runs as UID 10001; if you bind-mount a host directory instead
of the named volume, `chown 10001:10001` it first.

Without the `tls` profile only WireShock starts, listening on
`127.0.0.1:8080`; put your own reverse proxy in front of it.

Plain `docker run`:

```sh
docker build -t wireshock .
docker run -d --name wireshock --restart unless-stopped \
  -p 127.0.0.1:8080:8080 -v wireshock-data:/data \
  -e WIRESHOCK_PUBLIC_URL=https://mail.example.com \
  wireshock
```

## Quick start with the binary

```sh
cargo build --release -p wireshock-server         # build web first for an embedded UI:
                                                  #   (cd apps/web && trunk build --release)
sudo install -m755 target/release/wireshock /usr/local/bin/
sudo useradd --system --home-dir /var/lib/wireshock --shell /usr/sbin/nologin wireshock
sudo install -d -m750 /etc/wireshock
echo 'WIRESHOCK_PUBLIC_URL=https://mail.example.com' | sudo tee /etc/wireshock/wireshock.env
sudo cp deploy/wireshock.service /etc/systemd/system/
sudo systemctl enable --now wireshock
journalctl -u wireshock -f
```

The release binary embeds the web app built in `apps/web/dist` (feature
`embed-web`, on by default). If `apps/web/dist` was missing at build time a
placeholder page is embedded instead; serve a separately built PWA with
`--web-dir /path/to/dist` (or `WIRESHOCK_WEB_DIR`).

Commands:

| Command | What it does |
|---|---|
| `wireshock serve` (default) | Run the server. Generates missing secrets on first start. |
| `wireshock init` | Create the data directory, generate secrets, migrate the database. |
| `wireshock admin invite [--note T] [--email E] [--days N]` | Create a signup invite (prints code and link). `--days 0` = never expires. |
| `wireshock admin invites` | List invites. |
| `wireshock admin users` | List users. |
| `wireshock healthcheck [--url U]` | Probe `/healthz`; exit code 0 when healthy (used by the Docker image). |

Global flags: `--config <wireshock.toml>`, `--data-dir <dir>`, `--web-dir <dir>`.

## Configuration

Settings come from (later wins): built-in defaults → `wireshock.toml` (path
from `--config` / `WIRESHOCK_CONFIG`, else `./wireshock.toml` if present) →
`WIRESHOCK_*` environment variables.

| `wireshock.toml` key | Environment variable | Default | Meaning |
|---|---|---|---|
| `public_url` | `WIRESHOCK_PUBLIC_URL` | `http://localhost:<port>` | The exact origin users open (scheme + host [+ port], no path). Used for cookies, CSRF origin check, passkeys, OAuth redirect URIs, links in emails. |
| `bind` | `WIRESHOCK_BIND` | `0.0.0.0` | Listen address (`127.0.0.1` behind a local proxy). |
| `port` | `WIRESHOCK_PORT` | `8080` | Listen port. |
| `data_dir` | `WIRESHOCK_DATA_DIR` | `./data` (`/data` in Docker) | Databases and secrets. |
| `web_dir` | `WIRESHOCK_WEB_DIR` | embedded | Serve the PWA from this directory. |
| `signups` | `WIRESHOCK_SIGNUPS` | `invite` | `open` (anyone), `invite` (admin-issued codes), `closed` (no new users). The first user becomes admin. A configured setup code is required to claim a new instance. |
| — | `WIRESHOCK_SETUP_CODE` | — | Secret required to claim a fresh instance. The Linux installer generates it automatically. To secure a manual install, set a random code such as the output of `openssl rand -hex 24` before exposing the server. |
| `instance_name` | `WIRESHOCK_INSTANCE_NAME` | — | Shown in the app and as the passkey relying-party name. |
| `rp_id` | `WIRESHOCK_RP_ID` | host of `public_url` | WebAuthn RP ID (set to a parent domain to share passkeys across subdomains). |
| `log` | `WIRESHOCK_LOG` | `info` | Log filter, e.g. `info,wireshock_backend=debug`. |
| `log_format` | `WIRESHOCK_LOG_FORMAT` | `text` | `text` or `json`. |
| `allow_private_mail` | `WIRESHOCK_ALLOW_PRIVATE_MAIL` | `false` | Allow connections to private mail destinations. |
| `allow_plaintext_mail` | `WIRESHOCK_ALLOW_PLAINTEXT_MAIL` | `false` | Allow mail connections without TLS. |
| `trust_proxy` | `WIRESHOCK_TRUST_PROXY` | `never` | Use `X-Forwarded-For` for client IPs (rate limits) from `private` (loopback / LAN / Docker) peers, `always`, or `never`. |
| `sync_concurrency` | `WIRESHOCK_SYNC_CONCURRENCY` | `8` | Max account sync passes running at once (all users). |
| `idle` | `WIRESHOCK_IDLE` | `true` | Keep an IMAP IDLE connection per account inbox for instant mail. |
| `vapid_subject` | `WIRESHOCK_VAPID_SUBJECT` | `public_url` (https) | Contact for push services (`mailto:` or `https:`). |
| `dev` | `WIRESHOCK_DEV` | `false` | Development only: sign-in links/codes are returned in API responses. **Never enable on a public server.** |
| `[smtp] host` | `WIRESHOCK_SMTP_HOST` | — | SMTP server for sign-in emails. |
| `[smtp] port` | `WIRESHOCK_SMTP_PORT` | `587` | |
| `[smtp] security` | `WIRESHOCK_SMTP_SECURITY` | `tls` for 465, else `starttls` | `tls`, `starttls` or `none`. |
| `[smtp] username` / `password` | `WIRESHOCK_SMTP_USERNAME` / `WIRESHOCK_SMTP_PASSWORD` | — | SMTP AUTH credentials. |
| `[smtp] from` | `WIRESHOCK_SMTP_FROM` | `WireShock <noreply@<smtp host>>` | Sender of sign-in emails. |
| `[google_login] client_id` / `client_secret` | `WIRESHOCK_GOOGLE_CLIENT_ID` / `WIRESHOCK_GOOGLE_CLIENT_SECRET` | — | Optional "Sign in with Google" (see below). |
| `[plans.free]`, `[plans.pro]` | `WIRESHOCK_PLAN_FREE`, `WIRESHOCK_PLAN_PRO` (JSON object) | effectively unlimited | Per-plan limits, see [Plans and limits](#plans-and-limits). |
| — | `WIRESHOCK_MASTER_KEY`, `WIRESHOCK_VAPID_PRIVATE_KEY` | from `secrets.toml` | Override the generated secrets (e.g. from a secret manager). |

Example `wireshock.toml`:

```toml
public_url = "https://mail.example.com"
bind = "127.0.0.1"
port = 8080
data_dir = "/var/lib/wireshock"
signups = "invite"
instance_name = "Family mail"

[smtp]
host = "smtp.fastmail.com"
port = 465
username = "me@example.com"
password = "app-password"
from = "WireShock <me@example.com>"
```

### Secrets

On first start (or `wireshock init`) WireShock writes `<data_dir>/secrets.toml`
with mode 0600:

* `master_key` — every stored mail password / OAuth refresh token is
  encrypted with AES-256-GCM under a per-user key derived from it. **If you
  lose it, all connected accounts must be re-added; if it leaks, together with
  the database, so do the credentials.**
* `vapid_private_key` / `vapid_public_key` — the server's Web Push identity.
  Changing them silently invalidates existing push subscriptions.

Secrets are never logged.

## Reverse proxy and HTTPS

Any proxy works if it forwards WebSockets (`/api/events`) and the `Host`
header, and sets `X-Forwarded-For`. Set `public_url` to the external
`https://` origin — the CSRF check compares the browser's `Origin` with it.

* **Caddy** (`deploy/Caddyfile`): `mail.example.com { reverse_proxy 127.0.0.1:8080 }`.
* **nginx**:

  ```nginx
  location / {
      proxy_pass http://127.0.0.1:8080;
      proxy_http_version 1.1;
      proxy_set_header Upgrade $http_upgrade;
      proxy_set_header Connection "upgrade";
      proxy_set_header Host $host;
      proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
      proxy_read_timeout 1h;            # event WebSocket
      client_max_body_size 40m;         # attachments
  }
  ```

WireShock compresses responses itself and sends the app's security headers
(CSP, COOP, …) on the PWA, with `connect-src` limited to the server's own
origin and its `ws(s)://` event socket — all mail traffic goes through the
server.

## Signups, admins and invites

* `signups = "open"`: anyone who can reach the server can create an account.
* `signups = "invite"` (default): new users need an invite code. Create one
  with `wireshock admin invite` or the admin API; share the printed link
  (`<public_url>/#/signup?invite=CODE`). Codes are single-use and expire after
  7 days by default; `--email` restricts a code to one address.
* `signups = "closed"`: nobody new can sign up.
* The **first** user becomes admin and uses the setup code if one is configured.

Admin API (session of an admin user; mutating calls need the
`X-WireShock: 1` header like every other API call):

| Method & path | Body → Response |
|---|---|
| `GET /api/admin/users` | → `Vec<AdminUser>` |
| `GET /api/admin/invites` | → `Vec<Invite>` |
| `POST /api/admin/invites` | `NewInvite {note?, email?, expires_in_days?}` → `Invite` |
| `DELETE /api/admin/invites/:code` | → `OkResponse` |
| `PATCH /api/admin/users/:id` | `UpdateUser {plan?}` → `AdminUser` |

Signup endpoints take the code in `invite_code` of `PasskeySignupRequest`
(`POST /api/auth/passkey/signup/options`) and `MagicLinkRequest`
(`POST /api/auth/magic-link`) — the legacy key `invite` is also accepted — and
as `?invite=` on `GET /api/auth/google/start`. Errors use codes
`invite_required` / `signups_closed`.

## Plans and limits

Every user has a plan (`free` by default, `pro` reserved for the paid hosted
plan). Each plan has four limits:

| Limit | Meaning | Self-hosted default | Hosted free / pro |
|---|---|---|---|
| `max_accounts` | connected mail accounts | 1000 | 10 / 50 |
| `cache_bytes` | message-body cache per user (LRU) | 1 TB | 500 MB / 5 GB |
| `background_sync_secs` | sync cadence while no app is open (push subscribers) | 300 | 300 / 60 |
| `max_send_bytes` | size of one outgoing message incl. attachments | 1 GB (requests are capped at 40 MB anyway) | 25 MB / 35 MB |

Override any field per plan:

```toml
[plans.free]
max_accounts = 5
cache_bytes = 1073741824      # 1 GB
```

or `WIRESHOCK_PLAN_FREE='{"max_accounts":5}'`. Hitting a limit returns HTTP 403
`{"code":"limit_reached","message":…}`. Users see their plan and usage at
`GET /api/me/usage`; admins change a plan with
`PATCH /api/admin/users/:id {"plan":"pro"}`.

## Sign-in emails (magic links + codes)

Configure `[smtp]` so WireShock can email sign-in links. Each email contains
a link and a 6-digit code (15-minute expiry, single use, 10 attempts). Any
SMTP submission service works (your mail provider with an app password,
Fastmail, Postmark, SES, Mailgun…). Without SMTP, sign-in links are written to
the server log at `WARN` level — enough for a single-user instance; passkeys
work without email.

## Mail accounts on the server

Users add accounts in the app. The server connects with TLS (or STARTTLS) and
verifies certificates against the Mozilla root store. IMAP inboxes are watched
with IDLE (re-issued every 25 minutes, reconnecting with backoff); all folders
and POP3 accounts are also synced every 5 minutes (every minute while the app
is open). Message bodies are cached per user up to the plan's `cache_bytes`
(least recently opened evicted first).

### Gmail (bring your own Google OAuth client)

Password (app password) login over IMAP also works; OAuth is recommended.

1. <https://console.cloud.google.com> → create a project → **APIs & Services
   → OAuth consent screen**: External, app name, your email. Under
   **Audience**, **Publish app** (otherwise Google expires refresh tokens after
   7 days). Add scope `https://mail.google.com/`.
2. **Clients → Create client → Web application**. Authorized redirect URI:

   ```
   https://mail.example.com/api/oauth/gmail/callback
   ```

3. Paste the client ID and secret into WireShock → Connect → Google consent.

### Outlook.com / Hotmail / Microsoft 365 (bring your own Entra app)

Microsoft has disabled password login for IMAP/SMTP; use OAuth:

1. <https://entra.microsoft.com> → **App registrations → New registration**.
   Supported account types: *Accounts in any organizational directory and
   personal Microsoft accounts* (or only your tenant).
2. Platform **Web**, redirect URI:

   ```
   https://mail.example.com/api/oauth/microsoft/callback
   ```

3. **Certificates & secrets → New client secret**; copy the *value*.
4. **API permissions → Add → APIs my organization uses → Office 365
   Exchange Online** (or "Microsoft Graph" listing): delegated
   `IMAP.AccessAsUser.All`, `SMTP.Send`, plus `offline_access`. (WireShock
   requests `offline_access https://outlook.office.com/IMAP.AccessAsUser.All
   https://outlook.office.com/SMTP.Send`.)
5. In WireShock enter the application (client) ID, the tenant (`common`,
   `consumers`, `organizations` or your tenant ID) and the client secret.

WireShock connects to `outlook.office365.com:993` (IMAP, TLS) and
`smtp.office365.com:587` (STARTTLS) with XOAUTH2. Microsoft 365 admins may
need to enable *Authenticated SMTP* for the mailbox. Client secrets expire
(max. 24 months) — renew them in Entra and update the account.

### Optional: "Sign in with Google" for WireShock itself

Create a separate Google OAuth client (Web application, scopes `openid email
profile` only) with redirect URI
`https://mail.example.com/api/auth/google/callback` and set
`WIRESHOCK_GOOGLE_CLIENT_ID` / `WIRESHOCK_GOOGLE_CLIENT_SECRET`.

## Backups

Everything lives in the data directory:

```
/data/secrets.toml          master key + VAPID keys  ← back up, keep private
/data/global.db             users, passkeys, sessions, invites
/data/tenants/<user>.db     per user: accounts (encrypted credentials), mail cache, settings, push subscriptions
```

Databases use SQLite WAL mode. For a consistent copy either stop the server
briefly, or use SQLite's online backup while it runs:

```sh
for db in /data/global.db /data/tenants/*.db; do
  sqlite3 "$db" ".backup '/backup/$(basename "$db")'"
done
cp /data/secrets.toml /backup/
```

The mail cache can always be re-downloaded from your providers; what matters
are `secrets.toml` and the account rows (credentials). Users can additionally
download an encrypted backup of their accounts in the app.

## Upgrading

```sh
git pull && docker compose --profile tls up -d --build     # Docker
# or: replace /usr/local/bin/wireshock and `systemctl restart wireshock`
```

Database migrations run automatically at start-up. Shutdown is graceful
(SIGTERM): open requests finish, event sockets close, IMAP connections are
dropped and re-established after the restart.

## Ports and firewall

| Direction | Port | Why |
|---|---|---|
| Inbound | 443 (and 80 for ACME) | Reverse proxy / Caddy |
| Inbound (local only) | 8080 | WireShock behind the proxy |
| Outbound | 993, 995, 143, 110 | IMAP/POP3 of your providers |
| Outbound | 465, 587 (25 rarely) | SMTP submission (sending, sign-in emails) |
| Outbound | 443 | OAuth token endpoints, autoconfig (Mozilla ISPDB, DNS-over-HTTPS), Web Push services |

Some cloud providers block outbound SMTP by default; ask them to lift the
block for 465/587 if sending fails with timeouts.

## Health and logs

* `GET /healthz` → `200 ok` when the database is reachable.
* `GET /api/info` → `ServerInfo` (name, version, signup policy, public URL,
  push availability) — the web app uses it to detect the self-hosted edition.
* Logs go to stdout (`WIRESHOCK_LOG_FORMAT=json` for structured logs).


## Email open tracking

Open tracking is available when `open_tracking_enabled = true` (or
`OPEN_TRACKING_ENABLED=true`) and `public_url` is HTTPS. Enable this only
when recipients' mail clients and image proxies can reach that URL. The
`/api/open-tracking/pixel/` path must be publicly accessible. Keep it out
of reverse-proxy request logs and caching rules.

Each user can opt in under **Settings → General → Open tracking**, with a
per-message override in the composer for mailboxes with a Sent folder.
Changing the default affects future sends. Activity expires after 30 days and records image fetches for the
message as a whole. The server stores no recipient IP addresses or user agents
for this feature.
