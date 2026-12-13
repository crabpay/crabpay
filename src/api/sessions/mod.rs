//! Stripe-style Checkout Sessions, payment pages, and receiving options.
//!
//! A session does not reserve an address until the buyer selects a pair.

mod create;
mod merchant;
mod select;

pub use create::create_session;
pub use merchant::{
    expire_session, get_merchant_session, line_items, list_sessions, receiving_options,
};
pub use select::{select_pair, submit_txid};

use crate::db::query as sql;
use axum::Json;
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::AppEnv;
use crate::payment::{BaseUnits, IdempotencyKey};

use super::error::ApiError;
use super::state::ApiState;
use super::v1error::V1Error;
use crate::asset::{AssetPair, Network, launch_pairs};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateBody {
    mode: String,
    line_items: Vec<LineBody>,
    #[serde(default)]
    client_reference_id: Option<String>,
    #[serde(default)]
    metadata: Option<serde_json::Map<String, Value>>,
    success_url: String,
    #[serde(default)]
    cancel_url: Option<String>,
    #[serde(default)]
    expires_at: Option<i64>,
    #[serde(default)]
    receiving_options: Option<Vec<PairBody>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LineBody {
    quantity: i32,
    price_data: PriceBody,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PriceBody {
    currency: String,
    unit_amount: i64,
    product_data: ProductBody,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProductBody {
    name: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PairBody {
    network: String,
    asset: String,
}

pub(super) async fn load_session(
    state: &ApiState,
    merchant_id: &str,
    id: &str,
) -> Result<Value, V1Error> {
    let row = fetch_session(&state.pool, Some(merchant_id), id).await?;
    session_json(state, &row, &state.pool).await
}

pub(super) async fn buyer_json(state: &ApiState, id: &str) -> Result<Response, V1Error> {
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(load_page(state, id).await?),
    )
        .into_response())
}

pub(super) async fn load_page(state: &ApiState, id: &str) -> Result<Value, V1Error> {
    let row = fetch_session(&state.pool, None, id).await?;
    let lines: Vec<LineRow> = sql::query_as(
        "SELECT id, description, product_description, quantity, currency, unit_amount,
                amount_subtotal, amount_total
         FROM checkout_items WHERE session_id = $1 ORDER BY position",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await
    .map_err(db)?;
    let quote = load_quote(&state.pool, &row).await?;
    let (status, payment_status, settlement) = presentation(&row);
    let paid = payment_status == "paid";
    let branding = crate::api::dashboard::branding::load(state, &row.merchant_id).await?;
    let receipt = if let Some(payment) = &row.payment_id {
        let decimals = quote["decimals"]
            .as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .ok_or_else(db_static)?;
        receipt(state, payment, decimals).await?
    } else {
        Value::Null
    };
    let options = if status == "open" && quote.is_null() {
        page_options(state, &row).await?
    } else {
        Vec::new()
    };
    let tx_check: Option<String> =
        sql::query_scalar("SELECT state FROM checkout_tx_checks WHERE session_id = $1")
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .map_err(db)?;
    let page = json!({
        "server_time": Utc::now().timestamp(),
        "created": row.created_at.timestamp(),
        "tx_check": tx_check,
        "can_submit_txid": state.app_env != AppEnv::Demo && !quote.is_null()
            && settlement.as_deref().is_some_and(|status| matches!(status, "PENDING" | "CONFIRMING" | "EXPIRED"))
            && row.expires_at > Utc::now() - chrono::Duration::days(7),
        "merchant_name": branding.display_name,
        "branding": branding,
        "receipt": receipt,
        "order_id": row.id,
        "demo": state.app_env == AppEnv::Demo,
        "items": lines.iter().map(|line| json!({
            "description": line.description,
            "product_description": line.product_description,
            "quantity": line.quantity,
            "amount_total": line.amount_total,
        })).collect::<Vec<_>>(),
        "currency": row.currency,
        "minor_units": row.minor_units,
        "amount_subtotal": row.amount_subtotal,
        "amount_total": row.amount_total,
        "status": status,
        "payment_status": payment_status,
        "settlement_status": settlement,
        "cancel_url": row.cancel_url,
        "expires_at": row.expires_at.timestamp(),
        "receiving_options": options,
        "quote": quote,
        "success_url": if paid {
            Value::String(row.success_url.replace("{CHECKOUT_SESSION_ID}", &row.id))
        } else {
            Value::Null
        },
    });
    Ok(page)
}

pub(super) async fn session_json<'e>(
    state: &ApiState,
    row: &SessionRow,
    executor: impl Into<crate::db::query::Executor<'e>>,
) -> Result<Value, V1Error> {
    let (status, payment_status, settlement) = presentation(row);
    let quote = load_quote(executor, row).await?;
    let base = state.public_base_url.trim_end_matches('/');
    Ok(json!({
        "id": row.id,
        "object": "checkout.session",
        "url": format!("{base}/checkout/{}", row.public_token),
        "mode": "payment",
        "status": status,
        "payment_status": payment_status,
        "settlement_status": settlement,
        "amount_subtotal": row.amount_subtotal,
        "amount_total": row.amount_total,
        "currency": row.currency,
        "minor_units": row.minor_units,
        "created": row.created_at.timestamp(),
        "expires_at": row.expires_at.timestamp(),
        "livemode": row.livemode,
        "client_reference_id": row.client_reference_id,
        "metadata": serde_json::from_str::<Value>(&row.metadata).unwrap_or(json!({})),
        "payment_id": row.payment_id,
        "quote": quote,
    }))
}

pub(super) fn presentation(row: &SessionRow) -> (&'static str, &'static str, Option<String>) {
    if row.payment_status.as_deref() == Some("SUCCEEDED") {
        return ("complete", "paid", row.payment_status.clone());
    }
    let status = if row.status == "expired" || row.expires_at <= Utc::now() {
        "expired"
    } else {
        "open"
    };
    (status, "unpaid", row.payment_status.clone())
}

pub(super) async fn load_quote<'e>(
    executor: impl Into<crate::db::query::Executor<'e>>,
    session: &SessionRow,
) -> Result<Value, V1Error> {
    if session.payment_id.is_none() {
        return Ok(Value::Null);
    }
    let quote: QuoteRow = sql::query_as(
        "SELECT s.quote_id AS id, p.network::text, p.asset, s.quote_contract_address AS contract_address,
                s.quote_decimals AS decimals, s.quote_rate AS rate, p.amount_base_units::text AS amount_base_units,
                p.receiving_address AS address, p.expires_at, s.quote_rate_source AS rate_source,
                s.quote_rate_as_of AS rate_as_of,
                CASE WHEN NOT EXISTS (SELECT 1 FROM deployment_mode WHERE mode = 'demo')
                     THEN checkout_explorer_url(p.network, t.tx_hash) END AS explorer_url
         FROM checkout_sessions s JOIN payments p ON p.id = s.payment_id
         LEFT JOIN chain_transfers t ON t.payment_id = p.id
         WHERE s.id = $1",
    )
    .sqlite("SELECT s.quote_id AS id, p.network, p.asset, s.quote_contract_address AS contract_address,
                s.quote_decimals AS decimals, s.quote_rate AS rate, p.amount_base_units,
                p.receiving_address AS address, p.expires_at, s.quote_rate_source AS rate_source,
                s.quote_rate_as_of AS rate_as_of,
                CASE WHEN NOT EXISTS (SELECT 1 FROM deployment_mode WHERE mode = 'demo')
                     THEN CASE p.network WHEN 'tron-mainnet' THEN 'https://tronscan.org/#/transaction/' || t.tx_hash WHEN 'tron-nile' THEN 'https://nile.tronscan.org/#/transaction/' || t.tx_hash WHEN 'base' THEN 'https://basescan.org/tx/0x' || t.tx_hash END END AS explorer_url
         FROM checkout_sessions s JOIN payments p ON p.id = s.payment_id
         LEFT JOIN chain_transfers t ON t.payment_id = p.id
         WHERE s.id = $1")
    .bind(&session.id)
    .fetch_one(executor)
    .await
    .map_err(db)?;
    let amount = BaseUnits::new(quote.amount_base_units.parse().map_err(|_| db_static())?)
        .map_err(|_| db_static())?;
    let decimals = u8::try_from(quote.decimals).map_err(|_| db_static())?;
    Ok(json!({
        "id": quote.id,
        "network": quote.network,
        "asset": quote.asset,
        "contract_address": quote.contract_address,
        "decimals": quote.decimals,
        "rate": quote.rate,
        "rate_source": quote.rate_source,
        "rate_as_of": quote.rate_as_of.map(|value| value.timestamp()),
        "amount": amount.format_decimal(decimals),
        "amount_base_units": quote.amount_base_units,
        "address": quote.address,
        "expires_at": quote.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        "explorer_url": quote.explorer_url,
    }))
}

pub(super) async fn fetch_session<'e>(
    executor: impl Into<crate::db::query::Executor<'e>>,
    merchant_id: Option<&str>,
    id: &str,
) -> Result<SessionRow, V1Error> {
    let row: Option<SessionRow> = sql::query_as(
        "SELECT s.id, s.merchant_id, s.public_token, s.status, s.client_reference_id,
                s.metadata::text AS metadata, s.success_url, s.cancel_url, s.currency, s.minor_units, s.amount_subtotal, s.amount_total,
                s.expires_at, s.payment_id, s.livemode, s.created_at,
                s.receiving_options::text AS receiving_options,
                p.status::text AS payment_status
         FROM checkout_sessions s
         LEFT JOIN payments p ON p.id = s.payment_id
         WHERE s.id = $1 AND ($2::text IS NULL OR s.merchant_id = $2)",
    )
    .sqlite("SELECT s.id, s.merchant_id, s.public_token, s.status, s.client_reference_id,
                s.metadata AS metadata, s.success_url, s.cancel_url, s.currency, s.minor_units, s.amount_subtotal, s.amount_total,
                s.expires_at, s.payment_id, s.livemode, s.created_at,
                s.receiving_options AS receiving_options,
                p.status AS payment_status
         FROM checkout_sessions s
         LEFT JOIN payments p ON p.id = s.payment_id
         WHERE s.id = $1 AND ($2 IS NULL OR s.merchant_id = $2)")
    .bind(id)
    .bind(merchant_id)
    .fetch_optional(executor)
    .await
    .map_err(db)?;
    row.ok_or_else(|| V1Error::not_found("checkout session was not found"))
}

pub(super) async fn session_by_token(state: &ApiState, token: &str) -> Result<String, V1Error> {
    let id: Option<String> =
        sql::query_scalar("SELECT id FROM checkout_sessions WHERE public_token = $1")
            .bind(token)
            .fetch_optional(&state.pool)
            .await
            .map_err(db)?;
    id.ok_or_else(|| V1Error::not_found("checkout session was not found"))
}

pub(super) async fn ensure_scannable<'e>(
    state: &ApiState,
    pair: &AssetPair,
    db_conn: impl Into<crate::db::query::Executor<'e>>,
) -> Result<(), V1Error> {
    let network = pair.network;
    if state.app_env == AppEnv::Demo
        && matches!(
            (network, pair.asset),
            (
                Network::Base,
                crate::payment::Asset::Usdc | crate::payment::Asset::Usdt
            ) | (Network::TronMainnet, crate::payment::Asset::Usdt)
        )
    {
        return Ok(());
    }
    let configured = if network == Network::Base {
        state.base_enabled
    } else {
        state.tron_scanner_network == Some(network)
    };
    if !configured {
        return Err(V1Error::unavailable(
            "network_unavailable",
            "payment network is not configured",
        ));
    }
    let ready: bool =
        sql::query_scalar("SELECT EXISTS (SELECT 1 FROM scan_cursors WHERE network = $1)")
            .bind(network.as_str())
            .fetch_one(db_conn)
            .await
            .map_err(db)?;
    if ready {
        Ok(())
    } else {
        Err(V1Error::unavailable(
            "network_unavailable",
            "payment network is not configured or its scanner has not initialized",
        ))
    }
}

pub(super) fn contract_address<'a>(state: &'a ApiState, pair: &AssetPair) -> Option<&'a str> {
    let override_address = if state.tron_scanner_network == Some(pair.network) {
        state
            .tron_usdt_contract
            .as_ref()
            .map(crate::address::TronAddress::as_str)
    } else {
        None
    };
    pair.contract_address(override_address)
}

