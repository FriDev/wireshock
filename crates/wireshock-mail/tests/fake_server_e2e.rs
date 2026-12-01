//! End-to-end check of the IMAP/SMTP clients + MIME helpers against the
//! bundled fake server. Start it first, then run the ignored test:
//!
//! ```sh
//! cargo run -p wireshock-mail --example fake_server -- --imap 1143 --smtp 1025 &
//! cargo test -p wireshock-mail --test fake_server_e2e -- --ignored --nocapture
//! ```
//! Override addresses with `WS_FAKE_IMAP` / `WS_FAKE_SMTP`.

use std::collections::HashSet;
use tokio::net::TcpStream;
use wireshock_mail::imap::{folder_role, ImapClient, StoreOp, UidSet};
use wireshock_mail::mime;
use wireshock_mail::smtp::SmtpClient;
use wireshock_types::{Address, Category, FolderRole};

fn addr(var: &str, default: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| default.to_string())
}

#[tokio::test]
#[ignore = "requires the fake_server example to be running"]
async fn full_flow_against_fake_server() {
    let imap = TcpStream::connect(addr("WS_FAKE_IMAP", "127.0.0.1:1143")).await.expect("fake IMAP running?");
    let mut c = ImapClient::connect(imap).await.unwrap();
    assert!(c.login("test@example.com", "wrong").await.unwrap_err().is_auth());
    c.login("test@example.com", "test").await.unwrap();
    c.id().await.unwrap();
    let enabled = c.enable(&["CONDSTORE", "QRESYNC"]).await.unwrap();
    println!("enabled: {enabled:?}; caps: {:?}", c.capabilities().atoms);

    let boxes = c.list().await.unwrap();
    for b in &boxes {
        println!("{:<16} {:?} {:?}", b.name, folder_role(b), b.attributes);
    }
    let find = |role: FolderRole| boxes.iter().find(|b| folder_role(b) == role).map(|b| b.raw_name.clone());
    let sent = find(FolderRole::Sent).expect("sent");
    let archive = find(FolderRole::Archive).expect("archive");
    assert_eq!(find(FolderRole::Inbox).as_deref(), Some("INBOX"));

    let st = c.status("INBOX").await.unwrap();
    println!("INBOX status: {st:?}");
    let sel = c.select("INBOX", false, None).await.unwrap();
    assert_eq!(sel.exists, st.exists);
    assert!(sel.uid_validity.is_some());

    let uids = c.uid_search("ALL").await.unwrap();
    assert!(!uids.is_empty());
    let msgs = c.fetch_summaries(&UidSet(uids.clone())).await.unwrap();
    assert_eq!(msgs.len(), uids.len());
    let previews: Vec<(u32, String)> = msgs
        .iter()
        .filter_map(|m| m.text_section.clone().map(|s| (m.uid, s)))
        .collect();
    let pv = c.fetch_previews(&previews, 2048).await.unwrap();
    let mut cats = HashSet::new();
    let mut with_att = None;
    for m in &msgs {
        let h = mime::parse_headers(&m.header);
        let cat = mime::categorize(&h);
        cats.insert(cat);
        let raw = pv.iter().find(|(u, _)| *u == m.uid).map(|(_, b)| b.as_slice()).unwrap_or(&[]);
        let snip = mime::decode_preview(raw, m.text_encoding.as_deref(), m.text_charset.as_deref(), m.text_is_html);
        println!(
            "{:>3} {:<12} {:<28} {:<40} att={} {}",
            m.uid,
            format!("{cat:?}"),
            h.from.as_ref().map(|a| a.email.as_str()).unwrap_or(""),
            h.subject.chars().take(40).collect::<String>(),
            m.has_attachments,
            snip.chars().take(60).collect::<String>()
        );
        assert!(!snip.contains('<') || !m.text_is_html, "html leaked into snippet: {snip}");
        if m.has_attachments && with_att.is_none() {
            with_att = Some(m.uid);
        }
        let _ = mime::thread_key(&h, m.gm_thrid);
    }
    assert!(cats.contains(&Category::People));
    assert!(cats.contains(&Category::Newsletter));
    assert!(cats.contains(&Category::Notification));

    // Full message + lazy attachment fetch agree.
    let uid = with_att.expect("a message with an attachment");
    let raw = c.fetch_raw(uid).await.unwrap();
    let parsed = mime::parse_message(&raw);
    let att = parsed.attachments.iter().find(|a| !a.inline).expect("attachment").clone();
    let section = c.fetch_section(uid, &att.part_id).await.unwrap();
    let (_, _, full_bytes) = mime::extract_part(&raw, &att.part_id).unwrap();
    let decoded_section = wireshock_mail::mime::decode_transfer(&section, Some("base64"));
    assert_eq!(decoded_section, full_bytes, "section {} of uid {uid}", att.part_id);
    println!("attachment {} ({} bytes) OK", att.filename, full_bytes.len());

    // Flags, move, append.
    c.store_flags(&UidSet(vec![uid]), StoreOp::Add, &["$E2ETest"]).await.unwrap();
    let f = c.fetch_flags(&UidSet(vec![uid])).await.unwrap();
    assert!(f[0].flags.iter().any(|x| x == "$E2ETest"));
    if let Some(ms) = sel.highest_modseq {
        let ch = c.fetch_flags_changed_since(ms).await.unwrap();
        assert!(ch.iter().any(|u| u.uid == uid));
    }
    c.uid_move(&UidSet(vec![uid]), &archive).await.unwrap();
    assert!(!c.uid_search("ALL").await.unwrap().contains(&uid));

    let from = Address { name: Some("Test User".into()), email: "test@example.com".into() };
    let to = [Address { name: Some("Self".into()), email: "test@example.com".into() }];
    let out = mime::OutgoingMessage {
        from: &from,
        to: &to,
        cc: &[],
        bcc: &[],
        subject: "E2E ✓ test",
        text: "Hello from the e2e test.\n.\nLine after a dot.",
        html: Some("<p>Hello from the <b>e2e</b> test.</p>"),
        in_reply_to: None,
        references: &[],
        attachments: &[("note.txt".into(), "text/plain".into(), b"attached".to_vec())],
        message_id_domain: "example.com",
        date: 1_796_000_000_000,
    };
    let (bytes, mid) = mime::build_message(&out);
    let new_uid = c.append(&sent, &["\\Seen"], &bytes).await.unwrap();
    println!("appended to {sent}: uid {new_uid:?}, message-id {mid}");
    assert!(new_uid.is_some());

    // SMTP send to self -> shows up in INBOX.
    let before = c.status("INBOX").await.unwrap().exists;
    let smtp = TcpStream::connect(addr("WS_FAKE_SMTP", "127.0.0.1:1025")).await.expect("fake SMTP running?");
    let mut s = SmtpClient::connect(smtp, "localhost").await.unwrap();
    assert!(s.login("test@example.com", "nope").await.unwrap_err().is_auth());
    s.login("test@example.com", "test").await.unwrap();
    s.send("test@example.com", &["test@example.com".into()], &bytes).await.unwrap();
    s.quit().await.unwrap();
    c.noop().await.unwrap();
    let after = c.status("INBOX").await.unwrap().exists;
    assert_eq!(after, before + 1);
    let sel = c.select("INBOX", true, None).await.unwrap();
    let newest = *c.uid_search("ALL").await.unwrap().last().unwrap();
    let raw = c.fetch_raw(newest).await.unwrap();
    let p = mime::parse_message(&raw);
    assert_eq!(p.headers.subject, "E2E ✓ test");
    assert_eq!(p.headers.message_id.as_deref(), Some(mid.as_str()));
    assert!(p.text.as_deref().unwrap_or("").replace('\r', "").contains("\n.\n"), "dot line survived: {:?}", p.text);
    assert_eq!(p.attachments.len(), 1);
    println!("round trip OK (exists={})", sel.exists);
    c.logout().await.unwrap();
}
