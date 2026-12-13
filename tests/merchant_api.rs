use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use crabpay::api::{ApiState, api_key_hash, provision_dev_api_key, router};
use crabpay::config::AppEnv;
use crabpay::db::connect_and_migrate;
use crabpay::payment::MerchantId;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use testcontainers::{
    GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor, wait::LogWaitStrategy},
    runners::AsyncRunner,
};
use tokio::time::timeout;
use tower::ServiceExt;

const MERCHANT: &str = "mch_01D39ZY06FGSCTVN4T2V9PKHFZ";
const OTHER: &str = "mch_01D39ZY06FGSCTVN4T2V9PKHFY";
const WRITE_KEY: &str = "sk_test_payments_write_key";
const READ_KEY: &str = "sk_test_payments_read_only";

#[tokio::test]
async fn merchant_imports_an_address_and_creates_a_payment() {
    let (_container, pool) = postgres().await;
    let pg_hash: String =
        sqlx::query_scalar("SELECT encode(sha256(convert_to($1, 'UTF8')), 'hex')")
            .bind(WRITE_KEY)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(pg_hash, api_key_hash(WRITE_KEY));

    sqlx::query("INSERT INTO merchants (id, name) VALUES ($1, 'Test'), ($2, 'Other')")
        .bind(MERCHANT)
        .bind(OTHER)
        .execute(&pool)
        .await
        .unwrap();
    insert_key(
        &pool,
        "key_writer",
        MERCHANT,
        WRITE_KEY,
        &["payments:read", "payments:write"],
    )
    .await;
    insert_key(&pool, "key_reader", MERCHANT, READ_KEY, &["payments:read"]).await;
    insert_key(
        &pool,
        "key_other",
        OTHER,
        "sk_test_other_merchant_key",
        &["payments:read", "payments:write"],
    )
    .await;
    assert!(MerchantId::parse(MERCHANT).is_ok());

    let app = router(ApiState::new(
        "crabpay-api",
        pool.clone(),
        "http://localhost:3000/",
        900,
        crabpay::config::AppEnv::Test,
    ));

    let unauthorized = call(
        &app,
        "POST",
        "/v1/addresses/import",
        None,
        None,
        import_body(1),
    )
    .await;
    assert_eq!(unauthorized.0, StatusCode::UNAUTHORIZED);

    let imported = call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(WRITE_KEY),
        None,
        import_body(1),
    )
    .await;
    assert_eq!(imported.0, StatusCode::CREATED);
    assert_eq!(imported.1["state"], "available");
    let duplicate = call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(WRITE_KEY),
        None,
        import_body(1),
    )
    .await;
    assert_eq!(duplicate.0, StatusCode::CONFLICT);
    assert_eq!(duplicate.1["error"]["code"], "address_exists");

    let missing_key = call(
        &app,
        "POST",
        "/v1/payments",
        Some(WRITE_KEY),
        None,
        payment_body("order-10027", "10.500000"),
    )
    .await;
    assert_eq!(missing_key.0, StatusCode::BAD_REQUEST);
    assert_eq!(missing_key.1["error"]["code"], "idempotency_key_required");

    let production = router(ApiState::new(
        "crabpay-api",
        pool.clone(),
        "http://localhost:3000",
        900,
        AppEnv::Production,
    ));
    let unavailable = call(
        &production,
        "POST",
        "/v1/payments",
        Some(WRITE_KEY),
        Some("order-10027"),
        payment_body("order-10027", "10.500000"),
    )
    .await;
    assert_eq!(unavailable.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(unavailable.1["error"]["code"], "network_unavailable");

    let create = || {
        call(
            &app,
            "POST",
            "/v1/payments",
            Some(WRITE_KEY),
            Some("order-10027"),
            payment_body("order-10027", "10.500000"),
        )
    };
    let (first_attempt, second_attempt) = tokio::join!(create(), create());
    let (created, concurrent_replay) = if first_attempt.0 == StatusCode::CREATED {
        (first_attempt, second_attempt)
    } else {
        (second_attempt, first_attempt)
    };
    assert_eq!(
        concurrent_replay.0,
        StatusCode::OK,
        "{}",
        concurrent_replay.1
    );
    assert_eq!(concurrent_replay.1, created.1);
    assert_eq!(created.0, StatusCode::CREATED);
    assert_eq!(created.1["status"], "PENDING");
    assert_eq!(created.1["amount"], "10.500000");
    assert_eq!(created.1["amount_base_units"], "10500000");
    assert_eq!(created.1["address"], imported.1["address"]);
    assert!(
        created.1["checkout_url"]
            .as_str()
            .unwrap()
            .starts_with("http://localhost:3000/checkout/cs_")
    );
    let payment_id = created.1["id"].as_str().unwrap().to_owned();

    let replay = call(
        &app,
        "POST",
        "/v1/payments",
        Some(WRITE_KEY),
        Some("order-10027"),
        payment_body("order-10027", "10.500000"),
    )
    .await;
    assert_eq!(replay.0, StatusCode::OK);
    assert_eq!(replay.1["id"], payment_id);

    let conflict = call(
        &app,
        "POST",
        "/v1/payments",
        Some(WRITE_KEY),
        Some("order-10027"),
        payment_body("order-10027", "11.000000"),
    )
    .await;
    assert_eq!(conflict.0, StatusCode::CONFLICT);
    assert_eq!(conflict.1["error"]["code"], "idempotency_conflict");

    let external = call(
        &app,
        "POST",
        "/v1/payments",
        Some(WRITE_KEY),
        Some("other-key"),
        payment_body("order-10027", "10.500000"),
    )
    .await;
    assert_eq!(external.0, StatusCode::CONFLICT);
    assert_eq!(external.1["error"]["code"], "external_id_conflict");

    let fetched = call(
        &app,
        "GET",
        &format!("/v1/payments/{payment_id}"),
        Some(READ_KEY),
        None,
        None,
    )
    .await;
    assert_eq!(fetched.0, StatusCode::OK);
    assert_eq!(fetched.1["id"], payment_id);

    let hidden = call(
        &app,
        "GET",
        &format!("/v1/payments/{payment_id}"),
        Some("sk_test_other_merchant_key"),
        None,
        None,
    )
    .await;
    assert_eq!(hidden.0, StatusCode::NOT_FOUND);

    let forbidden = call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(READ_KEY),
        None,
        import_body(4),
    )
    .await;
    assert_eq!(forbidden.0, StatusCode::FORBIDDEN);

    call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(WRITE_KEY),
        None,
        import_body(2),
    )
    .await;
    call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(WRITE_KEY),
        None,
        import_body(3),
    )
    .await;

    let left = app.clone();
    let right = app.clone();
    let (first, second) = tokio::join!(
        call(
            &left,
            "POST",
            "/v1/payments",
            Some(WRITE_KEY),
            Some("left"),
            payment_body("order-left", "1.000000")
        ),
        call(
            &right,
            "POST",
            "/v1/payments",
            Some(WRITE_KEY),
            Some("right"),
            payment_body("order-right", "2.000000")
        ),
    );
    assert_eq!(first.0, StatusCode::CREATED);
    assert_eq!(second.0, StatusCode::CREATED);
    assert_ne!(first.1["id"], second.1["id"]);
    assert_ne!(first.1["address"], second.1["address"]);

    let empty = call(
        &app,
        "POST",
        "/v1/payments",
        Some(WRITE_KEY),
        Some("order-empty"),
        payment_body("order-empty", "1.000000"),
    )
    .await;
    assert_eq!(empty.0, StatusCode::CONFLICT);
    assert_eq!(empty.1["error"]["code"], "address_pool_empty");

    let dev_key = "sk_test_change_me_local_only";
    provision_dev_api_key(&pool.clone().into(), AppEnv::Development, Some(dev_key))
        .await
        .unwrap();
    provision_dev_api_key(&pool.clone().into(), AppEnv::Development, Some(dev_key))
        .await
        .unwrap();
    provision_dev_api_key(
        &pool.clone().into(),
        AppEnv::Production,
        Some("sk_test_production_ignored"),
    )
    .await
    .unwrap();
    let dev_import = call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some(dev_key),
        None,
        import_body(9),
    )
    .await;
    assert_eq!(dev_import.0, StatusCode::CREATED);
    let ignored = call(
        &app,
        "POST",
        "/v1/addresses/import",
        Some("sk_test_production_ignored"),
        None,
        import_body(8),
    )
    .await;
    assert_eq!(ignored.0, StatusCode::UNAUTHORIZED);

    let addresses = call(&app, "GET", "/v1/addresses", Some(READ_KEY), None, None).await;
    assert_eq!(addresses.0, StatusCode::OK);
    let address_rows = addresses.1.as_array().unwrap();
    assert!(address_rows.len() >= 3);
    assert!(address_rows.iter().any(|row| row["state"] == "reserved"));

    let review_id = first.1["id"].as_str().unwrap();
    let too_early = call(
        &app,
        "POST",
        &format!("/v1/payments/{review_id}/resolve"),
        Some(WRITE_KEY),
        None,
        Some(json!({"action": "approve"})),
    )
    .await;
    assert_eq!(too_early.0, StatusCode::CONFLICT);
    assert_eq!(too_early.1["error"]["code"], "invalid_status");

    sqlx::query("UPDATE payments SET status = 'REVIEW_REQUIRED' WHERE id = $1")
        .bind(review_id)
        .execute(&pool)
        .await
        .unwrap();
    let reader_resolve = call(
        &app,
        "POST",
        &format!("/v1/payments/{review_id}/resolve"),
        Some(READ_KEY),
        None,
        Some(json!({"action": "approve"})),
    )
    .await;
    assert_eq!(reader_resolve.0, StatusCode::FORBIDDEN);
    let approved = call(
        &app,
        "POST",
        &format!("/v1/payments/{review_id}/resolve"),
        Some(WRITE_KEY),
        None,
        Some(json!({"action": "approve", "reason": "  Confirmed by merchant  "})),
    )
    .await;
    assert_eq!(approved.0, StatusCode::OK);
    assert_eq!(approved.1["status"], "SUCCEEDED");
    let audit_reason: Option<String> =
        sqlx::query_scalar("SELECT review_resolution_reason FROM payments WHERE id = $1")
            .bind(review_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(audit_reason.as_deref(), Some("Confirmed by merchant"));
    let filtered = call(
        &app,
        "GET",
        "/v1/payments?network=tron-nile&asset=USDT&status=SUCCEEDED&limit=1",
        Some(READ_KEY),
        None,
        None,
    )
    .await;
    assert_eq!(filtered.0, StatusCode::OK, "{}", filtered.1);
    assert_eq!(filtered.1["data"][0]["id"], review_id);
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/v1/payments?status=PENDING&starting_after={review_id}"),
            Some(READ_KEY),
            None,
            None
        )
        .await
        .1["error"]["code"],
        "invalid_cursor"
    );
    let succeeded_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox_events WHERE aggregate_id = $1 AND event_type = 'payment.succeeded'",
    )
    .bind(review_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(succeeded_events, 1);
    let used: String = sqlx::query_scalar(
        "SELECT a.state FROM payment_addresses a JOIN payments p
             ON a.network = p.network AND a.address = p.receiving_address WHERE p.id = $1",
    )
    .bind(review_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(used, "used");

    let close_id = second.1["id"].as_str().unwrap();
    sqlx::query("UPDATE payments SET status = 'REVIEW_REQUIRED' WHERE id = $1")
        .bind(close_id)
        .execute(&pool)
        .await
        .unwrap();
    let closed = call(
        &app,
        "POST",
        &format!("/v1/payments/{close_id}/resolve"),
        Some(WRITE_KEY),
        None,
        Some(json!({"action": "close"})),
    )
    .await;
    assert_eq!(closed.0, StatusCode::OK);
    assert_eq!(closed.1["status"], "CLOSED");
    let again = call(
        &app,
        "POST",
        &format!("/v1/payments/{close_id}/resolve"),
        Some(WRITE_KEY),
        None,
        Some(json!({"action": "approve"})),
    )
    .await;
    assert_eq!(again.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn bulk_address_import_is_atomic_and_idempotent() {
    let (_container, pool) = postgres().await;
    sqlx::query("INSERT INTO merchants (id, name) VALUES ($1, 'Bulk'), ($2, 'Other')")
        .bind(MERCHANT)
        .bind(OTHER)
        .execute(&pool)
        .await
        .unwrap();
    insert_key(
        &pool,
        "key_bulk",
        MERCHANT,
        WRITE_KEY,
        &["payments:read", "payments:write"],
    )
    .await;
    insert_key(
        &pool,
        "key_other",
        OTHER,
        READ_KEY,
        &["payments:read", "payments:write"],
    )
    .await;

    let app = router(ApiState::new(
        "crabpay-api",
        pool,
        "http://localhost:3000",
        900,
        AppEnv::Test,
    ));
    let path = "/v1/addresses/bulk_import";
    let first = "0xabcdef0123456789abcdef0123456789abcdef01";
    let second = "0x2222222222222222222222222222222222222222";
    let third = "0x3333333333333333333333333333333333333333";
    let request = |addresses: &[&str]| Some(json!({"network": "base", "addresses": addresses}));
    let uppercase = first.to_ascii_uppercase();
    let (left, right) = tokio::join!(
        call(
            &app,
            "POST",
            path,
            Some(WRITE_KEY),
            Some("batch"),
            request(&[first, second])
        ),
        call(
            &app,
            "POST",
            path,
            Some(WRITE_KEY),
            Some("batch"),
            request(&[&uppercase, second])
        ),
    );
    assert!(
        matches!(
            (left.0, right.0),
            (StatusCode::CREATED, StatusCode::OK) | (StatusCode::OK, StatusCode::CREATED)
        ),
        "left={left:?}, right={right:?}"
    );
    assert_eq!(left.1, right.1);
    assert_eq!(left.1["data"][0]["address"], first);
    assert_eq!(left.1["imported_count"], 2);
    let changed = call(
        &app,
        "POST",
        path,
        Some(WRITE_KEY),
        Some("batch"),
        request(&[third]),
    )
    .await;
    assert_eq!(changed.0, StatusCode::CONFLICT);
    assert_eq!(changed.1["error"]["code"], "idempotency_conflict");

    let invalid = call(
        &app,
        "POST",
        path,
        Some(READ_KEY),
        Some("batch"),
        request(&[third, "bad"]),
    )
    .await;
    assert_eq!(invalid.0, StatusCode::BAD_REQUEST);
    assert_eq!(invalid.1["error"]["param"], "addresses[1]");
    let existing = call(
        &app,
        "POST",
        path,
        Some(READ_KEY),
        Some("batch"),
        request(&[third, first]),
    )
    .await;
    assert_eq!(existing.0, StatusCode::CONFLICT);
    assert_eq!(existing.1["error"]["param"], "addresses[1]");
    let retry = call(
        &app,
        "POST",
        path,
        Some(READ_KEY),
        Some("batch"),
        request(&[third]),
    )
    .await;
    assert_eq!(retry.0, StatusCode::CREATED, "{}", retry.1);

    let listed = call(
        &app,
        "GET",
        "/v1/addresses?network=base&state=available",
        Some(READ_KEY),
        None,
        None,
    )
    .await;
    assert_eq!(listed.0, StatusCode::OK);
    assert_eq!(listed.1.as_array().unwrap().len(), 1);
    assert_eq!(listed.1[0]["address"], third);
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
        .expect("postgres port");
    let url = format!("postgres://gateway:gateway@127.0.0.1:{port}/gateway?sslmode=disable");
    let pool = connect_and_migrate(&url).await.expect("migrate");
    (container, pool)
}

async fn insert_key(pool: &sqlx::PgPool, id: &str, merchant: &str, raw: &str, scopes: &[&str]) {
    let scopes: Vec<String> = scopes.iter().map(|scope| (*scope).to_owned()).collect();
    sqlx::query(
        "INSERT INTO api_keys (id, merchant_id, prefix, key_hash, scopes)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(merchant)
    .bind(&raw[..12])
    .bind(api_key_hash(raw))
    .bind(scopes)
    .execute(pool)
    .await
    .unwrap();
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    key: Option<&str>,
    idempotency: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(key) = key {
        builder = builder.header("authorization", format!("Bearer {key}"));
    }
    if let Some(idempotency) = idempotency {
        builder = builder.header("idempotency-key", idempotency);
    }
    let request = if let Some(body) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let response = timeout(Duration::from_secs(5), app.clone().oneshot(request))
        .await
        .expect("request timed out")
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

fn import_body(tag: u8) -> Option<Value> {
    Some(json!({
        "network": "tron-nile",
        "address": tron_address(tag),
    }))
}

fn payment_body(external_id: &str, amount: &str) -> Option<Value> {
    Some(json!({
        "external_id": external_id,
        "network": "tron-nile",
        "asset": "USDT",
        "amount": amount,
        "expires_in_seconds": 900,
        "success_url": "https://merchant.example/orders/10027"
    }))
}

fn tron_address(tag: u8) -> String {
    let mut payload = vec![0x41];
    payload.extend(std::iter::repeat_n(tag, 20));
    bs58::encode(&payload).with_check().into_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_concurrent_creation_reserves_unique_addresses() {
    sqlite_creation_run(32, 32).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "local in-process throughput benchmark"]
async fn sqlite_creation_benchmark() {
    for concurrency in [1, 8, 32, 100] {
        sqlite_creation_run(concurrency, 2000).await;
    }
}

async fn sqlite_creation_run(concurrency: usize, total: usize) {
    use crabpay::db::{Pool, open};
    use std::time::Instant;
    let dir = tempfile::tempdir().unwrap();
    let pool = open(&format!("sqlite://{}/bench.db", dir.path().display()))
        .await
        .unwrap();
    provision_dev_api_key(&pool, AppEnv::Test, Some(WRITE_KEY))
        .await
        .unwrap();
    let Pool::Sqlite(db) = &pool else {
        unreachable!()
    };
    let mut tx = db.begin().await.unwrap();
    for i in 1..=total {
        let mut bytes = vec![0x41; 13];
        bytes.extend_from_slice(&(i as u64).to_be_bytes());
        sqlx::query(
            "INSERT INTO payment_addresses(id,merchant_id,network,address,state)
            SELECT $1,id,'tron-nile',$2,'available' FROM merchants",
        )
        .bind(format!("{i:08}"))
        .bind(bs58::encode(bytes).with_check().into_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let app = router(ApiState::new(
        "crabpay-api",
        pool,
        "http://localhost:3000",
        900,
        AppEnv::Test,
    ));
    let mut tasks = tokio::task::JoinSet::new();
    let start = Instant::now();
    let mut latencies = Vec::new();
    let mut addresses = std::collections::HashSet::new();
    let mut next = 0;
    while latencies.len() < total {
        while next < total && tasks.len() < concurrency {
            let app = app.clone();
            let key = format!("order-{next}");
            next += 1;
            tasks.spawn(async move {
                let started = Instant::now();
                let (status, body) = call(
                    &app,
                    "POST",
                    "/v1/payments",
                    Some(WRITE_KEY),
                    Some(&key),
                    payment_body(&key, "1"),
                )
                .await;
                assert_eq!(status, StatusCode::CREATED, "{body}");
                if key == "order-0" && total == 32 {
                    let token = body["checkout_url"]
                        .as_str()
                        .unwrap()
                        .rsplit('/')
                        .next()
                        .unwrap();
                    let (code, page) = call(
                        &app,
                        "GET",
                        &format!("/v1/payment_pages/{token}"),
                        None,
                        None,
                        None,
                    )
                    .await;
                    assert_eq!(code, StatusCode::OK, "{page}");
                    assert_eq!(page["quote"]["address"], body["address"]);
                    assert_eq!(page["quote"]["amount"], "1.000000");
                    assert!(page["server_time"].is_i64());
                    assert!(page["created"].is_i64());
                    assert!(page["receipt"].is_null());
                    assert!(page["success_url"].is_null());
                    assert!(page.get("merchant_id").is_none());
                }
                (
                    started.elapsed(),
                    body["address"].as_str().unwrap().to_string(),
                )
            });
        }
        let (latency, address) = tasks.join_next().await.unwrap().unwrap();
        assert!(addresses.insert(address));
        latencies.push(latency);
    }
    let elapsed = start.elapsed();
    latencies.sort_unstable();
    println!(
        "concurrency={concurrency} total={total} orders/s={:.0} p95={:?}",
        total as f64 / elapsed.as_secs_f64(),
        latencies[total * 95 / 100]
    );
    let replay = call(
        &app,
        "POST",
        "/v1/payments",
        Some(WRITE_KEY),
        Some("order-0"),
        payment_body("order-0", "1"),
    )
    .await;
    assert_eq!(replay.0, StatusCode::OK, "{}", replay.1);
    assert!(addresses.contains(replay.1["address"].as_str().unwrap()));
}
