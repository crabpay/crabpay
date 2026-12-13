mod activity;
mod auth;
pub(crate) mod branding;
mod demo;
mod frontend;
mod keys;
mod operations;

use crate::db::query as sql;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::auth::Merchant;
use crate::api::state::ApiState;
use crate::api::v1error::V1Error;
use crate::config::AppEnv;
use crate::payment::Network;

use super::routes::merchant_router;
pub(super) use frontend::page;

pub(super) fn router(state: &ApiState) -> Router<ApiState> {
    let public_auth = Router::new()
        .route("/v1/merchants", post(auth::register))
        .route("/v1/session", post(auth::login))
        .route_layer(middleware::from_fn(auth::auth_rate_limit));
    let managed = merchant_router()
        .route(
            "/v1/session",
            get(auth::current_session).delete(auth::logout),
        )
        .route(
            "/v1/account/password",
            post(auth::change_password).route_layer(middleware::from_fn(auth::auth_rate_limit)),
        )
        .route(
            "/v1/account/other_sessions",
            axum::routing::delete(auth::logout_others),
        )
        .route("/v1/delivery_page", get(super::webhooks::delivery_page))
        .route("/v1/address_page", get(operations::address_page))
        .route("/v1/api_keys", get(keys::list_keys).post(keys::create_key))
        .route("/v1/api_keys/{id}/revoke", post(keys::revoke_key))
        .route("/v1/address_inventory", get(address_inventory))
        .route("/v1/network_health", get(network_health))
        .route("/v1/demo/sessions/{id}/simulate", post(demo::simulate))
        .route("/v1/payment_activity/{id}", get(activity::get))
        .route("/v1/orders", get(operations::orders))
        .route("/v1/orders.csv", get(operations::orders_csv))
        .route("/v1/receipt_trend", get(operations::trend))
        .route(
            "/v1/addresses/state",
            axum::routing::patch(operations::update_address),
        )
        .route(
            "/v1/checkout_branding",
            get(branding::get).put(branding::save),
        )
        .route(
            "/v1/receiving_options",
            axum::routing::patch(operations::set_receiving),
        )
        .route(
            "/v1/quote_rates",
            get(operations::rates)
                .patch(operations::update_currencies)
                .put(operations::set_rates),
        )
        .route(
            "/v1/quote_rates/{currency}/{network}/{asset}",
            axum::routing::put(operations::set_rate),
        )
        .route(
            "/v1/telegram",
            get(operations::telegram)
                .put(operations::set_telegram)
                .delete(operations::clear_telegram),
        )
        .route("/v1/rpc_nodes", get(operations::rpc_nodes))
        .route("/v1/diagnostics", get(operations::diagnostics))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_session,
        ));

    Router::new()
        .merge(public_auth)
        .merge(managed)
        .layer(middleware::from_fn(no_store))
        .route("/", get(frontend::page))
        .route("/overview", get(frontend::page))
        .route("/payments", get(frontend::page))
        .route("/addresses", get(frontend::page))
        .route("/webhooks", get(frontend::page))
        .route("/keys", get(frontend::page))
        .route("/settings", get(frontend::page))
        .route("/orders", get(frontend::page))
        .route("/assets/{name}", get(frontend::asset))
}

async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[derive(Deserialize)]
struct NetworkQuery {
    network: Option<String>,
}

fn parse_network(query: NetworkQuery) -> Result<Option<Network>, V1Error> {
    query
        .network
        .as_deref()
        .map(Network::from_wire)
        .transpose()
        .map_err(|_| {
            V1Error::invalid_param("invalid_network", "network", "network is not supported")
        })
}

async fn address_inventory(
    State(state): State<ApiState>,
    merchant: Merchant,
    axum::extract::Query(query): axum::extract::Query<NetworkQuery>,
) -> Result<axum::Json<Value>, V1Error> {
    let network = parse_network(query)?;
    let counts: Vec<InventoryRow> = sql::query_as(
        "SELECT network, count(*) FILTER (WHERE state = 'available') AS available,
                count(*) FILTER (WHERE state = 'reserved') AS reserved,
                count(*) FILTER (WHERE state = 'used') AS used,
                count(*) FILTER (WHERE state = 'disabled') AS disabled
           FROM payment_addresses WHERE merchant_id = $1 GROUP BY network",
    )
    .bind(merchant.id.as_str())
    .fetch_all(&state.pool)
    .await
    .map_err(db_error)?;
    let data: Vec<_> = [Network::TronMainnet, Network::TronNile, Network::Base]
        .into_iter()
        .filter(|item| network.is_none_or(|network| *item == network))
        .map(|item| {
            let row = counts.iter().find(|row| row.network == item.as_str());
            json!({
                "network": item.as_str(), "available": row.map_or(0, |row| row.available),
                "reserved": row.map_or(0, |row| row.reserved), "used": row.map_or(0, |row| row.used),
                "disabled": row.map_or(0, |row| row.disabled)
            })
        })
        .collect();
    Ok(axum::Json(json!({"data": data})))
}

#[derive(sqlx::FromRow)]
struct InventoryRow {
    network: String,
    available: i64,
    reserved: i64,
    used: i64,
    disabled: i64,
}

async fn network_health(
    State(state): State<ApiState>,
    _merchant: Merchant,
    axum::extract::Query(query): axum::extract::Query<NetworkQuery>,
) -> Result<axum::Json<Value>, V1Error> {
    let network = parse_network(query)?;
    let rows: Vec<HealthRow> = sql::query_as(
        "SELECT requested.network, b.last_height, b.updated_at
         FROM unnest(ARRAY['tron-mainnet', 'tron-nile', 'base']) AS requested(network)
         LEFT JOIN scan_cursors b ON b.network = requested.network
         WHERE ($1::text IS NULL OR requested.network = $1)",
    )
    .sqlite("SELECT requested.network, b.last_height, b.updated_at
         FROM (SELECT 'tron-mainnet' AS network UNION ALL SELECT 'tron-nile' UNION ALL SELECT 'base') AS requested
         LEFT JOIN scan_cursors b ON b.network = requested.network
         WHERE ($1 IS NULL OR requested.network = $1)").bind(network.map(Network::as_str)).fetch_all(&state.pool).await.map_err(db_error)?;
    let data: Vec<_> = rows.into_iter().map(|row| {
        let demo = state.app_env == AppEnv::Demo && matches!(row.network.as_str(), "base" | "tron-mainnet");
        let configured = demo || (state.base_enabled && row.network == "base")
            || state.tron_scanner_network.is_some_and(|network| network.as_str() == row.network);
        let stalled = !demo && configured && row.updated_at.is_some_and(|at| chrono::Utc::now() - at > chrono::TimeDelta::minutes(5));
        json!({
            "network": row.network, "configured": configured, "stalled": stalled,
            "ready": demo || (configured && row.last_height.is_some() && !stalled),
            "latest_scanned_height": row.last_height, "latest_verified_height": row.last_height,
            "last_progress_at": row.updated_at.map(|time| time.timestamp()), "rate_available": crate::asset::launch_pairs().iter().any(|pair| pair.network.as_str() == row.network && pair.has_default_parity()),
            "simulated": demo
        })
    }).collect();
    Ok(axum::Json(json!({"data": data})))
}

#[derive(sqlx::FromRow)]
struct HealthRow {
    network: String,
    last_height: Option<i64>,
    updated_at: Option<chrono::DateTime<chrono::Utc>>,
}

fn db_error(err: sqlx::Error) -> V1Error {
    tracing::warn!(error = %err, "dashboard query failed");
    V1Error::unavailable("unavailable", "merchant store is unavailable")
}
