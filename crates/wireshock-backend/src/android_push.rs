//! FCM transport for the Android app. Mail details are encrypted per
//! installation; the delivery provider sees only a token and ciphertext.
use std::cell::RefCell;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::platform::{HttpClient, HttpRequest, Runtime};
use crate::push::PushOutcome;
use crate::util::{b64url, b64url_decode, now_ms, random_bytes};

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const MAX_AGE_MS: i64 = 35 * 24 * 3600 * 1000;

#[derive(Clone, Deserialize)]
struct ServiceAccount {
    project_id: String,
    client_email: String,
    private_key: String,
}

#[derive(Clone)]
pub struct AndroidPush {
    service: ServiceAccount,
    app_id: String,
    api_key: String,
    sender_id: String,
}

#[derive(Serialize)]
pub struct AndroidClient<'a> {
    project_id: &'a str,
    app_id: &'a str,
    sender_id: &'a str,
    api_key: &'a str,
}

#[derive(Deserialize)]
pub struct Registration {
    pub installation: String,
    pub token: String,
    pub key: String,
}

impl Registration {
    pub fn valid(&self) -> bool {
        self.installation.len() == 36
            && self
                .installation
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b'-')
            && (20..=512).contains(&self.token.len())
            && self
                .token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-:".contains(&b))
            && b64url_decode(&self.key).is_some_and(|k| k.len() == 32)
            && self.key.len() == 43
    }
}

#[derive(Deserialize)]
pub struct Subscription {
    pub token: String,
    pub key: String,
}

struct CachedToken {
    client: String,
    value: String,
    expires_at: i64,
}

thread_local! {
    static ACCESS_TOKEN: RefCell<Option<CachedToken>> = const { RefCell::new(None) };
}

impl AndroidPush {
    pub fn new(service_account_json: &str, app_id: &str, api_key: &str) -> Option<Self> {
        let service: ServiceAccount = serde_json::from_str(service_account_json).ok()?;
        let parts: Vec<_> = app_id.split(':').collect();
        if parts.len() != 4
            || parts[0] != "1"
            || parts[1].is_empty()
            || !parts[1].bytes().all(|b| b.is_ascii_digit())
            || parts[2] != "android"
            || parts[3].is_empty()
            || api_key.is_empty()
            || service.project_id.is_empty()
            || !service
                .project_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
        Some(Self {
            service,
            app_id: app_id.into(),
            api_key: api_key.into(),
            sender_id: parts[1].into(),
        })
    }

