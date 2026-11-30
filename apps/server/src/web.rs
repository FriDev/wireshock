//! The PWA: static files (from `--web-dir`, or embedded at build time),
//! SPA fallback to `index.html`, and the security headers produced by
//! `apps/web/scripts/headers.mjs` (`_headers`), with `connect-src` set to the
//! server's own origin and its WebSocket origin.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use sha2::{Digest, Sha256};

use crate::app::Shared;
use crate::config::TrustProxy;

#[cfg(feature = "embed-web")]
#[derive(rust_embed::RustEmbed)]
#[folder = "$WIRESHOCK_WEB_DIST"]
struct Embedded;

enum Source {
    Dir(PathBuf),
    #[cfg(feature = "embed-web")]
    Embedded,
}

/// One `_headers` block: a path pattern and its headers.
#[derive(Debug, Clone)]
struct Rule {
    pattern: String,
    headers: Vec<(HeaderName, HeaderValue)>,
}

pub struct WebAssets {
    source: Source,
    rules: Vec<Rule>,
}

impl WebAssets {
    /// `web_dir` wins; otherwise the embedded build; otherwise `./web`.
    pub fn load(web_dir: Option<&Path>, public_url: &str) -> Self {
        let source = match web_dir {
            Some(d) => Source::Dir(d.to_path_buf()),
            #[cfg(feature = "embed-web")]
            None => Source::Embedded,
            #[cfg(not(feature = "embed-web"))]
            None => Source::Dir(PathBuf::from("web")),
        };
        let mut me = WebAssets { source, rules: vec![] };
        let headers_file = me.read("_headers").and_then(|b| String::from_utf8(b).ok());
        let index = me.read("index.html").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        let text = headers_file.unwrap_or_else(|| default_headers(&index));
        me.rules = parse_headers(&text, public_url);
        match &me.source {
            Source::Dir(d) => tracing::info!("serving the web app from {}", d.display()),
            #[cfg(feature = "embed-web")]
            Source::Embedded => tracing::info!("serving the embedded web app"),
        }
        if index.is_empty() {
            tracing::warn!("web app index.html not found; only the API is available");
        }
        me
    }

    fn read(&self, rel: &str) -> Option<Vec<u8>> {
        match &self.source {
            Source::Dir(d) => {
                let p = d.join(rel);
                // Paths are pre-sanitised; double-check we stay inside the dir.
                if !p.starts_with(d) {
                    return None;
                }
                std::fs::read(p).ok()
            }
            #[cfg(feature = "embed-web")]
            Source::Embedded => Embedded::get(rel).map(|f| f.data.into_owned()),
        }
    }

    fn apply_rules(&self, path: &str, headers: &mut HeaderMap) {
        for r in &self.rules {
            if glob(&r.pattern, path) {
                for (k, v) in &r.headers {
                    headers.insert(k.clone(), v.clone());
                }
            }
        }
    }
}

/// Clean a request path into a relative file path (no `..`, no hidden files
/// except `.well-known`).
fn sanitize(path: &str) -> Option<String> {
    let decoded = wireshock_backend::http::percent_decode(path);
    let mut parts = Vec::new();
    for seg in decoded.split('/') {
        match seg {
            "" | "." => {}
            ".." => return None,
            s if s.starts_with('.') && s != ".well-known" => return None,
            s if s.contains('\\') || s.contains('\0') => return None,
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

pub async fn serve(State(shared): State<Arc<Shared>>, method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response();
    }
    let web = &shared.web;
    let path = uri.path();
    let Some(rel) = sanitize(path) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let hidden = matches!(rel.as_str(), "_headers" | "_redirects");
    let found = if rel.is_empty() || hidden {
        None
    } else {
        web.read(&rel)
            .map(|d| (rel.clone(), d))
            .or_else(|| web.read(&format!("{rel}/index.html")).map(|d| (format!("{rel}/index.html"), d)))
    };
    let (rel, data, fallback) = match found {
        Some((r, d)) => (r, d, false),
        None => {
            // SPA fallback for app routes; real 404 for missing assets.
            let last = rel.rsplit('/').next().unwrap_or("");
            if !rel.is_empty() && last.contains('.') {
                return (StatusCode::NOT_FOUND, "not found").into_response();
            }
            match web.read("index.html") {
                Some(d) => ("index.html".to_string(), d, true),
                None => return (StatusCode::NOT_FOUND, "web app not installed").into_response(),
            }
        }
    };
    let mime = mime_guess::from_path(&rel).first_or_octet_stream();
    let mut resp = Response::new(if method == Method::HEAD { Body::empty() } else { Body::from(data) });
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(mime.essence_str()) {
        h.insert(header::CONTENT_TYPE, v);
    }
    web.apply_rules(if fallback { "/" } else { path }, h);
    if rel.ends_with("index.html") || rel.ends_with("manifest.webmanifest") {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    h.entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("public, max-age=3600"));
    resp
}

/// `*` matches any run of characters (Cloudflare `_headers` splats).
fn glob(pattern: &str, path: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == path;
    }
    let mut rest = path;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(part) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(idx) => rest = &rest[idx + part.len()..],
                None => return false,
            }
        }
    }
    true
}

