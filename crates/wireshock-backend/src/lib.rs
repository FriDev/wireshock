//! WireShock backend core — see docs/ARCHITECTURE.md.
//!
//! Platform-agnostic: the same code runs on Cloudflare Workers (`apps/api`,
//! wasm32, Durable Objects + D1) and natively (`apps/server`, tokio +
//! rusqlite). Adapters implement the traits in [`platform`] and call:
//!
//! * [`router::handle`] for every `/api/*` request (auth, sessions, CSRF,
//!   admin, then forwarding of tenant-scoped requests via [`platform::Tenants`]);
//! * [`tenant::Tenant`] for the per-user actor (requests, alarms, socket events).

#[macro_use]
pub mod sql;

pub mod admin;
pub mod android_push;
pub mod auth;
pub mod autoconfig;
pub mod crypto;
pub mod db;
pub mod env;
pub mod error;
pub mod http;
pub mod image_proxy;
pub mod mailer;
pub mod net;
pub mod open_tracking;
pub mod platform;
pub mod providers;
pub mod push;
pub mod router;
pub mod sync;
pub mod tenant;
pub mod util;

pub use env::{Config, Env, Plans, Signups, SyncPolicy};
pub use error::{ApiErr, ApiResult};
pub use http::{Request, Response};

/// Global (D1 / `global.db`) schema migrations, in order. Cloudflare applies
/// them with `wrangler d1 migrations apply`; the native server at startup.
pub const GLOBAL_MIGRATIONS: &[(&str, &str)] = &[
    ("0001_init.sql", include_str!("../migrations/global/0001_init.sql")),
    ("0002_selfhost_email_code.sql", include_str!("../migrations/global/0002_selfhost_email_code.sql")),
    ("0003_plans.sql", include_str!("../migrations/global/0003_plans.sql")),
    ("0005_billing.sql", include_str!("../migrations/global/0005_billing.sql")),
    ("0006_auth_generation.sql", include_str!("../migrations/global/0006_auth_generation.sql")),
    ("0008_open_tracking.sql", include_str!("../migrations/global/0008_open_tracking.sql")),
];
