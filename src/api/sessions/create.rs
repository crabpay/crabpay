use super::*;

use crate::db::query as sql;
use axum::Json;
use axum::extract::{State, rejection::JsonRejection};
use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use crate::config::AppEnv;

use super::super::auth::Merchant;
use super::super::error::ApiError;
use super::super::state::ApiState;
use super::super::v1error::V1Error;
use crate::asset::{Asset, Network, find_pair};

/// Creates a Checkout Session. The address is reserved later, on select.
pub async fn create_session(
    State(state): State<ApiState>,
    merchant: Result<Merchant, ApiError>,
    headers: HeaderMap,
    body: Result<Json<CreateBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), V1Error> {
    let merchant = merchant.map_err(auth_error)?;
    merchant.require("payments:write").map_err(auth_error)?;
    let key = idempotency(&headers)?;
    let Json(body) = body?;
    let normalized = normalize_create(&body)?;
    let hash = sha256(&normalized.to_string());
    if let Some(existing) = find_replay(&state, merchant.id.as_str(), key.as_str()).await? {
        if existing.request_hash != hash {
            return Err(V1Error::conflict(
                "idempotency_conflict",
                "idempotency key was already used with a different payload",
            ));
        }
        let session = load_session(&state, merchant.id.as_str(), &existing.id).await?;
        return Ok((StatusCode::OK, Json(session)));
    }
    let now = Utc::now();
    let expires_at = session_expiry(body.expires_at, state.default_expiry_seconds, now)?;
    let pairs = allowed_pairs(&state, body.receiving_options.as_deref())?;
    let (subtotal, total, lines) = line_amounts(&body.line_items)?;
    let currency = &body.line_items[0].price_data.currency;
    let minor_units = crate::asset::fiat::pricing_minor_units(currency).ok_or_else(|| {
        V1Error::invalid_param(
            "invalid_currency",
            "currency",
            "unsupported pricing currency",
        )
    })?;
    let id = format!("csess_{}", ulid::Ulid::generate());
    let public_token = format!("chk_{}", uuid::Uuid::new_v4().simple());
    let metadata = metadata_object(body.metadata.as_ref())?;
    let mut tx = state.pool.begin().await.map_err(db)?;
    let inserted = sql::query(
        "INSERT INTO checkout_sessions (
            id, merchant_id, public_token, status, client_reference_id, metadata,
            success_url, cancel_url, currency, minor_units, amount_subtotal, amount_total, expires_at,
            idempotency_key, request_hash, receiving_options, livemode, created_at
         ) VALUES (
            $1, $2, $3, 'open', $4, $5::jsonb,
            $6, $7, $16, $17, $8, $9, $10,
            $11, $12, $13::jsonb, $14, $15
         )",
    )
    .sqlite(
        "INSERT INTO checkout_sessions (
            id, merchant_id, public_token, status, client_reference_id, metadata,
            success_url, cancel_url, currency, minor_units, amount_subtotal, amount_total, expires_at,
            idempotency_key, request_hash, receiving_options, livemode, created_at
         ) VALUES (
            $1, $2, $3, 'open', $4, $5,
            $6, $7, $16, $17, $8, $9, $10,
            $11, $12, $13, $14, $15
         )",
    )
    .bind(&id)
    .bind(merchant.id.as_str())
    .bind(&public_token)
    .bind(body.client_reference_id.as_deref())
    .bind(metadata.to_string())
    .bind(&body.success_url)
    .bind(body.cancel_url.as_deref())
    .bind(subtotal)
    .bind(total)
    .bind(expires_at)
    .bind(key.as_str())
    .bind(&hash)
    .bind(pairs.map(|value| value.to_string()))
    .bind(state.app_env == crate::config::AppEnv::Production)
    .bind(now)
    .bind(currency)
    .bind(i16::from(minor_units))
    .execute(&mut tx)
    .await;
    if let Err(err) = inserted {
        drop(tx);
        if constraint(&err).is_some_and(|name| name.contains("idempotency")) {
            if let Some(replay) = find_replay(&state, merchant.id.as_str(), key.as_str()).await?
                && replay.request_hash == hash
            {
                let session = load_session(&state, merchant.id.as_str(), &replay.id).await?;
                return Ok((StatusCode::OK, Json(session)));
            }
            return Err(V1Error::conflict(
                "idempotency_conflict",
                "idempotency key was already used with a different payload",
            ));
        }
        return Err(db(err));
    }
    // Existing idempotent replays must still work after a currency is disabled.
    if currency != "usdc" {
        let enabled: bool = sql::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM merchant_rates
            WHERE merchant_id = $1 AND currency = $2 AND enabled)",
        )
        .bind(merchant.id.as_str())
        .bind(currency)
        .fetch_one(&mut tx)
        .await
        .map_err(db)?;
        if !enabled {
            return Err(V1Error::invalid_param(
                "currency_disabled",
                "currency",
                "Enable this currency in checkout settings first",
            ));
        }
    }
    for (position, line) in lines.iter().enumerate() {
        sql::query(
            "INSERT INTO checkout_items (
                id, session_id, position, description, product_description, quantity, currency,
                unit_amount, amount_subtotal, amount_total
             ) VALUES ($1, $2, $3, $4, $5, $6, $10, $7, $8, $9)",
        )
        .bind(format!("li_{}", ulid::Ulid::generate()))
        .bind(&id)
        .bind(i32::try_from(position).unwrap_or(i32::MAX))
        .bind(&line.description)
        .bind(line.product_description.as_deref())
        .bind(line.quantity)
        .bind(line.unit_amount)
        .bind(line.amount_subtotal)
        .bind(line.amount_total)
        .bind(currency)
        .execute(&mut tx)
        .await
        .map_err(db)?;
    }
    tx.commit().await.map_err(db)?;
    let session = load_session(&state, merchant.id.as_str(), &id).await?;
    Ok((StatusCode::CREATED, Json(session)))
}

