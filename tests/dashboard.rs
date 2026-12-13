use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::{Router, routing::post};
use chrono::Utc;
use crabpay::api::{ApiState, router};
use crabpay::config::AppEnv;
use crabpay::db::{Pool, connect_and_migrate, open, verify_deployment_mode};
use crabpay::payment::demo::process_demo_simulations;
use crabpay::webhook::dispatch_once;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use testcontainers::{
    GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor, wait::LogWaitStrategy},
    runners::AsyncRunner,
};
use tower::ServiceExt;

const LOGIN: &str = "/dashboard/v1/session";
const REGISTER: &str = "/dashboard/v1/merchants";
const KEY_PATH: &str = "/dashboard/v1/api_keys";
const PASSWORD: &str = "local integration password";
static AUTH_TEST_WORK: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

#[tokio::test]
async fn session_csrf_key_rotation_and_webhook_replay() {
    let (_container, pool) = postgres().await;
    verify_sessions_and_webhooks(pool.into()).await;
}

#[tokio::test]
async fn sqlite_sessions_key_rotation_and_webhook_replay() {
    let directory = tempfile::tempdir().unwrap();
    let pool = open(&format!(
        "sqlite://{}/crabpay.db",
        directory.path().display()
    ))
    .await
    .unwrap();
    verify_sessions_and_webhooks(pool).await;
}

#[tokio::test]
async fn sqlite_sessions_enforce_csrf_and_key_isolation() {
    let directory = tempfile::tempdir().unwrap();
    let pool = open(&format!(
        "sqlite://{}/sessions.db",
        directory.path().display()
    ))
    .await
    .unwrap();
    let _ = verify_authentication(pool).await;
}

#[tokio::test]
async fn sqlite_delivery_filters_and_replay_without_dispatch() {
    let folder = tempfile::tempdir().unwrap();
    let pool = open(&format!("sqlite://{}/delivery.db", folder.path().display()))
        .await
        .unwrap();
    let app = app(&pool, AppEnv::Test);
    let merchant = register_and_login(&app, "delivery@example.test").await;
    let other = register_and_login(&app, "other-delivery@example.test").await;
    execute_fixture(&pool, "INSERT INTO webhook_endpoints(id,merchant_id,url,signing_secret) VALUES ('we_target',$1,'https://example.test/hook','test-only')",&merchant.merchant).await;
    execute_fixture(&pool, "INSERT INTO outbox_events(id,merchant_id,aggregate_type,aggregate_id,event_type,payload) VALUES ('evt_check',$1,'payment','pay_target','payment.succeeded','{}')",&merchant.merchant).await;
    execute_fixture(&pool, "INSERT INTO webhook_deliveries(id,outbox_event_id,endpoint_id,last_error) VALUES ('wd_check','evt_check',$1,'timeout')","we_target").await;
    let path =
        "/dashboard/v1/webhook-deliveries?event_id=evt_check&endpoint_id=we_target&status=failed";
    let failed = merchant.call(&app, "GET", path, None).await;
    assert_eq!(failed.2[0]["last_error"], "timeout");
    assert_eq!(other.call(&app, "GET", path, None).await.2, json!([]));
    let filtered = merchant
        .call(
            &app,
            "GET",
            "/dashboard/v1/delivery_page?status=failed&from=2020-01-01&to=2099-01-01",
            None,
        )
        .await;
    assert_eq!(filtered.2["data"][0]["id"], "wd_check");
    assert_eq!(filtered.2["has_more"], false);
    for query in ["page=2", "to=2020-01-01", "from=2099-01-01"] {
        let result = merchant
            .call(
                &app,
                "GET",
                &format!("/dashboard/v1/delivery_page?{query}"),
                None,
            )
            .await;
        assert_eq!(result.2["data"], json!([]));
    }
    let replay = send(
        &app,
        "POST",
        "/dashboard/v1/webhook-deliveries/wd_check/replay",
        &[
            ("cookie", &merchant.cookie),
            ("x-csrf-token", &merchant.csrf),
            ("idempotency-key", "dashboard-retry"),
        ],
        None,
    )
    .await;
    assert_eq!(replay.0, StatusCode::ACCEPTED, "{}", replay.2);
    assert_eq!(merchant.call(&app, "GET", path, None).await.2, json!([]));
    let pending = merchant
        .call(&app, "GET", &path.replace("failed", "pending"), None)
        .await;
    assert_eq!(pending.2[0]["event_id"], "evt_check");
}

