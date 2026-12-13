use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::address::ReceivingAddress;
use async_trait::async_trait;

use super::model::{MerchantId, Network, Payment, PaymentStatus};
use super::service::{CreatePaymentOutcome, NewPayment};
use super::store::{PaymentStore, StoreError};

/// In-memory address pool and payments.
///
/// One mutex covers idempotency, the external id, and address reservation, so
/// two creates cannot take the same address. Reserved addresses are not returned
/// to the pool. This store is for tests and demo mode.
#[derive(Clone, Debug, Default)]
pub struct MemoryStore {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Debug, Default)]
struct Inner {
    addresses: Vec<AddressRecord>,
    payments: HashMap<PaymentIdKey, Payment>,
    idempotency: HashMap<(MerchantId, String), IdempotencyRecord>,
    external_ids: HashSet<(MerchantId, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PaymentIdKey(String);

#[derive(Clone, Debug)]
struct AddressRecord {
    merchant_id: MerchantId,
    network: Network,
    address: ReceivingAddress,
    reserved_for: Option<PaymentIdKey>,
}

#[derive(Clone, Debug)]
struct IdempotencyRecord {
    fingerprint: String,
    payment_id: PaymentIdKey,
}

impl MemoryStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn import_address_sync(
        &self,
        merchant_id: MerchantId,
        network: Network,
        address: ReceivingAddress,
    ) -> Result<(), StoreError> {
        let mut guard = lock(&self.inner);
        if guard
            .addresses
            .iter()
            .any(|record| record.network == network && record.address == address)
        {
            return Err(StoreError::AddressExists);
        }
        guard.addresses.push(AddressRecord {
            merchant_id,
            network,
            address,
            reserved_for: None,
        });
        Ok(())
    }

    fn create_payment_sync(&self, draft: NewPayment) -> Result<CreatePaymentOutcome, StoreError> {
        let mut guard = lock(&self.inner);
        let idem_key = (
            draft.merchant_id.clone(),
            draft.idempotency_key.as_str().to_owned(),
        );
        if let Some(existing) = guard.idempotency.get(&idem_key) {
            if existing.fingerprint != draft.fingerprint {
                return Err(StoreError::IdempotencyConflict);
            }
            let payment = guard
                .payments
                .get(&existing.payment_id)
                .cloned()
                .ok_or(StoreError::Inconsistent)?;
            return Ok(CreatePaymentOutcome::Replay(payment));
        }

        let external_key = (
            draft.merchant_id.clone(),
            draft.external_id.as_str().to_owned(),
        );
        if guard.external_ids.contains(&external_key) {
            return Err(StoreError::ExternalIdConflict);
        }

        let slot = guard.addresses.iter().position(|record| {
            record.reserved_for.is_none()
                && record.merchant_id == draft.merchant_id
                && record.network == draft.network
        });
        let Some(slot) = slot else {
            return Err(StoreError::EmptyAddressPool);
        };

        let payment_key = PaymentIdKey(draft.id.as_str().to_owned());
        let address = guard.addresses[slot].address.clone();
        guard.addresses[slot].reserved_for = Some(payment_key.clone());
        let payment = Payment {
            id: draft.id,
            merchant_id: draft.merchant_id,
            external_id: draft.external_id,
            idempotency_key: draft.idempotency_key,
            network: draft.network,
            asset: draft.asset,
            amount: draft.amount,
            status: PaymentStatus::Pending,
            address,
            checkout_token: draft.checkout_token,
            expires_at: draft.expires_at,
            created_at: draft.created_at,
            updated_at: draft.created_at,
            success_url: draft.success_url,
        };
        guard.idempotency.insert(
            idem_key,
            IdempotencyRecord {
                fingerprint: draft.fingerprint,
                payment_id: payment_key.clone(),
            },
        );
        guard.external_ids.insert(external_key);
        guard.payments.insert(payment_key, payment.clone());
        Ok(CreatePaymentOutcome::Created(payment))
    }
}

#[async_trait]
impl PaymentStore for MemoryStore {
    async fn import_address(
        &self,
        merchant_id: MerchantId,
        network: Network,
        address: ReceivingAddress,
    ) -> Result<(), StoreError> {
        self.import_address_sync(merchant_id, network, address)
    }

