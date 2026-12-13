//! Expire payments, ingest confirmed transfers, and write the outbox.
//!
//! A payment becomes `SUCCEEDED` only after an exact in-window transfer and a
//! finalized verification. A second scan of the same transfer does not write
//! another success event. Webhook delivery is separate and cannot roll this back.

use crate::db::query as sql;
use std::collections::HashSet;

use crate::db::Pool;
use chrono::{DateTime, Utc};

use crate::address::ReceivingAddress;
use crate::chain::{BlockCheckpoint, ChainError, FinalizedScanner, FinalizedTransfer};
use crate::payment::model::{BaseUnits, Network, PaymentEvent, PaymentStatus};
use crate::payment::observe::{Observation, observe};

/// One scan tick failed before it could finish the batch.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("payment scan query failed")]
    Database,
    #[error("block scanner failed: {0}")]
    Chain(#[from] ChainError),
}

/// Expires due TRON payments when no TRON scanner is configured.
///
/// # Errors
/// Returns [`ScanError::Database`] when Postgres rejects a statement.
pub async fn expire_unscanned_tron_payments(
    pool: &Pool,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), ScanError> {
    expire_due(pool, now, None, public_base_url).await
}

/// Scans and commits one finalized block range.
///
/// # Errors
///
/// A failed or incomplete RPC response leaves the saved checkpoint unchanged.
pub async fn scan_finalized_once(
    pool: &Pool,
    scanner: &dyn FinalizedScanner,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), ScanError> {
    let network = scanner.network();
    let head = scanner.finalized_head().await?;
    let checkpoint: Option<(i64, String)> =
        sql::query_as("SELECT last_height, last_hash::text FROM scan_cursors WHERE network = $1")
            .sqlite("SELECT last_height, last_hash FROM scan_cursors WHERE network = $1")
            .bind(network.as_str())
            .fetch_optional(pool)
            .await
            .map_err(db_err)?;
    let Some((last_height, last_hash)) = checkpoint else {
        let initial = initial_checkpoint(pool, scanner, head).await?;
        sql::query(
            "INSERT INTO scan_cursors (network, last_height, last_hash)
             VALUES ($1, $2, $3) ON CONFLICT (network) DO NOTHING",
        )
        .bind(network.as_str())
        .bind(i64::try_from(initial.height).map_err(|_| ScanError::Database)?)
        .bind(initial.hash.as_str())
        .execute(pool)
        .await
        .map_err(db_err)?;
        return Ok(());
    };
    let last = u64::try_from(last_height).map_err(|_| ScanError::Database)?;
    if head.height < last {
        return Err(
            ChainError::InvalidData("finalized head is behind the checkpoint".into()).into(),
        );
    }
    let previous = scanner.checkpoint(last).await?;
    if previous.hash.as_str() != last_hash {
        return Err(ChainError::InvalidData("finalized checkpoint changed".into()).into());
    }
    if head.height == last {
        return expire_due(
            pool,
            now,
            Some((network, previous.timestamp)),
            public_base_url,
        )
        .await;
    }
    let first = last + 1;
    let active: bool = sql::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM payment_addresses
        WHERE network = $1 AND state IN ('reserved','used'))",
    )
    .bind(network.as_str())
    .fetch_one(pool)
    .await
    .map_err(db_err)?;
    let end = if active {
        first
            .saturating_add(scanner.range_limit().saturating_sub(1))
            .min(head.height)
    } else {
        head.height
    };
    let boundary = scanner.checkpoint(end).await?;
    let transfers = if active {
        scanner
            .scan_finalized_range(&previous, &boundary, &AddressFilter { pool, network })
            .await?
    } else {
        Vec::new()
    };
    if scanner.checkpoint(end).await?.hash != boundary.hash {
        return Err(ChainError::InvalidData("finalized block changed during scan".into()).into());
    }

    let mut tx = pool.begin().await.map_err(db_err)?;
    let checkpoint = sql::query(
        "UPDATE scan_cursors
         SET last_height = $3, last_hash = $4, updated_at = $5
         WHERE network = $1 AND last_height = $2 AND last_hash = $6",
    )
    .bind(network.as_str())
    .bind(last_height)
    .bind(i64::try_from(end).map_err(|_| ScanError::Database)?)
    .bind(boundary.hash.as_str())
    .bind(now)
    .bind(&last_hash)
    .execute(&mut tx)
    .await
    .map_err(db_err)?;
    if checkpoint.rows_affected() != 1 {
        return Err(ScanError::Database);
    }
    for finalized in &transfers {
        ingest_finalized_transfer(&mut tx, finalized, now, public_base_url).await?;
    }
    if network.is_tron() {
        review_unverified_legacy(&mut tx, network, boundary.timestamp, now, public_base_url)
            .await?;
    }
    tx.commit().await.map_err(db_err)?;
    expire_due(
        pool,
        now,
        Some((network, boundary.timestamp)),
        public_base_url,
    )
    .await
}

