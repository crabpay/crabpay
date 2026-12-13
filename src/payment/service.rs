use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use super::clock::Clock;
use super::ids::Ids;
use super::model::{
    Asset, BaseUnits, CheckoutToken, ExternalId, IdempotencyKey, MAX_EXPIRY_SECONDS,
    MIN_EXPIRY_SECONDS, MerchantId, Network, Payment, PaymentId, RedirectError,
    validate_success_url,
};
use super::store::{PaymentStore, StoreError};

/// Command to reserve an address and open a payment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatePayment {
    pub merchant_id: MerchantId,
    pub idempotency_key: IdempotencyKey,
    pub external_id: ExternalId,
    pub network: Network,
    pub asset: Asset,
    pub amount: BaseUnits,
    pub expires_in_seconds: u64,
    pub success_url: Option<String>,
}

/// Draft passed to the store after validation. The store chooses the address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPayment {
    pub id: PaymentId,
    pub merchant_id: MerchantId,
    pub external_id: ExternalId,
    pub idempotency_key: IdempotencyKey,
    pub network: Network,
    pub asset: Asset,
    pub amount: BaseUnits,
    pub checkout_token: CheckoutToken,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub success_url: Option<String>,
    pub fingerprint: String,
}

/// A new payment, or the payment already stored for this idempotency key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreatePaymentOutcome {
    Created(Payment),
    Replay(Payment),
}

impl CreatePaymentOutcome {
    #[must_use]
    pub fn payment(&self) -> &Payment {
        match self {
            Self::Created(payment) | Self::Replay(payment) => payment,
        }
    }

    #[must_use]
    pub fn is_replay(&self) -> bool {
        matches!(self, Self::Replay(_))
    }
}

/// Why payment creation did not reserve an address.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CreatePaymentError {
    #[error("payment window must be between {MIN_EXPIRY_SECONDS} and {MAX_EXPIRY_SECONDS} seconds")]
    InvalidExpiry,
    #[error(transparent)]
    InvalidSuccessUrl(RedirectError),
    #[error("receiving address pool is empty")]
    EmptyAddressPool,
    #[error("idempotency key was already used with a different payload")]
    IdempotencyConflict,
    #[error("external id already belongs to another payment")]
    ExternalIdConflict,
    #[error("payment network is not configured or its scanner has not initialized")]
    NetworkUnavailable,
    #[error("stored payment state is inconsistent")]
    Inconsistent,
    #[error("payment store is unavailable")]
    Unavailable,
}

/// Validates a create command and asks the store to reserve one address.
pub struct CreatePaymentService<S, C, I> {
    store: S,
    clock: C,
    ids: I,
}

impl<S, C, I> CreatePaymentService<S, C, I>
where
    S: PaymentStore,
    C: Clock,
    I: Ids,
{
    #[must_use]
    pub fn new(store: S, clock: C, ids: I) -> Self {
        Self { store, clock, ids }
    }

    /// Creates a payment or replays an identical one.
    ///
    /// # Errors
    ///
    /// Returns an error when the window, redirect, address pool, or idempotency
    /// record rejects the command. A replay of the same payload is success.
    pub async fn execute(
        &self,
        command: CreatePayment,
    ) -> Result<CreatePaymentOutcome, CreatePaymentError> {
        if !(MIN_EXPIRY_SECONDS..=MAX_EXPIRY_SECONDS).contains(&command.expires_in_seconds) {
            return Err(CreatePaymentError::InvalidExpiry);
        }
        let success_url = match &command.success_url {
            Some(url) => {
                Some(validate_success_url(url).map_err(CreatePaymentError::InvalidSuccessUrl)?)
            }
            None => None,
        };
        let created_at = self.clock.now();
        let seconds = i64::try_from(command.expires_in_seconds)
            .map_err(|_| CreatePaymentError::InvalidExpiry)?;
        let expires_at = created_at
            .checked_add_signed(chrono::TimeDelta::seconds(seconds))
            .ok_or(CreatePaymentError::InvalidExpiry)?;
        let draft = NewPayment {
            id: self.ids.payment_id(),
            merchant_id: command.merchant_id.clone(),
            external_id: command.external_id.clone(),
            idempotency_key: command.idempotency_key.clone(),
            network: command.network,
            asset: command.asset,
            amount: command.amount,
            checkout_token: self.ids.checkout_token(),
            expires_at,
            created_at,
            success_url: success_url.clone(),
            fingerprint: fingerprint(&command, success_url.as_deref()),
        };
        self.store
            .create_payment(draft)
            .await
            .map_err(map_store_error)
    }
}

fn map_store_error(err: StoreError) -> CreatePaymentError {
    match err {
        StoreError::EmptyAddressPool => CreatePaymentError::EmptyAddressPool,
        StoreError::IdempotencyConflict => CreatePaymentError::IdempotencyConflict,
        StoreError::ExternalIdConflict => CreatePaymentError::ExternalIdConflict,
        StoreError::AddressExists | StoreError::Inconsistent => CreatePaymentError::Inconsistent,
        StoreError::Database => CreatePaymentError::Unavailable,
        StoreError::NetworkUnavailable => CreatePaymentError::NetworkUnavailable,
    }
}

fn fingerprint(command: &CreatePayment, success_url: Option<&str>) -> String {
    let payload = canonical_payload(command, success_url);
    let digest = Sha256::digest(payload.as_bytes());
    format!("sha256:{}", hex_encode(&digest))
}

