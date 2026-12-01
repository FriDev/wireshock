//! Web Push: VAPID (RFC 8292) + aes128gcm message encryption (RFC 8291).

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey, SecretKey};
use serde_json::json;
use sha2::Sha256;

use crate::platform::{HttpClient, HttpRequest};
use crate::util::{b64url, b64url_decode, now_ms, random_bytes};

const RECORD_SIZE: u32 = 4096;

#[derive(Debug, PartialEq, Eq)]
pub struct PushError(pub String);

impl std::fmt::Display for PushError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn hkdf_expand(salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) {
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, out)
        .expect("valid HKDF output length");
}

/// RFC 8291 encryption with explicit sender key and salt (deterministic;
/// used directly by tests). Returns the full aes128gcm body.
pub fn encrypt_with(
    plaintext: &[u8],
    ua_public: &[u8],
    auth_secret: &[u8],
    as_secret: &SecretKey,
    salt: &[u8; 16],
) -> Result<Vec<u8>, PushError> {
    if auth_secret.len() != 16 {
        return Err(PushError("auth secret must be 16 bytes".into()));
    }
    if plaintext.len() + 1 + 16 + 86 > RECORD_SIZE as usize {
        return Err(PushError("payload too large".into()));
    }
    let ua_pub = PublicKey::from_sec1_bytes(ua_public)
        .map_err(|_| PushError("invalid p256dh key".into()))?;
    let as_public = as_secret.public_key().to_sec1_point(false);
    let as_public = as_public.as_bytes();
    let ua_public_uncompressed = ua_pub.to_sec1_point(false);

    let shared = p256::ecdh::diffie_hellman(as_secret.to_nonzero_scalar(), ua_pub.as_affine());

    // IKM = HKDF(auth_secret, ecdh_secret, "WebPush: info" || 0 || ua_public || as_public, 32)
    let mut key_info = Vec::with_capacity(14 + 65 + 65);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_public_uncompressed.as_bytes());
    key_info.extend_from_slice(as_public);
    let mut ikm = [0u8; 32];
    hkdf_expand(auth_secret, shared.raw_secret_bytes(), &key_info, &mut ikm);

    let mut cek = [0u8; 16];
    hkdf_expand(salt, &ikm, b"Content-Encoding: aes128gcm\0", &mut cek);
    let mut nonce = [0u8; 12];
    hkdf_expand(salt, &ikm, b"Content-Encoding: nonce\0", &mut nonce);

    let mut padded = Vec::with_capacity(plaintext.len() + 1);
    padded.extend_from_slice(plaintext);
    padded.push(0x02); // last-record delimiter, no padding

    let cipher = Aes128Gcm::new_from_slice(&cek).expect("16-byte key");
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), padded.as_slice())
        .map_err(|_| PushError("encryption failed".into()))?;

    let mut out = Vec::with_capacity(86 + ct.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    out.push(as_public.len() as u8);
    out.extend_from_slice(as_public);
    out.extend_from_slice(&ct);
    Ok(out)
}

fn random_secret_key() -> SecretKey {
    loop {
        if let Ok(key) = SecretKey::from_slice(&random_bytes::<32>()) {
            return key;
        }
    }
}

/// RFC 8291 encryption with a fresh ephemeral key and random salt.
pub fn encrypt(plaintext: &[u8], ua_public: &[u8], auth_secret: &[u8]) -> Result<Vec<u8>, PushError> {
    let secret = random_secret_key();
    encrypt_with(plaintext, ua_public, auth_secret, &secret, &random_bytes::<16>())
}

pub struct Vapid {
    signing: SigningKey,
    /// base64url uncompressed public key (the browser's applicationServerKey).
    pub public_key: String,
    subject: String,
}

impl Vapid {
    pub fn from_keys(private_b64url: &str, subject: &str) -> Option<Self> {
        let raw = b64url_decode(private_b64url)?;
        let signing = SigningKey::from_slice(&raw).ok()?;
        let public_key = b64url(signing.verifying_key().to_sec1_point(false).as_bytes());
        Some(Self {
            signing,
            public_key,
            subject: subject.to_string(),
        })
    }

    /// Generate a fresh key pair: (private key, public key), base64url.
    pub fn generate() -> (String, String) {
        let key = random_secret_key();
        (
            b64url(&key.to_bytes()),
            b64url(key.public_key().to_sec1_point(false).as_bytes()),
        )
    }

