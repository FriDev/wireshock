//! `wireshock` — the self-hosted WireShock server.
//!
//! ```text
//! wireshock [serve]                start the server (default)
//! wireshock init                   create the data dir and generate secrets
//! wireshock healthcheck            probe /healthz (exit 0 when healthy)
//! wireshock admin invite [...]     create a signup invite
//! wireshock admin users            list users
//! ```

mod app;
mod cli;
mod config;
mod platform;
mod secrets;
mod sqlite;
mod tenants;
mod web;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "wireshock", version, about = "WireShock self-hosted mail server")]
struct Cli {
    /// Path to wireshock.toml (default: ./wireshock.toml if present).
    #[arg(long, global = true, env = "WIRESHOCK_CONFIG")]
    config: Option<PathBuf>,
    /// Data directory (overrides config; env WIRESHOCK_DATA_DIR).
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// Serve the web app from this directory instead of the embedded copy.
    #[arg(long, global = true)]
    web_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the server (default).
    Serve,
    /// Create the data directory and generate missing secrets.
    Init,
    /// Probe `/healthz` of a running server (for container health checks).
    Healthcheck {
        /// Defaults to http://127.0.0.1:<port>/healthz.
        #[arg(long)]
        url: Option<String>,
    },
    /// Administration.
    Admin {
        #[command(subcommand)]
        cmd: AdminCmd,
    },
}

#[derive(Subcommand)]
pub enum AdminCmd {
    /// Create a signup invite code.
    Invite {
        /// Free-form note (who it is for).
        #[arg(long)]
        note: Option<String>,
        /// Only this email address may use the invite.
        #[arg(long)]
        email: Option<String>,
        /// Expiry in days (0 = never).
        #[arg(long, default_value_t = 7)]
        days: u32,
    },
    /// List invites.
    Invites,
    /// List users.
    Users,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut cfg = match config::Config::load(cli.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("wireshock: configuration error: {e}");
            return ExitCode::from(2);
        }
    };
    if let Some(d) = cli.data_dir {
        cfg.data_dir = d;
    }
    if let Some(w) = cli.web_dir {
        cfg.web_dir = Some(w);
    }
    let result = match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => cli::serve(cfg),
        Command::Init => cli::init(&cfg),
        Command::Healthcheck { url } => cli::healthcheck(&cfg, url),
        Command::Admin { cmd } => cli::admin(&cfg, cmd),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wireshock: {e}");
            ExitCode::FAILURE
        }
    }
}
