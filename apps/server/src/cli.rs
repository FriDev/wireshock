//! Subcommands: `serve`, `init`, `admin …`.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::LocalPoolHandle;
use tracing_subscriber::EnvFilter;
use wireshock_backend::admin;
use wireshock_backend::db::Db;
use wireshock_types::NewInvite;

use crate::app::{self, Shared};
use crate::config::Config;
use crate::platform::{http_client, tls_connector};
use crate::sqlite::GlobalDb;
use crate::tenants::Registry;
use crate::web::WebAssets;
use crate::{secrets, AdminCmd};

fn init_logging(cfg: &Config) {
    let filter = EnvFilter::try_new(&cfg.log).unwrap_or_else(|_| EnvFilter::new("info"));
    let ansi = std::io::IsTerminal::is_terminal(&std::io::stdout());
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_target(true).with_ansi(ansi);
    if cfg.log_json {
        builder.json().init();
    } else {
        builder.init();
    }
}

fn prepare_dirs(cfg: &Config) -> Result<(), String> {
    std::fs::create_dir_all(cfg.tenants_dir())
        .map_err(|e| format!("creating {}: {e}", cfg.tenants_dir().display()))
}

/// `wireshock init`
pub fn init(cfg: &Config) -> Result<(), String> {
    prepare_dirs(cfg)?;
    let loaded = secrets::ensure(&cfg.secrets_path())?;
    if loaded.generated.is_empty() {
        println!("Secrets already present in {}", cfg.secrets_path().display());
    } else {
        println!(
            "Generated {} in {} (mode 0600). Back this file up: without the master key, stored mail credentials cannot be decrypted.",
            loaded.generated.join(" and "),
            cfg.secrets_path().display()
        );
    }
    let rt = local_runtime()?;
    rt.block_on(async {
        let db = open_db(cfg)?;
        db.migrate().await.map_err(|e| e.to_string())
    })?;
    println!("Database ready at {}", cfg.global_db_path().display());
    println!("Start the server with `wireshock serve`; the first account created becomes the admin.");
    Ok(())
}

fn local_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
}

fn open_db(cfg: &Config) -> Result<Db, String> {
    let global = GlobalDb::open(&cfg.global_db_path()).map_err(|e| e.to_string())?;
    Ok(Db::new(Rc::new(global)))
}

/// `wireshock admin …`
pub fn admin(cfg: &Config, cmd: AdminCmd) -> Result<(), String> {
    prepare_dirs(cfg)?;
    let rt = local_runtime()?;
    let local = tokio::task::LocalSet::new();
    local.block_on(&rt, async {
        let db = open_db(cfg)?;
        db.migrate().await.map_err(|e| e.to_string())?;
        match cmd {
            AdminCmd::Invite { note, email, days } => {
                let inv = admin::create_invite(&db, NewInvite { note, email, expires_in_days: Some(days) }, None)
                    .await
                    .map_err(|e| e.message)?;
                println!("Invite code: {}", inv.code);
                println!("Signup link: {}", admin::invite_url(&cfg.public_url, &inv.code));
                if let Some(t) = inv.expires_at {
                    println!("Expires in {days} day(s) (unix ms {t}).");
                }
                if cfg.signups != crate::config::Signups::Invite {
                    println!("Note: signups are currently `{}`; invites are only required in `invite` mode.", cfg.signups.as_str());
                }
            }
            AdminCmd::Invites => {
                let list = db.invites().await.map_err(|e| e.message)?;
                println!("{:<12} {:<8} {:<30} NOTE", "CODE", "STATUS", "EMAIL");
                for i in list {
                    let status = if i.used_at.is_some() {
                        "used"
                    } else if i.expires_at.is_some_and(|t| t < wireshock_backend::util::now_ms()) {
                        "expired"
                    } else {
                        "open"
                    };
                    println!("{:<12} {:<8} {:<30} {}", i.code, status, i.email.unwrap_or_default(), i.note.unwrap_or_default());
                }
            }
            AdminCmd::Users => {
                let users = admin::users(&db).await.map_err(|e| e.message)?;
                println!("{:<32} {:<36} {:<6} PASSKEYS", "ID", "EMAIL", "ADMIN");
                for u in users {
                    println!("{:<32} {:<36} {:<6} {}", u.id, u.email, if u.is_admin { "yes" } else { "" }, u.passkeys);
                }
            }
        }
        Ok::<_, String>(())
    })
}

