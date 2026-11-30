//! OAuth helpers (no HTTP here — the server performs the requests).
//!
//! Gmail uses the bring-your-own OAuth client model: each user creates a
//! Google Cloud OAuth client ("Web application") with redirect URI
//! `https://app.wireshock.com/api/oauth/gmail/callback` and the
//! `https://mail.google.com/` scope, then pastes client id + secret.

use base64::Engine;

pub const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const GMAIL_SCOPE: &str = "https://mail.google.com/";
/// Scope required by Gmail API `users.settings.sendAs.patch` to push signature
/// edits back to Gmail (`get`/`list` already work with `GMAIL_SCOPE`).
pub const GMAIL_SETTINGS_SCOPE: &str = "https://www.googleapis.com/auth/gmail.settings.basic";
/// Combined scope requested during Gmail OAuth consent so new and re-authorized
/// accounts can both read mail/signatures and push signature updates.
pub const GMAIL_AUTH_SCOPES: &str =
    "https://mail.google.com/ https://www.googleapis.com/auth/gmail.settings.basic";

/// SASL XOAUTH2 initial client response, base64 encoded:
/// `base64("user=" + user + "\x01auth=Bearer " + token + "\x01\x01")`.
pub fn xoauth2(user: &str, access_token: &str) -> String {
    base64::engine::general_purpose::STANDARD
        .encode(format!("user={user}\x01auth=Bearer {access_token}\x01\x01"))
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Encode key/value pairs as `application/x-www-form-urlencoded`.
pub fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Google consent URL (offline access so we get a refresh token).
pub fn google_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    scope: &str,
    state: &str,
    login_hint: Option<&str>,
    code_challenge_s256: Option<&str>,
) -> String {
    let mut pairs = vec![
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", scope),
        ("access_type", "offline"),
        ("prompt", "consent"),
        ("include_granted_scopes", "true"),
        ("state", state),
    ];
    if let Some(h) = login_hint {
        pairs.push(("login_hint", h));
    }
    if let Some(c) = code_challenge_s256 {
        pairs.push(("code_challenge", c));
        pairs.push(("code_challenge_method", "S256"));
    }
    format!("{GOOGLE_AUTH_URL}?{}", form_encode(&pairs))
}

/// Body for exchanging an authorization code.
pub fn google_code_exchange_body(
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: Option<&str>,
) -> String {
    let mut pairs = vec![
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
    ];
    if let Some(v) = code_verifier {
        pairs.push(("code_verifier", v));
    }
    form_encode(&pairs)
}

/// Body for refreshing an access token.
pub fn google_refresh_body(client_id: &str, client_secret: &str, refresh_token: &str) -> String {
    form_encode(&[
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ])
}

// ---------------------------------------------------------------------------
// Microsoft identity platform (Entra ID) — bring-your-own app registration.
// ---------------------------------------------------------------------------

/// Delegated scopes for IMAP + SMTP with XOAUTH2 (server accounts).
pub const MICROSOFT_MAIL_SCOPES: &str =
    "offline_access https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send";

/// `tenant` is "common", "consumers", "organizations" or a tenant id/domain.
pub fn microsoft_authority(tenant: &str) -> String {
    format!("https://login.microsoftonline.com/{}/oauth2/v2.0", url_encode(tenant))
}

pub fn microsoft_token_url(tenant: &str) -> String {
    format!("{}/token", microsoft_authority(tenant))
}

/// Microsoft consent URL (authorization code flow, optional PKCE).
pub fn microsoft_authorize_url(
    tenant: &str,
    client_id: &str,
    redirect_uri: &str,
    scope: &str,
    state: &str,
    login_hint: Option<&str>,
    code_challenge_s256: Option<&str>,
) -> String {
    let mut pairs = vec![
        ("client_id", client_id),
        ("response_type", "code"),
        ("redirect_uri", redirect_uri),
        ("response_mode", "query"),
        ("scope", scope),
        ("state", state),
        ("prompt", "select_account"),
    ];
    if let Some(h) = login_hint {
        pairs.push(("login_hint", h));
    }
    if let Some(c) = code_challenge_s256 {
        pairs.push(("code_challenge", c));
        pairs.push(("code_challenge_method", "S256"));
    }
    format!("{}/authorize?{}", microsoft_authority(tenant), form_encode(&pairs))
}

/// Body for exchanging an authorization code (confidential "Web" client).
pub fn microsoft_code_exchange_body(
    client_id: &str,
    client_secret: Option<&str>,
    code: &str,
    redirect_uri: &str,
    scope: &str,
    code_verifier: Option<&str>,
) -> String {
    let mut pairs = vec![
        ("client_id", client_id),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
        ("scope", scope),
    ];
    if let Some(s) = client_secret {
        pairs.push(("client_secret", s));
    }
    if let Some(v) = code_verifier {
        pairs.push(("code_verifier", v));
    }
    form_encode(&pairs)
}

/// Body for refreshing an access token. Microsoft rotates refresh tokens:
/// persist `refresh_token` from the response when present.
pub fn microsoft_refresh_body(client_id: &str, client_secret: Option<&str>, refresh_token: &str, scope: &str) -> String {
    let mut pairs = vec![
        ("client_id", client_id),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
        ("scope", scope),
    ];
    if let Some(s) = client_secret {
        pairs.push(("client_secret", s));
    }
    form_encode(&pairs)
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub expires_in: Option<i64>,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub scope: Option<String>,
    pub token_type: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xoauth2_format() {
        let s = xoauth2("a@b.c", "tok");
        let d = base64::engine::general_purpose::STANDARD.decode(s).unwrap();
        assert_eq!(d, b"user=a@b.c\x01auth=Bearer tok\x01\x01");
    }
    #[test]
    fn microsoft_urls() {
        let u = microsoft_authorize_url("common", "cid", "https://x.example/api/oauth/microsoft/callback", MICROSOFT_MAIL_SCOPES, "st", None, Some("ch"));
        assert!(u.starts_with("https://login.microsoftonline.com/common/oauth2/v2.0/authorize?client_id=cid&"));
        assert!(u.contains("redirect_uri=https%3A%2F%2Fx.example%2Fapi%2Foauth%2Fmicrosoft%2Fcallback"));
        assert!(u.contains("scope=offline_access%20https%3A%2F%2Foutlook.office.com%2FIMAP.AccessAsUser.All"));
        assert!(u.contains("code_challenge_method=S256"));
        assert_eq!(microsoft_token_url("consumers"), "https://login.microsoftonline.com/consumers/oauth2/v2.0/token");
        let b = microsoft_refresh_body("cid", Some("sec"), "rt", "offline_access");
        assert_eq!(b, "client_id=cid&refresh_token=rt&grant_type=refresh_token&scope=offline_access&client_secret=sec");
    }
    #[test]
    fn form() {
        assert_eq!(form_encode(&[("a b", "c&d")]), "a%20b=c%26d");
    }
}
