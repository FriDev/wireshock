//! WebAuthn Level 3 relying-party verification (pure, natively testable).
//!
//! We request `attestation: "none"`, so attestation statements are not
//! verified (any `fmt` is accepted and treated as self-asserted). Supported
//! credential algorithms: ES256 (-7), EdDSA/Ed25519 (-8), RS256 (-257).

use ciborium::value::Value;
use serde::Deserialize;
use serde_json::Value as Json;

use crate::util::{b64url_decode, ct_eq, sha256};

pub const ALG_ES256: i64 = -7;
pub const ALG_EDDSA: i64 = -8;
pub const ALG_RS256: i64 = -257;

pub const FLAG_UP: u8 = 0x01;
pub const FLAG_UV: u8 = 0x04;
pub const FLAG_BE: u8 = 0x08;
pub const FLAG_BS: u8 = 0x10;
pub const FLAG_AT: u8 = 0x40;
pub const FLAG_ED: u8 = 0x80;

#[derive(Debug, PartialEq, Eq)]
pub struct WebauthnError(pub String);

impl std::fmt::Display for WebauthnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

type Result<T> = std::result::Result<T, WebauthnError>;

fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(WebauthnError(msg.into()))
}

/// Relying party expectations.
#[derive(Debug, Clone)]
pub struct RelyingParty<'a> {
    pub rp_id: &'a str,
    pub origin: &'a str,
    pub android_origin: Option<String>,
    pub require_user_verification: bool,
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    typ: String,
    challenge: String,
    origin: String,
    #[serde(rename = "crossOrigin", default)]
    cross_origin: Option<bool>,
}

fn verify_client_data(raw: &[u8], typ: &str, challenge: &[u8], rp: &RelyingParty<'_>) -> Result<()> {
    let cd: ClientData =
        serde_json::from_slice(raw).map_err(|_| WebauthnError("malformed clientDataJSON".into()))?;
    if cd.typ != typ {
        return err(format!("unexpected clientData type {}", cd.typ));
    }
    let got = b64url_decode(&cd.challenge).ok_or_else(|| WebauthnError("bad challenge".into()))?;
    if !ct_eq(&got, challenge) {
        return err("challenge mismatch");
    }
    if cd.origin != rp.origin && rp.android_origin.as_deref() != Some(cd.origin.as_str()) {
        return err(format!("unexpected origin {}", cd.origin));
    }
    if cd.cross_origin == Some(true) {
        return err("cross-origin ceremonies are not allowed");
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct AttestedCredential {
    pub aaguid: [u8; 16],
    pub credential_id: Vec<u8>,
    pub public_key: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct AuthenticatorData {
    pub rp_id_hash: [u8; 32],
    pub flags: u8,
    pub sign_count: u32,
    pub attested: Option<AttestedCredential>,
}

impl AuthenticatorData {
    pub fn user_present(&self) -> bool {
        self.flags & FLAG_UP != 0
    }
    pub fn user_verified(&self) -> bool {
        self.flags & FLAG_UV != 0
    }
    pub fn backup_eligible(&self) -> bool {
        self.flags & FLAG_BE != 0
    }
    pub fn backed_up(&self) -> bool {
        self.flags & FLAG_BS != 0
    }
}

pub fn parse_authenticator_data(b: &[u8]) -> Result<AuthenticatorData> {
    if b.len() < 37 {
        return err("authenticatorData too short");
    }
    let mut rp_id_hash = [0u8; 32];
    rp_id_hash.copy_from_slice(&b[..32]);
    let flags = b[32];
    let sign_count = u32::from_be_bytes([b[33], b[34], b[35], b[36]]);
    let mut attested = None;
    if flags & FLAG_AT != 0 {
        let rest = &b[37..];
        if rest.len() < 18 {
            return err("attested credential data truncated");
        }
        let mut aaguid = [0u8; 16];
        aaguid.copy_from_slice(&rest[..16]);
        let len = u16::from_be_bytes([rest[16], rest[17]]) as usize;
        let rest = &rest[18..];
        if rest.len() < len || len == 0 || len > 1023 {
            return err("bad credential id length");
        }
        let credential_id = rest[..len].to_vec();
        let mut key_bytes = &rest[len..];
        let before = key_bytes.len();
        let _: Value = ciborium::de::from_reader(&mut key_bytes)
            .map_err(|_| WebauthnError("bad credential public key".into()))?;
        let consumed = before - key_bytes.len();
        let public_key = rest[len..len + consumed].to_vec();
        if flags & FLAG_ED == 0 && !key_bytes.is_empty() {
            return err("trailing bytes in authenticatorData");
        }
        attested = Some(AttestedCredential {
            aaguid,
            credential_id,
            public_key,
        });
    }
    Ok(AuthenticatorData {
        rp_id_hash,
        flags,
        sign_count,
        attested,
    })
}

fn check_auth_data(ad: &AuthenticatorData, rp: &RelyingParty<'_>) -> Result<()> {
    if !ct_eq(&ad.rp_id_hash, &sha256(rp.rp_id.as_bytes())) {
        return err("rpIdHash mismatch");
    }
    if !ad.user_present() {
        return err("user presence flag not set");
    }
    if rp.require_user_verification && !ad.user_verified() {
        return err("user verification required");
    }
    if ad.backed_up() && !ad.backup_eligible() {
        return err("invalid backup flags");
    }
    Ok(())
}

/// Parsed COSE_Key of a supported algorithm.
pub enum CoseKey {
    Es256(p256::ecdsa::VerifyingKey),
    EdDsa(ed25519_dalek::VerifyingKey),
    Rs256(rsa::PublicKey),
}

fn map_get(m: &[(Value, Value)], key: i64) -> Option<&Value> {
    m.iter().find_map(|(k, v)| match k {
        Value::Integer(i) if i128::from(*i) == key as i128 => Some(v),
        _ => None,
    })
}

fn as_int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Integer(i)) => i64::try_from(i128::from(*i)).ok(),
        _ => None,
    }
}

