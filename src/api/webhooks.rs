use crate::db::query as sql;
use axum::Json;
use axum::extract::{
    Path, Query, State,
    rejection::{JsonRejection, QueryRejection},
};
use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::webhook::target_allowed;

use super::auth::Merchant;
use super::dto::{CreateWebhookEndpointRequest, WebhookDeliveryResponse, WebhookEndpointResponse};
use super::error::ApiError;
use super::sessions::{auth_error, idempotency};
use super::state::ApiState;
use super::v1error::V1Error;

const EVENT_TYPES: &[&str] = &[
    "payment.confirming",
    "payment.expired",
    "payment.review_required",
    "payment.succeeded",
    "payment.closed",
    "checkout.session.completed",
    "checkout.session.expired",
];

/// Registers a webhook URL and returns the signing secret once.
pub async fn create_webhook_endpoint(
    State(state): State<ApiState>,
    merchant: Merchant,
    Json(body): Json<CreateWebhookEndpointRequest>,
) -> Result<(StatusCode, Json<WebhookEndpointResponse>), ApiError> {
    merchant.require("webhooks:write")?;
    let description = body.description.unwrap_or_default();
    let mut events = body.enabled_events.unwrap_or_default();
    validate_endpoint(
        &state,
        Some(&body.url),
        Some(&description),
        Some(&mut events),
    )?;
    let id = format!("whk_{}", ulid::Ulid::generate());
    let signing_secret = format!(
        "whsec_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    sql::query(
        "INSERT INTO webhook_endpoints (id, merchant_id, url, signing_secret, description, enabled_events)
         VALUES ($1, $2, $3, $4, $5, $6)",
    ).bind(&id).bind(merchant.id.as_str()).bind(&body.url).bind(&signing_secret)
        .bind(description).bind(events).execute(&state.pool).await.map_err(db_error)?;
    Ok((
        StatusCode::CREATED,
        Json(WebhookEndpointResponse {
            id,
            url: body.url,
            signing_secret,
        }),
    ))
}

#[derive(Deserialize)]
pub(super) struct EndpointQuery {
    limit: Option<u16>,
    starting_after: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateEndpoint {
    url: Option<String>,
    description: Option<String>,
    enabled_events: Option<Vec<String>>,
    enabled: Option<bool>,
}

#[derive(serde::Serialize, sqlx::FromRow)]
pub(super) struct Endpoint {
    id: String,
    url: String,
    description: String,
    enabled_events: crate::db::query::TextList,
    enabled: bool,
    created_at: i64,
}

pub(super) async fn list_endpoints(
    State(state): State<ApiState>,
    merchant: Result<Merchant, ApiError>,
    query: Result<Query<EndpointQuery>, QueryRejection>,
) -> Result<Json<Value>, V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("webhooks:read").map_err(auth_error)?;
    let Query(query) = query?;
    let limit = usize::from(query.limit.unwrap_or(20).clamp(1, 100));
    let cursor: Option<(DateTime<Utc>, String)> =
        if let Some(after) = query.starting_after {
            Some(sql::query_as(
            "SELECT created_at, id FROM webhook_endpoints WHERE merchant_id = $1 AND id = $2",
        ).bind(merchant.id.as_str()).bind(after)
            .fetch_optional(&state.pool).await.map_err(v1_db_error)?
            .ok_or_else(|| V1Error::invalid("invalid_cursor", "starting_after was not found"))?)
        } else {
            None
        };
    let (at, id) = cursor.unzip();
    let rows: Vec<Endpoint> = sql::query_as(
        "SELECT id, url, description, enabled_events, enabled,
                floor(extract(epoch FROM created_at))::bigint AS created_at
         FROM webhook_endpoints WHERE merchant_id = $1
           AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3))
         ORDER BY webhook_endpoints.created_at DESC, id DESC LIMIT $4",
    )
    .sqlite(
        "SELECT id, url, description, enabled_events, enabled,
                CAST(strftime('%s', created_at) AS INTEGER) AS created_at
         FROM webhook_endpoints WHERE merchant_id = $1
           AND ($2 IS NULL OR (created_at, id) < ($2, $3))
         ORDER BY webhook_endpoints.created_at DESC, id DESC LIMIT $4",
    )
    .bind(merchant.id.as_str())
    .bind(at)
    .bind(id)
    .bind(i64::try_from(limit + 1).unwrap_or(101))
    .fetch_all(&state.pool)
    .await
    .map_err(v1_db_error)?;
    let has_more = rows.len() > limit;
    let data: Vec<_> = rows.into_iter().take(limit).collect();
    Ok(Json(
        json!({"object": "list", "data": data, "has_more": has_more}),
    ))
}