pub(super) async fn available_rate(
    state: &ApiState,
    merchant: &str,
    currency: &str,
    pair: &AssetPair,
    counts: &[(String, i64)],
) -> Result<Option<crate::rates::Rate>, V1Error> {
    let stock = counts
        .iter()
        .find(|(network, _)| network == pair.network.as_str())
        .map_or(0, |(_, count)| *count);
    if stock <= 0 {
        return Ok(None);
    }
    if ensure_scannable(state, pair, &state.pool).await.is_err() {
        return Ok(None);
    }
    crate::rates::lookup(merchant, currency, pair.network, pair.asset, &state.pool)
        .await
        .map_err(db)
}

pub(super) async fn address_counts(
    state: &ApiState,
    merchant_id: &str,
) -> Result<Vec<(String, i64)>, V1Error> {
    sql::query_as(
        "SELECT network::text, count(*)
         FROM payment_addresses
         WHERE merchant_id = $1 AND state = 'available'
         GROUP BY network",
    )
    .sqlite(
        "SELECT network, count(*)
         FROM payment_addresses
         WHERE merchant_id = $1 AND state = 'available'
         GROUP BY network",
    )
    .bind(merchant_id)
    .fetch_all(&state.pool)
    .await
    .map_err(db)
}

pub(super) async fn page_options(
    state: &ApiState,
    row: &SessionRow,
) -> Result<Vec<Value>, V1Error> {
    let counts = address_counts(state, &row.merchant_id).await?;
    let mut options = Vec::new();
    for pair in launch_pairs() {
        if let Some(raw) = &row.receiving_options {
            let allowed: Vec<PairBody> = serde_json::from_str(raw).unwrap_or_default();
            if !allowed.iter().any(|item| {
                item.network == pair.network.as_str() && item.asset == pair.asset.symbol()
            }) {
                continue;
            }
        }
        if available_rate(state, &row.merchant_id, &row.currency, pair, &counts)
            .await?
            .is_some()
        {
            options.push(json!({
                "network": pair.network.as_str(),
                "asset": pair.asset.symbol(),
            }));
        }
    }
    Ok(options)
}

