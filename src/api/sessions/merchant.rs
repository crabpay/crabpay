use super::*;

use crate::db::query as sql;
use axum::Json;
use axum::extract::{Path, Query, State, rejection::QueryRejection};
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::super::auth::Merchant;
use super::super::error::ApiError;
use super::super::state::ApiState;
use super::super::v1error::V1Error;
use crate::asset::launch_pairs;

#[derive(Deserialize)]
pub struct SessionQuery {
    limit: Option<u16>,
    starting_after: Option<String>,
    status: Option<String>,
    payment_status: Option<String>,
    client_reference_id: Option<String>,
    created_gte: Option<i64>,
    created_lte: Option<i64>,
}

#[derive(Deserialize)]
pub struct PageQuery {
    limit: Option<u16>,
    starting_after: Option<String>,
}

#[derive(Deserialize)]
pub struct OptionQuery {
    amount_minor: Option<i64>,
    currency: Option<String>,
    network: Option<String>,
    asset: Option<String>,
}

/// Lists Checkout Sessions for the authenticated merchant.
pub async fn list_sessions(
    State(state): State<ApiState>,
    merchant: Result<Merchant, ApiError>,
    query: Result<Query<SessionQuery>, QueryRejection>,
) -> Result<Json<Value>, V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("payments:read").map_err(auth_error)?;
    let Query(query) = query?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let status = match query.status.as_deref() {
        None => None,
        Some("open" | "complete" | "expired") => query.status.clone(),
        Some(_) => {
            return Err(V1Error::invalid_param(
                "invalid_status",
                "status",
                "status must be open, complete, or expired",
            ));
        }
    };
    let payment_status = match query.payment_status.as_deref() {
        None => None,
        Some("paid" | "unpaid") => query.payment_status.clone(),
        Some(_) => {
            return Err(V1Error::invalid_param(
                "invalid_payment_status",
                "payment_status",
                "payment_status must be paid or unpaid",
            ));
        }
    };
    let created_gte = query
        .created_gte
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0));
    let created_lte = query
        .created_lte
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0));
    if query.created_gte.is_some() && created_gte.is_none()
        || query.created_lte.is_some() && created_lte.is_none()
    {
        return Err(V1Error::invalid(
            "invalid_created",
            "created filter is invalid",
        ));
    }
    let cursor = match query.starting_after.as_deref() {
        None => None,
        Some(id) => {
            let found: Option<(DateTime<Utc>, String)> = sql::query_as(
                "SELECT s.created_at, s.id FROM checkout_sessions s
                 LEFT JOIN payments p ON p.id = s.payment_id
                 WHERE s.merchant_id = $1 AND s.id = $2
                   AND ($3::text IS NULL OR CASE
                        WHEN p.status = 'SUCCEEDED' THEN 'complete'
                        WHEN s.status = 'expired' OR s.expires_at <= now() THEN 'expired'
                        ELSE 'open' END = $3)
                   AND ($4::text IS NULL OR
                        CASE WHEN p.status = 'SUCCEEDED' THEN 'paid' ELSE 'unpaid' END = $4)
                   AND ($5::text IS NULL OR s.client_reference_id = $5)
                   AND ($6::timestamptz IS NULL OR s.created_at >= $6)
                   AND ($7::timestamptz IS NULL OR s.created_at < $7 + interval '1 second')",
            )
    .sqlite("SELECT s.created_at, s.id FROM checkout_sessions s
                 LEFT JOIN payments p ON p.id = s.payment_id
                 WHERE s.merchant_id = $1 AND s.id = $2
                   AND ($3 IS NULL OR CASE
                        WHEN p.status = 'SUCCEEDED' THEN 'complete'
                        WHEN s.status = 'expired' OR s.expires_at <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00') THEN 'expired'
                        ELSE 'open' END = $3)
                   AND ($4 IS NULL OR
                        CASE WHEN p.status = 'SUCCEEDED' THEN 'paid' ELSE 'unpaid' END = $4)
                   AND ($5 IS NULL OR s.client_reference_id = $5)
                   AND ($6 IS NULL OR s.created_at >= $6)
                   AND ($7 IS NULL OR s.created_at < (strftime('%Y-%m-%dT%H:%M:%f', $7, '+1 second') || '000+00:00'))")
            .bind(merchant.id.as_str())
            .bind(id)
            .bind(status.as_deref())
            .bind(payment_status.as_deref())
            .bind(query.client_reference_id.as_deref())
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
    let fetch = i64::from(limit) + 1;
    let (cursor_at, cursor_id) = cursor.unzip();
    let ids: Vec<(String,)> = sql::query_as(
        "SELECT s.id
         FROM checkout_sessions s
         LEFT JOIN payments p ON p.id = s.payment_id
         WHERE s.merchant_id = $1
           AND ($2::timestamptz IS NULL OR (s.created_at, s.id) < ($2, $3))
           AND ($4::text IS NULL OR CASE
                WHEN p.status = 'SUCCEEDED' THEN 'complete'
                WHEN s.status = 'expired' OR s.expires_at <= now() THEN 'expired'
                ELSE 'open' END = $4)
           AND ($5::text IS NULL OR
                CASE WHEN p.status = 'SUCCEEDED' THEN 'paid' ELSE 'unpaid' END = $5)
           AND ($6::text IS NULL OR s.client_reference_id = $6)
           AND ($7::timestamptz IS NULL OR s.created_at >= $7)
           AND ($8::timestamptz IS NULL OR s.created_at < $8 + interval '1 second')
         ORDER BY s.created_at DESC, s.id DESC
         LIMIT $9",
    )
                              .sqlite("SELECT s.id
         FROM checkout_sessions s
         LEFT JOIN payments p ON p.id = s.payment_id
         WHERE s.merchant_id = $1
           AND ($2 IS NULL OR (s.created_at, s.id) < ($2, $3))
           AND ($4 IS NULL OR CASE
                WHEN p.status = 'SUCCEEDED' THEN 'complete'
                WHEN s.status = 'expired' OR s.expires_at <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00') THEN 'expired'
                ELSE 'open' END = $4)
           AND ($5 IS NULL OR
                CASE WHEN p.status = 'SUCCEEDED' THEN 'paid' ELSE 'unpaid' END = $5)
           AND ($6 IS NULL OR s.client_reference_id = $6)
           AND ($7 IS NULL OR s.created_at >= $7)
           AND ($8 IS NULL OR s.created_at < (strftime('%Y-%m-%dT%H:%M:%f', $8, '+1 second') || '000+00:00'))
         ORDER BY s.created_at DESC, s.id DESC
         LIMIT $9")
    .bind(merchant.id.as_str())
    .bind(cursor_at)
    .bind(cursor_id.unwrap_or_default())
    .bind(status)
    .bind(payment_status)
    .bind(query.client_reference_id)
    .bind(created_gte)
    .bind(created_lte)
    .bind(fetch)
    .fetch_all(&state.pool)
    .await
    .map_err(db)?;
    let has_more = ids.len() > usize::from(limit);
    let mut data = Vec::new();
    for (id,) in ids.into_iter().take(usize::from(limit)) {
        data.push(load_session(&state, merchant.id.as_str(), &id).await?);
    }
    Ok(Json(json!({
        "object": "list",
        "data": data,
        "has_more": has_more,
    })))
}

/// Merchant read of one Checkout Session. Legacy `cs_` tokens stay on the public route.
pub async fn get_merchant_session(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    merchant: Result<Merchant, ApiError>,
) -> Result<Json<Value>, V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("payments:read").map_err(auth_error)?;
    Ok(Json(load_session(&state, merchant.id.as_str(), &id).await?))
}

/// Line items for one Checkout Session.
pub async fn line_items(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    merchant: Result<Merchant, ApiError>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Json<Value>, V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("payments:read").map_err(auth_error)?;
    let Query(query) = query?;
    let minor_units: i16 = sql::query_scalar(
        "SELECT minor_units FROM checkout_sessions WHERE id = $1 AND merchant_id = $2",
    )
    .bind(&id)
    .bind(merchant.id.as_str())
    .fetch_optional(&state.pool)
    .await
    .map_err(db)?
    .ok_or_else(|| V1Error::not_found("checkout session was not found"))?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let position = if let Some(after) = &query.starting_after {
        let position: Option<i32> = sql::query_scalar(
            "SELECT position FROM checkout_items WHERE session_id = $1 AND id = $2",
        )
        .bind(&id)
        .bind(after)
        .fetch_optional(&state.pool)
        .await
        .map_err(db)?;
        position
            .ok_or_else(|| V1Error::invalid("invalid_cursor", "starting_after was not found"))?
    } else {
        -1
    };
    let rows: Vec<LineRow> = sql::query_as(
        "SELECT id, description, product_description, quantity, currency, unit_amount,
                amount_subtotal, amount_total
         FROM checkout_items
         WHERE session_id = $1 AND position > $2
         ORDER BY position
         LIMIT $3",
    )
    .bind(&id)
    .bind(position)
    .bind(i64::from(limit) + 1)
    .fetch_all(&state.pool)
    .await
    .map_err(db)?;
    let has_more = rows.len() > usize::from(limit);
    let data: Vec<Value> = rows
        .into_iter()
        .take(usize::from(limit))
        .map(|row| {
            json!({
                "id": row.id,
                "description": row.description,
                "product_description": row.product_description,
                "quantity": row.quantity,
                "currency": row.currency,
                "minor_units": minor_units,
                "unit_amount": row.unit_amount,
                "amount_subtotal": row.amount_subtotal,
                "amount_total": row.amount_total,
            })
        })
        .collect();
    Ok(Json(
        json!({"object": "list", "data": data, "has_more": has_more}),
    ))
}

/// Expires an open session. A reserved address stays reserved.
pub async fn expire_session(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    merchant: Result<Merchant, ApiError>,
    headers: HeaderMap,
) -> Result<Json<Value>, V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("payments:write").map_err(auth_error)?;
    let key = idempotency(&headers)?;
    let hash = sha256(&id);
    let mut tx = state.pool.begin().await.map_err(db)?;
    let inserted = sql::query(
        "INSERT INTO idempotency_records
             (merchant_id, scope, idempotency_key, request_hash, status_code, response)
         VALUES ($1, 'checkout.sessions.expire', $2, $3, 200, 'null'::jsonb)
         ON CONFLICT (merchant_id, scope, idempotency_key) DO NOTHING",
    )
    .sqlite(
        "INSERT INTO idempotency_records
             (merchant_id, scope, idempotency_key, request_hash, status_code, response)
         VALUES ($1, 'checkout.sessions.expire', $2, $3, 200, 'null')
         ON CONFLICT (merchant_id, scope, idempotency_key) DO NOTHING",
    )
    .bind(merchant.id.as_str())
    .bind(key.as_str())
    .bind(&hash)
    .execute(&mut tx)
    .await
    .map_err(db)?;
    if inserted.rows_affected() == 0 {
        let (previous, response): (String, Value) = sql::query_as(
            "SELECT request_hash, response FROM idempotency_records
             WHERE merchant_id = $1 AND scope = 'checkout.sessions.expire' AND idempotency_key = $2",
        )
        .bind(merchant.id.as_str())
        .bind(key.as_str())
        .fetch_one(&mut tx)
        .await
        .map_err(db)?;
        if previous != hash {
            return Err(V1Error::conflict(
                "idempotency_conflict",
                "idempotency key was already used with a different session",
            ));
        }
        return Ok(Json(response));
    }

    loop {
        let row = fetch_session(&mut tx, Some(merchant.id.as_str()), &id).await?;
        if row.status == "complete"
            || matches!(
                row.payment_status.as_deref(),
                Some("CONFIRMING" | "REVIEW_REQUIRED" | "SUCCEEDED" | "CLOSED")
            )
        {
            return Err(V1Error::conflict(
                "invalid_status",
                "this session cannot expire",
            ));
        }
        if row.status == "expired" && row.payment_id.is_none() {
            break;
        }
        let now = Utc::now();
        if let Some(payment_id) = row.payment_id {
            let expired = crate::payment::expire_checkout_payment(
                &mut tx,
                &payment_id,
                now,
                &state.public_base_url,
            )
            .await
            .map_err(|_| db_static())?;
            if !expired {
                return Err(V1Error::conflict(
                    "invalid_status",
                    "this session cannot expire",
                ));
            }
        } else {
            let updated = sql::query(
                "UPDATE checkout_sessions SET status = 'expired'
                 WHERE id = $1 AND status = 'open' AND payment_id IS NULL",
            )
            .bind(&id)
            .execute(&mut tx)
            .await
            .map_err(db)?;
            if updated.rows_affected() == 0 {
                // Selection or automatic expiry won the race. Read the new state.
                continue;
            }
            crate::db::checkout::enqueue_session_event(&mut tx, &id, now, &state.public_base_url)
                .await
                .map_err(db)?;
        }
        break;
    }
    let row = fetch_session(&mut tx, Some(merchant.id.as_str()), &id).await?;
    let response = session_json(&state, &row, &mut tx).await?;
    sql::query(
        "UPDATE idempotency_records SET response = $3
         WHERE merchant_id = $1 AND scope = 'checkout.sessions.expire' AND idempotency_key = $2",
    )
    .bind(merchant.id.as_str())
    .bind(key.as_str())
    .bind(&response)
    .execute(&mut tx)
    .await
    .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(Json(response))
}

/// Enabled receiving pairs and whether a quote can be issued now.
pub async fn receiving_options(
    State(state): State<ApiState>,
    merchant: Result<Merchant, ApiError>,
    query: Result<Query<OptionQuery>, QueryRejection>,
) -> Result<Json<Vec<Value>>, V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("payments:read").map_err(auth_error)?;
    let Query(query) = query?;
    let counts = address_counts(&state, merchant.id.as_str()).await?;
    let currency = query.currency.as_deref().unwrap_or("usdc");
    let Some(minor_units) = crate::asset::fiat::pricing_minor_units(currency) else {
        return Err(V1Error::invalid_param(
            "invalid_currency",
            "currency",
            "unsupported pricing currency",
        ));
    };
    if query.amount_minor.is_some_and(|amount| amount <= 0) {
        return Err(V1Error::invalid_param(
            "invalid_amount",
            "amount_minor",
            "expected a positive amount",
        ));
    }
    let mut options = Vec::new();
    for pair in launch_pairs() {
        if query
            .network
            .as_deref()
            .is_some_and(|value| value != pair.network.as_str())
        {
            continue;
        }
        if query
            .asset
            .as_deref()
            .is_some_and(|value| value != pair.asset.symbol())
        {
            continue;
        }
        let rate = available_rate(&state, merchant.id.as_str(), currency, pair, &counts).await?;
        let estimate = rate
            .as_ref()
            .zip(query.amount_minor)
            .and_then(|(rate, amount)| {
                crate::payment::quote::quote_base_units(
                    amount,
                    minor_units,
                    pair.decimals,
                    rate.num.into(),
                    rate.den.into(),
                )
                .ok()
            });
        let mut option = json!({
            "network": pair.network.as_str(),
            "asset": pair.asset.symbol(),
            "chain_id": pair.chain_id,
            "contract_address": contract_address(&state, pair),
            "decimals": pair.decimals,
            "available": rate.is_some() && (query.amount_minor.is_none() || estimate.is_some()),
        });
        if let Some(value) = estimate {
            option["estimated_base_units"] = json!(value.to_string());
        }
        options.push(option);
    }
    Ok(Json(options))
}
