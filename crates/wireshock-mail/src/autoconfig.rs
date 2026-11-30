//! Server settings discovery.
//!
//! INTERFACE CONTRACT: the API worker codes against these signatures.
//! Order used by the worker: `preset_for_email` → Mozilla ISPDB
//! (`https://autoconfig.thunderbird.net/v1.1/<domain>`, parsed with
//! `parse_ispdb`) → `https://autoconfig.<domain>/mail/config-v1.1.xml` →
//! MX lookup over DNS-over-HTTPS (worker) mapped with `preset_for_mx` →
//! `guess_for_domain`.
//!
//! Providers that cannot be used from WireShock's cloud servers at all
//! (Proton Mail, which needs the locally running Proton Mail Bridge, and
//! Tuta, which has no IMAP) still get a preset so onboarding can explain
//! why: `imap`, `pop3` and `smtp` are all `None` and `note` says why.

use wireshock_types::{AutoConfig, Provider, Security, ServerConfig};

// ---------------------------------------------------------------------------
// Presets
// ---------------------------------------------------------------------------

type Srv = (&'static str, u16, Security);

const TLS: Security = Security::Tls;
const STARTTLS: Security = Security::Starttls;

struct Preset {
    provider: Provider,
    imap: Option<Srv>,
    pop3: Option<Srv>,
    smtp: Option<Srv>,
    note: Option<&'static str>,
    oauth: bool,
}

impl Preset {
    fn to_config(&self, email: &str) -> AutoConfig {
        let conv = |s: &Option<Srv>| {
            s.map(|(host, port, security)| ServerConfig { host: host.to_string(), port, security })
        };
        AutoConfig {
            provider: self.provider,
            imap: conv(&self.imap),
            pop3: conv(&self.pop3),
            smtp: conv(&self.smtp),
            username: email.trim().to_string(),
            note: self.note.map(str::to_string),
            oauth_available: self.oauth,
        }
    }
}

const GMAIL: Preset = Preset {
    provider: Provider::Gmail,
    imap: Some(("imap.gmail.com", 993, TLS)),
    pop3: Some(("pop.gmail.com", 995, TLS)),
    smtp: Some(("smtp.gmail.com", 465, TLS)),
    note: Some(
        "Connect with Google (OAuth, recommended) or use an app password — app passwords require 2-Step Verification on your Google account.",
    ),
    oauth: true,
};

const OUTLOOK_NOTE: &str = "Microsoft has disabled password (basic auth) sign-in for IMAP/POP/SMTP on Outlook.com, Hotmail and Live accounts, including app passwords. Password login will most likely be rejected; OAuth sign-in for Microsoft accounts is not available in WireShock yet.";

const OUTLOOK: Preset = Preset {
    provider: Provider::Outlook,
    imap: Some(("outlook.office365.com", 993, TLS)),
    pop3: Some(("outlook.office365.com", 995, TLS)),
    smtp: Some(("smtp-mail.outlook.com", 587, STARTTLS)),
    note: Some(OUTLOOK_NOTE),
    oauth: false,
};

const M365_NOTE: &str = "This domain is hosted by Microsoft 365. Microsoft has disabled password (basic auth) sign-in for IMAP/POP in most organisations; login only works if your administrator still allows it. OAuth sign-in for Microsoft accounts is not available in WireShock yet.";

const M365: Preset = Preset {
    provider: Provider::Outlook,
    imap: Some(("outlook.office365.com", 993, TLS)),
    pop3: Some(("outlook.office365.com", 995, TLS)),
    smtp: Some(("smtp.office365.com", 587, STARTTLS)),
    note: Some(M365_NOTE),
    oauth: false,
};

const YAHOO: Preset = Preset {
    provider: Provider::Yahoo,
    imap: Some(("imap.mail.yahoo.com", 993, TLS)),
    pop3: Some(("pop.mail.yahoo.com", 995, TLS)),
    smtp: Some(("smtp.mail.yahoo.com", 465, TLS)),
    note: Some("Yahoo requires an app password: Account Info → Account security → Generate app password."),
    oauth: false,
};

const ICLOUD: Preset = Preset {
    provider: Provider::Icloud,
    imap: Some(("imap.mail.me.com", 993, TLS)),
    pop3: None,
    smtp: Some(("smtp.mail.me.com", 587, STARTTLS)),
    note: Some("iCloud requires an app-specific password: appleid.apple.com → Sign-In and Security → App-Specific Passwords. iCloud does not offer POP3."),
    oauth: false,
};

const FASTMAIL: Preset = Preset {
    provider: Provider::Fastmail,
    imap: Some(("imap.fastmail.com", 993, TLS)),
    pop3: Some(("pop.fastmail.com", 995, TLS)),
    smtp: Some(("smtp.fastmail.com", 465, TLS)),
    note: Some("Fastmail requires an app password: Settings → Privacy & Security → Integrations → App passwords."),
    oauth: false,
};

const ZOHO_NOTE: &str = "Enable IMAP access in Zoho Mail settings (Mail Accounts → IMAP Access). If two-factor authentication is on, use an application-specific password.";

const ZOHO_COM: Preset = Preset {
    provider: Provider::Zoho,
    imap: Some(("imap.zoho.com", 993, TLS)),
    pop3: Some(("pop.zoho.com", 995, TLS)),
    smtp: Some(("smtp.zoho.com", 465, TLS)),
    note: Some(ZOHO_NOTE),
    oauth: false,
};

const ZOHO_EU: Preset = Preset {
    provider: Provider::Zoho,
    imap: Some(("imap.zoho.eu", 993, TLS)),
    pop3: Some(("pop.zoho.eu", 995, TLS)),
    smtp: Some(("smtp.zoho.eu", 465, TLS)),
    note: Some(ZOHO_NOTE),
    oauth: false,
};

const ZOHO_IN: Preset = Preset {
    provider: Provider::Zoho,
    imap: Some(("imap.zoho.in", 993, TLS)),
    pop3: Some(("pop.zoho.in", 995, TLS)),
    smtp: Some(("smtp.zoho.in", 465, TLS)),
    note: Some(ZOHO_NOTE),
    oauth: false,
};

const ZOHO_AU: Preset = Preset {
    provider: Provider::Zoho,
    imap: Some(("imap.zoho.com.au", 993, TLS)),
    pop3: Some(("pop.zoho.com.au", 995, TLS)),
    smtp: Some(("smtp.zoho.com.au", 465, TLS)),
    note: Some(ZOHO_NOTE),
    oauth: false,
};

const AOL: Preset = Preset {
    provider: Provider::Aol,
    imap: Some(("imap.aol.com", 993, TLS)),
    pop3: Some(("pop.aol.com", 995, TLS)),
    smtp: Some(("smtp.aol.com", 465, TLS)),
    note: Some("AOL requires an app password: Account Security → Generate app password."),
    oauth: false,
};

const VERIZON: Preset = Preset {
    provider: Provider::Aol,
    imap: Some(("imap.aol.com", 993, TLS)),
    pop3: Some(("pop.aol.com", 995, TLS)),
    smtp: Some(("smtp.aol.com", 465, TLS)),
    note: Some("Verizon.net mail is hosted by AOL. Use an AOL app password (AOL Account Security → Generate app password)."),
    oauth: false,
};

const GMX_NOTE: &str = "Enable \"POP3/IMAP access\" in your GMX mail settings first, otherwise login will be refused.";

const GMX_NET: Preset = Preset {
    provider: Provider::Gmx,
    imap: Some(("imap.gmx.net", 993, TLS)),
    pop3: Some(("pop.gmx.net", 995, TLS)),
    smtp: Some(("mail.gmx.net", 587, STARTTLS)),
    note: Some(GMX_NOTE),
    oauth: false,
};

const GMX_COM: Preset = Preset {
    provider: Provider::Gmx,
    imap: Some(("imap.gmx.com", 993, TLS)),
    pop3: Some(("pop.gmx.com", 995, TLS)),
    smtp: Some(("mail.gmx.com", 587, STARTTLS)),
    note: Some(GMX_NOTE),
    oauth: false,
};

const WEBDE: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.web.de", 993, TLS)),
    pop3: Some(("pop3.web.de", 995, TLS)),
    smtp: Some(("smtp.web.de", 587, STARTTLS)),
    note: Some("Enable \"POP3/IMAP access\" in your WEB.DE mail settings first, otherwise login will be refused."),
    oauth: false,
};