    pub fn client(&self) -> AndroidClient<'_> {
        AndroidClient {
            project_id: &self.service.project_id,
            app_id: &self.app_id,
            sender_id: &self.sender_id,
            api_key: &self.api_key,
        }
    }

    pub fn active_since() -> i64 {
        now_ms() - MAX_AGE_MS
    }

    pub async fn token(&self, http: &dyn HttpClient) -> Result<String, &'static str> {
        let now = now_ms() / 1000;
        if let Some(token) = ACCESS_TOKEN.with_borrow(|cached| {
            cached
                .as_ref()
                .filter(|t| t.client == self.service.client_email && t.expires_at > now + 60)
                .map(|t| t.value.clone())
        }) {
            return Ok(token);
        }
        let header = b64url(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = b64url(
            json!({
                "iss": self.service.client_email,
                "scope": "https://www.googleapis.com/auth/firebase.messaging",
                "aud": TOKEN_URL,
                "iat": now,
                "exp": now + 3600,
            })
            .to_string()
            .as_bytes(),
        );
        let signed = format!("{header}.{claims}");
        let key = rsa::PrivateKey::from_pkcs8_pem(&self.service.private_key)
            .map_err(|_| "invalid Android push private key")?;
        let signer = rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha256>::new(key);
        let signature = signer.sign(signed.as_bytes());
        let assertion = format!("{signed}.{}", b64url(&signature.to_bytes()));
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer")
            .append_pair("assertion", &assertion)
            .finish();
        let response = http
            .fetch(HttpRequest {
                method: http::Method::POST,
                url: TOKEN_URL.into(),
                headers: vec![(
                    "Content-Type".into(),
                    "application/x-www-form-urlencoded".into(),
                )],
                body: Some(body.into_bytes()),
                timeout_ms: 10_000,
            })
            .await
            .map_err(|_| "Android push authentication request failed")?;
        if response.status != 200 {
            return Err("Android push credentials were rejected");
        }
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
            expires_in: i64,
        }
        let token: Token = serde_json::from_slice(&response.body)
            .map_err(|_| "invalid Android push access token response")?;
        ACCESS_TOKEN.with_borrow_mut(|cached| {
            *cached = Some(CachedToken {
                client: self.service.client_email.clone(),
                value: token.access_token.clone(),
                expires_at: now + token.expires_in.clamp(0, 3600),
            });
        });
        Ok(token.access_token)
    }

    pub async fn send(
        &self,
        http: &dyn HttpClient,
        bearer: &str,
        sub: &Subscription,
        message: &Value,
        retry: Option<&dyn Runtime>,
    ) -> PushOutcome {
        let Some(payload) = encrypt(&sub.key, message) else {
            return PushOutcome::Gone;
        };
        let body = json!({
            "message": {
                "token": sub.token,
                "data": {"sealed": payload},
                "android": {"priority": "high", "ttl": "3600s"},
            }
        })
        .to_string();
        let request = HttpRequest {
            method: http::Method::POST,
            url: format!(
                "https://fcm.googleapis.com/v1/projects/{}/messages:send",
                self.service.project_id
            ),
            headers: vec![
                ("Authorization".into(), format!("Bearer {bearer}")),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: Some(body.into_bytes()),
            timeout_ms: 10_000,
        };
        let mut response = http.fetch(request.clone()).await;
        if let Some(runtime) = retry {
            // Retry a transport failure or FCM INTERNAL once. Unavailable
            // and quota errors require server-provided retry timing.
            if response.as_ref().map_or(true, |r| r.status == 500) {
                runtime
                    .sleep(10_000 + u64::from(random_bytes::<1>()[0]) * 4)
                    .await;
                response = http.fetch(request).await;
            }
        }
        match response {
            Ok(r) if (200..300).contains(&r.status) => PushOutcome::Delivered,
            Ok(r)
                if r.status == 404
                    && serde_json::from_slice::<Value>(&r.body)
                        .ok()
                        .and_then(|v| {
                            v.pointer("/error/details")
                                .and_then(Value::as_array)
                                .cloned()
                        })
                        .is_some_and(|details| {
                            details.iter().any(|d| d["errorCode"] == "UNREGISTERED")
                        }) =>
            {
                PushOutcome::Gone
            }
            Ok(r) => PushOutcome::Failed(format!("Android push HTTP {}", r.status)),
            Err(_) => PushOutcome::Failed("Android push connection failed".into()),
        }
    }
}

