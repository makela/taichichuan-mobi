//! Payments by Stripe: memberships are Stripe subscriptions, paid on Stripe's
//! own checkout page and managed in its customer portal. Stripe tells the site
//! about changes by webhooks, whose signatures are checked here; the site then
//! asks Stripe for the subscription's current state rather than trusting the
//! order the webhooks arrive in.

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

/// A recurring price, as set up in Stripe.
#[derive(Clone, Debug, PartialEq)]
pub struct Price {
    pub id: String,
    /// In the currency's smallest unit, e.g. cents.
    pub amount: i64,
    pub currency: String,
}

impl Price {
    /// E.g. "25 €" or, in Finnish, "24,90 €".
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

#[derive(Deserialize)]
struct CheckoutSession {
    subscription: Option<String>,
}

#[derive(Deserialize)]
struct List<T> {
    data: Vec<T>,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Debug, Deserialize)]
pub struct Subscription {
    pub id: String,
    pub customer: String,
    pub status: String,
    #[serde(default)]
    pub metadata: HashMap<String, String>,
    /// In API versions before 2025-03-31; later it is on the items.
    current_period_end: Option<i64>,
    items: Items,
}

#[derive(Debug, Deserialize)]
struct Items {
    data: Vec<Item>,
}

#[derive(Debug, Deserialize)]
struct Item {
    current_period_end: Option<i64>,
}

impl Subscription {
    /// Whether the member should have access: paid, or a payment being
    /// retried. Canceling at the end of the period keeps it active till then.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self.status.as_str(), "active" | "trialing" | "past_due")
    }

    /// When the paid period ends, as a Unix time.
    #[must_use]
    pub fn period_end(&self) -> Option<i64> {
        self.items
            .data
            .iter()
            .filter_map(|item| item.current_period_end)
            .max()
            .or(self.current_period_end)
    }

    /// The site's user the subscription was bought for, from its metadata.
    #[must_use]
    pub fn user_id(&self) -> Option<i64> {
        self.metadata.get("user_id")?.parse().ok()
    }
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
    /// Look up this subscription again and update the member.
    Subscription(String),
    /// Nothing; the site doesn't follow this kind of event.
    Ignored(String),
}

pub struct Stripe {
    http: reqwest::Client,
    /// Without a trailing slash, e.g. `https://api.stripe.com`.
    api_url: String,
    secret_key: String,
    webhook_secret: String,
    monthly_price: String,
    yearly_price: String,
    /// Fetched from Stripe; None while it couldn't be reached.
    prices: std::sync::RwLock<Option<Prices>>,
    /// Whether Stripe Tax adds VAT by the customer's address.
    automatic_tax: bool,
}

/// The memberships' prices.
#[derive(Clone, Debug, PartialEq)]
pub struct Prices {
    pub monthly: Price,
    pub yearly: Price,
}