pub(super) fn idempotency(headers: &HeaderMap) -> Result<IdempotencyKey, V1Error> {
    let raw = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            V1Error::invalid_param(
                "idempotency_key_required",
                "Idempotency-Key",
                "Idempotency-Key is required",
            )
        })?;
    IdempotencyKey::parse(raw).map_err(|_| {
        V1Error::invalid_param(
            "invalid_idempotency_key",
            "Idempotency-Key",
            "Idempotency-Key is invalid",
        )
    })
}

pub(super) fn sha256(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

const HEX: &[u8; 16] = b"0123456789abcdef";

pub(super) async fn receipt(
    state: &ApiState,
    payment: &str,
    decimals: u8,
) -> Result<Value, V1Error> {
    let transfer: Option<(String, String)> = sql::query_as(
        "SELECT tx_hash, CAST(amount_base_units AS TEXT) FROM chain_transfers WHERE payment_id=$1",
    )
    .bind(payment)
    .fetch_optional(&state.pool)
    .await
    .map_err(db)?;
    let Some((hash, units)) = transfer else {
        return Ok(Value::Null);
    };
    let amount =
        BaseUnits::new(units.parse().map_err(|_| db_static())?).map_err(|_| db_static())?;
    Ok(json!({"tx_hash":hash,"amount":amount.format_decimal(decimals)}))
}

pub(crate) fn auth_error(err: ApiError) -> V1Error {
    match err {
        ApiError::Unauthorized => V1Error::unauthorized(),
        ApiError::Forbidden => V1Error::forbidden(),
        ApiError::NotFound => V1Error::not_found("resource was not found"),
        ApiError::BadRequest { code, message } | ApiError::Conflict { code, message } => {
            V1Error::invalid(code, message)
        }
        ApiError::NetworkUnavailable => {
            V1Error::unavailable("network_unavailable", "payment network is not configured")
        }
        ApiError::Unavailable => {
            V1Error::unavailable("unavailable", "payment store is unavailable")
        }
    }
}

pub(super) fn db(err: sqlx::Error) -> V1Error {
    tracing::warn!(error = %err, "checkout query failed");
    V1Error::unavailable("unavailable", "payment store is unavailable")
}

pub(super) fn db_static() -> V1Error {
    V1Error::unavailable("unavailable", "payment store is unavailable")
}

pub(super) fn constraint(err: &sqlx::Error) -> Option<&str> {
    err.as_database_error()
        .filter(|db| db.is_unique_violation())
        .map(|db| db.constraint().unwrap_or_else(|| db.message()))
}

#[derive(sqlx::FromRow)]
pub(super) struct SessionRow {
    id: String,
    merchant_id: String,
    public_token: String,
    status: String,
    client_reference_id: Option<String>,
    metadata: String,
    success_url: String,
    cancel_url: Option<String>,
    currency: String,
    minor_units: i16,
    amount_subtotal: i64,
    amount_total: i64,
    expires_at: DateTime<Utc>,
    payment_id: Option<String>,
    livemode: bool,
    created_at: DateTime<Utc>,
    receiving_options: Option<String>,
    payment_status: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(super) struct LineRow {
    id: String,
    description: String,
    product_description: Option<String>,
    quantity: i32,
    currency: String,
    unit_amount: i64,
    amount_subtotal: i64,
    amount_total: i64,
}

#[derive(sqlx::FromRow)]
pub(super) struct QuoteRow {
    id: String,
    network: String,
    asset: String,
    contract_address: Option<String>,
    decimals: i16,
    rate: String,
    rate_source: String,
    rate_as_of: Option<DateTime<Utc>>,
    amount_base_units: String,
    address: String,
    expires_at: DateTime<Utc>,
    explorer_url: Option<String>,
}
