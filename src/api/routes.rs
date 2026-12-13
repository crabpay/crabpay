use std::time::Duration;

use axum::extract::{MatchedPath, Path, State};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;
use utoipa::OpenApi;

use crate::db::is_ready;

use super::auth::Merchant;
use super::checkout;
use super::error::ApiError;
use super::payments::{
    bulk_import_addresses, create_payment, get_payment, import_address, list_addresses,
    list_payments, resolve_payment,
};
use super::state::ApiState;
use super::{events, sessions, webhooks};

#[derive(Serialize, utoipa::ToSchema)]
struct HealthBody {
    /// `ok` when the process is running.
    status: String,
    service: String,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ReadyBody {
    /// `ok` or `unavailable`.
    status: String,
    /// `up` or `down`.
    database: String,
}

/// Health and readiness routes. `state.service` is `crabpay-api` or `crabpay-worker`.
pub fn probe_router(state: ApiState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .with_state(state)
}

async fn checkout_resource(
    state: State<ApiState>,
    Path(id): Path<String>,
    merchant: Result<Merchant, ApiError>,
) -> Response {
    if id.starts_with("cs_") {
        checkout::checkout_session(state, Path(id))
            .await
            .into_response()
    } else {
        sessions::get_merchant_session(state, Path(id), merchant)
            .await
            .into_response()
    }
}

/// API router without process middleware. Tests call this directly.
pub fn router(state: ApiState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/openapi.json", get(openapi))
        .route("/assets/fonts/{file}", get(font_asset))
        .route("/dashboard/", get(super::dashboard::page))
        .nest("/dashboard", super::dashboard::router(&state))
        .merge(merchant_router())
        .route("/checkout/{token}", get(checkout::hosted_page))
        .route("/v1/payment_pages/{token}", get(checkout::payment_page))
        .route(
            "/v1/payment_pages/{token}/select",
            post(sessions::select_pair),
        )
        .route(
            "/v1/payment_pages/{token}/txid",
            post(sessions::submit_txid),
        )
        .route("/assets/checkout/qrcodegen.js", get(checkout::qrcode_asset))
        .with_state(state)
}

async fn font_asset(Path(file): Path<String>) -> Response {
    let (content_type, bytes): (&str, &[u8]) = match file.as_str() {
        "be-vietnam-pro.css" => (
            "text/css; charset=utf-8",
            include_bytes!("fonts/be-vietnam-pro.css"),
        ),
        "BeVietnamPro-Regular.ttf" => {
            ("font/ttf", include_bytes!("fonts/BeVietnamPro-Regular.ttf"))
        }
        "BeVietnamPro-Medium.ttf" => ("font/ttf", include_bytes!("fonts/BeVietnamPro-Medium.ttf")),
        "BeVietnamPro-SemiBold.ttf" => (
            "font/ttf",
            include_bytes!("fonts/BeVietnamPro-SemiBold.ttf"),
        ),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    (
        [
            (axum::http::header::CONTENT_TYPE, content_type),
            (axum::http::header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        bytes,
    )
        .into_response()
}

pub(super) fn merchant_router() -> Router<ApiState> {
    Router::new()
        .route("/v1/payments", get(list_payments).post(create_payment))
        .route("/v1/payments/{id}", get(get_payment))
        .route("/v1/payments/{id}/resolve", post(resolve_payment))
        .route("/v1/addresses", get(list_addresses))
        .route("/v1/addresses/import", post(import_address))
        .route("/v1/addresses/bulk_import", post(bulk_import_addresses))
        .route(
            "/v1/checkout/sessions",
            get(sessions::list_sessions).post(sessions::create_session),
        )
        .route("/v1/checkout/sessions/{id}", get(checkout_resource))
        .route(
            "/v1/checkout/sessions/{id}/line_items",
            get(sessions::line_items),
        )
        .route(
            "/v1/checkout/sessions/{id}/expire",
            post(sessions::expire_session),
        )
        .route("/v1/receiving_options", get(sessions::receiving_options))
        .route("/v1/pricing_currencies", get(pricing_currencies))
        .route("/v1/events", get(events::list_events))
        .route("/v1/events/{id}", get(events::get_event))
        .route(
            "/v1/webhook-endpoints",
            get(webhooks::list_endpoints).post(webhooks::create_webhook_endpoint),
        )
        .route(
            "/v1/webhook-endpoints/{id}",
            get(webhooks::get_endpoint).patch(webhooks::update_endpoint),
        )
        .route(
            "/v1/webhook-deliveries",
            get(webhooks::list_webhook_deliveries),
        )
        .route("/v1/webhook-deliveries/{id}", get(webhooks::get_delivery))
        .route(
            "/v1/webhook-deliveries/{id}/replay",
            post(webhooks::replay_delivery),
        )
}

async fn pricing_currencies() -> Json<serde_json::Value> {
    let data: Vec<_> = std::iter::once(("usdc", crate::asset::fiat::USDC_MINOR_UNITS))
        .chain(crate::asset::fiat::CURRENCIES.iter().copied())
        .map(|(currency, minor_units)| serde_json::json!({ "currency": currency, "minor_units": minor_units }))
        .collect();
    Json(serde_json::json!({ "data": data }))
}

/// API router with a request timeout and access log.
pub fn router_with_middleware(state: ApiState) -> Router {
    router(state)
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(10),
        ))
        .layer(TraceLayer::new_for_http().make_span_with(|request: &Request<_>| {
            let route = request.extensions().get::<MatchedPath>().map(MatchedPath::as_str);
            tracing::debug_span!("request", method = %request.method(), route = route.unwrap_or("unmatched"))
        }))
}

async fn openapi() -> impl IntoResponse {
    (
        StatusCode::OK,
        [("content-type", "application/json")],
        openapi_json(),
    )
}

/// OpenAPI document for the probes, as JSON text.
pub fn openapi_json() -> String {
    ApiDoc::openapi()
        .to_pretty_json()
        .expect("OpenAPI document serializes")
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "CrabPay",
        description = "Non-custodial USDT payment gateway. Merchant routes require Authorization: Bearer.",
        version = "0.1.0"
    ),
    paths(health, ready),
    components(schemas(HealthBody, ReadyBody)),
    tags((name = "system", description = "Process health"))
)]
struct ApiDoc;