const PROTON: Preset = Preset {
    provider: Provider::Proton,
    imap: None,
    pop3: None,
    smtp: None,
    note: Some("Proton Mail only offers IMAP/SMTP through Proton Mail Bridge, an app that runs on your own computer. WireShock connects from the cloud and cannot reach Bridge, so Proton accounts are not supported."),
    oauth: false,
};

const TUTA: Preset = Preset {
    provider: Provider::Other,
    imap: None,
    pop3: None,
    smtp: None,
    note: Some("Tuta (Tutanota) does not support IMAP, POP3 or SMTP, so it cannot be added to WireShock."),
    oauth: false,
};

const YANDEX: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.yandex.com", 993, TLS)),
    pop3: Some(("pop.yandex.com", 995, TLS)),
    smtp: Some(("smtp.yandex.com", 465, TLS)),
    note: Some("Enable IMAP in Yandex Mail settings (Email clients) and use an app password from Yandex ID → Security."),
    oauth: false,
};

const MAILRU: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.mail.ru", 993, TLS)),
    pop3: Some(("pop.mail.ru", 995, TLS)),
    smtp: Some(("smtp.mail.ru", 465, TLS)),
    note: Some("Mail.ru requires a password for external apps: Settings → Security → Passwords for external applications."),
    oauth: false,
};

const COMCAST: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.comcast.net", 993, TLS)),
    pop3: Some(("mail.comcast.net", 995, TLS)),
    smtp: Some(("smtp.comcast.net", 587, STARTTLS)),
    note: Some("Make sure third-party email access is turned on in your Xfinity email security settings."),
    oauth: false,
};

const ATT: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.mail.att.net", 993, TLS)),
    pop3: Some(("inbound.att.net", 995, TLS)),
    smtp: Some(("smtp.mail.att.net", 465, TLS)),
    note: Some("AT&T requires a Secure Mail Key instead of your password: myAT&T → Profile → Sign-in info → Secure mail key."),
    oauth: false,
};

const TONLINE: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("secureimap.t-online.de", 993, TLS)),
    pop3: Some(("securepop.t-online.de", 995, TLS)),
    smtp: Some(("securesmtp.t-online.de", 465, TLS)),
    note: Some("Use your separate e-mail password (\"E-Mail-Passwort\" set in the Telekom E-Mail Center), not your Telekom login password."),
    oauth: false,
};

const ORANGE: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.orange.fr", 993, TLS)),
    pop3: Some(("pop.orange.fr", 995, TLS)),
    smtp: Some(("smtp.orange.fr", 465, TLS)),
    note: None,
    oauth: false,
};

const FREE: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.free.fr", 993, TLS)),
    pop3: Some(("pop.free.fr", 995, TLS)),
    smtp: Some(("smtp.free.fr", 465, TLS)),
    note: None,
    oauth: false,
};

const LIBERO: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imapmail.libero.it", 993, TLS)),
    pop3: Some(("popmail.libero.it", 995, TLS)),
    smtp: Some(("smtpmail.libero.it", 465, TLS)),
    note: None,
    oauth: false,
};

const SEZNAM: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.seznam.cz", 993, TLS)),
    pop3: Some(("pop3.seznam.cz", 995, TLS)),
    smtp: Some(("smtp.seznam.cz", 465, TLS)),
    note: None,
    oauth: false,
};

const QQ: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.qq.com", 993, TLS)),
    pop3: Some(("pop.qq.com", 995, TLS)),
    smtp: Some(("smtp.qq.com", 465, TLS)),
    note: Some("Enable IMAP/SMTP in QQ Mail settings (Accounts) and log in with the generated authorization code, not your QQ password."),
    oauth: false,
};

const NETEASE_NOTE: &str = "Enable IMAP/SMTP in the mailbox settings and log in with the client authorization code (授权码), not your account password.";

const NETEASE_163: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.163.com", 993, TLS)),
    pop3: Some(("pop.163.com", 995, TLS)),
    smtp: Some(("smtp.163.com", 465, TLS)),
    note: Some(NETEASE_NOTE),
    oauth: false,
};

const NETEASE_126: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.126.com", 993, TLS)),
    pop3: Some(("pop.126.com", 995, TLS)),
    smtp: Some(("smtp.126.com", 465, TLS)),
    note: Some(NETEASE_NOTE),
    oauth: false,
};

const NAVER: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.naver.com", 993, TLS)),
    pop3: Some(("pop.naver.com", 995, TLS)),
    smtp: Some(("smtp.naver.com", 465, TLS)),
    note: Some("Enable IMAP/SMTP in Naver Mail settings. With 2-step verification, use an application password."),
    oauth: false,
};

const REDIFF: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.rediffmail.com", 993, TLS)),
    pop3: Some(("pop.rediffmail.com", 995, TLS)),
    smtp: Some(("smtp.rediffmail.com", 465, TLS)),
    note: None,
    oauth: false,
};

const MAILBOX_ORG: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.mailbox.org", 993, TLS)),
    pop3: Some(("pop3.mailbox.org", 995, TLS)),
    smtp: Some(("smtp.mailbox.org", 465, TLS)),
    note: None,
    oauth: false,
};

