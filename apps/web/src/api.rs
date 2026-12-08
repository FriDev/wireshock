//! Typed JSON API client on top of the JS fetch bridge.
use crate::js;
use serde::{de::DeserializeOwned, Serialize};
use wireshock_types::ApiError;

#[derive(Debug, Clone, PartialEq)]
pub enum ApiErr {
    /// Network unreachable / request aborted.
    Offline,
    Unauthorized,
    Http { status: u16, code: String, message: String },
    Decode(String),
}

impl ApiErr {
    pub fn message(&self) -> String {
        match self {
            ApiErr::Offline => "You're offline. We'll retry when the connection is back.".into(),
            ApiErr::Unauthorized => "Your session expired. Please sign in again.".into(),
            ApiErr::Http { message, status, .. } => {
                if message.is_empty() {
                    format!("The server returned an error ({status}).")
                } else {
                    message.clone()
                }
            }
            ApiErr::Decode(_) => "Unexpected response from the server.".into(),
        }
    }
    /// Machine-readable `ApiError.code` ("" when absent).
    pub fn code(&self) -> &str {
        match self {
            ApiErr::Http { code, .. } => code,
            ApiErr::Unauthorized => "unauthorized",
            _ => "",
        }
    }
    pub fn is_offline(&self) -> bool {
        matches!(self, ApiErr::Offline)
    }
    /// Server errors are retryable; 4xx are not.
    pub fn retryable(&self) -> bool {
        match self {
            ApiErr::Offline => true,
            ApiErr::Http { status, .. } => *status >= 500 || *status == 429 || *status == 408,
            _ => false,
        }
    }
}

pub async fn raw(method: &str, path: &str, body: Option<String>) -> Result<(u16, String), ApiErr> {
    let v = js::api_raw(method, path, body).await.map_err(|_| ApiErr::Offline)?;
    let s = v.as_string().unwrap_or_default();
    let (st, text) = s.split_once('\n').unwrap_or(("0", ""));
    let status: u16 = st.parse().unwrap_or(0);
    Ok((status, text.to_string()))
}

async fn call<T: DeserializeOwned>(method: &str, path: &str, body: Option<String>) -> Result<T, ApiErr> {
    let (status, text) = raw(method, path, body).await?;
    if status == 401 {
        return Err(ApiErr::Unauthorized);
    }
    if !(200..300).contains(&status) {
        let (code, message) = serde_json::from_str::<ApiError>(&text)
            .map(|e| (e.code, e.message))
            .unwrap_or_else(|_| (String::new(), String::new()));
        return Err(ApiErr::Http { status, code, message });
    }
    serde_json::from_str(&text).map_err(|e| ApiErr::Decode(e.to_string()))
}

pub async fn get<T: DeserializeOwned>(path: &str) -> Result<T, ApiErr> {
    call("GET", path, None).await
}

pub async fn send<B: Serialize, T: DeserializeOwned>(method: &str, path: &str, body: &B) -> Result<T, ApiErr> {
    let b = serde_json::to_string(body).map_err(|e| ApiErr::Decode(e.to_string()))?;
    call(method, path, Some(b)).await
}

pub async fn post<B: Serialize, T: DeserializeOwned>(path: &str, body: &B) -> Result<T, ApiErr> {
    send("POST", path, body).await
}

pub async fn delete<T: DeserializeOwned>(path: &str) -> Result<T, ApiErr> {
    call("DELETE", path, None).await
}

/// POST with a pre-serialized JSON body (outbox replay).
pub async fn post_raw(path: &str, body: String) -> Result<(), ApiErr> {
    post_raw_response(path, body).await.map(|_| ())
}

pub async fn post_raw_response(path: &str, body: String) -> Result<String, ApiErr> {
    let (status, text) = raw("POST", path, Some(body)).await?;
    if status == 401 {
        return Err(ApiErr::Unauthorized);
    }
    if !(200..300).contains(&status) {
        let (code, message) = serde_json::from_str::<ApiError>(&text)
            .map(|e| (e.code, e.message))
            .unwrap_or_default();
        return Err(ApiErr::Http { status, code, message });
    }
    Ok(text)
}

pub fn enc(s: &str) -> String {
    js_sys::encode_uri_component(s).as_string().unwrap_or_default()
}