/// Liveness probe. It does not touch the database.
#[utoipa::path(
    get,
    path = "/health",
    tag = "system",
    responses((status = 200, description = "Process is up", body = HealthBody))
)]
async fn health(State(state): State<ApiState>) -> Json<HealthBody> {
    Json(HealthBody {
        status: "ok".to_owned(),
        service: state.service.to_owned(),
    })
}

/// Readiness probe. It fails when `SELECT 1` fails.
#[utoipa::path(
    get,
    path = "/ready",
    tag = "system",
    responses(
        (status = 200, description = "Database is reachable", body = ReadyBody),
        (status = 503, description = "Database is not reachable", body = ReadyBody)
    )
)]
async fn ready(State(state): State<ApiState>) -> (StatusCode, Json<ReadyBody>) {
    match is_ready(&state.pool).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ReadyBody {
                status: "ok".to_owned(),
                database: "up".to_owned(),
            }),
        ),
        Err(err) => {
            tracing::warn!(error = %err, "readiness check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ReadyBody {
                    status: "unavailable".to_owned(),
                    database: "down".to_owned(),
                }),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tower::ServiceExt;

    use sqlx::PgPool;
    use sqlx::postgres::PgPoolOptions;

    use super::*;

    #[tokio::test]
    async fn health_does_not_need_a_database() {
        let app = probe_router(test_state(lazy_pool(), "crabpay-api"));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let json = body_json(response).await;
        assert_eq!(json["status"], "ok");
        assert_eq!(json["service"], "crabpay-api");
    }

    #[tokio::test]
    async fn ready_fails_when_postgres_refuses_the_connection() {
        let app = probe_router(test_state(lazy_pool(), "crabpay-worker"));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let json = body_json(response).await;
        assert_eq!(json["database"], "down");
    }

    #[tokio::test]
    async fn openapi_lists_the_health_probes() {
        let response = router(test_state(lazy_pool(), "crabpay-api"))
            .oneshot(
                Request::builder()
                    .uri("/openapi.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(body.contains("CrabPay"));
        assert!(body.contains("/health"));
        assert!(body.contains("/ready"));
    }

    fn test_state(pool: PgPool, service: &'static str) -> ApiState {
        ApiState::new(
            service,
            pool,
            "http://localhost:3000",
            900,
            crate::config::AppEnv::Test,
        )
    }

    fn lazy_pool() -> PgPool {
        PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy("postgres://gateway:gateway@127.0.0.1:1/gateway")
            .unwrap()
    }

    async fn body_json(response: axum::response::Response) -> Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }
}