async fn verify_authentication(pool: Pool) -> (Router, Session, Session) {
    verify_deployment_mode(&pool, false).await.unwrap();
    assert!(verify_deployment_mode(&pool, true).await.is_err());
    let app = app(&pool, AppEnv::Test);
    let production = app_with_closed_registration(&pool);
    assert_eq!(
        send(
            &production,
            "POST",
            REGISTER,
            &[],
            Some(registration("closed@example.test"))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (ops_email, other_email) = match &pool {
        Pool::Postgres(_) => ("Ops@Example.test", "other@example.test"),
        Pool::Sqlite(_) => ("Ops-sqlite@Example.test", "other-sqlite@example.test"),
    };
    let session = register_and_login(&app, ops_email).await;
    let other = register_and_login(&app, other_email).await;
    let normalized_email = ops_email.to_ascii_lowercase();
    const PASSWORD_HASH: &str = "SELECT password_hash FROM users WHERE email = $1";
    let password_hash: String = match &pool {
        Pool::Postgres(pool) => {
            sqlx::query_scalar(PASSWORD_HASH)
                .bind(&normalized_email)
                .fetch_one(pool)
                .await
        }
        Pool::Sqlite(pool) => {
            sqlx::query_scalar(PASSWORD_HASH)
                .bind(&normalized_email)
                .fetch_one(pool)
                .await
        }
    }
    .unwrap();
    assert!(password_hash.starts_with("pbkdf2-sha256$"));
    assert!(!password_hash.contains(PASSWORD));

    let read = send(&app, "GET", LOGIN, &[("cookie", &session.cookie)], None).await;
    assert_eq!(read.2["user"]["email"], normalized_email);
    let credentials = json!({"name": "payments", "scopes": ["payments:read"]});
    assert_eq!(
        send(
            &app,
            "POST",
            KEY_PATH,
            &[("cookie", &session.cookie)],
            Some(credentials.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let old = session
        .call(&app, "POST", KEY_PATH, Some(credentials.clone()))
        .await;
    let replacement = session
        .call(&app, "POST", KEY_PATH, Some(credentials))
        .await;
    assert_eq!(old.0, StatusCode::CREATED, "{}", old.2);
    let key_id = old.2["id"].as_str().unwrap();
    assert!(old.2["key"].as_str().unwrap().starts_with("sk_test_"));
    let listed = session.call(&app, "GET", KEY_PATH, None).await;
    assert_eq!(listed.2["data"].as_array().unwrap().len(), 2);
    assert!(listed.2["data"][0].get("key").is_none());
    let revoke_path = format!("{KEY_PATH}/{key_id}/revoke");
    assert_eq!(
        other.call(&app, "POST", &revoke_path, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        session.call(&app, "POST", &revoke_path, None).await.0,
        StatusCode::OK
    );
    for (active, expected) in [(true, &replacement.2), (false, &old.2)] {
        let list = session
            .call(&app, "GET", &format!("{KEY_PATH}?active={active}"), None)
            .await;
        assert_eq!(list.2["data"].as_array().unwrap().len(), 1);
        let row = &list.2["data"][0];
        assert_eq!(row["id"], expected["id"]);
        assert_eq!(row["scopes"], json!(["payments:read"]));
        assert!(row["created_at"].is_i64());
        assert!(row.get("key").is_none());
    }
    for (key, expected) in [
        (&old.2["key"], StatusCode::UNAUTHORIZED),
        (&replacement.2["key"], StatusCode::OK),
    ] {
        let bearer = format!("Bearer {}", key.as_str().unwrap());
        assert_eq!(
            send(
                &app,
                "GET",
                "/v1/payments",
                &[("authorization", &bearer)],
                None
            )
            .await
            .0,
            expected
        );
    }
    assert_eq!(
        send(
            &app,
            "GET",
            "/v1/payments",
            &[("cookie", &session.cookie)],
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );

    (app, session, other)
}

async fn verify_sessions_and_webhooks(pool: Pool) {
    let (app, session, other) = verify_authentication(pool.clone()).await;
    let (messages, mut received) = tokio::sync::mpsc::channel(5);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    let hook = Router::new().route(
        "/hook",
        post(move |headers: HeaderMap| {
            let messages = messages.clone();
            async move {
                messages
                    .send(headers["crabpay-event-id"].to_str().unwrap().to_owned())
                    .await
                    .unwrap();
                StatusCode::NO_CONTENT
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, hook).await.unwrap() });
    let base = "/dashboard/v1/webhook-endpoints";
    let created = session
        .call(
            &app,
            "POST",
            base,
            Some(json!({
                "url": url, "description": "Accounting", "enabled_events": ["payment.succeeded"]
            })),
        )
        .await;
    assert_eq!(created.0, StatusCode::CREATED, "{}", created.2);
    let id = created.2["id"].as_str().unwrap();
    let endpoint_path = format!("{base}/{id}");
    let endpoint = session.call(&app, "GET", &endpoint_path, None).await;
    assert_eq!(endpoint.2["description"], "Accounting");
    assert!(endpoint.2.get("signing_secret").is_none());
    assert_eq!(
        other.call(&app, "GET", &endpoint_path, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        session.call(&app, "GET", base, None).await.2["data"][0]["id"],
        id
    );

    execute_fixture(
        &pool,
        "INSERT INTO outbox_events (id, merchant_id, aggregate_type, aggregate_id, event_type, payload)
         VALUES ('evt_paid', $1, 'payment', 'pay_test', 'payment.succeeded', '{}'),
                ('evt_filtered', $1, 'payment', 'pay_test', 'payment.expired', '{}')",
        &session.merchant,
    ).await;
    dispatch_once(
        &pool,
        AppEnv::Test,
        1,
        Utc::now() + chrono::TimeDelta::seconds(1),
    )
    .await
    .unwrap();
    assert_eq!(received.try_recv().unwrap(), "evt_paid");
    assert!(received.try_recv().is_err());
    let delivery_base = "/dashboard/v1/webhook-deliveries";
    let list = session
        .call(
            &app,
            "GET",
            &format!("{delivery_base}?status=delivered&event_id=evt_paid"),
            None,
        )
        .await;
    assert_eq!(list.2.as_array().unwrap().len(), 1);
    let delivery = list.2[0]["id"].as_str().unwrap();
    let replay = format!("{delivery_base}/{delivery}/replay");
    let lease_sql = match pool {
        Pool::Postgres(_) => {
            "UPDATE webhook_deliveries SET attempt_token = 'test', attempt_until = now() + interval '30 seconds' WHERE id = $1"
        }
        Pool::Sqlite(_) => {
            "UPDATE webhook_deliveries SET attempt_token = 'test', attempt_until = strftime('%Y-%m-%dT%H:%M:%f', 'now', '+30 seconds') || '000+00:00' WHERE id = $1"
        }
    };
    execute_fixture(&pool, lease_sql, delivery).await;
    let replay_headers = [
        ("cookie", session.cookie.as_str()),
        ("x-csrf-token", session.csrf.as_str()),
        ("idempotency-key", "retry-1"),
    ];
    assert_eq!(
        send(&app, "POST", &replay, &replay_headers, None).await.0,
        StatusCode::CONFLICT
    );
    execute_fixture(
        &pool,
        "UPDATE webhook_deliveries SET attempt_token = NULL, attempt_until = NULL WHERE id = $1",
        delivery,
    )
    .await;
    assert_eq!(
        session
            .call(
                &app,
                "PATCH",
                &endpoint_path,
                Some(json!({"enabled": false}))
            )
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, "POST", &replay, &replay_headers, None).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        session
            .call(
                &app,
                "PATCH",
                &endpoint_path,
                Some(json!({"enabled": true}))
            )
            .await
            .0,
        StatusCode::OK
    );
    let queued = send(&app, "POST", &replay, &replay_headers, None).await;
    assert_eq!(queued.0, StatusCode::ACCEPTED, "{}", queued.2);
    dispatch_once(
        &pool,
        AppEnv::Test,
        1,
        Utc::now() + chrono::TimeDelta::seconds(1),
    )
    .await
    .unwrap();
    assert_eq!(received.try_recv().unwrap(), "evt_paid");
    assert_eq!(
        send(&app, "POST", &replay, &replay_headers, None).await.2,
        queued.2
    );
    dispatch_once(
        &pool,
        AppEnv::Test,
        1,
        Utc::now() + chrono::TimeDelta::seconds(1),
    )
    .await
    .unwrap();
    assert!(received.try_recv().is_err());
    let detail = session
        .call(&app, "GET", &format!("{delivery_base}/{delivery}"), None)
        .await;
    assert_eq!(detail.2["attempt_count"], 2);
    assert_eq!(detail.2["event_id"], "evt_paid");
    assert_eq!(
        session.call(&app, "DELETE", LOGIN, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        session.call(&app, "GET", LOGIN, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    server.abort();
}

#[tokio::test]
async fn demo_outcomes_use_the_normal_matcher_in_an_isolated_database() {
    let (_container, pool) = postgres().await;
    verify_demo_outcomes(pool.into()).await;
}

#[tokio::test]
async fn sqlite_reopens_after_concurrent_startup_and_runs_the_payment_lifecycle() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/crabpay.db", directory.path().display());
    let (api, worker) = tokio::join!(open(&url), open(&url));
    let api = api.unwrap();
    let worker = worker.unwrap();
    let (api_mode, worker_mode) = tokio::join!(
        verify_deployment_mode(&api, true),
        verify_deployment_mode(&worker, true)
    );
    api_mode.unwrap();
    worker_mode.unwrap();
    drop(api);
    drop(worker);
    verify_demo_outcomes(open(&url).await.unwrap()).await;
}

async fn verify_demo_outcomes(pool: Pool) {
    verify_deployment_mode(&pool, true).await.unwrap();
    assert!(verify_deployment_mode(&pool, false).await.is_err());
    let app = app(&pool, AppEnv::Demo);
    let email = match &pool {
        Pool::Postgres(_) => "demo@example.test",
        Pool::Sqlite(_) => "demo-sqlite@example.test",
    };
    let session = register_and_login(&app, email).await;
    let ready = session
        .call(
            &app,
            "GET",
            "/dashboard/v1/network_health?network=base",
            None,
        )
        .await;
    assert_eq!(ready.2["data"][0]["simulated"], true);
    let inventory = session
        .call(
            &app,
            "GET",
            "/dashboard/v1/address_inventory?network=base",
            None,
        )
        .await;
    assert_eq!(inventory.2["data"][0]["available"], 16);
    let first = session
        .call(&app, "GET", "/dashboard/v1/address_page", None)
        .await
        .2;
    let last = session
        .call(&app, "GET", "/dashboard/v1/address_page?page=2", None)
        .await
        .2;
    assert_eq!(first["data"].as_array().unwrap().len(), 25);
    assert_eq!(first["has_more"], true);
    assert_eq!(last["data"].as_array().unwrap().len(), 7);
    assert_eq!(last["has_more"], false);
    let base = session
        .call(
            &app,
            "GET",
            "/dashboard/v1/address_page?network=base&state=available&q=0xdead",
            None,
        )
        .await
        .2;
    assert_eq!(base["data"].as_array().unwrap().len(), 16);

    let key = session
        .call(
            &app,
            "POST",
            KEY_PATH,
            Some(json!({"name": "demo key", "scopes": ["payments:read"]})),
        )
        .await;
    assert!(key.2["key"].as_str().unwrap().starts_with("sk_demo_"));
    let brand_path = "/dashboard/v1/checkout_branding";
    assert_eq!(
        session.call(&app, "GET", brand_path, None).await.2["auto_return"],
        true
    );
    let brand = json!({"display_name":"Blue Store","logo_url":"https://example.test/mark.png",
        "brand_color":"#234567","support_url":"https://example.test/support",
        "terms_url":"","privacy_url":"","reminder":"Use the correct network","auto_return":false});
    let mut invalid = brand.clone();
    invalid["support_url"] = json!("javascript:alert(1)");
    assert!(
        session
            .call(&app, "PUT", brand_path, Some(invalid))
            .await
            .0
            .is_client_error()
    );
    let saved = session
        .call(&app, "PUT", brand_path, Some(brand.clone()))
        .await;
    assert_eq!(saved.0, StatusCode::NO_CONTENT, "{}", saved.2);
    assert_eq!(session.call(&app, "GET", brand_path, None).await.2, brand);
    let other = register_and_login(&app, "demo-other@example.test").await;
    assert_ne!(
        other.call(&app, "GET", brand_path, None).await.2["display_name"],
        "Blue Store"
    );
    let mut completed_quote = Value::Null;
    let mut reviews = Vec::new();
    for (outcome, expected) in [
        ("exact", "SUCCEEDED"),
        ("underpaid", "REVIEW_REQUIRED"),
        ("overpaid", "REVIEW_REQUIRED"),
        ("late", "REVIEW_REQUIRED"),
    ] {
        let orders = "/dashboard/v1/checkout/sessions";
        let checkout = send(&app, "POST", orders, &[
            ("cookie", &session.cookie), ("x-csrf-token", &session.csrf), ("idempotency-key", outcome),
        ], Some(json!({
            "mode": "payment", "line_items": [{
                "quantity": 1, "price_data": {"currency": "usdc", "unit_amount": 1, "product_data": {"name": "Demo"}}
            }], "success_url": "https://example.test/done",
        }))).await;
        assert_eq!(checkout.0, StatusCode::CREATED, "{}", checkout.2);
        let id = checkout.2["id"].as_str().unwrap();
        let token = checkout.2["url"]
            .as_str()
            .unwrap()
            .rsplit('/')
            .next()
            .unwrap();
        let buyer = format!("/v1/payment_pages/{token}");
        let options = send(&app, "GET", &buyer, &[], None).await.2;
        let pairs = options["receiving_options"].as_array().unwrap();
        assert_eq!(pairs.len(), 3, "{options}");
        if outcome == "overpaid" {
            let path = "/dashboard/v1/receiving_options";
            let set = |enabled: bool| Some(json!({"base/USDT":enabled}));
            assert_eq!(
                session.call(&app, "PATCH", path, set(false)).await.0,
                StatusCode::NO_CONTENT
            );
            let filtered = send(&app, "GET", &buyer, &[], None).await.2;
            assert_eq!(filtered["receiving_options"].as_array().unwrap().len(), 2);
            let denied = send(
                &app,
                "POST",
                &format!("{buyer}/select"),
                &[("idempotency-key", "blocked")],
                Some(json!({"network":"base","asset":"USDT"})),
            )
            .await;
            assert_eq!(
                denied.2["error"]["code"], "quote_unavailable",
                "{}",
                denied.2
            );
            assert_eq!(
                session.call(&app, "PATCH", path, set(true)).await.0,
                StatusCode::NO_CONTENT
            );
        }
        let (network, asset, prefix) = if outcome == "underpaid" {
            ("tron-mainnet", "USDT", "TWGdJM")
        } else if outcome == "overpaid" {
            ("base", "USDT", "0xdeaddec0")
        } else {
            ("base", "USDC", "0xdeaddec0")
        };
        assert!(
            pairs
                .iter()
                .any(|pair| pair["network"] == network && pair["asset"] == asset)
        );
        let pick = send(
            &app,
            "POST",
            &format!("{buyer}/select"),
            &[("idempotency-key", "choose")],
            Some(json!({"network": network, "asset": asset})),
        )
        .await;
        assert_eq!(pick.0, StatusCode::OK, "{}", pick.2);
        assert_eq!(pick.2["demo"], true);
        assert!(
            pick.2["quote"]["address"]
                .as_str()
                .unwrap()
                .starts_with(prefix)
        );
        let simulate = format!("/dashboard/v1/demo/sessions/{id}/simulate");
        let headers = [
            ("cookie", session.cookie.as_str()),
            ("x-csrf-token", session.csrf.as_str()),
            ("idempotency-key", outcome),
        ];
        let queued = send(
            &app,
            "POST",
            &simulate,
            &headers,
            Some(json!({"outcome": outcome})),
        )
        .await;
        assert_eq!(queued.0, StatusCode::ACCEPTED, "{}", queued.2);
        assert_eq!(
            send(
                &app,
                "POST",
                &simulate,
                &headers,
                Some(json!({"outcome": outcome}))
            )
            .await
            .2,
            queued.2
        );
        for _ in 0..2 {
            process_demo_simulations(&pool, Utc::now(), "http://localhost:3000")
                .await
                .unwrap();
        }
        let page = send(&app, "GET", &buyer, &[], None).await;
        assert_eq!(
            page.2["settlement_status"], expected,
            "outcome={outcome}: {}",
            page.2
        );
        assert!(page.2["quote"]["explorer_url"].is_null());
        assert_eq!(page.2["branding"], brand);
        assert!(page.2["server_time"].is_i64());
        assert!(page.2["created"].is_i64());
        assert_eq!(page.2["merchant_name"], "Blue Store");
        assert_eq!(page.2["order_id"], id);
        assert!(page.2["receipt"]["tx_hash"].is_string(), "{}", page.2);
        assert_eq!(
            page.2["receipt"]["amount"],
            match outcome {
                "underpaid" => "0.009999",
                "overpaid" => "0.010001",
                _ => "0.010000",
            }
        );
        let order = session
            .call(&app, "GET", &format!("{orders}/{id}"), None)
            .await;
        let payment_id = order.2["payment_id"].as_str().unwrap();
        if outcome != "exact" {
            reviews.push(payment_id.to_owned());
        }
        let path = format!("/dashboard/v1/payment_activity/{payment_id}");
        let activity = session.call(&app, "GET", &path, None).await;
        assert_eq!(activity.0, StatusCode::OK, "{}", activity.2);
        assert_eq!(activity.2["session_id"], id);
        assert_eq!(activity.2["tx_hash"], page.2["receipt"]["tx_hash"]);
        assert_eq!(
            activity.2["received_base_units"],
            match outcome {
                "underpaid" => "9999",
                "overpaid" => "10001",
                _ => "10000",
            }
        );
        assert!(activity.2["block_time"].is_i64());
        assert_eq!(activity.2["reason"].is_string(), outcome != "exact");
        assert!(!activity.2["events"].as_array().unwrap().is_empty());
        assert_eq!(
            other.call(&app, "GET", &path, None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(page.2["success_url"].is_string(), outcome == "exact");
        if outcome == "exact" {
            assert_eq!(page.2["quote"]["amount"], "0.010000");
            completed_quote = page.2["quote"].clone();
            let hash = page.2["receipt"]["tx_hash"].as_str().unwrap();
            let address = completed_quote["address"].as_str().unwrap();
            for term in [
                id.to_owned(),
                address.to_owned(),
                format!("0x{}", hash.to_uppercase()),
            ] {
                let path = format!("/dashboard/v1/orders?q={term}&status=SUCCEEDED");
                let found = session.call(&app, "GET", &path, None).await;
                assert_eq!(found.2["data"][0]["id"], id, "{}", found.2);
                let hidden = other.call(&app, "GET", &path, None).await;
                assert_eq!(hidden.2["data"], json!([]));
            }
        }
        if outcome == "late" {
            assert_eq!(page.2["status"], "expired");
        }
    }
    const COMPLETED_PAYLOADS: &str = "SELECT CAST(payload AS TEXT) FROM outbox_events WHERE event_type = 'checkout.session.completed'";
    let completed: Vec<String> = match &pool {
        Pool::Postgres(pool) => sqlx::query_scalar(COMPLETED_PAYLOADS).fetch_all(pool).await,
        Pool::Sqlite(pool) => sqlx::query_scalar(COMPLETED_PAYLOADS).fetch_all(pool).await,
    }
    .unwrap();
    assert_eq!(completed.len(), 1);
    let event: Value = serde_json::from_str(&completed[0]).unwrap();
    assert_eq!(event["data"]["object"]["quote"], completed_quote);
    let receipts = session
        .call(&app, "GET", "/dashboard/v1/receipt_trend", None)
        .await;
    assert_eq!(receipts.0, StatusCode::OK, "{}", receipts.2);
    assert_eq!(receipts.2["data"][0]["amount_base_units"], "10000");
    assert_eq!(receipts.2["data"][0]["count"], 1);
    assert_eq!(receipts.2["needs_review"], 3);
    assert_eq!(receipts.2["orders"]["paid"], 1);
    assert!(receipts.2["orders"]["average_seconds"].is_number());
    let today = session
        .call(&app, "GET", "/dashboard/v1/receipt_trend?range=today", None)
        .await
        .2;
    assert_eq!(today["from"], today["to"]);
    assert_eq!(today["data"], receipts.2["data"]);
    let past = session
        .call(
            &app,
            "GET",
            "/dashboard/v1/receipt_trend?from=2020-01-01&to=2020-01-02",
            None,
        )
        .await
        .2;
    assert_eq!(past["data"], json!([]));
    assert_eq!(past["orders"]["total"], 0);
    assert_eq!(
        session
            .call(
                &app,
                "GET",
                "/dashboard/v1/receipt_trend?from=2020-01-01&to=2022-01-01",
                None
            )
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let paid = session
        .call(&app, "GET", "/dashboard/v1/orders?status=SUCCEEDED", None)
        .await
        .2;
    assert_eq!(paid["data"][0]["received_base_units"], "10000");
    assert!(paid["data"][0]["received_at"].is_string());
    assert!(paid["data"][0]["tx_hash"].is_string());
    assert_eq!(receipts.2["setup"]["has_receipts"], true);
    assert!(receipts.2["setup"]["last_checkout"].is_string());
    let recent = session
        .call(&app, "GET", "/dashboard/v1/orders?limit=2", None)
        .await;
    assert_eq!(recent.2["data"].as_array().unwrap().len(), 2);
    assert_eq!(recent.2["has_more"], true);
    assert!(receipts.2["today"].is_string());
    let isolated = other
        .call(&app, "GET", "/dashboard/v1/receipt_trend", None)
        .await;
    assert_eq!(isolated.2["needs_review"], 0);
    assert_eq!(
        isolated.2["setup"],
        json!({"has_receipts":false, "last_checkout":null, "has_webhook":false})
    );
    assert_eq!(isolated.2["data"], json!([]));
    for (id, action, resolution) in [
        (&reviews[0], "close", "closed"),
        (&reviews[1], "approve", "approved"),
    ] {
        let result = session
            .call(
                &app,
                "POST",
                &format!("/dashboard/v1/payments/{id}/resolve"),
                Some(json!({"action":action,"reason":"checked transfer"})),
            )
            .await;
        assert!(result.0.is_success(), "{}", result.2);
        let record = session
            .call(
                &app,
                "GET",
                &format!("/dashboard/v1/payment_activity/{id}"),
                None,
            )
            .await
            .2;
        assert_eq!(record["resolution"], resolution);
        assert_eq!(record["note"], "checked transfer");
        assert!(record["resolved_at"].is_i64());
        assert!(
            record["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["type"]
                    == if action == "approve" {
                        "payment.succeeded"
                    } else {
                        "payment.closed"
                    })
        );
    }
}

#[tokio::test]
async fn sqlite_fiat_minor_units_flow_through_checkout_and_export() {
    let directory = tempfile::tempdir().unwrap();
    let sqlite = open(&format!(
        "sqlite://{}/crabpay.db",
        directory.path().display()
    ))
    .await
    .unwrap();
    verify_fiat_minor_units(sqlite).await;
}

#[tokio::test]
async fn postgres_fiat_minor_units_flow_through_checkout_and_export() {
    let (_container, postgres) = postgres().await;
    verify_fiat_minor_units(postgres.into()).await;
}

async fn verify_fiat_minor_units(pool: Pool) {
    verify_deployment_mode(&pool, true).await.unwrap();
    let app = app(&pool, AppEnv::Demo);
    let merchant = register_and_login(&app, "fiat@example.test").await;
    let catalog = send(&app, "GET", "/v1/pricing_currencies", &[], None).await;
    assert_eq!(catalog.0, StatusCode::OK);
    let currencies = catalog.2["data"].as_array().unwrap();
    assert!(currencies.len() > 70);
    assert!(!currencies.iter().any(|row| row["currency"] == "btc"));

    for (currency, minor_units, unit_amount, payable) in [
        ("jpy", 0, 1500, "1500000000"),
        ("usd", 2, 1500, "15000000"),
        ("kwd", 3, 1500, "1500000"),
    ] {
        assert!(currencies.contains(&json!({"currency": currency, "minor_units": minor_units})));
        let rate = merchant
            .call(
                &app,
                "PUT",
                &format!("/dashboard/v1/quote_rates/{currency}/base/USDC"),
                Some(json!({"mode": "fixed", "rate_num": "1", "rate_den": "1"})),
            )
            .await;
        assert_eq!(rate.0, StatusCode::NO_CONTENT, "{}", rate.2);
        let preview = merchant.call(&app, "GET", &format!("/dashboard/v1/receiving_options?currency={currency}&amount_minor={unit_amount}&network=base&asset=USDC"), None).await;
        assert_eq!(preview.0, StatusCode::OK, "{}", preview.2);
        assert_eq!(preview.2[0]["estimated_base_units"], payable);
        let checkout = send(
            &app,
            "POST",
            "/dashboard/v1/checkout/sessions",
            &[
                ("cookie", &merchant.cookie),
                ("x-csrf-token", &merchant.csrf),
                ("idempotency-key", currency),
            ],
            Some(json!({
                "mode": "payment", "client_reference_id": currency,
                "success_url": "https://example.test/done",
                "line_items": [{"quantity": 1, "price_data": {
                    "currency": currency, "unit_amount": unit_amount, "product_data": {"name": "Item"}
                }}]
            })),
        )
        .await;
        assert_eq!(checkout.0, StatusCode::CREATED, "{}", checkout.2);
        assert_eq!(checkout.2["minor_units"], minor_units);
        assert_eq!(checkout.2["amount_total"], unit_amount);
        let token = checkout.2["url"]
            .as_str()
            .unwrap()
            .rsplit('/')
            .next()
            .unwrap();
        let buyer_path = format!("/v1/payment_pages/{token}");
        let selected = if currency == "usd" {
            let rate = merchant
                .call(
                    &app,
                    "PUT",
                    "/dashboard/v1/quote_rates/usd/tron-mainnet/USDT",
                    Some(json!({"mode":"fixed","rate_num":"1","rate_den":"1"})),
                )
                .await;
            assert_eq!(rate.0, StatusCode::NO_CONTENT, "{}", rate.2);
            let page = send(&app, "GET", &buyer_path, &[], None).await;
            assert_eq!(page.2["receiving_options"].as_array().unwrap().len(), 2);
            json!({"network":"tron-mainnet","asset":"USDT"})
        } else {
            json!({"network":"base","asset":"USDC"})
        };
        let selection = send(
            &app,
            "POST",
            &format!("{buyer_path}/select"),
            &[("idempotency-key", "select")],
            Some(selected),
        )
        .await;
        assert_eq!(selection.0, StatusCode::OK, "{}", selection.2);
        assert_eq!(selection.2["minor_units"], minor_units);
        assert_eq!(selection.2["quote"]["amount_base_units"], payable);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/dashboard/v1/orders.csv?reference={currency}&currency={currency}"
                    ))
                    .header("cookie", &merchant.cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let csv = response.into_body().collect().await.unwrap().to_bytes();
        let csv = std::str::from_utf8(&csv).unwrap();
        let filtered = merchant
            .call(
                &app,
                "GET",
                &format!("/dashboard/v1/orders?currency={currency}"),
                None,
            )
            .await;
        assert_eq!(filtered.2["data"].as_array().unwrap().len(), 1);
        assert_eq!(filtered.2["data"][0]["currency"], currency);
        let legacy = if minor_units == 2 { "\"1500\"" } else { "\"\"" };
        assert!(
            csv.contains(&format!("\"{currency}\",{legacy},\"{payable}\"")),
            "{csv}"
        );
        assert!(
            csv.ends_with(&format!(
                ",\"{unit_amount}\",\"{minor_units}\",\"\",\"\",\"\"\r\n"
            )),
            "{csv}"
        );
    }
}

#[tokio::test]
async fn fiat_orders_use_merchant_rates_and_export_only_owned_records() {
    let (_container, pool) = postgres().await;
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
    let merchant = register_and_login(&app, "quotes@example.test").await;
    let other = register_and_login(&app, "second-store@example.test").await;
    sqlx::query(
        "INSERT INTO scan_cursors (network, last_height, last_hash) VALUES ('base', 100, $1)",
    )
    .bind("ab".repeat(32))
    .execute(&pool)
    .await
    .unwrap();
    let address =
        json!({"network": "base", "address": "0x1234567890123456789012345678901234567890"});
    assert_eq!(
        merchant
            .call(
                &app,
                "POST",
                "/dashboard/v1/addresses/import",
                Some(address.clone())
            )
            .await
            .0,
        StatusCode::CREATED,
    );
    let state = "/dashboard/v1/addresses/state";
    let mut change = address;
    change["enabled"] = json!(false);
    assert_eq!(
        other
            .call(&app, "PATCH", state, Some(change.clone()))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        merchant
            .call(&app, "PATCH", state, Some(change.clone()))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let inventory = merchant
        .call(
            &app,
            "GET",
            "/dashboard/v1/address_inventory?network=base",
            None,
        )
        .await;
    assert_eq!(inventory.2["data"][0]["disabled"], 1);
    change["enabled"] = json!(true);
    assert_eq!(
        merchant
            .call(&app, "PATCH", state, Some(change.clone()))
            .await
            .0,
        StatusCode::NO_CONTENT
    );

    let rates = "/dashboard/v1/quote_rates/cny/base/USDC";
    assert_eq!(
        merchant
            .call(&app, "PUT", rates, Some(json!({"mode": "automatic"})))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    sqlx::query(
        "INSERT INTO market_rates VALUES ('cny', 'USDC', 1, 7, now() - interval '11 minutes')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let create = send(&app, "POST", "/dashboard/v1/checkout/sessions", &[
        ("cookie", &merchant.cookie), ("x-csrf-token", &merchant.csrf), ("idempotency-key", "cny-order"),
    ], Some(json!({
        "mode": "payment", "client_reference_id": "=order-123", "success_url": "https://example.test/done",
        "line_items": [{"quantity": 1, "price_data": {"currency": "cny", "unit_amount": 700, "product_data": {"name": "Book"}}}],
    }))).await;
    assert_eq!(create.0, StatusCode::CREATED, "{}", create.2);
    assert_eq!(create.2["currency"], "cny");
    let url = create.2["url"].as_str().unwrap();
    let buyer = format!("/v1/payment_pages/{}", url.rsplit('/').next().unwrap());
    let page = send(&app, "GET", &buyer, &[], None).await;
    assert_eq!(page.2["receiving_options"], json!([]));
    sqlx::query("UPDATE market_rates SET as_of = now()")
        .execute(&pool)
        .await
        .unwrap();
    let page = send(&app, "GET", &buyer, &[], None).await;
    assert_eq!(page.2["receiving_options"][0]["asset"], "USDC");
    let pick = send(
        &app,
        "POST",
        &format!("{buyer}/select"),
        &[("idempotency-key", "base")],
        Some(json!({"network": "base", "asset": "USDC"})),
    )
    .await;
    assert_eq!(pick.0, StatusCode::OK, "{}", pick.2);
    assert_eq!(pick.2["quote"]["amount_base_units"], "1000000");
    assert_eq!(pick.2["quote"]["rate_source"], "coingecko");
    assert!(pick.2["quote"]["rate_as_of"].is_number());
    assert_eq!(
        merchant
            .call(
                &app,
                "PUT",
                rates,
                Some(json!({"mode": "fixed", "rate_num": "2", "rate_den": "1"}))
            )
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let locked = send(&app, "GET", &buyer, &[], None).await;
    assert_eq!(locked.2["quote"], pick.2["quote"]);
    change["enabled"] = json!(false);
    assert_eq!(
        merchant.call(&app, "PATCH", state, Some(change)).await.0,
        StatusCode::CONFLICT
    );

    let query = "?reference=%3Dorder-123&network=base&asset=USDC&status=PENDING";
    let result = merchant
        .call(&app, "GET", &format!("/dashboard/v1/orders{query}"), None)
        .await;
    assert_eq!(result.0, StatusCode::OK, "{}", result.2);
    assert_eq!(result.2["data"][0]["id"], create.2["id"]);
    let foreign = other
        .call(&app, "GET", &format!("/dashboard/v1/orders{query}"), None)
        .await;
    assert_eq!(foreign.2["data"], json!([]));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/dashboard/v1/orders.csv{query}"))
                .header("cookie", &merchant.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let csv = response.into_body().collect().await.unwrap().to_bytes();
    assert!(
        std::str::from_utf8(&csv)
            .unwrap()
            .contains(r#""'=order-123""#)
    );

    let settings = "/dashboard/v1/telegram";
    let key = "12345:abcdefghijklmnopqrstuvwxyz";
    assert_eq!(
        merchant
            .call(
                &app,
                "PUT",
                settings,
                Some(json!({"bot_token": key, "chat_id": "-100123"}))
            )
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let telegram = merchant.call(&app, "GET", settings, None).await;
    assert_eq!(telegram.2, json!({"enabled": true, "chat_id": "-100123"}));
    let diagnostics = merchant
        .call(&app, "GET", "/dashboard/v1/diagnostics", None)
        .await;
    assert_eq!(diagnostics.0, StatusCode::OK, "{}", diagnostics.2);
    assert!(!diagnostics.2.to_string().contains(key));
    assert_eq!(
        merchant
            .call(&app, "GET", "/dashboard/v1/receipt_trend", None)
            .await
            .2["data"],
        json!([])
    );
    sqlx::query(
        "INSERT INTO outbox_events (id, merchant_id, aggregate_type, aggregate_id, event_type, payload)
         VALUES ('evt_telegram_test', $1, 'payment', 'pay_telegram_test', 'payment.succeeded', $2::jsonb)",
    )
    .bind(&merchant.merchant)
    .bind(json!({"data": {"amount_base_units": "1000000", "asset": "USDC", "network": "base"}}).to_string())
    .execute(&pool).await.unwrap();
    // A deliberately unavailable local proxy exercises retries without contacting Telegram.
    let offline = reqwest::Client::builder()
        .proxy(reqwest::Proxy::https("http://127.0.0.1:1").unwrap())
        .timeout(std::time::Duration::from_millis(500))
        .build()
        .unwrap();
    crabpay::telegram::dispatch(&pool.clone().into(), &offline)
        .await
        .unwrap();
    crabpay::telegram::dispatch(&pool.clone().into(), &offline)
        .await
        .unwrap();
    let delivery: (String, i32, String) = sqlx::query_as(
        "SELECT status, attempts, text FROM telegram_deliveries WHERE event_id = 'evt_telegram_test'",
    ).fetch_one(&pool).await.unwrap();
    assert_eq!((delivery.0.as_str(), delivery.1), ("pending", 1));
    assert!(delivery.2.contains("1000000 base units of USDC"));
    assert_eq!(
        merchant.call(&app, "DELETE", settings, None).await.0,
        StatusCode::NO_CONTENT
    );
    crabpay::telegram::dispatch(&pool.clone().into(), &offline)
        .await
        .unwrap();
    let status: String = sqlx::query_scalar(
        "SELECT status FROM telegram_deliveries WHERE event_id = 'evt_telegram_test'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "cancelled");
}

struct Session {
    cookie: String,
    csrf: String,
    merchant: String,
}

impl Session {
    async fn call(
        &self,
        app: &Router,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Value) {
        send(
            app,
            method,
            path,
            &[("cookie", &self.cookie), ("x-csrf-token", &self.csrf)],
            body,
        )
        .await
    }
}

fn registration(email: &str) -> Value {
    json!({"name": "Test merchant", "email": email, "password": PASSWORD})
}

async fn register_and_login(app: &Router, email: &str) -> Session {
    let _permit = AUTH_TEST_WORK.acquire().await.unwrap();
    let created = send(app, "POST", REGISTER, &[], Some(registration(email))).await;
    assert_eq!(created.0, StatusCode::CREATED, "{}", created.2);
    let logged = send(
        app,
        "POST",
        LOGIN,
        &[],
        Some(json!({"email": email, "password": PASSWORD})),
    )
    .await;
    assert_eq!(logged.0, StatusCode::OK, "{}", logged.2);
    let cookie = logged.1[header::SET_COOKIE].to_str().unwrap();
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
            && cookie.contains("Path=/dashboard")
    );
    assert_eq!(logged.1[header::CACHE_CONTROL], "no-store");
    Session {
        cookie: cookie.split(';').next().unwrap().to_owned(),
        csrf: logged.2["csrf_token"].as_str().unwrap().to_owned(),
        merchant: logged.2["merchant"]["id"].as_str().unwrap().to_owned(),
    }
}

fn app<T: Clone + Into<Pool>>(pool: &T, env: AppEnv) -> Router {
    router(ApiState::new(
        "crabpay-api",
        pool.clone(),
        "http://localhost:3000",
        900,
        env,
    ))
}

fn app_with_closed_registration(pool: &Pool) -> Router {
    router(ApiState::new(
        "crabpay-api",
        pool.clone(),
        "https://example.test",
        900,
        AppEnv::Production,
    ))
}

async fn execute_fixture(pool: &Pool, sql: &'static str, param: &str) {
    match pool {
        Pool::Postgres(pool) => {
            sqlx::query(sql).bind(param).execute(pool).await.unwrap();
        }
        Pool::Sqlite(pool) => {
            sqlx::query(sql).bind(param).execute(pool).await.unwrap();
        }
    }
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    data: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder().method(method).uri(path);
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    let request = match data {
        Some(data) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(data.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let (parts, body) = app.clone().oneshot(request).await.unwrap().into_parts();
    let body = body.collect().await.unwrap().to_bytes();
    (
        parts.status,
        parts.headers,
        serde_json::from_slice(&body).unwrap_or(Value::Null),
    )
}

async fn postgres() -> (testcontainers::ContainerAsync<GenericImage>, PgPool) {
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
    let port = container.get_host_port_ipv4(5432.tcp()).await.unwrap();
    let url = format!("postgres://gateway:gateway@127.0.0.1:{port}/gateway?sslmode=disable");
    let pool = connect_and_migrate(&url).await.unwrap();
    (container, pool)
}

#[tokio::test]
async fn sqlite_currency_selection_preserves_overrides_and_locked_quotes() {
    let directory = tempfile::tempdir().unwrap();
    let pool = open(&format!("sqlite://{}/rates.db", directory.path().display()))
        .await
        .unwrap();
    verify_deployment_mode(&pool, true).await.unwrap();
    let app = app(&pool, AppEnv::Demo);
    let merchant = register_and_login(&app, "rates@example.test").await;
    let path = "/dashboard/v1/quote_rates";
    let change = |enabled| Some(json!({"changes":{"jpy":enabled,"eur":enabled}}));
    let invalid = merchant
        .call(
            &app,
            "PATCH",
            path,
            Some(json!({"changes":{"aud":true,"btc":true}})),
        )
        .await;
    assert!(invalid.0.is_client_error());
    assert_eq!(
        merchant.call(&app, "PATCH", path, change(true)).await.0,
        StatusCode::NO_CONTENT
    );
    let rows = merchant.call(&app, "GET", path, None).await.2;
    let rows = rows["data"].as_array().unwrap();
    assert_eq!(rows.len(), 12);
    assert!(
        rows.iter()
            .all(|row| row["mode"] == "automatic" && row["enabled"] == true)
    );
    assert_eq!(
        merchant
            .call(
                &app,
                "PUT",
                "/dashboard/v1/quote_rates/jpy/base/USDC",
                Some(json!({"mode":"fixed","rate_num":"1","rate_den":"150"}))
            )
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let Pool::Sqlite(db) = &pool else {
        unreachable!()
    };
    sqlx::query("INSERT INTO market_rates VALUES ('jpy','USDC',1,151,CURRENT_TIMESTAMP), ('eur','USDC',100,93,CURRENT_TIMESTAMP)")
        .execute(db).await.unwrap();
    let quotes = merchant.call(&app, "GET", path, None).await.2;
    let quote = |currency: &str, asset: &str| {
        quotes["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["currency"] == currency && r["asset"] == asset && r["network"] == "base")
            .unwrap()
    };
    assert!(quotes["checked_at"].is_string());
    assert_eq!(quote("eur", "USDC")["market_num"], "100");
    assert_eq!(quote("eur", "USDC")["market_den"], "93");
    assert!(quote("eur", "USDC")["as_of"].is_string());
    assert!(quote("eur", "USDT")["as_of"].is_null());
    assert_eq!(quote("jpy", "USDC")["rate_den"], "150");
    assert!(quote("jpy", "USDC")["market_num"].is_null());
    let order = json!({"mode":"payment","success_url":"https://example.test/done",
        "line_items":[{"quantity":1,"price_data":{"currency":"jpy","unit_amount":150,"product_data":{"name":"Item"}}}]});
    let create = |key: &'static str| {
        let order = order.clone();
        let app = &app;
        let merchant = &merchant;
        async move {
            send(
                app,
                "POST",
                "/dashboard/v1/checkout/sessions",
                &[
                    ("cookie", &merchant.cookie),
                    ("x-csrf-token", &merchant.csrf),
                    ("idempotency-key", key),
                ],
                Some(order),
            )
            .await
        }
    };
    let session = create("first").await;
    assert_eq!(session.0, StatusCode::CREATED, "{}", session.2);
    let token = session.2["url"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();
    let buyer = format!("/v1/payment_pages/{token}");
    let selection = send(
        &app,
        "POST",
        &format!("{buyer}/select"),
        &[("idempotency-key", "select")],
        Some(json!({"network":"base","asset":"USDC"})),
    )
    .await;
    assert_eq!(
        selection.2["quote"]["amount_base_units"], "1000000",
        "{}",
        selection.2
    );
    assert_eq!(
        merchant
            .call(
                &app,
                "PATCH",
                "/dashboard/v1/receiving_options",
                Some(json!({"base/USDC":false}))
            )
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&app, "GET", &buyer, &[], None).await.2["quote"],
        selection.2["quote"]
    );
    assert_eq!(
        merchant.call(&app, "PATCH", path, change(false)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(create("first").await.0, StatusCode::OK);
    assert!(create("second").await.0.is_client_error());
    assert_eq!(
        send(&app, "GET", &buyer, &[], None).await.2["quote"],
        selection.2["quote"]
    );
    assert_eq!(
        merchant.call(&app, "PATCH", path, change(true)).await.0,
        StatusCode::NO_CONTENT
    );
    let rows = merchant.call(&app, "GET", path, None).await.2;
    assert!(
        rows["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["currency"] == "jpy"
                && row["enabled"] == true
                && row["rate_den"] == "150")
    );
}

#[tokio::test]
async fn sqlite_dashboard_password_and_other_sessions() {
    let folder = tempfile::tempdir().unwrap();
    let pool = open(&format!("sqlite://{}/users.db", folder.path().display()))
        .await
        .unwrap();
    let app = app(&pool, AppEnv::Test);
    let email = "sessions@example.test";
    let primary = register_and_login(&app, email).await;
    let other = register_and_login(&app, "independent@example.test").await;
    let _permit = AUTH_TEST_WORK.acquire().await.unwrap();
    let credentials = json!({"email":email,"password":PASSWORD});
    let second = send(&app, "POST", LOGIN, &[], Some(credentials.clone())).await;
    let cookie = second.1[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(
        send(&app, "GET", LOGIN, &[("cookie", cookie)], None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        primary
            .call(&app, "DELETE", "/dashboard/v1/account/other_sessions", None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&app, "GET", LOGIN, &[("cookie", cookie)], None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let second = send(&app, "POST", LOGIN, &[], Some(credentials.clone())).await;
    let cookie = second.1[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let path = "/dashboard/v1/account/password";
    let next = "different test password";
    let update = json!({"current_password":PASSWORD,"new_password":next});
    assert_eq!(
        send(
            &app,
            "POST",
            path,
            &[("cookie", &primary.cookie)],
            Some(update.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        primary
            .call(
                &app,
                "POST",
                path,
                Some(json!({"current_password":"wrong","new_password":next}))
            )
            .await
            .2["error"]["code"],
        "incorrect_password"
    );
    assert_eq!(
        primary.call(&app, "POST", path, Some(update)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&app, "GET", LOGIN, &[("cookie", cookie)], None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        primary.call(&app, "GET", LOGIN, None).await.0,
        StatusCode::OK
    );
    assert_eq!(other.call(&app, "GET", LOGIN, None).await.0, StatusCode::OK);
    assert_eq!(
        send(&app, "POST", LOGIN, &[], Some(credentials)).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(
            &app,
            "POST",
            LOGIN,
            &[],
            Some(json!({"email":email,"password":next}))
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn sqlite_dashboard_detects_stalled_and_recovered_scan() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open(&format!("sqlite://{}/scan.db", dir.path().display()))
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
    let merchant = register_and_login(&app, "health@example.test").await;
    let path = "/dashboard/v1/network_health?network=base";
    let empty = merchant.call(&app, "GET", path, None).await.2;
    assert_eq!(empty["data"][0]["ready"], false);
    assert_eq!(empty["data"][0]["stalled"], false);
    execute_fixture(&pool,"INSERT INTO scan_cursors(network,last_height,last_hash,updated_at) VALUES ('base',123,$1,'2020-01-01T00:00:00.000000+00:00')",&"a".repeat(64)).await;
    let stale = merchant.call(&app, "GET", path, None).await.2;
    assert_eq!(stale["data"][0]["ready"], false);
    assert_eq!(stale["data"][0]["stalled"], true);
    execute_fixture(
        &pool,
        "UPDATE scan_cursors SET last_height=124,updated_at=$1 WHERE network='base'",
        &Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false),
    )
    .await;
    let healthy = merchant.call(&app, "GET", path, None).await.2;
    assert_eq!(healthy["data"][0]["ready"], true);
    assert_eq!(healthy["data"][0]["stalled"], false);
}

#[tokio::test]
async fn sqlite_rate_batch_is_atomic_and_scoped() {
    let directory = tempfile::tempdir().unwrap();
    let pool = open(&format!("sqlite://{}/batch.db", directory.path().display()))
        .await
        .unwrap();
    verify_deployment_mode(&pool, true).await.unwrap();
    let app = app(&pool, AppEnv::Demo);
    let merchant = register_and_login(&app, "batch@example.test").await;
    let path = "/dashboard/v1/quote_rates";
    let both = ["base", "tron-mainnet"];
    let fixed = |networks: &[&str], den: &str| {
        Some(json!({
            "currency":"cny","asset":"USDT","networks":networks,
            "rate":{"mode":"fixed","rate_num":"100","rate_den":den}
        }))
    };
    for invalid in [&[][..], &["base", "base"], &["base", "unknown"]] {
        assert!(
            merchant
                .call(&app, "PUT", path, fixed(invalid, "666"))
                .await
                .0
                .is_client_error()
        );
    }
    assert_eq!(
        merchant
            .call(&app, "PUT", path, fixed(&both, "668"))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let Pool::Sqlite(db) = &pool else {
        unreachable!()
    };
    let prices = || {
        sqlx::query_scalar::<_,i64>("SELECT rate_den FROM merchant_rates WHERE currency='cny' AND asset='USDT' ORDER BY network").fetch_all(db)
    };
    assert_eq!(prices().await.unwrap(), [668, 668]);
    assert_eq!(
        merchant
            .call(&app, "PUT", path, fixed(&["base"], "699"))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(prices().await.unwrap(), [699, 668]);
    // Fail the second write after the first one has succeeded.
    sqlx::query("CREATE TRIGGER reject_tron BEFORE UPDATE ON merchant_rates WHEN NEW.network='tron-mainnet' BEGIN SELECT RAISE(ABORT,'reject second update'); END")
        .execute(db).await.unwrap();
    assert!(
        merchant
            .call(&app, "PUT", path, fixed(&both, "701"))
            .await
            .0
            .is_server_error()
    );
    assert_eq!(prices().await.unwrap(), [699, 668]);
    sqlx::query("DROP TRIGGER reject_tron")
        .execute(db)
        .await
        .unwrap();
    for mode in ["automatic", "default"] {
        let response = merchant
            .call(
                &app,
                "PUT",
                path,
                Some(json!({"currency":"cny","asset":"USDT","networks":both,"rate":{"mode":mode}})),
            )
            .await;
        assert_eq!(response.0, StatusCode::NO_CONTENT, "{}", response.2);
        let rates = merchant.call(&app, "GET", path, None).await.2;
        let rows = rates["data"].as_array().unwrap();
        assert_eq!(rows.len(), if mode == "automatic" { 2 } else { 0 });
        assert!(
            rows.iter()
                .all(|row| row["mode"] == mode && row["rate_num"].is_null())
        );
    }
}