pub(super) async fn get_endpoint(
    State(state): State<ApiState>,
    merchant: Result<Merchant, ApiError>,
    Path(id): Path<String>,
) -> Result<Json<Endpoint>, V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("webhooks:read").map_err(auth_error)?;
    sql::query_as(
        "SELECT id, url, description, enabled_events, enabled,
                floor(extract(epoch FROM created_at))::bigint AS created_at
         FROM webhook_endpoints WHERE merchant_id = $1 AND id = $2",
    )
    .sqlite(
        "SELECT id, url, description, enabled_events, enabled,
                CAST(strftime('%s', created_at) AS INTEGER) AS created_at
         FROM webhook_endpoints WHERE merchant_id = $1 AND id = $2",
    )
    .bind(merchant.id.as_str())
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(v1_db_error)?
    .map(Json)
    .ok_or_else(|| V1Error::not_found("webhook endpoint was not found"))
}

pub(super) async fn update_endpoint(
    State(state): State<ApiState>,
    merchant: Result<Merchant, ApiError>,
    Path(id): Path<String>,
    body: Result<Json<UpdateEndpoint>, JsonRejection>,
) -> Result<Json<Endpoint>, V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("webhooks:write").map_err(auth_error)?;
    let Json(mut body) = body?;
    if body.url.is_none()
        && body.description.is_none()
        && body.enabled_events.is_none()
        && body.enabled.is_none()
    {
        return Err(V1Error::invalid(
            "empty_update",
            "supply at least one endpoint field",
        ));
    }
    validate_endpoint(
        &state,
        body.url.as_deref(),
        body.description.as_deref(),
        body.enabled_events.as_mut(),
    )
    .map_err(auth_error)?;
    sql::query_as(
        "UPDATE webhook_endpoints SET url = coalesce($3, url), description = coalesce($4, description),
                enabled_events = coalesce($5, enabled_events), enabled = coalesce($6, enabled)
         WHERE merchant_id = $1 AND id = $2
         RETURNING id, url, description, enabled_events, enabled,
                   floor(extract(epoch FROM created_at))::bigint AS created_at",
    )
    .sqlite("UPDATE webhook_endpoints SET url = coalesce($3, url), description = coalesce($4, description),
                enabled_events = coalesce($5, enabled_events), enabled = coalesce($6, enabled)
         WHERE merchant_id = $1 AND id = $2
         RETURNING id, url, description, enabled_events, enabled,
                   CAST(strftime('%s', created_at) AS INTEGER) AS created_at").bind(merchant.id.as_str()).bind(id).bind(body.url).bind(body.description)
        .bind(body.enabled_events).bind(body.enabled)
        .fetch_optional(&state.pool).await.map_err(v1_db_error)?
        .map(Json).ok_or_else(|| V1Error::not_found("webhook endpoint was not found"))
}

