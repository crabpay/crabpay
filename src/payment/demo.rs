//! Simulated deposits for an isolated demo database. Uses the live matching logic.

use crate::db::Pool;
use crate::db::query as sql;
use chrono::{DateTime, TimeDelta, Utc};
use sha2::{Digest, Sha256};

use crate::address::ReceivingAddress;
use crate::chain::{ChainTransfer, FinalizedTransfer, TxHash};
use crate::payment::{Asset, BaseUnits, Network};

use super::scan::{ScanError, expire_due, ingest_finalized_transfer};

/// Delivers queued synthetic transfers through the normal finalized matcher.
pub async fn process_demo_simulations(
    pool: &Pool,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), ScanError> {
    let enabled: bool =
        sql::query_scalar("SELECT EXISTS (SELECT 1 FROM deployment_mode WHERE mode = 'demo')")
            .fetch_one(pool)
            .await
            .map_err(db_error)?;
    if !enabled {
        return Ok(());
    }
    for _ in 0..20 {
        let mut tx = pool.begin().await.map_err(db_error)?;
        let simulation: Option<Simulation> = sql::query_as(
            "SELECT d.id, d.outcome, d.created_at, p.network, p.asset, p.receiving_address AS address,
                    s.quote_contract_address AS contract_address, p.amount_base_units::text AS amount_base_units, p.expires_at
             FROM demo_simulations d
             JOIN checkout_sessions s ON s.id = d.session_id AND s.merchant_id = d.merchant_id
             JOIN payments p ON p.id = s.payment_id
             WHERE d.processed_at IS NULL AND NOT s.livemode
               AND ((p.network = 'base' AND p.asset IN ('USDC','USDT') AND p.receiving_address LIKE '0xdeaddec0%')
                OR (p.network = 'tron-mainnet' AND p.asset = 'USDT' AND p.receiving_address LIKE 'TWGdJM%'))
             ORDER BY d.created_at, d.id LIMIT 1 FOR UPDATE OF d SKIP LOCKED",
        )
        .sqlite(
            "SELECT d.id, d.outcome, d.created_at, p.network, p.asset, p.receiving_address AS address,
                    s.quote_contract_address AS contract_address, p.amount_base_units, p.expires_at
             FROM demo_simulations d
             JOIN checkout_sessions s ON s.id = d.session_id AND s.merchant_id = d.merchant_id
             JOIN payments p ON p.id = s.payment_id
             WHERE d.processed_at IS NULL AND NOT s.livemode
               AND ((p.network = 'base' AND p.asset IN ('USDC','USDT') AND p.receiving_address LIKE '0xdeaddec0%')
                OR (p.network = 'tron-mainnet' AND p.asset = 'USDT' AND p.receiving_address LIKE 'TWGdJM%'))
             ORDER BY d.created_at, d.id LIMIT 1",
        )
        .fetch_optional(&mut tx)
        .await
        .map_err(db_error)?;
        let Some(simulation) = simulation else {
            break;
        };
        let (network, asset, from) = match simulation.network.as_str() {
            "base" => (
                Network::Base,
                Asset::parse(&simulation.asset).map_err(|_| ScanError::Database)?,
                "0xdeaddec0ffffffffffffffffffffffffffffffff",
            ),
            "tron-mainnet" => (
                Network::TronMainnet,
                Asset::Usdt,
                "T9yD14Nj9j7xAB4dbGeiX9h8unkKHxuWwb",
            ),
            _ => return Err(ScanError::Database),
        };
        let finalized = FinalizedTransfer {
            asset,
            transfer: simulation.transfer(network, from)?,
        };
        ingest_finalized_transfer(&mut tx, &finalized, now, public_base_url).await?;
        sql::query("UPDATE demo_simulations SET processed_at = $2 WHERE id = $1")
            .bind(simulation.id)
            .bind(now)
            .execute(&mut tx)
            .await
            .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
    }
    expire_due(pool, now, Some((Network::Base, now)), public_base_url).await
}

#[derive(sqlx::FromRow)]
struct Simulation {
    id: String,
    outcome: String,
    created_at: DateTime<Utc>,
    network: String,
    asset: String,
    address: String,
    contract_address: Option<String>,
    amount_base_units: String,
    expires_at: DateTime<Utc>,
}

impl Simulation {
    fn transfer(&self, network: Network, from: &str) -> Result<ChainTransfer, ScanError> {
        let amount = self
            .amount_base_units
            .parse::<u128>()
            .map_err(|_| ScanError::Database)?;
        let adjusted = match self.outcome.as_str() {
            "underpaid" => amount.checked_sub(1),
            "overpaid" => amount.checked_add(1),
            _ => Some(amount),
        }
        .and_then(|amount| BaseUnits::new(amount).ok())
        .ok_or(ScanError::Database)?;
        let at = if self.outcome == "late" {
            self.expires_at + TimeDelta::seconds(1)
        } else {
            self.created_at.min(self.expires_at)
        };
        let parse = |address: &str| {
            ReceivingAddress::parse(network, address).map_err(|_| ScanError::Database)
        };
        let token_contract = parse(
            self.contract_address
                .as_deref()
                .ok_or(ScanError::Database)?,
        )?;
        Ok(ChainTransfer {
            network,
            tx_hash: TxHash::parse(&hex::encode(Sha256::digest(self.id.as_bytes())))
                .map_err(|_| ScanError::Database)?,
            event_index: 0,
            block_number: 0,
            block_timestamp: at,
            token_contract: Some(token_contract),
            from: parse(from)?,
            to: parse(&self.address)?,
            amount: adjusted,
            success: true,
        })
    }
}

fn db_error(err: sqlx::Error) -> ScanError {
    tracing::warn!(error = %err, "demo settlement query failed");
    ScanError::Database
}