/// What `Stripe::connect` needs to know.
pub struct Settings {
    pub api_url: String,
    pub secret_key: String,
    pub webhook_secret: String,
    pub monthly_price: String,
    pub yearly_price: String,
    pub automatic_tax: bool,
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
            monthly_price: settings.monthly_price,
            yearly_price: settings.yearly_price,
            prices: std::sync::RwLock::new(None),
            automatic_tax: settings.automatic_tax,
        };
        match stripe.fetch_prices().await {
            Ok(_) => {}
            Err(StripeError::Unreachable(error)) => {
                tracing::error!(%error, "Stripe can't be reached: memberships can't be bought until it can");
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
        let prices = Prices {
            monthly: self.price(&self.monthly_price).await?,
            yearly: self.price(&self.yearly_price).await?,
        };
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
            (Some(amount), Some(_)) => Ok(Price {
                id: price.id,
                amount,
                currency: price.currency,
            }),
            // A mistake in the settings, as if Stripe refused it.
            _ => Err(StripeError::Refused {
                status: 400,
                code: None,
                param: None,
                text: format!("Stripe price {id} should be a recurring price with a fixed amount"),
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

    /// The customer's subscription giving access, if any: the one paid the
    /// furthest, if there are several.
    pub async fn active_subscription(
        &self,
        customer: &str,
    ) -> Result<Option<Subscription>, StripeError> {
        let list: List<Subscription> = self
            .request(
                reqwest::Method::GET,
                &format!("/v1/subscriptions?customer={customer}&status=all&limit=100"),
                &[],
            )
            .await?;
        Ok(list
            .data
            .into_iter()
            .filter(Subscription::is_active)
            .max_by_key(Subscription::period_end))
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

    /// A checkout page for `customer`'s membership at `price`, returning its
    /// address.
    pub async fn checkout(
        &self,
        price: &Price,
        user_id: i64,
        customer: &str,
        language: Language,
        site_url: &str,
    ) -> Result<String, String> {
        let lang = language.code();
        let mut form = vec![
            ("mode", "subscription".to_string()),
            ("line_items[0][price]", price.id.clone()),
            ("line_items[0][quantity]", "1".to_string()),
            (
                "success_url",
                format!(
                    "{site_url}/membership/welcome?session={{CHECKOUT_SESSION_ID}}&lang={lang}"
                ),
            ),
            ("cancel_url", format!("{site_url}/account?lang={lang}")),
            ("client_reference_id", user_id.to_string()),
            ("subscription_data[metadata][user_id]", user_id.to_string()),
            ("locale", lang.to_string()),
            ("allow_promotion_codes", "true".to_string()),
        ];
        form.push(("customer", customer.to_string()));
        if self.automatic_tax {
            form.push(("customer_update[address]", "auto".to_string()));
            form.push(("automatic_tax[enabled]", "true".to_string()));
        }
        let session: UrlObject = self
            .request(reqwest::Method::POST, "/v1/checkout/sessions", &form)
            .await?;
        Ok(session.url)
    }

    /// The subscription bought in the checkout `session`, if any yet.
    pub async fn checkout_subscription(&self, session: &str) -> Result<Option<String>, String> {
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
        Ok(session.subscription)
    }

    pub async fn subscription(&self, id: &str) -> Result<Subscription, String> {
        Ok(self
            .request(
                reqwest::Method::GET,
                &format!("/v1/subscriptions/{id}"),
                &[],
            )
            .await?)
    }

    /// The customer portal, where members change or cancel their membership
    /// and see their receipts, returning its address.
    pub async fn portal(&self, customer: &str, return_url: &str) -> Result<String, StripeError> {
        let session: UrlObject = self
            .request(
                reqwest::Method::POST,
                "/v1/billing_portal/sessions",
                &[
                    ("customer", customer.to_string()),
                    ("return_url", return_url.to_string()),
                ],
            )
            .await?;
        Ok(session.url)
    }

    /// Deletes the customer, which also ends their subscriptions at once.
    /// A customer already deleted, e.g. in Stripe's dashboard, is done.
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
        let object = &event.data.object;
        let id = match event.kind.as_str() {
            "customer.subscription.created"
            | "customer.subscription.updated"
            | "customer.subscription.deleted"
            | "customer.subscription.paused"
            | "customer.subscription.resumed" => object.get("id"),
            "checkout.session.completed" => object.get("subscription"),
            _ => None,
        };
        Ok(match id.and_then(serde_json::Value::as_str) {
            Some(id) => Webhook::Subscription(id.to_string()),
            None => Webhook::Ignored(event.kind),
        })
    }
}

/// An HTTPS client with Mozilla's root certificates built in, so that neither
/// the hardened service nor the build sandbox needs the system's, and with
/// ring for cryptography, as lettre uses, rather than building aws-lc.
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

fn decode_hex(text: &str) -> Option<Vec<u8>> {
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
            monthly_price: "price_month".to_string(),
            yearly_price: "price_year".to_string(),
            prices: std::sync::RwLock::new(None),
            automatic_tax: false,
        })
    }

    #[test]
    fn prices_are_written_as_usual() {
        let mut price = Price {
            id: "price_month".to_string(),
            amount: 2500,
            currency: "eur".to_string(),
        };
        assert_eq!(price.text(Language::En), "25 €");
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
        let payload =
            br#"{"type":"customer.subscription.updated","data":{"object":{"id":"sub_1"}}}"#;
        let now = 1_800_000_000;
        let signature = sign("whsec_test", payload, now);
        assert_eq!(
            stripe.webhook(payload, &signature, now + 10),
            Ok(Webhook::Subscription("sub_1".to_string()))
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
        let changed =
            br#"{"type":"customer.subscription.updated","data":{"object":{"id":"sub_2"}}}"#;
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
    fn webhooks_name_the_subscription_to_look_up() -> Result<(), String> {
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
        assert_eq!(
            event(
                "checkout.session.completed",
                r#"{"id":"cs_1","subscription":"sub_1"}"#
            ),
            Ok(Webhook::Subscription("sub_1".to_string()))
        );
        assert_eq!(
            event("customer.subscription.deleted", r#"{"id":"sub_1"}"#),
            Ok(Webhook::Subscription("sub_1".to_string()))
        );
        assert_eq!(
            event("invoice.paid", r#"{"id":"in_1"}"#),
            Ok(Webhook::Ignored("invoice.paid".to_string()))
        );
        Ok(())
    }

    #[test]
    fn subscriptions_end_with_their_last_item() -> Result<(), serde_json::Error> {
        let subscription: Subscription = serde_json::from_str(
            r#"{"id":"sub_1","customer":"cus_1","status":"past_due","metadata":{"user_id":"7"},
                "items":{"data":[{"current_period_end":100},{"current_period_end":200}]}}"#,
        )?;
        assert!(subscription.is_active());
        assert_eq!(subscription.period_end(), Some(200));
        assert_eq!(subscription.user_id(), Some(7));
        let old: Subscription = serde_json::from_str(
            r#"{"id":"sub_1","customer":"cus_1","status":"canceled","current_period_end":50,
                "items":{"data":[{}]}}"#,
        )?;
        assert!(!old.is_active());
        assert_eq!(old.period_end(), Some(50));
        assert_eq!(old.user_id(), None);
        Ok(())
    }
}
