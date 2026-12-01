//! Hosted subscriptions. Stripe owns payment state and purchased quantities.
use ::http::Method;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use wireshock_backend::{
    auth,
    db::UserRow,
    env::Env,
    error::{ApiErr, ApiResult},
    http::{self, Request, Response},
    p,
    platform::{HttpRequest, Tenants},
    router,
    util::now_ms,
};

const WEBHOOK: &str = "/api/billing/webhook";
const PORTAL: &str = "/api/billing/portal";
const CHECKOUT: &str = "/api/billing/checkout";
const STATUS: &str = "/api/billing";
const MIN_ACCOUNTS: u32 = 5;
const MAX_ACCOUNTS: u32 = 999;

struct Stripe {
    key: String,
    price: String,
    portal: String,
    signing_secret: String,
}

impl Stripe {
    fn configure(env: &worker::Env) -> Option<Self> {
        Some(Self {
            key: env.secret("STRIPE_KEY").ok()?.to_string(),
            price: env.var("STRIPE_PRICE").ok()?.to_string(),
            portal: env.var("STRIPE_PORTAL").ok()?.to_string(),
            signing_secret: env.secret("STRIPE_WEBHOOK_SECRET").ok()?.to_string(),
        })
    }

    async fn request(
        &self,
        env: &Env,
        path: &str,
        fields: &[(&str, &str)],
        idempotency: Option<&str>,
    ) -> ApiResult<Value> {
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields.iter().copied())
            .finish();
        let mut headers = vec![
            ("Authorization".into(), format!("Bearer {}", self.key)),
            ("Stripe-Version".into(), "2025-04-30.basil".into()),
        ];
        let (method, body) = if fields.is_empty() {
            (Method::GET, None)
        } else {
            headers.push((
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into(),
            ));
            (Method::POST, Some(encoded.into_bytes()))
        };
        if let Some(key) = idempotency {
            headers.push(("Idempotency-Key".into(), key.into()));
        }
        let r = env
            .http
            .fetch(HttpRequest {
                method,
                url: format!("https://api.stripe.com/v1/{path}"),
                headers,
                body,
                timeout_ms: 8_000,
            })
            .await
            .map_err(|_| unavailable())?;
        if !(200..300).contains(&r.status) {
            log::warn!("Stripe billing request failed with HTTP {}", r.status);
            return Err(unavailable());
        }
        serde_json::from_slice(&r.body).map_err(|_| unavailable())
    }

    async fn subscription(&self, env: &Env, customer: &str) -> ApiResult<(bool, u32)> {
        let mut path = format!("subscriptions?customer={customer}&limit=100");
        let mut manageable = false;
        let mut accounts = 0;
        loop {
            let page = self.request(env, &path, &[], None).await?;
            let subscriptions = page["data"].as_array().ok_or_else(unavailable)?;
            for sub in subscriptions {
                let status = sub["status"].as_str().ok_or_else(unavailable)?;
                for item in sub["items"]["data"].as_array().ok_or_else(unavailable)? {
                    if item["price"]["id"].as_str() != Some(self.price.as_str()) {
                        continue;
                    }
                    manageable = true;
                    if matches!(status, "active" | "trialing" | "past_due") {
                        let quantity = item["quantity"].as_u64().ok_or_else(unavailable)?;
                        accounts = accounts
                            .max(quantity.clamp(MIN_ACCOUNTS.into(), MAX_ACCOUNTS.into()) as u32);
                    }
                }
            }
            if page["has_more"].as_bool() != Some(true) {
                return Ok((manageable, accounts));
            }
            let last = subscriptions
                .last()
                .and_then(|s| s["id"].as_str())
                .ok_or_else(unavailable)?;
            path = format!("subscriptions?customer={customer}&limit=100&starting_after={last}");
        }
    }

    async fn reconcile(&self, env: &Env, customer: &str) -> ApiResult<(bool, u32)> {
        #[derive(Deserialize)]
        struct Revision {
            billing_revision: i64,
        }
        let revision: Option<Revision> = env
            .db
            .first(
                "UPDATE users SET billing_revision = billing_revision + 1
             WHERE stripe_customer = ?1 RETURNING billing_revision",
                p![customer],
            )
            .await?;
        let Some(revision) = revision else {
            return Ok((false, 0));
        };
        let (manageable, accounts) = self.subscription(env, customer).await?;
        env.db.run(
            "UPDATE users SET paid_accounts = ?3 WHERE stripe_customer = ?1 AND billing_revision = ?2",
            p![customer, revision.billing_revision, accounts as i64],
        ).await?;
        Ok((manageable, accounts))
    }

    async fn open_checkout(&self, env: &Env, customer: &str) -> ApiResult<Option<String>> {
        let sessions = self
            .request(
                env,
                &format!("checkout/sessions?customer={customer}&status=open&limit=1"),
                &[],
                None,
            )
            .await?;
        Ok(sessions["data"][0]["url"].as_str().map(str::to_owned))
    }
}

