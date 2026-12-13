//! Exercise the worker without sockets or a chain node.
use chrono::{DateTime, TimeDelta, Utc};
use crabpay::address::ReceivingAddress;
use crabpay::chain::{
    BlockCheckpoint, ChainError, ChainTransfer, FinalizedScanner, FinalizedTransfer,
    RecipientFilter, TxHash,
};
use crabpay::db::{Pool, open};
use crabpay::payment::{Asset, BaseUnits, Network, scan_finalized_once};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

const URL: &str = "https://example.test";
fn address(n: u64) -> String {
    format!("0x{n:040x}")
}
fn hash(n: u64) -> TxHash {
    TxHash::parse(&format!("{n:064x}")).unwrap()
}

struct Blocks {
    head: u64,
    now: DateTime<Utc>,
    change_after_read: bool,
    read: AtomicBool,
}
#[async_trait::async_trait]
impl FinalizedScanner for Blocks {
    fn network(&self) -> Network {
        Network::Base
    }
    fn range_limit(&self) -> u64 {
        10
    }
    async fn finalized_head(&self) -> Result<BlockCheckpoint, ChainError> {
        self.checkpoint(self.head).await
    }
    async fn checkpoint(&self, height: u64) -> Result<BlockCheckpoint, ChainError> {
        let changed = self.change_after_read && self.read.load(Ordering::SeqCst);
        Ok(BlockCheckpoint {
            height,
            hash: hash(if changed { 999 } else { height }),
            timestamp: self.now,
        })
    }
    async fn scan_finalized_range(
        &self,
        _previous: &BlockCheckpoint,
        end: &BlockCheckpoint,
        filter: &dyn RecipientFilter,
    ) -> Result<Vec<FinalizedTransfer>, ChainError> {
        let matches = filter.matching((1..=7).map(address).collect()).await?;
        assert_eq!(matches, (1..=5).map(address).collect::<HashSet<_>>());
        self.read.store(true, Ordering::SeqCst);
        let mut rows = Vec::new();
        for (id, amount) in [(1, 10), (1, 10), (2, 9), (3, 11), (4, 10), (5, 10)] {
            let parse = |n| ReceivingAddress::parse(Network::Base, &address(n)).unwrap();
            rows.push(FinalizedTransfer {
                asset: Asset::Usdc,
                transfer: ChainTransfer {
                    network: Network::Base,
                    tx_hash: hash(id),
                    event_index: 0,
                    block_number: end.height,
                    block_timestamp: self.now,
                    token_contract: Some(
                        ReceivingAddress::parse(
                            Network::Base,
                            "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
                        )
                        .unwrap(),
                    ),
                    from: parse(9),
                    to: parse(id),
                    amount: BaseUnits::new(amount).unwrap(),
                    success: true,
                },
            });
        }
        Ok(rows)
    }
}

async fn seed(pool: &Pool, count: i64) {
    let Pool::Sqlite(db) = pool else {
        unreachable!()
    };
    sqlx::query("INSERT INTO merchants (id,name) VALUES ('m','test')")
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<$1)
        INSERT INTO payment_addresses(id,merchant_id,network,address,state)
        SELECT printf('%08d',i),'m','base',printf('0x%040x',i),'reserved' FROM n",
    )
    .bind(count)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO payments(id,merchant_id,external_id,idempotency_key,request_hash,network,
        asset,amount_base_units,status,receiving_address,checkout_token,expires_at,created_at)
        SELECT id,'m',id,id,'request','base','USDC','10','PENDING',address,printf('cs_%032d',id),
        '2026-01-01T00:00:00.000000+00:00','2025-01-01T00:00:00.000000+00:00' FROM payment_addresses")
        .execute(db).await.unwrap();
    sqlx::query("INSERT INTO scan_cursors (network,last_height,last_hash) VALUES ('base',1,$1)")
        .bind(hash(1).as_str())
        .execute(db)
        .await
        .unwrap();
}

#[tokio::test]
async fn boundary_change_rolls_back_then_restart_replays_once() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/test.db", dir.path().display());
    let pool = open(&url).await.unwrap();
    seed(&pool, 5).await;
    let Pool::Sqlite(db) = &pool else {
        unreachable!()
    };
    sqlx::raw_sql(
        "UPDATE payments SET expires_at='2027-01-01T00:00:00.000000+00:00' WHERE id < '00000004';
         UPDATE payments SET status='EXPIRED' WHERE id='00000005';
         UPDATE payment_addresses SET state='used' WHERE id='00000005';
         INSERT INTO payment_addresses(id,merchant_id,network,address,state)
         VALUES ('spare','m','base',printf('0x%040x',6),'available');",
    )
    .execute(db)
    .await
    .unwrap();
    let now = DateTime::from_timestamp(1_780_000_000, 0).unwrap();
    let mut scanner = Blocks {
        head: 2,
        now,
        change_after_read: true,
        read: AtomicBool::new(false),
    };
    assert!(
        scan_finalized_once(&pool, &scanner, now, URL)
            .await
            .is_err()
    );
    assert!(scanner.read.load(Ordering::SeqCst));
    let state: (i64, i64) = sqlx::query_as(
        "SELECT last_height,(SELECT count(*) FROM chain_transfers) FROM scan_cursors",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(state, (1, 0));
    db.close().await;
    let pool = open(&url).await.unwrap();
    scanner.change_after_read = false;
    scan_finalized_once(&pool, &scanner, now, URL)
        .await
        .unwrap();
    let Pool::Sqlite(db) = &pool else {
        unreachable!()
    };
    sqlx::query("UPDATE scan_cursors SET last_height=1,last_hash=$1")
        .bind(hash(1).as_str())
        .execute(db)
        .await
        .unwrap();
    scan_finalized_once(&pool, &scanner, now, URL)
        .await
        .unwrap();
    let states: Vec<String> = sqlx::query_scalar("SELECT status FROM payments ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap();
    assert_eq!(
        states,
        [
            "SUCCEEDED",
            "REVIEW_REQUIRED",
            "REVIEW_REQUIRED",
            "REVIEW_REQUIRED",
            "REVIEW_REQUIRED"
        ]
    );
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM chain_transfers),
        (SELECT count(*) FROM payment_reviews), (SELECT count(*) FROM outbox_events WHERE event_type='payment.succeeded')")
        .fetch_one(db).await.unwrap();
    assert_eq!(counts, (5, 4, 1));
}