fn validate_endpoint(
    state: &ApiState,
    url: Option<&str>,
    description: Option<&str>,
    events: Option<&mut Vec<String>>,
) -> Result<(), ApiError> {
    if url.is_some_and(|url| url.len() > 2048 || !target_allowed(url, state.app_env)) {
        return Err(ApiError::bad(
            "invalid_webhook_url",
            "webhook URL is not allowed",
        ));
    }
    if description.is_some_and(|value| value.chars().count() > 500 || value.contains('\0')) {
        return Err(ApiError::bad(
            "invalid_description",
            "description must be at most 500 characters",
        ));
    }
    if let Some(events) = events {
        if events.len() > EVENT_TYPES.len()
            || events
                .iter()
                .any(|event| !EVENT_TYPES.contains(&event.as_str()))
        {
            return Err(ApiError::bad(
                "invalid_enabled_events",
                "choose supported webhook event types",
            ));
        }
        events.sort_unstable();
        events.dedup();
    }
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct DeliveryQuery {
    page: Option<u32>,
    from: Option<String>,
    to: Option<String>,
    endpoint_id: Option<String>,
    event_id: Option<String>,
    status: Option<String>,
}

/// Recent delivery attempts for this merchant. Secrets are not included.
pub(super) async fn list_webhook_deliveries(
    State(state): State<ApiState>,
    merchant: Merchant,
    Query(query): Query<DeliveryQuery>,
) -> Result<Json<Vec<WebhookDeliveryResponse>>, ApiError> {
    let mut rows = delivery_rows(&state, merchant, query).await?;
    rows.truncate(50);
    Ok(Json(rows))
}

pub(super) async fn delivery_page(
    State(state): State<ApiState>,
    merchant: Merchant,
    Query(query): Query<DeliveryQuery>,
) -> Result<Json<Value>, ApiError> {
    let mut rows = delivery_rows(&state, merchant, query).await?;
    let has_more = rows.len() > 50;
    rows.truncate(50);
    Ok(Json(json!({"data":rows,"has_more":has_more})))
}

async fn delivery_rows(
    state: &ApiState,
    merchant: Merchant,
    query: DeliveryQuery,
) -> Result<Vec<WebhookDeliveryResponse>, ApiError> {
    merchant.require("webhooks:read")?;
    if query
        .status
        .as_deref()
        .is_some_and(|value| !matches!(value, "pending" | "failed" | "delivered"))
    {
        return Err(ApiError::bad(
            "invalid_status",
            "status must be pending, failed, or delivered",
        ));
    }
    let parse = |v: Option<String>| {
        v.map(|v| {
            chrono::NaiveDate::parse_from_str(&v, "%Y-%m-%d")
                .map_err(|_| ApiError::bad("invalid_date", "Invalid delivery dates"))
        })
        .transpose()
    };
    let start = parse(query.from)?.map(|day| day.and_time(chrono::NaiveTime::MIN).and_utc());
    let end = parse(query.to)?
        .map(|day| {
            day.succ_opt()
                .map(|next| next.and_time(chrono::NaiveTime::MIN).and_utc())
                .ok_or_else(|| ApiError::bad("invalid_date", "Invalid delivery dates"))
        })
        .transpose()?;
    if start.zip(end).is_some_and(|(a, b)| a >= b) {
        return Err(ApiError::bad("invalid_date", "Invalid delivery dates"));
    }
    let offset = i64::from(query.page.unwrap_or(1).max(1) - 1) * 50;
    let rows: Vec<DeliveryRow> = sql::query_as(
        "SELECT d.id, d.endpoint_id, e.id AS event_id, e.event_type, d.attempt_count,
                d.delivered_at, d.next_attempt_at, d.last_status_code, d.last_error
         FROM webhook_deliveries d
         JOIN outbox_events e ON e.id = d.outbox_event_id
         JOIN webhook_endpoints w ON w.id = d.endpoint_id
         WHERE w.merchant_id = $1
           AND ($2::text IS NULL OR d.endpoint_id = $2)
           AND ($3::text IS NULL OR e.id = $3)
           AND ($4::text IS NULL OR CASE WHEN d.delivered_at IS NOT NULL THEN 'delivered'
                  WHEN d.last_error IS NOT NULL THEN 'failed' ELSE 'pending' END = $4)
           AND ($5::timestamptz IS NULL OR d.created_at >= $5)
           AND ($6::timestamptz IS NULL OR d.created_at < $6)
         ORDER BY d.created_at DESC, d.id DESC LIMIT 51 OFFSET $7",
    )
    .sqlite(
        "SELECT d.id, d.endpoint_id, e.id AS event_id, e.event_type, d.attempt_count,
                d.delivered_at, d.next_attempt_at, d.last_status_code, d.last_error
         FROM webhook_deliveries d
         JOIN outbox_events e ON e.id = d.outbox_event_id
         JOIN webhook_endpoints w ON w.id = d.endpoint_id
         WHERE w.merchant_id = $1
           AND ($2 IS NULL OR d.endpoint_id = $2)
           AND ($3 IS NULL OR e.id = $3)
           AND ($4 IS NULL OR CASE WHEN d.delivered_at IS NOT NULL THEN 'delivered'
                  WHEN d.last_error IS NOT NULL THEN 'failed' ELSE 'pending' END = $4)
           AND (CAST($5 AS TEXT) IS NULL OR d.created_at >= $5)
           AND (CAST($6 AS TEXT) IS NULL OR d.created_at < $6)
         ORDER BY d.created_at DESC, d.id DESC LIMIT 51 OFFSET $7",
    )
    .bind(merchant.id.as_str())
    .bind(query.endpoint_id)
    .bind(query.event_id)
    .bind(query.status)
    .bind(start)
    .bind(end)
    .bind(offset)
    .fetch_all(&state.pool)
    .await
    .map_err(db_error)?;
    Ok(rows.into_iter().map(DeliveryRow::response).collect())
}

pub(super) async fn get_delivery(
    State(state): State<ApiState>,
    merchant: Result<Merchant, ApiError>,
    Path(id): Path<String>,
) -> Result<Json<WebhookDeliveryResponse>, V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("webhooks:read").map_err(auth_error)?;
    let row: DeliveryRow = sql::query_as(
        "SELECT d.id, d.endpoint_id, e.id AS event_id, e.event_type, d.attempt_count,
                d.delivered_at, d.next_attempt_at, d.last_status_code, d.last_error
         FROM webhook_deliveries d JOIN outbox_events e ON e.id = d.outbox_event_id
         JOIN webhook_endpoints w ON w.id = d.endpoint_id WHERE w.merchant_id = $1 AND d.id = $2",
    )
    .bind(merchant.id.as_str())
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(v1_db_error)?
    .ok_or_else(|| V1Error::not_found("webhook delivery was not found"))?;
    Ok(Json(row.response()))
}