const POSTEO: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("posteo.de", 993, TLS)),
    pop3: Some(("posteo.de", 995, TLS)),
    smtp: Some(("posteo.de", 465, TLS)),
    note: None,
    oauth: false,
};

const GODADDY: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("imap.secureserver.net", 993, TLS)),
    pop3: Some(("pop.secureserver.net", 995, TLS)),
    smtp: Some(("smtpout.secureserver.net", 465, TLS)),
    note: None,
    oauth: false,
};

const RACKSPACE: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("secure.emailsrvr.com", 993, TLS)),
    pop3: Some(("secure.emailsrvr.com", 995, TLS)),
    smtp: Some(("secure.emailsrvr.com", 465, TLS)),
    note: None,
    oauth: false,
};

const OVH: Preset = Preset {
    provider: Provider::Other,
    imap: Some(("ssl0.ovh.net", 993, TLS)),
    pop3: Some(("ssl0.ovh.net", 995, TLS)),
    smtp: Some(("ssl0.ovh.net", 465, TLS)),
    note: None,
    oauth: false,
};

/// Split an address into (local part, lower-cased domain). Uses the last
/// `@`; trims whitespace, angle brackets and a trailing dot on the domain.
fn split_email(email: &str) -> (&str, String) {
    let e = email.trim().trim_start_matches('<').trim_end_matches('>');
    match e.rfind('@') {
        Some(i) => (&e[..i], e[i + 1..].trim().trim_end_matches('.').to_ascii_lowercase()),
        None => ("", e.trim_end_matches('.').to_ascii_lowercase()),
    }
}

/// `domain` is `<base>.<tld>` where tld is one or two short labels
/// (yahoo.fr, yahoo.co.uk, yahoo.com.br).
fn family(domain: &str, base: &str) -> bool {
    match domain.strip_prefix(base).and_then(|r| r.strip_prefix('.')) {
        Some(rest) => {
            let labels: Vec<&str> = rest.split('.').collect();
            !rest.is_empty()
                && labels.len() <= 2
                && labels.iter().all(|l| !l.is_empty() && l.len() <= 4 && l.bytes().all(|b| b.is_ascii_alphabetic()))
        }
        None => false,
    }
}

fn preset_for_domain(d: &str) -> Option<&'static Preset> {
    let p = match d {
        "gmail.com" | "googlemail.com" => &GMAIL,
        "msn.com" | "passport.com" | "windowslive.com" | "outlook.office365.com" => &OUTLOOK,
        "ymail.com" | "rocketmail.com" => &YAHOO,
        "icloud.com" | "me.com" | "mac.com" => &ICLOUD,
        "messagingengine.com" | "sent.com" | "fastem.com" | "imap.cc" | "mailbolt.com"
        | "fastmail.fm" => &FASTMAIL,
        "zoho.com" | "zohomail.com" => &ZOHO_COM,
        "zoho.eu" | "zohomail.eu" => &ZOHO_EU,
        "zoho.in" | "zohomail.in" => &ZOHO_IN,
        "zoho.com.au" | "zohomail.com.au" => &ZOHO_AU,
        "aol.com" | "aim.com" | "love.com" | "ygm.com" | "games.com" | "wow.com" => &AOL,
        "verizon.net" => &VERIZON,
        "gmx.net" | "gmx.de" | "gmx.at" | "gmx.ch" | "gmx.li" => &GMX_NET,
        "web.de" => &WEBDE,
        "proton.me" | "protonmail.com" | "protonmail.ch" | "pm.me" => &PROTON,
        "tuta.com" | "tuta.io" | "tutanota.com" | "tutanota.de" | "tutamail.com" | "keemail.me" => &TUTA,
        "ya.ru" | "narod.ru" => &YANDEX,
        "mail.ru" | "inbox.ru" | "list.ru" | "bk.ru" | "internet.ru" => &MAILRU,
        "comcast.net" => &COMCAST,
        "att.net" | "sbcglobal.net" | "bellsouth.net" | "pacbell.net" | "flash.net" | "swbell.net"
        | "ameritech.net" | "prodigy.net" | "nvbell.net" | "snet.net" | "wans.net" => &ATT,
        "t-online.de" | "magenta.de" => &TONLINE,
        "orange.fr" | "wanadoo.fr" => &ORANGE,
        "free.fr" => &FREE,
        "libero.it" | "iol.it" | "inwind.it" | "blu.it" => &LIBERO,
        "seznam.cz" | "email.cz" | "post.cz" | "spoluzaci.cz" => &SEZNAM,
        "qq.com" | "foxmail.com" | "vip.qq.com" => &QQ,
        "163.com" => &NETEASE_163,
        "126.com" => &NETEASE_126,
        "naver.com" => &NAVER,
        "rediffmail.com" => &REDIFF,
        "mailbox.org" => &MAILBOX_ORG,
        _ => {
            if family(d, "outlook") || family(d, "hotmail") || family(d, "live") {
                &OUTLOOK
            } else if family(d, "yahoo") {
                &YAHOO
            } else if family(d, "fastmail") {
                &FASTMAIL
            } else if family(d, "aol") {
                &AOL
            } else if family(d, "gmx") {
                &GMX_COM
            } else if family(d, "yandex") {
                &YANDEX
            } else if family(d, "posteo") {
                &POSTEO
            } else {
                return None;
            }
        }
    };
    Some(p)
}

/// Built-in presets for major providers by email domain (gmail.com,
/// googlemail.com, outlook.com, hotmail.*, live.*, msn.com, yahoo.*,
/// icloud.com, me.com, mac.com, fastmail.*, zoho.*, aol.com, gmx.*,
/// proton.me (Bridge note), yandex.*, mail.ru…).
pub fn preset_for_email(email: &str) -> Option<AutoConfig> {
    let (_, domain) = split_email(email);
    if domain.is_empty() {
        return None;
    }
    preset_for_domain(&domain).map(|p| p.to_config(email))
}

/// `host` equals `suffix` or ends with `.suffix`.
fn host_is(host: &str, suffix: &str) -> bool {
    host == suffix || (host.len() > suffix.len() && host.ends_with(suffix) && host.as_bytes()[host.len() - suffix.len() - 1] == b'.')
}

