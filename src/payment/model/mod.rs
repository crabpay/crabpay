//! Payment rules.
//!
//! This module has no Axum, SQLx, serde, or chain-provider types. Amounts are
//! integer base units. A payment moves only through [`PaymentStatus::transition`].

mod amount;
mod ids;
mod payment;
mod redirect;

pub use crate::asset::{Asset, AssetError, Network, NetworkError};
pub use amount::{AmountError, BaseUnits};
pub use ids::{CheckoutToken, ExternalId, IdError, IdempotencyKey, MerchantId, PaymentId};
pub use payment::{
    MAX_EXPIRY_SECONDS, MIN_EXPIRY_SECONDS, Payment, PaymentEvent, PaymentStatus, TransitionError,
};
pub use redirect::{MAX_REDIRECT_LEN, RedirectError, validate_success_url};
