//! RFC 8058 one-click unsubscribe using the original, signed message headers.

use mail_auth::{
    crypto::Algorithm, AuthenticatedMessage, DkimOutput, DkimResult, MessageAuthenticator,
};
use url::{Host, Url};

use super::{messages, TenantCtx};
use crate::error::{ApiErr, ApiResult};
use crate::platform::HttpRequest;

const MAX_SIGNED_MESSAGE_BYTES: usize = 10 * 1024 * 1024;
const FORM: &str = "List-Unsubscribe=One-Click";
const SIGNED_HEADERS: [&str; 2] = ["list-unsubscribe", "list-unsubscribe-post"];

/// Both adapters enforce public routing and reject redirects for this request.
pub fn endpoint(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    let Some(Host::Domain(host)) = url.host() else {
        return None;
    };
    let host = host.trim_end_matches('.');
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !host.contains('.')
        || [".local", ".localhost", ".internal", ".home.arpa"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
    {
        return None;
    }
    Some(url)
}

fn candidate(message: &AuthenticatedMessage<'_>) -> Option<Url> {
    let single = |header: &str| {
        let mut fields = message
            .headers()
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(header.as_bytes()));
        let (_, value) = fields.next()?;
        fields
            .next()
            .is_none()
            .then(|| std::str::from_utf8(value).ok())
            .flatten()
    };
    // With one instance of each header, the verifier and request use the same values.
    single("from")?;
    if single("list-unsubscribe-post")?.trim() != FORM {
        return None;
    }
    let links = single("list-unsubscribe")?.replace(['\r', '\n'], "");
    let mut urls = links
        .split('<')
        .skip(1)
        .filter_map(|entry| entry.split_once('>').map(|(url, _)| url.trim()))
        .filter(|url| {
            url.get(..8)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
        });
    let url = endpoint(urls.next()?)?;
    urls.next().is_none().then_some(url)
}

async fn verified_endpoint(ctx: &TenantCtx, id: i64) -> ApiResult<Option<Url>> {
    let row = ctx
        .store
        .message(id)?
        .ok_or_else(|| ApiErr::not_found("Message"))?;
    if row.size > MAX_SIGNED_MESSAGE_BYTES as i64 {
        return Ok(None);
    }
    let raw = messages::fetch_raw(ctx, &row).await?;
    if raw.len() > MAX_SIGNED_MESSAGE_BYTES {
        return Ok(None);
    }
    let Some(message) = AuthenticatedMessage::parse(&raw) else {
        return Ok(None);
    };
    let Some(url) = candidate(&message) else {
        return Ok(None);
    };
    let signatures = message
        .headers()
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(b"dkim-signature"))
        .count();
    if signatures == 0 || signatures > 10 {
        return Ok(None);
    }
    let authenticator = MessageAuthenticator::new_doh_cloudflare();
    let results = ctx
        .env
        .with_timeout(4_000, authenticator.verify_dkim(&message))
        .await;
    let verified = results.as_deref().is_some_and(has_required_signature);
    Ok(verified.then_some(url))
}