/// `connect-src` for the self-hosted edition: the server itself, including
/// its event WebSocket (all mail traffic goes through the server).
pub fn connect_src(public_url: &str) -> String {
    let ws = url::Url::parse(public_url)
        .ok()
        .and_then(|u| {
            let scheme = if u.scheme() == "https" { "wss" } else { "ws" };
            let host = u.host_str()?.to_string();
            Some(match u.port() {
                Some(p) => format!("{scheme}://{host}:{p}"),
                None => format!("{scheme}://{host}"),
            })
        })
        .unwrap_or_default();
    format!("connect-src 'self' {ws}")
}

fn patch_csp(csp: &str, public_url: &str) -> String {
    let mut found = false;
    let mut out: Vec<String> = csp
        .split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(|d| {
            if d.starts_with("connect-src") {
                found = true;
                connect_src(public_url)
            } else {
                d.to_string()
            }
        })
        .collect();
    if !found {
        out.push(connect_src(public_url));
    }
    out.join("; ")
}

/// Parse Cloudflare-style `_headers` into rules (CSP patched, HSTS dropped
/// when not served over HTTPS).
fn parse_headers(text: &str, public_url: &str) -> Vec<Rule> {
    let https = public_url.starts_with("https://");
    let mut rules: Vec<Rule> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if !line.starts_with(char::is_whitespace) {
            rules.push(Rule { pattern: line.trim().to_string(), headers: vec![] });
            continue;
        }
        let Some(rule) = rules.last_mut() else { continue };
        let Some((k, v)) = line.trim().split_once(':') else { continue };
        let (k, mut v) = (k.trim().to_ascii_lowercase(), v.trim().to_string());
        if k == "content-security-policy" {
            v = patch_csp(&v, public_url);
        }
        if k == "strict-transport-security" && !https {
            continue;
        }
        if let (Ok(name), Ok(val)) = (HeaderName::try_from(k.as_str()), HeaderValue::from_str(&v)) {
            rule.headers.push((name, val));
        }
    }
    rules
}

/// Same policy as `apps/web/scripts/headers.mjs`, computed from index.html
/// (inline scripts are allowed by their sha256 hash).
fn default_headers(index_html: &str) -> String {
    let mut hashes = Vec::new();
    let mut rest = index_html;
    while let Some(start) = rest.find("<script") {
        let after = &rest[start..];
        let Some(gt) = after.find('>') else { break };
        let tag = &after[..gt];
        let body_start = gt + 1;
        let Some(end) = after[body_start..].find("</script>") else { break };
        let body = &after[body_start..body_start + end];
        if !tag.contains("src=") && !body.trim().is_empty() {
            let digest = Sha256::digest(body.as_bytes());
            hashes.push(format!(
                "'sha256-{}'",
                base64::engine::general_purpose::STANDARD.encode(digest)
            ));
        }
        rest = &after[body_start + end..];
    }
    let csp = [
        "default-src 'self'".to_string(),
        format!("script-src 'self' 'wasm-unsafe-eval' {}", hashes.join(" ")).trim().to_string(),
        "style-src 'self' 'unsafe-inline'".into(),
        "img-src 'self' data: blob: https:".into(),
        "media-src 'self' data: blob:".into(),
        "font-src 'self' data:".into(),
        "connect-src 'self'".into(),
        "frame-src 'self' blob: about:".into(),
        "worker-src 'self'".into(),
        "manifest-src 'self'".into(),
        "object-src 'none'".into(),
        "base-uri 'none'".into(),
        "form-action 'self'".into(),
        "frame-ancestors 'none'".into(),
    ]
    .join("; ");
    format!(
        "/*\n  Content-Security-Policy: {csp}\n  Strict-Transport-Security: max-age=63072000; includeSubDomains\n  \
         X-Content-Type-Options: nosniff\n  Referrer-Policy: strict-origin-when-cross-origin\n  \
         Permissions-Policy: camera=(), microphone=(), geolocation=(), payment=(), usb=(), interest-cohort=()\n  \
         Cross-Origin-Opener-Policy: same-origin\n\n/sw.js\n  Cache-Control: no-cache\n\n\
         /wireshock-web-*\n  Cache-Control: public, max-age=31536000, immutable\n\n\
         /styles-*\n  Cache-Control: public, max-age=31536000, immutable\n\n\
         /snippets/*\n  Cache-Control: public, max-age=31536000, immutable\n"
    )
}

