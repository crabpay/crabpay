//! Merchant event list backed by the outbox.

use crate::db::query as sql;
use axum::Json;
use axum::extract::{Path, Query, State, rejection::QueryRejection};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use super::auth::Merchant;
use super::error::ApiError;
use super::state::ApiState;
use super::v1error::V1Error;

#[derive(Deserialize)]
pub struct EventQuery {
    limit: Option<u16>,
    starting_after: Option<String>,
    #[serde(rename = "type")]
    event_type: Option<String>,
    created_gte: Option<i64>,
    created_lte: Option<i64>,
}

/// Lists events for the authenticated merchant, newest first.
pub async fn list_events(
    State(state): State<ApiState>,
    merchant: Result<Merchant, ApiError>,
    query: Result<Query<EventQuery>, QueryRejection>,
) -> Result<Json<Value>, V1Error> {
    let merchant = merchant.map_err(super::sessions::auth_error)?;
    merchant
        .require("webhooks:read")
        .map_err(super::sessions::auth_error)?;
    let Query(query) = query?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let created_gte = unix(query.created_gte, "created_gte")?;
    let created_lte = unix(query.created_lte, "created_lte")?;
    let cursor = match query.starting_after.as_deref() {
        None => None,
        Some(id) => {
            let found: Option<(DateTime<Utc>, String)> = sql::query_as(
                "SELECT created_at, id FROM outbox_events WHERE merchant_id = $1 AND id = $2
                   AND ($3::text IS NULL OR event_type = $3)
                   AND ($4::timestamptz IS NULL OR created_at >= $4)
                   AND ($5::timestamptz IS NULL OR created_at < $5 + interval '1 second')",
            )
    .sqlite("SELECT created_at, id FROM outbox_events WHERE merchant_id = $1 AND id = $2
                   AND ($3 IS NULL OR event_type = $3)
                   AND ($4 IS NULL OR created_at >= $4)
                   AND ($5 IS NULL OR created_at < (strftime('%Y-%m-%dT%H:%M:%f', $5, '+1 second') || '000+00:00'))")
            .bind(merchant.id.as_str())
            .bind(id)
            .bind(query.event_type.as_deref())
            .bind(created_gte)
            .bind(created_lte)
            .fetch_optional(&state.pool)
            .await
            .map_err(db)?;
            let Some(found) = found else {
                return Err(V1Error::invalid(
                    "invalid_cursor",
                    "starting_after was not found",
                ));
            };
            Some(found)
        }
    };
    let (cursor_at, cursor_id) = cursor.unzip();
    let rows: Vec<EventRow> = sql::query_as(
        "SELECT id, event_type, payload::text AS payload, created_at
         FROM outbox_events
         WHERE merchant_id = $1
           AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3))
           AND ($4::text IS NULL OR event_type = $4)
           AND ($5::timestamptz IS NULL OR created_at >= $5)
           AND ($6::timestamptz IS NULL OR created_at < $6 + interval '1 second')
         ORDER BY created_at DESC, id DESC
         LIMIT $7",
    )
                              .sqlite("SELECT id, event_type, payload AS payload, created_at
         FROM outbox_events
         WHERE merchant_id = $1
           AND ($2 IS NULL OR (created_at, id) < ($2, $3))
           AND ($4 IS NULL OR event_type = $4)
           AND ($5 IS NULL OR created_at >= $5)
           AND ($6 IS NULL OR created_at < (strftime('%Y-%m-%dT%H:%M:%f', $6, '+1 second') || '000+00:00'))
         ORDER BY created_at DESC, id DESC
         LIMIT $7")
    .bind(merchant.id.as_str())
    .bind(cursor_at)
    .bind(cursor_id.unwrap_or_default())
    .bind(query.event_type)
    .bind(created_gte)
    .bind(created_lte)
    .bind(i64::from(limit) + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(db)?;
    let has_more = rows.len() > usize::from(limit);
    let data: Vec<Value> = rows
        .into_iter()
        .take(usize::from(limit))
        .map(event_json)
        .collect();
    Ok(Json(
        json!({"object": "list", "data": data, "has_more": has_more}),
    ))
}

/// Returns one event owned by the authenticated merchant.
pub async fn get_event(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    merchant: Result<Merchant, ApiError>,
) -> Result<Json<Value>, V1Error> {
    let merchant = merchant.map_err(super::sessions::auth_error)?;
    merchant
        .require("webhooks:read")
        .map_err(super::sessions::auth_error)?;
    let row: Option<EventRow> = sql::query_as(
        "SELECT id, event_type, payload::text AS payload, created_at
         FROM outbox_events WHERE id = $1 AND merchant_id = $2",
    )
    .sqlite(
        "SELECT id, event_type, payload AS payload, created_at
         FROM outbox_events WHERE id = $1 AND merchant_id = $2",
    )
    .bind(&id)
    .bind(merchant.id.as_str())
    .fetch_optional(&state.pool)
    .await
    .map_err(db)?;
    row.map(event_json)
        .map(Json)
        .ok_or_else(|| V1Error::not_found("event was not found"))
}

fn event_json(row: EventRow) -> Value {
    let payload: Value = serde_json::from_str(&row.payload).unwrap_or(json!({}));
    if payload["object"] == "event" {
        return payload;
    }
    let object = payload.get("data").cloned().unwrap_or(payload);
    json!({
        "id": row.id,
        "object": "event",
        "type": row.event_type,
        "created": row.created_at.timestamp(),
        "livemode": false,
        "data": {"object": object},
    })
}

fn unix(value: Option<i64>, param: &'static str) -> Result<Option<DateTime<Utc>>, V1Error> {
    match value {
        None => Ok(None),
        Some(seconds) => DateTime::from_timestamp(seconds, 0)
            .map(Some)
            .ok_or_else(|| {
                V1Error::invalid_param("invalid_created", param, "timestamp is invalid")
            }),
    }
}

fn db(err: sqlx::Error) -> V1Error {
    tracing::warn!(error = %err, "event query failed");
    V1Error::unavailable("unavailable", "payment store is unavailable")
}

#[derive(sqlx::FromRow)]
struct EventRow {
    id: String,
    event_type: String,
    payload: String,
    created_at: DateTime<Utc>,
}