    async fn create_payment(&self, draft: NewPayment) -> Result<CreatePaymentOutcome, StoreError> {
        self.create_payment_sync(draft)
    }
}

fn lock(inner: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    inner.lock().expect("memory store lock poisoned")
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::super::model::{
        Asset, BaseUnits, CheckoutToken, ExternalId, IdempotencyKey, PaymentId,
    };
    use super::*;
    use chrono::DateTime;

    #[test]
    fn concurrent_creates_reserve_distinct_addresses() {
        let store = MemoryStore::new();
        store
            .import_address_sync(merchant(), Network::TronNile, tagged_address(1))
            .unwrap();
        store
            .import_address_sync(merchant(), Network::TronNile, tagged_address(2))
            .unwrap();
        let left = store.clone();
        let right = store.clone();
        let first = thread::spawn(move || left.create_payment_sync(draft("a", "a", 1)));
        let second = thread::spawn(move || right.create_payment_sync(draft("b", "b", 2)));
        let results = [first.join().unwrap(), second.join().unwrap()];
        let addresses: Vec<_> = results
            .iter()
            .map(|result| result.as_ref().unwrap().payment().address.clone())
            .collect();
        assert_ne!(addresses[0], addresses[1]);
    }

    #[test]
    fn concurrent_same_key_replays_one_payment() {
        let store = MemoryStore::new();
        store
            .import_address_sync(merchant(), Network::TronNile, tagged_address(1))
            .unwrap();
        let left = store.clone();
        let right = store.clone();
        let first = thread::spawn(move || left.create_payment_sync(draft("same", "same", 1)));
        let second = thread::spawn(move || right.create_payment_sync(draft("same", "same", 2)));
        let a = first.join().unwrap().unwrap();
        let b = second.join().unwrap().unwrap();
        assert_eq!(a.payment().id, b.payment().id);
        assert_ne!(a.is_replay(), b.is_replay());
    }

    #[test]
    fn one_address_cannot_be_reserved_twice() {
        let store = MemoryStore::new();
        store
            .import_address_sync(merchant(), Network::TronNile, tagged_address(1))
            .unwrap();
        assert!(store.create_payment_sync(draft("a", "a", 1)).is_ok());
        assert_eq!(
            store.create_payment_sync(draft("b", "b", 2)),
            Err(StoreError::EmptyAddressPool)
        );
    }

    fn merchant() -> MerchantId {
        MerchantId::parse("mch_01D39ZY06FGSCTVN4T2V9PKHFZ").unwrap()
    }

    fn draft(key: &str, external: &str, n: u64) -> NewPayment {
        let at = DateTime::from_timestamp(1_767_600_000, 0).unwrap();
        NewPayment {
            id: PaymentId::parse(&format!("pay_{n:026}")).unwrap(),
            merchant_id: merchant(),
            external_id: ExternalId::parse(external).unwrap(),
            idempotency_key: IdempotencyKey::parse(key).unwrap(),
            network: Network::TronNile,
            asset: Asset::Usdt,
            amount: BaseUnits::new(1_000_000).unwrap(),
            checkout_token: CheckoutToken::parse(&format!("cs_{n:032x}")).unwrap(),
            expires_at: at,
            created_at: at,
            success_url: None,
            fingerprint: format!("sha256:{key}"),
        }
    }

    fn tagged_address(tag: u8) -> ReceivingAddress {
        let mut payload = vec![0x41];
        payload.extend(std::iter::repeat_n(tag, 20));
        let encoded = bs58::encode(&payload).with_check().into_string();
        ReceivingAddress::parse(Network::TronNile, &encoded).expect("tagged address")
    }
}