fn normalize_create(body: &CreateBody) -> Result<Value, V1Error> {
    if body.mode != "payment" {
        return Err(V1Error::invalid_param(
            "invalid_mode",
            "mode",
            "mode must be payment",
        ));
    }
    crate::payment::validate_success_url(&body.success_url).map_err(|_| {
        V1Error::invalid_param(
            "invalid_success_url",
            "success_url",
            "success_url is invalid",
        )
    })?;
    if let Some(url) = &body.cancel_url {
        crate::payment::validate_success_url(url).map_err(|_| {
            V1Error::invalid_param("invalid_cancel_url", "cancel_url", "cancel_url is invalid")
        })?;
    }
    if let Some(reference) = &body.client_reference_id
        && (reference.is_empty() || reference.len() > 128)
    {
        return Err(V1Error::invalid_param(
            "invalid_client_reference_id",
            "client_reference_id",
            "client_reference_id must be 1 to 128 characters",
        ));
    }
    metadata_object(body.metadata.as_ref())?;
    Ok(json!({
        "mode": body.mode,
        "line_items": body.line_items.iter().map(|line| json!({
            "quantity": line.quantity,
            "currency": line.price_data.currency,
            "unit_amount": line.price_data.unit_amount,
            "name": line.price_data.product_data.name,
            "description": line.price_data.product_data.description,
        })).collect::<Vec<_>>(),
        "client_reference_id": body.client_reference_id,
        "success_url": body.success_url,
        "cancel_url": body.cancel_url,
        "expires_at": body.expires_at,
        "receiving_options": body.receiving_options,
    }))
}

fn metadata_object(metadata: Option<&serde_json::Map<String, Value>>) -> Result<Value, V1Error> {
    let Some(metadata) = metadata else {
        return Ok(json!({}));
    };
    if metadata.len() > 20 {
        return Err(V1Error::invalid_param(
            "invalid_metadata",
            "metadata",
            "metadata accepts at most 20 keys",
        ));
    }
    let mut clean = serde_json::Map::new();
    for (key, value) in metadata {
        if key.is_empty() || key.len() > 40 {
            return Err(V1Error::invalid_param(
                "invalid_metadata",
                "metadata",
                "metadata keys must be 1 to 40 characters",
            ));
        }
        let Some(text) = value.as_str() else {
            return Err(V1Error::invalid_param(
                "invalid_metadata",
                "metadata",
                "metadata values must be strings",
            ));
        };
        if text.len() > 500 {
            return Err(V1Error::invalid_param(
                "invalid_metadata",
                "metadata",
                "metadata values must be at most 500 characters",
            ));
        }
        clean.insert(key.clone(), Value::String(text.to_owned()));
    }
    Ok(Value::Object(clean))
}

