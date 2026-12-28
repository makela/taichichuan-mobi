//! Payments by Stripe: each course is bought once, at its own one-time price,
//! on Stripe's checkout page. Stripe tells the site about paid checkouts and
//! refunds by webhooks, whose signatures are checked here.

use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::Sha256;
use std::collections::HashMap;

use crate::Language;

/// The Stripe API version the requests and responses here are written for.
const API_VERSION: &str = "2025-03-31.basil";
/// How old a webhook's signature may be, against replays.
const WEBHOOK_TOLERANCE_SECONDS: i64 = 300;

/// A failed request to Stripe.
#[derive(Debug)]
pub enum StripeError {
    /// Stripe couldn't be reached, failed on its side (5xx), limited the
    /// rate of requests (429) or timed out on a lock (409): worth trying
    /// again later.
    Unreachable(String),
    /// Stripe refused the request (4xx), saying why.
    Refused {
        status: u16,
        /// Stripe's error code, e.g. `resource_missing`.
        code: Option<String>,
        /// The parameter it is about, e.g. `customer`.
        param: Option<String>,
        text: String,
    },
}

impl StripeError {
    /// Whether the object asked for, or the one `param` names, doesn't exist
    /// at Stripe, e.g. a customer deleted in Stripe's dashboard.
    #[must_use]
    pub fn is_missing(&self, param: Option<&str>) -> bool {
        match self {
            Self::Refused {
                status,
                code,
                param: about,
                ..
            } => {
                let missing = *status == 404 || code.as_deref() == Some("resource_missing");
                missing && (param.is_none() || about.as_deref() == param)
            }
            Self::Unreachable(_) => false,
        }
    }
}

impl std::fmt::Display for StripeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(text) | Self::Refused { text, .. } => f.write_str(text),
        }
    }
}

impl std::error::Error for StripeError {}

impl From<StripeError> for String {
    fn from(error: StripeError) -> Self {
        error.to_string()
    }
}

/// The error object of a refused request's body.
#[derive(Deserialize)]
struct ErrorBody {
    error: ErrorObject,
}

#[derive(Deserialize)]
struct ErrorObject {
    code: Option<String>,
    param: Option<String>,
}

/// A course's one-time price, as set up in Stripe.
#[derive(Clone, Debug, PartialEq)]
pub struct Price {
    pub id: String,
    /// In the currency's smallest unit, e.g. cents.
    pub amount: i64,
    pub currency: String,
}

impl Price {
    /// E.g. "89 €" or, in Finnish, "88,90 €".
    #[must_use]
    pub fn text(&self, language: Language) -> String {
        let symbol = match self.currency.as_str() {
            "eur" => "€".to_string(),
            other => other.to_uppercase(),
        };
        let (whole, cents) = (self.amount / 100, self.amount % 100);
        if cents == 0 {
            return format!("{whole} {symbol}");
        }
        let separator = match language {
            Language::En => '.',
            Language::Fi => ',',
        };
        format!("{whole}{separator}{cents:02} {symbol}")
    }
}

