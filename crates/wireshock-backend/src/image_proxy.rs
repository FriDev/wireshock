use http::{header, HeaderValue, Method};
use url::{Host, Url};

use crate::env::Env;
use crate::error::{ApiErr, ApiResult};
use crate::http::{Request, Response};
use crate::platform::HttpRequest;

pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

pub enum ImageFetch {
    Redirect(String),
    Body(Vec<u8>),
}

fn public_url(mut url: Url) -> Option<Url> {
    if !matches!(
        (url.scheme(), url.port_or_known_default()),
        ("https", Some(443)) | ("http", Some(80))
    ) || !url.username().is_empty()
        || url.password().is_some()
        || !match url.host()? {
            Host::Domain(host) => {
                let host = host.trim_end_matches('.');
                host.contains('.')
                    && !["localhost", "local", "internal", "home.arpa"]
                        .iter()
                        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
            }
            Host::Ipv4(ip) => crate::net::public_address(ip.into()),
            Host::Ipv6(ip) => crate::net::public_address(ip.into()),
        }
    {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

pub async fn handle(env: &Env, req: &Request) -> ApiResult<Response> {
    let unavailable = || ApiErr::not_found("Remote image");
    let mut url = req
        .query
        .get("url")
        .filter(|url| url.len() <= 8192)
        .and_then(|url| Url::parse(url).ok())
        .and_then(public_url)
        .ok_or_else(|| ApiErr::bad_request("Invalid image URL"))?;

    for _ in 0..=3 {
        if url.path().starts_with(crate::open_tracking::PIXEL_PATH) {
            return Err(unavailable());
        }
        match env
            .http
            .fetch_image(HttpRequest {
                method: Method::GET,
                url: url.to_string(),
                headers: vec![(
                    "Accept".into(),
                    "image/avif,image/webp,image/png,image/jpeg,image/gif,image/*;q=0.8".into(),
                )],
                body: None,
                timeout_ms: 3_000,
            })
            .await
            .map_err(|_| unavailable())?
        {
            ImageFetch::Redirect(location) => {
                url = url
                    .join(&location)
                    .ok()
                    .and_then(public_url)
                    .ok_or_else(unavailable)?;
            }
            ImageFetch::Body(body) => {
                let mime = image_type(&body).ok_or_else(unavailable)?;
                let mut response = Response::new(200, body);
                response
                    .headers
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
                return Ok(response);
            }
        }
    }
    Err(unavailable())
}

fn image_type(body: &[u8]) -> Option<&'static str> {
    match body {
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', 13, 10, 26, 10, ..] => Some("image/png"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        [_, _, _, _, b'f', b't', b'y', b'p', b'a', b'v', b'i', b'f' | b's', ..] => {
            Some("image/avif")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_private_destinations_and_unexpected_ports() {
        for url in [
            "https://127.0.0.1./image",
            "http://169.254.169.254/image",
            "https://[::ffff:192.168.1.1]/image",
            "http://device.local/image",
            "https://user@example.com/image",
            "https://example.com:8443/image",
        ] {
            assert!(public_url(Url::parse(url).unwrap()).is_none(), "{url}");
        }
        assert!(public_url(Url::parse("https://cdn.example.com/image").unwrap()).is_some());
    }

    #[test]
    fn serves_only_recognized_image_formats() {
        assert_eq!(image_type(b"GIF89a"), Some("image/gif"));
        assert_eq!(image_type(b"\x89PNG\r\n\x1a\n"), Some("image/png"));
        assert_eq!(
            image_type(b"<svg xmlns='http://www.w3.org/2000/svg'/>"),
            None
        );
        assert_eq!(image_type(b"<html>"), None);
    }
}
