//! Small shared helpers: time, randomness, encodings, ids.

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use sha2::{Digest, Sha256};

/// Await `fut` for at most `ms` milliseconds (platform timer).
pub async fn timeout<F: std::future::Future>(rt: &dyn crate::platform::Runtime, ms: i64, fut: F) -> Option<F::Output> {
    use futures_util::future::{select, Either};
    let delay = rt.sleep(ms.max(1) as u64);
    futures_util::pin_mut!(fut);
    futures_util::pin_mut!(delay);
    match select(fut, delay).await {
        Either::Left((v, _)) => Some(v),
        Either::Right(_) => None,
    }
}

/// Current Unix time in milliseconds.
pub fn now_ms() -> i64 {
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now() as i64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
}

/// Cryptographically secure random bytes (OS / Web Crypto `getRandomValues` on wasm).
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("secure randomness unavailable");
    b
}

/// 256-bit random token, base64url without padding.
pub fn random_token() -> String {
    b64url(&random_bytes::<32>())
}

pub fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Lenient base64url decoder: accepts padded/unpadded and standard alphabet.
pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let cleaned: String = s
        .trim()
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            c => c,
        })
        .collect();
    URL_SAFE_NO_PAD.decode(cleaned.as_bytes()).ok()
}

pub fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let cleaned: String = s.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    STANDARD
        .decode(cleaned.as_bytes())
        .ok()
        .or_else(|| b64url_decode(&cleaned))
}

/// Decode an RSA public key from unsigned big-endian modulus and exponent.
pub fn rsa_public_key(modulus: &[u8], exponent: &[u8]) -> Option<rsa::PublicKey> {
    if !(256..=512).contains(&modulus.len()) || exponent.is_empty() || exponent.len() > 4 {
        return None;
    }
    let modulus = rsa::BoxedUint::from_be_slice(modulus, (modulus.len() * 8) as u32).ok()?;
    let exponent = rsa::BoxedUint::from_be_slice(exponent, (exponent.len() * 8) as u32).ok()?;
    rsa::PublicKey::new(modulus, exponent).ok()
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

/// SHA-256 hex digest of a secret token (what we store instead of the token).
pub fn token_hash(token: &str) -> String {
    hex(&sha256(token.as_bytes()))
}

/// Constant-time byte comparison.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// ULID-style sortable id with a prefix, e.g. `acc_01JDXZ...` (Crockford base32).
pub fn new_id(prefix: &str) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let ts = now_ms() as u64 & 0xFFFF_FFFF_FFFF;
    let rnd = random_bytes::<10>();
    let mut v: u128 = (ts as u128) << 80;
    for (i, b) in rnd.iter().enumerate() {
        v |= (*b as u128) << (8 * (9 - i));
    }
    let mut out = [0u8; 26];
    for i in (0..26).rev() {
        out[i] = ALPHABET[(v & 31) as usize];
        v >>= 5;
    }
    format!("{prefix}_{}", std::str::from_utf8(&out).unwrap_or_default())
}

/// Very small email sanity check (the real verification is the mailbox itself).
pub fn is_plausible_email(email: &str) -> bool {
    let email = email.trim();
    if email.len() > 254 || email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    match email.rsplit_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && domain
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '.' || c == '-')
        }
        None => false,
    }
}

pub fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

/// Domain part of an email address, lower-cased.
pub fn email_domain(email: &str) -> Option<String> {
    email
        .rsplit_once('@')
        .map(|(_, d)| d.trim().to_lowercase())
        .filter(|d| !d.is_empty())
}

/// Percent-encode a URL component (RFC 3986 unreserved set kept).
pub fn url_encode(s: &str) -> String {
    wireshock_mail::oauth::form_encode(&[("", s)])
        .trim_start_matches('=')
        .to_string()
}

/// Escape text for safe interpolation into HTML.
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Uniform random 6-digit numeric code (email sign-in).
pub fn random_code() -> String {
    // Rejection sampling keeps the distribution uniform.
    loop {
        let n = u32::from_le_bytes(random_bytes::<4>());
        if n < 4_294_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

/// `26214400` → "25 MB" (binary units, one decimal when needed).
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 || v.fract() == 0.0 {
        format!("{} {}", v as u64, UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Short human description of a browser from its User-Agent ("Chrome on macOS").
pub fn describe_user_agent(ua: &str) -> String {
    let browser = if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("OPR/") {
        "Opera"
    } else if ua.contains("Firefox/") {
        "Firefox"
    } else if ua.contains("Chrome/") || ua.contains("CriOS/") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else {
        "Browser"
    };
    let os = if ua.contains("iPhone") {
        "iPhone"
    } else if ua.contains("iPad") {
        "iPad"
    } else if ua.contains("Android") {
        "Android"
    } else if ua.contains("Mac OS X") || ua.contains("Macintosh") {
        "macOS"
    } else if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("CrOS") {
        "ChromeOS"
    } else if ua.contains("Linux") {
        "Linux"
    } else {
        ""
    };
    if os.is_empty() {
        browser.to_string()
    } else {
        format!("{browser} on {os}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_prefixed_and_sortable_length() {
        let id = new_id("acc");
        assert!(id.starts_with("acc_"));
        assert_eq!(id.len(), 4 + 26);
    }

    #[test]
    fn b64url_roundtrip_lenient() {
        let data = b"\xfb\xff\x00hello";
        let enc = b64url(data);
        assert_eq!(b64url_decode(&enc).unwrap(), data);
        assert_eq!(b64url_decode(&format!("{enc}==")).unwrap(), data);
        assert_eq!(b64url_decode(&b64(data)).unwrap(), data);
    }

    #[test]
    fn sizes() {
        assert_eq!(human_bytes(26_214_400), "25 MB");
        assert_eq!(human_bytes(2000), "2.0 KB");
        assert_eq!(human_bytes(500), "500 bytes");
    }

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..50 {
            let c = random_code();
            assert_eq!(c.len(), 6);
            assert!(c.chars().all(|ch| ch.is_ascii_digit()));
        }
    }

    #[test]
    fn email_checks() {
        assert!(is_plausible_email("a@b.co"));
        assert!(!is_plausible_email("a@b"));
        assert!(!is_plausible_email("a b@c.de"));
        assert_eq!(email_domain("X@Example.COM").unwrap(), "example.com");
    }

    #[test]
    fn url_encoding() {
        assert_eq!(url_encode("a b&c"), "a%20b%26c");
    }

    #[test]
    fn ua() {
        let ua = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
        assert_eq!(describe_user_agent(ua), "Chrome on macOS");
    }
}
