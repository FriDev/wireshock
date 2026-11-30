//! `GET /api/autoconfig?email=` — presets → Mozilla ISPDB → provider
//! autoconfig host → MX (DNS-over-HTTPS) → guess.

use serde::Deserialize;
use wireshock_mail::autoconfig::{guess_for_domain, parse_ispdb, preset_for_email, preset_for_mx};
use wireshock_types::{AutoConfig, Provider};

use crate::env::Env;
use crate::error::{ApiErr, ApiResult};
use crate::http::{self, Request, Response};
use crate::platform::{HttpClient, HttpRequest};
use crate::util::{email_domain, is_plausible_email, url_encode};

const STEP_TIMEOUT_MS: u64 = 4_000;

const OUTLOOK_OAUTH_NOTE: &str = "Microsoft no longer accepts passwords for IMAP/SMTP. Connect with Microsoft sign-in using your own Entra app registration (see the setup guide).";

fn valid_domain(d: &str) -> bool {
    !d.is_empty()
        && d.len() <= 253
        && d.contains('.')
        && d.split('.').all(|l| {
            !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

async fn fetch_text(h: &dyn HttpClient, url: &str, accept: &str) -> Option<String> {
    let req = HttpRequest {
        method: ::http::Method::GET,
        url: url.to_string(),
        headers: vec![("Accept".into(), accept.into())],
        body: None,
        timeout_ms: STEP_TIMEOUT_MS,
    };
    match h.fetch(req).await {
        Ok(r) if r.status == 200 && r.body.len() < 512 * 1024 => String::from_utf8(r.body).ok(),
        _ => None,
    }
}

async fn ispdb(h: &dyn HttpClient, domain: &str, email: &str) -> Option<AutoConfig> {
    let xml = fetch_text(h, &format!("https://autoconfig.thunderbird.net/v1.1/{domain}"), "application/xml").await?;
    parse_ispdb(&xml, email)
}

async fn provider_autoconfig(h: &dyn HttpClient, domain: &str, email: &str) -> Option<AutoConfig> {
    let url = format!(
        "https://autoconfig.{domain}/mail/config-v1.1.xml?emailaddress={}",
        url_encode(email)
    );
    let xml = fetch_text(h, &url, "application/xml").await?;
    parse_ispdb(&xml, email)
}

/// MX hosts ordered by preference, via Cloudflare DNS-over-HTTPS (JSON API).
pub async fn mx_hosts(h: &dyn HttpClient, domain: &str) -> Vec<String> {
    #[derive(Deserialize)]
    struct Answer {
        #[serde(rename = "type")]
        typ: u16,
        data: String,
    }
    #[derive(Deserialize)]
    struct DohResponse {
        #[serde(rename = "Answer", default)]
        answer: Vec<Answer>,
    }
    let url = format!("https://cloudflare-dns.com/dns-query?name={}&type=MX", url_encode(domain));
    let Some(text) = fetch_text(h, &url, "application/dns-json").await else {
        return vec![];
    };
    let Ok(resp) = serde_json::from_str::<DohResponse>(&text) else {
        return vec![];
    };
    let mut mx: Vec<(u32, String)> = resp
        .answer
        .into_iter()
        .filter(|a| a.typ == 15)
        .filter_map(|a| {
            let mut it = a.data.split_whitespace();
            let pref = it.next()?.parse().ok()?;
            let host = it.next()?.trim_end_matches('.').to_lowercase();
            (!host.is_empty()).then_some((pref, host))
        })
        .collect();
    mx.sort();
    mx.into_iter().map(|(_, h)| h).collect()
}

/// Registrable-ish base of an MX host ("mx1.mail.example.co.uk" → "example.co.uk").
fn base_domain(host: &str) -> String {
    let labels: Vec<&str> = host.split('.').collect();
    let n = labels.len();
    if n <= 2 {
        return host.to_string();
    }
    let second = labels[n - 2];
    let take = if second.len() <= 3 && labels[n - 1].len() == 2 { 3 } else { 2 };
    labels[n.saturating_sub(take)..].join(".")
}

async fn discover_raw(h: &dyn HttpClient, email: &str) -> AutoConfig {
    if let Some(c) = preset_for_email(email) {
        return c;
    }
    let Some(domain) = email_domain(email).filter(|d| valid_domain(d)) else {
        return guess_for_domain(email);
    };
    if let Some(c) = ispdb(h, &domain, email).await {
        return c;
    }
    if let Some(c) = provider_autoconfig(h, &domain, email).await {
        return c;
    }
    let mx = mx_hosts(h, &domain).await;
    if let Some(primary) = mx.first() {
        if let Some(c) = preset_for_mx(email, primary) {
            return c;
        }
        let base = base_domain(primary);
        if base != domain && valid_domain(&base) {
            if let Some(c) = ispdb(h, &base, email).await {
                return c;
            }
        }
    }
    guess_for_domain(email)
}

/// Server-side adjustments: Microsoft accounts connect with OAuth (XOAUTH2,
/// bring-your-own Entra app), using the Microsoft 365 SMTP endpoint.
pub fn adjust(mut c: AutoConfig) -> AutoConfig {
    if c.provider == Provider::Outlook {
        c.oauth_available = true;
        c.note = Some(OUTLOOK_OAUTH_NOTE.into());
        if let Some(smtp) = c.smtp.as_mut() {
            if smtp.host == "smtp-mail.outlook.com" {
                smtp.host = "smtp.office365.com".into();
            }
        }
    }
    c
}

pub async fn discover(h: &dyn HttpClient, email: &str) -> AutoConfig {
    adjust(discover_raw(h, email).await)
}

pub async fn handle(env: &Env, req: &Request) -> ApiResult<Response> {
    let email = req.query.get("email").map(|e| e.trim().to_lowercase()).unwrap_or_default();
    if !is_plausible_email(&email) {
        return Err(ApiErr::bad_request("Enter a valid email address"));
    }
    let cfg = discover(&*env.http, &email).await;
    let mut resp = http::json(&cfg)?;
    resp.set_header("cache-control", "private, max-age=3600");
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains() {
        assert!(valid_domain("example.com"));
        assert!(!valid_domain("exa mple.com"));
        assert!(!valid_domain("localhost"));
        assert!(!valid_domain("-a.com"));
        assert_eq!(base_domain("aspmx.l.google.com"), "google.com");
        assert_eq!(base_domain("mx1.mail.example.co.uk"), "example.co.uk");
        assert_eq!(base_domain("example.com"), "example.com");
    }

    #[test]
    fn outlook_gets_oauth() {
        let c = adjust(preset_for_email("someone@hotmail.com").unwrap());
        assert!(c.oauth_available);
        assert_eq!(c.smtp.unwrap().host, "smtp.office365.com");
        let g = adjust(preset_for_email("someone@gmail.com").unwrap());
        assert!(g.oauth_available);
    }
}
