use std::time::Duration;

use axum::http::StatusCode;
use chrono::Utc;
use crabpay::api::{ApiState, probe_router};
use crabpay::chain::{EvmScanner, FinalizedScanner, TronScanner};
use crabpay::config::AppEnv;
use crabpay::db::{checkout::expire_unselected_sessions, rpc_health};
use crabpay::payment::demo::process_demo_simulations;
use crabpay::payment::recovery::check_next;
use crabpay::payment::{expire_unscanned_tron_payments, scan_finalized_once};
use crabpay::webhook::dispatch_once;
use crabpay::{bootstrap, shutdown_signal};
use tokio::net::TcpListener;
use tokio::time::{MissedTickBehavior, interval};
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("crabpay-worker: {err}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let (settings, pool) = bootstrap().await?;
    let mut guard = crabpay::db::worker_guard::WorkerGuard::acquire(&pool).await?;
    let scan_pool = pool.clone();
    let app = probe_router(ApiState::new(
        "crabpay-worker",
        pool,
        settings.public_base_url.clone(),
        settings.payment_expiry_seconds,
        settings.app_env,
    ))
    .layer(TimeoutLayer::with_status_code(
        StatusCode::REQUEST_TIMEOUT,
        Duration::from_secs(10),
    ))
    .layer(TraceLayer::new_for_http());
    let listener = TcpListener::bind(settings.worker_health_bind).await?;
    tracing::info!(
        env = %settings.app_env,
        network = %settings.tron_network,
        addr = %settings.worker_health_bind,
        "crabpay-worker listening"
    );

    let mut tron: Vec<Box<dyn FinalizedScanner>> = Vec::new();
    if let (Some(primary), Some(contract)) =
        (settings.tron_http_url, settings.usdt_contract_address)
    {
        for (priority, url) in std::iter::once(primary)
            .chain(settings.tron_rpc_fallbacks)
            .enumerate()
        {
            // The existing API key belongs to the primary provider.
            let key = if priority == 0 {
                settings.tronvia_api_key.as_deref()
            } else {
                None
            };
            tron.push(Box::new(TronScanner::new(
                url,
                key,
                settings.tron_network,
                contract.clone(),
            )?));
        }
    }
    let mut base: Vec<Box<dyn FinalizedScanner>> = Vec::new();
    if let Some(primary) = settings.base_rpc_url {
        for url in std::iter::once(primary).chain(settings.base_rpc_fallbacks) {
            base.push(Box::new(EvmScanner::base(url)?));
        }
    }
    let has_tron = !tron.is_empty();
    let interval_seconds = settings.scan_interval_seconds;
    let mut scanner_tasks = Vec::new();
    let networks: Vec<_> = [&tron, &base]
        .into_iter()
        .filter_map(|group| {
            group
                .first()
                .map(|scanner| (scanner.network(), group.len()))
        })
        .collect();
    rpc_health::reset(&scan_pool, &networks).await?;
    for scanners in [tron, base].into_iter().filter(|group| !group.is_empty()) {
        let network = scanners[0].network();
        let pool = scan_pool.clone();
        let public_base_url = settings.public_base_url.clone();
        scanner_tasks.push(tokio::spawn(async move {
            let mut tick = interval(Duration::from_secs(interval_seconds));
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                for (priority, scanner) in scanners.iter().enumerate() {
                    let result =
                        scan_finalized_once(&pool, scanner.as_ref(), Utc::now(), &public_base_url)
                            .await;
                    if rpc_health::record(&pool, network, priority, result.is_ok())
                        .await
                        .is_err()
                    {
                        tracing::warn!(%network, "RPC health update failed");
                    }
                    if let Err(err) = result {
                        tracing::warn!(%network, priority, error = %err, "finalized scan failed");
                        continue;
                    }
                    if let Err(err) =
                        check_next(&pool, scanner.as_ref(), Utc::now(), &public_base_url).await
                    {
                        tracing::warn!(%network, error = %err, "transaction check failed");
                    }
                    break;
                }
            }
        }));
    }
    let rate_pool = scan_pool.clone();
    let env = settings.app_env;
    let market = tokio::spawn(async move {
        let mut tick = interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Err(error) = crabpay::rates::refresh(&rate_pool, has_tron, env).await {
                tracing::warn!(%error, "market rate refresh failed");
            }
        }
    });
    let telegram = if settings.app_env != AppEnv::Demo {
        let telegram_pool = scan_pool.clone();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Some(tokio::spawn(async move {
            let mut tick = interval(Duration::from_secs(interval_seconds));
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if crabpay::telegram::dispatch(&telegram_pool, &client)
                    .await
                    .is_err()
                {
                    tracing::warn!("Telegram queue dispatch failed");
                }
            }
        }))
    } else {
        None
    };
    let delivery_pool = scan_pool.clone();
    let deliveries = tokio::spawn(async move {
        let mut tick = interval(Duration::from_secs(interval_seconds));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if let Err(err) = dispatch_once(
                &delivery_pool,
                settings.app_env,
                settings.webhook_max_attempts,
                Utc::now(),
            )
            .await
            {
                tracing::warn!(error = %err, "webhook dispatch failed");
            }
        }
    });
    let background = tokio::spawn(async move {
        let mut tick = interval(Duration::from_secs(interval_seconds));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let now = Utc::now();
            if settings.app_env == AppEnv::Demo
                && let Err(err) =
                    process_demo_simulations(&scan_pool, now, &settings.public_base_url).await
            {
                tracing::warn!(error = %err, "demo settlement failed");
            }
            if !has_tron
                && let Err(err) =
                    expire_unscanned_tron_payments(&scan_pool, now, &settings.public_base_url).await
            {
                tracing::warn!(error = %err, "payment expiry failed");
            }
            if let Err(err) =
                expire_unselected_sessions(&scan_pool, now, &settings.public_base_url).await
            {
                tracing::warn!(error = %err, "checkout session expiry failed");
            }
        }
    });
    let result: anyhow::Result<()> = tokio::select! {
        server = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()) => server.map_err(Into::into),
        lost = guard.monitor() => lost,
    };
    for task in scanner_tasks
        .into_iter()
        .chain(telegram)
        .chain([background, deliveries, market])
    {
        task.abort();
        let _ = task.await;
    }
    result
}
