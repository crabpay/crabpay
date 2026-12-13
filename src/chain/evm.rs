//! Finalized ERC-20 block-range scanning over HTTP JSON-RPC.

use std::collections::HashSet;
use std::time::Duration;

use alloy::primitives::{Address, B256, U256, b256};
use alloy::providers::{DynProvider, Provider, ProviderBuilder};
use alloy::rpc::types::{BlockNumberOrTag, Filter, Log};
use alloy::transports::http::reqwest;
use chrono::DateTime;

use crate::address::ReceivingAddress;
use crate::asset::{Asset, Network, launch_pairs};
use crate::payment::model::BaseUnits;

use super::{
    BlockCheckpoint, ChainError, ChainTransfer, FinalizedScanner, FinalizedTransfer,
    RecipientFilter, TxHash,
};

const TRANSFER: B256 = b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");

/// A finalized ERC-20 scanner. Network settings stay inside the adapter.
pub struct EvmScanner {
    provider: DynProvider,
    network: Network,
    chain_id: u64,
    contracts: Vec<(Address, Asset)>,
}

impl EvmScanner {
    /// Connects the Base mainnet scanner to an HTTP JSON-RPC endpoint.
    ///
    /// # Errors
    ///
    /// Returns an error if the asset configuration is invalid or the HTTP client cannot be built.
    pub fn base(url: url::Url) -> Result<Self, ChainError> {
        let mut contracts = Vec::new();
        let mut chain_id = None;
        for pair in launch_pairs().iter().filter(|p| p.network == Network::Base) {
            let address: Address = pair
                .contract_address(None)
                .ok_or_else(|| invalid("missing Base token contract"))?
                .parse()
                .map_err(|_| invalid("invalid Base token contract"))?;
            if contracts.iter().any(|(existing, _)| *existing == address)
                || (!contracts.is_empty() && chain_id != pair.chain_id)
            {
                return Err(invalid("inconsistent Base asset registry"));
            }
            chain_id = pair.chain_id;
            contracts.push((address, pair.asset));
        }
        let chain_id = chain_id.ok_or_else(|| invalid("missing Base chain ID"))?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ChainError::Provider("could not initialize the EVM HTTP client".into()))?;
        Ok(Self {
            provider: ProviderBuilder::default()
                .connect_reqwest(client, url)
                .erased(),
            network: Network::Base,
            chain_id,
            contracts,
        })
    }

    async fn block(&self, number: BlockNumberOrTag) -> Result<BlockCheckpoint, ChainError> {
        let block = rpc(self.provider.get_block_by_number(number).into_future())
            .await?
            .ok_or(ChainError::NotFound)?;
        let header = block.header;
        if let BlockNumberOrTag::Number(expected) = number
            && header.number != expected
        {
            return Err(invalid("RPC returned a different block height"));
        }
        let timestamp = i64::try_from(header.timestamp)
            .ok()
            .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
            .ok_or_else(|| invalid("invalid block timestamp"))?;
        Ok(BlockCheckpoint {
            height: header.number,
            hash: normalize_hash(header.hash)?,
            timestamp,
        })
    }
}

#[async_trait::async_trait]
impl FinalizedScanner for EvmScanner {
    fn network(&self) -> Network {
        self.network
    }

    fn range_limit(&self) -> u64 {
        100
    }

    async fn transaction_height(&self, hash: &TxHash) -> Result<Option<u64>, ChainError> {
        let hash: B256 = hash
            .as_str()
            .parse()
            .map_err(|_| invalid("invalid transaction hash"))?;
        Ok(
            rpc(self.provider.get_transaction_receipt(hash).into_future())
                .await?
                .and_then(|receipt| receipt.block_number),
        )
    }

    async fn finalized_head(&self) -> Result<BlockCheckpoint, ChainError> {
        let chain_id = rpc(self.provider.get_chain_id().into_future()).await?;
        if chain_id != self.chain_id {
            return Err(invalid(
                "RPC chain ID does not match the configured network",
            ));
        }
        self.block(BlockNumberOrTag::Finalized).await
    }

    async fn checkpoint(&self, height: u64) -> Result<BlockCheckpoint, ChainError> {
        self.block(BlockNumberOrTag::Number(height)).await
    }