    /// ES256 JWT for the push service origin of `endpoint`.
    pub fn jwt(&self, endpoint: &str, now_s: i64) -> Result<String, PushError> {
        let url = url::Url::parse(endpoint).map_err(|_| PushError("bad endpoint".into()))?;
        let aud = url.origin().ascii_serialization();
        let header = b64url(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = b64url(
            json!({ "aud": aud, "exp": now_s + 12 * 3600, "sub": self.subject })
                .to_string()
                .as_bytes(),
        );
        let signing_input = format!("{header}.{claims}");
        let sig: Signature = self.signing.sign(signing_input.as_bytes());
        Ok(format!("{signing_input}.{}", b64url(&sig.to_bytes())))
    }

    pub fn authorization(&self, endpoint: &str) -> Result<String, PushError> {
        Ok(format!("vapid t={}, k={}", self.jwt(endpoint, now_ms() / 1000)?, self.public_key))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PushOutcome {
    Delivered,
    /// Subscription expired/unsubscribed (404/410): delete it.
    Gone,
    Failed(String),
}

/// Encrypt and POST one push message.
pub fn supported_endpoint(endpoint: &str) -> bool {
    let Ok(url) = url::Url::parse(endpoint) else { return false };
    let Some(host) = url.host_str() else { return false };
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (matches!(host, "fcm.googleapis.com" | "updates.push.services.mozilla.com"
                           | "web.push.apple.com" | "push.services.mozilla.com")
            || host.ends_with(".notify.windows.com"))
}

pub async fn send(
    http: &dyn HttpClient,
    vapid: &Vapid,
    endpoint: &str,
    p256dh: &str,
    auth: &str,
    payload: &[u8],
    urgency: &str,
) -> PushOutcome {
    if !supported_endpoint(endpoint) {
        return PushOutcome::Gone;
    }
    let (Some(ua_public), Some(auth_secret)) = (b64url_decode(p256dh), b64url_decode(auth)) else {
        return PushOutcome::Gone;
    };
    let body = match encrypt(payload, &ua_public, &auth_secret) {
        Ok(b) => b,
        Err(e) => return PushOutcome::Failed(e.0),
    };
    let authorization = match vapid.authorization(endpoint) {
        Ok(a) => a,
        Err(e) => return PushOutcome::Failed(e.0),
    };
    let res = http
        .fetch(HttpRequest {
            method: ::http::Method::POST,
            url: endpoint.to_string(),
            headers: vec![
                ("Authorization".into(), authorization),
                ("Content-Encoding".into(), "aes128gcm".into()),
                ("Content-Type".into(), "application/octet-stream".into()),
                ("TTL".into(), "86400".into()),
                ("Urgency".into(), urgency.into()),
            ],
            body: Some(body),
            timeout_ms: 10_000,
        })
        .await;
    match res {
        Ok(r) if (200..300).contains(&r.status) => PushOutcome::Delivered,
        Ok(r) if r.status == 404 || r.status == 410 => PushOutcome::Gone,
        Ok(r) => PushOutcome::Failed(format!(
            "HTTP {}: {}",
            r.status,
            String::from_utf8_lossy(&r.body).chars().take(200).collect::<String>()
        )),
        Err(e) => PushOutcome::Failed(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Verifier;

    fn d(s: &str) -> Vec<u8> {
        b64url_decode(&s.replace([' ', '\n'], "")).unwrap()
    }

    /// RFC 8291 Appendix A / Section 5 test vector.
    #[test]
    fn rfc8291_vector() {
        let plaintext = d("V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24");
        let as_private = d("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw");
        let ua_public = d("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4");
        let auth = d("BTBZMqHH6r4Tts7J_aSIgg");
        let salt: [u8; 16] = d("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let secret = SecretKey::from_slice(&as_private).unwrap();
        assert_eq!(
            b64url(secret.public_key().to_sec1_point(false).as_bytes()),
            "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"
        );
        let out = encrypt_with(&plaintext, &ua_public, &auth, &secret, &salt).unwrap();
        let header = d("DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z 9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml mlMoZIIgDll6e3vCYLocInmYWAmS6Tlz AC8wEqKK6PBru3jl7A8");
        let ciphertext = d("8pfeW0KbunFT06SuDKoJH9Ql87S1QUrd irN6GcG7sFz1y1sqLgVi1VhjVkHsUoEs bI_0LpXMuGvnzQ");
        assert_eq!(header.len(), 86);
        assert_eq!(&out[..86], header.as_slice());
        assert_eq!(&out[86..], ciphertext.as_slice());
    }

    #[test]
    fn random_encryption_has_expected_shape() {
        let ua = random_secret_key();
        let ua_pub = ua.public_key().to_sec1_point(false);
        let out = encrypt(b"{}", ua_pub.as_bytes(), &[7u8; 16]).unwrap();
        assert_eq!(out.len(), 86 + 2 + 1 + 16);
        assert_eq!(&out[16..20], &4096u32.to_be_bytes());
        assert_eq!(out[20], 65);
    }

    #[test]
    fn vapid_jwt_verifies() {
        let key = random_secret_key();
        let v = Vapid::from_keys(&b64url(&key.to_bytes()), "mailto:support@wireshock.com").unwrap();
        let jwt = v.jwt("https://fcm.googleapis.com/fcm/send/abc", 1_700_000_000).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: serde_json::Value = serde_json::from_slice(&b64url_decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["sub"], "mailto:support@wireshock.com");
        let sig = Signature::from_slice(&b64url_decode(parts[2]).unwrap()).unwrap();
        let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(&b64url_decode(&v.public_key).unwrap()).unwrap();
        vk.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig).unwrap();
    }

    #[test]
    fn generated_keys_roundtrip() {
        let (private, public) = Vapid::generate();
        assert_eq!(Vapid::from_keys(&private, "mailto:a@b.c").unwrap().public_key, public);
    }

    /// `cargo test -p wireshock-backend gen_vapid_keys -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn gen_vapid_keys() {
        let (private, public) = Vapid::generate();
        println!("VAPID_PRIVATE_KEY={private}");
        println!("VAPID_PUBLIC_KEY={public}");
        println!("MASTER_KEY={}", b64url(&random_bytes::<32>()));
    }
}
