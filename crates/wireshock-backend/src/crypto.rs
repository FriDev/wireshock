//! Credential encryption at rest.
//!
//! Per-tenant key = HKDF-SHA256(ikm = MASTER_KEY, salt = "wireshock/creds/v1",
//! info = tenant id). Ciphertext layout (base64 in storage):
//! `0x01 || nonce(12) || AES-256-GCM(plaintext, aad)`; the AAD binds a blob
//! to its row (account id), so blobs cannot be swapped between accounts.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;

use crate::util::{b64, b64_decode, random_bytes};

const VERSION: u8 = 1;
const SALT: &[u8] = b"wireshock/creds/v1";

/// Fixed key used only in dev mode when no master key is configured.
pub const DEV_MASTER_KEY: &str = "wireshock-dev-master-key-do-not-use-in-production";

#[derive(Clone)]
pub struct CredCipher {
    cipher: Aes256Gcm,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CryptoError;

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("decryption failed")
    }
}

/// Accept base64/base64url encoded keys (≥ 32 bytes) or raw strings.
fn master_key_bytes(master: &str) -> Vec<u8> {
    match b64_decode(master) {
        Some(k) if k.len() >= 32 => k,
        _ => master.as_bytes().to_vec(),
    }
}

impl CredCipher {
    pub fn derive(master_key: &str, tenant_id: &str) -> Self {
        let ikm = master_key_bytes(master_key);
        let hk = Hkdf::<Sha256>::new(Some(SALT), &ikm);
        let mut okm = [0u8; 32];
        hk.expand(tenant_id.as_bytes(), &mut okm)
            .expect("32 bytes is a valid HKDF length");
        Self {
            cipher: Aes256Gcm::new_from_slice(&okm).expect("valid key length"),
        }
    }

    pub fn encrypt(&self, plaintext: &[u8], aad: &str) -> String {
        let nonce = random_bytes::<12>();
        let ct = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .expect("AES-GCM encryption cannot fail for in-memory buffers");
        let mut out = Vec::with_capacity(1 + 12 + ct.len());
        out.push(VERSION);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        b64(&out)
    }

    pub fn decrypt(&self, blob: &str, aad: &str) -> Result<Vec<u8>, CryptoError> {
        let raw = b64_decode(blob).ok_or(CryptoError)?;
        if raw.len() < 1 + 12 + 16 || raw[0] != VERSION {
            return Err(CryptoError);
        }
        self.cipher
            .decrypt(
                Nonce::from_slice(&raw[1..13]),
                Payload {
                    msg: &raw[13..],
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| CryptoError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_binding() {
        let c = CredCipher::derive("bWFzdGVyLWtleS1tYXN0ZXIta2V5LW1hc3Rlci1rZXktMTIzNA", "usr_1");
        let blob = c.encrypt(b"{\"type\":\"password\"}", "acc_1");
        assert_eq!(c.decrypt(&blob, "acc_1").unwrap(), b"{\"type\":\"password\"}");
        // Wrong AAD (row swap) fails.
        assert_eq!(c.decrypt(&blob, "acc_2"), Err(CryptoError));
        // Other tenant's key fails.
        let other = CredCipher::derive("bWFzdGVyLWtleS1tYXN0ZXIta2V5LW1hc3Rlci1rZXktMTIzNA", "usr_2");
        assert_eq!(other.decrypt(&blob, "acc_1"), Err(CryptoError));
        // Nonces are random.
        assert_ne!(blob, c.encrypt(b"{\"type\":\"password\"}", "acc_1"));
    }

    #[test]
    fn rejects_garbage() {
        let c = CredCipher::derive(DEV_MASTER_KEY, "t");
        assert!(c.decrypt("not base64!!", "a").is_err());
        assert!(c.decrypt(&b64(&[1u8; 20]), "a").is_err());
    }
}