fn as_bytes(v: Option<&Value>) -> Option<&[u8]> {
    match v {
        Some(Value::Bytes(b)) => Some(b),
        _ => None,
    }
}

impl CoseKey {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let v: Value = ciborium::de::from_reader(bytes)
            .map_err(|_| WebauthnError("malformed COSE key".into()))?;
        let Value::Map(m) = v else {
            return err("COSE key is not a map");
        };
        let kty = as_int(map_get(&m, 1));
        let alg = as_int(map_get(&m, 3));
        match (kty, alg) {
            (Some(2), Some(ALG_ES256)) => {
                if as_int(map_get(&m, -1)) != Some(1) {
                    return err("unsupported EC curve");
                }
                let x = as_bytes(map_get(&m, -2)).ok_or_else(|| WebauthnError("missing x".into()))?;
                let y = as_bytes(map_get(&m, -3)).ok_or_else(|| WebauthnError("missing y".into()))?;
                if x.len() != 32 || y.len() != 32 {
                    return err("bad EC coordinates");
                }
                let mut sec1 = Vec::with_capacity(65);
                sec1.push(0x04);
                sec1.extend_from_slice(x);
                sec1.extend_from_slice(y);
                let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(&sec1)
                    .map_err(|_| WebauthnError("invalid P-256 point".into()))?;
                Ok(CoseKey::Es256(key))
            }
            (Some(1), Some(ALG_EDDSA)) => {
                if as_int(map_get(&m, -1)) != Some(6) {
                    return err("unsupported OKP curve");
                }
                let x = as_bytes(map_get(&m, -2)).ok_or_else(|| WebauthnError("missing x".into()))?;
                let arr: [u8; 32] = x.try_into().map_err(|_| WebauthnError("bad Ed25519 key".into()))?;
                let key = ed25519_dalek::VerifyingKey::from_bytes(&arr)
                    .map_err(|_| WebauthnError("invalid Ed25519 key".into()))?;
                Ok(CoseKey::EdDsa(key))
            }
            (Some(3), Some(ALG_RS256)) => {
                let n = as_bytes(map_get(&m, -1)).ok_or_else(|| WebauthnError("missing n".into()))?;
                let e = as_bytes(map_get(&m, -2)).ok_or_else(|| WebauthnError("missing e".into()))?;
                if n.len() < 256 {
                    return err("RSA keys below 2048 bits are not accepted");
                }
                let key = crate::util::rsa_public_key(n, e)
                    .ok_or_else(|| WebauthnError("invalid RSA public key".into()))?;
                Ok(CoseKey::Rs256(key))
            }
            _ => err(format!("unsupported COSE key (kty {kty:?}, alg {alg:?})")),
        }
    }

    pub fn alg(&self) -> i64 {
        match self {
            CoseKey::Es256(_) => ALG_ES256,
            CoseKey::EdDsa(_) => ALG_EDDSA,
            CoseKey::Rs256(_) => ALG_RS256,
        }
    }

    pub fn verify(&self, message: &[u8], signature: &[u8]) -> Result<()> {
        let ok = match self {
            CoseKey::Es256(k) => {
                use p256::ecdsa::signature::Verifier;
                let sig = p256::ecdsa::Signature::from_der(signature)
                    .or_else(|_| p256::ecdsa::Signature::from_slice(signature))
                    .map_err(|_| WebauthnError("malformed ECDSA signature".into()))?;
                // Accept high-S signatures (authenticators are not required to normalise).
                let sig = sig.normalize_s();
                k.verify(message, &sig).is_ok()
            }
            CoseKey::EdDsa(k) => {
                let arr: [u8; 64] = signature
                    .try_into()
                    .map_err(|_| WebauthnError("malformed Ed25519 signature".into()))?;
                k.verify_strict(message, &ed25519_dalek::Signature::from_bytes(&arr)).is_ok()
            }
            CoseKey::Rs256(k) => {
                use rsa::signature::Verifier;
                let vk = rsa::pkcs1v15::VerifyingKey::<rsa::sha2::Sha256>::new(k.clone());
                match rsa::pkcs1v15::Signature::try_from(signature) {
                    Ok(sig) => vk.verify(message, &sig).is_ok(),
                    Err(_) => false,
                }
            }
        };
        if ok {
            Ok(())
        } else {
            err("signature verification failed")
        }
    }
}

