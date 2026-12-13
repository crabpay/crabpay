//! SolidityNode block scanning over HTTP.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use alloy::primitives::{B256, U256, b256};
use chrono::DateTime;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::Deserialize;
use serde_json::json;
use tronvia::primitives::Address;
use tronvia::types::{BlockInfo, ContractResult};

use crate::address::{ReceivingAddress, TronAddress};
use crate::asset::{Asset, Network};
use crate::payment::model::BaseUnits;

use super::{
    BlockCheckpoint, ChainError, ChainTransfer, FinalizedScanner, FinalizedTransfer,
    RecipientFilter, TxHash,
};

const TRANSFER: B256 = b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");
const MAINNET_GENESIS: &str = "00000000000000001ebf88508a03865c71d452e25f4d51194196a1d22b6653dc";
const NILE_GENESIS: &str = "0000000000000000d698d4192c56cb6be724a558448e2684802de4d6cd8690dc";

pub struct TronScanner {
    network: Network,
    genesis: TxHash,
    token: Address,
    contract: ReceivingAddress,
    node: tronvia::solidity::Solidity,
    http: reqwest::Client,
    block_url: url::Url,
}

impl TronScanner {
    /// Creates a read-only HTTP scanner for a supported TRON network.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid endpoint, API key or network.
    pub fn new(
        mut url: url::Url,
        api_key: Option<&str>,
        network: Network,
        contract: TronAddress,
    ) -> Result<Self, ChainError> {
        let expected_genesis = match network {
            Network::TronMainnet => MAINNET_GENESIS,
            Network::TronNile => NILE_GENESIS,
            Network::Base => return Err(invalid("TRON scanner requires a TRON network")),
        };
        let genesis = parse_hash(expected_genesis)?;
        let token = contract
            .as_str()
            .parse()
            .map_err(|_| invalid("invalid TRC-20 contract"))?;
        let mut builder = tronvia::Client::builder(url.as_str())
            .connect_timeout(Duration::from_secs(5))
            .request_timeout(Duration::from_secs(10));
        let mut headers = HeaderMap::new();
        if let Some(key) = api_key {
            builder = builder.api_key(key);
            let mut header =
                HeaderValue::from_str(key).map_err(|_| invalid("invalid TRON API key"))?;
            header.set_sensitive(true);
            headers.insert("tron-pro-api-key", header);
        }
        let node = builder.build().map_err(sdk_error)?.solidity();
        url.path_segments_mut()
            .map_err(|()| invalid("invalid TRON endpoint"))?
            .pop_if_empty()
            .extend(["walletsolidity", "getblockbynum"]);
        let mut http = reqwest::Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10));
        if url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }) {
            http = http.no_proxy();
        }
        let http = http.build().map_err(|_| provider_error())?;
        Ok(Self {
            network,
            genesis,
            token,
            contract: contract.into(),
            node,
            http,
            block_url: url,
        })
    }

    async fn full_block(&self, height: u64) -> Result<FullBlock, ChainError> {
        let response = self
            .http
            .post(self.block_url.clone())
            .json(&json!({"num": height, "visible": false}))
            .send()
            .await
            .map_err(|_| provider_error())?;
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(ChainError::Throttled);
        }
        let block: FullBlock = response
            .error_for_status()
            .map_err(|_| provider_error())?
            .json()
            .await
            .map_err(|_| invalid("invalid full TRON block response"))?;
        if block.block_header.raw_data.number != height {
            return Err(invalid(
                "TRON endpoint returned a different full block height",
            ));
        }
        Ok(block)
    }

    async fn scan_block(
        &self,
        height: u64,
        parent: &TxHash,
        filter: &dyn RecipientFilter,
        transfers: &mut Vec<FinalizedTransfer>,
    ) -> Result<TxHash, ChainError> {
        let block = self.full_block(height).await?;
        let info = block.block_header.raw_data;
        let block_hash = parse_hash(&block.block_id)?;
        if parse_hash(&info.parent_hash)? != *parent {
            return Err(invalid("solidified TRON block does not link to its parent"));
        }
        let timestamp = DateTime::from_timestamp_millis(info.timestamp)
            .ok_or_else(|| invalid("invalid TRON block timestamp"))?;
        if block.transactions.is_empty() {
            let count = self
                .node
                .get_transaction_count_by_block_num(sdk_height(height)?)
                .await
                .map_err(sdk_error)?;
            return if count == 0 {
                Ok(block_hash)
            } else {
                Err(invalid("TRON block omitted transaction bodies"))
            };
        }
        let batch = self
            .node
            .get_transaction_infos_by_block(sdk_height(height)?)
            .await
            .map_err(sdk_error)?;
        let batch: HashMap<_, _> = batch
            .into_iter()
            .map(|receipt| (receipt.tx_id, receipt))
            .collect();
        if batch.len() != block.transactions.len() {
            return Err(invalid("incomplete solidified TRON receipt batch"));
        }
        // This pass only narrows the database lookup. Verification below remains mandatory.
        let mut candidates = HashSet::new();
        for transaction in &block.transactions {
            for contract in &transaction.raw_data.contract {
                if contract.kind == "TransferContract"
                    && let Some(raw) = contract.parameter.value["to_address"].as_str()
                    && let Ok(to) = tron_address(raw)
                {
                    candidates.insert(to.as_str().to_owned());
                }
            }
        }
        for receipt in batch.values().filter(|receipt| receipt.is_success()) {
            for log in &receipt.logs {
                let topics = log.topics();
                if log.address == self.token && topics.len() == 3 && topics[0] == TRANSFER {
                    candidates.insert(topic_address(topics[2])?.as_str().to_owned());
                }
            }
        }
        let watched = filter.matching(candidates).await?;
        let mut seen = HashSet::new();
        for transaction in block.transactions {
            let tx_id = transaction
                .id
                .parse::<tronvia::primitives::TxId>()
                .map_err(|_| invalid("invalid TRON transaction ID"))?;
            if !seen.insert(tx_id) {
                return Err(invalid("duplicate transaction in solidified TRON block"));
            }
            let receipt = batch
                .get(&tx_id)
                .ok_or_else(|| invalid("missing solidified TRON receipt"))?;
            if receipt.block_timestamp != info.timestamp {
                return Err(invalid("TRON receipt timestamp differs from its block"));
            }
            if !receipt.is_success() {
                continue;
            }

            let tx_hash = parse_hash(&transaction.id)?;
            for (index, contract) in transaction.raw_data.contract.iter().enumerate() {
                if contract.kind != "TransferContract" {
                    continue;
                }
                let native: NativeTransfer =
                    serde_json::from_value(contract.parameter.value.clone())
                        .map_err(|_| invalid("invalid native TRX transfer in block"))?;
                let to = tron_address(&native.to_address)?;
                if !watched.contains(to.as_str()) || native.amount == 0 {
                    continue;
                }
                let result = transaction
                    .results
                    .get(index)
                    .ok_or_else(|| invalid("native TRX transfer has no execution result"))?;
                if result.contract_ret != "SUCCESS" || result.ret.as_deref() == Some("FAILED") {
                    continue;
                }
                transfers.push(FinalizedTransfer {
                    asset: Asset::Trx,
                    transfer: ChainTransfer {
                        network: self.network,
                        tx_hash: tx_hash.clone(),
                        event_index: event_index(index)?,
                        block_number: height,
                        block_timestamp: timestamp,
                        token_contract: None,
                        from: tron_address(&native.owner_address)?,
                        to,
                        amount: base_units(u128::from(native.amount))?,
                        success: true,
                    },
                });
            }

            for (index, log) in receipt.logs.iter().enumerate() {
                let topics = log.topics();
                if log.address != self.token || topics.first() != Some(&TRANSFER) {
                    continue;
                }
                if topics.len() != 3 || log.data.len() != 32 {
                    return Err(invalid("invalid allowlisted TRC-20 transfer log"));
                }
                let to = topic_address(topics[2])?;
                if !watched.contains(to.as_str()) || log.data.iter().all(|byte| *byte == 0) {
                    continue;
                }
                if receipt.vm_status() != ContractResult::Success {
                    return Err(invalid("TRC-20 receipt has no successful TVM result"));
                }
                let amount = u128::try_from(U256::from_be_slice(&log.data))
                    .map_err(|_| invalid("TRC-20 amount exceeds the supported integer range"))?;
                transfers.push(FinalizedTransfer {
                    asset: Asset::Usdt,
                    transfer: ChainTransfer {
                        network: self.network,
                        tx_hash: tx_hash.clone(),
                        event_index: event_index(index)?,
                        block_number: height,
                        block_timestamp: timestamp,
                        token_contract: Some(self.contract.clone()),
                        from: topic_address(topics[1])?,
                        to,
                        amount: base_units(amount)?,
                        success: true,
                    },
                });
            }
        }
        Ok(block_hash)
    }
}

