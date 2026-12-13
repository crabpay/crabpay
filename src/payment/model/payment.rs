use chrono::{DateTime, Utc};

use crate::address::ReceivingAddress;

use super::{
    Asset, BaseUnits, CheckoutToken, ExternalId, IdempotencyKey, MerchantId, Network, PaymentId,
};

/// Shortest payment window, in seconds.
pub const MIN_EXPIRY_SECONDS: u64 = 60;

/// Longest payment window, in seconds.
pub const MAX_EXPIRY_SECONDS: u64 = 86_400;

/// Lifecycle of one payment. `SUCCEEDED` and `CLOSED` do not transition again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PaymentStatus {
    /// Waiting for one exact transfer.
    Pending,
    /// A candidate transfer was seen and still needs final verification.
    Confirming,
    /// The transfer is finalized and verified.
    Succeeded,
    /// The window elapsed with no qualifying transfer.
    ///
    /// Scanning continues. A transfer that was included before the deadline
    /// but observed later becomes [`PaymentEvent::LatePaymentDiscovered`],
    /// which moves the payment to review. It is not dropped and it is not
    /// auto-succeeded.
    Expired,
    /// The transfer does not match the payment, or a person must decide.
    ReviewRequired,
    /// A person closed the payment without a success event.
    Closed,
}

impl PaymentStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Confirming => "CONFIRMING",
            Self::Succeeded => "SUCCEEDED",
            Self::Expired => "EXPIRED",
            Self::ReviewRequired => "REVIEW_REQUIRED",
            Self::Closed => "CLOSED",
        }
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Closed)
    }

    /// Parses a status stored in Postgres.
    #[must_use]
    pub fn parse(input: &str) -> Option<Self> {
        Some(match input {
            "PENDING" => Self::Pending,
            "CONFIRMING" => Self::Confirming,
            "SUCCEEDED" => Self::Succeeded,
            "EXPIRED" => Self::Expired,
            "REVIEW_REQUIRED" => Self::ReviewRequired,
            "CLOSED" => Self::Closed,
            _ => return None,
        })
    }

    /// Applies one event. Pairs that are not part of the lifecycle are rejected,
    /// so a new event fails closed until it is added here.
    ///
    /// # Errors
    ///
    /// Returns an error when `event` is not legal for this status.
    pub const fn transition(self, event: PaymentEvent) -> Result<Self, TransitionError> {
        let next = match (self, event) {
            (Self::Pending, PaymentEvent::CredibleTransferObserved) => Self::Confirming,
            (Self::Pending, PaymentEvent::DeadlinePassed) => Self::Expired,
            (Self::Pending, PaymentEvent::MismatchObserved) => Self::ReviewRequired,
            (Self::Confirming, PaymentEvent::FinalizedAndVerified) => Self::Succeeded,
            (
                Self::Confirming,
                PaymentEvent::VerificationFailed | PaymentEvent::MismatchObserved,
            ) => Self::ReviewRequired,
            (Self::Expired, PaymentEvent::LatePaymentDiscovered) => Self::ReviewRequired,
            (Self::ReviewRequired, PaymentEvent::ReconciledApproval) => Self::Succeeded,
            (Self::ReviewRequired, PaymentEvent::ExplicitResolution) => Self::Closed,
            _ => {
                return Err(TransitionError { from: self, event });
            }
        };
        Ok(next)
    }
}

impl std::fmt::Display for PaymentStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Facts the matcher or an operator asks the state machine to accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PaymentEvent {
    CredibleTransferObserved,
    DeadlinePassed,
    MismatchObserved,
    FinalizedAndVerified,
    VerificationFailed,
    LatePaymentDiscovered,
    ReconciledApproval,
    ExplicitResolution,
}

/// A rejected status change. The payment is left as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("cannot apply {event:?} while payment is {from}")]
pub struct TransitionError {
    pub from: PaymentStatus,
    pub event: PaymentEvent,
}

