use std::sync::atomic::{AtomicU64, Ordering};

use ulid::Ulid;
use uuid::Uuid;

use super::model::{CheckoutToken, PaymentId};

/// Allocates payment ids and checkout tokens.
pub trait Ids {
    fn payment_id(&self) -> PaymentId;
    fn checkout_token(&self) -> CheckoutToken;
}

/// Monotonic ids for tests. Payment ids are decimal ULIDs; tokens are hex.
#[derive(Debug)]
pub struct SequenceIds {
    next: AtomicU64,
}

impl SequenceIds {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next: AtomicU64::new(1),
        }
    }
}

impl Default for SequenceIds {
    fn default() -> Self {
        Self::new()
    }
}

impl Ids for SequenceIds {
    fn payment_id(&self) -> PaymentId {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        PaymentId::parse(&format!("pay_{n:026}")).expect("sequence fits a ULID body")
    }

    fn checkout_token(&self) -> CheckoutToken {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        CheckoutToken::parse(&format!("cs_{n:032x}")).expect("sequence fits a checkout token")
    }
}

/// Production ids: a ULID for the payment and a random UUID for the checkout token.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemIds;

impl Ids for SystemIds {
    fn payment_id(&self) -> PaymentId {
        let body = Ulid::generate().to_string();
        PaymentId::parse(&format!("pay_{body}")).expect("generated ULID is valid")
    }

    fn checkout_token(&self) -> CheckoutToken {
        CheckoutToken::parse(&format!("cs_{}", Uuid::new_v4().simple()))
            .expect("UUID hex is a checkout token")
    }
}