fn canonical_payload(command: &CreatePayment, success_url: Option<&str>) -> String {
    let units = command.amount.get();
    // Keep persisted request hashes stable for amounts previously accepted.
    let amount = match u64::try_from(units) {
        Ok(legacy) => serde_json::Value::from(legacy),
        Err(_) => serde_json::Value::String(units.to_string()),
    };
    serde_json::json!({
        "amount_base_units": amount,
        "asset": command.asset.symbol(),
        "expires_in_seconds": command.expires_in_seconds,
        "external_id": command.external_id.as_str(),
        "merchant_id": command.merchant_id.as_str(),
        "network": command.network.as_str(),
        "success_url": success_url,
    })
    .to_string()
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::address::TronAddress;

    use super::super::clock::FixedClock;
    use super::super::ids::SequenceIds;
    use super::super::memory::MemoryStore;
    use super::super::model::PaymentStatus;
    use super::*;

    fn merchant() -> MerchantId {
        MerchantId::parse("mch_01D39ZY06FGSCTVN4T2V9PKHFZ").unwrap()
    }

    fn command(key: &str, external: &str, amount: &str) -> CreatePayment {
        CreatePayment {
            merchant_id: merchant(),
            idempotency_key: IdempotencyKey::parse(key).unwrap(),
            external_id: ExternalId::parse(external).unwrap(),
            network: Network::TronNile,
            asset: Asset::Usdt,
            amount: BaseUnits::from_decimal(amount, 6).unwrap(),
            expires_in_seconds: 900,
            success_url: None,
        }
    }

    fn service(store: MemoryStore) -> CreatePaymentService<MemoryStore, FixedClock, SequenceIds> {
        let clock = FixedClock(DateTime::from_timestamp(1_767_600_000, 0).unwrap());
        CreatePaymentService::new(store, clock, SequenceIds::new())
    }

    #[test]
    fn canonical_payload_key_order_is_stable() {
        let payload = canonical_payload(&command("order-10027", "order-10027", "10.5"), None);
        assert_eq!(
            payload,
            r#"{"amount_base_units":10500000,"asset":"USDT","expires_in_seconds":900,"external_id":"order-10027","merchant_id":"mch_01D39ZY06FGSCTVN4T2V9PKHFZ","network":"tron-nile","success_url":null}"#
        );
    }

    #[tokio::test]
    async fn reserves_one_address_and_replays_the_same_payload() {
        let store = MemoryStore::new();
        store
            .import_address(merchant(), Network::TronNile, tagged_address(1).into())
            .await
            .unwrap();
        store
            .import_address(merchant(), Network::TronNile, tagged_address(2).into())
            .await
            .unwrap();
        let service = service(store);

        let created = service
            .execute(command("order-10027", "order-10027", "10.5"))
            .await
            .unwrap();
        let replay = service
            .execute(command("order-10027", "order-10027", "10.5"))
            .await
            .unwrap();
        let other = service
            .execute(command("order-10028", "order-10028", "10.5"))
            .await
            .unwrap();

        assert!(!created.is_replay());
        assert!(replay.is_replay());
        assert_eq!(created.payment().id, replay.payment().id);
        assert_eq!(created.payment().address, replay.payment().address);
        assert_ne!(other.payment().address, created.payment().address);
        assert_eq!(created.payment().status, PaymentStatus::Pending);
        assert_eq!(created.payment().amount.get(), 10_500_000);
        assert!(created.payment().checkout_token.as_str().starts_with("cs_"));
    }

    #[tokio::test]
    async fn conflicts_do_not_consume_another_address() {
        let store = MemoryStore::new();
        store
            .import_address(merchant(), Network::TronNile, tagged_address(1).into())
            .await
            .unwrap();
        store
            .import_address(merchant(), Network::TronNile, tagged_address(2).into())
            .await
            .unwrap();
        let service = service(store);
        service
            .execute(command("order-10027", "order-10027", "10.5"))
            .await
            .unwrap();

        let conflict = service
            .execute(command("order-10027", "order-10027", "11"))
            .await;
        assert_eq!(conflict, Err(CreatePaymentError::IdempotencyConflict));
        let external = service
            .execute(command("order-10029", "order-10027", "10.5"))
            .await;
        assert_eq!(external, Err(CreatePaymentError::ExternalIdConflict));

        let next = service
            .execute(command("order-10030", "order-10030", "1"))
            .await
            .unwrap();
        assert!(!next.is_replay());
    }

    #[tokio::test]
    async fn empty_pool_and_invalid_commands_fail() {
        let service = service(MemoryStore::new());
        let missing = service
            .execute(command("order-10027", "order-10027", "10.5"))
            .await;
        assert_eq!(missing, Err(CreatePaymentError::EmptyAddressPool));

        let mut short = command("order-10027", "order-10027", "10.5");
        short.expires_in_seconds = 30;
        assert_eq!(
            service.execute(short).await,
            Err(CreatePaymentError::InvalidExpiry)
        );

        let mut remote_http = command("order-10027", "order-10027", "10.5");
        remote_http.success_url = Some("http://merchant.example/done".to_owned());
        assert!(matches!(
            service.execute(remote_http).await,
            Err(CreatePaymentError::InvalidSuccessUrl(_))
        ));
    }

    fn tagged_address(tag: u8) -> TronAddress {
        let mut payload = vec![0x41];
        payload.extend(std::iter::repeat_n(tag, 20));
        let encoded = bs58::encode(&payload).with_check().into_string();
        TronAddress::parse(&encoded).expect("tagged address")
    }
}
