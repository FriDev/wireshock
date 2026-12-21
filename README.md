<p align="center">
  <img src="apps/web/public/logo-mark.svg" width="72" height="72" alt="WireShock logo">
</p>

<h1 align="center">WireShock</h1>

<p align="center"><strong>Every inbox. One fast place.</strong><br>
A calm, fast, multi-account email client &amp; AI-safe MCP server written in Rust. Use the hosted version, or self-host unlimited forever.</p>

<p align="center">
  <a href="https://app.wireshock.com">Hosted app</a> ·
  <a href="https://app.wireshock.com/?demo">Live demo</a> ·
  <a href="https://wireshock.com/mcp">MCP &amp; AI agents</a> ·
  <a href="docs/SELF_HOSTING.md">Self-hosting</a> ·
  <a href="https://wireshock.com">Website</a>
</p>

---

## Try it in 30 seconds

- **No account, no real mail:** open the [interactive demo](https://app.wireshock.com/?demo). It runs on sample mailboxes, shows the unified inbox, Smart Inbox bundles and keyboard shortcuts, and never asks you to connect an account. When you like it, [create a free account](https://app.wireshock.com).
- **Let an agent report first:** the [weekly inbox sweep guide](https://wireshock.com/guides/ai-inbox-sweep) walks through connecting an MCP client (Claude Code, Codex, Cursor) with the **Read only** preset and pasting a prompt that begins *"Do a read-only inbox sweep… Change nothing."* The agent groups newsletters and notifications by sender and proposes changes. Nothing changes until you switch to **Review changes** and approve each request in WireShock. Note that anything the agent reads is sent to its model provider. The agent connection needs a real account (hosted or self-hosted); the demo does not include it.
- **Prefer to run it yourself?** See [Self-hosting](#self-hosting). Hosted Free and self-hosted run the same code.

## Features

- **Smart inbox & Jev auto-categorization.** Unified inbox across Gmail, Outlook, iCloud, Fastmail, and any IMAP/POP3 account. Describe custom categories in plain English and let a BYOK decision model like **Jev** sort incoming mail automatically while manual sender rules always win.
- **The safest AI-agent MCP server (`/api/mcp`).** Connect Claude Code, Codex, Cursor, Antigravity, TurnPanel, or Google ADK with per-client granular permissions (**Don't allow / Ask for permission / Allow all**). Every send, schedule, or delete waits for your one-time human approval in the signed-in UI. See [AI & MCP setup](docs/AI.md) and [wireshock.com/mcp](https://wireshock.com/mcp).
- **BYOK AI reply drafts.** 100% opt-in drafting with your own API key (OpenRouter, OpenCode Go, OpenAI-compatible providers) and one-click revisions.
- **Fast and offline-first.** An installable PWA with a Rust/WebAssembly UI. The message list is virtualized and opens instantly from IndexedDB. Changes made offline queue locally and sync on reconnect.
- **Real multi-account support.** Fast 2-minute Gmail App Password / standard IMAP setup alongside Bring-Your-Own OAuth for Gmail & Outlook/M365. Per-account colors, signatures, and people-only notifications.
- **Keyboard-first & Inbox Zero.** Desktop shortcuts (`j`/`k`, `e`, `s`, `r`, `c`, `/`, `⌘K` command palette), natural-language snooze, DKIM-verified one-click unsubscribe, inline `.ics` calendar RSVPs, and opt-in open tracking.
- **Dedicated Android APK + mobile PWA.** Actionable push notifications (choose two actions from Reply, Mark as read, Archive) on Android plus Web Push on desktop and iOS 16.4+.
- **One-click encrypted backup** of your account logins to move between browsers or servers.

## Editions & Pricing

| | **Hosted Free** ([app.wireshock.com](https://app.wireshock.com)) | **Hosted Pro** | **Self-hosted** |
|---|---|---|---|
| Price | **$0 forever** | **$5/month** (+$1/extra account) | **$0 forever** (AGPL-3.0) |
| Mail accounts | Up to **2 accounts** | **5 accounts** (+$1/mo each extra) | **Unlimited** |
| Mail cache | **500 MB** | **5 GB** (10× Free) | **Unlimited** |
| Background sync | Every **5 minutes** | Every **1 minute** | **Real-time IMAP IDLE** |
| Max send size | **25 MB** | **35 MB** | Server-configurable |
| Built-in MCP & BYOK AI | Included | Included | Included (`/api/mcp`) |
| Isolation | Separate SQLite DB per user | Separate SQLite DB per user | Separate SQLite DB per user |

Both editions run the exact same open-source code: one PWA and one Rust backend core, with a thin platform adapter for each. See [docs/EDITIONS.md](docs/EDITIONS.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Self-hosting

On Linux with Docker and the Docker Compose v2 plugin, paste this into your terminal:

```sh
(tmp=$(mktemp) && trap 'rm -f "$tmp"' EXIT && curl --proto '=https' -fsSL https://raw.githubusercontent.com/FriDev/wireshock/main/install.sh -o "$tmp" && sh "$tmp")
```

Enter a domain for automatic HTTPS or press Enter for a localhost install. Open the address the installer prints, enter the setup code, and create your administrator passkey. See the [self-hosting guide](docs/SELF_HOSTING.md) for manual installs and configuration.

The installer pulls a prebuilt image from `ghcr.io/fridev/wireshock` and, when that registry is unavailable or requires a login (for example an anonymous `docker pull` is denied), automatically downloads the source and builds the image locally. The first build takes several minutes. To build from source yourself:

```sh
git clone https://github.com/FriDev/wireshock.git && cd wireshock
export WIRESHOCK_SETUP_CODE=$(openssl rand -hex 24)   # required during first setup; keep it
docker compose up -d --build        # http://127.0.0.1:8080; use --profile tls + WIRESHOCK_DOMAIN for HTTPS
```

## Android APK

The dedicated Android APK opens the live WireShock app in a Trusted Web Activity and delivers native actionable Web Push notifications — choose two actions from **Reply**, **Mark as read**, and **Archive**. It works with both `app.wireshock.com` and self-hosted instances. See [Android build and server setup](apps/android/README.md).

## Repository layout

| Path | |
|---|---|
| `apps/web` | The PWA (Leptos 0.8, Trunk, service worker, IndexedDB offline cache) |
| `crates/wireshock-backend` | Backend core: API, auth (passkeys, email codes, Google), sync engine, push, search, MCP server with per-client permissions & human approvals. Platform-agnostic. |
| `apps/android` | Dedicated Android APK wrapper and actionable notification replies |
| `apps/server` | Self-hosted adapter (axum, SQLite per user, IMAP IDLE) |
| `apps/api` | Hosted adapter (Cloudflare Worker, Durable Objects, D1, Stripe billing) |
| `crates/wireshock-mail` | IMAP / POP3 / SMTP clients, MIME, threading, smart-inbox classifier, autoconfig. Runtime-agnostic and compiles to wasm. |
| `crates/wireshock-types` | Shared JSON API types |
| `docs` | Architecture, editions, AI/MCP permissions, self-hosting |

## Development

```sh
# toolchain: stable Rust + wasm32-unknown-unknown target, trunk, wasm-bindgen-cli
rustup target add wasm32-unknown-unknown
cargo install trunk wasm-bindgen-cli

cargo test --workspace                         # unit + transcript tests
cargo run -p wireshock-mail --example fake_server -- --imap 1143 --smtp 1025 --no-smtp-sent   # local test mail server
(cd apps/web && trunk serve)                   # PWA dev server; append ?demo for demo data
cargo run -p wireshock-server -- serve         # self-hosted server (see docs/SELF_HOSTING.md)
```

See [CONTRIBUTING.md](CONTRIBUTING.md). Report security issues privately as described in [SECURITY.md](SECURITY.md).

## License

WireShock is licensed under the **GNU Affero General Public License v3.0** ([LICENSE](LICENSE)).
You may use, modify and self-host it freely. If you offer a modified version to others over a network, you must make your source code available to its users.

The WireShock name and logo are trademarks of the WireShock project and are not covered by the AGPL. Forks should use a different name and logo.