fn field_bytes(cred: &Json, path: &[&str]) -> Result<Vec<u8>> {
    let mut v = cred;
    for p in path {
        v = v.get(p).ok_or_else(|| WebauthnError(format!("missing {}", path.join("."))))?;
    }
    let s = v
        .as_str()
        .ok_or_else(|| WebauthnError(format!("{} is not a string", path.join("."))))?;
    b64url_decode(s).ok_or_else(|| WebauthnError(format!("{} is not base64url", path.join("."))))
}

/// The credential id (`rawId`, falling back to `id`) of a response JSON.
pub fn credential_id(cred: &Json) -> Result<Vec<u8>> {
    field_bytes(cred, &["rawId"]).or_else(|_| field_bytes(cred, &["id"]))
}

#[derive(Debug, Clone)]
pub struct Registration {
    pub credential_id: Vec<u8>,
    /// COSE_Key bytes to store.
    pub public_key: Vec<u8>,
    pub alg: i64,
    pub sign_count: u32,
    pub aaguid: [u8; 16],
    pub transports: Vec<String>,
    pub user_verified: bool,
    pub backup_eligible: bool,
    pub backed_up: bool,
}

/// Verify a `RegistrationResponseJSON` (navigator.credentials.create()).
pub fn verify_registration(cred: &Json, challenge: &[u8], rp: &RelyingParty<'_>) -> Result<Registration> {
    if cred.get("type").and_then(Json::as_str) != Some("public-key") {
        return err("credential type must be public-key");
    }
    let client_data = field_bytes(cred, &["response", "clientDataJSON"])?;
    verify_client_data(&client_data, "webauthn.create", challenge, rp)?;

    let att_obj = field_bytes(cred, &["response", "attestationObject"])?;
    let v: Value = ciborium::de::from_reader(att_obj.as_slice())
        .map_err(|_| WebauthnError("malformed attestationObject".into()))?;
    let Value::Map(m) = v else {
        return err("attestationObject is not a map");
    };
    let auth_data = m
        .iter()
        .find_map(|(k, v)| match (k, v) {
            (Value::Text(t), Value::Bytes(b)) if t == "authData" => Some(b.clone()),
            _ => None,
        })
        .ok_or_else(|| WebauthnError("attestationObject missing authData".into()))?;

    let ad = parse_authenticator_data(&auth_data)?;
    check_auth_data(&ad, rp)?;
    let attested = ad
        .attested
        .clone()
        .ok_or_else(|| WebauthnError("no attested credential data".into()))?;
    let key = CoseKey::parse(&attested.public_key)?;

    let id = credential_id(cred)?;
    if !ct_eq(&id, &attested.credential_id) {
        return err("credential id mismatch");
    }
    let transports = cred
        .pointer("/response/transports")
        .or_else(|| cred.get("transports"))
        .and_then(Json::as_array)
        .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
        .unwrap_or_default();

    Ok(Registration {
        credential_id: attested.credential_id,
        public_key: attested.public_key,
        alg: key.alg(),
        sign_count: ad.sign_count,
        aaguid: attested.aaguid,
        transports,
        user_verified: ad.user_verified(),
        backup_eligible: ad.backup_eligible(),
        backed_up: ad.backed_up(),
    })
}

