// WireShock demo backend: an in-memory, deterministic mock of the whole /api
// surface (see crates/wireshock-types). Loaded by the web app's net layer when
// demo mode is on. All people, companies and domains here are fictional.

const LOC = globalThis.location || { origin: "", search: "", hostname: "localhost" };
const ORIGIN = LOC.origin || "";
const SS = (() => { try { return globalThis.sessionStorage || null; } catch { return null; } })();
const LOAD = Date.now();
const MIN = 6e4, HOUR = 36e5, DAY = 864e5;
const T0 = (() => { const d = new Date(LOAD); d.setHours(0, 0, 0, 0); return d.getTime(); })();
// Cursor epoch: unique per page load, so a client holding a cursor from a
// previous load gets `reset: true`.
const EPOCH = Math.floor(LOAD / 1000) * 1e6;
const REAUTH = /(?:^|[?&])demo=reauth(?:&|$)/.test(LOC.search || "");

function rng(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const hash = (s) => { let h = 2166136261; for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 16777619); return h >>> 0; };
const R = rng(20261129);
const clone = (v) => (v && typeof v === "object" ? JSON.parse(JSON.stringify(v)) : v);
const collapse = (s) => String(s || "").replace(/\s+/g, " ").trim();
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const mon = (k, base = LOAD) => { const d = new Date(base); return new Date(d.getFullYear(), d.getMonth() + k, 1).toLocaleString("en-US", { month: "long" }); };
const fmtDate = (t) => new Date(t).toLocaleString("en-US", { weekday: "short", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
const fmtDay = (t) => new Date(t).toLocaleString("en-US", { weekday: "long", month: "long", day: "numeric" });
const fmtTime = (t) => new Date(t).toLocaleString("en-US", { hour: "numeric", minute: "2-digit" });
const money = (n) => "$" + n.toFixed(2).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
function htmlToText(h) {
  return String(h || "").replace(/<(style|head)[\s\S]*?<\/\1>/gi, "").replace(/<br\s*\/?>/gi, "\n")
    .replace(/<\/(p|div|tr|h\d|li|table)>/gi, "\n").replace(/<[^>]+>/g, " ").replace(/&nbsp;/g, " ")
    .replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&amp;/g, "&");
}

// d days ago at clock hour h; for d = 0, h means "hours ago".
function at(d, h) {
  if (d <= 0) return LOAD - Math.round(h * HOUR) - 41e3;
  return T0 - d * DAY + Math.round(h * HOUR) + ((d * 7919 + Math.round(h * 60)) % 53) * 1e3;
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

let seq = 0;
const accounts = new Map(); // id -> Account + $seq
const folders = new Map();  // id -> Folder + $seq
const msgs = new Map();     // id -> MessageSummary + $seq
const bodies = new Map();   // id -> detail extras
const tombs = [];           // {seq, kind, ref}
const ops = new Map();      // client_op_id -> result
const icsInfo = new Map();  // message id -> event
let folderN = 1, msgN = 1001, threadN = 0, accN = 1;
let signedOut = SS ? SS.getItem("wsDemoSignedOut") === "1" : false;
let settings = { theme: "system", smart_inbox: true, swipe_left: "archive", swipe_right: "toggle_read", load_remote_images: false, track_sent_opens: false, undo_send_seconds: 5, density: "comfortable" };
let passkeys = [
  { id: "pk_demo_laptop", name: "Laptop passkey", created_at: LOAD - 118 * DAY, last_used_at: LOAD - 2 * HOUR },
  { id: "pk_demo_phone", name: "Phone passkey", created_at: LOAD - 64 * DAY, last_used_at: LOAD - 3 * DAY },
];
const USER = { id: "usr_demo_alex", email: "alex.rivera.demo@gmail.com", name: "Alex Rivera", avatar_url: null, created_at: LOAD - 120 * DAY, is_admin: true, plan: "free" };
// Plan limits (mirrors the hosted free plan) and admin data.
const LIMITS = { max_accounts: 2, cache_bytes: 500 * 1024 * 1024, background_sync_secs: 300, max_send_bytes: 25 * 1024 * 1024 };
const INFO = { name: "WireShock", version: "demo", signups: "invite", instance_name: null, public_url: ORIGIN, push: true, open_tracking_available: true };
const otherUsers = [
  { id: "usr_demo_sam", email: "sam.delgado@kestrelworks.example", name: "Sam Delgado", is_admin: false, created_at: LOAD - 40 * DAY, last_seen_at: LOAD - 3 * HOUR, passkeys: 1, plan: "free" },
  { id: "usr_demo_elena", email: "elena.rivera@pinemail.example", name: "Elena Rivera", is_admin: false, created_at: LOAD - 12 * DAY, last_seen_at: LOAD - 2 * DAY, passkeys: 0, plan: "free" },
];
let invites = [
  { code: "MAPLE-7Q4K-2D", note: "For Marco", email: null, created_at: LOAD - 2 * DAY, expires_at: LOAD + 5 * DAY, used_at: null, used_by: null },
  { code: "CEDAR-9H2P-6V", note: "Sam", email: "sam.delgado@kestrelworks.example", created_at: LOAD - 41 * DAY, expires_at: LOAD - 34 * DAY, used_at: LOAD - 40 * DAY, used_by: "sam.delgado@kestrelworks.example" },
];
const inviteOut = (i) => ({ ...clone(i), url: `${ORIGIN}/#/signup?invite=${i.code}` });
function usage() {
  return { plan: USER.plan, limits: clone(LIMITS), accounts: accounts.size, cache_bytes: [...bodies.keys()].length * 38 * 1024 };
}
const COLORS = ["#1D6BF3", "#06B6D4", "#10B981", "#F59E0B", "#6366F1", "#EC4899", "#14B8A6", "#8B5CF6"];

const ACC_F = ["id", "email", "display_name", "color", "provider", "protocol", "auth_kind", "incoming", "outgoing", "username", "status", "notify", "signature", "signature_sync", "signature_source", "sort_order", "last_sync_at", "created_at"];
const FOL_F = ["id", "account_id", "path", "name", "delimiter", "role", "unread", "total", "selectable"];
const SUM_F = ["id", "account_id", "folder_id", "thread_id", "from", "to", "cc", "subject", "snippet", "date", "flags", "has_attachments", "category", "size", "snoozed_until", "resurfaced_at", "message_id_header"];
const pickF = (o, f) => { const r = {}; for (const k of f) r[k] = clone(o[k] === undefined ? null : o[k]); return r; };
const accOut = (a) => pickF(a, ACC_F);
const folOut = (f) => pickF(f, FOL_F);
const sum = (m) => pickF(m, SUM_F);

function makeFolders(accId, provider, custom = []) {
  const defs = provider === "gmail"
    ? [["INBOX", "Inbox", "inbox"], ["[Gmail]/Sent Mail", "Sent Mail", "sent"], ["[Gmail]/Drafts", "Drafts", "drafts"], ["[Gmail]/All Mail", "All Mail", "archive"], ["[Gmail]/Trash", "Trash", "trash"], ["[Gmail]/Spam", "Spam", "spam"]]
    : [["INBOX", "Inbox", "inbox"], ["Sent", "Sent", "sent"], ["Drafts", "Drafts", "drafts"], ["Archive", "Archive", "archive"], ["Trash", "Trash", "trash"], ["Spam", "Spam", "spam"]];
  for (const c of custom) defs.push([c, c, "other"]);
  for (const [path, name, role] of defs) {
    const f = { id: folderN++, account_id: accId, path, name, delimiter: "/", role, unread: 0, total: 0, selectable: true, $seq: ++seq };
    folders.set(f.id, f);
  }
}
const folderOf = (accId, key) => {
  for (const f of folders.values()) if (f.account_id === accId && (f.role === key || (f.role === "other" && f.name.toLowerCase() === key))) return f;
  return null;
};
function recount(fid) {
  const f = folders.get(fid); if (!f) return;
  let unread = 0, total = 0;
  for (const m of msgs.values()) if (m.folder_id === fid) { total++; if (!m.flags.seen) unread++; }
  if (f.unread !== unread || f.total !== total) { f.unread = unread; f.total = total; f.$seq = ++seq; }
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

const ACCS = {
  work: { id: "acc_demo_work", email: "alex.rivera@kestrelworks.example", display_name: "Alex Rivera", color: "#1D6BF3", provider: "other", protocol: "imap", auth_kind: "password",
    incoming: { host: "imap.kestrelworks.example", port: 993, security: "tls" }, outgoing: { host: "smtp.kestrelworks.example", port: 465, security: "tls" },
    notify: "people", signature: "Alex Rivera\nSenior Product Designer · Kestrel Works", signature_sync: false, signature_source: "sent_mail", custom: ["Clients"] },
  personal: { id: "acc_demo_personal", email: "alex.rivera.demo@gmail.com", display_name: "Alex Rivera", color: "#06B6D4", provider: "gmail", protocol: "imap", auth_kind: "gmail_oauth",
    incoming: { host: "imap.gmail.com", port: 993, security: "tls" }, outgoing: { host: "smtp.gmail.com", port: 465, security: "tls" },
    notify: "all", signature: "<b>Alex Rivera</b><br>alex.rivera.demo@gmail.com", signature_sync: true, signature_source: "gmail_api", custom: ["Receipts", "Travel"] },
  studio: { id: "acc_demo_studio", email: "alex@fernhillstudio.example", display_name: "Alex · Fernhill Studio", color: "#F59E0B", provider: "other", protocol: "imap", auth_kind: "password",
    incoming: { host: "mail.fernhillstudio.example", port: 993, security: "tls" }, outgoing: { host: "mail.fernhillstudio.example", port: 587, security: "starttls" },
    notify: "people", signature: "Alex Rivera\nFernhill Studio — brand & product design\nfernhillstudio.example", signature_sync: false, signature_source: "sent_mail", custom: ["Clients", "Invoices"] },
};
Object.values(ACCS).forEach((a, i) => {
  const { custom, ...rest } = a;
  const status = REAUTH && a.provider === "gmail" ? { type: "auth_error", message: "Google revoked access — reconnect to resume syncing." } : { type: "ok" };
  accounts.set(a.id, { ...rest, username: a.email, status, sort_order: i, last_sync_at: status.type === "ok" ? LOAD - (40 + i * 70) * 1e3 : LOAD - 3 * HOUR, created_at: LOAD - (118 - i * 9) * DAY, $seq: ++seq });
  makeFolders(a.id, a.provider, custom);
});
const ME = (k) => ({ name: k === "studio" ? "Alex Rivera" : ACCS[k].display_name, email: ACCS[k].email });

// ---------------------------------------------------------------------------
// People
// ---------------------------------------------------------------------------

const P = {
  maya: ["Maya Chen", "maya.chen@kestrelworks.example"], jordan: ["Jordan Okafor", "jordan.okafor@kestrelworks.example"],
  priya: ["Priya Nair", "priya.nair@kestrelworks.example"], sam: ["Sam Delgado", "sam.delgado@kestrelworks.example"],
  leo: ["Leo Hartmann", "leo.hartmann@kestrelworks.example"], hana: ["Hana Sato", "hana.sato@kestrelworks.example"],
  grace: ["Grace Whitfield", "grace.whitfield@northwind-analytics.example"], daniel: ["Daniel Kim", "daniel@kimadvisory.example"],
  rosa: ["Rosa Alvarez", "rosa.alvarez@tidewaterhealth.example"], nora: ["Nora Lindqvist", "nora.lindqvist@pinemail.example"],
  theo: ["Theo Park", "theo.park@inkwell.example"], gary: ["Gary Whitcombe", "gary@maplecourtproperties.example"],
  mom: ["Elena Rivera", "elena.rivera@pinemail.example"], marco: ["Marco Rivera", "marco.rivera@pinemail.example"],
  tessa: ["Tessa Morgan", "tessa.morgan@brightpathtalent.example"], jules: ["Jules Moreau", "jules.moreau@inkwell.example"],
  aisha: ["Aisha Bello", "aisha.bello@pinemail.example"], ines: ["Inés Ortega", "ines.ortega@inkwell.example"],
  sofia: ["Sofia Marsh", "sofia.marsh@pinemail.example"], kai: ["Kai Nakamura", "kai.nakamura@inkwell.example"],
  sven: ["Sven Aldridge", "sven.aldridge@pinemail.example"], iris: ["Iris Calloway", "iris@brightloom.example"],
  ben: ["Ben Adeyemi", "ben@copperleafcoffee.example"], copacct: ["Copperleaf Accounts", "accounts@copperleafcoffee.example"],
  ruth: ["Ruth Ng", "ruth@ngtaxandbooks.example"], lena: ["Lena Fischer", "lena@claywork.example"],
  owen: ["Owen Price", "owen@marginsmag.example"], mara: ["Mara Quinn", "mara@tidalyoga.example"],
  oskar: ["Oskar Brandt", "oskar@brandtdev.example"],
};
const A = (k) => ({ name: P[k][0], email: P[k][1] });
const S = []; // seed entries

function toHtml(text) {
  const blocks = text.split(/\n\n+/).map((b) => {
    if (b.startsWith("> ") || b.startsWith("On ")) return `<blockquote style="margin:0 0 0 4px;padding-left:12px;border-left:3px solid #d6d9e0;color:#6b7080">${esc(b).replace(/\n/g, "<br>")}</blockquote>`;
    const lines = b.split("\n");
    if (lines.every((l) => /^(•|\d+\.) /.test(l))) return `<ul style="margin:0 0 14px;padding-left:20px">${lines.map((l) => `<li>${esc(l.replace(/^(•|\d+\.) /, ""))}</li>`).join("")}</ul>`;
    return `<p style="margin:0 0 14px">${esc(b).replace(/\n/g, "<br>")}</p>`;
  });
  return `<div style="font-family:-apple-system,'Segoe UI',Helvetica,Arial,sans-serif;font-size:14px;line-height:1.55;color:#1f2330">${blocks.join("")}</div>`;
}
const att = (list) => (list || []).map(([filename, mime_type, size], i) => ({ part_id: String(i + 2), filename, mime_type, size, inline: false, content_id: null }));

function th(acct, subject, o, list) {
  const tid = `thr_${(++threadN).toString(36).padStart(4, "0")}${hash(subject).toString(36).slice(0, 4)}`;
  let prev = null, prevOther = null;
  list.forEach(([d, h, from, to, text0, mo = {}], i) => {
    const isMe = from === "me", draft = !!mo.draft;
    const fromA = isMe ? ME(acct) : A(from);
    let text = text0;
    if (isMe && ACCS[acct].signature && !draft) text += "\n\n-- \n" + ACCS[acct].signature;
    if (prev && !draft) text += `\n\nOn ${fmtDate(prev.date)}, ${prev.name} <${prev.email}> wrote:\n` + prev.text.split("\n").filter(Boolean).slice(0, 3).map((l) => "> " + l).join("\n");
    const date = at(d, h);
    const e = {
      acct, folder: draft ? "drafts" : isMe ? "sent" : mo.f || o.f || "inbox", date, from: fromA,
      to: [].concat(to).map((k) => (k === "me" ? ME(acct) : A(k))), cc: (mo.cc || []).map(A),
      subject: mo.subj || (i === 0 ? subject : "Re: " + subject), snip: text0, text, html: mo.html ? toHtml(text) : null,
      att: att(mo.att), flags: { seen: !mo.u, flagged: !!mo.p, answered: false, draft }, category: "people", thread: tid,
    };
    S.push(e);
    if (isMe && !draft && prevOther) prevOther.flags.answered = true;
    if (!isMe) prevOther = e;
    if (!draft) prev = { name: fromA.name, email: fromA.email, date, text: text0 };
  });
}

// ----- Work ---------------------------------------------------------------
th("work", "Checkout redesign — review notes v3", {}, [
  [1, 9.4, "maya", "me", `Hi Alex,

Thanks for sharing v3 of the checkout flows. Overall this is a big step up — the single-page layout makes the order summary much easier to scan, and the new address autocomplete pattern feels right.

A few notes from today's review:

1. The promo code field is still competing with the primary button. Could we collapse it behind a text link?
2. On small screens the sticky total covers the last form field when the keyboard is open.
3. I'd love to see the error states for declined cards before we hand off.

Annotated PDF from the session is attached. Can we aim to close these out by Thursday?

Maya`, { cc: ["jordan", "priya"], att: [["checkout-v3-review-notes.pdf", "application/pdf", 2184331]], p: 1, html: 1 }],
  [1, 11.2, "me", "maya", `Thanks Maya — all fair points.

1. Agreed on the promo field. I'll try a "Have a code?" link that expands inline.
2. Good catch. I'll collapse the sticky total into the header once the keyboard opens.
3. Declined-card states are half done; I'll finish them today.

I'll post an updated file tomorrow morning.`, { cc: ["jordan", "priya"] }],
  [1, 15.5, "jordan", "me", `One engineering note on (2): we can detect the virtual keyboard with the visual viewport API, so collapsing the total is cheap to build. Expanding the promo code inline is fine too.

Could you also spec what happens when the payment provider times out? Right now we just spin forever.

J`, { cc: ["maya", "priya"] }],
  [0, 3.2, "priya", "me", `Jumping in from the product side — the timeout case is a good call, Jordan. Support logged 40+ tickets last month from people who double-charged themselves by hitting Pay twice.

Alex, can the timeout state include a clear "you haven't been charged" message? That alone would cut a lot of those tickets.`, { cc: ["maya", "jordan"] }],
  [0, 2.0, "me", "priya", `Yes, absolutely. I've added a timeout state with a reassurance line and a retry button, and Pay is now disabled while a request is in flight.

Updated flows are in the file under "v3.1 — review fixes". Shout if anything looks off.`, { cc: ["maya", "jordan"] }],
  [0, 0.7, "maya", "me", `This looks great — approved for handoff. Really nice work turning it around so quickly. Let's walk Jordan's team through it at standup tomorrow.`, { cc: ["jordan", "priya"], u: 1 }],
]);
th("work", "Q1 roadmap sync — agenda", {}, [
  [2, 10, "priya", "me", `Hi both,

Ahead of Thursday's roadmap sync, here's the draft agenda:

• Recap of Q4 outcomes (10 min)
• Top three bets for Q1 and what design needs for each (20 min)
• Research capacity and the onboarding study (15 min)
• Open questions (15 min)

If there's anything you'd like to add, reply here by Wednesday. I'll send the deck the night before.

Priya`, { cc: ["maya"], html: 1 }],
  [2, 13.5, "me", "priya", `Thanks Priya. Could we add five minutes on the design system migration? It touches most of the Q1 bets and I'd like to flag the sequencing early.`, { cc: ["maya"] }],
]);
th("work", "Usability study recap: onboarding (round 1)", {}, [
  [4, 16, "sam", "me", `Hey Alex,

Full recap from last week's sessions is attached. Short version:

• 7 of 8 participants finished setup, but median time was 6m 40s (target was under 4).
• The workspace naming step caused the most hesitation — people weren't sure if it could be changed later.
• Everyone loved the template picker. Two people called it the best part.

I've tagged clips for each finding in the research repo. Happy to walk through them whenever suits.

Sam`, { cc: ["maya"], att: [["onboarding-study-round1.pdf", "application/pdf", 1460221]], p: 1 }],
  [3, 9.5, "me", "sam", `This is fantastic, Sam — thank you. The naming finding lines up with what we see in the funnel data. I'll mock up a version that lets people skip it and rename later. Could we test that in round 2?`],
]);
th("work", "Recruiting participants for round 2", {}, [
  [1, 14, "sam", "me", `Round 2 is a go. I've booked six participants for next Tuesday and Wednesday, mostly small-team admins this time. Can you have the skip-naming prototype ready by Monday afternoon so I can do a pilot run?`],
  [1, 16.8, "me", "sam", `Monday afternoon works. I'll share a link to the prototype by lunch so you have time to break it.`],
]);
th("work", "Dashboard concepts — feedback from our team", {}, [
  [6, 11, "grace", "me", `Hi Alex,

We reviewed the three dashboard concepts with our ops leads on Friday. The clear favourite was concept B (the timeline view) — people liked seeing anomalies in context instead of in a separate alerts tab.

Two requests:
• Could the timeline support comparing two date ranges side by side?
• The palette felt a little low contrast on the projector in our meeting room.

Otherwise we're excited to move forward. Thanks again for a great set of concepts.

Best,
Grace Whitfield
Head of Operations, Northwind Analytics`],
  [5, 10.2, "me", "grace", `Hi Grace,

Great to hear concept B landed well. Side-by-side comparison is very doable — I'll sketch an overlay option and a split view so we can compare. I'll also bump contrast across the palette and check everything against WCAG AA.

Revised screens will be with you by next Wednesday.`],
  [0, 5.5, "grace", "me", `Hi Alex,

Quick nudge: our leadership review moved up to Monday, so if there's any chance of a sneak peek at the split view before then, it would make a big difference.

No pressure if it's not ready — rough is fine!

Grace`, { u: 1, html: 1 }],
  [0, 1.8, "me", "grace", `Hi Grace,

Good news — I can share an early version of the split view on Friday. It's rough around the edges, but it should give leadership a good sense of`, { draft: 1 }],
]);
th("work", "Lunch & learn idea: motion in UI", {}, [
  [9, 12, "leo", "me", `Alex — loved your talk at the design guild last month. Would you be up for a 30-minute lunch & learn on motion in UI for the whole company? Engineers keep asking about easing and timing, and I think you'd make it fun. Any Friday in the next few weeks works.`],
  [9, 14.3, "me", "leo", `I'd love to! How about Friday the 12th? I'll put together a short deck with before/after examples from our own product.`],
]);
th("work", "Design tokens in the component library", {}, [
  [8, 10.5, "jordan", "me", `Hey Alex, we're starting to wire the new design tokens into the component library. Quick question: should spacing tokens be named by size (space-4, space-8) or by intent (inset-sm, stack-md)? The team is split and I'd rather follow whatever matches the design files.`],
  [8, 12, "me", "jordan", `Good question. The design files use size-based names, so let's go with space-4 / space-8 as the base layer. We can add a small set of semantic aliases on top later if we need them, but I'd keep it lean for now.`],
  [7, 9.6, "jordan", "me", `Perfect, that's what I hoped. First PR is up — mind giving the token JSON a quick look when you have a minute?`],
]);
th("work", "Intro: Alex <> Rosa (Tidewater Health)", {}, [
  [12, 8.5, "daniel", ["me", "rosa"], `Alex, Rosa — making a long-overdue introduction.

Rosa leads design at Tidewater Health and is building out a design systems team. Alex is a senior product designer at Kestrel Works and has done some of the best design systems work I've seen.

I think you two would have a lot to talk about. I'll let you take it from here!

Daniel`],
  [12, 10, "me", "rosa", `Thanks Daniel (moving you to bcc)!

Rosa, lovely to meet you. I'd be glad to chat — I'm usually free Tuesday or Thursday afternoons. Would a 30-minute call next week work?`],
  [11, 15, "rosa", "me", `Hi Alex, thanks so much for replying so quickly. Thursday at 3pm works great — I'll send an invite. I'd love to hear how you approached adoption across teams; that's where we're stuck right now.`],
]);
th("work", "Save the dates: design offsite", { f: "archive" }, [
  [31, 10, "maya", "me", `Hi all,

We're planning a two-day design offsite on ${mon(4)} 18–19 at Harbourlight Lodge. Please hold the dates! The agenda is still taking shape, but expect workshops, a critique marathon and at least one very competitive board game night.

More details in ${mon(2)}.

Maya`],
]);
th("work", "Brand refresh retro", { f: "archive" }, [
  [36, 15, "leo", "me", `Thanks everyone for a smooth brand refresh launch. Before we all forget, let's do a short retro: what worked, what didn't, and what we'd change next time. I've started a doc — please add your thoughts by Friday.`, { cc: ["maya"] }],
  [35, 9, "me", "leo", `Added mine. Biggest win for me was the weekly review cadence with marketing. Biggest pain: we locked the typography too late and had to rework a lot of templates.`, { cc: ["maya"] }],
]);
th("work", "Accessibility audit results", {}, [
  [5, 15.5, "priya", "me", `Hi Alex,

The external accessibility audit is back. Good news: no blockers. There are 23 findings, mostly colour contrast on secondary text and a few missing focus states in the settings pages. Full list attached.

Could you take a first pass at prioritising them? I'd like to get the high-severity ones into the next sprint.`, { att: [["a11y-audit-findings.csv", "text/csv", 6120]] }],
  [4, 11, "me", "priya", `On it. I've grouped them into three buckets — 6 high, 11 medium, 6 low. Most of the high ones are focus states, which are quick fixes. I'll walk Jordan through them tomorrow.`],
]);
th("work", "Please welcome Hana to the design team!", { f: "archive" }, [
  [26, 9.2, "leo", "me", `Hi team,

Please join me in welcoming Hana Sato, who joins us today as a product designer! Hana comes to us from a small agency where she worked on everything from mobile banking to museum wayfinding.

Alex will be Hana's onboarding buddy for the first few weeks. Say hi when you see her around!

Leo`],
]);
th("work", "Quick question on the icon set", {}, [
  [0, 0.4, "hana", "me", `Hi Alex! Sorry if this is a silly question — for the new settings icons, should I draw them on the 20px or the 24px grid? The library has both and I couldn't find which one we're using going forward. Thanks!`, { u: 1 }],
]);
th("work", "Phase 2 statement of work", { f: "clients" }, [
  [21, 14, "grace", "me", `Hi Alex,

Attached is the draft statement of work for phase 2. The main changes from phase 1 are the added mobile scope and a fortnightly review cadence. Let me know if anything looks off before I send it to procurement.`, { att: [["northwind-phase2-sow.pdf", "application/pdf", 312904]] }],
  [20, 10, "me", "grace", `Thanks Grace. The scope looks right. One small thing: could we list the mobile breakpoints explicitly so there's no ambiguity later? Otherwise good to go from my side.`],
]);
th("work", "Kudos on the reporting launch", { f: "archive" }, [
  [40, 17, "leo", "me", `Alex — just wanted to say the new reporting views are getting great feedback. Two of our biggest customers mentioned them unprompted on calls this week. Thank you for pushing so hard on the details.`],
]);
th("work", "Could you demo at Thursday's all-hands?", {}, [
  [3, 14, "priya", "me", `Hi Alex, would you be up for a 5-minute demo of the new checkout flow at Thursday's all-hands? Nothing polished — a quick walkthrough of the prototype would be perfect.`],
  [3, 15, "me", "priya", `Happy to! I'll keep it short and focus on the timeout and error states, since those are the biggest changes.`],
]);
th("work", "Dark mode: a few contrast bugs", {}, [
  [0, 2.3, "jordan", "me", `Found a few dark mode issues while testing the release build: disabled button text is nearly invisible, and the chart gridlines disappear completely on the analytics page. Screenshots attached. Not urgent, but it would be great to fix them before Friday's release.`,
    { u: 1, att: [["dark-mode-buttons.png", "image/png", 184220], ["dark-mode-chart.png", "image/png", 231876]] }],
]);
th("work", "Portfolio review for Hana — can you pair?", {}, [
  [2, 16, "maya", "me", `Hi Alex, Hana's 30-day check-in is next week. Would you pair with me on a light portfolio review of her first projects? Mostly to give her encouragement and a couple of concrete growth areas. 45 minutes, any afternoon.`, { u: 1 }],
]);

// ----- Personal -----------------------------------------------------------
th("personal", "Saturday hike — Ridgeback Trail?", {}, [
  [2, 19, "nora", ["me", "theo"], `Hi both!

Forecast for Saturday looks clear and cool. Anyone up for the Ridgeback Trail loop? It's about 14 km with a lovely lookout at the halfway point. I was thinking we meet at the trailhead at 8:00 to beat the crowds.

I can drive if anyone needs a lift.

Nora`],
  [2, 20.5, "theo", ["nora", "me"], `I'm in! I'll bring the good trail mix. 8am is early but I'll survive. Nora, could I grab that lift?`],
  [1, 8.2, "me", ["nora", "theo"], `Count me in too. I'll pack sandwiches for everyone — any food restrictions I should know about? Also my headlamp is broken, so let's hope we're back before dark.`],
  [0, 4.4, "nora", ["me", "theo"], `Yay! No restrictions here, and Theo eats everything. Quick update: the ranger station says the creek crossing is a bit high after this week's rain, so bring shoes you don't mind getting wet. See you at 8!`, { u: 1 }],
]);
th("personal", "Lease renewal for unit 4B", {}, [
  [10, 11, "gary", "me", `Hi Alex,

Your current lease for unit 4B ends on the last day of ${mon(2)}. We'd be happy to renew for another 12 months. The new monthly rent would be $1,940, a 3% increase that reflects rising maintenance and insurance costs.

The renewal agreement is attached. Please let me know by ${mon(1)} 15 whether you'd like to renew.

Best regards,
Gary Whitcombe
Maple Court Properties`, { att: [["lease-renewal-unit-4B.pdf", "application/pdf", 248310]], p: 1, html: 1 }],
  [9, 20, "me", "gary", `Hi Gary,

Thanks for sending this over. I'd like to renew. Before I sign, could we get the bathroom fan fixed? It's been noisy since the summer and I mentioned it back in August.

Thanks,
Alex`],
  [8, 9.1, "gary", "me", `Hi Alex, absolutely — sorry that slipped through. I've booked our maintenance tech for next Tuesday between 10 and 12. Once that's done, just sign and return the agreement whenever is convenient.`],
]);
th("personal", "Sunday dinner?", {}, [
  [3, 18, "mom", ["me", "marco"], `Hi my loves,

Dad and I would love to have you both over for dinner on Sunday. I'm making the lemon chicken and your grandmother's almond cake. Come around 5? Let me know if you can make it — and Marco, please bring Lucy too!

Love,
Mom`],
  [3, 19.2, "marco", ["mom", "me"], `We'll be there! Lucy is asking if she can bring a salad. Alex, want to carpool?`],
  [3, 21, "me", ["mom", "marco"], `Wouldn't miss it. I'll bring wine and flowers. Marco — yes please, pick me up at 4:30?`],
]);
th("personal", "Senior Product Designer at Halcyon Labs", {}, [
  [16, 10, "tessa", "me", `Hi Alex,

I came across your portfolio and was really impressed by your work on data-heavy products. I'm partnering with Halcyon Labs, a climate-tech startup building tools for grid operators, on a Senior Product Designer hire. Fully remote, strong design culture, and a very mission-driven team.

Would you be open to a quick chat to hear more?

Best,
Tessa Morgan
Brightpath Talent`],
  [1, 10.5, "tessa", "me", `Hi Alex, just bubbling this up in case it got buried. The team is moving quickly and they're hoping to start conversations before the holidays. Even a 15-minute call would be great — no commitment at all.`, { u: 1 }],
]);
th("personal", "Photos from the lake", {}, [
  [13, 20, "marco", "me", `Finally got around to sorting the photos from the cabin weekend. Here are my two favourites — the sunrise one came out unreal. I'll share the full album once I've deleted the 200 blurry ones.`,
    { att: [["lake-sunrise.png", "image/png", 2841553], ["cabin-porch.png", "image/png", 2310987]] }],
  [13, 21.4, "me", "marco", `These are amazing! The sunrise one is going straight onto my desktop. Can't believe we got up at 5am for that — totally worth it.`],
]);
th("personal", "Long time! Coffee soon?", {}, [
  [6, 13, "jules", "me", `Alex! It's been way too long. I just moved back to the neighbourhood — I'm two streets from that bakery we used to go to. Coffee next week? I'm free most mornings.`],
  [6, 18, "me", "jules", `Jules!! Welcome back! Yes please. How about Wednesday at 9 at the bakery, for old times' sake?`],
]);
th("personal", "Book club — December pick", {}, [
  [7, 19, "aisha", "me", `Hi book club!

Thanks for voting. Our next pick is "The Lighthouse Keeper's Almanac" — it won by a single vote. We'll meet on the 18th at my place, and I'll make mulled cider.

Aisha`],
  [7, 20, "me", "aisha", `Great pick! I've already started it. I'll bring cookies.`],
]);
th("personal", "Ideas for Dad's birthday?", {}, [
  [11, 21, "marco", "me", `Dad's birthday is in three weeks. Any ideas? Last year's sweater was a hit, but I don't want to repeat. Maybe something for the garden?`],
  [10, 8.5, "me", "marco", `What about a nice pair of pruning shears and a kneeling pad? He's been complaining about his knees. Or we could book him a pottery class — he keeps talking about the one Mom took.`],
  [10, 12, "marco", "me", `Pottery class is perfect! I'll find one near them. Let's split it.`],
]);
th("personal", "Your package is with me", {}, [
  [0, 6.5, "ines", "me", `Hi Alex, the courier left a package for you at my door this morning (it looks like books!). I'm home all evening, so just knock whenever. — Inés, 4A`, { u: 1 }],
]);
th("personal", "Save the date: Sofia & Rafael", {}, [
  [19, 12, "sofia", "me", `Hi Alex!

We're getting married! Save the date: ${mon(7)} 13, at Willowmere Gardens. Formal invitations will follow in the spring, but we wanted you to hear it from us first. There's a calendar invite attached so you don't forget.

Love,
Sofia & Rafael`, { att: [["save-the-date.ics", "text/calendar", 1204]] }],
]);
th("personal", "Camera recommendation?", { f: "archive" }, [
  [33, 20, "theo", "me", `Okay, I'm finally upgrading from my phone. If you had $800 for a camera for hiking and travel, what would you get? I want something light.`],
  [33, 22, "me", "theo", `Honestly, a compact mirrorless with a small zoom lens. Something weather-sealed would be ideal for hiking. Happy to go to the camera shop with you this weekend and try a few in person.`],
]);
th("personal", "Tempo run Wednesday?", {}, [
  [4, 7, "kai", "me", `Morning! Want to join me for a tempo run on Wednesday? 6:30am at the river path, about 8 km. Coach says we both need more speed work before the half.`],
  [4, 7.6, "me", "kai", `Ugh, you're right. I'm in. Coffee after is mandatory.`],
]);
th("personal", "Your old bike — still for sale?", {}, [
  [15, 14, "sven", "me", `Hi Alex, saw your post on the neighbourhood board. Is the blue commuter bike still for sale? I could come take a look this weekend.`],
  [15, 17, "me", "sven", `Hi Sven, yes, it's still available! Saturday morning works — I'm at 22 Maple Court. It just had a tune-up, so it's ready to ride.`],
]);

// ----- Studio -------------------------------------------------------------
th("studio", "Brand identity proposal — Brightloom", {}, [
  [9, 10, "iris", "me", `Hi Alex,

Thanks for the great call last week. We'd love to move forward with a brand identity for Brightloom ahead of our seed launch in ${mon(3)}. Could you send over a proposal with scope, timeline and budget?

Best,
Iris Calloway
Co-founder, Brightloom`],
  [8, 16, "me", "iris", `Hi Iris,

It was a pleasure talking with you. Proposal attached. In short:

• Discovery workshop and brand strategy
• Logo, wordmark and colour system
• Type, illustration direction and a 20-page brand guide
• Six weeks, starting the first week of ${mon(2)}

Total investment is $14,500, split into three milestone payments.

Happy to walk through it on a call.

Alex`, { att: [["Fernhill-Brightloom-proposal.pdf", "application/pdf", 3912044]], html: 1 }],
  [6, 9.5, "iris", "me", `Hi Alex, the proposal is excellent and the team loved the strategy section. The one sticking point is budget — we have $11,000 set aside for brand this quarter. Is there a version of the scope that fits? We'd hate to lose the brand guide, but the illustration direction could maybe wait until later.`],
  [5, 14, "me", "iris", `Totally understand. Here's what I'd suggest: we keep strategy, logo, colour, type and the brand guide, and move illustration direction to a separate phase in spring. That brings phase one to $11,800. If you can commit to the second phase now, I'll hold the spring slot and take $800 off, so phase one lands at exactly $11,000.`],
  [1, 13, "iris", "me", `That works beautifully — let's do it! I'll get the contract signed this week. Could you send over the first invoice so we can get it into our next payment run? Really excited to get started.`, { u: 1, p: 1 }],
]);
th("studio", "Packaging illustrations — round 2", {}, [
  [7, 11, "ben", "me", `Hi Alex,

Round 2 looks gorgeous. The team is especially into the mountain illustration for the Highland blend. Small requests: can we try the Sunrise blend in a warmer orange, and make the roast-level icons a touch bigger? A mockup of the bag is attached so you can see it in context.

Ben`, { att: [["copperleaf-bag-mockup.png", "image/png", 1630245]] }],
  [6, 15, "me", "ben", `Thanks Ben! Glad the Highland one landed. I'll warm up the Sunrise palette and enlarge the roast icons by about 20%. Round 3 will be with you on Monday.`],
  [2, 10, "ben", "me", `These are perfect. Approved! Our printer needs final files by the 10th — will that work?`, { u: 1 }],
]);
th("studio", "Estimated tax payment reminder", {}, [
  [14, 9, "ruth", "me", `Hi Alex,

A reminder that your next estimated tax payment is due ${mon(2)} 15. Based on your income so far this year, I estimate $3,200. If you send over your invoices once the month closes, I can refine that number.

Also, don't forget to keep the receipt for the new monitor — it's deductible.

Ruth`, { p: 1 }],
  [13, 12, "me", "ruth", `Thanks Ruth! I'll send everything over in the first week of ${mon(2)}. And noted on the monitor receipt — it's safely filed.`],
]);
th("studio", "Website for my pottery studio?", {}, [
  [0, 7.5, "lena", "me", `Hi Alex,

A friend recommended you after seeing the site you made for Tidal Yoga. I run a small pottery studio and I'm finally ready for a proper website — class bookings, a small shop and a gallery. Do you take on projects like this? My budget is flexible for the right fit.

Warmly,
Lena Fischer
Claywork Studio`, { u: 1 }],
  [0, 2.5, "me", "lena", `Hi Lena,

Thank you for reaching out — and please thank your friend for the kind words! A pottery studio site sounds like a lovely project. I have availability starting in`, { draft: 1 }],
]);
th("studio", "Invoice FS-0139 — PO number needed", {}, [
  [12, 10, "copacct", "me", `Hello,

Thanks for invoice FS-0139. Our system requires a purchase order number on every invoice before we can process payment. Could you reissue it with PO-7714 added? Apologies for the extra step!

Copperleaf Accounts Team`],
  [12, 13, "me", "copacct", `No problem at all — the revised invoice with PO-7714 is attached.`, { att: [["FS-0139-revised.pdf", "application/pdf", 88412]] }],
]);
th("studio", "Feature request: studio spotlight", {}, [
  [17, 11, "owen", "me", `Hi Alex,

I'm the editor at Margins Magazine. We're running a series on independent design studios and would love to feature Fernhill. It would be a short Q&A plus 4–6 project images. Interested?

Owen Price`],
  [16, 9, "me", "owen", `Hi Owen, I'd be honoured! Send over the questions whenever you're ready and I'll pull together some project images.`],
]);
th("studio", "Thank you!", { f: "clients" }, [
  [38, 16, "mara", "me", `Alex, the new site has been live for a month and our class bookings are up 40%. Students keep telling us how easy it is to book on their phones. Thank you so much — you're welcome at the studio anytime, first class on us.`],
]);
th("studio", "Dev handoff for Brightloom site", {}, [
  [4, 10, "oskar", "me", `Hey Alex, Iris mentioned the Brightloom brand work might lead into a marketing site in spring. If so, count me in for the build. Could we agree on a shared component naming convention from the start this time? The last handoff took ages to untangle.`],
  [4, 13, "me", "oskar", `Absolutely — I'd love to work together again. Let's agree on naming before I start any page layouts. I'll draft a short doc and we can review it together.`],
]);
th("studio", "Referral: my sister needs a logo", {}, [
  [3, 17, "ben", "me", `Hey Alex, my sister is opening a bakery in the spring and needs a logo and some signage. I told her you're the best. Okay if I pass along your email?`, { u: 1 }],
]);

// ---------------------------------------------------------------------------
// HTML mail building blocks
// ---------------------------------------------------------------------------

const FONT = "-apple-system,'Segoe UI',Roboto,Helvetica,Arial,sans-serif";
const btn = (label, href, bg = "#1f2330") => `<table role="presentation" cellpadding="0" cellspacing="0" style="margin:20px 0 6px"><tr><td style="background:${bg};border-radius:8px"><a href="${href}" style="display:inline-block;padding:12px 22px;color:#ffffff;text-decoration:none;font-weight:600;font-size:15px">${label}</a></td></tr></table>`;
const kv = (rows) => `<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="margin:16px 0;border-collapse:collapse;font-size:14px">${rows.map(([k, v]) => `<tr><td style="padding:9px 0;border-bottom:1px solid #eceef2;color:#6b7080">${k}</td><td align="right" style="padding:9px 0;border-bottom:1px solid #eceef2;font-weight:600;color:#1f2330">${v}</td></tr>`).join("")}</table>`;
const h1 = (t) => `<h1 style="margin:0 0 12px;font-size:22px;line-height:1.3;color:#14161f">${t}</h1>`;
const pp = (t, extra = "") => `<p style="margin:0 0 14px;${extra}">${t}</p>`;
const pill = (t, bg, fg) => `<span style="display:inline-block;padding:3px 10px;border-radius:99px;background:${bg};color:${fg};font-size:12px;font-weight:700;letter-spacing:.3px;margin-bottom:10px">${t}</span>`;
function shell({ brand, color, pre, body, foot, head }) {
  const header = head || `<tr><td style="background:${color};padding:18px 28px;color:#ffffff;font-size:17px;font-weight:700;letter-spacing:.2px"><span style="display:inline-block;width:10px;height:10px;border-radius:5px;background:#ffffff;opacity:.85;margin-right:8px"></span>${brand}</td></tr>`;
  return `<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>${esc(brand)}</title></head><body style="margin:0;padding:0;background:#f2f3f6">
<div style="display:none;max-height:0;overflow:hidden;opacity:0">${esc(pre)}</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="background:#f2f3f6"><tr><td align="center" style="padding:24px 12px">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="max-width:600px;background:#ffffff;border-radius:12px;overflow:hidden;font-family:${FONT};color:#1f2330">
${header}
<tr><td style="padding:28px;font-size:15px;line-height:1.55">${body}</td></tr>
<tr><td style="padding:18px 28px;background:#f8f9fb;color:#8a8f9c;font-size:12px;line-height:1.6">${foot}</td></tr>
</table></td></tr></table></body></html>`;
}

function auto(acct, folder, d, h, from, subject, pre, html, o = {}) {
  S.push({
    acct, folder, date: at(d, h), from: { name: from[0], email: from[1] }, to: [ME(acct)], cc: [], subject,
    snip: pre + " " + collapse(htmlToText(html.split("<!--body-->")[1] || "")).split(collapse(pre)).join(" "), text: null, html, att: att(o.att),
    flags: { seen: true, flagged: !!o.p, answered: false, draft: false }, category: o.cat || "notification",
    thread: null, unsub: o.unsub || null, ics: o.ics || null, autoUnread: o.u, day: d,
  });
}
const body = (s) => "<!--body-->" + s;

// ----- Notifications: work -----------------------------------------------
const CI = { name: "Forgeline CI", email: "builds@forgeline.example" };
const commits = [
  ["Add timeout state to payment step", "Jordan Okafor", "feat/checkout-v3"], ["Collapse sticky total when keyboard opens", "Jordan Okafor", "feat/checkout-v3"],
  ["Darken disabled button text in dark mode", "Hana Sato", "fix/dark-mode-contrast"], ["Add skip option to workspace naming step", "Elif Kaya", "feat/onboarding-skip-naming"],
  ["Bump token package to 2.4.0", "Ravi Menon", "main"], ["Refactor checkout form validation", "Jordan Okafor", "feat/checkout-v3"],
  ["Update snapshot tests for new settings icons", "Hana Sato", "main"], ["Add split-view prototype for timeline", "Ravi Menon", "feat/timeline-compare"],
  ["Fix focus ring on segmented control", "Elif Kaya", "main"], ["Remove legacy alerts tab", "Ravi Menon", "main"],
  ["Add empty state for saved reports", "Hana Sato", "feat/empty-states"], ["Migrate spacing to space-* tokens", "Ravi Menon", "chore/token-sync"],
  ["Lazy-load chart library on analytics page", "Elif Kaya", "main"],
];
[[0, 1.6], [0, 5.2], [1, 10.1], [1, 16.4], [2, 11.3], [4, 15.2], [6, 10.8], [9, 14.6], [13, 11.9], [19, 16.1], [24, 10.4], [28, 15.7], [34, 11.2]].forEach(([d, h], i) => {
  const [msg, who, br] = commits[i], n = 1540 - i * 9, fail = i % 3 === 1, repo = i % 4 === 3 ? "design-tokens" : "kestrel-web";
  const sha = hash(msg).toString(16).padStart(8, "0").slice(0, 7), mins = 4 + ((i * 7) % 9);
  const status = fail ? pill("FAILED", "#FDE8E8", "#B42318") : pill("PASSED", "#E3F8EF", "#067647");
  const steps = fail
    ? kv([["install", "✓ 38s"], ["lint", "✓ 21s"], ["test:unit", "✓ 1m 12s"], ["test:e2e", `<span style="color:#B42318">✗ 3 failed — checkout.spec.ts</span>`]])
    : kv([["install", "✓ 36s"], ["lint", "✓ 19s"], ["test:unit", "✓ 1m 09s"], ["test:e2e", "✓ 2m 41s"], ["deploy preview", "✓ 48s"]]);
  const html = shell({ brand: "Forgeline CI", color: fail ? "#B42318" : "#067647", pre: `${repo} #${n} ${fail ? "failed" : "passed"} on ${br}`, body: body(
    `${status}${h1(`Build #${n} ${fail ? "failed" : "passed"}`)}${pp(`<strong>${repo}</strong> · <code style="background:#f2f3f6;padding:2px 6px;border-radius:4px">${br}</code> · ${mins}m ${(i * 13) % 60}s`)}` +
    `<div style="border-left:3px solid #d6d9e0;padding:4px 0 4px 12px;margin:0 0 8px;color:#3b4050">${esc(msg)}<br><span style="color:#8a8f9c;font-size:13px">${who} · ${sha}</span></div>${steps}${btn("View build", `https://ci.forgeline.example/kestrel/${repo}/builds/${n}`, fail ? "#B42318" : "#1f2330")}`),
    foot: `You're receiving this because you watch <strong>kestrel/${repo}</strong>. <a href="https://ci.forgeline.example/settings/notifications" style="color:#8a8f9c">Notification settings</a>` });
  auto("work", i >= 6 ? "archive" : "inbox", d, h, [CI.name, CI.email], `[${repo}] Build #${n} ${fail ? "failed" : "passed"} on ${br}`, `${fail ? "Failed" : "Passed"}: ${msg} (${who})`, html);
});

function invite(acct, folder, d, h, org, title, offDays, hour, durMin, where, guests, o = {}) {
  const base = new Date(at(d, h)); base.setDate(base.getDate() + offDays); base.setHours(Math.floor(hour), Math.round((hour % 1) * 60), 0, 0);
  const start = base.getTime(), end = start + durMin * MIN;
  const when = `${fmtDay(start)} · ${fmtTime(start)} – ${fmtTime(end)}`;
  const html = shell({ brand: o.brand || "Calendar", color: o.color || "#3B4BDB", pre: `${when} · ${where}`, body: body(
    `${pp(`${esc(org[0])} has invited you to an event.`, "color:#6b7080")}${h1(esc(title))}${kv([["When", when], ["Where", esc(where)], ["Organizer", esc(org[0])], ["Guests", esc(guests)]])}` +
    `<table role="presentation" cellpadding="0" cellspacing="0" style="margin-top:18px"><tr>${["Yes", "Maybe", "No"].map((x, j) => `<td style="padding-right:8px"><a href="#" style="display:inline-block;padding:10px 20px;border-radius:8px;border:1px solid ${j ? "#d6d9e0" : "#3B4BDB"};background:${j ? "#ffffff" : "#3B4BDB"};color:${j ? "#1f2330" : "#ffffff"};text-decoration:none;font-weight:600;font-size:14px">${x}</a></td>`).join("")}</tr></table>`),
    foot: `Invitation from ${esc(org[0])} &lt;${esc(org[1])}&gt;. Reply to let the organizer know if you can make it. The attached invite.ics works with any calendar app.` });
  auto(acct, folder, d, h, o.from || [`${org[0]} (via Calendar)`, org[1]], o.subj || `Invitation: ${title} @ ${new Date(start).toLocaleString("en-US", { weekday: "short", month: "short", day: "numeric" })}, ${fmtTime(start)}`,
    `${when} · ${where}`, html, { att: [[o.file || "invite.ics", "text/calendar", 1830 + title.length * 3]], ics: { title, start, end, where, org }, p: o.p });
}
invite("work", "inbox", 1, 17.2, P.maya, "Design critique: checkout v3.1", 2, 14, 60, "Studio 3, Kestrel HQ", "Maya Chen, Jordan Okafor, Priya Nair, Hana Sato");
invite("work", "inbox", 3, 9, P.grace, "Northwind × Kestrel — dashboard review", 6, 10, 45, "meet.kestrelworks.example/nw-review", "Grace Whitfield, Maya Chen, Alex Rivera");
invite("work", "inbox", 11, 14.6, P.rosa, "Design systems chat — Rosa / Alex", 2, 15, 30, "Video call (link in description)", "Rosa Alvarez, Alex Rivera");
invite("work", "archive", 15, 10, P.priya, "Sprint 48 planning", 3, 10, 90, "Big Table room", "Product & design team");

const FW = ["Framewise", "notifications@framewise.example"];
[[0, 2.9, "Jordan Okafor", "Checkout v3.1", "Can the timeout state reuse the inline alert component? Saves us introducing a new pattern."],
 [1, 12.2, "Maya Chen", "Checkout v3.1", "Love the reassurance copy on the timeout screen. Ship it."],
 [2, 9.8, "Priya Nair", "Onboarding — skip naming", "Should the skip link be more prominent? Slightly worried people won't notice it."],
 [5, 16.6, "Hana Sato", "Settings icons", "Tried both grids on this frame — the 20px versions feel crisper at small sizes?"],
 [8, 11.4, "Grace Whitfield", "Northwind dashboard B", "Our ops lead asked if the anomaly markers could show the delta on hover."],
 [17, 15.3, "Sam Delgado", "Onboarding — skip naming", "Pinned three clips from session 4 next to this frame for context."],
 [3, 11.1, "Maya Chen", "Northwind dashboard B", "The split view is the right call. Could the legend sit above the chart on mobile?"]].forEach(([d, h, who, file, c], i) => {
  const html = shell({ brand: "Framewise", color: "#2B2D42", pre: c, body: body(
    `${pp(`<strong>${who}</strong> commented on <strong>${file}</strong>`)}<div style="background:#f6f6fb;border-radius:10px;padding:14px 16px;margin:0 0 6px;font-size:15px">“${esc(c)}”</div>${btn("Reply in Framewise", `https://app.framewise.example/file/${hash(file).toString(36)}?comment=${i + 1}`, "#6D5CFF")}`),
    foot: `Framewise · You're receiving this because you're a member of the Kestrel Works team. <a href="https://app.framewise.example/settings" style="color:#8a8f9c">Manage email preferences</a>` });
  auto("work", i === 4 || i === 5 ? "archive" : "inbox", d, h, FW, `${who} commented on “${file}”`, c, html);
});

const TL = ["Tasklane", "digest@tasklane.example"];
[[0, 6.9, [["Finish declined-card error states", "Today"], ["Prototype: skip workspace naming", "Mon"], ["Review token JSON PR", "Tue"], ["Prep all-hands demo", "Thu"]]],
 [7, 7.1, [["Northwind split-view sketches", "Wed"], ["Accessibility findings triage", "Thu"], ["Motion lunch & learn deck", "Fri"]]],
 [14, 7.2, [["Checkout v3 flows", "Tue"], ["Onboarding study debrief", "Wed"], ["Hana onboarding plan", "Thu"], ["Icon grid audit", "Fri"], ["Phase 2 SOW review", "Fri"]]]].forEach(([d, h, tasks], i) => {
  const html = shell({ brand: "Tasklane", color: "#0E7490", pre: `${tasks.length} tasks due this week`, body: body(
    `${h1(`Your week: ${tasks.length} tasks due`)}${pp("Here's what's on your plate. Nice work clearing last week's list!", "color:#6b7080")}${kv(tasks)}${btn("Open my tasks", "https://kestrel.tasklane.example/my-tasks", "#0E7490")}`),
    foot: `Weekly digest for Alex Rivera · Kestrel Works workspace. <a href="https://kestrel.tasklane.example/settings/email" style="color:#8a8f9c">Change digest frequency</a>` });
  auto("work", i === 2 ? "archive" : "inbox", d, h, TL, `Your week in Tasklane: ${tasks.length} tasks due`, tasks.map((t) => t[0]).join(" · "), html);
});
{
  const html = shell({ brand: "Kestrel Works Sign-in", color: "#1f2330", pre: "A new device signed in to your Kestrel Works account.", body: body(
    `${h1("New sign-in to your account")}${pp("We noticed a new sign-in to your Kestrel Works account. If this was you, there's nothing else to do.")}${kv([["Device", "Desktop browser on Linux"], ["Location", "Portland, OR (approximate)"], ["Time", fmtDate(at(10, 8.3))]])}${pp("If you don't recognise this activity, secure your account right away.")}${btn("Review activity", "https://sso.kestrelworks.example/security", "#B42318")}`),
    foot: "Kestrel Works IT · This is an automated security notice. Please don't reply." });
  auto("work", "inbox", 10, 8.3, ["Kestrel Works IT", "security-noreply@kestrelworks.example"], "New sign-in to your Kestrel Works account", "A new device signed in to your Kestrel Works account.", html);
}
{
  const html = shell({ brand: "Tasklane", color: "#0E7490", pre: "Use the link below to choose a new password. It expires in 30 minutes.", body: body(
    `${h1("Reset your password")}${pp("Someone (hopefully you) asked to reset the password for your Tasklane account. Use the button below to choose a new one. The link expires in 30 minutes.")}${btn("Choose a new password", "https://kestrel.tasklane.example/reset?token=demo", "#0E7490")}${pp("Didn't ask for this? You can safely ignore this email — your password won't change.", "color:#6b7080;font-size:13px")}`),
    foot: "Tasklane · Sent to alex.rivera@kestrelworks.example" });
  auto("work", "archive", 22, 9.1, ["Tasklane", "no-reply@tasklane.example"], "Reset your Tasklane password", "Use the link below to choose a new password. It expires in 30 minutes.", html);
}
{
  const html = shell({ brand: "Kestrel People Team", color: "#6D5CFF", pre: "Open enrollment closes this Friday at 5pm.", body: body(
    `${h1("Benefits enrollment closes Friday")}${pp("Open enrollment for next year's benefits closes this <strong>Friday at 5pm</strong>. If you don't make any changes, your current plans roll over automatically — except the flexible spending account, which needs a fresh election every year.")}${kv([["Medical & dental", "Rolls over"], ["Flexible spending", "Action needed"], ["Learning stipend", "New: $1,500 / year"]])}${btn("Review my benefits", "https://people.kestrelworks.example/benefits", "#6D5CFF")}`),
    foot: "Kestrel Works People Team · Questions? Reply to this email or find us in #ask-people." });
  auto("work", "inbox", 6, 9, ["Kestrel People Team", "people@kestrelworks.example"], "Reminder: benefits enrollment closes Friday", "Open enrollment closes this Friday at 5pm.", html);
}

// ----- Notifications: personal --------------------------------------------
const OCU = ["Orbital Credit Union", "alerts@orbitalcu.example"];
const ocuFoot = "Orbital Credit Union · Member-owned since 1962 · 400 Meridian Ave. We'll never ask for your password or PIN by email.";
[[2, 6.5, 1], [32, 6.5, 0]].forEach(([d, h, pin], i) => {
  const t = at(d, h), m = mon(-1, t), bal = [2841.17, 3302.55][i];
  const html = shell({ brand: "Orbital Credit Union", color: "#1D3A8A", pre: `Your ${m} statement for Everyday Checking ••4821 is ready to view.`, body: body(
    `${h1(`Your ${m} statement is ready`)}${pp("Hi Alex, your latest statement is now available in Online Banking.")}${kv([["Account", "Everyday Checking ••4821"], ["Statement period", `${m} 1 – ${m} ${new Date(new Date(t).getFullYear(), new Date(t).getMonth(), 0).getDate()}`], ["Closing balance", money(bal)]])}${btn("View statement", "https://online.orbitalcu.example/statements", "#1D3A8A")}`),
    foot: ocuFoot });
  auto("personal", i ? "archive" : "inbox", d, h, ["Orbital Credit Union", "statements@orbitalcu.example"], `Your ${m} statement is ready`, `Your ${m} statement for Everyday Checking ••4821 is ready to view.`, html, { p: pin });
});
{
  const html = shell({ brand: "Orbital Credit Union", color: "#1D3A8A", pre: "A purchase of $86.40 at Hearth & Pantry was made with your card ending in 4821.", body: body(
    `${h1("Purchase alert")}${kv([["Merchant", "Hearth &amp; Pantry"], ["Amount", "$86.40"], ["Card", "Debit ••4821"], ["When", fmtDate(at(3, 19.7))]])}${pp("Don't recognise this? Lock your card instantly in the app or call us any time.")}${btn("Review transaction", "https://online.orbitalcu.example/activity", "#1D3A8A")}`), foot: ocuFoot });
  auto("personal", "inbox", 3, 19.7, OCU, "Purchase alert: $86.40 at Hearth & Pantry", "A purchase of $86.40 at Hearth & Pantry was made with your card ending in 4821.", html);
}
{
  const html = shell({ brand: "Orbital Credit Union", color: "#1D3A8A", pre: "A new device signed in to Online Banking. If this was you, no action is needed.", body: body(
    `${h1("New device signed in")}${pp("A new device just signed in to your Online Banking account.")}${kv([["Device", "Mobile app on a new phone"], ["Location", "Near Portland, OR"], ["Time", fmtDate(at(18, 22.1))]])}${pp("If this wasn't you, reset your password and contact us right away.")}${btn("Secure my account", "https://online.orbitalcu.example/security", "#B42318")}`), foot: ocuFoot });
  auto("personal", "archive", 18, 22.1, OCU, "Security alert: new device signed in", "A new device signed in to Online Banking. If this was you, no action is needed.", html);
}
const PX = ["Parcelly", "updates@parcelly.example"];
function parcel(d, h, stage, store, item, track, eta) {
  const steps = ["Shipped", "Out for delivery", "Delivered"], si = steps.indexOf(stage);
  const bar = `<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="margin:18px 0"><tr>${steps.map((s, j) => `<td width="33%" style="padding:0 3px"><div style="height:6px;border-radius:3px;background:${j <= si ? "#F97316" : "#e6e8ee"}"></div><div style="font-size:12px;margin-top:6px;color:${j <= si ? "#1f2330" : "#9aa0ad"};font-weight:${j === si ? 700 : 400}">${s}</div></td>`).join("")}</tr></table>`;
  const head = { Shipped: `Your ${store} order is on its way`, "Out for delivery": "Your package is out for delivery", Delivered: "Your package was delivered" }[stage];
  const pre = { Shipped: `${item} has shipped. Estimated delivery ${eta}.`, "Out for delivery": `${item} will arrive today by 8pm.`, Delivered: `${item} was delivered${store === "Juniper Books" ? " and left with a neighbour (4A)" : " to your front door"}.` }[stage];
  const html = shell({ brand: "Parcelly", color: "#F97316", pre, body: body(`${h1(head)}${pp(esc(pre))}${bar}${kv([["From", esc(store)], ["Tracking number", track], ["Service", "Parcelly Standard"]])}${btn("Track package", `https://track.parcelly.example/${track}`, "#F97316")}`),
    foot: "Parcelly · Deliveries that keep you in the loop. Manage delivery preferences in the Parcelly app." });
  auto("personal", "inbox", d, h, PX, `${stage === "Delivered" ? "Delivered" : stage === "Shipped" ? "Shipped" : "Out for delivery"}: ${item}`, pre, html);
}
parcel(6, 14, "Shipped", "Trailhead Outfitters", "Waterproof hiking boots", "PX7Q2K4815TR", "Thursday");
parcel(4, 8.2, "Out for delivery", "Trailhead Outfitters", "Waterproof hiking boots", "PX7Q2K4815TR");
parcel(4, 15.3, "Delivered", "Trailhead Outfitters", "Waterproof hiking boots", "PX7Q2K4815TR");
parcel(2, 13, "Shipped", "Juniper Books", "2 books from Juniper Books", "PX3M8D2077JB", "Monday");
parcel(0, 8.1, "Out for delivery", "Juniper Books", "2 books from Juniper Books", "PX3M8D2077JB");
parcel(0, 7.0, "Delivered", "Juniper Books", "2 books from Juniper Books", "PX3M8D2077JB");
function receipt(acct, folder, d, h, from, color, subject, pre, intro, items, extra, o = {}) {
  const sub = items.reduce((s, [, , p]) => s + p, 0), tax = Math.round(sub * (extra.tax || 0) * 100) / 100, ship = extra.ship || 0, total = sub + tax + ship;
  const rows = items.map(([n, q, pr]) => `<tr><td style="padding:10px 0;border-bottom:1px solid #eceef2">${esc(n)}<div style="color:#8a8f9c;font-size:12px">Qty ${q}</div></td><td align="right" style="padding:10px 0;border-bottom:1px solid #eceef2;font-weight:600">${money(pr)}</td></tr>`).join("");
  const html = shell({ brand: from[0], color, pre, body: body(`${h1(esc(subject.replace(/^Your /, "Your ")))}${pp(intro)}<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="border-collapse:collapse;font-size:14px;margin:8px 0">${rows}</table>` +
    kv([["Subtotal", money(sub)], ...(ship ? [["Shipping", money(ship)]] : []), ...(tax ? [["Tax", money(tax)]] : []), ["Total", `<span style="font-size:16px">${money(total)}</span>`]]) + (extra.cta ? btn(extra.cta, extra.href, color) : "")),
    foot: `${esc(from[0])} · ${extra.foot || "Thanks for shopping with us."} Paid with card ending in 4821.` });
  auto(acct, folder, d, h, from, subject, pre, html, o);
}
receipt("personal", "receipts", 7, 21, ["Trailhead Outfitters", "orders@trailheadoutfitters.example"], "#3F6212", "Your Trailhead Outfitters order #TO-20931", "Thanks for your order! Waterproof hiking boots, wool socks (3-pack).",
  "Thanks for your order, Alex! We'll email you again when it ships.", [["Ridgeline waterproof hiking boots — size 9", 1, 149], ["Merino hiking socks (3-pack)", 1, 24]], { tax: 0, ship: 0, cta: "View order", href: "https://trailheadoutfitters.example/orders/TO-20931", foot: "Gear for the long way round." });
{
  const html = shell({ brand: "Juniper Books", color: "#7C3AED", pre: "Use the link below to choose a new password for your Juniper Books account.", body: body(
    `${h1("Password reset requested")}${pp("We received a request to reset the password for your Juniper Books account. The link is valid for 1 hour.")}${btn("Reset password", "https://juniperbooks.example/account/reset?token=demo", "#7C3AED")}${pp("If you didn't request this, you can ignore this email.", "color:#6b7080;font-size:13px")}`),
    foot: "Juniper Books · Independent since 1994." });
  auto("personal", "inbox", 3, 21.8, ["Juniper Books", "no-reply@juniperbooks.example"], "Reset your Juniper Books password", "Use the link below to choose a new password for your Juniper Books account.", html);
}
receipt("personal", "inbox", 3, 22.4, ["Juniper Books", "orders@juniperbooks.example"], "#7C3AED", "Your Juniper Books order #JB-48213", "Order confirmed: The Lighthouse Keeper's Almanac and 1 more item.",
  "Your books are being packed with care. Estimated delivery: early next week.", [["The Lighthouse Keeper's Almanac (paperback)", 1, 17.99], ["A Field Guide to Small Mountains", 1, 24.5]], { tax: 0.08, ship: 3.99, cta: "Track your order", href: "https://juniperbooks.example/orders/JB-48213", foot: "Independent since 1994." });
[[1, 18.2, "inbox"], [8, 18, "inbox"], [15, 17.6, "receipts"], [22, 18.1, "receipts"], [29, 18.4, "receipts"], [36, 17.9, "receipts"]].forEach(([d, h, f], i) => {
  const pool = [["Sourdough loaf", 6.5], ["Free-range eggs (dozen)", 5.75], ["Oat milk, 1L", 3.49], ["Baby spinach", 3.99], ["Lemons (bag of 6)", 4.25], ["Chicken thighs, 1kg", 11.8], ["Parmesan wedge", 8.9], ["Coffee beans, house roast", 13.5], ["Gnocchi", 3.75], ["Cavolo nero", 2.99], ["Greek yogurt", 4.6], ["Satsumas, 1kg", 4.4], ["Dark chocolate", 3.25], ["Butternut squash", 2.8]];
  const r = rng(77 + i), items = [];
  for (let k = 0; k < 5 + (i % 3); k++) { const [n, p] = pool[(i * 5 + k * 3) % pool.length]; if (!items.find((x) => x[0] === n)) { const q = 1 + Math.floor(r() * 2); items.push([n, q, Math.round(p * q * 100) / 100]); } }
  const day = new Date(at(d, h)).toLocaleString("en-US", { weekday: "long" });
  receipt("personal", f, d, h, ["Hearth & Pantry", "receipts@hearthandpantry.example"], "#166534", `Your Hearth & Pantry receipt — ${day} delivery`, `${items.length} items delivered. ${items.slice(0, 3).map((x) => x[0]).join(", ")} and more.`,
    "Your groceries were delivered. Here's your receipt.", items, { ship: 4.99, cta: "Rate your delivery", href: "https://hearthandpantry.example/orders", foot: "Fresh, local, delivered." });
});
[[5, 4.2], [35, 4.1]].forEach(([d, h], i) => {
  const m = mon(0, at(d, h));
  const html = shell({ brand: "Cobalt Mobile", color: "#1E40AF", pre: `Your ${m} bill is $45.00. Autopay will take care of it on the 28th.`, body: body(
    `${h1(`Your ${m} bill is ready`)}${kv([["Plan", "Unlimited Essentials"], ["Data used", i ? "14.8 GB" : "11.2 GB"], ["Amount due", "$45.00"], ["Autopay date", `${m} 28`]])}${pp("No action needed — autopay is on.", "color:#6b7080")}${btn("View bill", "https://my.cobaltmobile.example/billing", "#1E40AF")}`),
    foot: "Cobalt Mobile · Account ••7730" });
  auto("personal", i ? "receipts" : "inbox", d, h, ["Cobalt Mobile", "billing@cobaltmobile.example"], `Your Cobalt Mobile bill for ${m} is $45.00`, `Your ${m} bill is $45.00. Autopay will take care of it on the 28th.`, html);
});
{
  const t = at(11, 19), dep = new Date(t); dep.setDate(dep.getDate() + 26); dep.setHours(7, 35, 0, 0);
  const ret = new Date(dep); ret.setDate(ret.getDate() + 6); ret.setHours(16, 10, 0, 0);
  const leg = (from, to, when, fl) => `<tr><td style="padding:12px 0;border-bottom:1px solid #eceef2"><div style="font-size:20px;font-weight:800;letter-spacing:.5px">${from} → ${to}</div><div style="color:#6b7080;font-size:13px">${fmtDay(when)} · ${fmtTime(when)} · Flight ${fl}</div></td></tr>`;
  const html = shell({ brand: "Skylark Air", color: "#0369A1", pre: `Confirmation K7Q2ZP · PDX → LIS · ${fmtDay(dep.getTime())}`, body: body(
    `${pill("CONFIRMED", "#E0F2FE", "#0369A1")}${h1("Your trip to Lisbon is booked")}${pp("Booking reference <strong style=\"letter-spacing:1px\">K7Q2ZP</strong> · 1 passenger · Alex Rivera")}<table role="presentation" width="100%" cellpadding="0" cellspacing="0">${leg("PDX", "LIS", dep.getTime(), "SK 412")}${leg("LIS", "PDX", ret.getTime(), "SK 413")}</table>` +
    `${kv([["Fare", "Economy Plus"], ["Seats", "14A · 14A"], ["Checked bags", "1 × 23 kg"]])}${btn("Manage booking", "https://skylarkair.example/manage/K7Q2ZP", "#0369A1")}`),
    foot: "Skylark Air · Check-in opens 24 hours before departure. Your itinerary is attached as a calendar file." });
  auto("personal", "travel", 11, 19, ["Skylark Air", "itinerary@skylarkair.example"], "Your trip to Lisbon is confirmed — K7Q2ZP", `Confirmation K7Q2ZP · PDX → LIS · ${fmtDay(dep.getTime())}`, html,
    { p: 1, att: [["Skylark-K7Q2ZP-itinerary.pdf", "application/pdf", 142877], ["K7Q2ZP.ics", "text/calendar", 2210]], ics: { title: "Flight SK 412 PDX → LIS", start: dep.getTime(), end: dep.getTime() + 10.5 * HOUR, where: "Portland International (PDX)", org: ["Skylark Air", "itinerary@skylarkair.example"] } });
}
invite("personal", "inbox", 5, 12, ["Brightsmile Dental", "appointments@brightsmiledental.example"], "Dental cleaning with Dr. Osei", 9, 8.5, 45, "Brightsmile Dental, 1180 Alder St", "Alex Rivera",
  { brand: "Brightsmile Dental", color: "#0D9488", from: ["Brightsmile Dental", "appointments@brightsmiledental.example"], subj: "Appointment reminder: dental cleaning", file: "appointment.ics" });

// ----- Notifications: studio -----------------------------------------------
const LG = ["Ledgerly", "no-reply@ledgerly.example"];
[[1, 11.4, "paid", "FS-0141", "Copperleaf Coffee", 2400, "inbox"], [10, 9.9, "paid", "FS-0139", "Copperleaf Coffee", 3150, "invoices"], [30, 10.3, "paid", "FS-0136", "Tidal Yoga", 1800, "invoices"],
 [42, 12, "paid", "FS-0133", "Tidal Yoga", 2650, "invoices"], [0, 3.8, "sent", "FS-0143", "Brightloom", 5500, "inbox"], [13, 16, "sent", "FS-0141", "Copperleaf Coffee", 2400, "invoices"]].forEach(([d, h, kind, no, client, amt, f]) => {
  const paid = kind === "paid";
  const pre = paid ? `${client} paid invoice ${no} (${money(amt)}). Funds arrive in 1–2 business days.` : `Invoice ${no} for ${money(amt)} was emailed to ${client}. Due in 14 days.`;
  const html = shell({ brand: "Ledgerly", color: paid ? "#047857" : "#334155", pre, body: body(
    `${paid ? pill("PAID", "#D1FAE5", "#047857") : pill("SENT", "#E2E8F0", "#334155")}${h1(paid ? `You got paid: ${money(amt)}` : `Invoice ${no} sent`)}${pp(esc(pre))}${kv([["Invoice", no], ["Client", esc(client)], ["Amount", money(amt)], [paid ? "Paid on" : "Due", paid ? fmtDay(at(d, h)) : fmtDay(at(d, h) + 14 * DAY)]])}${btn("View invoice", `https://app.ledgerly.example/invoices/${no}`, paid ? "#047857" : "#334155")}`),
    foot: "Ledgerly · Invoicing for independents. Fernhill Studio workspace." });
  auto("studio", f, d, h, LG, paid ? `Payment received: ${no} from ${client} — ${money(amt)}` : `Invoice ${no} sent to ${client}`, pre, html);
});
{
  const html = shell({ brand: "Hostwell", color: "#4338CA", pre: "Your domain and Starter hosting renewed for another year.", body: body(
    `${h1("Renewal receipt")}${pp("Thanks for staying with Hostwell. Your services renewed automatically.")}${kv([["fernhillstudio.example — domain", "$18.00"], ["Starter hosting (12 months)", "$96.00"], ["Total", "$114.00"]])}${btn("Download invoice", "https://hostwell.example/billing", "#4338CA")}`),
    foot: "Hostwell · Simple hosting for small studios." });
  auto("studio", "invoices", 20, 2.3, ["Hostwell", "billing@hostwell.example"], "Receipt: annual renewal for fernhillstudio.example", "Your domain and Starter hosting renewed for another year.", html);
}
{
  const html = shell({ brand: "Fernhill Studio website", color: "#B45309", pre: "Dev Malhotra sent a message through your contact form: podcast cover art.", body: body(
    `${h1("New contact form submission")}${kv([["Name", "Dev Malhotra"], ["Email", "dev@longwavepodcast.example"], ["Project", "Podcast cover art + episode templates"], ["Budget", "$1,500 – $3,000"]])}<div style="background:#FFF7ED;border-radius:10px;padding:14px 16px">“Hi! I host a small podcast about city planning and we're relaunching in the new year. Would love a fresh cover and a set of episode templates.”</div>`),
    foot: "Sent from the contact form on fernhillstudio.example" });
  auto("studio", "inbox", 8, 22.5, ["Fernhill Studio website", "forms@fernhillstudio.example"], "New inquiry: podcast cover art", "Dev Malhotra sent a message through your contact form: podcast cover art.", html);
}
invite("studio", "inbox", 2, 15.5, P.iris, "Brightloom brand kickoff workshop", 12, 10, 180, "Brightloom office, 3rd floor", "Iris Calloway, Mateo Ruiz, Alex Rivera");

// ----- Newsletters ---------------------------------------------------------
const NL = [
  { acct: "work", name: "The Design Dispatch", email: "hello@designdispatch.example", site: "https://designdispatch.example", color: "#1E1B4B", accent: "#6D5CFF", banner: "design-dispatch.svg", hour: 7, days: [1, 8, 15, 22, 29, 36, 43], cta: "Read the full issue",
    issues: [["Issue #214 — The quiet return of skeuomorphism", "Texture, depth and tactile cues are creeping back into interfaces. We look at why, and where it actually helps usability."],
      ["Issue #213 — Designing for the empty state", "Empty states are the first impression most people get of a feature. Here are twelve that get it right."],
      ["Issue #212 — Motion that explains", "Good animation answers a question: where did that come from, and where did it go? A field guide to purposeful motion."],
      ["Issue #211 — Your design system is a product", "Treat it like one: roadmaps, release notes and real users. Lessons from three teams who made the shift."],
      ["Issue #210 — Dark mode, done properly", "It isn't just inverted colours. Elevation, saturation and contrast all behave differently on dark surfaces."],
      ["Issue #209 — The case for fewer settings", "Every toggle is a decision you've pushed onto your users. When to cut, when to keep, and how to tell the difference."],
      ["Issue #208 — Data tables people actually enjoy", "Sticky headers, sensible density and filters that don't fight you. A deep dive on the humble table."]],
    stories: [["Grids are a conversation, not a cage", "Why the best layouts know when to break their own rules."], ["Tiny details: the loading button", "Six ways to show progress without making people anxious."],
      ["Interview: building a type scale from scratch", "A studio lead walks through a week of typographic decisions."], ["Accessibility quick win", "Focus states are free to design and priceless to keyboard users. Here's a checklist."],
      ["Tool of the week: contrast tuner", "Drag a slider and watch your palette pass or fail in real time."], ["From the archive: icon grids explained", "Why 24px became the default, and when 20px is the better pick."],
      ["Reader question", "“How do I present work to engineers without it turning into a debate?” Three readers answer."], ["Job board", "Twelve new design roles this week, from fintech to public health."]] },
  { acct: "personal", name: "Simmer", email: "recipes@simmer.example", site: "https://simmer.example", color: "#9A3412", accent: "#E8613C", banner: "simmer.svg", hour: 17, days: [1, 4, 8, 11, 15, 18, 22, 25, 29, 32], cta: "Get the recipe",
    issues: [["Sheet-pan gnocchi with crispy kale", "Twenty minutes, one pan, and almost no washing up. This week's most-requested weeknight dinner is finally here."],
      ["The only soup you need this winter", "A smoky white bean and tomato soup that tastes like it simmered all day (it didn't)."],
      ["Five pantry pastas for busy weeknights", "Anchovy and lemon, brown butter and sage, a very lazy carbonara — dinner from whatever's in the cupboard."],
      ["Make-ahead breakfast burritos", "Wrap a dozen on Sunday, freeze them, and thank yourself every morning this week."],
      ["A better way to roast vegetables", "High heat, a preheated tray and patience. Plus a tahini drizzle that goes on everything."],
      ["Weeknight curry in 30 minutes", "A coconut chickpea curry built on spices you already own. Rice optional, extra flatbread encouraged."],
      ["Our favourite apple cake", "Moist, lightly spiced and forgiving enough for first-time bakers. Perfect with a cup of tea."],
      ["How to stock a smarter freezer", "Portion, label, rotate. A simple system that makes cooking on tired evenings so much easier."],
      ["Crispy tofu, three ways", "Press it, toss it in cornstarch, use a very hot pan. Then: sticky sesame, salt and pepper, and peanut-lime."],
      ["Soups for sharing", "Big-batch recipes for when friends come over and nobody wants to fuss."]],
    stories: [["Tip of the week", "Salty as the sea? Not quite — about a tablespoon of salt per four litres of pasta water is plenty."], ["Reader favourite", "Miso-glazed salmon has been saved 4,200 times this month."],
      ["In season now", "Squash, pears, leeks and the first blood oranges."], ["Kitchen kit", "A heavy cast-iron pan does the work of three cheaper ones."],
      ["Ask Simmer", "How long do cooked grains keep in the fridge? Up to five days in a sealed container."], ["Leftover makeover", "Turn yesterday's roast vegetables into a frittata in fifteen minutes."]] },
  { acct: "personal", name: "Riverside Run Club", email: "digest@riversiderun.example", site: "https://riversiderun.example", color: "#0F766E", accent: "#14B8A6", banner: "run-club.svg", hour: 18.5, days: [2, 9, 16, 23, 30, 37], cta: "See this week's sessions",
    issues: [["Club digest: hill repeats are back", "Tuesday hill sessions return next week. Plus results from the Riverbend 10K and a brand-new beginner group."],
      ["Club digest: 41 PBs at the Harbour Half", "An incredible weekend for the club. Full results, photos and a few words from our first-time half marathoners."],
      ["Club digest: night running safety", "The days are getting shorter. Our checklist for staying visible, and the new lit route along the river."],
      ["Club digest: meet our new coaches", "Two new coaches are joining the Thursday track sessions. Get to know them and sign up for the first pace workshop."],
      ["Club digest: trail social this Saturday", "Easy pace, muddy shoes, warm drinks at the end. Everyone welcome, no one gets left behind."],
      ["Club digest: kit order closes Friday", "Last chance to order the new reflective club jacket. Sizes run small, so check the guide."]],
    stories: [["This week's sessions", "Tue — hill repeats, 6:30pm · Thu — track intervals, 6:30pm · Sun — long run, 8:00am"], ["Member spotlight", "Priyanka ran her first 10 km in March. On Sunday she paced the 2-hour group at the half."],
      ["Coach's corner", "Easy runs should feel easy. If you can't hold a conversation, slow down."], ["Volunteers needed", "We need six marshals for the January 5K. Free coffee and eternal gratitude."]] },
  { acct: "work", name: "Framewise", email: "updates@framewise.example", site: "https://framewise.example", color: "#2B2D42", accent: "#6D5CFF", hour: 15, days: [3, 17, 31], cta: "See what's new",
    issues: [["What's new in Framewise: branching for design files", "Explore ideas without breaking the main file. Branches, reviews and merging are now available on all team plans."],
      ["What's new in Framewise: variables 2.0", "Modes for themes, breakpoints and languages, plus a faster way to swap them across an entire file."],
      ["What's new in Framewise: dev handoff, rebuilt", "Inspect panels now show tokens instead of raw values, and annotations live right on the canvas."]],
    stories: [["Faster file loading", "Large files open up to 3× faster thanks to a new rendering pipeline."], ["Comment threads", "Resolve, reopen and @mention right from the sidebar."],
      ["Plugin spotlight", "The contrast checker now flags failing text layers automatically."], ["Coming soon", "Offline mode for the desktop app enters beta next month."]] },
  { acct: "studio", name: "Margins Magazine", email: "newsletter@marginsmag.example", site: "https://marginsmag.example", color: "#111827", accent: "#DC2626", hour: 8, days: [1, 8, 15, 22, 29, 36, 43], cta: "Read on Margins",
    issues: [["Margins #96: The studio of one", "How solo designers are building sustainable practices without growing a team. Five stories, five very different answers."],
      ["Margins #95: Pricing creative work", "Day rates, value pricing, retainers. We asked twenty independents how they charge — and what they'd change."],
      ["Margins #94: Saying no to good projects", "Why the most successful studios we know turn down half their inquiries, and how they decide."],
      ["Margins #93: The return of print", "Risograph zines, letterpress business cards and why tactile work is booming again."],
      ["Margins #92: Portfolios that get you hired", "Fewer projects, more process and a clear point of view. Art directors share what makes them reply."],
      ["Margins #91: Working with founders", "Early-stage clients move fast and change their minds. A survival guide for brand projects with startups."],
      ["Margins #90: Slow design", "In praise of taking longer. Three studios on building calmer schedules."]],
    stories: [["Studio visit", "Inside a converted boathouse where a two-person studio makes packaging for small farms."], ["The toolkit", "What's on the desk of an independent illustrator this month."],
      ["Opportunities", "Open calls, grants and residencies closing in the next four weeks."], ["Bookshelf", "Three new books on typography and one on running a creative business."],
      ["From the community", "Reader-submitted work from this month's theme: Quiet."]] },
  { acct: "personal", name: "Harbor & Pine Market", email: "hello@harborpine.example", site: "https://harborpine.example", color: "#14532D", accent: "#CA8A04", hour: 9, days: [1, 7, 14, 21, 28, 35], cta: "Shop this week's picks",
    issues: [["This week: winter citrus is here 🍊", "Blood oranges, satsumas and Meyer lemons have arrived. Plus 20% off all local cheeses through Sunday."],
      ["Your weekend market list", "Fresh sourdough from Ember Bakery, cider-braised pork, and a new oat milk from just down the road."],
      ["Members save 15% this week", "Stock up on pantry staples, bulk grains and our house-roasted coffee beans."],
      ["Holiday baking starts here", "Butter, flour, spices and everything else you need for the season — with recipe cards at checkout."],
      ["New: fresh pasta counter", "Made by hand daily: tagliatelle, ravioli and a weekly special. Come try a sample on Saturday."],
      ["Squash season at the market", "Twelve varieties from three local farms, and a recipe for the easiest roasted squash soup."]],
    stories: [["Deal of the week", "Local wildflower honey, 2 for $14."], ["Meet the grower", "Fern Hollow Farm has supplied our greens for nine years."],
      ["Opening hours", "Mon–Sat 8am–8pm · Sun 9am–6pm"], ["Recipe card", "Citrus and fennel salad with toasted almonds."]] },
  { acct: "studio", name: "Northfold Type", email: "news@northfoldtype.example", site: "https://northfoldtype.example", color: "#1C1917", accent: "#F59E0B", hour: 14, days: [5, 15, 25, 35], cta: "Explore the family",
    issues: [["Meet Halden, a humanist sans", "Seven weights, true italics and generous spacing for small screens. Free trial fonts for all subscribers."],
      ["Variable fonts, explained", "One file, endless weights. What variable fonts mean for performance, licensing and brand systems."],
      ["Pairing serif and sans", "Three reliable pairings from our library, with real-world layouts to borrow."],
      ["30% off studio licenses", "Our annual sale runs until Sunday. All families, all formats, including web and app licensing."]],
    stories: [["Specimen", "Halden Display at 96pt, set tight for headlines."], ["Behind the letters", "Why our lowercase g took eleven revisions."],
      ["License FAQ", "Can I use a desktop license in a logo? Yes — here's the fine print."]] },
];
NL.forEach((s, si) => {
  s.issues.forEach(([headline, intro], i) => {
    const d = s.days[i]; if (d === undefined) return;
    const picks = [0, 1, 2].map((k) => s.stories[(i * 2 + k) % s.stories.length]);
    const slug = headline.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
    const head = s.banner
      ? `<tr><td style="padding:0;background:${s.color}"><img src="${ORIGIN}/demo/${s.banner}" width="600" alt="${esc(s.name)}" style="display:block;width:100%;max-width:600px;height:auto;border:0"></td></tr>`
      : `<tr><td style="background:${s.color};padding:26px 28px"><div style="font-family:Georgia,'Times New Roman',serif;font-size:26px;font-weight:700;color:#ffffff">${esc(s.name)}</div><div style="height:3px;width:40px;background:${s.accent};margin-top:10px"></div></td></tr>`;
    const stories = picks.map(([t, b]) => `<tr><td style="padding:14px 0;border-top:1px solid #eceef2"><div style="font-size:16px;font-weight:700;color:#14161f;margin-bottom:4px">${esc(t)}</div><div style="color:#4b5060;font-size:14px">${esc(b)}</div></td></tr>`).join("");
    const unsubUrl = `${s.site}/unsubscribe?u=ar${hash(s.email).toString(36).slice(0, 6)}`;
    const html = shell({ brand: s.name, color: s.color, pre: intro, head, body: body(
      `${h1(esc(headline.replace(/^Issue #\d+ — |^Margins #\d+: /, "")))}${pp(esc(intro), "color:#3b4050;font-size:16px")}${btn(s.cta, `${s.site}/${slug}`, s.accent)}<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="margin-top:18px">${stories}</table>`),
      foot: `You're receiving this because you subscribed to ${esc(s.name)} with ${ACCS[s.acct].email}.<br><a href="${unsubUrl}" style="color:#8a8f9c">Unsubscribe</a> · <a href="${s.site}/preferences" style="color:#8a8f9c">Email preferences</a> · <a href="${s.site}/${slug}" style="color:#8a8f9c">View in browser</a>` });
    const folder = s.name.startsWith("Harbor") && d > 20 ? "trash" : d > 30 && si % 2 === 0 ? "archive" : "inbox";
    auto(s.acct, folder, d, s.hour + (i % 3) * 0.13, [s.name, s.email], headline, intro, html, { cat: "newsletter", unsub: `<mailto:unsubscribe@${s.email.split("@")[1]}?subject=unsubscribe>, <${unsubUrl}>` });
  });
});

// ----- Spam ----------------------------------------------------------------
[["personal", 2, 3.3, ["Rewards Center", "winner@prize-claims.example"], "Congratulations!!! You've been selected for a $500 reward", "Claim your exclusive reward now before it expires. Only 3 left — act fast!", "CLAIM MY REWARD"],
 ["work", 5, 1.2, ["Mail Administrator", "admin@mailbox-verify.example"], "URGENT: Your mailbox storage is 99% full", "Verify your account within 24 hours or incoming messages will be suspended.", "VERIFY NOW"],
 ["studio", 9, 4.4, ["SEO Rocket", "growth@seo-rocket-pro.example"], "Rank #1 on search in 7 days — GUARANTEED!!!", "We noticed your website could get 300% more traffic. Reply YES for a free audit.", "GET MY FREE AUDIT"]].forEach(([acct, d, h, from, subj, pre, cta]) => {
  const html = shell({ brand: from[0], color: "#DC2626", pre, body: body(`${h1(esc(subj))}${pp(esc(pre))}${btn(cta, "#", "#DC2626")}`), foot: "To stop receiving these messages, reply STOP." });
  auto(acct, "spam", d, h, from, subj, pre, html, { cat: "newsletter" });
});

// ---------------------------------------------------------------------------
// Materialise seeds into the store
// ---------------------------------------------------------------------------

const unreadR = rng(4242);
S.sort((a, b) => a.date - b.date);
let lastDate = 0;
const threadHeaders = new Map();
for (const e of S) {
  if (e.date <= lastDate) e.date = lastDate + 1000;
  lastDate = e.date;
  if (e.category !== "people") {
    const d = e.day, pr = d < 1.5 ? 0.9 : d < 5 ? 0.72 : d < 14 ? 0.5 : 0.25;
    if (["inbox"].includes(e.folder) || e.folder === "spam") e.flags.seen = !(unreadR() < pr);
    else unreadR();
  }
  insertSeed(e);
}
function insertSeed(e) {
  const accId = e.accId || ACCS[e.acct].id, f = folderOf(accId, e.folder);
  const id = msgN++;
  const thread_id = e.thread || `thr_m${id.toString(36)}`;
  const mid = `<${id.toString(36)}.${e.date.toString(36)}@${e.from.email.split("@")[1]}>`;
  const refs = threadHeaders.get(thread_id) || [];
  threadHeaders.set(thread_id, [...refs, mid]);
  const attSize = e.att.reduce((s, a) => s + a.size, 0);
  const m = {
    id, account_id: accId, folder_id: f.id, thread_id, from: e.from, to: e.to, cc: e.cc, subject: e.subject,
    snippet: collapse(e.snip).slice(0, 200), date: e.date, flags: e.flags, has_attachments: e.att.length > 0, category: e.category,
    size: Math.round((e.text || "").length + (e.html || "").length * 1.05 + 2400 + attSize * 1.37), $seq: ++seq,
  };
  msgs.set(id, m);
  bodies.set(id, { message_id_header: mid, in_reply_to: refs.length ? refs[refs.length - 1] : null, references: refs.slice(-10), reply_to: [], bcc: [], text: e.text, html: e.html, attachments: e.att, list_unsubscribe: e.unsub || null });
  if (e.ics) icsInfo.set(id, e.ics);
  return m;
}
// Perf testing: `?demo&stress=10000` clones seed mail into older history.
{
  const m = /(?:^|[?&])stress=(\d+)/.exec(LOC.search || "");
  const n = m ? Math.min(+m[1], 50000) : 0;
  const base = [...msgs.values()];
  for (let i = 0; i < n; i++) {
    const src = base[i % base.length], id = msgN++;
    msgs.set(id, { ...clone(src), id, thread_id: `thr_s${id.toString(36)}`, date: src.date - (Math.floor(i / base.length) + 1) * 3 * DAY - i * 1000, $seq: ++seq });
    bodies.set(id, bodies.get(src.id));
  }
}
for (const f of folders.values()) { recount(f.id); }
// Initial folder rows were stamped before their messages; that's fine for
// delta sync since since=0 always returns every account and folder.

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

const listeners = new Set();
let liveStarted = false, liveCount = 0;
const cursor = () => EPOCH + seq;
function emit(evt) { for (const cb of [...listeners]) { try { cb(clone(evt)); } catch (e) { console.error("[demo] listener error", e); } } }
let changedTimer = null;
function changed() { clearTimeout(changedTimer); changedTimer = setTimeout(() => emit({ type: "changed", cursor: cursor() }), 60); }

const inboxDate = (m) => m.resurfaced_at ?? m.date;
let snoozeTimer;
function scheduleSnooze() {
  clearTimeout(snoozeTimer);
  const next = [...msgs.values()].reduce((at, m) => Math.min(at, m.snoozed_until ?? Infinity), Infinity);
  if (!Number.isFinite(next)) return;
  snoozeTimer = setTimeout(() => {
    const now = Date.now();
    const returned = [];
    for (const m of msgs.values()) {
      if (m.snoozed_until == null || m.snoozed_until > now) continue;
      m.snoozed_until = null;
      m.$seq = ++seq;
      if (folders.get(m.folder_id)?.role === "inbox") {
        m.resurfaced_at = now;
        returned.push(sum(m));
      }
    }
    changed();
    if (returned.length) emit({ type: "snooze_ended", messages: returned });
    scheduleSnooze();
  }, Math.min(2147483647, Math.max(0, next - Date.now())));
}

const LIVE = [
  { acct: "personal", from: "theo", thread: "Saturday hike — Ridgeback Trail?", subject: "Re: Saturday hike — Ridgeback Trail?", text: `Just bought new waterproof boots for the creek crossing, so I'm officially ready. Also — okay if I bring my sister's dog? He's very well behaved. Mostly.` },
  { acct: "work", from: "maya", subject: "Quick sync after lunch?", text: `Hey Alex, do you have 15 minutes after lunch to look at the offsite agenda together? I'd love your take on the critique marathon format before I send it to the team.` },
  { acct: "studio", from: "iris", thread: "Brand identity proposal — Brightloom", subject: "Contract signed — see you in " + mon(2) + "!", text: `Hi Alex, the signed contract is on its way through e-sign and the first invoice is approved, so we're officially kicking off in ${mon(2)}! The team is already arguing about the workshop playlist. Thanks for being so flexible on scope.` },
];
function liveTick() {
  if (liveCount >= LIVE.length) return;
  const L = LIVE[liveCount++];
  if (!signedOut && accounts.get(ACCS[L.acct].id)?.status.type === "ok") {
    let thread = null, prevMsg = null;
    if (L.thread) for (const m of msgs.values()) if (m.subject.replace(/^Re: /, "") === L.thread && m.account_id === ACCS[L.acct].id) { thread = m.thread_id; if (!prevMsg || m.date > prevMsg.date) prevMsg = m; }
    const e = { acct: L.acct, folder: "inbox", date: Date.now(), from: A(L.from), to: [ME(L.acct)], cc: [], subject: L.subject, snip: L.text,
      text: L.text + (prevMsg ? `\n\nOn ${fmtDate(prevMsg.date)}, ${prevMsg.from.name} <${prevMsg.from.email}> wrote:\n> ${prevMsg.snippet.slice(0, 120)}…` : ""),
      html: null, att: [], flags: { seen: false, flagged: false, answered: false, draft: false }, category: "people", thread };
    const m = insertSeed(e);
    recount(m.folder_id);
    emit({ type: "new_mail", account_id: m.account_id, messages: [sum(m)] });
    emit({ type: "changed", cursor: cursor() });
  }
  if (liveCount < LIVE.length) setTimeout(liveTick, 75000);
}

export function onEvent(cb) {
  listeners.add(cb);
  if (!liveStarted) { liveStarted = true; setTimeout(liveTick, 20000); }
  return () => listeners.delete(cb);
}

export function clientEvent(evt) {
  if (evt && evt.type === "sync_now") setTimeout(() => emit({ type: "changed", cursor: cursor() }), 400);
}

// ---------------------------------------------------------------------------
// HTTP routing
// ---------------------------------------------------------------------------

class HttpError extends Error { constructor(status, code, message) { super(message); this.status = status; this.code = code; } }
const fail = (status, code, message) => { throw new HttpError(status, code, message); };
const ok = (body, status = 200) => ({ status, body });
const OK = () => ok({ ok: true });
const session = () => ({ user: signedOut ? null : clone(USER), methods: { passkey: true, magic_link: true, google: true } });
function setSignedOut(v) { signedOut = v; try { if (SS) v ? SS.setItem("wsDemoSignedOut", "1") : SS.removeItem("wsDemoSignedOut"); } catch {} }
const b64u = (bytes) => { let s = ""; for (const b of bytes) s += String.fromCharCode(b); return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, ""); };
const randBytes = (n) => { const a = new Uint8Array(n); (globalThis.crypto?.getRandomValues ? crypto.getRandomValues(a) : a.forEach((_, i) => (a[i] = Math.random() * 256))); return a; };
const randId = (p) => p + b64u(randBytes(9)).replace(/[-_]/g, "x");

function parseBody(body) {
  if (body == null || body === "") return {};
  if (typeof body === "object") return body;
  try { return JSON.parse(body); } catch { fail(400, "bad_request", "Request body is not valid JSON"); }
}

export async function handle(method, path, body) {
  method = String(method || "GET").toUpperCase();
  const slow = path.startsWith("/api/accounts/test");
  if (!globalThis.WS_DEMO_NO_LATENCY) await sleep(slow ? 850 + Math.random() * 150 : 30 + Math.random() * 90);
  try {
    return route(method, path, body);
  } catch (e) {
    if (e instanceof HttpError) return { status: e.status, body: { code: e.code, message: e.message } };
    console.error("[demo] handler error", e);
    return { status: 500, body: { code: "internal", message: String(e && e.message || e) } };
  }
}

function route(method, path, rawBody) {
  const u = new URL(path, "http://demo.local");
  const p = u.pathname.replace(/\/+$/, "") || "/";
  const q = u.searchParams;
  const key = `${method} ${p}`;
  let m;

  // --- auth (no session required) ---
  if (p.startsWith("/api/auth/")) {
    switch (key) {
      case "GET /api/auth/session": return ok(session());
      case "POST /api/auth/logout": setSignedOut(true); return OK();
      case "POST /api/auth/magic-link": {
        const b = parseBody(rawBody);
        if (!b.email || !/.+@.+\..+/.test(b.email)) fail(400, "bad_request", "Enter a valid email address");
        // The demo shows the code right away (as a dev server does) and
        // accepts any 6 digits.
        return ok({ ok: true, dev_link: "/?demo#/", dev_code: "246810" });
      }
      case "POST /api/auth/email-code/verify": {
        const b = parseBody(rawBody);
        if (!/^\d{6}$/.test(String(b.code || ""))) fail(400, "bad_request", "Enter the 6-digit code from the email");
        setSignedOut(false);
        return ok(session());
      }
      case "POST /api/auth/passkey/signup/options":
      case "POST /api/auth/passkey/register/options": {
        const b = parseBody(rawBody);
        const email = b.email || USER.email;
        return ok({ challenge_id: randId("ch_"), public_key: {
          rp: { name: "WireShock", id: LOC.hostname || "localhost" },
          user: { id: b64u(new TextEncoder().encode(USER.id)), name: email, displayName: b.name || USER.name },
          challenge: b64u(randBytes(32)),
          pubKeyCredParams: [{ type: "public-key", alg: -7 }, { type: "public-key", alg: -8 }, { type: "public-key", alg: -257 }],
          timeout: 60000, attestation: "none",
          authenticatorSelection: { residentKey: "required", requireResidentKey: true, userVerification: "preferred" },
          excludeCredentials: key.includes("register") ? passkeys.map((k) => ({ type: "public-key", id: b64u(new TextEncoder().encode(k.id)) })) : [],
        } });
      }
      case "POST /api/auth/passkey/login/options":
        return ok({ challenge_id: randId("ch_"), public_key: { challenge: b64u(randBytes(32)), timeout: 60000, rpId: LOC.hostname || "localhost", userVerification: "preferred", allowCredentials: [] } });
      case "POST /api/auth/passkey/signup/finish":
      case "POST /api/auth/passkey/login/finish":
      case "POST /api/auth/passkey/register/finish": {
        parseBody(rawBody);
        if (!key.includes("login")) passkeys.push({ id: randId("pk_"), name: "New passkey", created_at: Date.now(), last_used_at: null });
        else passkeys[0].last_used_at = Date.now();
        setSignedOut(false);
        return ok(session());
      }
      case "GET /api/auth/passkeys": requireAuth(); return ok(clone(passkeys));
    }
    if ((m = p.match(/^\/api\/auth\/passkeys\/([^/]+)$/)) && method === "DELETE") {
      requireAuth();
      passkeys = passkeys.filter((k) => k.id !== decodeURIComponent(m[1]));
      return ok(clone(passkeys));
    }
    fail(404, "not_found", `No route for ${method} ${p}`);
  }
  if (key === "GET /api/push/vapid") return ok({ public_key: "BHQmoqwOcNi5B8W8DrwCSczVIjAMWVjzkDBz3oD4n-bOuWXAs5RN-GmbrhwGL-tjCxtaUEsiqjPuAPI9XEVMQ-E" });
  if (key === "GET /api/info") return ok(clone(INFO));
  if (!p.startsWith("/api/")) fail(404, "not_found", `No route for ${method} ${p}`);
  requireAuth();
  if (key === "GET /api/me/usage") return ok(usage());
  if (key === "GET /api/billing") return ok({ manageable: false, accounts: 0 });
  if (p.startsWith("/api/admin/")) return admin(method, p, rawBody);

  switch (key) {
    case "DELETE /api/me": setSignedOut(true); return OK();
    case "GET /api/autoconfig": return ok(autoconfig(q.get("email") || ""));
    case "GET /api/accounts": return ok([...accounts.values()].sort((a, b) => a.sort_order - b.sort_order).map(accOut));
    case "GET /api/accounts/oauth-clients": {
      const hasGmail = [...accounts.values()].some((a) => a.auth_kind === "gmail_oauth");
      const hasMs = [...accounts.values()].some((a) => a.auth_kind === "microsoft_oauth");
      return ok({
        gmail: hasGmail ? { client_id: "000000000000-demo.apps.googleusercontent.com" } : null,
        microsoft: hasMs ? { client_id: "00000000-0000-0000-0000-000000000000", tenant: "common" } : null,
      });
    }
    case "POST /api/accounts/test": return ok(testAccount(parseBody(rawBody)));
    case "POST /api/accounts": {
      const b = parseBody(rawBody); validateNew(b);
      if (accounts.size >= LIMITS.max_accounts) fail(403, "limit_reached", `Your Free plan includes up to ${LIMITS.max_accounts} connected accounts. Upgrade to WireShock Pro ($5/mo for 5 accounts, 5 GB cache, 1-min sync) or remove an account to add another.`);
      const acc = createAccount(b, true);
      changed();
      return ok({ account: accOut(acc), authorize_url: acc.auth_kind !== "password" ? `/#/accounts/${acc.id}?connected=1` : null });
    }
    case "GET /api/accounts/export":
      return ok({ version: 1, exported_at: Date.now(), accounts: [...accounts.values()].sort((a, b) => a.sort_order - b.sort_order).map((a) => ({
        email: a.email, display_name: a.display_name, color: a.color, provider: a.provider, protocol: a.protocol, incoming: clone(a.incoming), outgoing: clone(a.outgoing), username: a.username,
        credentials: a.auth_kind === "gmail_oauth" ? { type: "gmail_oauth", client_id: "000000000000-demo.apps.example", client_secret: "demo-client-secret", refresh_token: "demo-refresh-token" } : { type: "password", password: "demo-password-not-real" },
        notify: a.notify })) });
    case "POST /api/accounts/import": {
      const b = parseBody(rawBody);
      if (!Array.isArray(b.accounts)) fail(400, "bad_request", "Backup file has no accounts");
      const out = [];
      for (const na of b.accounts) {
        validateNew(na);
        const existing = [...accounts.values()].find((a) => a.email.toLowerCase() === String(na.email).toLowerCase());
        out.push(accOut(existing || createAccount(na, false)));
      }
      changed();
      return ok(out);
    }
    case "GET /api/changes": {
      const since = Number(q.get("since") || 0), limit = Math.max(1, Math.min(5000, Number(q.get("limit")) || 500));
      const bootstrap = since === 0 && q.get("bootstrap") === "1";
      return ok(changesSince(since, limit, bootstrap));
    }
    case "GET /api/messages": return ok(messagePage(q));
    case "POST /api/messages/snooze": {
      const { ids, until } = parseBody(rawBody);
      if (!Array.isArray(ids) || !ids.length || ids.length > 500) fail(400, "bad_request", "Select between 1 and 500 messages.");
      if (until != null && (!Number.isSafeInteger(until) || until <= Date.now() || until > 8640000000000000)) {
        fail(400, "bad_request", "Choose a valid future time.");
      }
      const targets = [...new Set(ids)].map((id) => {
        const m = msgs.get(id);
        if (!m) fail(404, "not_found", "Message not found");
        if (until != null && folders.get(m.folder_id)?.role !== "inbox") fail(400, "bad_request", "Only inbox messages can be snoozed.");
        return m;
      });
      for (const m of targets) {
        if (until == null && m.snoozed_until != null && folders.get(m.folder_id)?.role === "inbox") m.resurfaced_at = Date.now();
        m.snoozed_until = until;
        m.$seq = ++seq;
      }
      scheduleSnooze();
      changed();
      return OK();
    }
    case "POST /api/messages/actions": { const r = applyAction(parseBody(rawBody)); if (r) changed(); return OK(); }
    case "POST /api/messages/actions/batch": {
      const b = parseBody(rawBody);
      let any = false;
      for (const op of (b.actions || [])) {
        if (applyAction({ ids: op.ids, action: op.action })) any = true;
      }
      if (any) changed();
      return OK();
    }
    case "POST /api/messages/recategorize": return ok({ updated: 0 });
    case "POST /api/send": return ok(send(parseBody(rawBody)));
    case "POST /api/drafts": return ok(saveDraft(parseBody(rawBody)));
    case "GET /api/search": return ok({ messages: search(q.get("q") || "", q.get("account_id"), Math.max(1, Math.min(500, Number(q.get("limit")) || 50))) });
    case "POST /api/sync": syncNow(q.get("account_id")); return OK();
    case "GET /api/settings": return ok(clone(settings));
    case "PUT /api/settings": {
      const b = parseBody(rawBody);
      for (const k of Object.keys(settings)) if (b[k] !== undefined && b[k] !== null) settings[k] = b[k];
      changed();
      return ok(clone(settings));
    }
    case "POST /api/push/subscribe": case "POST /api/push/unsubscribe": case "POST /api/push/test": return OK();
  }
  if ((m = p.match(/^\/api\/accounts\/([^/]+)$/))) {
    const acc = accounts.get(decodeURIComponent(m[1])) || fail(404, "not_found", "Account not found");
    if (method === "PATCH") { updateAccount(acc, parseBody(rawBody)); changed(); return ok(accOut(acc)); }
    if (method === "DELETE") { deleteAccount(acc.id); changed(); return OK(); }
  }
  if ((m = p.match(/^\/api\/accounts\/([^/]+)\/reauth$/)) && method === "POST") {
    const acc = accounts.get(decodeURIComponent(m[1])) || fail(404, "not_found", "Account not found");
    setStatus(acc, { type: "ok" }); acc.last_sync_at = Date.now(); changed();
    return ok({ account: accOut(acc), authorize_url: acc.auth_kind === "gmail_oauth" ? `/#/accounts/${acc.id}?connected=1` : null });
  }
  if ((m = p.match(/^\/api\/accounts\/([^/]+)\/detect-signature$/)) && method === "POST") {
    const acc = accounts.get(decodeURIComponent(m[1])) || fail(404, "not_found", "Account not found");
    const isGmail = acc.auth_kind === "gmail_oauth";
    const sig = acc.signature || (isGmail ? `<b>${acc.display_name || "Alex Rivera"}</b><br>${acc.email}` : `${acc.display_name || "Alex Rivera"}\nSent from ${acc.email}`);
    return ok({ signature: sig, source: isGmail ? "gmail_api" : "sent_mail" });
  }
  if ((m = p.match(/^\/api\/accounts\/([^/]+)\/sync-signature$/)) && method === "POST") {
    const acc = accounts.get(decodeURIComponent(m[1])) || fail(404, "not_found", "Account not found");
    const req = parseBody(rawBody) || {};
    const canSync = acc.auth_kind === "gmail_oauth";
    if (typeof req.enabled === "boolean") {
      acc.signature_sync = req.enabled && canSync;
      if (!req.enabled && req.push_signature === undefined) {
        acc.$seq = ++seq; changed();
        return ok({ account: accOut(acc), source: null, pulled: false, pushed: false, needs_reauth: false, notice: null });
      }
    }
    if (typeof req.push_signature === "string") {
      const val = req.push_signature.trim();
      acc.signature = val || null;
      const pushed = Boolean(acc.signature_sync && canSync);
      acc.signature_source = acc.signature ? (pushed ? "gmail_api" : "manual") : null;
      acc.$seq = ++seq; changed();
      return ok({ account: accOut(acc), source: acc.signature_source, pulled: false, pushed, needs_reauth: false, notice: null });
    }
    const pulledSig = acc.signature || (canSync ? `<b>${acc.display_name || "Alex Rivera"}</b><br>${acc.email}` : `${acc.display_name || "Alex Rivera"}\n${acc.email}`);
    acc.signature = pulledSig;
    acc.signature_source = canSync ? "gmail_api" : "sent_mail";
    acc.$seq = ++seq; changed();
    return ok({ account: accOut(acc), source: acc.signature_source, pulled: true, pushed: false, needs_reauth: false, notice: null });
  }
  if ((m = p.match(/^\/api\/messages\/(\d+)$/)) && method === "GET") return ok(detail(Number(m[1])));
  if ((m = p.match(/^\/api\/messages\/(\d+)\/invite$/)) && method === "GET") return ok(demoInvite(Number(m[1])));
  if ((m = p.match(/^\/api\/messages\/(\d+)\/open-tracking$/)) && method === "GET") {
    const msg = msgs.get(Number(m[1])) || fail(404, "not_found", "Message not found");
    return ok(folders.get(msg.folder_id)?.role === "sent" ? msg.open_tracking || null : null);
  }
  if ((m = p.match(/^\/api\/messages\/(\d+)\/rsvp$/)) && method === "POST") {
    const id = Number(m[1]);
    const req = parseBody(rawBody) || {};
    const inv = demoInvite(id) || fail(400, "bad_request", "No calendar invitation found");
    const msg = msgs.get(id);
    const acc = msg && accounts.get(msg.account_id);
    const em = acc?.email || USER.email;
    let att = inv.attendees.find((a) => a.email.toLowerCase() === em.toLowerCase());
    if (att) att.status = req.status;
    else inv.attendees.push({ email: em, name: acc?.display_name || "Alex Rivera", status: req.status });
    demoRsvps.set(id, req.status);
    return ok({ ok: true, status: req.status, organizer: inv.organizer?.email || msg?.from?.email || "" });
  }
  if ((m = p.match(/^\/api\/messages\/(\d+)\/attachments\/([^/]+)$/)) && method === "GET") fail(400, "bad_request", "Use demo.attachment() for downloads");
  if ((m = p.match(/^\/api\/threads\/([^/]+)$/)) && method === "GET") {
    const tid = decodeURIComponent(m[1]);
    const list = [...msgs.values()].filter((x) => x.thread_id === tid).sort((a, b) => a.date - b.date);
    if (!list.length) fail(404, "not_found", "Thread not found");
    return ok({ thread_id: tid, messages: list.map(sum) });
  }
  fail(404, "not_found", `No route for ${method} ${p}`);
}
function admin(method, p, rawBody) {
  const key = `${method} ${p}`;
  if (key === "GET /api/admin/users") return ok([{ ...pickF(USER, ["id", "email", "name", "is_admin", "created_at", "plan"]), last_seen_at: Date.now(), passkeys: passkeys.length }, ...clone(otherUsers)]);
  if (key === "GET /api/admin/invites") return ok(invites.map(inviteOut));
  if (key === "POST /api/admin/invites") {
    const b = parseBody(rawBody) || {};
    const part = () => b64u(randBytes(3)).toUpperCase().replace(/[^A-Z0-9]/g, "X").slice(0, 4);
    const days = b.expires_in_days ?? 7;
    const inv = { code: `${["BIRCH", "ALDER", "ROWAN", "HAZEL"][invites.length % 4]}-${part()}-${part().slice(0, 2)}`, note: b.note || null, email: b.email || null, created_at: Date.now(), expires_at: days ? Date.now() + days * DAY : null, used_at: null, used_by: null };
    invites.unshift(inv);
    return ok(inviteOut(inv));
  }
  let m;
  if ((m = p.match(/^\/api\/admin\/invites\/([^/]+)$/)) && method === "DELETE") {
    const code = decodeURIComponent(m[1]);
    if (!invites.some((i) => i.code === code)) fail(404, "not_found", "Invite not found");
    invites = invites.filter((i) => i.code !== code);
    return OK();
  }
  if ((m = p.match(/^\/api\/admin\/users\/([^/]+)$/)) && method === "PATCH") {
    const id = decodeURIComponent(m[1]), b = parseBody(rawBody) || {};
    const u = id === USER.id ? USER : otherUsers.find((x) => x.id === id);
    if (!u) fail(404, "not_found", "User not found");
    if (b.plan) u.plan = b.plan;
    const row = id === USER.id ? { ...pickF(USER, ["id", "email", "name", "is_admin", "created_at", "plan"]), last_seen_at: Date.now(), passkeys: passkeys.length } : clone(u);
    return ok(row);
  }
  fail(404, "not_found", `No route for ${method} ${p}`);
}

function requireAuth() { if (signedOut) fail(401, "unauthorized", "Sign in to continue"); }

// ---------------------------------------------------------------------------
// Accounts logic
// ---------------------------------------------------------------------------

function autoconfig(email) {
  const at_ = email.lastIndexOf("@");
  if (at_ < 1) fail(400, "bad_request", "Enter a full email address");
  const dom = email.slice(at_ + 1).toLowerCase().trim();
  const sc = (host, port, security) => ({ host, port, security });
  const base = { username: email.trim(), pop3: null, note: null, oauth_available: false };
  if (["gmail.com", "googlemail.com"].includes(dom)) return { ...base, provider: "gmail", imap: sc("imap.gmail.com", 993, "tls"), pop3: sc("pop.gmail.com", 995, "tls"), smtp: sc("smtp.gmail.com", 465, "tls"), oauth_available: true,
    note: "Connect with your own Google OAuth client (recommended), or use an app password — app passwords require 2-Step Verification on your Google account." };
  if (["outlook.com", "hotmail.com", "live.com", "msn.com"].includes(dom)) return { ...base, provider: "outlook", imap: sc("outlook.office365.com", 993, "tls"), pop3: sc("outlook.office365.com", 995, "tls"), smtp: sc("smtp.office365.com", 587, "starttls"),
    note: "If your account uses two-step verification, create an app password in your Microsoft account security settings." };
  if (["yahoo.com", "ymail.com"].includes(dom)) return { ...base, provider: "yahoo", imap: sc("imap.mail.yahoo.com", 993, "tls"), pop3: sc("pop.mail.yahoo.com", 995, "tls"), smtp: sc("smtp.mail.yahoo.com", 465, "tls"),
    note: "Yahoo requires an app password: Account security → Generate app password." };
  if (["icloud.com", "me.com", "mac.com"].includes(dom)) return { ...base, provider: "icloud", imap: sc("imap.mail.me.com", 993, "tls"), smtp: sc("smtp.mail.me.com", 587, "starttls"), username: email.trim().split("@")[0],
    note: "Use an app-specific password generated from your Apple Account sign-in & security settings." };
  if (["fastmail.com", "fastmail.fm"].includes(dom)) return { ...base, provider: "fastmail", imap: sc("imap.fastmail.com", 993, "tls"), pop3: sc("pop.fastmail.com", 995, "tls"), smtp: sc("smtp.fastmail.com", 465, "tls"),
    note: "Create an app password in Settings → Privacy & Security → Integrations." };
  return { ...base, provider: "other", imap: sc(`imap.${dom}`, 993, "tls"), pop3: sc(`pop3.${dom}`, 995, "tls"), smtp: sc(`smtp.${dom}`, 465, "tls") };
}

function validateNew(b) {
  if (!b || typeof b !== "object") fail(400, "bad_request", "Missing account details");
  if (!b.email || !String(b.email).includes("@")) fail(400, "bad_request", "A valid email address is required");
  if (!b.incoming || !b.outgoing || !b.incoming.host || !b.outgoing.host) fail(400, "bad_request", "Incoming and outgoing server settings are required");
  if (!b.credentials || !b.credentials.type) fail(400, "bad_request", "Credentials are required");
}

function testAccount(b) {
  validateNew(b);
  const res = { incoming_ok: true, outgoing_ok: true, incoming_error: null, outgoing_error: null };
  const c = b.credentials, gmail = b.provider === "gmail";
  const proto = b.protocol === "pop3" ? "POP3" : "IMAP";
  let badCreds = null;
  if (c.type === "password" && (!c.password || c.password === "wrong")) badCreds = "password";
  if (c.type === "gmail_oauth" && (!c.client_id || !c.client_secret)) badCreds = "oauth";
  const sides = [["incoming", b.incoming], ["outgoing", b.outgoing]];
  for (const [side, s] of sides) {
    let err = null;
    if (/invalid/i.test(s.host)) err = `Could not connect to ${s.host}:${s.port} (DNS lookup failed)`;
    else if (badCreds === "oauth") err = "OAuth client ID and client secret are required to connect with Google";
    else if (badCreds) err = side === "incoming"
      ? gmail ? `${proto} login failed: [AUTHENTICATIONFAILED] Invalid credentials (Failure). If 2-Step Verification is on, use an app password.` : `${proto} login failed: [AUTHENTICATIONFAILED] Authentication failed for ${b.username || b.email}`
      : gmail ? "SMTP 535 5.7.8 Username and Password not accepted" : "SMTP 535 5.7.8 Authentication credentials invalid";
    if (err) { res[`${side}_ok`] = false; res[`${side}_error`] = err; }
  }
  return res;
}

function nextColor() {
  const used = new Set([...accounts.values()].map((a) => a.color.toLowerCase()));
  return COLORS.find((c) => !used.has(c.toLowerCase())) || COLORS[accounts.size % COLORS.length];
}

function createAccount(b, welcome) {
  const id = `acc_demo_${(accN++).toString(36)}${b64u(randBytes(4)).toLowerCase().replace(/[^a-z0-9]/g, "")}`;
  const sort = Math.max(-1, ...[...accounts.values()].map((a) => a.sort_order)) + 1;
  const acc = {
    id, email: String(b.email).trim(), display_name: b.display_name || String(b.email).split("@")[0], color: b.color || nextColor(), provider: b.provider || "other",
    protocol: b.protocol || "imap", auth_kind: ["gmail_oauth", "microsoft_oauth"].includes(b.credentials.type) ? b.credentials.type : "password", incoming: clone(b.incoming), outgoing: clone(b.outgoing),
    username: b.username || b.email, status: { type: "ok" }, notify: b.notify || "all", signature: null, signature_sync: b.credentials.type === "gmail_oauth", signature_source: null, sort_order: sort, last_sync_at: Date.now(), created_at: Date.now(), $seq: ++seq,
  };
  accounts.set(id, acc);
  makeFolders(id, acc.provider);
  if (welcome) {
    const text = `Hi ${acc.display_name.split(" ")[0]},

Your ${acc.email} inbox is connected and syncing. A few things worth trying:

• Smart Inbox groups people, notifications and newsletters, so real conversations stay on top.
• Pin anything you need to come back to — it shows up in the Pinned view across all your accounts.
• Swipe left to archive and right to mark as read (you can change both in Settings).
• Everything you've opened works offline, and replies you write without a connection go out as soon as you're back.

Happy emailing!
The WireShock team`;
    insertSeed({ accId: id, folder: "inbox", date: Date.now(), from: { name: "WireShock", email: "hello@wireshock.com" }, to: [{ name: acc.display_name, email: acc.email }], cc: [],
      subject: "Welcome to WireShock 👋", snip: text, text, html: toHtml(text), att: [], flags: { seen: false, flagged: false, answered: false, draft: false }, category: "people", thread: null });
  }
  for (const f of folders.values()) if (f.account_id === id) recount(f.id);
  return acc;
}

function setStatus(acc, status) {
  const prev = JSON.stringify(acc.status);
  acc.status = status; acc.$seq = ++seq;
  if (prev !== JSON.stringify(status)) setTimeout(() => emit({ type: "account_status", account_id: acc.id, status: clone(status) }), 30);
}

function updateAccount(acc, b) {
  for (const k of ["display_name", "color", "notify", "sort_order", "incoming", "outgoing", "username"]) if (b[k] !== undefined && b[k] !== null) acc[k] = clone(b[k]);
  if ("signature" in b) {
    acc.signature = typeof b.signature === "string" && b.signature.trim() ? b.signature : null;
    acc.signature_source = acc.signature ? "manual" : null;
  }
  if (typeof b.signature_sync === "boolean") acc.signature_sync = b.signature_sync && acc.auth_kind === "gmail_oauth";
  acc.$seq = ++seq;
  if (b.credentials && acc.status.type !== "ok") setStatus(acc, { type: "ok" });
}

function deleteAccount(id) {
  for (const m of [...msgs.values()]) if (m.account_id === id) { msgs.delete(m.id); bodies.delete(m.id); tombs.push({ seq: ++seq, kind: "message", ref: m.id }); }
  for (const f of [...folders.values()]) if (f.account_id === id) { folders.delete(f.id); tombs.push({ seq: ++seq, kind: "folder", ref: f.id }); }
  accounts.delete(id); tombs.push({ seq: ++seq, kind: "account", ref: id });
}

function syncNow(accountId) {
  const list = [...accounts.values()].filter((a) => (!accountId || a.id === accountId) && a.status.type !== "auth_error");
  for (const a of list) setStatus(a, { type: "syncing" });
  changed();
  setTimeout(() => { for (const a of list) if (accounts.has(a.id)) { a.last_sync_at = Date.now(); setStatus(a, { type: "ok" }); } changed(); }, 1200);
}

// ---------------------------------------------------------------------------
// Sync / read paths
// ---------------------------------------------------------------------------

function demoInboxCounts() {
  const inboxes = new Set([...folders.values()].filter((f) => f.role === "inbox").map((f) => f.id));
  const hidden = new Set([...folders.values()].filter((f) => f.role === "trash" || f.role === "spam").map((f) => f.id));
  const byAcc = new Map();
  const ensure = (aid) => {
    if (!byAcc.has(aid)) byAcc.set(aid, {
      account_id: aid,
      pinned: { total: 0, unread: 0 },
      people: { total: 0, unread: 0 },
      notification: { total: 0, unread: 0 },
      newsletter: { total: 0, unread: 0 },
    });
    return byAcc.get(aid);
  };
  const inboxThreads = new Map();
  const pinnedThreads = new Map();
  const snoozedUnread = {};
  const sorted = [...msgs.values()].sort((a, b) => inboxDate(b) - inboxDate(a));
  for (const m of sorted) {
    if (m.snoozed_until != null && inboxes.has(m.folder_id)) {
      if (!m.flags.seen) snoozedUnread[m.folder_id] = (snoozedUnread[m.folder_id] || 0) + 1;
      continue;
    }
    const k = `${m.account_id}\0${m.thread_id}`;
    const u = !m.flags.seen;
    if (m.flags.flagged && !hidden.has(m.folder_id)) {
      const p = pinnedThreads.get(k);
      if (p) p.unread ||= u;
      else pinnedThreads.set(k, { aid: m.account_id, unread: u });
    }
    if (inboxes.has(m.folder_id)) {
      const t = inboxThreads.get(k);
      if (t) { t.unread ||= u; t.flagged ||= m.flags.flagged; }
      else inboxThreads.set(k, { aid: m.account_id, cat: m.category || "people", unread: u, flagged: m.flags.flagged });
    }
  }
  for (const t of inboxThreads.values()) {
    if (t.flagged) continue;
    const e = ensure(t.aid);
    const b = t.cat === "notification" ? e.notification : t.cat === "newsletter" ? e.newsletter : e.people;
    b.total++;
    if (t.unread) b.unread++;
  }
  for (const p of pinnedThreads.values()) {
    const e = ensure(p.aid);
    e.pinned.total++;
    if (p.unread) e.pinned.unread++;
  }
  return { accounts: [...byAcc.values()], snoozed_unread: snoozedUnread };
}

function changesSince(since, limit, bootstrap = false) {
  const cur = cursor();
  const empty = { accounts: [], folders: [], messages: [], deleted_accounts: [], deleted_folders: [], deleted_messages: [] };
  if (since !== 0 && (!Number.isFinite(since) || since < EPOCH || since > cur)) return { cursor: cur, more: false, reset: true, ...empty };
  if (bootstrap) {
    const inboxes = new Set([...folders.values()].filter((f) => f.role === "inbox").map((f) => f.id));
    const hidden = new Set([...folders.values()].filter((f) => f.role === "trash" || f.role === "spam").map((f) => f.id));
    const bundleCap = Math.max(6, Math.min(12, Math.floor(limit / 2)));
    const byCat = (cat, cap) => [...msgs.values()].filter((m) => inboxes.has(m.folder_id) && m.snoozed_until == null && m.category === cat).sort((a, b) => inboxDate(b) - inboxDate(a)).slice(0, cap);
    const peopleMsgs = byCat("people", limit);
    const notifMsgs = byCat("notification", bundleCap);
    const newsMsgs = byCat("newsletter", bundleCap);
    const pinnedMsgs = [...msgs.values()].filter((m) => m.flags.flagged && m.snoozed_until == null && !hidden.has(m.folder_id)).sort((a, b) => inboxDate(b) - inboxDate(a)).slice(0, 20);
    const seen = new Set();
    const out = [];
    for (const m of [...peopleMsgs, ...notifMsgs, ...newsMsgs, ...pinnedMsgs]) if (!seen.has(m.id)) { seen.add(m.id); out.push(sum(m)); }
    return {
      cursor: cur, more: false, reset: false,
      accounts: [...accounts.values()].map(accOut),
      folders: [...folders.values()].map(folOut),
      messages: out,
      deleted_accounts: [], deleted_folders: [], deleted_messages: [],
      settings: clone(settings),
      inbox_counts: demoInboxCounts(),
    };
  }
  const s = since === 0 ? 0 : since - EPOCH;
  const changedMsgs = [...msgs.values()].filter((x) => x.$seq > s).sort((a, b) => a.$seq - b.$seq);
  const page = changedMsgs.slice(0, limit), more = changedMsgs.length > limit;
  const t = s === 0 ? [] : tombs.filter((x) => x.seq > s);
  return {
    cursor: more ? EPOCH + page[page.length - 1].$seq : cur, more, reset: false,
    accounts: [...accounts.values()].filter((x) => x.$seq > s).map(accOut),
    folders: [...folders.values()].filter((x) => x.$seq > s).map(folOut),
    messages: page.map(sum),
    deleted_accounts: t.filter((x) => x.kind === "account").map((x) => x.ref),
    deleted_folders: t.filter((x) => x.kind === "folder").map((x) => x.ref),
    deleted_messages: t.filter((x) => x.kind === "message").map((x) => x.ref),
    inbox_counts: more ? undefined : demoInboxCounts(),
  };
}

function messagePage(q) {
  const before = q.get("before") ? Number(q.get("before")) : Infinity;
  const limit = Math.max(1, Math.min(500, Number(q.get("limit")) || 25));
  let pred;
  if (q.get("folder_id")) {
    const fid = Number(q.get("folder_id"));
    if (!folders.has(fid)) fail(404, "not_found", "Folder not found");
    pred = (m) => m.folder_id === fid;
  } else if (q.get("role")) {
    const r = q.get("role");
    const matching = new Set([...folders.values()].filter((f) => r === "archive" ? (f.role === "archive" || f.role === "all") : f.role === r).map((f) => f.id));
    pred = (m) => matching.has(m.folder_id);
  } else if (q.get("view") === "unified_inbox") {
    const inboxes = new Set([...folders.values()].filter((f) => f.role === "inbox").map((f) => f.id));
    pred = (m) => inboxes.has(m.folder_id);
  } else if (q.get("view") === "snoozed") {
    pred = (m) => folders.get(m.folder_id)?.role === "inbox";
  } else if (q.get("view") === "pinned") {
    const hidden = new Set([...folders.values()].filter((f) => f.role === "trash" || f.role === "spam").map((f) => f.id));
    pred = (m) => m.flags.flagged && !hidden.has(m.folder_id);
  } else fail(400, "bad_request", "Pass folder_id, role or view=unified_inbox|pinned|snoozed");
  const accountId = q.get("account_id");
  const catRaw = q.get("category");
  const cat = catRaw === "notifications" ? "notification" : catRaw === "newsletters" ? "newsletter" : catRaw;
  const list = [...msgs.values()]
    .filter((m) => pred(m) && (!accountId || m.account_id === accountId) && (!cat || cat === "main" || m.category === cat)
      && (q.get("view") === "snoozed" ? m.snoozed_until != null : m.snoozed_until == null)
      && inboxDate(m) < before)
    .sort((a, b) => inboxDate(b) - inboxDate(a));
  const page = list.slice(0, limit);
  return { messages: page.map(sum), next_before: list.length > limit ? inboxDate(page[page.length - 1]) : null };
}

const demoRsvps = new Map();
function demoInvite(id) {
  const m = msgs.get(id), b = m && bodies.get(m.id);
  if (!m || !b) return null;
  const cal = (b.attachments || []).find((a) => a.mime_type === "text/calendar" || /\.ics$/i.test(a.filename || ""));
  if (!cal) return null;
  const ev = icsInfo.get(m.id) || { title: m.subject.replace(/^Save the date: /, ""), start: m.date + 200 * DAY, end: m.date + 200 * DAY + 6 * HOUR, where: "Willowmere Gardens", org: [m.from.name, m.from.email] };
  const acc = accounts.get(m.account_id);
  const em = acc?.email || USER.email;
  return {
    part_id: String(cal.part_id),
    method: "REQUEST",
    uid: `${m.id}-${cal.part_id}@demo.wireshock`,
    summary: ev.title,
    start_ms: ev.start,
    end_ms: ev.end,
    all_day: false,
    start_raw: null,
    end_raw: null,
    timezone: null,
    location: ev.where || null,
    meeting_url: null,
    organizer: { name: ev.org[0] || null, email: ev.org[1] },
    attendees: [{ email: em, name: acc?.display_name || "Alex Rivera", status: demoRsvps.get(id) || "needs_action" }],
    sequence: 0,
    cancelled: false,
  };
}

function detail(id) {
  const m = msgs.get(id) || fail(404, "not_found", "Message not found");
  const b = bodies.get(id);
  return { summary: sum(m), message_id_header: b.message_id_header, in_reply_to: b.in_reply_to, references: clone(b.references), reply_to: clone(b.reply_to), bcc: clone(b.bcc),
    text: b.text, html: b.html, attachments: b.attachments.map(({ data, ...a }) => clone(a)), list_unsubscribe: b.list_unsubscribe, invite: demoInvite(id) };
}

// ---------------------------------------------------------------------------
// Mutations
// ---------------------------------------------------------------------------

const ACTIONS = ["mark_read", "mark_unread", "pin", "unpin", "archive", "trash", "delete", "spam", "not_spam", "move", "set_category"];
function applyAction(req) {
  if (!req || !req.client_op_id || !Array.isArray(req.ids) || !req.action || !ACTIONS.includes(req.action.type)) fail(400, "bad_request", "Invalid action request");
  if (ops.has(req.client_op_id)) return false;
  const a = req.action;
  if (a.type === "move") {
    const f = folders.get(Number(a.folder_id));
    if (!f) fail(404, "not_found", "Target folder not found");
    if (req.ids.some((id) => msgs.has(id) && msgs.get(id).account_id !== f.account_id)) fail(400, "bad_request", "Messages can only be moved within the same account");
  }
  ops.set(req.client_op_id, { ok: true });
  const touched = new Set();
  const senderCats = new Set();
  for (const id of req.ids) {
    const m = msgs.get(id); if (!m) continue;
    touched.add(m.folder_id);
    const to = (role) => { const f = folderOf(m.account_id, role); if (f && f.id !== m.folder_id) { m.folder_id = f.id; return true; } return false; };
    let ch = false;
    switch (a.type) {
      case "mark_read": ch = !m.flags.seen; m.flags.seen = true; break;
      case "mark_unread": ch = m.flags.seen; m.flags.seen = false; break;
      case "pin": ch = !m.flags.flagged; m.flags.flagged = true; break;
      case "unpin": ch = m.flags.flagged; m.flags.flagged = false; break;
      case "archive": ch = to("archive"); break;
      case "trash": ch = to("trash"); break;
      case "spam": ch = to("spam"); break;
      case "not_spam": ch = to("inbox"); break;
      case "move": if (m.folder_id !== Number(a.folder_id)) { m.folder_id = Number(a.folder_id); ch = true; } break;
      case "set_category":
        if (m.category !== a.category) { m.category = a.category; ch = true; }
        if (a.remember_sender && m.from?.email) senderCats.add(m.from.email.toLowerCase());
        break;
      case "delete": msgs.delete(id); bodies.delete(id); tombs.push({ seq: ++seq, kind: "message", ref: id }); continue;
    }
    if (ch) m.$seq = ++seq;
    touched.add(m.folder_id);
  }
  if (senderCats.size) {
    for (const m of msgs.values()) {
      if (m.from?.email && senderCats.has(m.from.email.toLowerCase()) && m.category !== a.category) {
        m.category = a.category;
        m.$seq = ++seq;
      }
    }
  }
  touched.forEach(recount);
  return true;
}

function saveDraft(req) {
  if (!req || !req.client_op_id || !req.account_id) fail(400, "bad_request", "Invalid draft request");
  if (ops.has(req.client_op_id)) return clone(ops.get(req.client_op_id));
  const acc = accounts.get(req.account_id) || fail(404, "not_found", "Account not found");
  const drafts = folderOf(acc.id, "drafts") || fail(400, "bad_request", "No Drafts folder");
  let old = null;
  let oldBody = null;
  if (req.replace_message_id != null && msgs.has(req.replace_message_id)) {
    old = msgs.get(req.replace_message_id);
    oldBody = bodies.get(old.id) || null;
    msgs.delete(old.id);
    bodies.delete(old.id);
    tombs.push({ seq: ++seq, kind: "message", ref: old.id });
  }
  const parent = req.reply_to_id != null ? msgs.get(req.reply_to_id) : null;
  const addr = (x) => ({ name: x.name || null, email: x.email });
  const atts = (req.attachments || []).map((x, i) => ({ part_id: String(i + 2), filename: x.filename, mime_type: x.mime_type || "application/octet-stream", size: Math.floor(((x.data || "").length * 3) / 4), inline: false, content_id: null, data: x.data }));
  const id = msgN++;
  const mid = `<draft-${b64u(randBytes(8)).replace(/[-_]/g, "x")}@${acc.email.split("@")[1]}>`;
  const m = {
    id, account_id: acc.id, folder_id: drafts.id,
    thread_id: parent ? parent.thread_id : (old ? old.thread_id : `thr_d${id.toString(36)}`),
    from: { name: acc.display_name, email: acc.email },
    to: (req.to || []).map(addr), cc: (req.cc || []).map(addr),
    subject: req.subject || "", snippet: collapse(req.text || htmlToText(req.html || "")).slice(0, 200),
    date: Date.now(), flags: { seen: true, flagged: false, answered: false, draft: true },
    has_attachments: atts.length > 0, category: "people",
    size: (req.text || "").length + (req.html || "").length + 600 + atts.reduce((s, x) => s + x.size, 0),
    $seq: ++seq,
  };
  msgs.set(id, m);
  bodies.set(id, {
    message_id_header: mid,
    in_reply_to: parent ? (bodies.get(parent.id)?.message_id_header || null) : (oldBody?.in_reply_to || null),
    references: parent ? [...(bodies.get(parent.id)?.references || []), bodies.get(parent.id)?.message_id_header].filter(Boolean).slice(-10) : (oldBody?.references || []),
    reply_to: [], bcc: (req.bcc || []).map(addr),
    text: req.text || "", html: req.html || null, attachments: atts, list_unsubscribe: null,
  });
  recount(drafts.id);
  changed();
  const res = { message: sum(m) };
  ops.set(req.client_op_id, res);
  return clone(res);
}

function send(req) {
  if (!req || !req.client_op_id || !req.account_id) fail(400, "bad_request", "Invalid send request");
  if (ops.has(req.client_op_id)) return clone(ops.get(req.client_op_id));
  const acc = accounts.get(req.account_id) || fail(404, "not_found", "Account not found");
  if (acc.status.type === "auth_error") fail(502, "auth_failed", `Can't send from ${acc.email}: ${acc.status.message}`);
  const all = [...(req.to || []), ...(req.cc || []), ...(req.bcc || [])];
  if (!all.length) fail(400, "bad_request", "Add at least one recipient");
  const mid = `<${b64u(randBytes(12)).replace(/[-_]/g, "x")}@${acc.email.split("@")[1]}>`;
  const tracked = req.track_open ?? settings.track_sent_opens;
  const deliver = () => {
    if (!accounts.has(acc.id)) return;
    const parent = req.reply_to_id != null ? msgs.get(req.reply_to_id) : null;
    const oldDraft = req.draft_message_id != null ? msgs.get(req.draft_message_id) : null;
    const oldDraftBody = oldDraft ? bodies.get(oldDraft.id) : null;
    const sent = folderOf(acc.id, "sent");
    const addr = (x) => ({ name: x.name || null, email: x.email });
    const atts = (req.attachments || []).map((x, i) => ({ part_id: String(i + 2), filename: x.filename, mime_type: x.mime_type || "application/octet-stream", size: Math.floor(((x.data || "").length * 3) / 4), inline: false, content_id: null, data: x.data }));
    const id = msgN++;
    const pb = parent ? bodies.get(parent.id) : null;
    const m = { id, account_id: acc.id, folder_id: sent.id, message_id_header: mid, thread_id: parent ? parent.thread_id : (oldDraft ? oldDraft.thread_id : `thr_s${id.toString(36)}`), from: { name: acc.display_name, email: acc.email },
      to: (req.to || []).map(addr), cc: (req.cc || []).map(addr), subject: req.subject || "(no subject)", snippet: collapse(req.text).slice(0, 200), date: Date.now(),
      flags: { seen: true, flagged: false, answered: false, draft: false }, has_attachments: atts.length > 0, category: "people",
      size: (req.text || "").length + (req.html || "").length + 1200 + atts.reduce((s, x) => s + x.size, 0), $seq: ++seq };
    if (tracked) m.open_tracking = { first_fetch_at: null, first_automatic_at: null, expires_at: Date.now() + 30 * DAY };
    msgs.set(id, m);
    bodies.set(id, { message_id_header: mid, in_reply_to: pb ? pb.message_id_header : (oldDraftBody?.in_reply_to || null), references: pb ? [...pb.references, pb.message_id_header].slice(-10) : (oldDraftBody?.references || []), reply_to: [], bcc: (req.bcc || []).map(addr),
      text: req.text || "", html: req.html || null, attachments: atts, list_unsubscribe: null });
    if (parent && !parent.flags.answered) { parent.flags.answered = true; parent.$seq = ++seq; }
    if (req.draft_message_id != null && msgs.has(req.draft_message_id)) {
      const dm = msgs.get(req.draft_message_id);
      const dfid = dm.folder_id;
      msgs.delete(dm.id);
      bodies.delete(dm.id);
      tombs.push({ seq: ++seq, kind: "message", ref: dm.id });
      recount(dfid);
    }
    recount(sent.id);
    changed();
  };
  const delay = req.send_at ? req.send_at - Date.now() : 0;
  let res;
  if (delay > 1000) { setTimeout(deliver, Math.min(delay, 2147483647)); res = { queued: true, message_id_header: mid }; }
  else { deliver(); res = { queued: false, message_id_header: mid }; }
  ops.set(req.client_op_id, res);
  return clone(res);
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

const addrText = (a) => `${a.name || ""} ${a.email}`.toLowerCase();
function search(q, accountId, limit) {
  const terms = [];
  const re = /(-)?(?:(\w+):)?(?:"([^"]*)"|(\S+))/g; let t;
  while ((t = re.exec(q))) terms.push({ neg: !!t[1], op: (t[2] || "").toLowerCase(), v: (t[3] ?? t[4] ?? "").toLowerCase() });
  const spam = new Set([...folders.values()].filter((f) => f.role === "spam").map((f) => f.id));
  const bodyText = (m) => { const b = bodies.get(m.id); return (b.text || htmlToText(b.html || "")).toLowerCase(); };
  const test = (m, { op, v }) => {
    switch (op) {
      case "from": return addrText(m.from).includes(v);
      case "to": return [...m.to, ...m.cc].some((a) => addrText(a).includes(v));
      case "subject": return m.subject.toLowerCase().includes(v);
      case "has": return v.startsWith("attach") ? m.has_attachments : true;
      case "is": return v === "unread" ? !m.flags.seen : v === "read" ? m.flags.seen : ["pinned", "flagged", "starred"].includes(v) ? m.flags.flagged : true;
      case "in": { const f = folders.get(m.folder_id); return f.role === v || f.name.toLowerCase() === v; }
      default: { const w = (op ? op + ":" : "") + v; return m.subject.toLowerCase().includes(w) || addrText(m.from).includes(w) || m.to.some((a) => addrText(a).includes(w)) || m.snippet.toLowerCase().includes(w) || bodyText(m).includes(w); }
    }
  };
  if (!terms.length) return [];
  return [...msgs.values()]
    .filter((m) => (!accountId || m.account_id === accountId) && (!spam.has(m.folder_id) || terms.some((x) => x.op === "in")) && terms.every((x) => test(m, x) !== x.neg))
    .sort((a, b) => b.date - a.date).slice(0, limit).map(sum);
}

// ---------------------------------------------------------------------------
// Attachments
// ---------------------------------------------------------------------------

function crc32(b) { let c = ~0; for (let i = 0; i < b.length; i++) { c ^= b[i]; for (let k = 0; k < 8; k++) c = c & 1 ? (c >>> 1) ^ 0xedb88320 : c >>> 1; } return ~c >>> 0; }
function hsl(h, s, l) { const a = s * Math.min(l, 1 - l), f = (n) => { const k = (n + h / 30) % 12; return Math.round(255 * (l - a * Math.max(-1, Math.min(k - 3, 9 - k, 1)))); }; return [f(0), f(8), f(4)]; }
function png(seedStr, w = 240, h = 160) {
  const r = rng(hash(seedStr)), hue = r() * 360, p1 = r() * 6, p2 = r() * 6, p3 = r() * 6;
  const sky1 = hsl(hue, 0.55, 0.62), sky2 = hsl((hue + 35) % 360, 0.7, 0.88), far = hsl((hue + 190) % 360, 0.22, 0.48), near = hsl((hue + 200) % 360, 0.3, 0.26), sun = hsl(42, 0.95, 0.7);
  const sx = w * (0.55 + r() * 0.3), sy = h * 0.32, sr = h * 0.12;
  const row = w * 3 + 1, raw = new Uint8Array(row * h);
  for (let y = 0; y < h; y++) {
    raw[y * row] = 0;
    for (let x = 0; x < w; x++) {
      const r1 = h * (0.58 + 0.07 * Math.sin((x / w) * 6.3 + p1) + 0.03 * Math.sin((x / w) * 19 + p2));
      const r2 = h * (0.74 + 0.05 * Math.sin((x / w) * 4.1 + p3));
      let c;
      if (y > r2) c = near; else if (y > r1) c = far;
      else if ((x - sx) ** 2 + (y - sy) ** 2 < sr * sr) c = sun;
      else { const t = y / h; c = [0, 1, 2].map((i) => Math.round(sky1[i] * (1 - t) + sky2[i] * t)); }
      raw.set(c, y * row + 1 + x * 3);
    }
  }
  const blocks = [];
  for (let i = 0; i < raw.length; i += 65535) {
    const chunk = raw.subarray(i, Math.min(i + 65535, raw.length)), last = i + 65535 >= raw.length;
    blocks.push(Uint8Array.of(last ? 1 : 0, chunk.length & 255, chunk.length >> 8, ~chunk.length & 255, (~chunk.length >> 8) & 255), chunk);
  }
  let a = 1, b2 = 0; for (let i = 0; i < raw.length; i++) { a = (a + raw[i]) % 65521; b2 = (b2 + a) % 65521; }
  const zlib = concat([Uint8Array.of(0x78, 0x01), ...blocks, u32((b2 << 16) | a)]);
  const chunk = (type, data) => { const td = concat([new TextEncoder().encode(type), data]); return concat([u32(data.length), td, u32(crc32(td))]); };
  const ihdr = concat([u32(w), u32(h), Uint8Array.of(8, 2, 0, 0, 0)]);
  return concat([Uint8Array.of(137, 80, 78, 71, 13, 10, 26, 10), chunk("IHDR", ihdr), chunk("IDAT", zlib), chunk("IEND", new Uint8Array(0))]);
}
function u32(n) { return Uint8Array.of((n >>> 24) & 255, (n >>> 16) & 255, (n >>> 8) & 255, n & 255); }
function concat(arrs) { const out = new Uint8Array(arrs.reduce((s, x) => s + x.length, 0)); let o = 0; for (const x of arrs) { out.set(x, o); o += x.length; } return out; }
function pdf(title, lines) {
  const asc = (s) => String(s).replace(/[—–]/g, "-").replace(/[’‘]/g, "'").replace(/[“”]/g, '"').replace(/[•·]/g, "-").replace(/[^\x20-\x7e]/g, "").replace(/[\\()]/g, "\\$&");
  let content = `BT /F1 20 Tf 72 720 Td (${asc(title)}) Tj /F1 11 Tf 0 -32 Td 16 TL`;
  for (const l of lines) content += ` (${asc(l)}) Tj T*`;
  content += " ET";
  const objs = ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>", `<< /Length ${content.length} >>\nstream\n${content}\nendstream`];
  let out = "%PDF-1.4\n"; const offs = [];
  objs.forEach((o, i) => { offs.push(out.length); out += `${i + 1} 0 obj\n${o}\nendobj\n`; });
  const x = out.length;
  out += `xref\n0 ${objs.length + 1}\n0000000000 65535 f \n${offs.map((o) => String(o).padStart(10, "0") + " 00000 n \n").join("")}trailer\n<< /Size ${objs.length + 1} /Root 1 0 R >>\nstartxref\n${x}\n%%EOF\n`;
  return out;
}
const icsDate = (t) => new Date(t).toISOString().replace(/[-:]/g, "").replace(/\.\d{3}/, "");
const wrap = (s, n = 88) => { const out = []; let line = ""; for (const w of String(s).split(/\s+/)) { if ((line + " " + w).trim().length > n) { out.push(line); line = w; } else line = (line + " " + w).trim(); } if (line) out.push(line); return out; };

export async function attachment(messageId, partId) {
  if (!globalThis.WS_DEMO_NO_LATENCY) await sleep(150 + Math.random() * 200);
  const m = msgs.get(Number(messageId)), b = m && bodies.get(m.id);
  const a = b && b.attachments.find((x) => x.part_id === String(partId));
  if (!a) throw new Error("Attachment not found");
  const type = a.mime_type;
  if (a.data) { const bin = atob(a.data); const u = new Uint8Array(bin.length); for (let i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i); return new Blob([u], { type }); }
  if (type === "application/pdf") {
    const lines = [`From: ${m.from.name || ""} <${m.from.email}>`, `Re: ${m.subject}`, `Date: ${fmtDate(m.date)}`, "", ...wrap(m.snippet), "", "This is a placeholder document generated by the WireShock demo.", "No real people, companies or data are represented."];
    return new Blob([pdf(a.filename.replace(/\.pdf$/i, "").replace(/[-_]+/g, " "), lines)], { type });
  }
  if (type.startsWith("image/png")) return new Blob([png(a.filename)], { type: "image/png" });
  if (type === "text/calendar") {
    const ev = icsInfo.get(m.id) || { title: m.subject.replace(/^Save the date: /, ""), start: m.date + 200 * DAY, end: m.date + 200 * DAY + 6 * HOUR, where: "Willowmere Gardens", org: [m.from.name, m.from.email] };
    const ics = ["BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//WireShock Demo//EN", "METHOD:REQUEST", "BEGIN:VEVENT", `UID:${m.id}-${partId}@demo.wireshock`, `DTSTAMP:${icsDate(m.date)}`,
      `DTSTART:${icsDate(ev.start)}`, `DTEND:${icsDate(ev.end)}`, `SUMMARY:${ev.title}`, `LOCATION:${ev.where}`, `ORGANIZER;CN=${ev.org[0]}:mailto:${ev.org[1]}`,
      `ATTENDEE;CN=Alex Rivera;RSVP=TRUE:mailto:${accounts.get(m.account_id)?.email || USER.email}`, "STATUS:CONFIRMED", "END:VEVENT", "END:VCALENDAR", ""].join("\r\n");
    return new Blob([ics], { type });
  }
  if (type === "text/csv") {
    const rows = [["ID", "Severity", "Area", "Issue", "WCAG"], ["A-01", "High", "Settings", "Toggle switches have no visible focus state", "2.4.7"], ["A-02", "High", "Settings", "Tab order skips the Save button", "2.4.3"],
      ["A-03", "High", "Checkout", "Error messages are not announced to screen readers", "4.1.3"], ["A-04", "Medium", "Dashboard", "Secondary text contrast 3.9:1", "1.4.3"],
      ["A-05", "Medium", "Reports", "Chart has no text alternative", "1.1.1"], ["A-06", "Medium", "Navigation", "Icon-only buttons lack accessible names", "4.1.2"], ["A-07", "Low", "Footer", "Link underline removed on hover only", "1.4.1"]];
    return new Blob([rows.map((r) => r.map((c) => (/[,"]/.test(c) ? `"${c.replace(/"/g, '""')}"` : c)).join(",")).join("\n") + "\n"], { type });
  }
  return new Blob([`${a.filename}\n\nPlaceholder attachment from the WireShock demo.\n`], { type: "text/plain" });
}
