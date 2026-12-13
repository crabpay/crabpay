//! Persistence for the worker's view of configured RPC nodes.

use chrono::Utc;

use crate::payment::Network;

use super::{Pool, query::query};

/// Replaces the health rows for the worker's current node configuration.
///
/// # Errors
/// Returns a database error if the configuration cannot be persisted.
pub async fn reset(pool: &Pool, networks: &[(Network, usize)]) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    query("DELETE FROM rpc_health").execute(&mut tx).await?;
    for (network, providers) in networks {
        for priority in 0..*providers as i32 {
            query("INSERT INTO rpc_health (network, priority, status) VALUES ($1, $2, 'standby')")
                .bind(network.as_str())
                .bind(priority)
                .execute(&mut tx)
                .await?;
        }
    }
    tx.commit().await
}

/// Records the current availability of a configured node.
///
/// # Errors
/// Returns a database error if the status cannot be persisted.
pub async fn record(
    pool: &Pool,
    network: Network,
    priority: usize,
    ready: bool,
) -> Result<(), sqlx::Error> {
    let now = Utc::now();
    query(
        "UPDATE rpc_health SET status = $3, checked_at = $4 WHERE network = $1 AND priority = $2
         AND (status <> $3 OR checked_at IS NULL OR checked_at <= $5)",
    )
    .bind(network.as_str())
    .bind(priority as i32)
    .bind(if ready { "ready" } else { "unavailable" })
    .bind(now)
    .bind(now - chrono::TimeDelta::seconds(60))
    .execute(pool)
    .await?;
    Ok(())
}
