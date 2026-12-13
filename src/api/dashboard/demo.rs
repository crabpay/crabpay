use crate::db::query as sql;
use axum::Json;
use axum::extract::{Path, State, rejection::JsonRejection};
use axum::http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::auth::Merchant;
use crate::api::sessions::idempotency;
use crate::api::state::ApiState;
use crate::api::v1error::V1Error;
use crate::config::AppEnv;

use super::db_error;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SimulationRequest {
    outcome: String,
}

#[derive(sqlx::FromRow)]
struct DemoSession {
    status: String,
    settlement_status: String,
    amount_base_units: String,
    expired: bool,
}

pub(super) async fn simulate(
    State(state): State<ApiState>,
    merchant: Merchant,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<SimulationRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), V1Error> {
    if state.app_env != AppEnv::Demo {
        return Err(V1Error::not_found(
            "simulation is available in demo deployments",
        ));
    }
    let key = idempotency(&headers)?;
    let Json(body) = body?;
    if !matches!(
        body.outcome.as_str(),
        "exact" | "underpaid" | "overpaid" | "late"
    ) {
        return Err(V1Error::invalid_param(
            "invalid_outcome",
            "outcome",
            "choose exact, underpaid, overpaid, or late",
        ));
    }
    let mut tx = state.pool.begin().await.map_err(db_error)?;
    let owned: Option<String> = sql::query_scalar(
        "SELECT s.id FROM checkout_sessions s JOIN deployment_mode d ON d.mode = 'demo'
         WHERE s.merchant_id = $1 AND s.id = $2 FOR UPDATE OF s",
    )
    .sqlite(
        "SELECT s.id FROM checkout_sessions s JOIN deployment_mode d ON d.mode = 'demo'
         WHERE s.merchant_id = $1 AND s.id = $2",
    )
    .bind(merchant.id.as_str())
    .bind(&id)
    .fetch_optional(&mut tx)
    .await
    .map_err(db_error)?;
    if owned.is_none() {
        return Err(V1Error::not_found("demo session was not found"));
    }
    let previous: Option<(String, String, String)> = sql::query_as(
        "SELECT id, session_id, outcome FROM demo_simulations WHERE merchant_id = $1 AND idempotency_key = $2",
    ).bind(merchant.id.as_str()).bind(key.as_str()).fetch_optional(&mut tx).await.map_err(db_error)?;
    if let Some((simulation_id, session_id, outcome)) = previous {
        if session_id != id || outcome != body.outcome {
            return Err(V1Error::conflict(
                "idempotency_conflict",
                "key is already used for a different simulation",
            ));
        }
        return Ok(accepted(simulation_id, id, outcome));
    }

    let quote: DemoSession = sql::query_as(
        "SELECT s.status, p.status AS settlement_status, p.amount_base_units::text AS amount_base_units,
                s.expires_at <= now() AS expired
         FROM checkout_sessions s JOIN payments p ON p.id = s.payment_id
         WHERE s.id = $1 AND NOT s.livemode AND ((p.network = 'base' AND p.asset IN ('USDC','USDT') AND p.receiving_address LIKE '0xdeaddec0%')
                OR (p.network = 'tron-mainnet' AND p.asset = 'USDT' AND p.receiving_address LIKE 'TWGdJM%'))",
    )
    .sqlite(
        "SELECT s.status, p.status AS settlement_status, p.amount_base_units,
                s.expires_at <= (strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000+00:00') AS expired
         FROM checkout_sessions s JOIN payments p ON p.id = s.payment_id
         WHERE s.id = $1 AND NOT s.livemode AND ((p.network = 'base' AND p.asset IN ('USDC','USDT') AND p.receiving_address LIKE '0xdeaddec0%')
                OR (p.network = 'tron-mainnet' AND p.asset = 'USDT' AND p.receiving_address LIKE 'TWGdJM%'))",
    )
    .bind(&id)
    .fetch_optional(&mut tx)
    .await
    .map_err(db_error)?
    .ok_or_else(|| {
        V1Error::conflict(
            "quote_required",
            "lock a demo receiving option before simulating",
        )
    })?;
    let eligible = if body.outcome == "late" {
        matches!(quote.settlement_status.as_str(), "PENDING" | "EXPIRED")
    } else {
        quote.status == "open" && !quote.expired && quote.settlement_status == "PENDING"
    };
    if !eligible {
        return Err(V1Error::conflict(
            "invalid_status",
            "this payment cannot accept this simulation",
        ));
    }
    let amount = quote
        .amount_base_units
        .parse::<u128>()
        .map_err(|_| V1Error::unavailable("unavailable", "demo quote cannot be read"))?;
    if (body.outcome == "underpaid" && amount <= 1)
        || (body.outcome == "overpaid" && amount == u128::MAX)
    {
        return Err(V1Error::conflict(
            "invalid_amount",
            "this quote amount cannot be adjusted",
        ));
    }

    let simulation_id = format!("sim_{}", ulid::Ulid::generate());
    let inserted = sql::query(
        "INSERT INTO demo_simulations (id, merchant_id, session_id, outcome, idempotency_key)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
    )
    .bind(&simulation_id)
    .bind(merchant.id.as_str())
    .bind(&id)
    .bind(&body.outcome)
    .bind(key.as_str())
    .execute(&mut tx)
    .await
    .map_err(db_error)?;
    if inserted.rows_affected() == 0 {
        let other_key: bool = sql::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM demo_simulations WHERE merchant_id = $1 AND idempotency_key = $2)",
        ).bind(merchant.id.as_str()).bind(key.as_str()).fetch_one(&mut tx).await.map_err(db_error)?;
        if other_key {
            return Err(V1Error::conflict(
                "idempotency_conflict",
                "key is already used for a different simulation",
            ));
        }
        return Err(V1Error::conflict(
            "simulation_exists",
            "this checkout already has a simulation",
        ));
    }
    tx.commit().await.map_err(db_error)?;
    Ok(accepted(simulation_id, id, body.outcome))
}

fn accepted(id: String, session_id: String, outcome: String) -> (StatusCode, Json<Value>) {
    (
        StatusCode::ACCEPTED,
        Json(json!({"id": id, "session_id": session_id, "outcome": outcome, "status": "queued"})),
    )
}