async fn initial_checkpoint(
    pool: &Pool,
    scanner: &dyn FinalizedScanner,
    head: BlockCheckpoint,
) -> Result<BlockCheckpoint, ScanError> {
    if !scanner.network().is_tron() {
        return Ok(head);
    }
    let earliest: Option<DateTime<Utc>> = sql::query_scalar(
        "SELECT MIN(created_at) FROM payments
         WHERE network = $1 AND status IN ('PENDING', 'CONFIRMING', 'EXPIRED')",
    )
    .bind(scanner.network().as_str())
    .fetch_one(pool)
    .await
    .map_err(db_err)?;
    let earliest =
        earliest.and_then(|since| DateTime::from_timestamp_millis(since.timestamp_millis()));
    let Some(earliest) = earliest.filter(|since| *since <= head.timestamp) else {
        return Ok(head);
    };
    let (mut low, mut high) = (0, head.height);
    while low < high {
        let middle = low + (high - low) / 2;
        if scanner.checkpoint(middle).await?.timestamp < earliest {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    Ok(scanner.checkpoint(low.saturating_sub(1)).await?)
}

async fn review_unverified_legacy(
    tx: &mut crate::db::Transaction<'_>,
    network: Network,
    through: DateTime<Utc>,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), ScanError> {
    let rows: Vec<IndexedConfirmation> = sql::query_as(
        "SELECT p.id, p.merchant_id, p.status, p.network, p.asset, p.amount_base_units::text,
                p.receiving_address, p.checkout_token, p.expires_at, t.id AS evidence
         FROM payments p JOIN chain_transfers t ON t.payment_id = p.id
         WHERE p.network = $1 AND p.status = 'CONFIRMING'
           AND t.position_kind = 'indexed' AND t.block_timestamp <= $2
         FOR UPDATE OF p",
    )
    .sqlite(
        "SELECT p.id, p.merchant_id, p.status, p.network, p.asset, p.amount_base_units,
                p.receiving_address, p.checkout_token, p.expires_at, t.id AS evidence
         FROM payments p JOIN chain_transfers t ON t.payment_id = p.id
         WHERE p.network = $1 AND p.status = 'CONFIRMING'
           AND t.position_kind = 'indexed' AND t.block_timestamp <= $2",
    )
    .bind(network.as_str())
    .bind(through)
    .fetch_all(&mut *tx)
    .await
    .map_err(db_err)?;
    for IndexedConfirmation { row, evidence } in rows {
        note_reconciliation(
            tx,
            &row,
            &evidence,
            "legacy indexed transfer did not verify on the solidified chain",
        )
        .await
        .map_err(db_err)?;
        write_status(
            tx,
            &row,
            PaymentStatus::ReviewRequired,
            vec!["payment.review_required"],
            now,
            public_base_url,
        )
        .await?;
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct IndexedConfirmation {
    #[sqlx(flatten)]
    row: PaymentRow,
    evidence: String,
}

pub(super) async fn expire_due(
    pool: &Pool,
    now: DateTime<Utc>,
    finalized: Option<(Network, DateTime<Utc>)>,
    public_base_url: &str,
) -> Result<(), ScanError> {
    if let Some((network, timestamp)) = finalized {
        return expire_network_batch(pool, network, timestamp.min(now), now, public_base_url).await;
    }
    for network in [Network::TronMainnet, Network::TronNile] {
        expire_network_batch(pool, network, now, now, public_base_url).await?;
    }
    Ok(())
}

// One bounded batch per network per tick. Successful transitions leave the partial index.
async fn expire_network_batch(
    pool: &Pool,
    network: Network,
    cutoff: DateTime<Utc>,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), ScanError> {
    let due: Vec<PaymentRow> = sql::query_as(
        "SELECT id, merchant_id, status, network, asset,
                CAST(amount_base_units AS TEXT) AS amount_base_units,
                receiving_address, checkout_token, expires_at
         FROM payments WHERE status = 'PENDING' AND network = $1 AND expires_at <= $2
         ORDER BY expires_at, id LIMIT 500",
    )
    .bind(network.as_str())
    .bind(cutoff)
    .fetch_all(pool)
    .await
    .map_err(db_err)?;
    for row in due {
        let mut tx = pool.begin().await.map_err(db_err)?;
        write_status(
            &mut tx,
            &row,
            PaymentStatus::Expired,
            vec!["payment.expired"],
            now,
            public_base_url,
        )
        .await?;
        tx.commit().await.map_err(db_err)?;
    }
    Ok(())
}

// The linked payment is locked before the session, as in automatic settlement.
pub(crate) async fn expire_checkout_payment(
    tx: &mut crate::db::Transaction<'_>,
    id: &str,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<bool, ScanError> {
    let row: PaymentRow = sql::query_as(
        "SELECT id, merchant_id, status, network, asset,
                amount_base_units::text AS amount_base_units,
                receiving_address::text AS receiving_address, checkout_token, expires_at
         FROM payments WHERE id = $1 FOR UPDATE",
    )
    .sqlite(
        "SELECT id, merchant_id, status, network, asset,
                amount_base_units AS amount_base_units,
                receiving_address AS receiving_address, checkout_token, expires_at
         FROM payments WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(db_err)?;
    match PaymentStatus::parse(&row.status) {
        Some(PaymentStatus::Pending) => {
            write_status(
                tx,
                &row,
                PaymentStatus::Expired,
                vec!["payment.expired"],
                now,
                public_base_url,
            )
            .await?;
            Ok(true)
        }
        Some(PaymentStatus::Expired) => Ok(true),
        _ => Ok(false),
    }
}

struct AddressFilter<'a> {
    pool: &'a Pool,
    network: Network,
}

#[async_trait::async_trait]
impl crate::chain::RecipientFilter for AddressFilter<'_> {
    async fn matching(&self, candidates: HashSet<String>) -> Result<HashSet<String>, ChainError> {
        if candidates.is_empty() {
            return Ok(HashSet::new());
        }
        let matches: Vec<String> = sql::query_scalar(
            "SELECT a.address FROM jsonb_array_elements_text($2::jsonb) AS c(address)
             JOIN payment_addresses a ON a.network = $1 AND a.address = c.address
             WHERE a.state IN ('reserved','used')",
        )
        .sqlite(
            "SELECT a.address FROM json_each($2) c CROSS JOIN payment_addresses a
             WHERE a.network = $1 AND a.address = c.value AND a.state IN ('reserved','used')",
        )
        .bind(self.network.as_str())
        .bind(serde_json::json!(candidates))
        .fetch_all(self.pool)
        .await
        .map_err(|_| ChainError::Provider("recipient lookup failed".into()))?;
        Ok(matches.into_iter().collect())
    }
}

pub(super) async fn ingest_finalized_transfer(
    tx: &mut crate::db::Transaction<'_>,
    finalized: &FinalizedTransfer,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), ScanError> {
    let transfer = &finalized.transfer;
    let asset = finalized.asset;
    let contract = transfer.token_contract.as_ref();
    let position_kind = if asset.is_native() { "native" } else { "log" };
    let inserted: Option<String> = sql::query_scalar(
        "INSERT INTO chain_transfers (
            id, network, tx_hash, event_index, block_number, block_timestamp,
            token_contract, from_address, to_address, amount_base_units, success, position_kind
         ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10::numeric, $11, $12
         )
         ON CONFLICT (network, tx_hash, position_kind, event_index) DO NOTHING
         RETURNING id",
    )
    .sqlite(
        "INSERT INTO chain_transfers (
            id, network, tx_hash, event_index, block_number, block_timestamp,
            token_contract, from_address, to_address, amount_base_units, success, position_kind
         ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12
         )
         ON CONFLICT (network, tx_hash, position_kind, event_index) DO NOTHING
         RETURNING id",
    )
    .bind(format!("xfr_{}", ulid::Ulid::generate()))
    .bind(transfer.network.as_str())
    .bind(transfer.tx_hash.as_str())
    .bind(i64::from(transfer.event_index))
    .bind(i64::try_from(transfer.block_number).map_err(|_| ScanError::Database)?)
    .bind(transfer.block_timestamp)
    .bind(
        transfer
            .token_contract
            .as_ref()
            .map(ReceivingAddress::as_str),
    )
    .bind(transfer.from.as_str())
    .bind(transfer.to.as_str())
    .bind(transfer.amount.get().to_string())
    .bind(transfer.success)
    .bind(position_kind)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    let Some(transfer_id) = inserted else {
        return Ok(());
    };

    let row: Option<PaymentRow> = sql::query_as(
        "SELECT id, merchant_id, status, network, asset,
                amount_base_units::text AS amount_base_units,
                receiving_address::text AS receiving_address, checkout_token, expires_at
         FROM payments
         WHERE network = $1 AND receiving_address = $2 AND asset = $4
           AND date_trunc(
               CASE WHEN network = 'base' THEN 'second' ELSE 'milliseconds' END, created_at
           ) <= $3
         FOR UPDATE",
    )
    .sqlite("SELECT id, merchant_id, status, network, asset,
                amount_base_units AS amount_base_units,
                receiving_address AS receiving_address, checkout_token, expires_at
         FROM payments
         WHERE network = $1 AND receiving_address = $2 AND asset = $4
           AND (CASE WHEN network = 'base' THEN substr(created_at, 1, 19) || '.000000+00:00' ELSE substr(created_at, 1, 23) || '000+00:00' END) <= $3")
    .bind(transfer.network.as_str())
    .bind(transfer.to.as_str())
    .bind(transfer.block_timestamp)
    .bind(asset.symbol())
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_err)?;
    let Some(row) = row else {
        return Ok(());
    };
    let status = PaymentStatus::parse(&row.status).ok_or(ScanError::Database)?;
    let expected = row
        .amount_base_units
        .parse::<u128>()
        .ok()
        .and_then(|units| BaseUnits::new(units).ok())
        .ok_or(ScanError::Database)?;
    let address = ReceivingAddress::parse(transfer.network, &row.receiving_address)
        .map_err(|_| ScanError::Database)?;
    let observation = observe(&address, expected, row.expires_at, contract, transfer);

    if transfer.network.is_tron() && position_kind == "log" {
        let legacy: Option<String> = sql::query_scalar(
            "SELECT id FROM chain_transfers
             WHERE payment_id = $1 AND position_kind = 'indexed' AND tx_hash = $2
               AND token_contract = $3 AND amount_base_units = $4::numeric
               AND to_address = $5 AND from_address = $6",
        )
        .sqlite(
            "SELECT id FROM chain_transfers
             WHERE payment_id = $1 AND position_kind = 'indexed' AND tx_hash = $2
               AND token_contract = $3 AND amount_base_units = $4
               AND to_address = $5 AND from_address = $6",
        )
        .bind(&row.id)
        .bind(transfer.tx_hash.as_str())
        .bind(contract.map(ReceivingAddress::as_str))
        .bind(transfer.amount.get().to_string())
        .bind(transfer.to.as_str())
        .bind(transfer.from.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        if status == PaymentStatus::Confirming {
            if observation == Observation::Exact
                && let Some(legacy_id) = legacy
            {
                sql::query("UPDATE chain_transfers SET payment_id = NULL WHERE id = $1")
                    .bind(legacy_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_err)?;
                attribute(tx, &row.id, &transfer_id).await?;
                let next = step(status, PaymentEvent::FinalizedAndVerified)?;
                write_status(
                    tx,
                    &row,
                    next,
                    vec!["payment.succeeded"],
                    now,
                    public_base_url,
                )
                .await?;
            }
            return Ok(());
        }
        if legacy.is_some() {
            return Ok(());
        }
    }

    if matches!(status, PaymentStatus::Succeeded | PaymentStatus::Closed)
        || (status == PaymentStatus::ReviewRequired && observation != Observation::Irrelevant)
    {
        note_reconciliation(
            tx,
            &row,
            &transfer_id,
            "additional transfer after the payment was decided",
        )
        .await
        .map_err(db_err)?;
        return Ok(());
    }

    apply_observation(tx, row, &transfer_id, observation, now, public_base_url).await
}

async fn apply_observation(
    tx: &mut crate::db::Transaction<'_>,
    row: PaymentRow,
    transfer_id: &str,
    observation: Observation,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), ScanError> {
    let mut status = PaymentStatus::parse(&row.status).ok_or(ScanError::Database)?;
    let mut events = Vec::new();
    match (status, observation) {
        (PaymentStatus::Pending, Observation::Exact) => {
            status = step(status, PaymentEvent::CredibleTransferObserved)?;
            events.push("payment.confirming");
            status = step(status, PaymentEvent::FinalizedAndVerified)?;
            events.push("payment.succeeded");
        }
        (PaymentStatus::Pending, Observation::Mismatch) => {
            status = step(status, PaymentEvent::MismatchObserved)?;
            events.push("payment.review_required");
        }
        (PaymentStatus::Pending, Observation::Late) => {
            status = step(status, PaymentEvent::DeadlinePassed)?;
            events.push("payment.expired");
            status = step(status, PaymentEvent::LatePaymentDiscovered)?;
            events.push("payment.review_required");
        }
        (
            PaymentStatus::Expired,
            Observation::Exact | Observation::Mismatch | Observation::Late,
        ) => {
            status = step(status, PaymentEvent::LatePaymentDiscovered)?;
            events.push("payment.review_required");
        }
        (PaymentStatus::Confirming, Observation::Mismatch | Observation::Late) => {
            status = step(status, PaymentEvent::MismatchObserved)?;
            events.push("payment.review_required");
        }
        _ => return Ok(()),
    }
    if status == PaymentStatus::ReviewRequired {
        let reason = match observation {
            Observation::Late => "transfer arrived after the payment deadline",
            _ if row.status == PaymentStatus::Expired.as_str() => {
                "transfer discovered after expiry"
            }
            Observation::Mismatch => "transfer amount does not match the payment",
            _ => "transfer could not be verified",
        };
        note_reconciliation(tx, &row, transfer_id, reason)
            .await
            .map_err(db_err)?;
    }
    attribute(tx, &row.id, transfer_id).await?;
    write_status(tx, &row, status, events, now, public_base_url).await
}

async fn write_status(
    tx: &mut crate::db::Transaction<'_>,
    row: &PaymentRow,
    status: PaymentStatus,
    events: Vec<&str>,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), ScanError> {
    let updated = sql::query(
        "UPDATE payments SET status = $2, updated_at = $3 WHERE id = $1 AND status = $4",
    )
    .bind(&row.id)
    .bind(status.as_str())
    .bind(now)
    .bind(&row.status)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    if updated.rows_affected() != 1 {
        return Ok(());
    }
    if status == PaymentStatus::Succeeded {
        sql::query(
            "UPDATE payment_addresses SET state = 'used'
             WHERE state = 'reserved' AND (network, address) = (
                 SELECT network, receiving_address FROM payments WHERE id = $1
             )",
        )
        .bind(&row.id)
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    }
    let session_status = match status {
        PaymentStatus::Succeeded => Some("complete"),
        _ if events.contains(&"payment.expired") => Some("expired"),
        _ => None,
    };
    if let Some(session_status) = session_status {
        crate::db::checkout::transition_payment_session(
            tx,
            &row.id,
            session_status,
            now,
            public_base_url,
        )
        .await
        .map_err(db_err)?;
    }
    let mut snapshot = row.clone();
    for event in events {
        snapshot.status = match event {
            "payment.confirming" => PaymentStatus::Confirming,
            "payment.expired" => PaymentStatus::Expired,
            _ => status,
        }
        .as_str()
        .to_owned();
        enqueue(tx, &snapshot, event, now, public_base_url)
            .await
            .map_err(db_err)?;
    }
    Ok(())
}

fn step(status: PaymentStatus, event: PaymentEvent) -> Result<PaymentStatus, ScanError> {
    status.transition(event).map_err(|err| {
        tracing::error!(error = %err, "payment transition rejected");
        ScanError::Database
    })
}

async fn attribute(
    tx: &mut crate::db::Transaction<'_>,
    payment_id: &str,
    transfer_id: &str,
) -> Result<(), ScanError> {
    sql::query(
        "UPDATE chain_transfers SET payment_id = $1
         WHERE id = $2 AND payment_id IS NULL",
    )
    .bind(payment_id)
    .bind(transfer_id)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    Ok(())
}

async fn note_reconciliation(
    tx: &mut crate::db::Transaction<'_>,
    row: &PaymentRow,
    transfer_id: &str,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sql::query(
        "INSERT INTO payment_reviews (id, merchant_id, payment_id, chain_transfer_id, reason)
         SELECT $1, $2, $3, $4, $5
         WHERE NOT EXISTS (
            SELECT 1 FROM payment_reviews WHERE chain_transfer_id = $4
         )",
    )
    .bind(format!("rec_{}", ulid::Ulid::generate()))
    .bind(&row.merchant_id)
    .bind(&row.id)
    .bind(transfer_id)
    .bind(reason)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn enqueue(
    tx: &mut crate::db::Transaction<'_>,
    row: &PaymentRow,
    event_type: &str,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> Result<(), sqlx::Error> {
    let payload = serde_json::json!({
        "id": format!("evt_{}", ulid::Ulid::generate()),
        "type": event_type,
        "created_at": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "data": {
            "id": row.id,
            "status": row.status,
            "network": row.network,
            "asset": row.asset,
            "amount_base_units": row.amount_base_units,
            "address": row.receiving_address,
            "expires_at": row.expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "checkout_url": format!(
                "{}/checkout/{}",
                public_base_url.trim_end_matches('/'),
                row.checkout_token
            ),
        }
    });
    sql::query(
        "INSERT INTO outbox_events (
            id, merchant_id, aggregate_type, aggregate_id, event_type, payload, created_at
         )
         SELECT $1, $2, 'payment', $3, $4, $5::jsonb, $6
         WHERE NOT EXISTS (
            SELECT 1 FROM outbox_events WHERE aggregate_id = $3 AND event_type = $4
         )",
    )
    .sqlite(
        "INSERT INTO outbox_events (
            id, merchant_id, aggregate_type, aggregate_id, event_type, payload, created_at
         )
         SELECT $1, $2, 'payment', $3, $4, $5, $6
         WHERE NOT EXISTS (
            SELECT 1 FROM outbox_events WHERE aggregate_id = $3 AND event_type = $4
         )",
    )
    .bind(payload["id"].as_str().unwrap_or("evt_unknown"))
    .bind(&row.merchant_id)
    .bind(&row.id)
    .bind(event_type)
    .bind(payload.to_string())
    .bind(now)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

#[derive(Clone, sqlx::FromRow)]
struct PaymentRow {
    id: String,
    merchant_id: String,
    status: String,
    network: String,
    asset: String,
    amount_base_units: String,
    receiving_address: String,
    checkout_token: String,
    expires_at: DateTime<Utc>,
}

fn db_err(err: sqlx::Error) -> ScanError {
    tracing::warn!(error = %err, "payment scan query failed");
    ScanError::Database
}