#[async_trait::async_trait]
impl FinalizedScanner for TronScanner {
    fn network(&self) -> Network {
        self.network
    }

    fn range_limit(&self) -> u64 {
        10
    }

    async fn transaction_height(&self, hash: &TxHash) -> Result<Option<u64>, ChainError> {
        let tx_id = hash
            .as_str()
            .parse()
            .map_err(|_| invalid("invalid transaction hash"))?;
        self.node
            .get_transaction_info(tx_id)
            .await
            .map_err(sdk_error)?
            .map(|info| {
                u64::try_from(info.block_number).map_err(|_| invalid("invalid transaction height"))
            })
            .transpose()
    }

    async fn finalized_head(&self) -> Result<BlockCheckpoint, ChainError> {
        if self.checkpoint(0).await?.hash != self.genesis {
            return Err(invalid(
                "TRON endpoint genesis does not match the configured network",
            ));
        }
        checkpoint(self.node.get_now_block().await.map_err(sdk_error)?)
    }

    async fn checkpoint(&self, height: u64) -> Result<BlockCheckpoint, ChainError> {
        checkpoint(
            self.node
                .get_block_by_number(sdk_height(height)?)
                .await
                .map_err(sdk_error)?
                .ok_or(ChainError::NotFound)?,
        )
    }