fn line_amounts(lines: &[LineBody]) -> Result<(i64, i64, Vec<PricedLine>), V1Error> {
    if lines.is_empty() || lines.len() > 20 {
        return Err(V1Error::invalid_param(
            "invalid_line_items",
            "line_items",
            "line_items must contain 1 to 20 items",
        ));
    }
    let mut priced = Vec::new();
    let mut total = 0_i64;
    for line in lines {
        if crate::asset::fiat::pricing_minor_units(&line.price_data.currency).is_none()
            || line.price_data.currency != lines[0].price_data.currency
        {
            return Err(V1Error::invalid_param(
                "invalid_currency",
                "line_items[].price_data.currency",
                "all items must use the same supported pricing currency",
            ));
        }
        if line.quantity <= 0 || line.price_data.unit_amount <= 0 {
            return Err(V1Error::invalid_param(
                "invalid_amount",
                "line_items[].price_data.unit_amount",
                "quantity and unit_amount must be positive",
            ));
        }
        let name = line.price_data.product_data.name.trim();
        if name.is_empty() || name.len() > 128 {
            return Err(V1Error::invalid_param(
                "invalid_name",
                "line_items[].price_data.product_data.name",
                "item name must be 1 to 128 characters",
            ));
        }
        if line
            .price_data
            .product_data
            .description
            .as_ref()
            .is_some_and(|text| text.chars().count() > 500)
        {
            return Err(V1Error::invalid_param(
                "invalid_description",
                "line_items[].price_data.product_data.description",
                "description must be at most 500 characters",
            ));
        }
        let quantity = i64::from(line.quantity);
        let amount = quantity
            .checked_mul(line.price_data.unit_amount)
            .ok_or_else(|| {
                V1Error::invalid_param(
                    "invalid_amount",
                    "line_items[].price_data.unit_amount",
                    "line item amount overflows",
                )
            })?;
        total = total.checked_add(amount).ok_or_else(|| {
            V1Error::invalid_param("invalid_amount", "line_items", "total amount overflows")
        })?;
        priced.push(PricedLine {
            description: name.to_owned(),
            product_description: line.price_data.product_data.description.clone(),
            quantity: line.quantity,
            unit_amount: line.price_data.unit_amount,
            amount_subtotal: amount,
            amount_total: amount,
        });
    }
    if total > 9_007_199_254_740_991 {
        return Err(V1Error::invalid_param(
            "invalid_amount",
            "line_items",
            "total amount exceeds the JSON safe integer range",
        ));
    }
    Ok((total, total, priced))
}

fn allowed_pairs(state: &ApiState, pairs: Option<&[PairBody]>) -> Result<Option<Value>, V1Error> {
    let Some(pairs) = pairs else {
        return Ok(None);
    };
    if pairs.is_empty() {
        return Err(V1Error::invalid_param(
            "invalid_receiving_options",
            "receiving_options",
            "receiving_options must list at least one pair",
        ));
    }
    let mut clean = Vec::new();
    for pair in pairs {
        let network = Network::from_wire(&pair.network).map_err(|_| {
            V1Error::invalid_param(
                "invalid_network",
                "receiving_options",
                "network is not supported",
            )
        })?;
        let asset = Asset::parse(&pair.asset)
            .ok()
            .filter(|asset| find_pair(network, *asset).is_some())
            .ok_or_else(|| {
                V1Error::invalid_param(
                    "invalid_asset",
                    "receiving_options",
                    "asset is not supported on this network",
                )
            })?;
        if network == Network::Base && !state.base_enabled && state.app_env != AppEnv::Demo {
            return Err(V1Error::invalid_param(
                "network_unavailable",
                "receiving_options",
                "payment network is not configured",
            ));
        }
        clean.push(json!({"network": network.as_str(), "asset": asset.symbol()}));
    }
    Ok(Some(Value::Array(clean)))
}

fn session_expiry(
    requested: Option<i64>,
    default_seconds: u64,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, V1Error> {
    let expires_at = if let Some(seconds) = requested {
        DateTime::from_timestamp(seconds, 0).ok_or_else(|| {
            V1Error::invalid_param("invalid_expires_at", "expires_at", "expires_at is invalid")
        })?
    } else {
        now + TimeDelta::seconds(i64::try_from(default_seconds).unwrap_or(900))
    };
    let delta = expires_at - now;
    if delta.num_seconds() < 60 || delta.num_seconds() > 86_400 {
        return Err(V1Error::invalid_param(
            "invalid_expires_at",
            "expires_at",
            "expires_at must be 60 to 86400 seconds from now",
        ));
    }
    Ok(expires_at)
}

async fn find_replay(
    state: &ApiState,
    merchant_id: &str,
    key: &str,
) -> Result<Option<ReplayRow>, V1Error> {
    sql::query_as(
        "SELECT id, request_hash FROM checkout_sessions WHERE merchant_id = $1 AND idempotency_key = $2",
    )
    .bind(merchant_id)
    .bind(key)
    .fetch_optional(&state.pool)
    .await
    .map_err(db)
}

struct PricedLine {
    description: String,
    product_description: Option<String>,
    quantity: i32,
    unit_amount: i64,
    amount_subtotal: i64,
    amount_total: i64,
}

#[derive(sqlx::FromRow)]
struct ReplayRow {
    id: String,
    request_hash: String,
}
