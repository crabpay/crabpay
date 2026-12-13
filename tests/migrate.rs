use crabpay::db::{Pool, open};
use sqlx::error::ErrorKind;
use testcontainers::{
    GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor, wait::LogWaitStrategy},
    runners::AsyncRunner,
};

#[tokio::test]
async fn postgres_bootstrap_enforces_payment_constraints() {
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
    let (api, worker) = tokio::join!(open(&url), open(&url));
    let pool = api.expect("migrate postgres");
    let other = worker.expect("reopen migrated postgres");
    let _guard = crabpay::db::worker_guard::WorkerGuard::acquire(&pool)
        .await
        .unwrap();
    assert!(
        crabpay::db::worker_guard::WorkerGuard::acquire(&other)
            .await
            .is_err()
    );
    assert_payment_constraints(&pool).await;
}

#[tokio::test]
async fn sqlite_bootstrap_enforces_payment_constraints() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/crabpay.db", dir.path().display());
    let pool = open(&url).await.expect("migrate sqlite");
    assert_payment_constraints(&pool).await;

    let wrong_type = execute(
        &pool,
        "INSERT INTO scan_cursors (network, last_height, last_hash)
         VALUES ('base', 1.5, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa')",
    )
    .await
    .expect_err("a cursor must be an integer");
    assert_eq!(
        wrong_type.as_database_error().unwrap().code().as_deref(),
        Some("3091")
    );
}

const ADDRESS: &str = "0x1111111111111111111111111111111111111111";
const SPARE: &str = "0x2222222222222222222222222222222222222222";
const MAX_AMOUNT: &str = "340282366920938463463374607431768211455";

async fn assert_payment_constraints(pool: &Pool) {
    execute(
        pool,
        &format!(
            "INSERT INTO merchants (id, name) VALUES ('merchant_a', 'A'), ('merchant_b', 'B');
             INSERT INTO payment_addresses (id, merchant_id, network, address, state)
             VALUES ('addr_a', 'merchant_a', 'base', '{ADDRESS}', 'available'),
                    ('addr_spare', 'merchant_a', 'base', '{SPARE}', 'available');"
        ),
    )
    .await
    .unwrap();

    reject(
        pool,
        &payment("merchant_b", ADDRESS, "1", '1'),
        ErrorKind::ForeignKeyViolation,
    )
    .await;
    execute(pool, &payment("merchant_a", ADDRESS, MAX_AMOUNT, '1'))
        .await
        .unwrap();
    let amount: String = match pool {
        Pool::Postgres(pool) => {
            sqlx::query_scalar("SELECT CAST(amount_base_units AS TEXT) FROM payments")
                .fetch_one(pool)
                .await
        }
        Pool::Sqlite(pool) => {
            sqlx::query_scalar("SELECT CAST(amount_base_units AS TEXT) FROM payments")
                .fetch_one(pool)
                .await
        }
    }
    .unwrap();
    assert_eq!(amount, MAX_AMOUNT);
    reject(
        pool,
        &payment("merchant_a", ADDRESS, "1", '2'),
        ErrorKind::UniqueViolation,
    )
    .await;
    for invalid in ["0", "1.5", "340282366920938463463374607431768211456"] {
        reject(
            pool,
            &payment("merchant_a", SPARE, invalid, '3'),
            ErrorKind::CheckViolation,
        )
        .await;
    }

    let transfer = |id: &str| {
        format!(
            "INSERT INTO chain_transfers (
                 id, network, tx_hash, event_index, block_number, block_timestamp, token_contract,
                 from_address, to_address, amount_base_units, success, position_kind
             ) VALUES (
                 '{id}', 'base', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                 0, 1, '2026-12-10T00:00:00.000000+00:00', '{SPARE}',
                 '0x0000000000000000000000000000000000000000', '{ADDRESS}', '1', true, 'log'
             )"
        )
    };
    execute(pool, &transfer("transfer_1")).await.unwrap();
    reject(pool, &transfer("transfer_2"), ErrorKind::UniqueViolation).await;

    execute(
        pool,
        "INSERT INTO webhook_endpoints (id, merchant_id, url, signing_secret)
         VALUES ('endpoint', 'merchant_a', 'https://example.test', 'test-secret');
         INSERT INTO outbox_events (id, merchant_id, aggregate_type, aggregate_id, event_type, payload)
         VALUES ('event', 'merchant_a', 'payment', 'pay_1', 'payment.succeeded', '{}');
         INSERT INTO webhook_deliveries (id, outbox_event_id, endpoint_id)
         VALUES ('delivery_1', 'event', 'endpoint');",
    )
    .await
    .unwrap();
    reject(
        pool,
        "INSERT INTO webhook_deliveries (id, outbox_event_id, endpoint_id)
         VALUES ('delivery_2', 'event', 'endpoint')",
        ErrorKind::UniqueViolation,
    )
    .await;
}

fn payment(merchant: &str, address: &str, amount: &str, tag: char) -> String {
    let token = tag.to_string().repeat(32);
    format!(
        "INSERT INTO payments (
             id, merchant_id, external_id, idempotency_key, request_hash, network, asset,
             amount_base_units, status, receiving_address, checkout_token, expires_at
         ) VALUES (
             'pay_{tag}', '{merchant}', 'order_{tag}', 'key_{tag}', 'sha256:test', 'base', 'USDC',
             '{amount}', 'PENDING', '{address}', 'cs_{token}', '2026-12-10T00:00:00.000000+00:00'
         )"
    )
}

async fn execute(pool: &Pool, sql: &str) -> Result<(), sqlx::Error> {
    match pool {
        Pool::Postgres(pool) => sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(pool)
            .await
            .map(|_| ()),
        Pool::Sqlite(pool) => sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(pool)
            .await
            .map(|_| ()),
    }
}

async fn reject(pool: &Pool, sql: &str, kind: ErrorKind) {
    let err = execute(pool, sql).await.expect_err(sql);
    assert_eq!(err.as_database_error().unwrap().kind(), kind, "{err}");
}
