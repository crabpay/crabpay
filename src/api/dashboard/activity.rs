use super::db_error;
use crate::api::{auth::Merchant, sessions::auth_error, state::ApiState, v1error::V1Error};
use crate::db::query as sql;
use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

#[derive(sqlx::FromRow)]
struct Activity {
    created_at: DateTime<Utc>,
    session_id: Option<String>,
    tx_hash: Option<String>,
    received: Option<String>,
    block_timestamp: Option<DateTime<Utc>>,
    reason: Option<String>,
    resolution: Option<String>,
    resolved_at: Option<DateTime<Utc>>,
    review_resolution_reason: Option<String>,
}

pub(super) async fn get(
    State(state): State<ApiState>,
    merchant: Merchant,
    Path(id): Path<String>,
) -> Result<Json<Value>, V1Error> {
    merchant.require("payments:read").map_err(auth_error)?;
    let row: Activity = sql::query_as(
        "SELECT p.created_at, s.id AS session_id, CAST(t.tx_hash AS TEXT) AS tx_hash,
                CAST(t.amount_base_units AS TEXT) AS received, t.block_timestamp,
                r.reason, r.resolution, r.resolved_at, p.review_resolution_reason
         FROM payments p
         LEFT JOIN checkout_sessions s ON s.payment_id = p.id AND s.merchant_id = p.merchant_id
         LEFT JOIN chain_transfers t ON t.payment_id = p.id
         LEFT JOIN payment_reviews r ON r.payment_id = p.id AND r.merchant_id = p.merchant_id
           AND r.chain_transfer_id = t.id
         WHERE p.id = $1 AND p.merchant_id = $2
         ORDER BY r.created_at DESC LIMIT 1",
    )
    .bind(&id)
    .bind(merchant.id.as_str())
    .fetch_optional(&state.pool)
    .await
    .map_err(db_error)?
    .ok_or_else(|| V1Error::not_found("payment was not found"))?;

    let events: Vec<(String, String, DateTime<Utc>)> = sql::query_as(
        "SELECT id, event_type, created_at FROM outbox_events
         WHERE merchant_id = $1 AND (aggregate_id = $2 OR aggregate_id = $3)
         ORDER BY created_at DESC, id DESC LIMIT 50",
    )
    .bind(merchant.id.as_str())
    .bind(&id)
    .bind(row.session_id.as_deref())
    .fetch_all(&state.pool)
    .await
    .map_err(db_error)?;
    Ok(Json(json!({
        "created": row.created_at.timestamp(),
        "session_id": row.session_id,
        "tx_hash": row.tx_hash,
        "received_base_units": row.received,
        "block_time": row.block_timestamp.map(|t| t.timestamp()),
        "reason": row.reason,
        "resolution": row.resolution,
        "resolved_at": row.resolved_at.map(|t| t.timestamp()),
        "note": row.review_resolution_reason,
        "events": events.into_iter().map(|(id, kind, time)| json!({
            "id": id, "type": kind, "created": time.timestamp()
        })).collect::<Vec<_>>()
    })))
}
