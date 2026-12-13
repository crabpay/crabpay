use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::post;
use chrono::{TimeDelta, Utc};
use crabpay::address::TronAddress;
use crabpay::api::provision_dev_api_key;
use crabpay::api::{ApiState, api_key_hash, router};
use crabpay::chain::TronScanner;
use crabpay::chain::{
    BlockCheckpoint, ChainError, ChainTransfer, EvmScanner, FinalizedScanner, FinalizedTransfer,
    TxHash,
};
use crabpay::config::AppEnv;
use crabpay::db::{Pool, connect_and_migrate, open};
use crabpay::payment::model::Network;
use crabpay::payment::{Asset, BaseUnits, expire_unscanned_tron_payments, scan_finalized_once};
use crabpay::webhook::{dispatch_once, sign};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use testcontainers::{
    GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor, wait::LogWaitStrategy},
    runners::AsyncRunner,
};
use tokio::sync::mpsc;
use tower::ServiceExt;

const MERCHANT: &str = "mch_01D39ZY06FGSCTVN4T2V9PKHFZ";
const KEY: &str = "sk_test_lifecycle_key";
const CONTRACT: &str = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t";

const BASE_RECIPIENT: &str = "0xabcdef0123456789abcdef0123456789abcdef01";
const BASE_CONTRACT: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
const BASE_LATE_RECIPIENT: &str = "0x2222222222222222222222222222222222222222";
const BASE_SENDER: &str = "0x1111111111111111111111111111111111111111";

#[tokio::test]
async fn base_usdc_requires_verified_finalized_log_and_resumes() {
    let (_container, pool) = postgres().await;
    verify_base_scan(pool.into()).await;
}

#[tokio::test]
async fn sqlite_base_scan_preserves_checkpoints_and_settles_once() {
    let directory = tempfile::tempdir().unwrap();
    let pool = open(&format!(
        "sqlite://{}/crabpay.db",
        directory.path().display()
    ))
    .await
    .unwrap();
    verify_base_scan(pool).await;
}