/// Map an MX host (e.g. "aspmx.l.google.com", "*.mail.protection.outlook.com",
/// "*.zoho.com", "*.messagingengine.com") to a provider preset — handles
/// custom domains hosted at Google Workspace / Microsoft 365 / Fastmail / Zoho.
pub fn preset_for_mx(email: &str, mx_host: &str) -> Option<AutoConfig> {
    let h = mx_host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return None;
    }
    let p: &Preset = if host_is(&h, "google.com") || host_is(&h, "googlemail.com") {
        &GMAIL
    } else if host_is(&h, "outlook.com") || host_is(&h, "hotmail.com") || host_is(&h, "office365.us") {
        // *.mail.protection.outlook.com (M365 tenants) and the consumer
        // *.olc.protection.outlook.com / mx*.hotmail.com MX hosts.
        if h.contains(".olc.") || host_is(&h, "hotmail.com") {
            &OUTLOOK
        } else {
            &M365
        }
    } else if host_is(&h, "messagingengine.com") || host_is(&h, "fastmail.com") {
        &FASTMAIL
    } else if host_is(&h, "zoho.eu") || host_is(&h, "zohomail.eu") {
        &ZOHO_EU
    } else if host_is(&h, "zoho.in") || host_is(&h, "zohomail.in") {
        &ZOHO_IN
    } else if host_is(&h, "zoho.com.au") || host_is(&h, "zohomail.com.au") {
        &ZOHO_AU
    } else if host_is(&h, "zoho.com") || host_is(&h, "zohomail.com") {
        &ZOHO_COM
    } else if host_is(&h, "yahoodns.net") {
        &YAHOO
    } else if host_is(&h, "icloud.com") || host_is(&h, "me.com") {
        &ICLOUD
    } else if host_is(&h, "yandex.net") || host_is(&h, "yandex.ru") {
        &YANDEX
    } else if host_is(&h, "mail.ru") {
        &MAILRU
    } else if host_is(&h, "gmx.net") || host_is(&h, "gmx.de") {
        &GMX_NET
    } else if host_is(&h, "gmx.com") {
        &GMX_COM
    } else if host_is(&h, "web.de") {
        &WEBDE
    } else if host_is(&h, "protonmail.ch") || host_is(&h, "proton.me") {
        &PROTON
    } else if host_is(&h, "aol.com") {
        &AOL
    } else if host_is(&h, "mailbox.org") {
        &MAILBOX_ORG
    } else if host_is(&h, "secureserver.net") {
        &GODADDY
    } else if host_is(&h, "emailsrvr.com") {
        &RACKSPACE
    } else if host_is(&h, "ovh.net") {
        &OVH
    } else if host_is(&h, "tutanota.de") {
        &TUTA
    } else {
        return None;
    };
    Some(p.to_config(email))
}

// ---------------------------------------------------------------------------
// Tiny tolerant XML scanner (enough for clientConfig v1.1)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Element {
    /// Local name (namespace prefix stripped), as written.
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Element>,
    text: String,
}

impl Element {
    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.is(name))
    }
    fn child_text(&self, name: &str) -> Option<&str> {
        self.child(name).map(|c| c.text.trim()).filter(|t| !t.is_empty())
    }
    /// Depth-first search for all descendants with `name`.
    fn descendants<'a>(&'a self, name: &str, out: &mut Vec<&'a Element>) {
        for c in &self.children {
            if c.is(name) {
                out.push(c);
            }
            c.descendants(name, out);
        }
    }
}

fn local_name(s: &str) -> String {
    match s.rfind(':') {
        Some(i) => s[i + 1..].to_string(),
        None => s.to_string(),
    }
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after.find(';').filter(|&e| e <= 10);
        let decoded = end.and_then(|e| {
            let ent = &after[..e];
            let c = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => {
                    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else if let Some(dec) = ent.strip_prefix('#') {
                        dec.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            };
            c.map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let ks = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        if ks == i {
            i += 1;
            continue;
        }
        let key = local_name(&s[ks..i]);
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vs = i + 1;
                let ve = b[vs..].iter().position(|&c| c == q).map_or(b.len(), |p| vs + p);
                attrs.push((key, decode_entities(&s[vs..ve])));
                i = ve + 1;
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                attrs.push((key, decode_entities(&s[vs..i])));
            }
        } else {
            attrs.push((key, String::new()));
        }
    }
    attrs
}

/// Parse an XML document into a synthetic root element. Never fails:
/// unclosed elements are closed at end of input, stray close tags are
/// ignored, mismatched close tags close up to the matching open element.
fn parse_xml(xml: &str) -> Element {
    let mut stack: Vec<Element> = vec![Element { name: "#root".into(), ..Default::default() }];
    let mut rest = xml;
    fn close_top(stack: &mut Vec<Element>) {
        if stack.len() > 1 {
            let el = stack.pop().unwrap_or_default();
            if let Some(parent) = stack.last_mut() {
                parent.children.push(el);
            }
        }
    }
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&decode_entities(rest));
            }
            break;
        };
        if lt > 0 {
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&decode_entities(&rest[..lt]));
            }
        }
        rest = &rest[lt..];
        if let Some(r) = rest.strip_prefix("<!--") {
            rest = r.find("-->").map_or("", |e| &r[e + 3..]);
        } else if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let e = r.find("]]>").unwrap_or(r.len());
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&r[..e]);
            }
            rest = r.get(e + 3..).unwrap_or("");
        } else if rest.starts_with("<?") {
            rest = rest.find("?>").map_or("", |e| &rest[e + 2..]);
        } else if rest.starts_with("<!") {
            // DOCTYPE (internal subsets with nested '>' are not expected here).
            rest = rest.find('>').map_or("", |e| &rest[e + 1..]);
        } else if let Some(r) = rest.strip_prefix("</") {
            let e = r.find('>').unwrap_or(r.len());
            let name = local_name(r[..e].trim());
            if let Some(pos) = stack.iter().rposition(|el| el.name.eq_ignore_ascii_case(&name)) {
                if pos > 0 {
                    while stack.len() > pos {
                        close_top(&mut stack);
                    }
                }
            }
            rest = r.get(e + 1..).unwrap_or("");
        } else {
            let r = &rest[1..];
            // Find the end of the tag, honouring quoted attribute values.
            let bytes = r.as_bytes();
            let mut i = 0;
            let mut quote: Option<u8> = None;
            while i < bytes.len() {
                match (quote, bytes[i]) {
                    (Some(q), c) if c == q => quote = None,
                    (None, b'"') | (None, b'\'') => quote = Some(bytes[i]),
                    (None, b'>') => break,
                    _ => {}
                }
                i += 1;
            }
            let tag = &r[..i];
            rest = r.get(i + 1..).unwrap_or("");
            let self_closing = tag.trim_end().ends_with('/');
            let tag = tag.trim_end().trim_end_matches('/');
            let name_end = tag.find(|c: char| c.is_ascii_whitespace()).unwrap_or(tag.len());
            let name = local_name(&tag[..name_end]);
            if name.is_empty() {
                // A literal '<' in text; keep it.
                if let Some(top) = stack.last_mut() {
                    top.text.push('<');
                }
                continue;
            }
            let el = Element { name, attrs: parse_attrs(&tag[name_end..]), ..Default::default() };
            if self_closing {
                if let Some(top) = stack.last_mut() {
                    top.children.push(el);
                }
            } else {
                stack.push(el);
            }
        }
    }
    while stack.len() > 1 {
        close_top(&mut stack);
    }
    stack.pop().unwrap_or_default()
}