fn unavailable() -> ApiErr {
    ApiErr::new(
        503,
        "billing_unavailable",
        "Billing is temporarily unavailable. Please try again.",
    )
}

fn redirect_url(session: &Value) -> ApiResult<Response> {
    http::json(&json!({ "url": session["url"].as_str().ok_or_else(unavailable)? }))
}

async fn claim_checkout(env: &Env, user: &str) -> ApiResult<i64> {
    #[derive(Deserialize)]
    struct Claim {
        checkout_lock: i64,
    }
    env.db.first::<Claim>(
        "UPDATE users SET checkout_lock = ?2 WHERE id = ?1 AND checkout_lock < ?3 RETURNING checkout_lock",
        p![user, now_ms() + 60_000, now_ms()],
    ).await?.map(|r| r.checkout_lock)
        .ok_or_else(|| ApiErr::conflict("A billing request is already in progress. Try again in a moment."))
}

async fn checkout(stripe: &Stripe, env: &Env, user: UserRow) -> ApiResult<Response> {
    let lock = claim_checkout(env, &user.id).await?;
    let result = checkout_locked(stripe, env, &user.id).await;
    release_checkout(env, &user.id, lock).await?;
    result
}

async fn release_checkout(env: &Env, user: &str, lock: i64) -> ApiResult<()> {
    env.db
        .run(
            "UPDATE users SET checkout_lock = 0 WHERE id = ?1 AND checkout_lock = ?2",
            p![user, lock],
        )
        .await
}

async fn checkout_locked(stripe: &Stripe, env: &Env, user_id: &str) -> ApiResult<Response> {
    let user = env
        .db
        .user_by_id(user_id)
        .await?
        .ok_or_else(ApiErr::unauthorized)?;
    let customer = match user.stripe_customer {
        Some(customer) => customer,
        None => {
            let created = stripe
                .request(
                    env,
                    "customers",
                    &[
                        ("email", &user.email),
                        ("metadata[wireshock_user]", user_id),
                    ],
                    Some(&format!("wireshock-customer-{user_id}")),
                )
                .await?;
            let id = created["id"].as_str().ok_or_else(unavailable)?;
            env.db
                .run(
                    "UPDATE users SET stripe_customer = ?2 WHERE id = ?1",
                    p![user_id, id],
                )
                .await?;
            id.to_owned()
        }
    };
    if stripe.reconcile(env, &customer).await?.0 {
        return portal(stripe, env, &customer).await;
    }
    if let Some(url) = stripe.open_checkout(env, &customer).await? {
        return http::json(&json!({ "url": url }));
    }
    let return_url = format!("{}/#/settings/plan", env.cfg.app_origin);
    let success_url = format!("{}/?billing=success#/settings/plan", env.cfg.app_origin);
    let session = stripe
        .request(
            env,
            "checkout/sessions",
            &[
                ("mode", "subscription"),
                ("customer", &customer),
                ("payment_method_types[]", "card"),
            ("managed_payments[enabled]", "false"),
                ("line_items[0][price]", &stripe.price),
                ("line_items[0][quantity]", "5"),
                ("line_items[0][adjustable_quantity][enabled]", "true"),
                ("line_items[0][adjustable_quantity][minimum]", "5"),
                ("line_items[0][adjustable_quantity][maximum]", "999"),
                ("success_url", &success_url),
                ("cancel_url", &return_url),
            ],
            Some(&format!(
                "wireshock-checkout-{user_id}-{}",
                now_ms() / 60_000
            )),
        )
        .await?;
    redirect_url(&session)
}

async fn portal(stripe: &Stripe, env: &Env, customer: &str) -> ApiResult<Response> {
    let url = format!("{}/#/settings/plan", env.cfg.app_origin);
    let session = stripe
        .request(
            env,
            "billing_portal/sessions",
            &[
                ("customer", customer),
                ("configuration", &stripe.portal),
                ("return_url", &url),
            ],
            None,
        )
        .await?;
    redirect_url(&session)
}