    /// Finds and verifies transfers within a caller-supplied finalized range.
    ///
    /// # Errors
    ///
    /// Returns an error on incomplete or inconsistent evidence so the caller can retry the range.
    async fn scan_finalized_range(
        &self,
        previous: &BlockCheckpoint,
        end: &BlockCheckpoint,
        filter: &dyn RecipientFilter,
    ) -> Result<Vec<FinalizedTransfer>, ChainError> {
        let from = previous.height + 1;
        let to = end.height;
        let log_filter = Filter::new()
            .address(
                self.contracts
                    .iter()
                    .map(|(address, _)| *address)
                    .collect::<Vec<_>>(),
            )
            .event_signature(TRANSFER)
            .from_block(from)
            .to_block(to);
        let mut logs = rpc(self.provider.get_logs(&log_filter)).await?;
        logs.sort_by_key(|log| (log.block_number, log.log_index));
        let mut candidates = HashSet::new();
        let mut parsed = Vec::with_capacity(logs.len());
        for log in logs {
            let &(contract, asset) = self
                .contracts
                .iter()
                .find(|(address, _)| *address == log.address())
                .ok_or_else(|| invalid("unexpected Base token contract"))?;
            let topics = log.topics();
            if log.removed
                || topics.len() != 3
                || topics[0] != TRANSFER
                || log.data().data.len() != 32
            {
                return Err(invalid("RPC returned an invalid ERC-20 Transfer log"));
            }
            let recipient = indexed_address(topics[2])?;
            let recipient = normalize(self.network, recipient);
            candidates.insert(recipient.as_str().to_owned());
            parsed.push((log, recipient, contract, asset));
        }
        let watched = filter.matching(candidates).await?;
        let mut transfers = Vec::new();
        for (log, recipient, contract, asset) in parsed {
            if !watched.contains(recipient.as_str()) {
                continue;
            }
            let amount = U256::from_be_slice(&log.data().data);
            if amount.is_zero() {
                continue;
            }
            let amount = u128::try_from(amount)
                .ok()
                .and_then(|value| BaseUnits::new(value).ok())
                .ok_or_else(|| invalid("transfer amount exceeds the supported integer range"))?;
            let height = log
                .block_number
                .ok_or_else(|| invalid("log has no height"))?;
            if !(from..=to).contains(&height) {
                return Err(invalid("log is outside the requested range"));
            }
            let hash = log
                .block_hash
                .ok_or_else(|| invalid("log has no block hash"))?;
            let tx_id = log
                .transaction_hash
                .ok_or_else(|| invalid("log has no transaction ID"))?;
            let index = log
                .log_index
                .ok_or_else(|| invalid("log has no event index"))?;
            let receipt = rpc(self.provider.get_transaction_receipt(tx_id).into_future())
                .await?
                .ok_or(ChainError::NotFound)?;
            if !receipt.status()
                || receipt.transaction_hash != tx_id
                || receipt.block_number != Some(height)
                || receipt.block_hash != Some(hash)
                || !receipt
                    .inner
                    .logs()
                    .iter()
                    .any(|candidate| same_log(candidate, &log))
            {
                return Err(invalid("ERC-20 log does not match a successful receipt"));
            }
            let block = self.block(BlockNumberOrTag::Number(height)).await?;
            if block.hash != normalize_hash(hash)? {
                return Err(invalid("ERC-20 receipt block is not canonical"));
            }
            transfers.push(FinalizedTransfer {
                asset,
                transfer: ChainTransfer {
                    network: self.network,
                    tx_hash: normalize_hash(tx_id)?,
                    event_index: u32::try_from(index)
                        .map_err(|_| invalid("log index is too large"))?,
                    block_number: height,
                    block_timestamp: block.timestamp,
                    token_contract: Some(normalize(self.network, contract)),
                    from: normalize(self.network, indexed_address(log.topics()[1])?),
                    to: recipient,
                    amount,
                    success: true,
                },
            });
        }
        Ok(transfers)
    }
}

fn indexed_address(topic: B256) -> Result<Address, ChainError> {
    if topic[..12] != [0; 12] {
        return Err(invalid("invalid indexed ERC-20 address"));
    }
    Ok(Address::from_slice(&topic[12..]))
}

fn same_log(candidate: &Log, original: &Log) -> bool {
    candidate.log_index == original.log_index && candidate.inner == original.inner
}

fn normalize(network: Network, address: Address) -> ReceivingAddress {
    ReceivingAddress::parse(network, &format!("{address:#x}")).expect("valid EVM address")
}

fn normalize_hash(hash: B256) -> Result<TxHash, ChainError> {
    TxHash::parse(&format!("{hash:x}")).map_err(|_| invalid("invalid block or transaction hash"))
}

async fn rpc<T>(
    request: impl Future<Output = alloy::transports::TransportResult<T>>,
) -> Result<T, ChainError> {
    tokio::time::timeout(Duration::from_secs(10), request)
        .await
        .map_err(|_| ChainError::Provider("EVM RPC timed out".to_owned()))?
        .map_err(|_| ChainError::Provider("EVM RPC request failed".to_owned()))
}

fn invalid(reason: &str) -> ChainError {
    ChainError::InvalidData(reason.to_owned())
}