// ---------------------------------------------------------------------------
// ISPDB
// ---------------------------------------------------------------------------

fn substitute(template: &str, email: &str, local: &str, domain: &str) -> String {
    template
        .replace("%EMAILADDRESS%", email)
        .replace("%EMAILLOCALPART%", local)
        .replace("%EMAILDOMAIN%", domain)
}

struct IspServer {
    host: String,
    port: u16,
    security: Security,
    username: Option<String>,
}

fn parse_security(s: Option<&str>) -> Security {
    match s.map(|s| s.trim().to_ascii_uppercase()).as_deref() {
        Some("SSL") | Some("TLS") => Security::Tls,
        Some("STARTTLS") => Security::Starttls,
        _ => Security::None,
    }
}

fn default_port(kind: &str, sec: Security) -> u16 {
    match (kind, sec) {
        ("imap", Security::Tls) => 993,
        ("imap", _) => 143,
        ("pop3", Security::Tls) => 995,
        ("pop3", _) => 110,
        ("smtp", Security::Tls) => 465,
        ("smtp", _) => 587,
        _ => 0,
    }
}

/// Pick the best server of `kind`: first SSL/TLS, else first STARTTLS,
/// else first plain.
fn pick(servers: &[&Element], kind: &str, email: &str, local: &str, domain: &str) -> Option<IspServer> {
    let mut cands: Vec<IspServer> = Vec::new();
    for s in servers {
        if !s.attr("type").is_some_and(|t| t.trim().eq_ignore_ascii_case(kind)) {
            continue;
        }
        let Some(host) = s.child_text("hostname") else { continue };
        let host = substitute(host, email, local, domain).trim().to_ascii_lowercase();
        if host.is_empty() {
            continue;
        }
        let security = parse_security(s.child_text("socketType"));
        let port = s
            .child_text("port")
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|&p| p != 0)
            .unwrap_or_else(|| default_port(kind, security));
        let username = s
            .child_text("username")
            .map(|u| substitute(u, email, local, domain));
        cands.push(IspServer { host, port, security, username });
    }
    let idx = cands
        .iter()
        .position(|c| c.security == Security::Tls)
        .or_else(|| cands.iter().position(|c| c.security == Security::Starttls))
        .or(if cands.is_empty() { None } else { Some(0) })?;
    Some(cands.swap_remove(idx))
}

/// Best-effort provider detection from ISPDB id / hostnames.
fn detect_provider(hints: &[&str]) -> Provider {
    let has = |needles: &[&str]| {
        hints
            .iter()
            .any(|h| needles.iter().any(|n| h.to_ascii_lowercase().contains(n)))
    };
    if has(&["gmail", "googlemail", "google.com"]) {
        Provider::Gmail
    } else if has(&["office365", "outlook", "hotmail"]) {
        Provider::Outlook
    } else if has(&["yahoo"]) {
        Provider::Yahoo
    } else if has(&["mail.me.com", "icloud"]) {
        Provider::Icloud
    } else if has(&["fastmail", "messagingengine"]) {
        Provider::Fastmail
    } else if has(&["zoho"]) {
        Provider::Zoho
    } else if has(&["aol.com"]) {
        Provider::Aol
    } else if has(&["gmx"]) {
        Provider::Gmx
    } else if has(&["proton"]) {
        Provider::Proton
    } else {
        Provider::Other
    }
}

/// Parse a Thunderbird autoconfig (clientConfig v1.1) XML document.
/// Substitutes %EMAILADDRESS%, %EMAILLOCALPART%, %EMAILDOMAIN%.
pub fn parse_ispdb(xml: &str, email: &str) -> Option<AutoConfig> {
    let email_t = email.trim();
    let (local, domain) = split_email(email_t);
    let root = parse_xml(xml);

    let mut providers = Vec::new();
    root.descendants("emailProvider", &mut providers);
    let provider_el = providers.first().copied();
    let scope = provider_el.unwrap_or(&root);

    let mut incoming = Vec::new();
    scope.descendants("incomingServer", &mut incoming);
    let mut outgoing = Vec::new();
    scope.descendants("outgoingServer", &mut outgoing);

    let imap = pick(&incoming, "imap", email_t, local, &domain);
    let pop3 = pick(&incoming, "pop3", email_t, local, &domain);
    let smtp = pick(&outgoing, "smtp", email_t, local, &domain);
    if imap.is_none() && pop3.is_none() {
        return None;
    }

    let username = imap
        .as_ref()
        .or(pop3.as_ref())
        .and_then(|s| s.username.clone())
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| email_t.to_string());

    let mut hints: Vec<&str> = Vec::new();
    if let Some(id) = provider_el.and_then(|p| p.attr("id")) {
        hints.push(id);
    }
    for s in [&imap, &pop3, &smtp].into_iter().flatten() {
        hints.push(&s.host);
    }
    let provider = detect_provider(&hints);

    // Onboarding hint: <enable><instruction lang="en">…</instruction></enable>,
    // preferring English.
    let mut enables = Vec::new();
    scope.descendants("enable", &mut enables);
    let mut instructions: Vec<&Element> = Vec::new();
    for e in &enables {
        e.descendants("instruction", &mut instructions);
    }
    let note = instructions
        .iter()
        .find(|i| i.attr("lang").is_some_and(|l| l.to_ascii_lowercase().starts_with("en")))
        .or(instructions.first())
        .map(|i| i.text.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|t| !t.is_empty());

    let conv = |s: Option<IspServer>| s.map(|s| ServerConfig { host: s.host, port: s.port, security: s.security });
    Some(AutoConfig {
        provider,
        imap: conv(imap),
        pop3: conv(pop3),
        smtp: conv(smtp),
        username,
        note,
        oauth_available: provider == Provider::Gmail,
    })
}