#[derive(Deserialize)]
struct PriceObject {
    id: String,
    unit_amount: Option<i64>,
    currency: String,
    recurring: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct UrlObject {
    url: String,
}

/// A checkout session, as Stripe gives it.
#[derive(Deserialize)]
struct CheckoutSession {
    id: String,
    customer: Option<String>,
    payment_status: String,
    payment_intent: Option<String>,
    amount_total: Option<i64>,
    currency: Option<String>,
    #[serde(default)]
    metadata: HashMap<String, String>,
}

/// A checkout paid for, or with nothing to pay, e.g. by a full discount.
#[derive(Debug, Clone, PartialEq)]
pub struct PaidCheckout {
    pub id: String,
    pub customer: String,
    /// The set bought, from the metadata.
    pub set: String,
    /// The site's user it was bought for, from the metadata.
    pub user_id: Option<i64>,
    /// None when there was nothing to pay.
    pub payment_intent: Option<String>,
    /// In the currency's smallest unit.
    pub amount: i64,
    pub currency: String,
}

impl CheckoutSession {
    /// The checkout, if it is paid and a course's.
    fn paid(self) -> Option<PaidCheckout> {
        if !matches!(self.payment_status.as_str(), "paid" | "no_payment_required") {
            return None;
        }
        Some(PaidCheckout {
            customer: self.customer?,
            set: self.metadata.get("set")?.clone(),
            user_id: self.metadata.get("user_id").and_then(|id| id.parse().ok()),
            id: self.id,
            payment_intent: self.payment_intent,
            amount: self.amount_total.unwrap_or(0),
            currency: self.currency.unwrap_or_else(|| "eur".to_string()),
        })
    }
}

#[derive(Deserialize)]
struct List<T> {
    data: Vec<T>,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    data: EventData,
}

#[derive(Deserialize)]
struct EventData {
    object: serde_json::Value,
}

/// What a webhook asks the site to do.
#[derive(Debug, PartialEq)]
pub enum Webhook {
    /// Record this course bought.
    Paid(Box<PaidCheckout>),
    /// Take back the courses paid by this payment intent, refunded in full.
    Refunded(String),
    /// Take back the courses paid by this payment intent, as the buyer won
    /// a dispute (chargeback) about it at their bank.
    DisputeLost(String),
    /// Nothing; the site doesn't follow this kind of event.
    Ignored(String),
}

pub struct Stripe {
    http: reqwest::Client,
    /// Without a trailing slash, e.g. `https://api.stripe.com`.
    api_url: String,
    secret_key: String,
    webhook_secret: String,
    /// The Stripe price ids of the courses, by set slug.
    course_prices: Vec<(String, String)>,
    /// Fetched from Stripe; None while it couldn't be reached.
    prices: std::sync::RwLock<Option<Prices>>,
    /// Whether Stripe Tax adds VAT by the customer's address.
    automatic_tax: bool,
}

/// The courses' prices, by set slug.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Prices(HashMap<String, Price>);

impl Prices {
    /// The price of the course `set`, if it is on sale.
    #[must_use]
    pub fn of(&self, set: &str) -> Option<&Price> {
        self.0.get(set)
    }
}

/// What `Stripe::connect` needs to know.
pub struct Settings {
    pub api_url: String,
    pub secret_key: String,
    pub webhook_secret: String,
    /// The Stripe price id of each course, by set slug.
    pub course_prices: Vec<(String, String)>,
    pub automatic_tax: bool,
}

/// The courses' prices as `STRIPE_COURSE_PRICES` gives them, e.g.
/// "slow-set=price_123 fast-set=price_456", separated by spaces or commas.
pub fn parse_course_prices(text: &str) -> Result<Vec<(String, String)>, String> {
    text.split([' ', ',', '\n'])
        .filter(|part| !part.trim().is_empty())
        .map(|part| match part.trim().split_once('=') {
            Some((set, price)) if !set.is_empty() && price.starts_with("price_") => {
                Ok((set.to_string(), price.to_string()))
            }
            _ => Err(format!("not set=price_...: {part}")),
        })
        .collect()
}

impl Stripe {
    /// Connects to Stripe and fetches the prices, so that a wrong key or
    /// price, which Stripe refuses, stops the server at start-up. If Stripe
    /// can't be reached, the server starts without the prices, and
    /// `fetch_prices` tries again later.
    pub async fn connect(settings: Settings) -> Result<Self, String> {
        let stripe = Self {
            http: http_client()?,
            api_url: settings.api_url.trim_end_matches('/').to_string(),
            secret_key: settings.secret_key,
            webhook_secret: settings.webhook_secret,
            course_prices: settings.course_prices,
            prices: std::sync::RwLock::new(None),
            automatic_tax: settings.automatic_tax,
        };
        match stripe.fetch_prices().await {
            Ok(_) => {}
            Err(StripeError::Unreachable(error)) => {
                tracing::error!(%error, "Stripe can't be reached: courses can't be bought until it can");
            }
            Err(error) => return Err(error.into()),
        }
        Ok(stripe)
    }

