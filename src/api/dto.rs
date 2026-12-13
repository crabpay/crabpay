//! HTTP bodies for the merchant API.
//!
//! Amounts stay decimal strings so JSON numbers cannot round them.

use serde::{Deserialize, Serialize};

/// `POST /v1/payments` body. The idempotency key is a header, not a field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePaymentRequest {
    pub external_id: String,
    pub network: String,
    pub asset: String,
    pub amount: String,
    pub expires_in_seconds: Option<u64>,
    pub success_url: Option<String>,
}

/// `POST /v1/addresses/import` body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportAddressRequest {
    pub network: String,
    pub address: String,
}

/// `POST /v1/payments/{id}/resolve` body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvePaymentRequest {
    pub action: String,
    pub reason: Option<String>,
}

/// `POST /v1/addresses/bulk_import` body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BulkImportAddressesRequest {
    pub network: String,
    pub addresses: Vec<String>,
}

/// The imported addresses in request order.
#[derive(Serialize)]
pub struct BulkImportAddressesResponse {
    pub data: Vec<AddressResponse>,
    pub imported_count: usize,
}

/// Address pool entry returned to a merchant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddressResponse {
    pub network: String,
    pub address: String,
    pub state: String,
}

/// Payment resource returned to a merchant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentResponse {
    pub id: String,
    pub status: String,
    pub network: String,
    pub asset: String,
    pub amount: String,
    pub amount_base_units: String,
    pub address: String,
    pub expires_at: String,
    pub checkout_url: String,
}

/// `GET /v1/payments` page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentListResponse {
    pub data: Vec<PaymentResponse>,
    pub has_more: bool,
}

/// Public checkout fields. This omits merchant identifiers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutResponse {
    pub status: String,
    pub network: String,
    pub asset: String,
    pub amount: String,
    pub amount_base_units: String,
    pub address: String,
    pub expires_at: String,
    pub success_url: Option<String>,
}

/// `POST /v1/webhook-endpoints` body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateWebhookEndpointRequest {
    pub url: String,
    pub description: Option<String>,
    pub enabled_events: Option<Vec<String>>,
}

/// Webhook endpoint. `signing_secret` is returned only from the create call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookEndpointResponse {
    pub id: String,
    pub url: String,
    pub signing_secret: String,
}

/// One webhook delivery attempt visible to the merchant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookDeliveryResponse {
    pub id: String,
    pub endpoint_id: String,
    pub event_id: String,
    pub status: String,
    pub next_attempt_at: Option<String>,
    pub event_type: String,
    pub attempt_count: i32,
    pub delivered_at: Option<String>,
    pub last_status_code: Option<i32>,
    pub last_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_documented_create_request() {
        let raw = r#"{
            "external_id": "order-10027",
            "network": "tron-mainnet",
            "asset": "USDT",
            "amount": "10.500000",
            "expires_in_seconds": 900,
            "success_url": "https://merchant.example/orders/10027"
        }"#;
        let request: CreatePaymentRequest = serde_json::from_str(raw).unwrap();
        assert_eq!(request.amount, "10.500000");
        assert_eq!(request.expires_in_seconds, Some(900));
    }

    #[test]
    fn amount_stays_a_string_and_unknown_fields_fail() {
        let numeric = r#"{"external_id":"o","network":"tron-nile","asset":"USDT","amount":10.5}"#;
        assert!(serde_json::from_str::<CreatePaymentRequest>(numeric).is_err());
        let extra =
            r#"{"external_id":"o","network":"tron-nile","asset":"USDT","amount":"1","note":"x"}"#;
        assert!(serde_json::from_str::<CreatePaymentRequest>(extra).is_err());
    }
}
