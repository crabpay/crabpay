//! Buyer-submitted hashes locate a block. Only the finalized scanner supplies settlement evidence.

use crate::db::query as sql;
use std::collections::HashSet;

use crate::db::Pool;
use chrono::{DateTime, Utc};

use crate::chain::{ChainError, FinalizedScanner, FinalizedTransfer, TxHash};

use super::scan::ingest_finalized_transfer;

#[derive(sqlx::FromRow)]
struct Check {
    session_id: String,
    tx_hash: String,
    attempts: i32,
    address: String,
    asset: String,
    amount: String,
    created_at: DateTime<Utc>,
}

enum Evidence {
    Pending,
    Unverified,
    Verified(Box<FinalizedTransfer>),
}

/// Verifies one queued hash per network tick, independently of the normal scan cursor.
pub async fn check_next(
    pool: &Pool,
    scanner: &dyn FinalizedScanner,
    now: DateTime<Utc>,
    public_base_url: &str,
) -> anyhow::Result<()> {
    let check: Option<Check> = sql::query_as(
        "SELECT c.session_id, c.tx_hash, c.attempts, p.receiving_address::text AS address,
                p.asset, p.amount_base_units::text AS amount,
                date_trunc(CASE WHEN p.network = 'base' THEN 'second' ELSE 'milliseconds' END,
                    p.created_at) AS created_at
         FROM checkout_tx_checks c
         JOIN checkout_sessions s ON s.id = c.session_id
         JOIN payments p ON p.id = s.payment_id
         WHERE c.network = $1 AND c.state = 'pending' AND c.next_attempt <= now()
         ORDER BY c.next_attempt LIMIT 1",
    )
    .sqlite("SELECT c.session_id, c.tx_hash, c.attempts, p.receiving_address AS address,
                p.asset, p.amount_base_units AS amount,
                (CASE WHEN p.network = 'base' THEN substr(p.created_at, 1, 19) || '.000000+00:00' ELSE substr(p.created_at, 1, 23) || '000+00:00' END) AS created_at
         FROM checkout_tx_checks c
         JOIN checkout_sessions s ON s.id = c.session_id
         JOIN payments p ON p.id = s.payment_id
         WHERE c.network = $1 AND c.state = 'pending' AND c.next_attempt <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00')
         ORDER BY c.next_attempt LIMIT 1")
    .bind(scanner.network().as_str())
    .fetch_optional(pool)
    .await?;
    let Some(check) = check else {
        return Ok(());
    };
    let hash = TxHash::parse(&check.tx_hash)?;
    let result = verify(scanner, &check, &hash).await;
    let state = match &result {
        Ok(Evidence::Verified(_)) => "verified",
        Ok(Evidence::Unverified) => "unverified",
        _ if check.attempts >= 29 => "unverified",
        _ => "pending",
    };
    let mut tx = pool.begin().await?;
    let updated = sql::query(
        "UPDATE checkout_tx_checks
         SET state = $3, attempts = attempts + 1, next_attempt = now() + interval '30 seconds'
         WHERE session_id = $1 AND tx_hash = $2 AND state = 'pending' AND attempts = $4",
    )
                  .sqlite("UPDATE checkout_tx_checks
         SET state = $3, attempts = attempts + 1, next_attempt = (strftime('%Y-%m-%dT%H:%M:%f', 'now', '+30 seconds') || '000+00:00')
         WHERE session_id = $1 AND tx_hash = $2 AND state = 'pending' AND attempts = $4")
    .bind(&check.session_id)
    .bind(&check.tx_hash)
    .bind(state)
    .bind(check.attempts)
    .execute(&mut tx)
    .await?;
    if updated.rows_affected() == 1
        && let Ok(Evidence::Verified(transfer)) = &result
    {
        ingest_finalized_transfer(&mut tx, transfer, now, public_base_url).await?;
    }
    tx.commit().await?;
    result?;
    Ok(())
}

async fn verify(
    scanner: &dyn FinalizedScanner,
    check: &Check,
    hash: &TxHash,
) -> Result<Evidence, ChainError> {
    let Some(height) = scanner
        .transaction_height(hash)
        .await?
        .filter(|height| *height > 0)
    else {
        return Ok(Evidence::Pending);
    };
    if scanner.finalized_head().await?.height < height {
        return Ok(Evidence::Pending);
    }
    let previous = scanner.checkpoint(height - 1).await?;
    let end = scanner.checkpoint(height).await?;
    if end.timestamp < check.created_at {
        return Ok(Evidence::Unverified);
    }
    let watched = HashSet::from([check.address.clone()]);
    let evidence = scanner
        .scan_finalized_range(&previous, &end, &watched)
        .await?;
    if scanner.checkpoint(height).await?.hash != end.hash {
        return Err(ChainError::InvalidData(
            "finalized block changed during verification".into(),
        ));
    }
    Ok(evidence
        .into_iter()
        .find(|entry| {
            let transfer = &entry.transfer;
            transfer.success
                && transfer.network == scanner.network()
                && transfer.block_number == height
                && &transfer.tx_hash == hash
                && entry.asset.symbol() == check.asset
                && transfer.to.as_str() == check.address
                && check.amount.parse() == Ok(transfer.amount.get())
                && transfer.block_timestamp >= check.created_at
        })
        .map_or(Evidence::Unverified, |transfer| {
            Evidence::Verified(Box::new(transfer))
        }))
}