#[tokio::test]
async fn backlog_expires_in_bounded_batches_after_finality() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open(&format!("sqlite://{}/test.db", dir.path().display()))
        .await
        .unwrap();
    seed(&pool, 501).await;
    let Pool::Sqlite(db) = &pool else {
        unreachable!()
    };
    let now = DateTime::from_timestamp(1_780_000_000, 0).unwrap();
    let mut scanner = Blocks {
        head: 1,
        now: now - TimeDelta::days(200),
        change_after_read: false,
        read: AtomicBool::new(false),
    };
    for expected in [0, 500, 501, 501] {
        scan_finalized_once(&pool, &scanner, now, URL)
            .await
            .unwrap();
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM payments WHERE status='EXPIRED'),
            (SELECT count(*) FROM outbox_events WHERE event_type='payment.expired')",
        )
        .fetch_one(db)
        .await
        .unwrap();
        assert_eq!(counts, (expected, expected));
        scanner.now = now;
    }
}

#[tokio::test]
async fn exhausted_delivery_requires_replay_and_health_changes_are_immediate() {
    use crabpay::{config::AppEnv, db::rpc_health, webhook::dispatch_once};
    let dir = tempfile::tempdir().unwrap();
    let pool = open(&format!("sqlite://{}/test.db", dir.path().display()))
        .await
        .unwrap();
    let Pool::Sqlite(db) = &pool else {
        unreachable!()
    };
    rpc_health::reset(&pool, &[(Network::Base, 1)])
        .await
        .unwrap();
    rpc_health::record(&pool, Network::Base, 0, true)
        .await
        .unwrap();
    let before: String = sqlx::query_scalar("SELECT checked_at FROM rpc_health")
        .fetch_one(db)
        .await
        .unwrap();
    rpc_health::record(&pool, Network::Base, 0, true)
        .await
        .unwrap();
    let after: String = sqlx::query_scalar("SELECT checked_at FROM rpc_health")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(before, after);
    rpc_health::record(&pool, Network::Base, 0, false)
        .await
        .unwrap();
    let state: String = sqlx::query_scalar("SELECT status FROM rpc_health")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(state, "unavailable");
    sqlx::raw_sql(
        "INSERT INTO merchants(id,name) VALUES ('m','test');
       INSERT INTO webhook_endpoints(id,merchant_id,url,signing_secret)
         VALUES ('w','m','http://localhost','test');
       INSERT INTO outbox_events(id,merchant_id,aggregate_type,aggregate_id,event_type,payload)
         VALUES ('e','m','payment','p','payment.expired','{}');",
    )
    .execute(db)
    .await
    .unwrap();
    let now = Utc::now();
    for (seconds, max_attempts, expected) in [(0, 2, 1), (0, 2, 1), (2, 2, 2), (60, 5, 2)] {
        dispatch_once(
            &pool,
            AppEnv::Production,
            max_attempts,
            now + TimeDelta::seconds(seconds),
        )
        .await
        .unwrap();
        let attempts: i64 = sqlx::query_scalar("SELECT attempt_count FROM webhook_deliveries")
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(attempts, expected);
    }
    sqlx::query("UPDATE webhook_deliveries SET attempts_in_cycle=0,next_attempt_at=$1")
        .bind(now)
        .execute(db)
        .await
        .unwrap();
    dispatch_once(&pool, AppEnv::Production, 2, now)
        .await
        .unwrap();
    let attempts: i64 = sqlx::query_scalar("SELECT attempt_count FROM webhook_deliveries")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(attempts, 3);
}

#[tokio::test]
async fn checkout_expiry_resumes_in_order_without_duplicate_events() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open(&format!("sqlite://{}/test.db", dir.path().display()))
        .await
        .unwrap();
    let Pool::Sqlite(db) = &pool else {
        unreachable!()
    };
    sqlx::raw_sql("INSERT INTO merchants(id,name) VALUES ('m','test');
        WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<101)
        INSERT INTO checkout_sessions(id,merchant_id,public_token,status,success_url,currency,minor_units,
            amount_subtotal,amount_total,expires_at,idempotency_key,request_hash)
        SELECT printf('csess_%026d',i),'m',printf('chk_%032x',i),'open','https://example.test','usdc',2,
            100,100,'2020-01-01T00:00:00.000000+00:00',printf('key%d',i),'hash' FROM n;")
        .execute(db).await.unwrap();
    for expected in [100, 101, 101] {
        crabpay::db::checkout::expire_unselected_sessions(&pool, Utc::now(), URL)
            .await
            .unwrap();
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM checkout_sessions WHERE status='expired'),
            (SELECT count(*) FROM outbox_events WHERE event_type='checkout.session.expired')",
        )
        .fetch_one(db)
        .await
        .unwrap();
        assert_eq!(counts, (expected, expected));
    }
}
