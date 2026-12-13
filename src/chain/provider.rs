//! Normalized chain events.
//!
//! Provider crates convert their DTOs into [`ChainTransfer`] and implement
//! [`FinalizedScanner`]. Domain payment matching stays on this side of the boundary.

use std::{collections::HashSet, fmt};

use crate::address::ReceivingAddress;
use crate::asset::{Asset, Network};
use crate::payment::model::BaseUnits;
use async_trait::async_trait;
use chrono::{DateTime, Utc};

/// A 32-byte transaction id, stored as 64 lowercase hex characters.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TxHash(String);

impl TxHash {
    /// # Errors
    ///
    /// Returns an error when the value is not 64 hex characters. A `0x` prefix
    /// is rejected so every stored hash has one shape.
    pub fn parse(input: &str) -> Result<Self, TxHashError> {
        let input = input.trim();
        if input.len() != 64 || !input.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(TxHashError::Invalid);
        }
        Ok(Self(input.to_ascii_lowercase()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TxHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Why a transaction id was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TxHashError {
    #[error("transaction id must be 64 hex characters")]
    Invalid,
}

/// One observed token transfer. Identity is `(network, tx_hash, event_index)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainTransfer {
    pub network: Network,
    pub tx_hash: TxHash,
    pub event_index: u32,
    pub block_number: u64,
    pub block_timestamp: DateTime<Utc>,
    pub token_contract: Option<ReceivingAddress>,
    pub from: ReceivingAddress,
    pub to: ReceivingAddress,
    pub amount: BaseUnits,
    pub success: bool,
}

/// Canonical block identity for a persisted scan checkpoint.
pub struct BlockCheckpoint {
    pub height: u64,
    pub hash: TxHash,
    pub timestamp: DateTime<Utc>,
}

/// An allowlisted transfer verified against the network's finalized chain.
pub struct FinalizedTransfer {
    pub asset: Asset,
    pub transfer: ChainTransfer,
}

/// Intersect normalized recipients with the addresses monitored for this network.
#[async_trait]
pub trait RecipientFilter: Send + Sync {
    async fn matching(&self, candidates: HashSet<String>) -> Result<HashSet<String>, ChainError>;
}

#[async_trait]
impl RecipientFilter for HashSet<String> {
    async fn matching(
        &self,
        mut candidates: HashSet<String>,
    ) -> Result<HashSet<String>, ChainError> {
        candidates.retain(|address| self.contains(address));
        Ok(candidates)
    }
}

/// Bounded block reads used by the shared settlement worker.
#[async_trait]
pub trait FinalizedScanner: Send + Sync {
    fn network(&self) -> Network;
    fn range_limit(&self) -> u64;
    async fn transaction_height(&self, _hash: &TxHash) -> Result<Option<u64>, ChainError> {
        Ok(None)
    }
    async fn finalized_head(&self) -> Result<BlockCheckpoint, ChainError>;
    async fn checkpoint(&self, height: u64) -> Result<BlockCheckpoint, ChainError>;
    async fn scan_finalized_range(
        &self,
        previous: &BlockCheckpoint,
        end: &BlockCheckpoint,
        filter: &dyn RecipientFilter,
    ) -> Result<Vec<FinalizedTransfer>, ChainError>;
}

/// Failure talking to a chain provider. Details stay in logs, not in payment state.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChainError {
    #[error("chain provider request failed: {0}")]
    Provider(String),
    #[error("chain provider throttled the client")]
    Throttled,
    #[error("chain provider returned invalid data: {0}")]
    InvalidData(String),
    #[error("transfer was not found")]
    NotFound,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tx_hash_is_lowercase_hex_without_a_prefix() {
        let hash =
            TxHash::parse("AA11bb22CC33dd44EE55ff6677889900AA11bb22CC33dd44EE55ff6677889900")
                .unwrap();
        assert!(hash.as_str().chars().all(|c| !c.is_ascii_uppercase()));
        assert!(TxHash::parse(&format!("0x{}", hash.as_str())).is_err());
    }
}
