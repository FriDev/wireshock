//! WireShock fake mail server for end-to-end testing (plain TCP, in-memory).
//!
//! ```text
//! cargo run -p wireshock-mail --example fake_server -- --imap 1143 --smtp 1025
//! ```
//!
//! Login: `test@example.com` / `test`. IMAP serves INBOX, Sent, Drafts,
//! Archive, Trash, Spam, Projects, Projects/2026 with ~35 sample messages.
//! SMTP accepts any mail; mail from the test user is copied to Sent
//! (disable with `--no-smtp-sent` when the client APPENDs to Sent itself),
//! mail to the test user is delivered to INBOX.

mod imap;
mod mime;
mod proto;
mod samples;
mod smtp;
mod store;

use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

struct Opts {
    bind: String,
    imap: u16,
    smtp: u16,
    save_sent: bool,
}

fn usage() -> ! {
    eprintln!(
        "usage: fake_server [--imap PORT] [--smtp PORT] [--bind ADDR] [--no-smtp-sent]\n\
         defaults: --imap 1143 --smtp 1025 --bind 127.0.0.1"
    );
    std::process::exit(2)
}

fn parse_opts() -> Opts {
    let mut o = Opts {
        bind: "127.0.0.1".into(),
        imap: 1143,
        smtp: 1025,
        save_sent: true,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_else(|| usage());
        match a.as_str() {
            "--imap" => o.imap = val().parse().unwrap_or_else(|_| usage()),
            "--smtp" => o.smtp = val().parse().unwrap_or_else(|_| usage()),
            "--bind" => o.bind = val(),
            "--no-smtp-sent" => o.save_sent = false,
            "-h" | "--help" => usage(),
            _ => usage(),
        }
    }
    o
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let opts = parse_opts();
    let mut st = store::Store::new();
    samples::populate(&mut st, proto::now_secs());
    let total: usize = st.folders.iter().map(|f| f.messages.len()).sum();
    let store: store::Shared = Arc::new(Mutex::new(st));

    let imap_l = TcpListener::bind((opts.bind.as_str(), opts.imap)).await?;
    let smtp_l = TcpListener::bind((opts.bind.as_str(), opts.smtp)).await?;
    eprintln!("WireShock fake mail server ({total} sample messages)");
    eprintln!("  IMAP  {}:{}  (plain, no TLS)", opts.bind, opts.imap);
    eprintln!("  SMTP  {}:{}  (plain, no TLS; copy to Sent: {})", opts.bind, opts.smtp, opts.save_sent);
    eprintln!("  user  {}   password  {}", store::USER, store::PASS);

    let s2 = store.clone();
    let save_sent = opts.save_sent;
    tokio::spawn(async move {
        loop {
            match smtp_l.accept().await {
                Ok((sock, _)) => {
                    tokio::spawn(smtp::serve(sock, s2.clone(), save_sent));
                }
                Err(e) => eprintln!("smtp accept error: {e}"),
            }
        }
    });
    loop {
        match imap_l.accept().await {
            Ok((sock, _)) => {
                tokio::spawn(imap::serve(sock, store.clone()));
            }
            Err(e) => eprintln!("imap accept error: {e}"),
        }
    }
}
