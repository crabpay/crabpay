use super::*;

use crate::db::checkout::{AssignError, QuoteAssignment, assign_receiving_option};
use crate::db::query as sql;
use axum::Json;
use axum::extract::{Path, State, rejection::JsonRejection};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;

use crate::config::AppEnv;
use crate::payment::BaseUnits;

use super::super::state::ApiState;
use super::super::v1error::V1Error;
use crate::asset::{Asset, Network, find_pair};
use crate::payment::quote::{format_rate, quote_base_units};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectBody {
    network: String,
    asset: String,
}

#[derive(Deserialize)]
pub struct TxCheckBody {
    txid: String,
}

/// Queues a buyer-provided hash for verification on the already locked network.
pub async fn submit_txid(
    State(state): State<ApiState>,
    Path(token): Path<String>,
    body: Result<Json<TxCheckBody>, JsonRejection>,
) -> Result<Response, V1Error> {
    let id = session_by_token(&state, &token).await?;
    let Json(body) = body?;
    if state.app_env == AppEnv::Demo {
        return Err(V1Error::conflict(
            "invalid_status",
            "demo payments are simulated",
        ));
    }
    let input = body.txid.trim();
    let input = input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
        .unwrap_or(input);
    let hash = crate::chain::TxHash::parse(input).map_err(|_| {
        V1Error::invalid_param("invalid_txid", "txid", "txid must be 64 hex characters")
    })?;
    let existing: Option<(String, String)> = sql::query_as(
        "SELECT c.tx_hash, c.state FROM checkout_tx_checks c WHERE c.session_id = $1",
    )
    .bind(&id)
    .fetch_optional(&state.pool)
    .await
    .map_err(db)?;
    if existing.is_some_and(|(tx, status)| tx == hash.as_str() && status != "unverified") {
        return buyer_json(&state, &id).await;
    }
    let queued = sql::query(
        "INSERT INTO checkout_tx_checks (session_id, network, tx_hash)
         SELECT s.id, p.network, $2 FROM checkout_sessions s JOIN payments p ON s.payment_id = p.id
         WHERE s.id = $1 AND p.status IN ('PENDING', 'CONFIRMING', 'EXPIRED')
           AND s.expires_at > now() - interval '7 days'
         ON CONFLICT (session_id) DO UPDATE SET tx_hash = $2, state = 'pending',
            submitted_at = now(), next_attempt = now(), attempts = 0,
            submissions = checkout_tx_checks.submissions + 1
         WHERE checkout_tx_checks.state = 'unverified' AND checkout_tx_checks.submissions < 5",
    )
                 .sqlite("INSERT INTO checkout_tx_checks (session_id, network, tx_hash)
         SELECT s.id, p.network, $2 FROM checkout_sessions s JOIN payments p ON s.payment_id = p.id
         WHERE s.id = $1 AND p.status IN ('PENDING', 'CONFIRMING', 'EXPIRED')
           AND s.expires_at > (strftime('%Y-%m-%dT%H:%M:%f', 'now', '-7 days') || '000+00:00')
         ON CONFLICT (session_id) DO UPDATE SET tx_hash = $2, state = 'pending',
            submitted_at = (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'), next_attempt = (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00'), attempts = 0,
            submissions = checkout_tx_checks.submissions + 1
         WHERE checkout_tx_checks.state = 'unverified' AND checkout_tx_checks.submissions < 5")
    .bind(&id)
    .bind(hash.as_str())
    .execute(&state.pool)
    .await
    .map_err(db)?;
    if queued.rows_affected() == 0 {
        return Err(V1Error::conflict(
            "tx_check_unavailable",
            "a transaction check cannot be started for this checkout right now",
        ));
    }
    buyer_json(&state, &id).await
}

/// Commits one receiving pair, quote, and deposit address.
pub async fn select_pair(
    State(state): State<ApiState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    body: Result<Json<SelectBody>, JsonRejection>,
) -> Result<Response, V1Error> {
    let key = idempotency(&headers)?;
    let Json(body) = body?;
    let hash = sha256(&json!({"network": body.network, "asset": body.asset}).to_string());
    let id = session_by_token(&state, &token).await?;
    let mut tx = state.pool.begin().await.map_err(db)?;
    let row: Option<LockedSession> = sql::query_as(
        "SELECT s.id, s.merchant_id, s.status, s.expires_at, s.amount_total, s.success_url, s.currency, s.minor_units,
                s.receiving_options::text AS receiving_options,
                s.select_idempotency_key, s.select_request_hash,
                p.status::text AS payment_status
         FROM checkout_sessions s
         LEFT JOIN payments p ON p.id = s.payment_id
         WHERE s.id = $1
         FOR UPDATE OF s",
    )
    .sqlite("SELECT s.id, s.merchant_id, s.status, s.expires_at, s.amount_total, s.success_url, s.currency, s.minor_units,
                s.receiving_options AS receiving_options,
                s.select_idempotency_key, s.select_request_hash,
                p.status AS payment_status
         FROM checkout_sessions s
         LEFT JOIN payments p ON p.id = s.payment_id
         WHERE s.id = $1")
    .bind(&id)
    .fetch_optional(&mut tx)
    .await
    .map_err(db)?;
    let Some(row) = row else {
        return Err(V1Error::not_found("checkout session was not found"));
    };
    if let Some(previous) = &row.select_idempotency_key {
        drop(tx);
        if previous == key.as_str() && row.select_request_hash.as_deref() == Some(hash.as_str()) {
            return buyer_json(&state, &id).await;
        }
        if previous == key.as_str() {
            return Err(V1Error::conflict(
                "idempotency_conflict",
                "idempotency key was already used with a different payload",
            ));
        }
        return Err(V1Error::conflict(
            "receiving_option_locked",
            "receiving option is already assigned",
        ));
    }
    if row.payment_status.as_deref() == Some("SUCCEEDED") || row.status == "complete" {
        drop(tx);
        return Err(V1Error::conflict(
            "invalid_status",
            "checkout session is already complete",
        ));
    }
    if row.status == "expired" || row.expires_at <= Utc::now() {
        drop(tx);
        return Err(V1Error::conflict(
            "invalid_status",
            "checkout session is expired",
        ));
    }
    let network = Network::from_wire(&body.network).map_err(|_| {
        V1Error::invalid_param("invalid_network", "network", "network is not supported")
    })?;
    let asset = Asset::parse(&body.asset).map_err(|_| {
        V1Error::invalid_param(
            "invalid_asset",
            "asset",
            "asset is not supported on this network",
        )
    })?;
    let pair = find_pair(network, asset).ok_or_else(|| {
        V1Error::invalid_param(
            "invalid_asset",
            "asset",
            "asset is not supported on this network",
        )
    })?;
    if let Some(raw) = &row.receiving_options {
        let allowed: Vec<PairBody> = serde_json::from_str(raw).map_err(|_| db_static())?;
        if !allowed
            .iter()
            .any(|pair| pair.network == network.as_str() && pair.asset == asset.symbol())
        {
            return Err(V1Error::conflict(
                "receiving_option_locked",
                "receiving option is not enabled for this session",
            ));
        }
    }
    ensure_scannable(&state, pair, &mut tx).await?;
    let rate = crate::rates::lookup(&row.merchant_id, &row.currency, network, asset, &mut tx)
        .await
        .map_err(db)?
        .ok_or_else(|| {
            V1Error::unavailable(
                "quote_unavailable",
                "receiving rate is unavailable or stale",
            )
        })?;
    let base_units = quote_base_units(
        row.amount_total,
        u8::try_from(row.minor_units).map_err(|_| db_static())?,
        pair.decimals,
        rate.num.into(),
        rate.den.into(),
    )
    .map_err(|_| V1Error::unavailable("quote_unavailable", "quote could not be converted"))?;
    let amount = BaseUnits::new(base_units)
        .map_err(|_| V1Error::unavailable("quote_unavailable", "quote could not be converted"))?;
    let success_url = row.success_url.replace("{CHECKOUT_SESSION_ID}", &row.id);
    let rate_text = format_rate(rate.num, rate.den);
    assign_receiving_option(
        &mut tx,
        QuoteAssignment {
            session_id: &row.id,
            merchant_id: &row.merchant_id,
            select_key: key.as_str(),
            request_hash: &hash,
            network,
            asset,
            amount_base_units: amount.get(),
            expires_at: row.expires_at,
            success_url: &success_url,
            contract_address: contract_address(&state, pair),
            decimals: i16::from(pair.decimals),
            rate: &rate_text,
            rate_source: &rate.source,
            rate_as_of: rate.as_of,
        },
    )
    .await
    .map_err(|err| match err {
        AssignError::AddressPoolEmpty => {
            V1Error::conflict("address_pool_empty", "receiving address pool is empty")
        }
        AssignError::ExternalIdConflict => V1Error::conflict(
            "external_id_conflict",
            "external id already belongs to another payment",
        ),
        AssignError::Expired => V1Error::conflict("invalid_status", "checkout session is expired"),
        AssignError::InvalidAddress => db_static(),
        AssignError::Database(err) => db(err),
    })?;
    tx.commit().await.map_err(db)?;
    buyer_json(&state, &id).await
}

#[derive(sqlx::FromRow)]
pub(super) struct LockedSession {
    id: String,
    merchant_id: String,
    status: String,
    expires_at: DateTime<Utc>,
    amount_total: i64,
    currency: String,
    minor_units: i16,
    success_url: String,
    receiving_options: Option<String>,
    select_idempotency_key: Option<String>,
    select_request_hash: Option<String>,
    payment_status: Option<String>,
}