    async fn scan_finalized_range(
        &self,
        previous: &BlockCheckpoint,
        end: &BlockCheckpoint,
        filter: &dyn RecipientFilter,
    ) -> Result<Vec<FinalizedTransfer>, ChainError> {
        let mut transfers = Vec::new();
        let mut parent = previous.hash.clone();
        for height in previous.height + 1..=end.height {
            parent = self
                .scan_block(height, &parent, filter, &mut transfers)
                .await?;
        }
        if parent != end.hash {
            return Err(invalid(
                "scanned TRON range differs from the solidified checkpoint",
            ));
        }
        Ok(transfers)
    }
}

#[derive(Deserialize)]
struct FullBlock {
    #[serde(rename = "blockID")]
    block_id: String,
    block_header: BlockHeader,
    #[serde(default)]
    transactions: Vec<BlockTransaction>,
}

#[derive(Deserialize)]
struct BlockHeader {
    raw_data: BlockHeaderData,
}

#[derive(Deserialize)]
struct BlockHeaderData {
    number: u64,
    #[serde(rename = "parentHash")]
    parent_hash: String,
    timestamp: i64,
}

#[derive(Deserialize)]
struct BlockTransaction {
    #[serde(rename = "txID")]
    id: String,
    raw_data: TransactionData,
    #[serde(rename = "ret", default)]
    results: Vec<ContractExecution>,
}

#[derive(Deserialize)]
struct TransactionData {
    contract: Vec<TransactionContract>,
}

#[derive(Deserialize)]
struct TransactionContract {
    #[serde(rename = "type")]
    kind: String,
    parameter: ContractParameter,
}

#[derive(Deserialize)]
struct ContractParameter {
    value: serde_json::Value,
}

#[derive(Deserialize)]
struct ContractExecution {
    #[serde(rename = "contractRet")]
    contract_ret: String,
    ret: Option<String>,
}

#[derive(Deserialize)]
struct NativeTransfer {
    owner_address: String,
    to_address: String,
    amount: u64,
}

fn checkpoint(block: BlockInfo) -> Result<BlockCheckpoint, ChainError> {
    Ok(BlockCheckpoint {
        height: u64::try_from(block.number).map_err(|_| invalid("invalid TRON height"))?,
        hash: parse_hash(&alloy::primitives::hex::encode(block.hash.as_slice()))?,
        timestamp: DateTime::from_timestamp_millis(block.timestamp)
            .ok_or_else(|| invalid("invalid TRON block timestamp"))?,
    })
}

fn tron_address(raw: &str) -> Result<ReceivingAddress, ChainError> {
    let address = raw
        .parse::<Address>()
        .map_err(|_| invalid("invalid TRON address"))?;
    normalize(address)
}

fn topic_address(topic: B256) -> Result<ReceivingAddress, ChainError> {
    if topic[..12] != [0; 12] {
        return Err(invalid("invalid indexed TRC-20 address"));
    }
    let bytes: [u8; 20] = topic[12..]
        .try_into()
        .map_err(|_| invalid("invalid TRC-20 address"))?;
    normalize(Address::from_evm_bytes(bytes))
}

fn normalize(address: Address) -> Result<ReceivingAddress, ChainError> {
    TronAddress::parse(&address.to_base58())
        .map(Into::into)
        .map_err(|_| invalid("invalid TRON address"))
}

fn sdk_height(height: u64) -> Result<i64, ChainError> {
    i64::try_from(height).map_err(|_| invalid("invalid TRON height"))
}

fn event_index(index: usize) -> Result<u32, ChainError> {
    u32::try_from(index).map_err(|_| invalid("invalid TRON event index"))
}

fn parse_hash(hash: &str) -> Result<TxHash, ChainError> {
    TxHash::parse(hash).map_err(|_| invalid("invalid TRON hash"))
}

fn base_units(amount: u128) -> Result<BaseUnits, ChainError> {
    BaseUnits::new(amount).map_err(|_| invalid("invalid TRON transfer amount"))
}

fn sdk_error(error: tronvia::Error) -> ChainError {
    if error.status_code() == Some(reqwest::StatusCode::TOO_MANY_REQUESTS) {
        ChainError::Throttled
    } else {
        provider_error()
    }
}

fn provider_error() -> ChainError {
    ChainError::Provider("TRON SolidityNode request failed".into())
}

fn invalid(reason: &str) -> ChainError {
    ChainError::InvalidData(reason.into())
}
