//! IMAP client tests replaying realistic server transcripts
//! (Gmail, Dovecot, Outlook / Exchange Online, a minimal legacy server).

mod support;

use support::*;
use wireshock_mail::imap::{folder_role, ImapClient, StoreOp, UidSet};
use wireshock_mail::MailError;
use wireshock_types::FolderRole;

const GMAIL_CAPS: &str = "IMAP4rev1 UNSELECT IDLE NAMESPACE QUOTA ID XLIST CHILDREN X-GM-EXT-1 UIDPLUS COMPRESS=DEFLATE ENABLE MOVE CONDSTORE ESEARCH UTF8=ACCEPT LIST-EXTENDED LIST-STATUS LITERAL- SPECIAL-USE APPENDLIMIT=35651584";

fn lit(data: &str) -> String {
    format!("{{{}}}\r\n{}", data.len(), data)
}

#[tokio::test]
async fn gmail_full_sync_pass() {
    let ir = wireshock_mail::oauth::xoauth2("ann@gmail.com", "ya29.token");
    let hdr1 = "Delivered-To: ann@gmail.com\r\nFrom: Bob Example <bob@example.com>\r\nTo: ann@gmail.com\r\nSubject: =?UTF-8?Q?Caf=C3=A9_tomorrow=3F?=\r\nDate: Sat, 28 Nov 2026 18:02:11 +0000\r\nMessage-ID: <CAB123@mail.gmail.com>\r\n\r\n";
    let hdr2 = "From: \"GitHub\" <notifications@github.com>\r\nTo: ann@gmail.com\r\nSubject: [org/repo] PR #12 merged\r\nList-Id: org/repo <repo.org.github.com>\r\nList-Unsubscribe: <mailto:unsub@github.com>\r\n\r\n";
    let bs1 = concat!(
        r#"((("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "QUOTED-PRINTABLE" 412 12 NIL NIL NIL)"#,
        r#"("TEXT" "HTML" ("CHARSET" "UTF-8") NIL NIL "QUOTED-PRINTABLE" 1890 40 NIL NIL NIL) "ALTERNATIVE" ("BOUNDARY" "000000000000a1") NIL NIL)"#,
        r#"("APPLICATION" "PDF" ("NAME" "menu.pdf") "<f_lx1>" NIL "BASE64" 45110 NIL ("ATTACHMENT" ("FILENAME" "menu.pdf")) NIL) "MIXED" ("BOUNDARY" "000000000000a2") NIL NIL)"#
    );
    let bs2 = r#"("TEXT" "HTML" ("CHARSET" "us-ascii") NIL NIL "7BIT" 2311 52 NIL NIL NIL)"#;
    let script = vec![
        s("* OK Gimap ready for requests from 203.0.113.9 a1mb12345xyz\r\n"),
        c("W0001 CAPABILITY"),
        s("* CAPABILITY IMAP4rev1 UNSELECT IDLE NAMESPACE QUOTA ID XLIST CHILDREN X-GM-EXT-1 XYZZY SASL-IR AUTH=XOAUTH2 AUTH=PLAIN AUTH=PLAIN-CLIENTTOKEN AUTH=OAUTHBEARER\r\nW0001 OK Thats all she wrote! a1mb12345xyz\r\n"),
        c(&format!("W0002 AUTHENTICATE XOAUTH2 {ir}")),
        s(&format!("* CAPABILITY {GMAIL_CAPS}\r\nW0002 OK ann@gmail.com authenticated (Success)\r\n")),
        c("W0003 ID (\"name\" \"WireShock\"*"),
        s("* ID (\"name\" \"GImap\" \"vendor\" \"Google, Inc.\" \"support-url\" NIL)\r\nW0003 OK Success\r\n"),
        c("W0004 ENABLE CONDSTORE"),
        s("* ENABLED CONDSTORE\r\nW0004 OK Success\r\n"),
        c("W0005 LIST \"\" \"*\" RETURN (SPECIAL-USE)"),
        s(concat!(
            "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n",
            "* LIST (\\HasChildren \\Noselect) \"/\" \"[Gmail]\"\r\n",
            "* LIST (\\All \\HasNoChildren) \"/\" \"[Gmail]/All Mail\"\r\n",
            "* LIST (\\Drafts \\HasNoChildren) \"/\" \"[Gmail]/Drafts\"\r\n",
            "* LIST (\\HasNoChildren \\Important) \"/\" \"[Gmail]/Important\"\r\n",
            "* LIST (\\HasNoChildren \\Sent) \"/\" \"[Gmail]/Sent Mail\"\r\n",
            "* LIST (\\HasNoChildren \\Junk) \"/\" \"[Gmail]/Spam\"\r\n",
            "* LIST (\\Flagged \\HasNoChildren) \"/\" \"[Gmail]/Starred\"\r\n",
            "* LIST (\\HasNoChildren \\Trash) \"/\" \"[Gmail]/Trash\"\r\n",
            "* LIST (\\HasNoChildren) \"/\" \"Re&AOc-us\"\r\n",
            "* LIST (\\HasNoChildren) \"/\" {15}\r\nWork \"Q4\" plans\r\n",
            "W0005 OK Success\r\n"
        )),
        c("W0006 SELECT \"INBOX\""),
        s(concat!(
            "* FLAGS (\\Answered \\Flagged \\Draft \\Deleted \\Seen $NotPhishing $Phishing)\r\n",
            "* OK [PERMANENTFLAGS (\\Answered \\Flagged \\Draft \\Deleted \\Seen $NotPhishing $Phishing \\*)] Flags permitted.\r\n",
            "* OK [UIDVALIDITY 1] UIDs valid.\r\n",
            "* 2 EXISTS\r\n",
            "* 0 RECENT\r\n",
            "* OK [UIDNEXT 4823] Predicted next UID.\r\n",
            "* OK [HIGHESTMODSEQ 9876543]\r\n",
            "W0006 OK [READ-WRITE] INBOX selected. (Success)\r\n"
        )),
        c("W0007 UID SEARCH UID 4800:*"),
        s("* SEARCH 4821 4822\r\nW0007 OK SEARCH completed (Success)\r\n"),
        c("W0008 UID FETCH 4821:4822 (UID FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE BODY.PEEK[HEADER] MODSEQ X-GM-THRID)"),
        s(&format!(
            "* 1 FETCH (X-GM-THRID 1784567890123456789 UID 4821 MODSEQ (9876500) FLAGS (\\Seen) INTERNALDATE \"28-Nov-2026 18:02:11 +0000\" RFC822.SIZE 48213 BODYSTRUCTURE {bs1} BODY[HEADER] {})\r\n",
            lit(hdr1)
        )),
        // Unsolicited flag update without UID for another message must be ignored.
        s("* 2 FETCH (FLAGS (\\Seen))\r\n"),
        s(&format!(
            "* 2 FETCH (X-GM-THRID 1784567890000000001 UID 4822 MODSEQ (9876543) FLAGS () INTERNALDATE \" 1-Dec-2026 09:00:00 -0800\" RFC822.SIZE 3311 BODYSTRUCTURE {bs2} BODY[HEADER] {})\r\n",
            lit(hdr2)
        )),
        s("W0008 OK Success\r\n"),
        c("W0009 UID FETCH 4821 (UID BODY.PEEK[1.1]<0.2048>)"),
        s(&format!("* 1 FETCH (UID 4821 BODY[1.1]<0> {})\r\n", lit("Hi Ann,=0D=0Ashall we meet at the caf=C3=A9?\r\n"))),
        s("W0009 OK Success\r\n"),
        c("W0010 UID FETCH 4822 (UID BODY.PEEK[1]<0.2048>)"),
        s(&format!("* 2 FETCH (UID 4822 BODY[1]<0> {})\r\nW0010 OK Success\r\n", lit("<html><body><p>Merged &amp; deployed</p></body></html>"))),
        c("W0011 UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE 9876000)"),
        s("* 1 FETCH (UID 4821 MODSEQ (9876500) FLAGS (\\Seen))\r\nW0011 OK Success\r\n"),
        c("W0012 UID STORE 4821:4822 +FLAGS.SILENT (\\Seen \\Flagged)"),
        s("W0012 OK Success\r\n"),
        c("W0013 UID MOVE 4822 \"[Gmail]/All Mail\""),
        s("* OK [COPYUID 11 4822 99001]\r\n* 2 EXPUNGE\r\nW0013 OK Success\r\n"),
        c(r#"W0014 UID SEARCH X-GM-RAW "has:attachment subject:\"quarterly report\"""#),
        s("* SEARCH 4821\r\nW0014 OK SEARCH (Success)\r\n"),
        c("W0015 LOGOUT"),
        s("* BYE LOGOUT Requested\r\nW0015 OK 73 good day (Success)\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = ImapClient::connect(stream).await.unwrap();
        assert!(c.capabilities().has("AUTH=XOAUTH2"));
        c.authenticate_xoauth2("ann@gmail.com", "ya29.token").await.unwrap();
        assert!(c.capabilities().has("X-GM-EXT-1"));
        assert!(c.capabilities().has("condstore"));
        c.id().await.unwrap();
        let en = c.enable(&["CONDSTORE", "QRESYNC"]).await.unwrap();
        assert_eq!(en, vec!["CONDSTORE".to_string()]);

        let boxes = c.list().await.unwrap();
        assert_eq!(boxes.len(), 11);
        let role = |n: &str| folder_role(boxes.iter().find(|b| b.name == n).unwrap());
        assert_eq!(role("INBOX"), FolderRole::Inbox);
        assert_eq!(role("[Gmail]/All Mail"), FolderRole::All);
        assert_eq!(role("[Gmail]/Sent Mail"), FolderRole::Sent);
        assert_eq!(role("[Gmail]/Spam"), FolderRole::Spam);
        assert_eq!(role("[Gmail]/Trash"), FolderRole::Trash);
        assert_eq!(role("[Gmail]/Drafts"), FolderRole::Drafts);
        assert_eq!(role("[Gmail]/Starred"), FolderRole::Other);
        assert!(!boxes.iter().find(|b| b.name == "[Gmail]").unwrap().selectable());
        assert!(boxes.iter().any(|b| b.name == "Reçus" && b.raw_name == "Re&AOc-us"));
        assert!(boxes.iter().any(|b| b.name == "Work \"Q4\" plans"));

        let st = c.select("INBOX", false, Some((1, 9876000))).await.unwrap();
        assert_eq!(st.exists, 2);
        assert_eq!(st.uid_validity, Some(1));
        assert_eq!(st.uid_next, Some(4823));
        assert_eq!(st.highest_modseq, Some(9876543));
        assert!(st.vanished.is_empty());

        let uids = c.uid_search("UID 4800:*").await.unwrap();
        assert_eq!(uids, vec![4821, 4822]);
        let msgs = c.fetch_summaries(&UidSet(uids)).await.unwrap();
        assert_eq!(msgs.len(), 2);
        let m = &msgs[0];
        assert_eq!(m.uid, 4821);
        assert_eq!(m.gm_thrid, Some(1784567890123456789));
        assert_eq!(m.modseq, Some(9876500));
        assert_eq!(m.flags, vec!["\\Seen"]);
        assert_eq!(m.size, 48213);
        assert_eq!(m.internal_date, Some(1795888931000));
        assert!(m.has_attachments);
        assert_eq!(m.text_section.as_deref(), Some("1.1"));
        assert_eq!(m.text_charset.as_deref(), Some("UTF-8"));
        assert_eq!(m.text_encoding.as_deref(), Some("quoted-printable"));
        assert!(!m.text_is_html);
        assert_eq!(m.header, hdr1.as_bytes());
        let h = wireshock_mail::mime::parse_headers(&m.header);
        assert_eq!(h.subject, "Café tomorrow?");
        let m2 = &msgs[1];
        assert_eq!(m2.uid, 4822);
        assert!(m2.flags.is_empty());
        assert!(!m2.has_attachments);
        assert!(m2.text_is_html);
        assert_eq!(m2.text_section.as_deref(), Some("1"));
        assert_eq!(m2.internal_date, Some(1796144400000));

        let previews = c
            .fetch_previews(&[(4821, "1.1".into()), (4822, "1".into())], 2048)
            .await
            .unwrap();
        assert_eq!(previews.len(), 2);
        let snip = wireshock_mail::mime::decode_preview(&previews[0].1, Some("quoted-printable"), Some("utf-8"), false);
        assert!(snip.contains("café"), "{snip}");
        let snip = wireshock_mail::mime::decode_preview(&previews[1].1, Some("7bit"), None, true);
        assert_eq!(snip, "Merged & deployed");

        let changed = c.fetch_flags_changed_since(9876000).await.unwrap();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].modseq, Some(9876500));

        c.store_flags(&UidSet(vec![4822, 4821]), StoreOp::Add, &["\\Seen", "\\Flagged"]).await.unwrap();
        c.uid_move(&UidSet(vec![4822]), "[Gmail]/All Mail").await.unwrap();
        let matching = c.uid_search_terms("", &[("X-GM-RAW", r#"has:attachment subject:"quarterly report""#)]).await.unwrap();
        assert_eq!(matching, vec![4821]);
        c.logout().await.unwrap();
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn gmail_xoauth2_failure_maps_to_auth() {
    let ir = wireshock_mail::oauth::xoauth2("ann@gmail.com", "expired");
    // {"status":"400","schemes":"Bearer","scope":"https://mail.google.com/"}
    let challenge = "eyJzdGF0dXMiOiI0MDAiLCJzY2hlbWVzIjoiQmVhcmVyIiwic2NvcGUiOiJodHRwczovL21haWwuZ29vZ2xlLmNvbS8ifQ==";
    let script = vec![
        s("* OK [CAPABILITY IMAP4rev1 SASL-IR AUTH=XOAUTH2 AUTH=PLAIN] Gimap ready\r\n"),
        c(&format!("W0001 AUTHENTICATE XOAUTH2 {ir}")),
        s(&format!("+ {challenge}\r\n")),
        c(""),
        s("W0001 NO [AUTHENTICATIONFAILED] Invalid credentials (Failure)\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = ImapClient::connect(stream).await.unwrap();
        let err = c.authenticate_xoauth2("ann@gmail.com", "expired").await.unwrap_err();
        assert!(err.is_auth(), "{err:?}");
        let msg = err.to_string();
        assert!(msg.contains("AUTHENTICATIONFAILED") && msg.contains("\"status\":\"400\""), "{msg}");
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn xoauth2_without_sasl_ir() {
    let ir = wireshock_mail::oauth::xoauth2("a@b.c", "tok");
    let script = vec![
        s("* OK [CAPABILITY IMAP4rev1 AUTH=XOAUTH2] ready\r\n"),
        c("W0001 AUTHENTICATE XOAUTH2"),
        s("+ \r\n"),
        c(&ir),
        s("W0001 OK [CAPABILITY IMAP4rev1 MOVE] done\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = ImapClient::connect(stream).await.unwrap();
        c.authenticate_xoauth2("a@b.c", "tok").await.unwrap();
        assert!(c.capabilities().has("MOVE"));
    };
    tokio::join!(client, server);
}

const DOVECOT_GREETING: &str = "* OK [CAPABILITY IMAP4rev1 SASL-IR LOGIN-REFERRALS ID ENABLE IDLE LITERAL+ AUTH=PLAIN] Dovecot ready.\r\n";
const DOVECOT_CAPS: &str = "IMAP4rev1 SASL-IR LOGIN-REFERRALS ID ENABLE IDLE SORT SORT=DISPLAY THREAD=REFERENCES THREAD=REFS THREAD=ORDEREDSUBJECT MULTIAPPEND URL-PARTIAL CATENATE UNSELECT CHILDREN NAMESPACE UIDPLUS LIST-EXTENDED I18NLEVEL=1 CONDSTORE QRESYNC ESEARCH ESORT SEARCHRES WITHIN CONTEXT=SEARCH LIST-STATUS BINARY MOVE SNIPPET=FUZZY PREVIEW=FUZZY PREVIEW STATUS=SIZE SAVEDATE LITERAL+ NOTIFY SPECIAL-USE";

#[tokio::test]
async fn dovecot_qresync_and_literals() {
    let msg = b"From: me@example.org\nTo: you@example.org\nSubject: hi\n\n.leading dot\nbye\n";
    let crlf = b"From: me@example.org\r\nTo: you@example.org\r\nSubject: hi\r\n\r\n.leading dot\r\nbye\r\n";
    let script = vec![
        s(DOVECOT_GREETING),
        // Password with quote + backslash: quoted string with escapes.
        c(r#"W0001 LOGIN "user@example.org" "p\"a\\ss""#),
        s(&format!("W0001 OK [CAPABILITY {DOVECOT_CAPS}] Logged in\r\n")),
        c("W0002 ENABLE CONDSTORE QRESYNC"),
        s("* ENABLED CONDSTORE QRESYNC\r\nW0002 OK Enabled.\r\n"),
        c("W0003 LIST \"\" \"*\" RETURN (SPECIAL-USE)"),
        s(concat!(
            "* LIST (\\HasNoChildren \\Sent) \".\" Sent\r\n",
            "* LIST (\\HasNoChildren) \".\" INBOX\r\n",
            "* LIST (\\HasChildren) \".\" Archive\r\n",
            "* LIST (\\HasNoChildren) \".\" Archive.2025\r\n",
            "* LIST (\\HasNoChildren \\Trash) \".\" Trash\r\n",
            "* LIST (\\HasNoChildren) \".\" \"Junk\"\r\n",
            "* LIST (\\HasNoChildren) \".\" \"Projects.Sent\"\r\n",
            "W0003 OK List completed (0.001 + 0.000 secs).\r\n"
        )),
        c("W0004 STATUS \"INBOX\" (MESSAGES UNSEEN UIDNEXT UIDVALIDITY HIGHESTMODSEQ)"),
        s("* STATUS INBOX (MESSAGES 120 UNSEEN 3 UIDNEXT 501 UIDVALIDITY 1700000000 HIGHESTMODSEQ 812)\r\nW0004 OK Status completed.\r\n"),
        c("W0005 SELECT \"INBOX\" (QRESYNC (1700000000 700))"),
        s(concat!(
            "* FLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft $Forwarded)\r\n",
            "* OK [PERMANENTFLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft $Forwarded \\*)] Flags permitted.\r\n",
            "* 120 EXISTS\r\n",
            "* 0 RECENT\r\n",
            "* OK [UNSEEN 7] First unseen.\r\n",
            "* OK [UIDVALIDITY 1700000000] UIDs valid\r\n",
            "* OK [UIDNEXT 501] Predicted next UID\r\n",
            "* OK [HIGHESTMODSEQ 812] Highest\r\n",
            "* VANISHED (EARLIER) 41,43:45,118\r\n",
            "* 97 FETCH (UID 480 FLAGS (\\Seen $Forwarded) MODSEQ (801))\r\n",
            "* 98 FETCH (UID 481 FLAGS () MODSEQ (812))\r\n",
            "W0005 OK [READ-WRITE] Select completed (0.002 + 0.000 secs).\r\n"
        )),
        c("W0006 UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE 801 VANISHED)"),
        s("* VANISHED (EARLIER) 300:302\r\n* 98 FETCH (UID 481 FLAGS () MODSEQ (812))\r\nW0006 OK Fetch completed.\r\n"),
        // LITERAL+ append, message normalised to CRLF
        c(&format!("W0007 APPEND \"Sent\" (\\Seen) {{{}+}}", crlf.len())),
        cb(crlf),
        cb(b"\r\n"),
        s("W0007 OK [APPENDUID 1700000001 77] Append completed.\r\n"),
        // Non-ASCII mailbox name is sent mUTF-7 encoded by the caller.
        c("W0008 UID MOVE 480:481 \"Archive.&AMk-t&AOk-\""),
        s("* OK [COPYUID 1700000002 480:481 9:10] Moved UIDs.\r\n* 97 EXPUNGE\r\n* 97 EXPUNGE\r\nW0008 OK Move completed.\r\n"),
        c("W0009 UID STORE 5 +FLAGS.SILENT (\\Deleted)"),
        s("W0009 OK Store completed.\r\n"),
        c("W0010 UID EXPUNGE 5"),
        s("* 1 EXPUNGE\r\nW0010 OK Expunge completed.\r\n"),
        c("W0011 SELECT \"Trash\" (QRESYNC (1700000003 9))"),
        // [CLOSED] separates responses for the previous mailbox.
        s(concat!(
            "* 5 EXPUNGE\r\n",
            "* OK [CLOSED] Previous mailbox closed.\r\n",
            "* 3 EXISTS\r\n",
            "* OK [UIDVALIDITY 1700000099] UIDs valid\r\n",
            "* OK [NOMODSEQ] No permanent modsequences\r\n",
            "W0011 OK [READ-WRITE] Select completed.\r\n"
        )),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = ImapClient::connect(stream).await.unwrap();
        c.login("user@example.org", "p\"a\\ss").await.unwrap();
        assert!(c.capabilities().has("QRESYNC"));
        let en = c.enable(&["CONDSTORE", "QRESYNC"]).await.unwrap();
        assert_eq!(en.len(), 2);
        let boxes = c.list().await.unwrap();
        let role = |n: &str| folder_role(boxes.iter().find(|b| b.name == n).unwrap());
        assert_eq!(role("Sent"), FolderRole::Sent);
        assert_eq!(role("Archive"), FolderRole::Archive);
        assert_eq!(role("Archive.2025"), FolderRole::Other);
        assert_eq!(role("Junk"), FolderRole::Spam);
        assert_eq!(role("Projects.Sent"), FolderRole::Other);
        let st = c.status("INBOX").await.unwrap();
        assert_eq!((st.exists, st.unseen, st.uid_next, st.uid_validity, st.highest_modseq), (120, Some(3), Some(501), Some(1700000000), Some(812)));

        let st = c.select("INBOX", false, Some((1700000000, 700))).await.unwrap();
        assert_eq!(st.vanished, vec![41, 43, 44, 45, 118]);
        assert_eq!(st.unseen, None);
        assert_eq!(st.changed_flags.len(), 2);
        assert_eq!(st.changed_flags[0].uid, 480);
        assert_eq!(st.changed_flags[0].flags, vec!["\\Seen", "$Forwarded"]);
        assert_eq!(st.changed_flags[1].modseq, Some(812));
        assert_eq!(c.selected(), Some("INBOX"));

        let (upd, gone) = c.fetch_changes_since(801).await.unwrap();
        assert_eq!(upd.len(), 1);
        assert_eq!(gone, vec![300, 301, 302]);

        let uid = c.append("Sent", &["\\Seen"], msg).await.unwrap();
        assert_eq!(uid, Some(77));
        let dest = wireshock_mail::imap::encode_utf7("Archive.Été");
        c.uid_move(&UidSet(vec![481, 480]), &dest).await.unwrap();
        c.delete_uids(&UidSet(vec![5])).await.unwrap();

        let st = c.select("Trash", false, Some((1700000003, 9))).await.unwrap();
        assert_eq!(st.exists, 3);
        assert_eq!(st.highest_modseq, None);
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn legacy_server_sync_literals_and_move_fallback() {
    // No LITERAL+, no MOVE, no UIDPLUS: synchronizing literals, COPY +
    // STORE + EXPUNGE fallback, APPEND without APPENDUID.
    let pw = "pässwörd";
    let script = vec![
        s("* OK IMAP4rev1 Service Ready\r\n"),
        c("W0001 CAPABILITY"),
        s("* CAPABILITY IMAP4rev1 IDLE NAMESPACE\r\nW0001 OK CAPABILITY completed\r\n"),
        c(&format!("W0002 LOGIN \"joe\" {{{}}}", pw.len())),
        s("+ Ready for additional command text.\r\n"),
        cb(pw.as_bytes()),
        cb(b"\r\n"),
        s("W0002 OK LOGIN completed.\r\n"),
        // No capabilities were sent with the OK -> client refreshes.
        c("W0003 CAPABILITY"),
        s("* CAPABILITY IMAP4rev1 IDLE NAMESPACE CHILDREN\r\nW0003 OK CAPABILITY completed\r\n"),
        c("W0004 LIST \"\" \"*\""),
        s(concat!(
            "* LIST (\\HasNoChildren) \"/\" \"Deleted Items\"\r\n",
            "* LIST (\\HasNoChildren) \"/\" \"Junk Email\"\r\n",
            "* LIST (\\HasNoChildren) \"/\" \"Sent Items\"\r\n",
            "* LIST (\\HasNoChildren) \"/\" Drafts\r\n",
            "* LIST (\\Marked \\HasNoChildren) \"/\" Inbox\r\n",
            "* LIST (\\HasNoChildren) \"/\" Archive\r\n",
            "W0004 OK LIST completed.\r\n"
        )),
        c("W0005 EXAMINE \"INBOX\""),
        s("* 0 EXISTS\r\n* OK [UIDVALIDITY 14] UIDVALIDITY value\r\nW0005 OK [READ-ONLY] EXAMINE completed.\r\n"),
        c("W0006 SELECT \"INBOX\""),
        s("* 3 EXISTS\r\n* OK [UIDVALIDITY 14] UIDVALIDITY value\r\n* OK [UIDNEXT 9] The next unique identifier value\r\nW0006 OK [READ-WRITE] SELECT completed.\r\n"),
        c("W0007 UID COPY 3,5:6 \"Archive\""),
        s("W0007 OK COPY completed.\r\n"),
        c("W0008 UID STORE 3,5:6 +FLAGS.SILENT (\\Deleted)"),
        s("W0008 OK STORE completed.\r\n"),
        c("W0009 EXPUNGE"),
        s("* 3 EXPUNGE\r\n* 2 EXPUNGE\r\n* 1 EXPUNGE\r\nW0009 OK EXPUNGE completed.\r\n"),
        c("W0010 APPEND \"Sent Items\" {12}"),
        s("+ Ready for additional command text.\r\n"),
        cb(b"Subject: x\r\n"),
        cb(b"\r\n"),
        s("W0010 OK APPEND completed.\r\n"),
        // Server rejects the literal: tagged NO instead of continuation.
        c("W0011 APPEND \"Nope\" {12}"),
        s("W0011 NO [TRYCREATE] Mailbox does not exist\r\n"),
        c("W0012 UID FETCH 77 (UID BODY.PEEK[])"),
        s("W0012 OK FETCH completed.\r\n"),
        c("W0013 NOOP"),
        s("* 4 EXISTS\r\nW0013 OK NOOP completed.\r\n"),
        c("W0014 LOGOUT"),
        s("* BYE Microsoft Exchange Server IMAP4 server signing off.\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = ImapClient::connect(stream).await.unwrap();
        c.login("joe", pw).await.unwrap();
        assert!(c.capabilities().has("CHILDREN"));
        let boxes = c.list().await.unwrap();
        let role = |n: &str| folder_role(boxes.iter().find(|b| b.name == n).unwrap());
        assert_eq!(role("Deleted Items"), FolderRole::Trash);
        assert_eq!(role("Junk Email"), FolderRole::Spam);
        assert_eq!(role("Sent Items"), FolderRole::Sent);
        assert_eq!(role("Drafts"), FolderRole::Drafts);
        assert_eq!(role("Archive"), FolderRole::Archive);
        // "Inbox" is normalised only when exactly INBOX case-insensitively.
        assert!(boxes.iter().any(|b| b.raw_name == "INBOX"));
        let st = c.select("INBOX", true, None).await.unwrap();
        assert_eq!(st.exists, 0);
        let st = c.select("INBOX", false, Some((14, 5))).await.unwrap();
        assert_eq!(st.highest_modseq, None);
        c.uid_move(&UidSet(vec![6, 3, 5]), "Archive").await.unwrap();
        // Bare CR in the message is normalised to CRLF too.
        let uid = c.append("Sent Items", &[], b"Subject: x\r").await.unwrap();
        assert_eq!(uid, None);
        let err = c.append("Nope", &[], b"Subject: x\n").await.unwrap_err();
        assert!(matches!(err, MailError::Server(ref m) if m.contains("TRYCREATE")), "{err:?}");
        // CONDSTORE not advertised -> Unsupported without a round trip.
        assert!(matches!(c.fetch_flags_changed_since(1).await, Err(MailError::Unsupported(_))));
        let err = c.fetch_raw(77).await.unwrap_err();
        assert!(matches!(err, MailError::MessageMissing(77)));
        c.noop().await.unwrap();
        c.logout().await.unwrap();
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn outlook_login_failures() {
    let script = vec![
        s("* OK The Microsoft Exchange IMAP4 service is ready. [TQBOADIAUABSADEAMQBDAEEAMAAwADEAMgAuAG4AYQBtAHAAcgBkADEAMQAuAHAAcgBvAGQA]\r\n"),
        c("W0001 CAPABILITY"),
        s("* CAPABILITY IMAP4 IMAP4rev1 AUTH=PLAIN AUTH=XOAUTH2 SASL-IR UIDPLUS ID UNSELECT CHILDREN IDLE NAMESPACE LITERAL+\r\nW0001 OK CAPABILITY completed.\r\n"),
        c("W0002 LOGIN \"someone@outlook.com\" \"app-password\""),
        s("W0002 NO LOGIN failed.\r\n"),
        c("W0003 LOGIN \"someone@outlook.com\" \"app-password\""),
        s("W0003 NO [UNAVAILABLE] Server temporarily unavailable\r\n"),
        c(&format!("W0004 AUTHENTICATE XOAUTH2 {}", wireshock_mail::oauth::xoauth2("someone@outlook.com", "bad"))),
        s("W0004 NO AUTHENTICATE failed.\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = ImapClient::connect(stream).await.unwrap();
        assert!(c.capabilities().has("LITERAL+"));
        let e = c.login("someone@outlook.com", "app-password").await.unwrap_err();
        assert!(e.is_auth(), "{e:?}");
        let e = c.login("someone@outlook.com", "app-password").await.unwrap_err();
        assert!(matches!(e, MailError::Server(_)), "{e:?}");
        let e = c.authenticate_xoauth2("someone@outlook.com", "bad").await.unwrap_err();
        assert!(e.is_auth());
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn bye_greeting_and_closed_connection() {
    let (stream, server) = pair(vec![s("* BYE Too many connections\r\n")]);
    let client = async move {
        match ImapClient::connect(stream).await {
            Err(MailError::Server(m)) => assert!(m.contains("Too many")),
            Err(e) => panic!("{e:?}"),
            Ok(_) => panic!("expected error"),
        }
    };
    tokio::join!(client, server);

    let (stream, server) = pair(vec![s("* OK [CAPABILITY IMAP4rev1] hi\r\n"), c("W0001 NOOP")]);
    let client = async move {
        let mut c = ImapClient::connect(stream).await.unwrap();
        assert!(matches!(c.noop().await, Err(MailError::Closed)));
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn large_literal_fetch_raw_and_section() {
    // ~6 MB message streamed through a 1 KB duplex buffer.
    let mut body = String::from("From: a@b.c\r\nSubject: big\r\nContent-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\n");
    while body.len() < 6_000_000 {
        body.push_str("QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0\r\n");
    }
    let section = "{weird} \"quoted\" (parens) )\r\n* 1 FETCH fake\r\n";
    let script = vec![
        s("* OK [CAPABILITY IMAP4rev1 LITERAL+] ready\r\n"),
        c("W0001 UID FETCH 9 (UID BODY.PEEK[])"),
        sb(format!("* 3 FETCH (UID 9 BODY[] {{{}}}\r\n", body.len()).as_bytes()),
        sb(body.as_bytes()),
        s(" FLAGS (\\Seen))\r\nW0001 OK done\r\n"),
        c("W0002 UID FETCH 9 (UID BODY.PEEK[2.1])"),
        // Server splits the response; section data comes in a second FETCH.
        s("* 3 FETCH (UID 9 FLAGS (\\Seen))\r\n"),
        s(&format!("* 3 FETCH (BODY[2.1] {})\r\n", lit(section))),
        s("W0002 OK done\r\n"),
        c("W0003 UID FETCH 9 (UID BODY.PEEK[TEXT])"),
        s("* 3 FETCH (UID 9 BODY[TEXT] NIL)\r\nW0003 OK done\r\n"),
    ];
    let (stream, server) = pair(script);
    let expected = body.clone();
    let client = async move {
        let mut c = ImapClient::connect(stream).await.unwrap();
        let raw = c.fetch_raw(9).await.unwrap();
        assert_eq!(raw.len(), expected.len());
        assert!(raw == expected.as_bytes());
        let part = c.fetch_section(9, "2.1").await.unwrap();
        assert_eq!(part, section.as_bytes());
        let part = c.fetch_section(9, "text").await.unwrap();
        assert!(part.is_empty());
        assert!(c.fetch_section(9, "1 BODY[]").await.is_err());
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn starttls_handoff() {
    let script = vec![
        s("* OK [CAPABILITY IMAP4rev1 STARTTLS LOGINDISABLED] ready\r\n"),
        c("W0001 STARTTLS"),
        s("W0001 OK Begin TLS negotiation now.\r\n"),
        // (TLS would happen here) after_tls re-reads capabilities.
        c("W0001 CAPABILITY"),
        s("* CAPABILITY IMAP4rev1 AUTH=PLAIN SASL-IR\r\nW0001 OK done\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let c = ImapClient::connect(stream).await.unwrap();
        assert!(c.capabilities().has("STARTTLS"));
        let raw = c.starttls().await.unwrap();
        let c = ImapClient::after_tls(raw).await.unwrap();
        assert!(c.capabilities().has("AUTH=PLAIN"));
        assert!(!c.capabilities().has("LOGINDISABLED"));
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn logindisabled_uses_authenticate_plain() {
    use base64::Engine;
    let ir = base64::engine::general_purpose::STANDARD.encode("\0u\0p");
    let script = vec![
        s("* OK [CAPABILITY IMAP4rev1 LOGINDISABLED AUTH=PLAIN] ready\r\n"),
        c("W0001 AUTHENTICATE PLAIN"),
        s("+ \r\n"),
        c(&ir),
        s("W0001 OK [CAPABILITY IMAP4rev1 IDLE] Logged in\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut c = ImapClient::connect(stream).await.unwrap();
        c.login("u", "p").await.unwrap();
        assert!(c.capabilities().has("IDLE"));
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn idle_reports_new_mail_and_terminates() {
    use wireshock_mail::imap::IdleEvent;
    let script = vec![
        s("* OK [CAPABILITY IMAP4rev1 IDLE LITERAL+] ready\r\n"),
        c("W0001 LOGIN \"u\" \"p\""),
        s("W0001 OK [CAPABILITY IMAP4rev1 IDLE LITERAL+] Logged in\r\n"),
        c("W0002 EXAMINE \"INBOX\""),
        s("* 3 EXISTS\r\n* OK [UIDVALIDITY 7] ok\r\n* OK [UIDNEXT 10] ok\r\nW0002 OK [READ-ONLY] done\r\n"),
        c("W0003 IDLE"),
        s("+ idling\r\n"),
        s("* OK Still here\r\n"),
        s("* 4 EXISTS\r\n"),
        c("DONE"),
        s("* 1 RECENT\r\nW0003 OK IDLE terminated\r\n"),
        c("W0004 IDLE"),
        s("+ idling\r\n"),
        c("DONE"),
        s("W0004 OK IDLE terminated\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async {
        let mut c = ImapClient::connect(stream).await.unwrap();
        c.login("u", "p").await.unwrap();
        c.select("INBOX", true, None).await.unwrap();
        c.idle_start().await.unwrap();
        c.idle_wait().await.unwrap();
        assert_eq!(c.idle_read().await.unwrap(), IdleEvent::Other);
        c.idle_wait().await.unwrap();
        assert_eq!(c.idle_read().await.unwrap(), IdleEvent::Exists(4));
        assert!(c.idle_done().await.unwrap());
        // Second round: cancelled wait (timer) loses nothing.
        c.idle_start().await.unwrap();
        let waited = tokio::time::timeout(std::time::Duration::from_millis(50), c.idle_wait()).await;
        assert!(waited.is_err());
        assert!(!c.idle_done().await.unwrap());
    };
    tokio::join!(client, server);
}

#[tokio::test]
async fn search_encodes_quoted_and_unicode_terms() {
    let script = vec![
        s("* OK IMAP ready\r\n"),
        c("W0001 CAPABILITY"),
        s("* CAPABILITY IMAP4rev1\r\nW0001 OK CAPABILITY\r\n"),
        c(r#"W0002 UID SEARCH CHARSET UTF-8 UNSEEN SUBJECT "Q4 \"forecast\"\\draft" NOT TEXT {5}"#),
        s("+ send literal\r\n"),
        cb("café".as_bytes()),
        cb(b"\r\n"),
        s("* SEARCH 23 5 23\r\nW0002 OK SEARCH completed\r\n"),
    ];
    let (stream, server) = pair(script);
    let client = async move {
        let mut client = ImapClient::connect(stream).await.unwrap();
        let ids = client.uid_search_terms(
            "UNSEEN",
            &[("SUBJECT", r#"Q4 "forecast"\draft"#), ("NOT TEXT", "café")],
        ).await.unwrap();
        assert_eq!(ids, vec![5, 23]);
    };
    tokio::join!(client, server);
}