/// Decide the client IP: the socket peer, or the first `X-Forwarded-For`
/// hop when the peer is a trusted proxy.
pub fn client_ip(peer: Option<IpAddr>, headers: &HeaderMap, trust: TrustProxy) -> String {
    let trusted = match (trust, peer) {
        (TrustProxy::Always, _) => true,
        (TrustProxy::Never, _) => false,
        (TrustProxy::Private, Some(ip)) => is_private(ip),
        (TrustProxy::Private, None) => false,
    };
    if trusted {
        let first = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(',').next())
                .map(|s| s.trim().to_string())
                .filter(|s| s.parse::<IpAddr>().is_ok())
        };
        if let Some(ip) = first("x-forwarded-for").or_else(|| first("x-real-ip")) {
            return ip;
        }
    }
    peer.map(|p| p.to_string()).unwrap_or_else(|| "unknown".into())
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private(IpAddr::V4(v4));
            }
            v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globbing() {
        assert!(glob("/*", "/anything/here"));
        assert!(glob("/wireshock-web-*", "/wireshock-web-abc.js"));
        assert!(!glob("/wireshock-web-*", "/styles-1.css"));
        assert!(glob("/sw.js", "/sw.js"));
        assert!(glob("/snippets/*", "/snippets/x/y.js"));
    }

    #[test]
    fn headers_file_is_patched() {
        let text = "/*\n  Content-Security-Policy: default-src 'self'; connect-src 'self' wss://app.wireshock.com; object-src 'none'\n  Strict-Transport-Security: max-age=1\n\n/sw.js\n  Cache-Control: no-cache\n";
        let rules = parse_headers(text, "http://localhost:8080");
        assert_eq!(rules.len(), 2);
        let csp = rules[0].headers.iter().find(|(k, _)| k == "content-security-policy").unwrap().1.to_str().unwrap().to_string();
        assert!(csp.contains("connect-src 'self' ws://localhost:8080; object-src 'none'"));
        assert!(!csp.contains("app.wireshock.com"));
        // No HSTS over plain HTTP.
        assert!(rules[0].headers.iter().all(|(k, _)| k != "strict-transport-security"));
        let https = parse_headers(text, "https://mail.example.com");
        assert!(https[0].headers.iter().any(|(k, _)| k == "strict-transport-security"));
        assert_eq!(connect_src("https://mail.example.com"), "connect-src 'self' wss://mail.example.com");
    }

    #[test]
    fn computed_headers_hash_inline_scripts() {
        let html = "<html><script>a()</script><script src=\"x.js\"></script><script type=module>b()</script></html>";
        let text = default_headers(html);
        assert_eq!(text.matches("'sha256-").count(), 2);
        let rules = parse_headers(&text, "https://x.example");
        assert!(rules.iter().any(|r| r.pattern == "/sw.js"));
    }

    #[test]
    fn path_sanitizing() {
        assert_eq!(sanitize("/a/b.js").as_deref(), Some("a/b.js"));
        assert_eq!(sanitize("/../etc/passwd"), None);
        assert_eq!(sanitize("/%2e%2e/x"), None);
        assert_eq!(sanitize("/.env"), None);
        assert_eq!(sanitize("/").as_deref(), Some(""));
    }

    #[test]
    fn forwarded_for_only_from_trusted_peers() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.7, 10.0.0.1"));
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        let public: IpAddr = "198.51.100.1".parse().unwrap();
        assert_eq!(client_ip(Some(local), &h, TrustProxy::Private), "203.0.113.7");
        assert_eq!(client_ip(Some(public), &h, TrustProxy::Private), "198.51.100.1");
        assert_eq!(client_ip(Some(local), &h, TrustProxy::Never), "127.0.0.1");
        assert_eq!(client_ip(Some(public), &h, TrustProxy::Always), "203.0.113.7");
    }
}