    /// The prices, if fetched from Stripe.
    #[must_use]
    pub fn prices(&self) -> Option<Prices> {
        self.prices
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Fetches the prices from Stripe and keeps them.
    pub async fn fetch_prices(&self) -> Result<Prices, StripeError> {
        let mut prices = Prices::default();
        for (set, id) in &self.course_prices {
            prices.0.insert(set.clone(), self.price(id).await?);
        }
        *self
            .prices
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(prices.clone());
        Ok(prices)
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        form: &[(&str, String)],
    ) -> Result<T, StripeError> {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.api_url))
            .bearer_auth(&self.secret_key)
            .header("Stripe-Version", API_VERSION);
        if !form.is_empty() {
            request = request.form(form);
        }
        let unreachable =
            |error: reqwest::Error| StripeError::Unreachable(format!("Stripe {path}: {error}"));
        let response = request.send().await.map_err(unreachable)?;
        let status = response.status();
        let body = response.text().await.map_err(unreachable)?;
        // Stripe's errors say what is wrong, without secrets.
        let text = format!("Stripe {path}: {status}: {body}");
        // Stripe failing on its side, limiting the rate of requests or timing
        // out on a lock: worth trying again later.
        let passing = status.is_server_error()
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || status == reqwest::StatusCode::CONFLICT;
        if passing {
            return Err(StripeError::Unreachable(text));
        }
        if !status.is_success() {
            let error = serde_json::from_str::<ErrorBody>(&body).ok();
            let (code, param) =
                error.map_or((None, None), |body| (body.error.code, body.error.param));
            return Err(StripeError::Refused {
                status: status.as_u16(),
                code,
                param,
                text,
            });
        }
        serde_json::from_str(&body)
            .map_err(|error| StripeError::Unreachable(format!("Stripe {path}: {error}")))
    }

    async fn price(&self, id: &str) -> Result<Price, StripeError> {
        let price: PriceObject = self
            .request(reqwest::Method::GET, &format!("/v1/prices/{id}"), &[])
            .await?;
        match (price.unit_amount, price.recurring) {
            // Prices are shown in euros and cents, see `Price::text`.
            _ if price.currency != "eur" => Err(StripeError::Refused {
                status: 400,
                code: None,
                param: None,
                text: format!(
                    "Stripe price {id} should be in euros, not {}",
                    price.currency
                ),
            }),
            (Some(amount), None) => Ok(Price {
                id: price.id,
                amount,
                currency: price.currency,
            }),
            // A mistake in the settings, as if Stripe refused it.
            _ => Err(StripeError::Refused {
                status: 400,
                code: None,
                param: None,
                text: format!("Stripe price {id} should be a one-time price with a fixed amount"),
            }),
        }
    }

    /// A new customer for the user `user_id`, returning its id.
    pub async fn create_customer(&self, email: &str, user_id: i64) -> Result<String, StripeError> {
        let customer: Id = self
            .request(
                reqwest::Method::POST,
                "/v1/customers",
                &[
                    ("email", email.to_string()),
                    ("metadata[user_id]", user_id.to_string()),
                ],
            )
            .await?;
        Ok(customer.id)
    }

    /// Expires the customer's checkout pages still open, so that only the
    /// one made next can be paid.
    pub async fn expire_open_checkouts(&self, customer: &str) -> Result<(), StripeError> {
        let open: List<Id> = self
            .request(
                reqwest::Method::GET,
                &format!("/v1/checkout/sessions?customer={customer}&status=open&limit=100"),
                &[],
            )
            .await?;
        for session in open.data {
            let _: serde_json::Value = self
                .request(
                    reqwest::Method::POST,
                    &format!("/v1/checkout/sessions/{}/expire", session.id),
                    &[],
                )
                .await?;
        }
        Ok(())
    }