#[derive(Debug, Clone)]
pub struct Assertion {
    pub credential_id: Vec<u8>,
    pub new_sign_count: u32,
    pub user_verified: bool,
    pub backed_up: bool,
    pub user_handle: Option<Vec<u8>>,
}

/// Verify an `AuthenticationResponseJSON` (navigator.credentials.get()).
pub fn verify_authentication(
    cred: &Json,
    challenge: &[u8],
    rp: &RelyingParty<'_>,
    stored_public_key: &[u8],
    stored_sign_count: u32,
) -> Result<Assertion> {
    if cred.get("type").and_then(Json::as_str) != Some("public-key") {
        return err("credential type must be public-key");
    }
    let client_data = field_bytes(cred, &["response", "clientDataJSON"])?;
    verify_client_data(&client_data, "webauthn.get", challenge, rp)?;
    let auth_data = field_bytes(cred, &["response", "authenticatorData"])?;
    let signature = field_bytes(cred, &["response", "signature"])?;
    let ad = parse_authenticator_data(&auth_data)?;
    check_auth_data(&ad, rp)?;

    let mut signed = auth_data.clone();
    signed.extend_from_slice(&sha256(&client_data));
    CoseKey::parse(stored_public_key)?.verify(&signed, &signature)?;

    if (ad.sign_count != 0 || stored_sign_count != 0) && ad.sign_count <= stored_sign_count {
        return err("signature counter did not increase (possible cloned authenticator)");
    }
    let user_handle = cred
        .pointer("/response/userHandle")
        .and_then(Json::as_str)
        .filter(|s| !s.is_empty())
        .and_then(b64url_decode);
    Ok(Assertion {
        credential_id: credential_id(cred)?,
        new_sign_count: ad.sign_count,
        user_verified: ad.user_verified(),
        backed_up: ad.backed_up(),
        user_handle,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::b64url;

    // Fixtures from duo-labs/py_webauthn's test suite (real authenticator output).
    const RP: RelyingParty<'static> = RelyingParty {
        rp_id: "localhost",
        origin: "http://localhost:5000",
        android_origin: None,
        require_user_verification: false,
    };

    fn ch(s: &str) -> Vec<u8> {
        b64url_decode(s).unwrap()
    }

    #[test]
    fn android_origin_requires_the_configured_signing_digest() {
        let origin = "android:apk-key-hash:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let raw = serde_json::json!({
            "type": "webauthn.get", "challenge": "AQ", "origin": origin,
        }).to_string();
        assert!(verify_client_data(raw.as_bytes(), "webauthn.get", &[1], &RP).is_err());
        let rp = RelyingParty { android_origin: Some(origin.into()), ..RP };
        assert!(verify_client_data(raw.as_bytes(), "webauthn.get", &[1], &rp).is_ok());
        assert!(verify_client_data(raw.as_bytes(), "webauthn.get", &[2], &rp).is_err());
    }

    #[test]
    fn registration_none_attestation_es256() {
        let cred: Json = serde_json::from_str(r#"{
            "id": "9y1xA8Tmg1FEmT-c7_fvWZ_uoTuoih3OvR45_oAK-cwHWhAbXrl2q62iLVTjiyEZ7O7n-CROOY494k7Q3xrs_w",
            "rawId": "9y1xA8Tmg1FEmT-c7_fvWZ_uoTuoih3OvR45_oAK-cwHWhAbXrl2q62iLVTjiyEZ7O7n-CROOY494k7Q3xrs_w",
            "response": {
                "attestationObject": "o2NmbXRkbm9uZWdhdHRTdG10oGhhdXRoRGF0YVjESZYN5YgOjGh0NBcPZHZgW4_krrmihjLHmVzzuoMdl2NFAAAAFwAAAAAAAAAAAAAAAAAAAAAAQPctcQPE5oNRRJk_nO_371mf7qE7qIodzr0eOf6ACvnMB1oQG165dqutoi1U44shGezu5_gkTjmOPeJO0N8a7P-lAQIDJiABIVggSFbUJF-42Ug3pdM8rDRFu_N5oiVEysPDB6n66r_7dZAiWCDUVnB39FlGypL-qAoIO9xWHtJygo2jfDmHl-_eKFRLDA",
                "clientDataJSON": "eyJ0eXBlIjoid2ViYXV0aG4uY3JlYXRlIiwiY2hhbGxlbmdlIjoiVHdON240V1R5R0tMYzRaWS1xR3NGcUtuSE00bmdscXN5VjBJQ0psTjJUTzlYaVJ5RnRya2FEd1V2c3FsLWdrTEpYUDZmbkYxTWxyWjUzTW00UjdDdnciLCJvcmlnaW4iOiJodHRwOi8vbG9jYWxob3N0OjUwMDAiLCJjcm9zc09yaWdpbiI6ZmFsc2V9"
            },
            "type": "public-key",
            "clientExtensionResults": {},
            "transports": ["nfc", "usb"]
        }"#).unwrap();
        let challenge = ch("TwN7n4WTyGKLc4ZY-qGsFqKnHM4nglqsyV0ICJlN2TO9XiRyFtrkaDwUvsql-gkLJXP6fnF1MlrZ53Mm4R7Cvw");
        let reg = verify_registration(&cred, &challenge, &RP).unwrap();
        assert_eq!(reg.alg, ALG_ES256);
        assert_eq!(reg.sign_count, 23);
        assert_eq!(
            b64url(&reg.public_key),
            "pQECAyYgASFYIEhW1CRfuNlIN6XTPKw0RbvzeaIlRMrDwwep-uq_-3WQIlgg1FZwd_RZRsqS_qgKCDvcVh7ScoKNo3w5h5fv3ihUSww"
        );
        assert_eq!(reg.transports, vec!["nfc", "usb"]);
        assert!(!reg.backed_up);

        // Wrong challenge / origin / rp id are rejected.
        assert!(verify_registration(&cred, b"nope", &RP).is_err());
        let bad_origin = RelyingParty { origin: "https://evil.example", ..RP };
        assert!(verify_registration(&cred, &challenge, &bad_origin).is_err());
        let bad_rp = RelyingParty { rp_id: "wireshock.com", ..RP };
        assert!(verify_registration(&cred, &challenge, &bad_rp).is_err());
        let uv = RelyingParty { require_user_verification: true, ..RP };
        assert!(verify_registration(&cred, &challenge, &uv).is_ok(), "fixture has UV set");
    }

    #[test]
    fn authentication_es256() {
        let cred: Json = serde_json::from_str(r#"{
            "id": "EDx9FfAbp4obx6oll2oC4-CZuDidRVV4gZhxC529ytlnqHyqCStDUwfNdm1SNHAe3X5KvueWQdAX3x9R1a2b9Q",
            "rawId": "EDx9FfAbp4obx6oll2oC4-CZuDidRVV4gZhxC529ytlnqHyqCStDUwfNdm1SNHAe3X5KvueWQdAX3x9R1a2b9Q",
            "response": {
                "authenticatorData": "SZYN5YgOjGh0NBcPZHZgW4_krrmihjLHmVzzuoMdl2MBAAAATg",
                "clientDataJSON": "eyJjaGFsbGVuZ2UiOiJ4aTMwR1BHQUZZUnhWRHBZMXNNMTBEYUx6VlFHNjZudi1fN1JVYXpIMHZJMll2RzhMWWdERW52TjVmWlpOVnV2RUR1TWk5dGUzVkxxYjQyTjBma0xHQSIsImNsaWVudEV4dGVuc2lvbnMiOnt9LCJoYXNoQWxnb3JpdGhtIjoiU0hBLTI1NiIsIm9yaWdpbiI6Imh0dHA6Ly9sb2NhbGhvc3Q6NTAwMCIsInR5cGUiOiJ3ZWJhdXRobi5nZXQifQ",
                "signature": "MEUCIGisVZOBapCWbnJJvjelIzwpixxIwkjCCb5aCHafQu68AiEA88v-2pJNNApPFwAKFiNuf82-2hBxYW5kGwVweeoxCwo"
            },
            "type": "public-key",
            "clientExtensionResults": {}
        }"#).unwrap();
        let challenge = ch("xi30GPGAFYRxVDpY1sM10DaLzVQG66nv-_7RUazH0vI2YvG8LYgDEnvN5fZZNVuvEDuMi9te3VLqb42N0fkLGA");
        let pk = ch("pQECAyYgASFYIIeDTe-gN8A-zQclHoRnGFWN8ehM1b7yAsa8I8KIvmplIlgg4nFGT5px8o6gpPZZhO01wdy9crDSA_Ngtkx0vGpvPHI");
        let a = verify_authentication(&cred, &challenge, &RP, &pk, 77).unwrap();
        assert_eq!(a.new_sign_count, 78);
        assert!(!a.user_verified);
        // Replayed counter is rejected.
        assert!(verify_authentication(&cred, &challenge, &RP, &pk, 78).is_err());
        // UV required but not performed.
        let uv = RelyingParty { require_user_verification: true, ..RP };
        assert!(verify_authentication(&cred, &challenge, &uv, &pk, 77).is_err());
        // Different key fails the signature.
        let other = ch("pQECAyYgASFYIEhW1CRfuNlIN6XTPKw0RbvzeaIlRMrDwwep-uq_-3WQIlgg1FZwd_RZRsqS_qgKCDvcVh7ScoKNo3w5h5fv3ihUSww");
        assert!(verify_authentication(&cred, &challenge, &RP, &other, 0).is_err());
    }

    #[test]
    fn authentication_rs256() {
        let cred: Json = serde_json::from_str(r#"{
            "id": "ZoIKP1JQvKdrYj1bTUPJ2eTUsbLeFkv-X5xJQNr4k6s",
            "rawId": "ZoIKP1JQvKdrYj1bTUPJ2eTUsbLeFkv-X5xJQNr4k6s",
            "response": {
                "authenticatorData": "SZYN5YgOjGh0NBcPZHZgW4_krrmihjLHmVzzuoMdl2MFAAAAAQ",
                "clientDataJSON": "eyJ0eXBlIjoid2ViYXV0aG4uZ2V0IiwiY2hhbGxlbmdlIjoiaVBtQWkxUHAxWEw2b0FncTNQV1p0WlBuWmExekZVRG9HYmFRMF9LdlZHMWxGMnMzUnRfM280dVN6Y2N5MHRtY1RJcFRUVDRCVTFULUk0bWFhdm5kalEiLCJvcmlnaW4iOiJodHRwOi8vbG9jYWxob3N0OjUwMDAiLCJjcm9zc09yaWdpbiI6ZmFsc2V9",
                "signature": "iOHKX3erU5_OYP_r_9HLZ-CexCE4bQRrxM8WmuoKTDdhAnZSeTP0sjECjvjfeS8MJzN1ArmvV0H0C3yy_FdRFfcpUPZzdZ7bBcmPh1XPdxRwY747OrIzcTLTFQUPdn1U-izCZtP_78VGw9pCpdMsv4CUzZdJbEcRtQuRS03qUjqDaovoJhOqEBmxJn9Wu8tBi_Qx7A33RbYjlfyLm_EDqimzDZhyietyop6XUcpKarKqVH0M6mMrM5zTjp8xf3W7odFCadXEJg-ERZqFM0-9Uup6kJNLbr6C5J4NDYmSm3HCSA6lp2iEiMPKU8Ii7QZ61kybXLxsX4w4Dm3fOLjmDw",
                "userHandle": "T1RWa1l6VXdPRFV0WW1NNVlTMDBOVEkxTFRnd056Z3RabVZpWVdZNFpEVm1ZMk5p"
            },
            "type": "public-key",
            "clientExtensionResults": {}
        }"#).unwrap();
        let challenge = ch("iPmAi1Pp1XL6oAgq3PWZtZPnZa1zFUDoGbaQ0_KvVG1lF2s3Rt_3o4uSzccy0tmcTIpTTT4BU1T-I4maavndjQ");
        let pk = ch("pAEDAzkBACBZAQDfV20epzvQP-HtcdDpX-cGzdOxy73WQEvsU7Dnr9UWJophEfpngouvgnRLXaEUn_d8HGkp_HIx8rrpkx4BVs6X_B6ZjhLlezjIdJbLbVeb92BaEsmNn1HW2N9Xj2QM8cH-yx28_vCjf82ahQ9gyAr552Bn96G22n8jqFRQKdVpO-f-bvpvaP3IQ9F5LCX7CUaxptgbog1SFO6FI6ob5SlVVB00lVXsaYg8cIDZxCkkENkGiFPgwEaZ7995SCbiyCpUJbMqToLMgojPkAhWeyktu7TlK6UBWdJMHc3FPAIs0lH_2_2hKS-mGI1uZAFVAfW1X-mzKL0czUm2P1UlUox7IUMBAAE");
        let uv = RelyingParty { require_user_verification: true, ..RP };
        let a = verify_authentication(&cred, &challenge, &uv, &pk, 0).unwrap();
        assert_eq!(a.new_sign_count, 1);
        assert!(a.user_verified);
        assert!(a.user_handle.is_some());
    }

    #[test]
    fn authentication_eddsa() {
        let cred: Json = serde_json::from_str(r#"{
            "id": "fq9Nj0nS24B5y6Pkw_h3-9GEAEA3-0LBPxE2zvTdLjDqtSeCSNYFe9VMRueSpAZxT3YDc6L1lWXdQNwI-sVNYrefEcRR1Nsb_0jpHE955WEtFud2xxZg3MvoLMxHLet63i5tajd1fHtP7I-00D6cehM8ZWlLp2T3s9lfZgVIFcA",
            "rawId": "fq9Nj0nS24B5y6Pkw_h3-9GEAEA3-0LBPxE2zvTdLjDqtSeCSNYFe9VMRueSpAZxT3YDc6L1lWXdQNwI-sVNYrefEcRR1Nsb_0jpHE955WEtFud2xxZg3MvoLMxHLet63i5tajd1fHtP7I-00D6cehM8ZWlLp2T3s9lfZgVIFcA",
            "response": {
                "authenticatorData": "SZYN5YgOjGh0NBcPZHZgW4_krrmihjLHmVzzuoMdl2MBAAAABw",
                "clientDataJSON": "eyJ0eXBlIjoid2ViYXV0aG4uZ2V0IiwiY2hhbGxlbmdlIjoiZVo0ZWVBM080ank1Rkl6cURhU0o2SkROR3UwYkJjNXpJMURqUV9rTHNvMVdOcWtHNms1bUNZZjFkdFFoVlVpQldaV2xaa3pSNU1GZWVXQ3BKUlVOWHciLCJvcmlnaW4iOiJodHRwOi8vbG9jYWxob3N0OjUwMDAiLCJjcm9zc09yaWdpbiI6ZmFsc2V9",
                "signature": "RRWV8mYDRvK7YdQgdtZD4pJ2dh1D_IWZ_D6jsZo6FHJBoenbj0CVT5nA20vUzlRhN4R6dOEUHmUwP1F8eRBhBg"
            },
            "type": "public-key",
            "clientExtensionResults": {}
        }"#).unwrap();
        let challenge = ch("eZ4eeA3O4jy5FIzqDaSJ6JDNGu0bBc5zI1DjQ_kLso1WNqkG6k5mCYf1dtQhVUiBWZWlZkzR5MFeeWCpJRUNXw");
        let pk = ch("pAEBAycgBiFYIMz6_SUFLiDid2Yhlq0YboyJ-CDrIrNpkPUGmJp4D3Dp");
        let a = verify_authentication(&cred, &challenge, &RP, &pk, 3).unwrap();
        assert_eq!(a.new_sign_count, 7);
    }

    #[test]
    fn authenticator_data_parsing_rejects_short() {
        assert!(parse_authenticator_data(&[0u8; 10]).is_err());
    }
}