fn verified(secret: &str, signature: &str, body: &[u8], now: i64) -> bool {
    let mut parts = signature
        .split(',')
        .filter_map(|s| s.trim().split_once('='));
    let Some(timestamp) = parts.clone().find(|(k, _)| *k == "t").map(|(_, v)| v) else {
        return false;
    };
    if timestamp
        .parse::<i64>()
        .map_or(true, |t| t.abs_diff(now) > 300)
    {
        return false;
    }
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC supports any key length");
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    parts.any(|(key, value)| {
        if key != "v1" || value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let mut bytes = [0; 32];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&value[i * 2..i * 2 + 2], 16).unwrap_or_default();
        }
        mac.clone().verify_slice(&bytes).is_ok()
    })
}

async fn webhook(stripe: &Stripe, env: &Env, req: &Request) -> ApiResult<Response> {
    let sig = req.header("stripe-signature").unwrap_or_default();
    if !verified(&stripe.signing_secret, &sig, &req.body, now_ms() / 1000) {
        return Err(ApiErr::bad_request("Invalid webhook signature"));
    }
    let event: Value = req.json()?;
    let object = &event["data"]["object"];
    if let Some(customer) = object["customer"].as_str() {
        stripe.reconcile(env, customer).await?;
    }
    http::ok()
}

async fn handle(
    stripe: &Stripe,
    env: &Env,
    tenants: &dyn Tenants,
    req: &Request,
) -> ApiResult<Response> {
    if req.path == WEBHOOK && req.method == Method::POST {
        return webhook(stripe, env, req).await;
    }
    router::check_csrf(req, env)?;
    let auth = auth::authenticate(env, req)
        .await?
        .ok_or_else(ApiErr::unauthorized)?;
    if req.header("x-wireshock-account").is_some_and(|owner| owner != auth.user.id) {
        return Err(ApiErr::unauthorized());
    }
    let user = auth.user;
    let response = match (req.method.clone(), req.path.as_str()) {
        (Method::DELETE, "/api/me") => {
            let lock = claim_checkout(env, &user.id).await?;
            let result = async {
                let current = env.db.user_by_id(&user.id).await?.ok_or_else(ApiErr::unauthorized)?;
                if let Some(customer) = current.stripe_customer {
                    if stripe.subscription(env, &customer).await?.0 {
                        return Err(ApiErr::conflict("Cancel your subscription in Plan & usage and wait for it to end before deleting your account."));
                    }
                    if stripe.open_checkout(env, &customer).await?.is_some() {
                        return Err(ApiErr::conflict("Wait for your open checkout to expire before deleting your account."));
                    }
                }
                Ok(router::handle(env, tenants, req.clone()).await)
            }.await;
            release_checkout(env, &user.id, lock).await?;
            return result;
        }
        (Method::GET, STATUS) => {
            let (manageable, accounts) = match user.stripe_customer {
                Some(customer) => stripe.reconcile(env, &customer).await?,
                None => (false, 0),
            };
            http::json(&json!({ "manageable": manageable, "accounts": accounts }))
        }
        (Method::POST, CHECKOUT) => checkout(stripe, env, user).await,
        (Method::POST, PORTAL) => {
            portal(
                stripe,
                env,
                user.stripe_customer
                    .as_deref()
                    .ok_or_else(|| ApiErr::not_found("Subscription"))?,
            )
            .await
        }
        _ => Err(ApiErr::not_found("Endpoint")),
    }?;
    match auth.refresh_cookie.as_deref() {
        Some(cookie) => auth::with_cookie(response, cookie),
        None => Ok(response),
    }
}

pub async fn route(
    cf: &worker::Env,
    env: &Env,
    tenants: &dyn Tenants,
    req: &Request,
) -> Option<Response> {
    let deletion = req.method == Method::DELETE && req.path == "/api/me";
    if !deletion && !matches!(req.path.as_str(), STATUS | CHECKOUT | PORTAL | WEBHOOK) {
        return None;
    }
    let result = match Stripe::configure(cf) {
        Some(stripe) => handle(&stripe, env, tenants, req).await,
        None if deletion => return None,
        None => Err(ApiErr::not_found("Billing")),
    };
    let mut response = result.unwrap_or_else(|err| http::error_response(&err));
    http::apply_security_headers(&mut response.headers);
    Some(response)
}