    /// A checkout page for `customer` to buy the course `set` at `price`,
    /// returning its address.
    pub async fn checkout(
        &self,
        price: &Price,
        user_id: i64,
        set: &str,
        customer: &str,
        language: Language,
        site_url: &str,
    ) -> Result<String, StripeError> {
        let lang = language.code();
        let mut form = vec![
            ("mode", "payment".to_string()),
            ("line_items[0][price]", price.id.clone()),
            ("line_items[0][quantity]", "1".to_string()),
            (
                "success_url",
                format!(
                    "{site_url}/courses/{set}/welcome?session={{CHECKOUT_SESSION_ID}}&lang={lang}"
                ),
            ),
            (
                "cancel_url",
                format!("{site_url}/courses/{set}?lang={lang}"),
            ),
            ("client_reference_id", user_id.to_string()),
            ("metadata[user_id]", user_id.to_string()),
            ("metadata[set]", set.to_string()),
            // A receipt as an invoice, for the bookkeeping.
            ("invoice_creation[enabled]", "true".to_string()),
            ("customer", customer.to_string()),
            ("locale", lang.to_string()),
            ("allow_promotion_codes", "true".to_string()),
        ];
        if self.automatic_tax {
            form.push(("customer_update[address]", "auto".to_string()));
            form.push(("automatic_tax[enabled]", "true".to_string()));
        }
        let session: UrlObject = self
            .request(reqwest::Method::POST, "/v1/checkout/sessions", &form)
            .await?;
        Ok(session.url)
    }

    /// The checkout `session`, if it is paid, e.g. on the way back from it.
    pub async fn paid_checkout(&self, session: &str) -> Result<Option<PaidCheckout>, String> {
        if !session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Ok(None);
        }
        let session: CheckoutSession = self
            .request(
                reqwest::Method::GET,
                &format!("/v1/checkout/sessions/{session}"),
                &[],
            )
            .await?;
        Ok(session.paid())
    }

    /// Deletes the customer; Stripe keeps its payments. A customer already
    /// deleted, e.g. in Stripe's dashboard, is done.
    pub async fn delete_customer(&self, customer: &str) -> Result<(), String> {
        let deleted: Result<serde_json::Value, _> = self
            .request(
                reqwest::Method::DELETE,
                &format!("/v1/customers/{customer}"),
                &[],
            )
            .await;
        match deleted {
            Err(error) if error.is_missing(None) => {
                tracing::warn!(customer, "The Stripe customer to delete was already gone");
                Ok(())
            }
            other => other.map(|_| ()).map_err(String::from),
        }
    }

    /// Checks a webhook's `Stripe-Signature` header against its body, and
    /// says what it asks for. `now` is the current Unix time.
    pub fn webhook(&self, payload: &[u8], signature: &str, now: i64) -> Result<Webhook, String> {
        let mut timestamp = None;
        let mut signatures = Vec::new();
        for part in signature.split(',') {
            match part.split_once('=') {
                Some(("t", value)) => timestamp = value.parse::<i64>().ok(),
                Some(("v1", value)) => signatures.push(value),
                _ => {}
            }
        }
        let timestamp = timestamp.ok_or("no timestamp in the signature")?;
        // Checked: the timestamp is anyone's to send.
        let age = now.checked_sub(timestamp).map(i64::unsigned_abs);
        if age.is_none_or(|age| age > WEBHOOK_TOLERANCE_SECONDS.unsigned_abs()) {
            return Err("the signature is too old".to_string());
        }
        let valid = signatures.iter().any(|signature| {
            let Some(bytes) = decode_hex(signature) else {
                return false;
            };
            let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(self.webhook_secret.as_bytes()) else {
                return false;
            };
            mac.update(timestamp.to_string().as_bytes());
            mac.update(b".");
            mac.update(payload);
            mac.verify_slice(&bytes).is_ok()
        });
        if !valid {
            return Err("the signature doesn't match".to_string());
        }
        let event: Event =
            serde_json::from_slice(payload).map_err(|error| format!("event: {error}"))?;
        let object = event.data.object;
        let told = match event.kind.as_str() {
            // A delayed payment, e.g. a bank transfer, completes the checkout
            // unpaid and succeeds later.
            "checkout.session.completed" | "checkout.session.async_payment_succeeded" => {
                serde_json::from_value::<CheckoutSession>(object)
                    .map_err(|error| format!("checkout: {error}"))?
                    .paid()
                    .map(|paid| Webhook::Paid(Box::new(paid)))
            }
            // Refunded in full; a partial refund keeps the course.
            "charge.refunded" if object.get("refunded") == Some(&serde_json::Value::Bool(true)) => {
                object
                    .get("payment_intent")
                    .and_then(serde_json::Value::as_str)
                    .map(|intent| Webhook::Refunded(intent.to_string()))
            }
            // A dispute decided for the buyer: the money went back to them.
            "charge.dispute.closed"
                if object.get("status").and_then(serde_json::Value::as_str) == Some("lost") =>
            {
                object
                    .get("payment_intent")
                    .and_then(serde_json::Value::as_str)
                    .map(|intent| Webhook::DisputeLost(intent.to_string()))
            }
            _ => None,
        };
        Ok(told.unwrap_or(Webhook::Ignored(event.kind)))
    }
}