/// `wireshock healthcheck`
pub fn healthcheck(cfg: &Config, url: Option<String>) -> Result<(), String> {
    let url = url.unwrap_or_else(|| format!("http://127.0.0.1:{}/healthz", cfg.bind.port()));
    let rt = local_runtime()?;
    rt.block_on(async {
        let resp = reqwest::Client::new()
            .get(&url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| format!("{url}: {e}"))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("{url}: HTTP {}", resp.status()))
        }
    })
}

/// `wireshock serve`
pub fn serve(cfg: Config) -> Result<(), String> {
    init_logging(&cfg);
    prepare_dirs(&cfg)?;
    let loaded = secrets::ensure(&cfg.secrets_path())?;
    if !loaded.generated.is_empty() {
        tracing::warn!(
            "generated new {} in {} — back this file up together with the data directory",
            loaded.generated.join(" and "),
            cfg.secrets_path().display()
        );
    }
    let core = cfg.core(&loaded.secrets);
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        public_url = %cfg.public_url,
        bind = %cfg.bind,
        signups = cfg.signups.as_str(),
        smtp = cfg.smtp.is_some(),
        google_login = cfg.google_login.is_some(),
        idle = cfg.idle,
        "starting WireShock"
    );
    if !cfg.secure_cookies() && cfg.host() != "localhost" && cfg.host() != "127.0.0.1" {
        tracing::warn!("public_url is not HTTPS: passkeys, push notifications and secure cookies need HTTPS (use a reverse proxy)");
    }
    if cfg.smtp.is_none() {
        tracing::warn!("no SMTP configured: sign-in links are written to this log instead of being emailed");
    }
    if cfg.dev_mode {
        tracing::warn!("WIRESHOCK_DEV is on: sign-in links/codes are returned in API responses — never use this in production");
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("wireshock")
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async move {
        let global = GlobalDb::open(&cfg.global_db_path()).map_err(|e| e.to_string())?;
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(2, 16);
        let shared = Arc::new(Shared {
            web: WebAssets::load(cfg.web_dir.as_deref(), &cfg.public_url),
            sync_slots: Arc::new(Semaphore::new(cfg.sync_concurrency)),
            core,
            global,
            http: http_client(),
            tls: tls_connector(),
            tenants: Registry::default(),
            pool: LocalPoolHandle::new(workers),
            shutdown: CancellationToken::new(),
            cfg,
        });
        shared
            .run_local(|s| async move { s.env().db.migrate().await })
            .await
            .and_then(|r| r)
            .map_err(|e| format!("database migration failed: {e}"))?;
        app::boot_tenants(&shared).await;
        app::spawn_housekeeping(shared.clone());

        let listener = tokio::net::TcpListener::bind(shared.cfg.bind)
            .await
            .map_err(|e| format!("binding {}: {e}", shared.cfg.bind))?;
        tracing::info!("listening on http://{}", shared.cfg.bind);
        let router = app::router(shared.clone());
        let stop = shared.shutdown.clone();
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .with_graceful_shutdown(async move {
                shutdown_signal().await;
                tracing::info!("shutting down");
                stop.cancel();
            })
            .await
            .map_err(|e| e.to_string())?;
        shared.shutdown.cancel();
        shared.tenants.shutdown(Duration::from_secs(10)).await;
        tracing::info!("bye");
        Ok::<_, String>(())
    })
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}