pub(super) async fn replay_delivery(
    State(state): State<ApiState>,
    merchant: Result<Merchant, ApiError>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<Value>), V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("webhooks:write").map_err(auth_error)?;
    let key = idempotency(&headers)?;
    let mut tx = state.pool.begin().await.map_err(v1_db_error)?;
    let existing: Option<String> = sql::query_scalar(
        "SELECT d.outbox_event_id FROM webhook_deliveries d JOIN webhook_endpoints w ON w.id = d.endpoint_id
         WHERE w.merchant_id = $1 AND d.id = $2",
    ).bind(merchant.id.as_str()).bind(&id).fetch_optional(&mut tx).await.map_err(v1_db_error)?;
    let event_id = existing.ok_or_else(|| V1Error::not_found("webhook delivery was not found"))?;
    let queued = json!({"id": id, "event_id": event_id, "status": "pending"});
    let claimed = sql::query(
        "INSERT INTO idempotency_records
             (merchant_id, scope, idempotency_key, request_hash, status_code, response)
         VALUES ($1, 'webhook.delivery.replay', $2, $3, 202, $4)
         ON CONFLICT (merchant_id, scope, idempotency_key) DO NOTHING",
    )
    .bind(merchant.id.as_str())
    .bind(key.as_str())
    .bind(&id)
    .bind(&queued)
    .execute(&mut tx)
    .await
    .map_err(v1_db_error)?;
    if claimed.rows_affected() == 0 {
        let (previous, response): (String, Value) = sql::query_as(
            "SELECT request_hash, response FROM idempotency_records
             WHERE merchant_id = $1 AND scope = 'webhook.delivery.replay' AND idempotency_key = $2",
        )
        .bind(merchant.id.as_str())
        .bind(key.as_str())
        .fetch_one(&mut tx)
        .await
        .map_err(v1_db_error)?;
        if previous != id {
            return Err(V1Error::conflict(
                "idempotency_conflict",
                "idempotency key is already used for another delivery",
            ));
        }
        return Ok((StatusCode::ACCEPTED, Json(response)));
    }
    let updated = sql::query(
        "UPDATE webhook_deliveries d SET delivered_at = NULL, next_attempt_at = now(),
             attempts_in_cycle = 0, last_status_code = NULL, last_error = NULL,
             attempt_token = NULL, attempt_until = NULL
         FROM webhook_endpoints w
         WHERE w.id = d.endpoint_id AND w.merchant_id = $1 AND d.id = $2
           AND w.enabled AND (d.attempt_until IS NULL OR d.attempt_until <= now())",
    )
                  .sqlite("UPDATE webhook_deliveries AS d SET delivered_at = NULL, next_attempt_at = (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'),
             attempts_in_cycle = 0, last_status_code = NULL, last_error = NULL,
             attempt_token = NULL, attempt_until = NULL
         FROM webhook_endpoints w
         WHERE w.id = d.endpoint_id AND w.merchant_id = $1 AND d.id = $2
           AND w.enabled AND (d.attempt_until IS NULL OR d.attempt_until <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'))")
    .bind(merchant.id.as_str())
    .bind(&id)
    .execute(&mut tx)
    .await
    .map_err(v1_db_error)?;
    if updated.rows_affected() == 0 {
        return Err(V1Error::conflict(
            "delivery_unavailable",
            "enable the endpoint and wait for active attempts to finish",
        ));
    }
    tx.commit().await.map_err(v1_db_error)?;
    Ok((StatusCode::ACCEPTED, Json(queued)))
}

#[derive(sqlx::FromRow)]
struct DeliveryRow {
    id: String,
    endpoint_id: String,
    event_id: String,
    event_type: String,
    attempt_count: i32,
    delivered_at: Option<DateTime<Utc>>,
    next_attempt_at: Option<DateTime<Utc>>,
    last_status_code: Option<i32>,
    last_error: Option<String>,
}

impl DeliveryRow {
    fn response(self) -> WebhookDeliveryResponse {
        let status = if self.delivered_at.is_some() {
            "delivered"
        } else if self.last_error.is_some() {
            "failed"
        } else {
            "pending"
        };
        WebhookDeliveryResponse {
            id: self.id,
            event_id: self.event_id,
            endpoint_id: self.endpoint_id,
            event_type: self.event_type,
            status: status.to_owned(),
            attempt_count: self.attempt_count,
            delivered_at: self
                .delivered_at
                .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true)),
            next_attempt_at: self
                .next_attempt_at
                .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true)),
            last_status_code: self.last_status_code,
            last_error: self.last_error,
        }
    }
}

fn db_error(err: sqlx::Error) -> ApiError {
    tracing::warn!(error = %err, "webhook query failed");
    ApiError::Unavailable
}

fn v1_db_error(err: sqlx::Error) -> V1Error {
    tracing::warn!(error = %err, "webhook query failed");
    V1Error::unavailable("unavailable", "webhook store is unavailable")
}
