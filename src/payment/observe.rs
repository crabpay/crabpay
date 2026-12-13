use chrono::{DateTime, Utc};

use crate::address::ReceivingAddress;
use crate::chain::ChainTransfer;
use crate::payment::model::BaseUnits;

/// How one confirmed transfer relates to the payment that owns the address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    /// Right contract, recipient, execution, amount, and inclusion time.
    Exact,
    /// Right contract and recipient, but the amount differs.
    Mismatch,
    /// The transfer was included after the payment deadline.
    Late,
    /// Failed execution, another token, or another recipient.
    Irrelevant,
}

/// Classifies a transfer without touching storage.
#[must_use]
pub fn observe(
    payment_address: &ReceivingAddress,
    expected: BaseUnits,
    expires_at: DateTime<Utc>,
    contract: Option<&ReceivingAddress>,
    transfer: &ChainTransfer,
) -> Observation {
    if &transfer.to != payment_address
        || transfer.token_contract.as_ref() != contract
        || !transfer.success
    {
        return Observation::Irrelevant;
    }
    if transfer.block_timestamp > expires_at {
        return Observation::Late;
    }
    if transfer.amount == expected {
        Observation::Exact
    } else {
        Observation::Mismatch
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use crate::chain::TxHash;
    use crate::payment::model::Network;

    use super::*;

    fn transfer(amount: u128, at: DateTime<Utc>, success: bool) -> ChainTransfer {
        let address =
            ReceivingAddress::parse(Network::TronNile, "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t")
                .unwrap();
        ChainTransfer {
            network: Network::TronNile,
            tx_hash: TxHash::parse(
                "aa11bb22cc33dd44ee55ff6677889900aa11bb22cc33dd44ee55ff6677889900",
            )
            .unwrap(),
            event_index: 0,
            block_number: 1,
            block_timestamp: at,
            token_contract: Some(address.clone()),
            from: address.clone(),
            to: address,
            amount: BaseUnits::new(amount).unwrap(),
            success,
        }
    }

    #[test]
    fn exact_mismatch_late_and_irrelevant() {
        let address =
            ReceivingAddress::parse(Network::TronNile, "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t")
                .unwrap();
        let expiry = Utc.with_ymd_and_hms(2026, 12, 7, 12, 0, 0).unwrap();
        let in_window = Utc.with_ymd_and_hms(2026, 12, 7, 11, 0, 0).unwrap();
        let expected = BaseUnits::new(1_000_000).unwrap();
        assert_eq!(
            observe(
                &address,
                expected,
                expiry,
                Some(&address),
                &transfer(1_000_000, in_window, true)
            ),
            Observation::Exact
        );
        assert_eq!(
            observe(
                &address,
                expected,
                expiry,
                Some(&address),
                &transfer(2, in_window, true)
            ),
            Observation::Mismatch
        );
        assert_eq!(
            observe(
                &address,
                expected,
                expiry,
                Some(&address),
                &transfer(1_000_000, expiry + chrono::TimeDelta::seconds(1), true)
            ),
            Observation::Late
        );
        assert_eq!(
            observe(
                &address,
                expected,
                expiry,
                Some(&address),
                &transfer(1_000_000, in_window, false)
            ),
            Observation::Irrelevant
        );
    }
}