fn encrypt(key: &str, payload: &Value) -> Option<String> {
    let key = b64url_decode(key)?;
    let cipher = Aes256Gcm::new_from_slice(&key).ok()?;
    let nonce = random_bytes::<12>();
    let encrypted = cipher
        .encrypt(Nonce::from_slice(&nonce), payload.to_string().as_bytes())
        .ok()?;
    let mut sealed = nonce.to_vec();
    sealed.extend_from_slice(&encrypted);
    Some(b64url(&sealed))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct PushEndpoint;

    #[async_trait::async_trait(?Send)]
    impl HttpClient for PushEndpoint {
        async fn fetch(
            &self,
            request: HttpRequest,
        ) -> Result<crate::platform::HttpResponse, String> {
            assert_eq!(
                request.url,
                "https://fcm.googleapis.com/v1/projects/mail-project/messages:send"
            );
            assert!(request
                .headers
                .contains(&("Authorization".into(), "Bearer test-token".into())));
            let raw = request.body.unwrap();
            let body: Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(body["message"]["android"]["priority"], "high");
            assert_eq!(body["message"]["token"], "test-device-token-12345");
            let data = body["message"]["data"].as_object().unwrap();
            assert_eq!(data.len(), 1);
            assert!(!String::from_utf8(raw).unwrap().contains("Private subject"));
            let sealed = b64url_decode(data["sealed"].as_str().unwrap()).unwrap();
            let (nonce, encrypted) = sealed.split_at(12);
            let cipher = Aes256Gcm::new_from_slice(&[7; 32]).unwrap();
            let plaintext = cipher.decrypt(Nonce::from_slice(nonce), encrypted).unwrap();
            let payload: Value = serde_json::from_slice(&plaintext).unwrap();
            assert_eq!(
                payload,
                json!({"message_id": 42, "subject": "Private subject"})
            );
            Ok(crate::platform::HttpResponse {
                status: 200,
                body: vec![],
            })
        }
    }

    #[test]
    fn sends_only_sealed_actionable_data_at_high_priority() {
        use futures_util::FutureExt;
        let config = AndroidPush::new(
            r#"{"project_id":"mail-project","client_email":"test@example.test","private_key":"unused"}"#,
            "1:1234:android:abc",
            "client-api-key",
        ).unwrap();
        let sub = Subscription {
            token: "test-device-token-12345".into(),
            key: b64url(&[7; 32]),
        };
        let message = json!({"message_id": 42, "subject": "Private subject"});
        let outcome = config
            .send(&PushEndpoint, "test-token", &sub, &message, None)
            .now_or_never();
        assert_eq!(outcome, Some(PushOutcome::Delivered));
    }

    #[test]
    fn retries_internal_errors_once_after_a_delay() {
        use futures_util::FutureExt;
        use std::cell::Cell;

        struct FailOnce(Cell<u8>);
        #[async_trait::async_trait(?Send)]
        impl HttpClient for FailOnce {
            async fn fetch(&self, _: HttpRequest) -> Result<crate::platform::HttpResponse, String> {
                let calls = self.0.get();
                self.0.set(calls + 1);
                Ok(crate::platform::HttpResponse {
                    status: if calls == 0 { 500 } else { 200 },
                    body: vec![],
                })
            }
        }

        struct Timer(Cell<u64>);
        #[async_trait::async_trait(?Send)]
        impl Runtime for Timer {
            async fn sleep(&self, ms: u64) {
                self.0.set(ms);
            }
        }

        let config = AndroidPush::new(
            r#"{"project_id":"mail-project","client_email":"test@example.test","private_key":"unused"}"#,
            "1:1234:android:abc",
            "client-api-key",
        ).unwrap();
        let sub = Subscription {
            token: "test-device-token-12345".into(),
            key: b64url(&[7; 32]),
        };
        let endpoint = FailOnce(Cell::new(0));
        let timer = Timer(Cell::new(0));
        let outcome = config
            .send(&endpoint, "test-token", &sub, &json!({}), Some(&timer))
            .now_or_never();
        assert_eq!(outcome, Some(PushOutcome::Delivered));
        assert_eq!(endpoint.0.get(), 2);
        assert!(timer.0.get() >= 10_000);
    }

    #[test]
    fn encrypted_payload_round_trips_and_rejects_other_keys() {
        let key = random_bytes::<32>();
        let payload = json!({"message_id": 123, "title": "WireShock"});
        let sealed = b64url_decode(&encrypt(&b64url(&key), &payload).unwrap()).unwrap();
        let (nonce, encrypted) = sealed.split_at(12);
        let correct = Aes256Gcm::new_from_slice(&key).unwrap();
        let plaintext = correct
            .decrypt(Nonce::from_slice(nonce), encrypted)
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&plaintext).unwrap(),
            payload
        );
        let wrong = Aes256Gcm::new_from_slice(&random_bytes::<32>()).unwrap();
        assert!(wrong.decrypt(Nonce::from_slice(nonce), encrypted).is_err());
    }
}
