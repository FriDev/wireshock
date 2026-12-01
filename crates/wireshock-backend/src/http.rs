//! Platform-neutral HTTP request/response types and helpers. Adapters
//! convert from/to their native types (worker `Request`, axum/hyper).

use std::collections::HashMap;

use ::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use ::http::Method;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::error::{ApiErr, ApiResult};

/// Maximum accepted JSON body (send requests carry base64 attachments).
pub const MAX_BODY_BYTES: usize = 40 * 1024 * 1024;

/// An API request with its body already read.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    /// Path only, e.g. `/api/messages/12`.
    pub path: String,
    /// Decoded query parameters (last value wins).
    pub query: HashMap<String, String>,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    /// Client IP as determined by the adapter (for rate limiting).
    pub ip: String,
}

impl Request {
    pub fn new(method: Method, path: &str) -> Self {
        Self {
            method,
            path: path.to_string(),
            query: HashMap::new(),
            headers: HeaderMap::new(),
            body: Vec::new(),
            ip: "unknown".into(),
        }
    }

    pub fn with_json<T: Serialize>(mut self, body: &T) -> Self {
        self.body = serde_json::to_vec(body).unwrap_or_default();
        self.headers
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        self
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
    }

    pub fn cookie(&self, name: &str) -> Option<String> {
        self.headers.get_all(header::COOKIE).iter().find_map(|raw| {
            raw.to_str().ok()?.split(';').find_map(|part| {
                let (k, v) = part.trim().split_once('=')?;
                (k == name).then(|| v.to_string())
            })
        })
    }

    pub fn json<T: DeserializeOwned>(&self) -> ApiResult<T> {
        if self.body.len() > MAX_BODY_BYTES {
            return Err(ApiErr::new(413, "bad_request", "Request body too large"));
        }
        if self.body.is_empty() {
            return serde_json::from_slice(b"{}").map_err(ApiErr::from);
        }
        serde_json::from_slice(&self.body).map_err(ApiErr::from)
    }

    pub fn is_websocket_upgrade(&self) -> bool {
        self.header("upgrade").map(|u| u.eq_ignore_ascii_case("websocket")).unwrap_or(false)
    }

    /// Path segments after `/api/` (or after `/` for internal tenant paths).
    pub fn segments(&self) -> Vec<&str> {
        let p = self.path.trim_start_matches('/');
        let p = p.strip_prefix("api/").unwrap_or(p);
        p.split('/').collect()
    }
}

/// What the adapter must do with a successful `/api/events` authorisation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Upgrade {
    /// Accept the WebSocket and attach it to this user's tenant event stream.
    Events { user_id: String, session_hash: String },
}

#[cfg(target_arch = "wasm32")]
pub type ResponseStream = std::pin::Pin<Box<dyn futures_util::Stream<Item = std::io::Result<Vec<u8>>>>>;
#[cfg(not(target_arch = "wasm32"))]
pub type ResponseStream = std::pin::Pin<Box<dyn futures_util::Stream<Item = std::io::Result<Vec<u8>>> + Send>>;

pub const EVENT_STREAM: &str = "text/event-stream";

pub struct Response {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub stream: Option<ResponseStream>,
    /// Set only for `/api/events`: the adapter performs the upgrade.
    pub upgrade: Option<Upgrade>,
}

impl Response {
    pub fn new(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body,
            stream: None,
            upgrade: None,
        }
    }

    pub fn set_header(&mut self, name: &str, value: &str) {
        if let (Ok(n), Ok(v)) = (HeaderName::try_from(name), HeaderValue::from_str(value)) {
            self.headers.insert(n, v);
        }
    }

    pub fn append_header(&mut self, name: &str, value: &str) {
        if let (Ok(n), Ok(v)) = (HeaderName::try_from(name), HeaderValue::from_str(value)) {
            self.headers.append(n, v);
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Parse an `application/x-www-form-urlencoded` query string.
pub fn parse_query(q: Option<&str>) -> HashMap<String, String> {
    q.map(|q| url::form_urlencoded::parse(q.as_bytes()).into_owned().collect())
        .unwrap_or_default()
}

pub fn json<T: Serialize>(value: &T) -> ApiResult<Response> {
    Ok(json_status(value, 200))
}

pub fn json_status<T: Serialize>(value: &T, status: u16) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    raw_json(body, status)
}

/// A pre-serialized JSON body.
pub fn raw_json(body: impl Into<Vec<u8>>, status: u16) -> Response {
    let mut r = Response::new(status, body.into());
    r.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    r
}

pub fn ok() -> ApiResult<Response> {
    json(&wireshock_types::OkResponse { ok: true })
}

pub fn error_response(err: &ApiErr) -> Response {
    json_status(&err.body(), err.status)
}

/// 302 to an absolute or root-relative location.
pub fn redirect(location: &str) -> ApiResult<Response> {
    let mut r = Response::new(302, Vec::new());
    r.headers.insert(
        header::LOCATION,
        HeaderValue::from_str(location).map_err(|_| ApiErr::internal("bad redirect location"))?,
    );
    Ok(r)
}

pub fn with_cookie(mut resp: Response, cookie: &str) -> ApiResult<Response> {
    let v = HeaderValue::from_str(cookie).map_err(|_| ApiErr::internal("bad cookie"))?;
    resp.headers.append(header::SET_COOKIE, v);
    Ok(resp)
}

/// Security headers applied to every API response.
pub fn apply_security_headers(h: &mut HeaderMap) {
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    if !h.contains_key("content-security-policy") {
        h.insert(
            "content-security-policy",
            HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'; sandbox"),
        );
    }
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
}

/// Percent-decode a path segment.
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoding() {
        assert_eq!(percent_decode("a%20b%3Cc%3E"), "a b<c>");
        assert_eq!(percent_decode("a+b%"), "a+b%");
        assert_eq!(percent_decode("%é%4"), "%é%4");
        let q = parse_query(Some("email=a%2Bb%40x.io&x=1"));
        assert_eq!(q["email"], "a+b@x.io");
    }

    #[test]
    fn segments_and_cookies() {
        let mut r = Request::new(Method::GET, "/api/messages/12");
        assert_eq!(r.segments(), vec!["messages", "12"]);
        r.headers.insert(header::COOKIE, HeaderValue::from_static("a=1; ws_session=tok"));
        assert_eq!(r.cookie("ws_session").as_deref(), Some("tok"));
        assert_eq!(Request::new(Method::POST, "/internal/destroy").segments(), vec!["internal", "destroy"]);
    }
}
