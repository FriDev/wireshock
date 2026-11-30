//! API error type. Every non-2xx response carries a JSON `ApiError` body.

use std::fmt;

use wireshock_mail::MailError;
use wireshock_types::ApiError;

use crate::platform::SqlError;

#[derive(Debug, Clone)]
pub struct ApiErr {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

pub type ApiResult<T> = Result<T, ApiErr>;

impl ApiErr {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(400, "bad_request", msg)
    }
    pub fn unauthorized() -> Self {
        Self::new(401, "unauthorized", "Sign in required")
    }
    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self::new(403, "forbidden", msg)
    }
    pub fn not_found(what: &str) -> Self {
        Self::new(404, "not_found", format!("{what} not found"))
    }
    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::new(409, "conflict", msg)
    }
    pub fn rate_limited() -> Self {
        Self::new(429, "rate_limited", "Too many requests, try again later")
    }
    pub fn auth_failed(msg: impl Into<String>) -> Self {
        Self::new(400, "auth_failed", msg)
    }
    pub fn connection_failed(msg: impl Into<String>) -> Self {
        Self::new(502, "connection_failed", msg)
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(500, "internal", msg)
    }
    pub fn not_configured(what: &str) -> Self {
        Self::new(503, "not_configured", format!("{what} is not configured on this server"))
    }
    /// Signup policy `invite`: a (valid) invite code is required.
    pub fn invite_required(msg: impl Into<String>) -> Self {
        Self::new(403, "invite_required", msg)
    }

    pub fn invalid_invite(msg: impl Into<String>) -> Self {
        Self::new(403, "invalid_invite", msg)
    }
    /// A plan limit was hit.
    pub fn limit_reached(msg: impl Into<String>) -> Self {
        Self::new(403, "limit_reached", msg)
    }
    /// Signup policy `closed`.
    pub fn signups_closed() -> Self {
        Self::new(403, "signups_closed", "Signups are closed on this server")
    }

    pub fn body(&self) -> ApiError {
        ApiError {
            code: self.code.to_string(),
            message: self.message.clone(),
        }
    }
}

impl fmt::Display for ApiErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.status, self.code, self.message)
    }
}

impl std::error::Error for ApiErr {}

impl From<SqlError> for ApiErr {
    fn from(e: SqlError) -> Self {
        log::error!("database error: {e}");
        ApiErr::internal("Internal error")
    }
}

impl From<serde_json::Error> for ApiErr {
    fn from(e: serde_json::Error) -> Self {
        ApiErr::bad_request(format!("Invalid JSON: {e}"))
    }
}

impl From<MailError> for ApiErr {
    fn from(e: MailError) -> Self {
        match e {
            MailError::Auth(m) => ApiErr::auth_failed(format!("Authentication failed: {m}")),
            other => ApiErr::connection_failed(other.to_string()),
        }
    }
}