fn has_required_signature(results: &[DkimOutput<'_>]) -> bool {
    results.iter().any(|result| {
        result.result() == &DkimResult::Pass
            && result.signature().is_some_and(|signature| {
                matches!(signature.a, Algorithm::RsaSha256 | Algorithm::Ed25519Sha256)
                    && signature.l == 0
                    && SIGNED_HEADERS.into_iter().chain(["from"]).all(|name| {
                        signature
                            .h
                            .iter()
                            .any(|signed| signed.eq_ignore_ascii_case(name))
                    })
            })
    })
}

pub async fn supported(ctx: &TenantCtx, id: i64) -> ApiResult<bool> {
    Ok(verified_endpoint(ctx, id).await?.is_some())
}

pub async fn execute(ctx: &TenantCtx, id: i64) -> ApiResult<()> {
    let url = verified_endpoint(ctx, id).await?.ok_or_else(|| {
        ApiErr::bad_request("This message does not support one-click unsubscribe")
    })?;
    let status = ctx
        .env
        .http
        .fetch_unsubscribe(HttpRequest {
            method: http::Method::POST,
            url: url.into(),
            headers: vec![(
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into(),
            )],
            body: Some(FORM.as_bytes().to_vec()),
            timeout_ms: 5_000,
        })
        .await
        .map_err(|_| {
            ApiErr::connection_failed("The sender’s unsubscribe page could not be reached")
        })?;
    if !(200..300).contains(&status) {
        return Err(ApiErr::connection_failed(
            "The sender did not accept the unsubscribe request",
        ));
    }
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use mail_auth::{crypto::Ed25519Key, dkim::DkimSigner, headers::HeaderWriter};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    const PUBLIC_KEY: &str = "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=";
    const MESSAGE: &str = concat!(
        "From: Newsletter <news@example.org>\r\n",
        "List-Unsubscribe: <mailto:remove@example.org>,\r\n",
        " <https://example.org/unsubscribe/123>\r\n",
        "List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n",
        "\r\nWelcome to the newsletter.\r\n",
    );

    #[test]
    fn selects_single_public_https_endpoint() {
        let parsed = AuthenticatedMessage::parse(MESSAGE.as_bytes()).unwrap();
        assert_eq!(
            candidate(&parsed).unwrap().as_str(),
            "https://example.org/unsubscribe/123"
        );

        for message in [
            MESSAGE.replace("One-Click", "Other"),
            MESSAGE.replace("https:", "http:"),
            MESSAGE.replace("example.org/unsubscribe", "127.0.0.1/unsubscribe"),
            MESSAGE.replace("example.org/unsubscribe", "user@example.org/unsubscribe"),
            MESSAGE.replace("example.org/unsubscribe", "example.org:8443/unsubscribe"),
            MESSAGE.replace(
                "List-Unsubscribe-Post:",
                "List-Unsubscribe: <https://other.example/>\r\nList-Unsubscribe-Post:",
            ),
            MESSAGE.replace(
                "List-Unsubscribe-Post:",
                "List-Unsubscribe-Post: Other\r\nList-Unsubscribe-Post:",
            ),
            MESSAGE.replace("/123>", "/123>, <https://other.example/unsubscribe>"),
        ] {
            let parsed = AuthenticatedMessage::parse(message.as_bytes()).unwrap();
            assert!(candidate(&parsed).is_none(), "{message}");
        }
    }

    #[test]
    fn requires_valid_dkim_covering_both_headers() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(check_signed_messages());
    }

    async fn check_signed_messages() {
        let dns = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let resolver = MessageAuthenticator::new_doh(format!(
            "http://{}/dns-query",
            dns.local_addr().unwrap()
        ));
        let dns_server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut conn, _) = dns.accept().unwrap();
                conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(&mut conn);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.contains("unsubscribe._domainkey.example.org"));
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let body = serde_json::json!({
                    "Status": 0, "Answer": [{
                        "name": "unsubscribe._domainkey.example.org.",
                        "type": 16, "TTL": 60,
                        "data": format!("\"v=DKIM1; k=ed25519; p={PUBLIC_KEY}\""),
                    }]
                })
                .to_string();
                write!(conn, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/dns-json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        for (headers, tamper, expected) in [
            (
                vec!["From", "List-Unsubscribe", "List-Unsubscribe-Post"],
                false,
                true,
            ),
            (vec!["From", "List-Unsubscribe"], false, false),
            (
                vec!["From", "List-Unsubscribe", "List-Unsubscribe-Post"],
                true,
                false,
            ),
        ] {
            let key = Ed25519Key::from_seed_and_public_key(
                &STANDARD
                    .decode("nWGxne/9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A=")
                    .unwrap(),
                &STANDARD.decode(PUBLIC_KEY).unwrap(),
            )
            .unwrap();
            let signature = DkimSigner::from_key(key)
                .domain("example.org")
                .selector("unsubscribe")
                .headers(headers)
                .sign(MESSAGE.as_bytes())
                .unwrap();
            let mut raw = signature.to_header();
            if tamper {
                raw.push_str(&MESSAGE.replace("/123>", "/different>"));
            } else {
                raw.push_str(MESSAGE);
            }
            let parsed = AuthenticatedMessage::parse(raw.as_bytes()).unwrap();
            assert_eq!(
                has_required_signature(&resolver.verify_dkim(&parsed).await),
                expected
            );
        }
        dns_server.join().unwrap();
    }
}