/// A created payment. The address is reserved for this payment only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payment {
    pub id: PaymentId,
    pub merchant_id: MerchantId,
    pub external_id: ExternalId,
    pub idempotency_key: IdempotencyKey,
    pub network: Network,
    pub asset: Asset,
    pub amount: BaseUnits,
    pub status: PaymentStatus,
    pub address: ReceivingAddress,
    pub checkout_token: CheckoutToken,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub success_url: Option<String>,
}

impl Payment {
    /// Moves the payment when `event` is legal and stamps `at`.
    ///
    /// # Errors
    ///
    /// Returns the current status unchanged when the event is illegal.
    /// A succeeded payment cannot be reversed.
    pub fn apply(&mut self, event: PaymentEvent, at: DateTime<Utc>) -> Result<(), TransitionError> {
        self.status = self.status.transition(event)?;
        self.updated_at = at;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_the_lifecycle() {
        let cases = [
            (
                PaymentStatus::Pending,
                PaymentEvent::CredibleTransferObserved,
                PaymentStatus::Confirming,
            ),
            (
                PaymentStatus::Pending,
                PaymentEvent::DeadlinePassed,
                PaymentStatus::Expired,
            ),
            (
                PaymentStatus::Pending,
                PaymentEvent::MismatchObserved,
                PaymentStatus::ReviewRequired,
            ),
            (
                PaymentStatus::Confirming,
                PaymentEvent::FinalizedAndVerified,
                PaymentStatus::Succeeded,
            ),
            (
                PaymentStatus::Confirming,
                PaymentEvent::VerificationFailed,
                PaymentStatus::ReviewRequired,
            ),
            (
                PaymentStatus::Expired,
                PaymentEvent::LatePaymentDiscovered,
                PaymentStatus::ReviewRequired,
            ),
            (
                PaymentStatus::ReviewRequired,
                PaymentEvent::ReconciledApproval,
                PaymentStatus::Succeeded,
            ),
            (
                PaymentStatus::ReviewRequired,
                PaymentEvent::ExplicitResolution,
                PaymentStatus::Closed,
            ),
        ];
        for (from, event, to) in cases {
            assert_eq!(from.transition(event), Ok(to));
        }
    }

    #[test]
    fn terminal_and_late_paths_do_not_silently_succeed() {
        let at = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let mut payment = sample(at);
        payment
            .apply(PaymentEvent::CredibleTransferObserved, at)
            .unwrap();
        payment
            .apply(PaymentEvent::FinalizedAndVerified, at)
            .unwrap();
        assert_eq!(payment.status, PaymentStatus::Succeeded);
        assert!(payment.apply(PaymentEvent::DeadlinePassed, at).is_err());
        assert_eq!(payment.status, PaymentStatus::Succeeded);

        assert!(
            PaymentStatus::Expired
                .transition(PaymentEvent::FinalizedAndVerified)
                .is_err()
        );
        assert!(
            PaymentStatus::Pending
                .transition(PaymentEvent::LatePaymentDiscovered)
                .is_err()
        );
        assert!(
            PaymentStatus::Closed
                .transition(PaymentEvent::ReconciledApproval)
                .is_err()
        );
    }

    fn sample(at: DateTime<Utc>) -> Payment {
        Payment {
            id: PaymentId::parse("pay_01D39ZY06FGSCTVN4T2V9PKHFZ").unwrap(),
            merchant_id: MerchantId::parse("mch_01D39ZY06FGSCTVN4T2V9PKHFZ").unwrap(),
            external_id: ExternalId::parse("order-10027").unwrap(),
            idempotency_key: IdempotencyKey::parse("order-10027").unwrap(),
            network: Network::TronNile,
            asset: Asset::Usdt,
            amount: BaseUnits::new(10_500_000).unwrap(),
            status: PaymentStatus::Pending,
            address: ReceivingAddress::parse(
                Network::TronNile,
                "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t",
            )
            .unwrap(),
            checkout_token: CheckoutToken::parse("cs_aabbccddeeff00112233445566778899").unwrap(),
            expires_at: at,
            created_at: at,
            updated_at: at,
            success_url: None,
        }
    }
}
