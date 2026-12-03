<p align="center">
  <img src="apps/web/public/logo-mark.svg" width="72" height="72" alt="WireShock logo">
</p>

<h1 align="center">WireShock</h1>

<p align="center"><strong>Every inbox. One fast place.</strong><br>
A calm, fast, multi-account email client written in Rust. Use the hosted version, or run your own.</p>

<p align="center">
  <a href="https://app.wireshock.com">Hosted app</a> ·
  <a href="https://app.wireshock.com/?demo">Live demo</a> ·
  <a href="docs/SELF_HOSTING.md">Self-hosting</a> ·
  <a href="https://wireshock.com">Website</a>
</p>

---

## Features

- **Smart inbox.** Unified inbox across all your accounts, grouped into People, Notifications and Newsletters, with Pinned at the top.
- **Real multi-account support.** Per-account colours, signatures and notification rules, a From picker when composing, and unified or per-account views.
- **Fast and offline-first.** An installable PWA with a Rust/WebAssembly UI. The message list is virtualized and the app opens instantly from its local cache. Changes you make offline are queued and sent when you reconnect.
- **AI assistant.** Connect an agent to search mail, draft replies, and archive messages. Review requests to send, schedule, or delete from the mailbox. See [AI setup](docs/AI.md).
- **Notifications** on desktop and mobile. Smart mode notifies you only about mail from people.
- **Keyboard-first** on desktop (`j`/`k`, `e`, `r`, `c`, `/`, `⌘K`). Swipe actions and pull-to-refresh on mobile.
- **One-click encrypted backup** of your account logins, to move to another browser or device.

## Editions

| | **Hosted** ([app.wireshock.com](https://app.wireshock.com)) | **Self-hosted** |
|---|---|---|
| Who runs it | Us, on Cloudflare | You (single binary or Docker) |
| Sign-in | Passkey, emailed code, or Google | Same, using your own SMTP and Google client |
| Providers | IMAP, POP3, SMTP, plus Gmail and Outlook via your own OAuth app | Same |
| Price | Free with generous limits; a Pro plan is coming | Free, unlimited |

Both editions run the same open-source code: one PWA and one backend core, with a thin platform adapter for each. See [docs/EDITIONS.md](docs/EDITIONS.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Self-hosting

On Linux with Docker and the Docker Compose v2 plugin, paste this into your terminal:

```sh
(tmp=$(mktemp) && trap 'rm -f "$tmp"' EXIT && curl --proto '=https' -fsSL https://raw.githubusercontent.com/FriDev/wireshock/main/install.sh -o "$tmp" && sh "$tmp")
```

Enter a domain for automatic HTTPS or press Enter for a localhost install. Open the address the installer prints, enter the setup code, and create your administrator passkey. See the [self-hosting guide](docs/SELF_HOSTING.md) for manual installs and configuration.

## Android

The Android APK opens the live WireShock app in a Trusted Web Activity and
uses its Web Push notifications. Choose two actions from Reply, Mark as read,
and Archive. It supports hosted and
self-hosted connections. See the [Android build and server setup](apps/android/README.md).

## Repository layout

| Path | |
|---|---|
| `apps/web` | The PWA (Leptos 0.8, Trunk, service worker, IndexedDB offline cache) |
| `crates/wireshock-backend` | Backend core: API, auth (passkeys, email codes, Google), sync engine, push, search. Platform-agnostic. |
| `apps/android` | Android APK wrapper and notification actions |
| `apps/server` | Self-hosted adapter (axum, SQLite per user, IMAP IDLE) |
| `apps/api` | Hosted adapter (Cloudflare Worker, Durable Objects, D1) |
| `crates/wireshock-mail` | IMAP / POP3 / SMTP clients, MIME, threading, smart-inbox classifier, autoconfig. Runtime-agnostic and compiles to wasm. |
| `crates/wireshock-types` | Shared JSON API types |
| `docs` | Architecture, editions, self-hosting |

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
