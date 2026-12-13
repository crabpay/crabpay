use crate::address::ReceivingAddress;
use async_trait::async_trait;

use super::model::{MerchantId, Network};
use super::service::{CreatePaymentOutcome, NewPayment};

/// Persistence port for address reservation and payment creation.
///
/// `create_payment` is one atomic reservation: an idempotent replay, a conflict,
/// or exactly one unused address bound to the new payment.
#[async_trait]
pub trait PaymentStore: Send + Sync {
    /// Adds a watch-only address to the merchant pool.
    async fn import_address(
        &self,
        merchant_id: MerchantId,
        network: Network,
        address: ReceivingAddress,
    ) -> Result<(), StoreError>;

    /// Reserves an address and stores the payment, or replays an identical request.
    async fn create_payment(&self, draft: NewPayment) -> Result<CreatePaymentOutcome, StoreError>;
}

/// Store-level failure. Validation of the command happens before this.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("receiving address pool is empty")]
    EmptyAddressPool,
    #[error("idempotency key was already used with a different payload")]
    IdempotencyConflict,
    #[error("external id already belongs to another payment")]
    ExternalIdConflict,
    #[error("receiving address is already imported")]
    AddressExists,
    #[error("payment network is not configured or its scanner has not initialized")]
    NetworkUnavailable,
    #[error("stored payment state is inconsistent")]
    Inconsistent,
    #[error("payment store query failed")]
    Database,
}