async fn verify_base_scan(pool: Pool) {
    provision_dev_api_key(&pool, AppEnv::Development, Some(KEY))
        .await
        .unwrap();

    let app = router(
        ApiState::new(
            "crabpay-api",
            pool.clone(),
            "http://localhost:3000",
            900,
            AppEnv::Test,
        )
        .with_base(true),
    );
    let (_, imported) = call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(json!({
            "network": "base", "address": BASE_RECIPIENT.to_ascii_uppercase()
        })),
    )
    .await;
    assert_eq!(imported["address"], BASE_RECIPIENT);
    let body = json!({"external_id":"base-order","network":"base","asset":"USDC","amount":"1"});
    assert_eq!(
        call(&app, "POST", "/v1/payments", Some(body.clone()))
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    let now = Utc::now();
    let script = Arc::new(BaseRpc {
        step: AtomicUsize::new(0),
        timestamp: now.timestamp().unsigned_abs(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let rpc = Router::new()
        .route("/", post(base_rpc))
        .with_state(script.clone());
    let server = tokio::spawn(async move { axum::serve(listener, rpc).await.unwrap() });
    let scanner = EvmScanner::base(url).unwrap();
    scan_finalized_once(&pool, &scanner, now, "http://localhost:3000")
        .await
        .unwrap();

    let (status, payment) = call(&app, "POST", "/v1/payments", Some(body.clone())).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(payment["amount_base_units"], "1000000");
    assert_eq!(payment["address"], BASE_RECIPIENT);
    let scanner_disabled = router(ApiState::new(
        "crabpay-api",
        pool.clone(),
        "http://localhost:3000",
        900,
        AppEnv::Test,
    ));
    let replay = call(&scanner_disabled, "POST", "/v1/payments", Some(body)).await;
    assert_eq!(replay.0, StatusCode::OK, "{}", replay.1);
    assert_eq!(replay.1["id"], payment["id"]);
    let id = payment["id"].as_str().unwrap();

    script.step.store(1, Ordering::SeqCst);
    assert!(
        scan_finalized_once(&pool, &scanner, now, "http://localhost:3000")
            .await
            .is_err()
    );
    const GET_HEIGHT: &str = "SELECT last_height FROM scan_cursors WHERE network = 'base'";
    let height: i64 = match &pool {
        Pool::Postgres(pool) => sqlx::query_scalar(GET_HEIGHT).fetch_one(pool).await,
        Pool::Sqlite(pool) => sqlx::query_scalar(GET_HEIGHT).fetch_one(pool).await,
    }
    .unwrap();
    assert_eq!(height, 100);
    let (status, pending) = call(&app, "GET", &format!("/v1/payments/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(pending["status"], "PENDING");

    script.step.store(2, Ordering::SeqCst);
    scan_finalized_once(&pool, &scanner, now, "http://localhost:3000")
        .await
        .unwrap();
    scan_finalized_once(&pool, &scanner, now, "http://localhost:3000")
        .await
        .unwrap();
    let (_, done) = call(&app, "GET", &format!("/v1/payments/{id}"), None).await;
    assert_eq!(done["status"], "SUCCEEDED");
    const COUNT_SUCCESSES: &str = "SELECT count(*) FROM outbox_events WHERE event_type = 'payment.succeeded' AND aggregate_id = $1";
    let count: i64 = match &pool {
        Pool::Postgres(pool) => {
            sqlx::query_scalar(COUNT_SUCCESSES)
                .bind(id)
                .fetch_one(pool)
                .await
        }
        Pool::Sqlite(pool) => {
            sqlx::query_scalar(COUNT_SUCCESSES)
                .bind(id)
                .fetch_one(pool)
                .await
        }
    }
    .unwrap();
    assert_eq!(count, 1);
    server.abort();
}

#[tokio::test]
async fn checkout_locks_one_quote_and_worker_delivers_completion_without_a_buyer_read() {
    let (_container, pool) = postgres().await;
    sqlx::query("INSERT INTO merchants (id, name) VALUES ($1, 'Test store')")
        .bind(MERCHANT)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO api_keys (id, merchant_id, prefix, key_hash, scopes)
         VALUES ('key_checkout', $1, 'sk_test_checkout', $2,
         ARRAY['payments:read', 'payments:write', 'webhooks:read', 'webhooks:write'])",
    )
    .bind(MERCHANT)
    .bind(api_key_hash(KEY))
    .execute(&pool)
    .await
    .unwrap();

    let public_url = "http://localhost:3000";
    let app = router(
        ApiState::new("crabpay-api", pool.clone(), public_url, 900, AppEnv::Test).with_base(true),
    );
    let imported = call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(json!({
            "network": "base", "address": BASE_RECIPIENT,
        })),
    )
    .await;
    assert_eq!(imported.0, StatusCode::CREATED, "{}", imported.1);

    let now = Utc::now();
    let rpc_state = Arc::new(BaseRpc {
        step: AtomicUsize::new(0),
        timestamp: (now + TimeDelta::seconds(30)).timestamp().unsigned_abs(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let rpc = Router::new()
        .route("/", post(base_rpc))
        .with_state(rpc_state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, rpc).await.unwrap() });
    let scanner = EvmScanner::base(url).unwrap();
    scan_finalized_once(&pool.clone().into(), &scanner, now, public_url)
        .await
        .unwrap();

    let body = json!({
        "mode": "payment",
        "line_items": [
            {"quantity": 2, "price_data": {
                "currency": "usdc", "unit_amount": 40,
                "product_data": {"name": "Item", "description": "Delivered digitally"}
            }},
            {"quantity": 1, "price_data": {
                "currency": "usdc", "unit_amount": 20, "product_data": {"name": "Add-on"}
            }}
        ],
        "metadata": {"invoice": "internal-123"},
        "success_url": "https://example.com/paid?id={CHECKOUT_SESSION_ID}",
        "receiving_options": [{"network": "base", "asset": "USDC"}],
    });
    let create_path = "/v1/checkout/sessions";
    let (status, session) =
        checkout_call(&app, "POST", create_path, Some("checkout-1"), Some(&body)).await;
    assert_eq!(status, StatusCode::CREATED, "{session}");
    assert_eq!(session["amount_total"], 100);
    assert!(session["payment_id"].is_null());
    let (status, replay) =
        checkout_call(&app, "POST", create_path, Some("checkout-1"), Some(&body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["id"], session["id"]);
    let id = session["id"].as_str().unwrap();
    let token = session["url"].as_str().unwrap().rsplit('/').next().unwrap();
    let session_path = format!("{create_path}/{id}");
    assert_eq!(
        call_public(&app, &session_path).await.0,
        StatusCode::UNAUTHORIZED
    );
    let lines_path = format!("{session_path}/line_items");
    let (status, lines) = call(&app, "GET", &format!("{lines_path}?limit=1"), None).await;
    assert_eq!(status, StatusCode::OK, "{lines}");
    assert_eq!(lines["data"][0]["quantity"], 2);
    assert_eq!(
        lines["data"][0]["product_description"],
        "Delivered digitally"
    );
    assert_eq!(lines["has_more"], true);
    let cursor = lines["data"][0]["id"].as_str().unwrap();
    let (_, page_two) = call(
        &app,
        "GET",
        &format!("{lines_path}?starting_after={cursor}"),
        None,
    )
    .await;
    assert_eq!(page_two["data"][0]["description"], "Add-on");
    assert_eq!(page_two["has_more"], false);
    let (status, bad_cursor) = call(
        &app,
        "GET",
        &format!("{lines_path}?starting_after=not-owned"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_cursor["error"]["code"], "invalid_cursor");
    assert_eq!(
        call(&app, "GET", "/v1/checkout/sessions?status=open", None)
            .await
            .1["data"][0]["id"],
        id
    );
    let buyer_path = format!("/v1/payment_pages/{token}");
    let quote_path = format!("{buyer_path}/select");
    let (status, page) = call_public(&app, &buyer_path).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(page["quote"].is_null());
    assert!(page["success_url"].is_null());
    assert!(page.get("metadata").is_none());
    assert_eq!(
        page["items"][0]["product_description"],
        "Delivered digitally"
    );
    assert_eq!(page["receiving_options"][0]["network"], "base");
    let hosted = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/checkout/{token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(hosted.status(), StatusCode::OK);
    assert!(hosted.headers().contains_key("content-security-policy"));

    let pair = json!({"network": "base", "asset": "USDC"});
    let (first, second) = tokio::join!(
        checkout_call(&app, "POST", &quote_path, Some("pick-base"), Some(&pair)),
        checkout_call(&app, "POST", &quote_path, Some("pick-base"), Some(&pair)),
    );
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(second.0, StatusCode::OK, "{}", second.1);
    assert_eq!(first.1["quote"], second.1["quote"]);
    assert_eq!(first.1["quote"]["address"], BASE_RECIPIENT);
    assert_eq!(first.1["quote"]["amount_base_units"], "1000000");
    assert!(first.1["quote"]["explorer_url"].is_null());
    sqlx::query("INSERT INTO merchant_rates (merchant_id, currency, network, asset, mode, rate_num, rate_den) VALUES ($1, 'usdc', 'base', 'USDC', 'fixed', 2, 1)").bind(MERCHANT)
        .execute(&pool)
        .await
        .unwrap();
    let replay = checkout_call(&app, "POST", &quote_path, Some("pick-base"), Some(&pair)).await;
    assert_eq!(replay.1["quote"], first.1["quote"]);
    sqlx::query("DELETE FROM merchant_rates WHERE merchant_id = $1 AND currency = 'usdc' AND network = 'base' AND asset = 'USDC'").bind(MERCHANT)
        .execute(&pool)
        .await
        .unwrap();
    let stock: i64 =
        sqlx::query_scalar("SELECT count(*) FROM payment_addresses WHERE state = 'reserved'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stock, 1);

    let (hook_url, mut hits) = webhook_server().await;
    let (status, endpoint) = call(
        &app,
        "POST",
        "/v1/webhook-endpoints",
        Some(json!({"url": hook_url})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{endpoint}");
    let deposit_at = now + TimeDelta::seconds(40);
    let txid_path = format!("{buyer_path}/txid");
    let malformed = json!({"txid": "not-a-hash"});
    assert_eq!(
        checkout_call(&app, "POST", &txid_path, None, Some(&malformed))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let hash = json!({"txid": format!("0x{:064x}", 10)});
    let submitted = checkout_call(&app, "POST", &txid_path, None, Some(&hash)).await;
    assert_eq!(submitted.0, StatusCode::OK, "{}", submitted.1);
    assert_eq!(submitted.1["tx_check"], "pending");
    crabpay::payment::recovery::check_next(&pool.clone().into(), &scanner, deposit_at, public_url)
        .await
        .unwrap();
    let before_finality: (String, String) = sqlx::query_as(
        "SELECT c.state, p.status::text FROM checkout_tx_checks c
         JOIN checkout_sessions s ON s.id = c.session_id JOIN payments p ON p.id = s.payment_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(before_finality, ("pending".into(), "PENDING".into()));
    sqlx::query("UPDATE checkout_tx_checks SET next_attempt = now()")
        .execute(&pool)
        .await
        .unwrap();
    rpc_state.step.store(2, Ordering::SeqCst);
    crabpay::payment::recovery::check_next(&pool.clone().into(), &scanner, deposit_at, public_url)
        .await
        .unwrap();
    let verified: String = sqlx::query_scalar("SELECT state FROM checkout_tx_checks")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(verified, "verified");
    for _ in 0..2 {
        scan_finalized_once(&pool.clone().into(), &scanner, deposit_at, public_url)
            .await
            .unwrap();
    }
    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT payload FROM outbox_events WHERE aggregate_id = $1 AND event_type = 'checkout.session.completed'",
    ).bind(id).fetch_all(&pool).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["data"]["object"]["payment_status"], "paid");
    let explorer = format!("https://basescan.org/tx/0x{:064x}", 10);
    let mut settled_quote = first.1["quote"].clone();
    settled_quote["explorer_url"] = json!(explorer);
    assert_eq!(events[0]["data"]["object"]["quote"], settled_quote);
    let payment_events: Vec<(String, String)> = sqlx::query_as(
        "SELECT event_type, payload #>> '{data,status}' FROM outbox_events
         WHERE aggregate_id = (SELECT payment_id FROM checkout_sessions WHERE id = $1)
         ORDER BY event_type",
    )
    .bind(id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        payment_events,
        [
            ("payment.confirming".to_owned(), "CONFIRMING".to_owned()),
            ("payment.succeeded".to_owned(), "SUCCEEDED".to_owned()),
        ]
    );
    assert_eq!(
        events[0]["data"]["object"]["metadata"]["invoice"],
        "internal-123"
    );
    let event_id = events[0]["id"].as_str().unwrap();
    let (status, event) = call(&app, "GET", &format!("/v1/events/{event_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{event}");
    assert_eq!(event, events[0]);

    dispatch_once(&pool.clone().into(), AppEnv::Test, 12, deposit_at)
        .await
        .unwrap();
    let (signature, raw) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (signature, raw) = hits.recv().await.unwrap();
            if raw.contains(event_id) {
                break (signature, raw);
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&raw).unwrap(), events[0]);
    assert_eq!(
        signature,
        sign(
            endpoint["signing_secret"].as_str().unwrap(),
            deposit_at.timestamp(),
            &raw
        )
    );
    let (_, paid_page) = call_public(&app, &buyer_path).await;
    assert_eq!(paid_page["quote"], settled_quote);
    assert_eq!(
        paid_page["success_url"],
        format!("https://example.com/paid?id={id}")
    );

    let (status, unpaid) =
        checkout_call(&app, "POST", create_path, Some("checkout-2"), Some(&body)).await;
    assert_eq!(status, StatusCode::CREATED, "{unpaid}");
    let unpaid_id = unpaid["id"].as_str().unwrap();
    let other_address = BASE_LATE_RECIPIENT;
    let (status, address) = call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(json!({
            "network": "base", "address": other_address
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{address}");
    let unpaid_token = unpaid["url"].as_str().unwrap().rsplit('/').next().unwrap();
    let (status, unpaid_page) = checkout_call(
        &app,
        "POST",
        &format!("/v1/payment_pages/{unpaid_token}/select"),
        Some("pick-base"),
        Some(&pair),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unpaid_page}");
    assert_eq!(unpaid_page["quote"]["address"], other_address);
    let expiry_path = format!("{create_path}/{unpaid_id}/expire");
    let expire = || checkout_call(&app, "POST", &expiry_path, Some("expire"), None);
    let (expired, expiry_replay) = tokio::join!(expire(), expire());
    assert_eq!(expired.0, StatusCode::OK, "{}", expired.1);
    assert_eq!(expiry_replay, expired);
    assert_eq!(expired.1["status"], "expired");
    let expired_body = expired.1;
    let expiration_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox_events WHERE aggregate_id = $1 AND event_type = 'checkout.session.expired'",
    ).bind(unpaid_id).fetch_one(&pool).await.unwrap();
    assert_eq!(expiration_count, 1);
    let (payment_status, address_state): (String, String) = sqlx::query_as(
        "SELECT p.status::text, a.state::text FROM payments p
         JOIN payment_addresses a ON a.network = p.network AND a.address = p.receiving_address
         JOIN checkout_sessions s ON s.payment_id = p.id WHERE s.id = $1",
    )
    .bind(unpaid_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(payment_status, "EXPIRED");
    assert_eq!(address_state, "reserved");
    rpc_state.step.store(3, Ordering::SeqCst);
    scan_finalized_once(&pool.clone().into(), &scanner, deposit_at, public_url)
        .await
        .unwrap();
    let unpaid_path = format!("/v1/payment_pages/{unpaid_token}");
    let (_, late_page) = call_public(&app, &unpaid_path).await;
    assert_eq!(late_page["status"], "expired");
    assert_eq!(late_page["payment_status"], "unpaid");
    assert_eq!(late_page["settlement_status"], "REVIEW_REQUIRED");
    assert!(late_page["success_url"].is_null());
    let payment_id: String =
        sqlx::query_scalar("SELECT payment_id FROM checkout_sessions WHERE id = $1")
            .bind(unpaid_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let completed_before_approval: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox_events WHERE aggregate_id = $1 AND event_type = 'checkout.session.completed'",
    ).bind(unpaid_id).fetch_one(&pool).await.unwrap();
    assert_eq!(completed_before_approval, 0);
    let (status, invalid_expire) =
        checkout_call(&app, "POST", &expiry_path, Some("another-expire"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{invalid_expire}");
    let (status, approved) = call(
        &app,
        "POST",
        &format!("/v1/payments/{payment_id}/resolve"),
        Some(json!({"action": "approve", "reason": "Merchant confirmed late deposit"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["status"], "SUCCEEDED");
    let (_, resolved) = call_public(&app, &unpaid_path).await;
    assert_eq!(resolved["payment_status"], "paid");
    assert_eq!(
        resolved["success_url"],
        format!("https://example.com/paid?id={unpaid_id}")
    );
    assert_eq!(expire().await, (StatusCode::OK, expired_body));
    let decision: (String, String) =
        sqlx::query_as("SELECT reason, resolution FROM payment_reviews WHERE payment_id = $1")
            .bind(&payment_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        decision,
        ("transfer discovered after expiry".into(), "approved".into())
    );
    let (status, conflict) = checkout_call(
        &app,
        "POST",
        &format!("{session_path}/expire"),
        Some("expire"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["error"]["code"], "idempotency_conflict");

    let (_, unattended) =
        checkout_call(&app, "POST", create_path, Some("checkout-3"), Some(&body)).await;
    let unattended_id = unattended["id"].as_str().unwrap();
    for _ in 0..2 {
        crabpay::db::checkout::expire_unselected_sessions(
            &pool.clone().into(),
            now + TimeDelta::minutes(20),
            public_url,
        )
        .await
        .unwrap();
    }
    let expiry_event: Value = sqlx::query_scalar(
        "SELECT payload FROM outbox_events WHERE aggregate_id = $1 AND event_type = 'checkout.session.expired'",
    ).bind(unattended_id).fetch_one(&pool).await.unwrap();
    assert_eq!(expiry_event["data"]["object"]["status"], "expired");
    assert_eq!(expiry_event["data"]["object"]["payment_status"], "unpaid");
    server.abort();
}

async fn checkout_call(
    app: &Router,
    method: &str,
    uri: &str,
    key: Option<&str>,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if uri.starts_with("/v1/checkout/") {
        builder = builder.header("authorization", format!("Bearer {KEY}"));
    }
    if let Some(key) = key {
        builder = builder.header("idempotency-key", key);
    }
    let request = if let Some(body) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
    } else {
        builder.body(Body::empty())
    }
    .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

struct BaseRpc {
    step: AtomicUsize,
    timestamp: u64,
}

async fn base_rpc(
    State(rpc): State<Arc<BaseRpc>>,
    axum::Json(request): axum::Json<Value>,
) -> axum::Json<Value> {
    let step = rpc.step.load(Ordering::SeqCst);
    let block_hash = |height| format!("0x{height:064x}");
    let zero_hash = block_hash(0);
    let bloom = format!("0x{}", "00".repeat(256));
    let (recipient, log_height, transaction_number) = if step == 3 {
        (BASE_LATE_RECIPIENT, 102u64, 11u64)
    } else {
        (BASE_RECIPIENT, 101u64, 10u64)
    };
    let transaction = block_hash(transaction_number);
    let height_hex = format!("0x{log_height:x}");
    let log = json!({
        "address": BASE_CONTRACT,
        "topics": [
            "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef",
            format!("0x{:0>64}", &BASE_SENDER[2..]),
            format!("0x{:0>64}", &recipient[2..])
        ],
        "data": format!("0x{:064x}", 1_000_000),
        "blockHash": block_hash(log_height), "blockNumber": height_hex,
        "transactionHash": transaction, "transactionIndex": "0x0", "logIndex": "0x0", "removed": false
    });
    let result = match request["method"].as_str().unwrap() {
        "eth_chainId" => json!("0x2105"),
        "eth_getBlockByNumber" => {
            let tag = request["params"][0].as_str().unwrap();
            let height = match tag {
                "finalized" if step == 0 => 100,
                "finalized" => log_height,
                _ => u64::from_str_radix(&tag[2..], 16).unwrap(),
            };
            json!({
                "number": format!("0x{height:x}"), "hash": block_hash(height),
                "parentHash": block_hash(height - 1), "sha3Uncles": zero_hash,
                "transactionsRoot": zero_hash, "receiptsRoot": zero_hash, "stateRoot": zero_hash,
                "miner": BASE_SENDER, "logsBloom": bloom, "difficulty":"0x0", "gasLimit":"0x0",
                "gasUsed":"0x0", "timestamp":format!("0x{:x}", rpc.timestamp + height - 100),
                "extraData":"0x", "mixHash":zero_hash, "nonce":"0x0000000000000000",
                "uncles":[], "transactions":[]
            })
        }
        "eth_getLogs" => {
            let addresses = request["params"][0]["address"].as_array().unwrap();
            assert_eq!(addresses.len(), 2);
            assert!(addresses.contains(&json!(BASE_CONTRACT)));
            assert!(addresses.contains(&json!("0xfde4c96c8593536e31f229ea8f37b2ada2699bb2")));
            assert_eq!(request["params"][0]["fromBlock"], height_hex);
            json!([log])
        }
        "eth_getTransactionReceipt" => {
            json!({
                "type":"0x2", "status":if step == 1 {"0x0"} else {"0x1"},
                "cumulativeGasUsed":"0x1", "logsBloom":bloom, "logs":[log],
                "transactionHash":transaction,"transactionIndex":"0x0",
                "blockHash":block_hash(log_height),"blockNumber":height_hex,"gasUsed":"0x1",
                "effectiveGasPrice":"0x1","from":BASE_SENDER,"to":BASE_CONTRACT,"contractAddress":null
            })
        }
        other => panic!("unexpected RPC method {other}"),
    };
    axum::Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
}

#[tokio::test]
async fn scan_settles_once_and_webhook_does_not_roll_back() {
    let (_container, pool) = postgres().await;
    sqlx::query("INSERT INTO merchants (id, name) VALUES ($1, 'Test')")
        .bind(MERCHANT)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO api_keys (id, merchant_id, prefix, key_hash, scopes)
         VALUES ('key_life', $1, 'sk_test_life', $2, $3)",
    )
    .bind(MERCHANT)
    .bind(api_key_hash(KEY))
    .bind(vec![
        "payments:read".to_owned(),
        "payments:write".to_owned(),
        "webhooks:read".to_owned(),
        "webhooks:write".to_owned(),
    ])
    .execute(&pool)
    .await
    .unwrap();

    let app = router(ApiState::new(
        "crabpay-api",
        pool.clone(),
        "http://localhost:3000",
        900,
        AppEnv::Test,
    ));
    let address = tron_address(7);
    let imported = call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(json!({"network": "tron-nile", "address": address})),
    )
    .await;
    assert_eq!(imported.0, StatusCode::CREATED);
    let other = tron_address(8);
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/addresses/import",
            Some(json!({"network": "tron-nile", "address": other})),
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let created = call(
        &app,
        "POST",
        "/v1/payments",
        Some(payment_body("order-1", "1.000000", "life-1")),
    )
    .await;
    assert_eq!(created.0, StatusCode::CREATED);
    let payment_id = created.1["id"].as_str().unwrap().to_owned();
    let checkout_url = created.1["checkout_url"].as_str().unwrap().to_owned();
    let expired = call(
        &app,
        "POST",
        "/v1/payments",
        Some(payment_body("order-2", "2.000000", "life-2")),
    )
    .await;
    assert_eq!(expired.0, StatusCode::CREATED);
    let expired_id = expired.1["id"].as_str().unwrap().to_owned();
    sqlx::query("UPDATE payments SET expires_at = $2 WHERE id = $1")
        .bind(&expired_id)
        .bind(Utc::now() - TimeDelta::minutes(5))
        .execute(&pool)
        .await
        .unwrap();

    let transfer = ChainTransfer {
        network: Network::TronNile,
        tx_hash: TxHash::parse("aa11bb22cc33dd44ee55ff6677889900aa11bb22cc33dd44ee55ff6677889900")
            .unwrap(),
        event_index: 0,
        block_number: 10,
        block_timestamp: Utc::now(),
        token_contract: Some(TronAddress::parse(CONTRACT).unwrap().into()),
        from: TronAddress::parse(CONTRACT).unwrap().into(),
        to: TronAddress::parse(&address).unwrap().into(),
        amount: BaseUnits::new(1_000_000).unwrap(),
        success: true,
    };
    let scanner = FixtureScanner { transfer };
    let now = Utc::now();
    expire_unscanned_tron_payments(&pool.clone().into(), now, "http://localhost:3000")
        .await
        .unwrap();
    for _ in 0..2 {
        scan_finalized_once(&pool.clone().into(), &scanner, now, "http://localhost:3000")
            .await
            .unwrap();
    }

    let settled = call(&app, "GET", &format!("/v1/payments/{payment_id}"), None).await;
    assert_eq!(settled.0, StatusCode::OK);
    assert_eq!(settled.1["status"], "SUCCEEDED");
    let expired_body = call(&app, "GET", &format!("/v1/payments/{expired_id}"), None).await;
    assert_eq!(expired_body.1["status"], "EXPIRED");
    let listed = call(&app, "GET", "/v1/payments", None).await;
    assert_eq!(listed.0, StatusCode::OK);
    assert_eq!(listed.1["data"].as_array().unwrap().len(), 2);

    let token = checkout_url.rsplit('/').next().unwrap();
    let checkout = call_public(&app, &format!("/v1/checkout/sessions/{token}")).await;
    assert_eq!(checkout.0, StatusCode::OK);
    assert_eq!(checkout.1["status"], "SUCCEEDED");
    assert_eq!(checkout.1["address"], address);
    assert!(checkout.1.get("id").is_none());
    assert!(!checkout.1.to_string().contains(MERCHANT));

    scan_finalized_once(
        &pool.clone().into(),
        &scanner,
        Utc::now(),
        "http://localhost:3000",
    )
    .await
    .unwrap();
    let succeeded: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox_events WHERE aggregate_id = $1 AND event_type = 'payment.succeeded'",
    )
    .bind(&payment_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(succeeded, 1);

    let (hook_url, mut hits) = webhook_server().await;
    let endpoint = call(
        &app,
        "POST",
        "/v1/webhook-endpoints",
        Some(json!({"url": hook_url})),
    )
    .await;
    assert_eq!(endpoint.0, StatusCode::CREATED);
    let secret = endpoint.1["signing_secret"].as_str().unwrap().to_owned();
    call(
        &app,
        "POST",
        "/v1/webhook-endpoints",
        Some(json!({"url": "http://127.0.0.1:1/down"})),
    )
    .await;
    let sent_at = Utc::now();
    dispatch_once(&pool.clone().into(), AppEnv::Test, 12, sent_at)
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut matched = false;
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(Some((signature, body))) = tokio::time::timeout(remaining, hits.recv()).await else {
            break;
        };
        if !body.contains("payment.succeeded") {
            continue;
        }
        let timestamp: i64 = signature
            .split(',')
            .next()
            .unwrap()
            .trim_start_matches("t=")
            .parse()
            .unwrap();
        assert_eq!(signature, sign(&secret, timestamp, &body));
        matched = true;
        break;
    }
    assert!(matched);
    let still: String = sqlx::query_scalar("SELECT status FROM payments WHERE id = $1")
        .bind(&payment_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(still, "SUCCEEDED");
    let deliveries = call(&app, "GET", "/v1/webhook-deliveries", None).await;
    assert_eq!(deliveries.0, StatusCode::OK);
    assert!(deliveries.1.as_array().unwrap().len() >= 2);
}

struct FixtureScanner {
    transfer: ChainTransfer,
}

#[async_trait]
impl FinalizedScanner for FixtureScanner {
    fn network(&self) -> Network {
        self.transfer.network
    }

    fn range_limit(&self) -> u64 {
        10
    }

    async fn finalized_head(&self) -> Result<BlockCheckpoint, ChainError> {
        self.checkpoint(self.transfer.block_number).await
    }

    async fn checkpoint(&self, height: u64) -> Result<BlockCheckpoint, ChainError> {
        let transaction_height = self.transfer.block_number;
        assert!(height <= transaction_height);
        let timestamp = if height == transaction_height {
            self.transfer.block_timestamp
        } else {
            self.transfer.block_timestamp - TimeDelta::minutes(10)
        };
        Ok(BlockCheckpoint {
            height,
            hash: TxHash::parse(&tron_fixture_hash(height)).unwrap(),
            timestamp,
        })
    }

    async fn scan_finalized_range(
        &self,
        previous: &BlockCheckpoint,
        end: &BlockCheckpoint,
        filter: &dyn crabpay::chain::RecipientFilter,
    ) -> Result<Vec<FinalizedTransfer>, ChainError> {
        assert!(previous.height < self.transfer.block_number);
        assert_eq!(end.height, self.transfer.block_number);
        assert!(
            filter
                .matching(HashSet::from([self.transfer.to.as_str().to_owned()]))
                .await?
                .contains(self.transfer.to.as_str())
        );
        Ok(vec![FinalizedTransfer {
            asset: Asset::Usdt,
            transfer: self.transfer.clone(),
        }])
    }
}

#[tokio::test]
async fn tron_finalized_range_migrates_indexed_usdt_and_settles_native_trx() {
    let (_container, pool) = postgres().await;
    sqlx::query("INSERT INTO merchants (id, name) VALUES ($1, 'Test')")
        .bind(MERCHANT)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO api_keys (id, merchant_id, prefix, key_hash, scopes)
         VALUES ('key_tron', $1, 'sk_test_tron', $2, ARRAY['payments:read', 'payments:write', 'webhooks:write'])",
    )
    .bind(MERCHANT)
    .bind(api_key_hash(KEY))
    .execute(&pool)
    .await
    .unwrap();

    let state = ApiState::new(
        "crabpay-api",
        pool.clone(),
        "http://localhost:3000",
        900,
        AppEnv::Test,
    );
    let legacy_app = router(state.clone());
    let app = router(
        state
            .with_tron_scanner(Some(Network::TronNile))
            .with_tron_usdt_contract(Some(TronAddress::parse(CONTRACT).unwrap())),
    );
    for tag in 21..=26 {
        let address = tron_address(tag);
        let response = call(
            &app,
            "POST",
            "/v1/addresses/import",
            Some(json!({"network": "tron-nile", "address": address})),
        )
        .await;
        assert_eq!(response.0, StatusCode::CREATED);
    }

    let legacy = call(
        &legacy_app,
        "POST",
        "/v1/payments",
        Some(payment_body("legacy-usdt", "1", "unused")),
    )
    .await;
    assert_eq!(legacy.0, StatusCode::CREATED);
    assert_eq!(legacy.1["address"], tron_address(21));
    let old_id = legacy.1["id"].as_str().unwrap();
    sqlx::query("UPDATE payments SET status = 'CONFIRMING' WHERE id = $1")
        .bind(old_id)
        .execute(&pool)
        .await
        .unwrap();
    let millis = Utc::now().timestamp_millis() + 1_000;
    let deposit_time = chrono::DateTime::from_timestamp_millis(millis).unwrap();
    sqlx::query(
        "INSERT INTO chain_transfers (
           id, network, tx_hash, event_index, block_number, block_timestamp,
           token_contract, from_address, to_address, amount_base_units, success, payment_id
         ) VALUES ('legacy_candidate', 'tron-nile', $1, 0, 101, $2, $3, $4, $5, 1000000, true, $6)",
    )
    .bind(tron_fixture_hash(901))
    .bind(deposit_time)
    .bind(CONTRACT)
    .bind(tron_address(19))
    .bind(tron_address(21))
    .bind(old_id)
    .execute(&pool)
    .await
    .unwrap();

    let trx_body = |order: &str| {
        json!({
            "external_id":order, "network":"tron-nile", "asset":"TRX", "amount":"1"
        })
    };
    assert_eq!(
        call(&app, "POST", "/v1/payments", Some(trx_body("trx")))
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    let rpc = Arc::new(TronRpc {
        stage: AtomicUsize::new(0),
        millis,
    });
    let server = Router::new()
        .route("/walletsolidity/getnowblock", post(tron_head))
        .route("/walletsolidity/getblockbynum", post(tron_block))
        .route(
            "/walletsolidity/gettransactioninfobyblocknum",
            post(tron_receipts),
        )
        .with_state(rpc.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let server_task = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let scanner = TronScanner::new(
        url,
        None,
        Network::TronNile,
        TronAddress::parse(CONTRACT).unwrap(),
    )
    .unwrap();
    let public_url = "http://localhost:3000";
    scan_finalized_once(&pool.clone().into(), &scanner, Utc::now(), public_url)
        .await
        .unwrap();

    let checkout = json!({
        "mode": "payment",
        "line_items": [{"quantity": 1, "price_data": {
            "currency": "usdc", "unit_amount": 100, "product_data": {"name": "TRON checkout"}
        }}],
        "success_url": "https://example.com/paid",
        "receiving_options": [{"network": "tron-nile", "asset": "USDT"}],
    });
    let (status, session) = checkout_call(
        &app,
        "POST",
        "/v1/checkout/sessions",
        Some("nile-checkout"),
        Some(&checkout),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{session}");
    let session_id = session["id"].as_str().unwrap();
    let token = session["url"].as_str().unwrap().rsplit('/').next().unwrap();
    let (status, page) = checkout_call(
        &app,
        "POST",
        &format!("/v1/payment_pages/{token}/select"),
        Some("nile-usdt"),
        Some(&json!({"network": "tron-nile", "asset": "USDT"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["quote"]["address"], tron_address(22));
    assert_eq!(page["quote"]["amount_base_units"], "1000000");
    assert_eq!(page["quote"]["contract_address"], CONTRACT);
    let (_, session) = call(
        &app,
        "GET",
        &format!("/v1/checkout/sessions/{session_id}"),
        None,
    )
    .await;
    let mut payments = vec![session["payment_id"].as_str().unwrap().to_owned()];
    for order in ["trx", "failed-trx", "late-trx"] {
        let created = call(&app, "POST", "/v1/payments", Some(trx_body(order))).await;
        assert_eq!(
            created.0,
            StatusCode::CREATED,
            "order {order}: {}",
            created.1
        );
        payments.push(created.1["id"].as_str().unwrap().to_owned());
    }
    let invalid_legacy = call(
        &app,
        "POST",
        "/v1/payments",
        Some(payment_body("invalid-legacy", "1", "unused")),
    )
    .await;
    assert_eq!(invalid_legacy.0, StatusCode::CREATED);
    let invalid_id = invalid_legacy.1["id"].as_str().unwrap();
    sqlx::query("UPDATE payments SET status = 'CONFIRMING' WHERE id = $1")
        .bind(invalid_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO chain_transfers (
            id, network, tx_hash, event_index, block_number, block_timestamp,
            token_contract, from_address, to_address, amount_base_units, success, payment_id
         ) VALUES ('bad_legacy_candidate', 'tron-nile', $1, 0, 101, $2, $3, $4, $5, 1000000, true, $6)",
    )
    .bind(tron_fixture_hash(902)).bind(deposit_time).bind(CONTRACT).bind(tron_address(19))
    .bind(tron_address(26)).bind(invalid_id).execute(&pool).await.unwrap();

    let (hook_url, mut hook_messages) = webhook_server().await;
    let (status, endpoint) = call(
        &app,
        "POST",
        "/v1/webhook-endpoints",
        Some(json!({"url": hook_url})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let secret = endpoint["signing_secret"].as_str().unwrap();

    sqlx::query("UPDATE payments SET status = 'EXPIRED' WHERE id = $1")
        .bind(&payments[3])
        .execute(&pool)
        .await
        .unwrap();

    rpc.stage.store(1, Ordering::SeqCst);
    assert!(
        scan_finalized_once(&pool.clone().into(), &scanner, Utc::now(), public_url)
            .await
            .is_err()
    );
    let height: i64 =
        sqlx::query_scalar("SELECT last_height FROM scan_cursors WHERE network = 'tron-nile'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(height, 100);
    let old_status: String = sqlx::query_scalar("SELECT status::text FROM payments WHERE id = $1")
        .bind(old_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(old_status, "CONFIRMING");

    rpc.stage.store(2, Ordering::SeqCst);
    for _ in 0..2 {
        scan_finalized_once(&pool.clone().into(), &scanner, Utc::now(), public_url)
            .await
            .unwrap();
    }
    for (id, expected) in [(old_id, "SUCCEEDED"), (invalid_id, "REVIEW_REQUIRED")]
        .into_iter()
        .chain(payments.iter().map(String::as_str).zip([
            "SUCCEEDED",
            "SUCCEEDED",
            "PENDING",
            "REVIEW_REQUIRED",
        ]))
    {
        let (_, payment) = call(&app, "GET", &format!("/v1/payments/{id}"), None).await;
        assert_eq!(payment["status"], expected);
    }
    let (_, settled_session) = call(
        &app,
        "GET",
        &format!("/v1/checkout/sessions/{session_id}"),
        None,
    )
    .await;
    assert_eq!(settled_session["payment_status"], "paid");
    let results: Vec<(String, i64, Option<String>)> = sqlx::query_as(
        "SELECT position_kind, event_index, token_contract
         FROM chain_transfers WHERE tx_hash = $1 AND payment_id IS NOT NULL ORDER BY event_index",
    )
    .bind(tron_fixture_hash(901))
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        results,
        vec![
            ("log".into(), 1, Some(CONTRACT.into())),
            ("log".into(), 2, Some(CONTRACT.into()))
        ]
    );
    let succeeded: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM outbox_events WHERE event_type = 'payment.succeeded'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(succeeded, 3);
    dispatch_once(&pool.clone().into(), AppEnv::Test, 10, Utc::now())
        .await
        .unwrap();
    let mut succeeded_hooks = Vec::new();
    while let Ok((signature, body)) = hook_messages.try_recv() {
        let event: Value = serde_json::from_str(&body).unwrap();
        if event["type"] == "payment.succeeded" {
            let timestamp = signature
                .split(',')
                .next()
                .unwrap()
                .trim_start_matches("t=")
                .parse()
                .unwrap();
            assert_eq!(signature, sign(secret, timestamp, &body));
            succeeded_hooks.push(event["data"]["asset"].as_str().unwrap().to_owned());
        }
    }
    succeeded_hooks.sort();
    assert_eq!(succeeded_hooks, ["TRX", "USDT", "USDT"]);
    let (_, imported) = call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(json!({"network": "tron-nile", "address": tron_address(40)})),
    )
    .await;
    assert_eq!(imported["state"], "available");
    sqlx::query(
        "INSERT INTO merchant_rates (merchant_id, currency, network, asset, mode)
                 VALUES ($1, 'usd', 'tron-nile', 'TRX', 'automatic')",
    )
    .bind(MERCHANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO market_rates VALUES ('usd', 'TRX', 8, 1, now())")
        .execute(&pool)
        .await
        .unwrap();
    let mut native = checkout;
    native["line_items"][0]["price_data"]["currency"] = json!("usd");
    native["receiving_options"][0]["asset"] = json!("TRX");
    let (status, session) = checkout_call(
        &app,
        "POST",
        "/v1/checkout/sessions",
        Some("trx-market"),
        Some(&native),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{session}");
    let token = session["url"].as_str().unwrap().rsplit('/').next().unwrap();
    let (status, page) = checkout_call(
        &app,
        "POST",
        &format!("/v1/payment_pages/{token}/select"),
        Some("nile-trx"),
        Some(&json!({"network": "tron-nile", "asset": "TRX"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["quote"]["amount_base_units"], "8000000");
    assert_eq!(page["quote"]["rate_source"], "coingecko");
    assert!(page["quote"]["contract_address"].is_null());
    server_task.abort();
}

struct TronRpc {
    stage: AtomicUsize,
    millis: i64,
}

async fn tron_head(State(rpc): State<Arc<TronRpc>>) -> axum::Json<Value> {
    let height = if rpc.stage.load(Ordering::SeqCst) == 0 {
        100
    } else {
        101
    };
    axum::Json(tron_block_response(height, rpc.millis))
}

async fn tron_block(
    State(rpc): State<Arc<TronRpc>>,
    axum::Json(body): axum::Json<Value>,
) -> axum::Json<Value> {
    axum::Json(tron_block_response(
        body["num"].as_u64().unwrap(),
        rpc.millis,
    ))
}

fn tron_block_response(height: u64, millis: i64) -> Value {
    let (hash, timestamp) = if height == 0 {
        (
            "0000000000000000d698d4192c56cb6be724a558448e2684802de4d6cd8690dc".to_owned(),
            0,
        )
    } else {
        (
            tron_fixture_hash(height),
            if height == 101 {
                millis
            } else {
                millis - 10_000
            },
        )
    };
    let mut block = json!({
        "blockID": hash,
        "block_header":{"raw_data":{"number":height,"timestamp":timestamp, "parentHash":tron_fixture_hash(height.saturating_sub(1))}}
    });
    if height == 101 {
        let mut txs = vec![json!({
            "txID": tron_fixture_hash(901),
            "raw_data":{"contract":[{"type":"TriggerSmartContract","parameter":{"value":{}}}]},
            "ret":[{"contractRet":"SUCCESS"}]
        })];
        txs.extend((23u8..=25).map(|tag| json!({
            "txID": tron_fixture_hash(900 + u64::from(tag)),
            "raw_data":{"contract":[{"type":"TransferContract","parameter":{"value":{
                "to_address":tron_address(tag), "owner_address":tron_address(19), "amount":1000000
            }}}]},
            "ret":[{"contractRet": "SUCCESS"}]
        })));
        block["transactions"] = json!(txs);
    }
    block
}

async fn tron_receipts(State(rpc): State<Arc<TronRpc>>) -> axum::Json<Value> {
    let contract: tronvia::primitives::Address = CONTRACT.parse().unwrap();
    let topic = |tag| format!("{:0>64}", alloy::primitives::hex::encode([tag; 20]));
    let log = |tag| {
        json!({
            "address": &contract.to_hex()[2..],
            "topics": [
                "ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef",
                topic(19), topic(tag)
            ],
            "data": format!("{:064x}", 1_000_000)
        })
    };
    let mut receipts = vec![json!({
        "id": tron_fixture_hash(901), "blockNumber": 101, "blockTimeStamp":rpc.millis,
        "receipt":{"result":"SUCCESS"}, "log":[log(99), log(21), log(22)]
    })];
    receipts.extend((23u8..=25).map(|tag| json!({
        "id": tron_fixture_hash(900 + u64::from(tag)), "blockNumber":101, "blockTimeStamp":rpc.millis,
        "result": if tag == 24 {"FAILED"} else {"SUCCESS"}, "receipt":{}
    })));
    if rpc.stage.load(Ordering::SeqCst) == 1 {
        receipts.pop();
    }
    axum::Json(json!(receipts))
}

fn tron_fixture_hash(value: u64) -> String {
    format!("{value:064x}")
}

async fn webhook_server() -> (String, mpsc::Receiver<(String, String)>) {
    let (tx, rx) = mpsc::channel(32);
    let app = Router::new().route("/hook", post(receive)).with_state(tx);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://127.0.0.1:{port}/hook"), rx)
}

async fn receive(
    State(tx): State<mpsc::Sender<(String, String)>>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let signature = headers
        .get("crabpay-signature")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let _ = tx
        .send((signature, String::from_utf8_lossy(&body).into_owned()))
        .await;
    StatusCode::OK
}

async fn postgres() -> (testcontainers::ContainerAsync<GenericImage>, sqlx::PgPool) {
    let container = GenericImage::new("postgres", "16-alpine")
        .with_exposed_port(5432.tcp())
        .with_wait_for(WaitFor::log(
            LogWaitStrategy::stdout_or_stderr("database system is ready to accept connections")
                .with_times(2),
        ))
        .with_env_var("POSTGRES_USER", "gateway")
        .with_env_var("POSTGRES_PASSWORD", "gateway")
        .with_env_var("POSTGRES_DB", "gateway")
        .start()
        .await
        .expect("start postgres");
    let port = container
        .get_host_port_ipv4(5432.tcp())
        .await
        .expect("port");
    let url = format!("postgres://gateway:gateway@127.0.0.1:{port}/gateway?sslmode=disable");
    let pool = connect_and_migrate(&url).await.expect("migrate");
    (container, pool)
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {KEY}"));
    if method == "POST"
        && uri == "/v1/payments"
        && let Some(body) = &body
    {
        builder = builder.header(
            "idempotency-key",
            body["external_id"].as_str().unwrap_or("key"),
        );
    }
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn call_public(app: &Router, uri: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn payment_body(external_id: &str, amount: &str, _key: &str) -> Value {
    json!({
        "external_id": external_id,
        "network": "tron-nile",
        "asset": "USDT",
        "amount": amount,
        "expires_in_seconds": 900
    })
}

fn tron_address(tag: u8) -> String {
    let mut payload = vec![0x41];
    payload.extend(std::iter::repeat_n(tag, 20));
    bs58::encode(&payload).with_check().into_string()
}
