//! Deterministic sample mailbox content: people, newsletters, notifications,
//! a reply thread, attachments, non-ASCII headers. Dates are relative to the
//! server start time so everything falls inside the client's sync window.

use crate::proto::{crlf, rfc2822};
use crate::store::Store;
use base64::Engine;

pub struct Sample {
    pub folder: &'static str,
    pub minutes_ago: i64,
    pub flags: &'static [&'static str],
    pub raw: Vec<u8>,
}

const ME: &str = "Test User <test@example.com>";
const SEEN: &[&str] = &["\\Seen"];
const UNSEEN: &[&str] = &[];
const FLAGGED: &[&str] = &["\\Flagged"];
const SEEN_FLAGGED: &[&str] = &["\\Seen", "\\Flagged"];
const ANSWERED: &[&str] = &["\\Seen", "\\Answered"];
const DAY: i64 = 24 * 60;

fn text(body: &str) -> String {
    format!("Content-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: 8bit\n\n{body}")
}

fn alt(b: &str, text: &str, html: &str) -> String {
    format!(
        "Content-Type: multipart/alternative; boundary=\"{b}\"\n\nThis is a multi-part message in MIME format.\n\n--{b}\nContent-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: 7bit\n\n{text}\n--{b}\nContent-Type: text/html; charset=utf-8\nContent-Transfer-Encoding: 7bit\n\n{html}\n--{b}--\n"
    )
}