/// An HTTPS client with Mozilla's root certificates built in, so that neither
/// the hardened service nor the build sandbox needs the system's, and with
/// ring for cryptography, as lettre uses, rather than building aws-lc.
#[expect(
    deprecated,
    reason = "rustls 0.23.48 deprecated ring's provider for lacking post-quantum \
              key exchange; it still works, and X25519 is fine for the Stripe API"
)]
fn http_client() -> Result<reqwest::Client, String> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let mut tls = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| error.to_string())?
    .with_root_certificates(roots)
    .with_no_client_auth();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|error| error.to_string())
}

pub(crate) fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|start| u8::from_str_radix(text.get(start..start + 2)?, 16).ok())
        .collect()
}

/// A webhook signature, as Stripe makes them, for tests.
#[cfg(test)]
pub fn sign(secret: &str, payload: &[u8], timestamp: i64) -> String {
    use std::fmt::Write;
    // Any key length works for HMAC, so this doesn't fail.
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return String::new();
    };
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(payload);
    let signature = mac
        .finalize()
        .into_bytes()
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        });
    format!("t={timestamp},v1={signature}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stripe() -> Result<Stripe, String> {
        Ok(Stripe {
            http: http_client()?,
            api_url: "http://127.0.0.1:9".to_string(),
            secret_key: "sk_test".to_string(),
            webhook_secret: "whsec_test".to_string(),
            course_prices: vec![("slow-set".to_string(), "price_slow".to_string())],
            prices: std::sync::RwLock::new(None),
            automatic_tax: false,
        })
    }

    #[test]
    fn prices_are_written_as_usual() {
        let mut price = Price {
            id: "price_slow".to_string(),
            amount: 8900,
            currency: "eur".to_string(),
        };
        assert_eq!(price.text(Language::En), "89 €");
        price.amount = 2490;
        assert_eq!(price.text(Language::En), "24.90 €");
        assert_eq!(price.text(Language::Fi), "24,90 €");
        price.amount = 2405;
        price.currency = "usd".to_string();
        assert_eq!(price.text(Language::Fi), "24,05 USD");
    }

    #[test]
    fn webhooks_need_a_fresh_valid_signature() -> Result<(), String> {
        let stripe = stripe()?;
        let payload = br#"{"type":"charge.refunded","data":{"object":{"refunded":true,"payment_intent":"pi_1"}}}"#;
        let now = 1_800_000_000;
        let signature = sign("whsec_test", payload, now);
        assert_eq!(
            stripe.webhook(payload, &signature, now + 10),
            Ok(Webhook::Refunded("pi_1".to_string()))
        );
        // One of several signatures may match, e.g. while the secret is changed.
        let several = format!(
            "t={now},v1=00ff,{}",
            signature.replace(&format!("t={now},"), "")
        );
        assert!(stripe.webhook(payload, &several, now).is_ok());

        assert!(stripe.webhook(payload, &signature, now + 301).is_err());
        let wrong = sign("whsec_other", payload, now);
        assert!(stripe.webhook(payload, &wrong, now).is_err());
        let changed = br#"{"type":"charge.refunded","data":{"object":{"refunded":true,"payment_intent":"pi_2"}}}"#;
        assert!(stripe.webhook(changed, &signature, now).is_err());
        assert!(stripe.webhook(payload, "v1=abc", now).is_err());
        // Timestamps far out of range are refused, not overflowed.
        for far in [i64::MIN, i64::MAX] {
            let header = format!("t={far},v1=00ff");
            assert!(stripe.webhook(payload, &header, now).is_err());
        }
        Ok(())
    }

    #[test]
    fn webhooks_tell_courses_paid_and_refunded() -> Result<(), String> {
        let stripe = stripe()?;
        let now = 1_800_000_000;
        let event = |kind: &str, object: &str| {
            let payload = format!(r#"{{"type":"{kind}","data":{{"object":{object}}}}}"#);
            stripe.webhook(
                payload.as_bytes(),
                &sign("whsec_test", payload.as_bytes(), now),
                now,
            )
        };
        let checkout = |status: &str| {
            format!(
                r#"{{"id":"cs_1","customer":"cus_1","payment_status":"{status}","payment_intent":"pi_1",
                    "amount_total":8900,"currency":"eur","metadata":{{"user_id":"7","set":"slow-set"}}}}"#
            )
        };
        let paid = Webhook::Paid(Box::new(PaidCheckout {
            id: "cs_1".to_string(),
            customer: "cus_1".to_string(),
            set: "slow-set".to_string(),
            user_id: Some(7),
            payment_intent: Some("pi_1".to_string()),
            amount: 8900,
            currency: "eur".to_string(),
        }));
        assert_eq!(
            event("checkout.session.completed", &checkout("paid")),
            Ok(paid)
        );
        // Unpaid yet: a delayed payment succeeds later.
        assert_eq!(
            event("checkout.session.completed", &checkout("unpaid")),
            Ok(Webhook::Ignored("checkout.session.completed".to_string()))
        );
        assert!(matches!(
            event(
                "checkout.session.async_payment_succeeded",
                &checkout("paid")
            ),
            Ok(Webhook::Paid(_))
        ));
        // Free by a discount code.
        let free = r#"{"id":"cs_2","customer":"cus_1","payment_status":"no_payment_required",
            "payment_intent":null,"amount_total":0,"currency":"eur","metadata":{"set":"slow-set"}}"#;
        let Ok(Webhook::Paid(free)) = event("checkout.session.completed", free) else {
            return Err("a free checkout".to_string());
        };
        assert_eq!(
            (free.amount, free.payment_intent, free.user_id),
            (0, None, None)
        );
        // Not a course's: no set in the metadata.
        let other = r#"{"id":"cs_3","customer":"cus_1","payment_status":"paid"}"#;
        assert!(matches!(
            event("checkout.session.completed", other),
            Ok(Webhook::Ignored(_))
        ));
        assert_eq!(
            event(
                "charge.refunded",
                r#"{"refunded":false,"payment_intent":"pi_1"}"#
            ),
            Ok(Webhook::Ignored("charge.refunded".to_string()))
        );
        assert_eq!(
            event(
                "charge.dispute.closed",
                r#"{"status":"lost","payment_intent":"pi_1"}"#
            ),
            Ok(Webhook::DisputeLost("pi_1".to_string()))
        );
        // Won by the seller, or closed with a warning only: the course stays.
        for status in ["won", "warning_closed"] {
            assert_eq!(
                event(
                    "charge.dispute.closed",
                    &format!(r#"{{"status":"{status}","payment_intent":"pi_1"}}"#)
                ),
                Ok(Webhook::Ignored("charge.dispute.closed".to_string()))
            );
        }
        assert_eq!(
            event("invoice.paid", r#"{"id":"in_1"}"#),
            Ok(Webhook::Ignored("invoice.paid".to_string()))
        );
        Ok(())
    }

    #[test]
    fn course_prices_are_read_as_set_and_price() {
        assert_eq!(
            parse_course_prices("slow-set=price_1, fast-set=price_2\n"),
            Ok(vec![
                ("slow-set".to_string(), "price_1".to_string()),
                ("fast-set".to_string(), "price_2".to_string())
            ])
        );
        assert_eq!(parse_course_prices(""), Ok(vec![]));
        assert!(parse_course_prices("slow-set").is_err());
        assert!(parse_course_prices("slow-set=sub_1").is_err());
    }
}
