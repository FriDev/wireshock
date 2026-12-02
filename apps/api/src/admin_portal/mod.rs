//! Standalone hosted admin shell, served only to an authenticated administrator.

use crate::platform;
use wireshock_backend::{admin, auth, http, util};
use worker::{Env, Method, Request, Response, Result};

const SHELL: &str = include_str!("portal.xhtml");
const CSS: &str = include_str!("portal.css");
const JS: &str = include_str!("portal.js");

pub async fn fetch(mut request: Request, env: &Env) -> Result<Response> {
    if request.path() != "/admin" && request.path() != "/admin/" {
        return Ok(platform::to_worker(page(404, "Page not found",
            "<p>This page does not exist.</p><a href=\"/admin\">Open administration</a>")));
    }
    if !matches!(request.method(), Method::Get | Method::Head) {
        let mut response = page(405, "Method not allowed", "<a href=\"/admin\">Open administration</a>");
        response.set_header("allow", "GET, HEAD");
        return Ok(platform::to_worker(response));
    }

    let core = platform::core_env(env)?;
    let req = platform::to_core(&mut request).await?;
    let mut response = match auth::authenticate(&core, &req).await {
        Ok(Some(session)) if admin::is_admin(&core, &session.user) => {
            let nonce = util::random_token();
            let html = SHELL.replacen("{{css}}", CSS, 1).replacen("{{js}}", JS, 1)
                .replace("{{nonce}}", &nonce);
            let mut response = document(200, html, &nonce);
            if let Some(cookie) = session.refresh_cookie {
                response.append_header("set-cookie", &cookie);
            }
            response
        }
        Ok(Some(_)) => page(403, "Access restricted",
            "<p>This WireShock account does not have administration access.</p><a href=\"/\">Back to WireShock</a>"),
        Ok(None) => page(401, "Sign in to continue",
            "<p>Sign in with your administrator account, then return here.</p><a href=\"/#/login\" target=\"_blank\" rel=\"noopener\">Sign in to WireShock</a><a href=\"/admin\">Check access</a>"),
        Err(err) => {
            log::error!("Admin session check failed: {err}");
            page(503, "Administration is unavailable",
                "<p>The session could not be checked. Try again shortly.</p><a href=\"/admin\">Try again</a>")
        }
    };
    if request.method() == Method::Head {
        response.body.clear();
    }
    Ok(platform::to_worker(response))
}

fn page(status: u16, title: &str, body: &str) -> http::Response {
    let nonce = util::random_token();
    document(status, format!(
        r#"<html xmlns="http://www.w3.org/1999/xhtml" lang="en"><head><title>{title} · WireShock</title>
        <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
        <style nonce="{nonce}"><![CDATA[{CSS}]]></style></head>
        <body class="access"><main class="surface"><h1>{title}</h1>{body}</main></body></html>"#
    ), &nonce)
}

fn document(status: u16, html: String, nonce: &str) -> http::Response {
    let mut response = http::Response::new(status, html.into_bytes());
    // An existing inbox service worker caches successful text/html navigations as its app shell.
    // XHTML keeps the admin document out of that cache even before the service worker updates.
    response.set_header("content-type", "application/xhtml+xml; charset=utf-8");
    response.set_header("x-robots-tag", "noindex, nofollow");
    response.set_header("content-security-policy", &format!(
        "default-src 'none'; style-src 'nonce-{nonce}'; script-src 'nonce-{nonce}'; connect-src 'self'; img-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'"
    ));
    http::apply_security_headers(&mut response.headers);
    response
}