fn b64_wrapped(data: &[u8]) -> String {
    let s = base64::engine::general_purpose::STANDARD.encode(data);
    s.as_bytes()
        .chunks(76)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn newsletter(list_id: &str, unsub: &str) -> Vec<(String, String)> {
    vec![
        ("List-Id".into(), list_id.into()),
        ("List-Unsubscribe".into(), format!("<https://{unsub}/unsubscribe?u=8f3a91>, <mailto:unsubscribe@{unsub}?subject=unsubscribe>")),
        ("List-Unsubscribe-Post".into(), "List-Unsubscribe=One-Click".into()),
        ("Precedence".into(), "bulk".into()),
        ("Feedback-ID".into(), "campaign-2026:newsletter:esp".into()),
    ]
}

/// Assemble a message: Date + given headers + MIME-Version + body
/// (which starts with its own Content-Type header lines).
fn mail(now: i64, minutes_ago: i64, headers: &[(&str, &str)], extra: &[(String, String)], body: &str) -> Vec<u8> {
    let mut s = format!("Date: {}\n", rfc2822(now - minutes_ago * 60));
    for (k, v) in headers {
        s.push_str(&format!("{k}: {v}\n"));
    }
    for (k, v) in extra {
        s.push_str(&format!("{k}: {v}\n"));
    }
    s.push_str("MIME-Version: 1.0\n");
    s.push_str(body);
    crlf(s.as_bytes())
}

const PDF: &[u8] = b"%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >> endobj\n4 0 obj << /Length 44 >> stream\nBT /F1 24 Tf 72 700 Td (Contract v3) Tj ET\nendstream endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n";

const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49,
    0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D,
    0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

pub fn samples(now: i64) -> Vec<Sample> {
    let mut v = Vec::new();
    let mut add = |folder: &'static str, minutes_ago: i64, flags: &'static [&'static str], raw: Vec<u8>| {
        v.push(Sample { folder, minutes_ago, flags, raw })
    };
    let none: &[(String, String)] = &[];

    // --- Thread: Q4 roadmap review (4 messages, one sent by us) ----------
    let t1 = 6 * DAY + 300;
    add("INBOX", t1, ANSWERED, mail(now, t1, &[
        ("From", "Alice Chen <alice.chen@acme.example>"),
        ("To", ME),
        ("Subject", "Q4 roadmap review"),
        ("Message-ID", "<roadmap-1.alice@acme.example>"),
    ], none, &text("Hi,\n\nCould you take a look at the Q4 roadmap draft before Thursday? I mostly need\nfeedback on the sync milestones and whether the offline mode can ship in November.\n\nThanks!\nAlice\n")));
    let t2 = 6 * DAY + 120;
    add("Sent", t2, SEEN, mail(now, t2, &[
        ("From", ME),
        ("To", "Alice Chen <alice.chen@acme.example>"),
        ("Subject", "Re: Q4 roadmap review"),
        ("Message-ID", "<roadmap-2.test@example.com>"),
        ("In-Reply-To", "<roadmap-1.alice@acme.example>"),
        ("References", "<roadmap-1.alice@acme.example>"),
    ], none, &text("Hi Alice,\n\nLooks good overall. Offline mode in November is tight but doable if we\ncut the attachment cache from the first release.\n\nOn Mon, Alice Chen wrote:\n> Could you take a look at the Q4 roadmap draft before Thursday?\n")));
    let t3 = 5 * DAY + 600;
    add("INBOX", t3, SEEN, mail(now, t3, &[
        ("From", "Alice Chen <alice.chen@acme.example>"),
        ("To", ME),
        ("Cc", "Bob Martins <bob@acme.example>"),
        ("Subject", "Re: Q4 roadmap review"),
        ("Message-ID", "<roadmap-3.alice@acme.example>"),
        ("In-Reply-To", "<roadmap-2.test@example.com>"),
        ("References", "<roadmap-1.alice@acme.example> <roadmap-2.test@example.com>"),
    ], none, &text("Agreed on cutting the attachment cache. Adding Bob, who owns the sync work.\n\nBob, can you confirm the CONDSTORE path is ready?\n\n-- \nAlice Chen\nHead of Product, Acme\n")));
    let t4 = 4 * DAY + 200;
    add("INBOX", t4, UNSEEN, mail(now, t4, &[
        ("From", "Bob Martins <bob@acme.example>"),
        ("To", "Alice Chen <alice.chen@acme.example>, Test User <test@example.com>"),
        ("Subject", "Re: Q4 roadmap review"),
        ("Message-ID", "<roadmap-4.bob@acme.example>"),
        ("In-Reply-To", "<roadmap-3.alice@acme.example>"),
        ("References", "<roadmap-1.alice@acme.example> <roadmap-2.test@example.com> <roadmap-3.alice@acme.example>"),
    ], none, &text("Yes - CONDSTORE and QRESYNC are both in. We only need a week of soak testing.\n\nBob\n\nOn Tue, Alice Chen wrote:\n> Bob, can you confirm the CONDSTORE path is ready?\n")));

    // --- People ------------------------------------------------------------
    let t = 2 * DAY + 90;
    add("INBOX", t, UNSEEN, mail(now, t, &[
        ("From", "Maya Patel <maya.patel@gmail.example>"),
        ("To", ME),
        ("Subject", "Dinner on Saturday?"),
        ("Message-ID", "<CAF7x9q-dinner@mail.gmail.example>"),
    ], none, &text("Hey!\n\nWe're trying that new café on Rue Lepic on Saturday around 8. Want to join?\nJonas is bringing his sister too.\n\nMaya\n")));

    let t = 3 * DAY + 45;
    let png = b64_wrapped(PNG);
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Jonas Weber <jonas.weber@posteo.example>"),
        ("To", ME),
        ("Subject", "Photos from the hike"),
        ("Message-ID", "<hike-photos.20261115@posteo.example>"),
    ], none, &format!(
        "Content-Type: multipart/related; boundary=\"rel-01\"; type=\"multipart/alternative\"\n\n--rel-01\n{}\n--rel-01\nContent-Type: image/png; name=\"summit.png\"\nContent-Transfer-Encoding: base64\nContent-ID: <summit@posteo.example>\nContent-Disposition: inline; filename=\"summit.png\"\n\n{png}\n--rel-01--\n",
        alt("alt-01", "The view from the summit was unreal. More photos in the shared album.\n\nJonas", "<p>The view from the summit was unreal:</p><p><img src=\"cid:summit@posteo.example\" alt=\"summit\"></p><p>More photos in the shared album.</p><p>Jonas</p>").trim_end()
    )));

    let t = DAY + 400;
    let pdf = b64_wrapped(PDF);
    add("INBOX", t, FLAGGED, mail(now, t, &[
        ("From", "Priya Nair <priya.nair@lawfirm.example>"),
        ("To", ME),
        ("Subject", "Contract draft v3 for review"),
        ("Message-ID", "<contract-v3.priya@lawfirm.example>"),
    ], none, &format!(
        "Content-Type: multipart/mixed; boundary=\"mix-77\"\n\n--mix-77\nContent-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: 7bit\n\nHello,\n\nPlease find attached version 3 of the services contract. Changes are in\nsections 4 (liability) and 7 (termination). Let me know by Friday.\n\nBest regards,\nPriya Nair\n\n--mix-77\nContent-Type: application/pdf; name=\"Contract-v3.pdf\"\nContent-Transfer-Encoding: base64\nContent-Disposition: attachment; filename=\"Contract-v3.pdf\"\n\n{pdf}\n--mix-77--\n"
    )));

    let t = 5 * 60;
    add("INBOX", t, UNSEEN, mail(now, t, &[
        ("From", "=?ISO-8859-1?Q?Fran=E7ois_Dupont?= <francois.dupont@orange.example>"),
        ("To", ME),
        ("Subject", "=?ISO-8859-1?Q?R=E9union_=E0_Z=FCrich_:_ordre_du_jour?="),
        ("Message-ID", "<reunion-zurich.fd@orange.example>"),
    ], none, "Content-Type: text/plain; charset=ISO-8859-1\nContent-Transfer-Encoding: quoted-printable\n\nBonjour,\n\nVoici l'ordre du jour pour la r=E9union de jeudi =E0 Z=FCrich :\n- bilan du trimestre\n- strat=E9gie 2027\n- d=E9jeuner =E0 la brasserie\n\nCordialement,\nFran=E7ois\n"));

    let t = 8 * 60;
    add("INBOX", t, UNSEEN, mail(now, t, &[
        ("From", "Daniel Kim <daniel@devshop.example>"),
        ("To", ME),
        ("Subject", "Quick question about the API"),
        ("Message-ID", "<api-q.daniel@devshop.example>"),
    ], none, &alt("dk-1", "Hi! Does the /api/changes endpoint return tombstones for moved messages, or\nonly for deletes? Trying to get our client cache right.\n\nCheers, Daniel", "<div>Hi! Does the <code>/api/changes</code> endpoint return tombstones for moved messages, or only for deletes? Trying to get our client cache right.</div><div><br></div><div>Cheers, Daniel</div>")));

    let t = 9 * DAY;
    add("INBOX", t, SEEN_FLAGGED, mail(now, t, &[
        ("From", "Mom <linda.miller@comcast.example>"),
        ("To", ME),
        ("Subject", "Happy birthday!!"),
        ("Message-ID", "<bday-2026.linda@comcast.example>"),
    ], none, &text("Happy birthday sweetheart! Dad and I are so proud of you.\nCall us this weekend?\n\nLove,\nMom\n")));

    let t = 11 * DAY + 30;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Sam Rivera <sam.rivera@fastmail.example>"),
        ("To", ME),
        ("Subject", "Re: Lunch next week"),
        ("Message-ID", "<lunch-2.sam@fastmail.example>"),
        ("In-Reply-To", "<lunch-1.test@example.com>"),
        ("References", "<lunch-1.test@example.com>"),
    ], none, &text("Tuesday works. The ramen place at noon?\n\nSam\n")));

    let t = 14 * DAY + 200;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Elena Rossi <elena@rossi-design.example>"),
        ("To", ME),
        ("Subject", "Logo concepts - round 2"),
        ("Message-ID", "<logo-r2.elena@rossi-design.example>"),
    ], none, &text("Hi,\n\nI pushed round 2 of the logo concepts to the shared folder. I think the\nlightning-bolt variant works best at small sizes.\n\nElena\n")));

    // --- Newsletters -----------------------------------------------------------
    let t = 20 * 60;
    add("INBOX", t, UNSEEN, mail(now, t, &[
        ("From", "This Week in Rust <newsletter@this-week-in-rust.example>"),
        ("To", "test@example.com"),
        ("Subject", "This Week in Rust 621"),
        ("Message-ID", "<twir-621@this-week-in-rust.example>"),
    ], &newsletter("This Week in Rust <twir.this-week-in-rust.example>", "this-week-in-rust.example"),
    &alt("twir-621", "Hello and welcome to another issue of This Week in Rust!\n\nUpdates from Rust Community: async closures stabilised, a new edition guide...\n\nUnsubscribe: https://this-week-in-rust.example/unsubscribe", "<html><head><style>body{font-family:sans-serif}</style></head><body><h1>This Week in Rust 621</h1><p>Hello and welcome to another issue of <b>This Week in Rust</b>!</p><ul><li>Async closures stabilised</li><li>A new edition guide</li></ul><p><a href=\"https://this-week-in-rust.example/unsubscribe\">Unsubscribe</a></p></body></html>")));

    let t = DAY + 60;
    add("INBOX", t, UNSEEN, mail(now, t, &[
        ("From", "Morning Digest <hello@morningdigest.example>"),
        ("To", "test@example.com"),
        ("Subject", "Markets rally, a new chip war, and the best coffee gear"),
        ("Message-ID", "<md-20261127.8812@mail.morningdigest.example>"),
    ], &newsletter("<daily.morningdigest.example>", "morningdigest.example"),
    &alt("md-1", "Good morning. Here's what you need to know today.\n\nMARKETS: Stocks rallied on Thursday...", "<table width=\"100%\"><tr><td><h2>Good morning.</h2><p>Here's what you need to know today.</p><p><b>MARKETS:</b> Stocks rallied on Thursday&hellip;</p></td></tr></table>")));

    let t = 2 * DAY + 600;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "The Pragmatic Builder <pragmaticbuilder@substack.example>"),
        ("To", "test@example.com"),
        ("Subject", "How small teams ship sync engines"),
        ("Message-ID", "<20261126.substack.123456@substack.example>"),
    ], &newsletter("<pragmaticbuilder.substack.example>", "substack.example"),
    &alt("ss-1", "How small teams ship sync engines. Read in app.", "<div class=\"post\"><h1>How small teams ship sync engines</h1><p>Most sync engines fail for boring reasons&nbsp;&mdash; not algorithms.</p></div>")));

    let t = 4 * DAY + 30;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Product Hunt Daily <hello@digest.producthunt.example>"),
        ("To", "test@example.com"),
        ("Subject", "Top 5 launches today: an AI inbox, a tiny CRM and more"),
        ("Message-ID", "<ph-daily-1124@digest.producthunt.example>"),
    ], &newsletter("<daily.producthunt.example>", "producthunt.example"),
    &alt("ph-1", "Today's top launches: 1. WireShock - fast free webmail ...", "<p>Today's top launches:</p><ol><li>WireShock &ndash; fast free webmail</li><li>TinyCRM</li></ol>")));

    let t = 6 * DAY + 900;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Outdoor Co. <deals@outdoorco.example>"),
        ("To", "test@example.com"),
        ("Subject", "Black Friday: 40% off all tents ends tonight"),
        ("Message-ID", "<bf-2026-tents@em.outdoorco.example>"),
    ], &[
        ("List-Unsubscribe".to_string(), "<https://outdoorco.example/u/abc>".to_string()),
        ("X-Mailchimp-Id".to_string(), "a1b2c3".to_string()),
        ("Precedence".to_string(), "bulk".to_string()),
    ], &alt("oc-1", "40% off all tents. Shop now.", "<center><h1 style=\"color:#c00\">40% OFF ALL TENTS</h1><a href=\"https://outdoorco.example\">Shop now</a></center>")));

    let t = 10 * DAY;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Cloudflare <noreply@notify.cloudflare.example>"),
        ("To", "test@example.com"),
        ("Subject", "Developer Week recap: Durable Objects, D1 and more"),
        ("Message-ID", "<devweek-recap@notify.cloudflare.example>"),
    ], &newsletter("<developers.cloudflare.example>", "cloudflare.example"),
    &alt("cf-1", "Developer Week recap. SQLite in Durable Objects is now GA.", "<h1>Developer Week recap</h1><p>SQLite in Durable Objects is now GA.</p>")));

    // --- Notifications -----------------------------------------------------------
    let t = 3 * 60;
    add("INBOX", t, UNSEEN, mail(now, t, &[
        ("From", "github-actions[bot] <notifications@github.example>"),
        ("To", "FriDev/wireshock <wireshock@noreply.github.example>"),
        ("Cc", "Test User <test@example.com>, Review requested <review_requested@noreply.github.example>"),
        ("Subject", "[FriDev/wireshock] Add QRESYNC support to IMAP client (PR #42)"),
        ("Message-ID", "<FriDev/wireshock/pull/42@github.example>"),
        ("X-GitHub-Reason", "review_requested"),
        ("X-GitHub-Sender", "bob-martins"),
        ("List-Id", "FriDev/wireshock <wireshock.FriDev.github.example>"),
        ("List-Unsubscribe", "<mailto:unsub+abc@reply.github.example>"),
    ], none, &alt("gh-42", "@bob-martins requested your review on: FriDev/wireshock#42 Add QRESYNC support to IMAP client.\n\n-- \nReply to this email directly or view it on GitHub.", "<p><b>@bob-martins</b> requested your review on: <a href=\"https://github.example/FriDev/wireshock/pull/42\">#42</a> Add QRESYNC support to IMAP client.</p>")));

    let t = DAY + 700;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Acme Cloud <receipts@stripe.example>"),
        ("To", "test@example.com"),
        ("Subject", "Your receipt from Acme Cloud #2816-4471"),
        ("Message-ID", "<receipt-2816-4471@stripe.example>"),
        ("Auto-Submitted", "auto-generated"),
    ], none, &alt("rc-1", "Receipt #2816-4471\nAmount paid: $12.00\nDate paid: November 26, 2026\nPayment method: Visa - 4242", "<table><tr><td>Receipt #2816-4471</td></tr><tr><td>Amount paid</td><td><b>$12.00</b></td></tr></table>")));

    let t = 2 * DAY + 30;
    add("INBOX", t, UNSEEN, mail(now, t, &[
        ("From", "Google <no-reply@accounts.google.example>"),
        ("To", "test@example.com"),
        ("Subject", "Security alert: new sign-in on Linux"),
        ("Message-ID", "<security-alert-77@accounts.google.example>"),
        ("Auto-Submitted", "auto-generated"),
    ], none, &text("A new sign-in on Linux\n\ntest@example.com\nWe noticed a new sign-in to your account on a Linux device. If this was you,\nyou don't need to do anything.\n")));

    let t = 3 * DAY + 400;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Google Calendar <calendar-notification@google.example>"),
        ("To", "test@example.com"),
        ("Subject", "Invitation: Design sync @ Thu 3pm - 4pm (UTC)"),
        ("Message-ID", "<calendar-design-sync@google.example>"),
        ("Auto-Submitted", "auto-generated"),
    ], none, &text("Alice Chen has invited you to: Design sync\nWhen: Thursday 3pm - 4pm (UTC)\nJoining: meet.example/abc-defg-hij\n\nGoing? Yes - Maybe - No\n")));

    let t = 4 * DAY + 800;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Amazon.example <shipment-tracking@amazon.example>"),
        ("To", "test@example.com"),
        ("Subject", "Your order #112-4471929 has shipped"),
        ("Message-ID", "<ship-112-4471929@amazon.example>"),
    ], none, &alt("am-1", "Your package is on the way. Arriving Friday.", "<p>Your package is on the way. <b>Arriving Friday.</b></p>")));

    let t = 7 * DAY + 100;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "First Bank <alerts@firstbank.example>"),
        ("To", "test@example.com"),
        ("Subject", "Your November statement is ready"),
        ("Message-ID", "<stmt-nov-2026@firstbank.example>"),
        ("Auto-Submitted", "auto-generated"),
    ], none, &text("Your statement for the period ending November 20 is available in online banking.\nThis is an automated message, please do not reply.\n")));

    let t = 8 * DAY + 500;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Uber Receipts <noreply@uber.example>"),
        ("To", "test@example.com"),
        ("Subject", "Your Thursday evening trip with Uber"),
        ("Message-ID", "<trip-receipt-9921@uber.example>"),
    ], none, &alt("ub-1", "Thanks for riding, Test. Total: EUR 18.40", "<h2>Thanks for riding, Test</h2><p>Total: <b>&euro;18.40</b></p>")));

    let t = 12 * DAY + 60;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Jira <jira@acme.atlassian.example>"),
        ("To", "test@example.com"),
        ("Subject", "[JIRA] (WS-118) Folder roles wrong for localized Gmail"),
        ("Message-ID", "<JIRA.118.1700000000@acme.atlassian.example>"),
        ("Auto-Submitted", "auto-generated"),
        ("Precedence", "list"),
    ], none, &text("Bob Martins updated WS-118: Status changed from Open to In Progress.\n")));

    let t = 16 * DAY;
    add("INBOX", t, SEEN, mail(now, t, &[
        ("From", "Slack <no-reply@slack.example>"),
        ("To", "test@example.com"),
        ("Subject", "[Acme] New messages in #general"),
        ("Message-ID", "<slack-digest-5521@slack.example>"),
    ], none, &text("You have 4 unread messages in #general from Alice Chen and 2 others.\n")));

    // --- Other folders ------------------------------------------------------------
    let t = 18 * DAY;
    add("Archive", t, SEEN, mail(now, t, &[
        ("From", "Karen Lee <karen.lee@realty.example>"),
        ("To", ME),
        ("Subject", "Re: Apartment viewing"),
        ("Message-ID", "<viewing-2.karen@realty.example>"),
    ], none, &text("Saturday at 11 works for the viewing. The building code is 4512.\n\nKaren\n")));

    let t = 15 * DAY;
    add("Projects", t, SEEN, mail(now, t, &[
        ("From", "Alice Chen <alice.chen@acme.example>"),
        ("To", ME),
        ("Subject", "Spec feedback"),
        ("Message-ID", "<spec-feedback.alice@acme.example>"),
    ], none, &text("Left comments in the spec doc - mostly about the push notification cadence.\n")));

    let t = 20 * DAY;
    add("Projects/2026", t, SEEN, mail(now, t, &[
        ("From", "Bob Martins <bob@acme.example>"),
        ("To", ME),
        ("Subject", "Kickoff notes"),
        ("Message-ID", "<kickoff-2026.bob@acme.example>"),
    ], none, &text("Notes from the 2026 kickoff are attached in the wiki. Key dates: beta in Q2,\nGA in Q4.\n")));

    let t = 60;
    add("Drafts", t, &["\\Seen", "\\Draft"], mail(now, t, &[
        ("From", ME),
        ("To", "Maya Patel <maya.patel@gmail.example>"),
        ("Subject", "Re: Dinner on Saturday?"),
        ("Message-ID", "<draft-dinner.test@example.com>"),
        ("In-Reply-To", "<CAF7x9q-dinner@mail.gmail.example>"),
        ("References", "<CAF7x9q-dinner@mail.gmail.example>"),
    ], none, &text("Count me in! Should I bring")));

    let t = 3 * DAY;
    add("Trash", t, SEEN, mail(now, t, &[
        ("From", "Flash Sale <promo@deals-galore.example>"),
        ("To", "test@example.com"),
        ("Subject", "Last chance: mystery box inside"),
        ("Message-ID", "<mystery-box@deals-galore.example>"),
    ], &[("List-Unsubscribe".to_string(), "<https://deals-galore.example/u>".to_string())], &text("Open your mystery box before midnight!\n")));

    let t = DAY + 200;
    add("Spam", t, UNSEEN, mail(now, t, &[
        ("From", "Account Services <security@paypa1-verify.example>"),
        ("To", "test@example.com"),
        ("Subject", "URGENT: verify your account within 24 hours"),
        ("Message-ID", "<phish-001@paypa1-verify.example>"),
    ], none, &text("Your account has been limited. Click here to verify: http://paypa1-verify.example/login\n")));

    let t = 7 * DAY + 600;
    add("Sent", t, SEEN, mail(now, t, &[
        ("From", ME),
        ("To", "Team <team@acme.example>"),
        ("Subject", "Weekly update"),
        ("Message-ID", "<weekly-update-47.test@example.com>"),
    ], none, &text("Hi all,\n\nThis week: IMAP sync is feature complete, SMTP send works end to end,\nand the PWA passes the offline checks.\n\nThanks,\nTest\n")));

    let t = 12 * DAY;
    add("Sent", t, SEEN, mail(now, t, &[
        ("From", ME),
        ("To", "Sam Rivera <sam.rivera@fastmail.example>"),
        ("Subject", "Lunch next week"),
        ("Message-ID", "<lunch-1.test@example.com>"),
    ], none, &text("Free for lunch some day next week?\n")));

    v
}

/// Create the standard folders and load the samples (oldest first so UIDs
/// increase with date).
pub fn populate(store: &mut Store, now: i64) {
    store.create("INBOX", None);
    store.create("Sent", Some("\\Sent"));
    store.create("Drafts", Some("\\Drafts"));
    store.create("Archive", Some("\\Archive"));
    store.create("Trash", Some("\\Trash"));
    store.create("Spam", Some("\\Junk"));
    store.create("Projects", None);
    store.create("Projects/2026", None);
    let mut all = samples(now);
    all.sort_by_key(|s| std::cmp::Reverse(s.minutes_ago));
    for s in all {
        let flags: Vec<String> = s.flags.iter().map(|f| f.to_string()).collect();
        store.append(s.folder, &flags, now - s.minutes_ago * 60, s.raw);
    }
}
