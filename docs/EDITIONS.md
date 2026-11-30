# WireShock editions

Updated 2026-11-30. This replaces the earlier "client-only hosted" plan; browser-only accounts were dropped.

WireShock is open source (**AGPL-3.0**). The PWA (`apps/web`) and the backend
core (`crates/wireshock-backend`) are shared by both editions. Only the thin
platform adapter differs.

| | **Hosted** — app.wireshock.com | **Self-hosted** |
|---|---|---|
| Backend | `apps/api`: Cloudflare Worker + one SQLite Durable Object per user, D1 for global data | `apps/server`: single native binary or Docker. One SQLite file per user, plus a global SQLite file. |
| Operated by | WireShock | You |
| Sign-in | Passkey, emailed 6-digit code or link (Cloudflare Email Service), Google | Passkey, emailed code or link (your SMTP), optional Google |
| Signups | Open | `invite` by default (first user is admin); configurable to `open` or `closed` |
| Providers | IMAP, POP3, SMTP; Gmail and Outlook via XOAUTH2 with the user's own OAuth app | Same |
| New mail detection | Durable Object alarms: no held sockets, for cost reasons. Faster while a client is connected; `background_sync_secs` per plan when closed. | IMAP IDLE: instant |
| Notifications | Web Push | Web Push |
| Limits | Per plan. **Free:** 2 accounts, 500 MB body cache, 5-min background checks, 25 MB sends. **Pro:** $5/month for 5 accounts, $1/month per additional account, 5 GB, 1 min, 35 MB. | Unlimited by default; per-plan limits configurable |

The web app reads `GET /api/info` (`ServerInfo`) for the instance name and
signup policy, and `GET /api/me/usage` for the plan and limits.

## OAuth redirect URIs (`<public_url>` = `https://app.wireshock.com` when hosted)

* Google (Web application client, scope `https://mail.google.com/`):
  `<public_url>/api/oauth/gmail/callback`. Publish the app ("In production") so
  refresh tokens don't expire after 7 days.
* Microsoft (Entra app registration, platform **Web**, with a client secret):
  `<public_url>/api/oauth/microsoft/callback`, scopes `offline_access
  https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send`.
  Connects over IMAP (`outlook.office365.com:993`) and SMTP (`smtp.office365.com:587`, STARTTLS) with XOAUTH2.
* Sign in with Google (WireShock's own client, scopes `openid email profile`):
  `<public_url>/api/auth/google/callback`.