/// Last resort: imap.<domain>:993 TLS, pop.<domain>:995, smtp.<domain>:465/587.
///
/// SMTP is guessed as implicit TLS on 465 (RFC 8314 recommends implicit TLS
/// for submission and it avoids a STARTTLS round-trip/downgrade); users on
/// servers that only offer 587 STARTTLS can switch in the advanced settings.
pub fn guess_for_domain(email: &str) -> AutoConfig {
    let (_, domain) = split_email(email);
    let domain: String = domain
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        .collect();
    let domain = domain.trim_matches('.');
    let srv = |prefix: &str, port: u16| {
        if domain.is_empty() {
            None
        } else {
            Some(ServerConfig { host: format!("{prefix}.{domain}"), port, security: Security::Tls })
        }
    };
    AutoConfig {
        provider: Provider::Other,
        imap: srv("imap", 993),
        pop3: srv("pop", 995),
        smtp: srv("smtp", 465),
        username: email.trim().to_string(),
        note: Some(
            "These settings were guessed from your domain — please verify them with your email provider.".to_string(),
        ),
        oauth_available: false,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn host(s: &Option<ServerConfig>) -> (&str, u16, Security) {
        let s = s.as_ref().expect("server");
        (s.host.as_str(), s.port, s.security)
    }

    #[test]
    fn gmail_and_googlemail() {
        for e in ["john@gmail.com", "John@GMail.COM", "  x@googlemail.com ", "x@gmail.com."] {
            let c = preset_for_email(e).unwrap();
            assert_eq!(c.provider, Provider::Gmail);
            assert!(c.oauth_available);
            assert_eq!(host(&c.imap), ("imap.gmail.com", 993, Security::Tls));
            assert_eq!(host(&c.pop3), ("pop.gmail.com", 995, Security::Tls));
            assert_eq!(host(&c.smtp), ("smtp.gmail.com", 465, Security::Tls));
            assert_eq!(c.username, e.trim());
            assert!(c.note.unwrap().contains("2-Step"));
        }
    }

    #[test]
    fn outlook_family() {
        for d in ["outlook.com", "hotmail.com", "hotmail.co.uk", "live.com", "live.fr", "msn.com", "outlook.de", "passport.com", "hotmail.com.br"] {
            let c = preset_for_email(&format!("a@{d}")).unwrap_or_else(|| panic!("{d}"));
            assert_eq!(c.provider, Provider::Outlook, "{d}");
            assert_eq!(host(&c.imap), ("outlook.office365.com", 993, Security::Tls));
            assert_eq!(host(&c.smtp), ("smtp-mail.outlook.com", 587, Security::Starttls));
            assert!(!c.oauth_available);
            assert!(c.note.unwrap().contains("basic auth"));
        }
        // Not a family match: too many labels / a different site.
        assert!(preset_for_email("a@live.example.co.uk").is_none());
        assert!(preset_for_email("a@outlookfoo.com").is_none());
        assert!(preset_for_email("a@mylive.com").is_none());
    }

    #[test]
    fn yahoo_family() {
        for d in ["yahoo.com", "yahoo.co.uk", "yahoo.fr", "yahoo.com.br", "ymail.com", "rocketmail.com"] {
            let c = preset_for_email(&format!("a@{d}")).unwrap();
            assert_eq!(c.provider, Provider::Yahoo, "{d}");
            assert_eq!(host(&c.imap), ("imap.mail.yahoo.com", 993, Security::Tls));
            assert_eq!(host(&c.smtp), ("smtp.mail.yahoo.com", 465, Security::Tls));
            assert!(c.note.unwrap().contains("app password"));
        }
    }

    #[test]
    fn icloud() {
        for d in ["icloud.com", "me.com", "mac.com"] {
            let c = preset_for_email(&format!("a@{d}")).unwrap();
            assert_eq!(c.provider, Provider::Icloud);
            assert_eq!(host(&c.imap), ("imap.mail.me.com", 993, Security::Tls));
            assert_eq!(host(&c.smtp), ("smtp.mail.me.com", 587, Security::Starttls));
            assert!(c.pop3.is_none());
            assert!(c.note.unwrap().contains("app-specific"));
        }
    }

    #[test]
    fn misc_presets() {
        let cases: &[(&str, Provider, &str)] = &[
            ("fastmail.com", Provider::Fastmail, "imap.fastmail.com"),
            ("fastmail.fm", Provider::Fastmail, "imap.fastmail.com"),
            ("sent.com", Provider::Fastmail, "imap.fastmail.com"),
            ("zoho.com", Provider::Zoho, "imap.zoho.com"),
            ("zohomail.eu", Provider::Zoho, "imap.zoho.eu"),
            ("zoho.in", Provider::Zoho, "imap.zoho.in"),
            ("aol.com", Provider::Aol, "imap.aol.com"),
            ("aim.com", Provider::Aol, "imap.aol.com"),
            ("aol.co.uk", Provider::Aol, "imap.aol.com"),
            ("verizon.net", Provider::Aol, "imap.aol.com"),
            ("gmx.de", Provider::Gmx, "imap.gmx.net"),
            ("gmx.net", Provider::Gmx, "imap.gmx.net"),
            ("gmx.com", Provider::Gmx, "imap.gmx.com"),
            ("gmx.co.uk", Provider::Gmx, "imap.gmx.com"),
            ("web.de", Provider::Other, "imap.web.de"),
            ("yandex.ru", Provider::Other, "imap.yandex.com"),
            ("yandex.com", Provider::Other, "imap.yandex.com"),
            ("ya.ru", Provider::Other, "imap.yandex.com"),
            ("mail.ru", Provider::Other, "imap.mail.ru"),
            ("bk.ru", Provider::Other, "imap.mail.ru"),
            ("comcast.net", Provider::Other, "imap.comcast.net"),
            ("sbcglobal.net", Provider::Other, "imap.mail.att.net"),
            ("att.net", Provider::Other, "imap.mail.att.net"),
            ("t-online.de", Provider::Other, "secureimap.t-online.de"),
            ("orange.fr", Provider::Other, "imap.orange.fr"),
            ("free.fr", Provider::Other, "imap.free.fr"),
            ("libero.it", Provider::Other, "imapmail.libero.it"),
            ("seznam.cz", Provider::Other, "imap.seznam.cz"),
            ("qq.com", Provider::Other, "imap.qq.com"),
            ("163.com", Provider::Other, "imap.163.com"),
            ("naver.com", Provider::Other, "imap.naver.com"),
            ("rediffmail.com", Provider::Other, "imap.rediffmail.com"),
            ("mailbox.org", Provider::Other, "imap.mailbox.org"),
            ("posteo.de", Provider::Other, "posteo.de"),
        ];
        for (d, p, imap) in cases {
            let c = preset_for_email(&format!("someone@{d}")).unwrap_or_else(|| panic!("{d}"));
            assert_eq!(c.provider, *p, "{d}");
            assert_eq!(c.imap.as_ref().unwrap().host, *imap, "{d}");
            assert_eq!(c.imap.as_ref().unwrap().port, 993, "{d}");
            assert!(c.smtp.is_some(), "{d}");
            assert_eq!(c.username, format!("someone@{d}"));
        }
    }

    #[test]
    fn unsupported_providers_have_notes() {
        for d in ["proton.me", "protonmail.com", "pm.me"] {
            let c = preset_for_email(&format!("a@{d}")).unwrap();
            assert_eq!(c.provider, Provider::Proton);
            assert!(c.imap.is_none() && c.smtp.is_none() && c.pop3.is_none());
            assert!(c.note.unwrap().contains("Bridge"));
        }
        let c = preset_for_email("a@tutanota.com").unwrap();
        assert!(c.imap.is_none());
        assert!(c.note.unwrap().contains("IMAP"));
    }

    #[test]
    fn unknown_or_malformed() {
        assert!(preset_for_email("a@example.com").is_none());
        assert!(preset_for_email("").is_none());
        assert!(preset_for_email("@").is_none());
        assert!(preset_for_email("no-at-sign").is_none());
        // Uses the last '@'.
        assert_eq!(preset_for_email("\"a@b\"@gmail.com").unwrap().provider, Provider::Gmail);
    }

    #[test]
    fn mx_mapping() {
        let e = "boss@acme.io";
        let g = preset_for_mx(e, "ASPMX.L.GOOGLE.COM.").unwrap();
        assert_eq!(g.provider, Provider::Gmail);
        assert!(g.oauth_available);
        assert_eq!(g.username, e);
        assert_eq!(preset_for_mx(e, "alt1.aspmx.l.google.com").unwrap().provider, Provider::Gmail);
        assert_eq!(preset_for_mx(e, "smtp.google.com").unwrap().provider, Provider::Gmail);

        let m = preset_for_mx(e, "acme-io.mail.protection.outlook.com").unwrap();
        assert_eq!(m.provider, Provider::Outlook);
        assert_eq!(host(&m.smtp), ("smtp.office365.com", 587, Security::Starttls));
        assert!(m.note.unwrap().contains("Microsoft 365"));

        assert_eq!(preset_for_mx(e, "in1-smtp.messagingengine.com").unwrap().provider, Provider::Fastmail);
        assert_eq!(host(&preset_for_mx(e, "mx.zoho.eu").unwrap().imap).0, "imap.zoho.eu");
        assert_eq!(host(&preset_for_mx(e, "mx2.zoho.com").unwrap().imap).0, "imap.zoho.com");
        assert_eq!(preset_for_mx(e, "mta5.am0.yahoodns.net").unwrap().provider, Provider::Yahoo);
        assert_eq!(preset_for_mx(e, "mx01.mail.icloud.com").unwrap().provider, Provider::Icloud);
        assert_eq!(host(&preset_for_mx(e, "mx.yandex.net").unwrap().imap).0, "imap.yandex.com");
        assert_eq!(host(&preset_for_mx(e, "mxs.mail.ru").unwrap().imap).0, "imap.mail.ru");
        assert_eq!(preset_for_mx(e, "mx00.gmx.net").unwrap().provider, Provider::Gmx);
        assert_eq!(preset_for_mx(e, "mail.protonmail.ch").unwrap().provider, Provider::Proton);
        assert_eq!(host(&preset_for_mx(e, "mx1.emailsrvr.com").unwrap().imap).0, "secure.emailsrvr.com");
        assert!(preset_for_mx(e, "mx.example.com").is_none());
        assert!(preset_for_mx(e, "notgoogle.com").is_none());
        assert!(preset_for_mx(e, "").is_none());
    }

    #[test]
    fn guess() {
        let c = guess_for_domain("me@Example.ORG");
        assert_eq!(c.provider, Provider::Other);
        assert_eq!(host(&c.imap), ("imap.example.org", 993, Security::Tls));
        assert_eq!(host(&c.pop3), ("pop.example.org", 995, Security::Tls));
        assert_eq!(host(&c.smtp), ("smtp.example.org", 465, Security::Tls));
        assert_eq!(c.username, "me@Example.ORG");
        assert!(!c.oauth_available);
        assert!(c.note.unwrap().contains("guessed"));
        let bad = guess_for_domain("");
        assert!(bad.imap.is_none());
        let noat = guess_for_domain("example.net");
        assert_eq!(host(&noat.imap).0, "imap.example.net");
        let weird = guess_for_domain("a@ex ample/.com");
        assert_eq!(host(&weird.imap).0, "imap.example.com");
    }

    const TONLINE_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- t-online.de, sample from ISPDB -->
<clientConfig version="1.1">
  <emailProvider id="t-online.de">
    <domain>t-online.de</domain>
    <domain>magenta.de</domain>
    <displayName>T-Online</displayName>
    <displayShortName>T-Online</displayShortName>
    <incomingServer type="pop3">
      <hostname>securepop.t-online.de</hostname>
      <port>995</port>
      <socketType>SSL</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>password-cleartext</authentication>
    </incomingServer>
    <incomingServer type="imap">
      <hostname>imap.t-online.de</hostname>
      <port>143</port>
      <socketType>plain</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>password-cleartext</authentication>
    </incomingServer>
    <incomingServer type="imap">
      <hostname>secureimap.t-online.de</hostname>
      <port>993</port>
      <socketType>SSL</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>password-cleartext</authentication>
    </incomingServer>
    <outgoingServer type="smtp">
      <hostname>securesmtp.t-online.de</hostname>
      <port>587</port>
      <socketType>STARTTLS</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>password-cleartext</authentication>
    </outgoingServer>
    <outgoingServer type="smtp">
      <hostname>securesmtp.t-online.de</hostname>
      <port>465</port>
      <socketType>SSL</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>password-cleartext</authentication>
    </outgoingServer>
    <documentation url="https://www.telekom.de/hilfe/festnetz-internet-tv/e-mail">
      <descr lang="de">Allgemeine Beschreibung der Einstellungen</descr>
    </documentation>
  </emailProvider>
</clientConfig>"#;

    #[test]
    fn ispdb_tonline_prefers_ssl() {
        let c = parse_ispdb(TONLINE_XML, "Max@T-Online.de").unwrap();
        assert_eq!(c.provider, Provider::Other);
        assert_eq!(host(&c.imap), ("secureimap.t-online.de", 993, Security::Tls));
        assert_eq!(host(&c.pop3), ("securepop.t-online.de", 995, Security::Tls));
        assert_eq!(host(&c.smtp), ("securesmtp.t-online.de", 465, Security::Tls));
        assert_eq!(c.username, "Max@T-Online.de");
        assert!(!c.oauth_available);
    }

    const GMX_XML: &str = r#"<?xml version="1.0"?>
<clientConfig version='1.1'>
  <emailProvider id='gmx.net'>
    <domain>gmx.net</domain><domain>gmx.de</domain>
    <displayName>GMX Freemail</displayName>
    <incomingServer type='imap'>
      <hostname>imap.gmx.net</hostname><port>993</port>
      <socketType>SSL</socketType><username>%EMAILADDRESS%</username>
      <authentication>password-cleartext</authentication>
    </incomingServer>
    <outgoingServer type='smtp'>
      <hostname>mail.gmx.net</hostname><port>587</port>
      <socketType>STARTTLS</socketType><username>%EMAILADDRESS%</username>
      <authentication>password-cleartext</authentication>
    </outgoingServer>
    <enable visiturl="https://hilfe.gmx.net/pop-imap/einschalten.html">
      <instruction lang="de">Aktivieren Sie POP3/IMAP</instruction>
      <instruction lang="en">Enable  POP3/IMAP
        access in the GMX settings &amp; save.</instruction>
    </enable>
  </emailProvider>
</clientConfig>"#;

    #[test]
    fn ispdb_gmx_with_enable_note() {
        let c = parse_ispdb(GMX_XML, "x@gmx.de").unwrap();
        assert_eq!(c.provider, Provider::Gmx);
        assert_eq!(host(&c.imap), ("imap.gmx.net", 993, Security::Tls));
        assert!(c.pop3.is_none());
        assert_eq!(host(&c.smtp), ("mail.gmx.net", 587, Security::Starttls));
        assert_eq!(c.note.as_deref(), Some("Enable POP3/IMAP access in the GMX settings & save."));
    }

    const GOOGLE_XML: &str = r#"<clientConfig version="1.1">
  <emailProvider id="googlemail.com">
    <domain>gmail.com</domain>
    <incomingServer type="imap">
      <hostname>imap.gmail.com</hostname>
      <port>993</port>
      <socketType>SSL</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>OAuth2</authentication>
      <authentication>password-cleartext</authentication>
    </incomingServer>
    <outgoingServer type="smtp">
      <hostname>smtp.gmail.com</hostname>
      <port>465</port>
      <socketType>SSL</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>OAuth2</authentication>
    </outgoingServer>
  </emailProvider>
  <oAuth2>
    <issuer>accounts.google.com</issuer>
    <scope>https://mail.google.com/</scope>
  </oAuth2>
</clientConfig>"#;

    #[test]
    fn ispdb_google_oauth() {
        let c = parse_ispdb(GOOGLE_XML, "a@workspace.example").unwrap();
        assert_eq!(c.provider, Provider::Gmail);
        assert!(c.oauth_available);
        assert_eq!(host(&c.smtp), ("smtp.gmail.com", 465, Security::Tls));
    }

    #[test]
    fn ispdb_substitution_and_quirks() {
        // Namespaced tags, comments inside, CDATA, entities, local-part username,
        // domain-templated hostname, missing port, unclosed trailing elements.
        let xml = r#"<?xml version="1.0"?>
<!DOCTYPE clientConfig>
<cc:clientConfig xmlns:cc="urn:x">
 <cc:emailProvider id="%EMAILDOMAIN%">
  <cc:incomingServer type="IMAP">
    <!-- <hostname>wrong.example</hostname> -->
    <cc:hostname> mail.%EMAILDOMAIN% </cc:hostname>
    <cc:socketType>STARTTLS</cc:socketType>
    <cc:username><![CDATA[%EMAILLOCALPART%]]></cc:username>
  </cc:incomingServer>
  <cc:incomingServer type="pop3">
    <cc:hostname>pop&#46;%EMAILDOMAIN%</cc:hostname>
    <cc:port>110</cc:port>
    <cc:socketType>plain</cc:socketType>
  </cc:incomingServer>
  <cc:outgoingServer type="smtp">
    <cc:hostname>smtp.%EMAILDOMAIN%</cc:hostname>
    <cc:port>587</cc:port>
    <cc:socketType>STARTTLS"#;
        let c = parse_ispdb(xml, "jane.doe@corp.example").unwrap();
        assert_eq!(host(&c.imap), ("mail.corp.example", 143, Security::Starttls));
        assert_eq!(host(&c.pop3), ("pop.corp.example", 110, Security::None));
        assert_eq!(host(&c.smtp), ("smtp.corp.example", 587, Security::Starttls));
        assert_eq!(c.username, "jane.doe");
        assert_eq!(c.provider, Provider::Other);
    }

    #[test]
    fn ispdb_rejects_garbage() {
        assert!(parse_ispdb("", "a@b.c").is_none());
        assert!(parse_ispdb("<html><body>404 Not Found</body></html>", "a@b.c").is_none());
        assert!(parse_ispdb("<<<>>>&&&<clientConfig", "a@b.c").is_none());
        // Only SMTP: no incoming → None.
        let xml = r#"<clientConfig><emailProvider id="x"><outgoingServer type="smtp"><hostname>s</hostname></outgoingServer></emailProvider></clientConfig>"#;
        assert!(parse_ispdb(xml, "a@b.c").is_none());
        // Server without hostname is skipped.
        let xml = r#"<clientConfig><incomingServer type="imap"><port>993</port></incomingServer></clientConfig>"#;
        assert!(parse_ispdb(xml, "a@b.c").is_none());
    }

    #[test]
    fn ispdb_yahoo_sample() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<clientConfig version="1.1">
  <emailProvider id="yahoo.com">
    <domain>yahoo.com</domain>
    <displayName>Yahoo! Mail</displayName>
    <incomingServer type="imap">
      <hostname>imap.mail.yahoo.com</hostname>
      <port>993</port>
      <socketType>SSL</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>OAuth2</authentication>
      <authentication>password-cleartext</authentication>
    </incomingServer>
    <incomingServer type="pop3">
      <hostname>pop.mail.yahoo.com</hostname>
      <port>995</port>
      <socketType>SSL</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>password-cleartext</authentication>
      <pop3><leaveMessagesOnServer>true</leaveMessagesOnServer></pop3>
    </incomingServer>
    <outgoingServer type="smtp">
      <hostname>smtp.mail.yahoo.com</hostname>
      <port>465</port>
      <socketType>SSL</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>password-cleartext</authentication>
    </outgoingServer>
  </emailProvider>
</clientConfig>"#;
        let c = parse_ispdb(xml, "z@yahoo.com").unwrap();
        assert_eq!(c.provider, Provider::Yahoo);
        assert!(!c.oauth_available);
        assert_eq!(host(&c.pop3), ("pop.mail.yahoo.com", 995, Security::Tls));
    }

    #[test]
    fn entities() {
        assert_eq!(decode_entities("a &amp; b &lt;c&gt; &quot;&apos; &#65;&#x42; &bogus; &"), "a & b <c> \"' AB &bogus; &");
    }

    #[test]
    fn xml_attr_quotes_and_gt() {
        let root = parse_xml(r#"<a x="1>2" y='q"q' z=bare/><b>t</b>"#);
        let a = root.child("a").unwrap();
        assert_eq!(a.attr("x"), Some("1>2"));
        assert_eq!(a.attr("y"), Some("q\"q"));
        assert_eq!(a.attr("z"), Some("bare"));
        assert_eq!(root.child_text("b"), Some("t"));
    }
}
