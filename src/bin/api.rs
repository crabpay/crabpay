use std::net::SocketAddr;

use crabpay::api::{ApiState, provision_dev_api_key, router_with_middleware};
use crabpay::{bootstrap, shutdown_signal};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("crabpay-api: {err}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let (settings, pool) = bootstrap().await?;
    provision_dev_api_key(
        &pool,
        settings.app_env,
        settings.bootstrap_api_key.as_deref(),
    )
    .await?;
    let app = router_with_middleware(
        ApiState::new(
            "crabpay-api",
            pool,
            settings.public_base_url.clone(),
            settings.payment_expiry_seconds,
            settings.app_env,
        )
        .with_dashboard_registration(settings.dashboard_registration_open)
        .with_base(settings.base_rpc_url.is_some())
        .with_tron_scanner(
            (settings.tron_http_url.is_some() && settings.usdt_contract_address.is_some())
                .then_some(settings.tron_network),
        )
        .with_tron_usdt_contract(settings.usdt_contract_address),
    );
    let listener = TcpListener::bind(settings.api_bind).await?;
    tracing::info!(
        env = %settings.app_env,
        network = %settings.tron_network,
        addr = %settings.api_bind,
        "crabpay-api listening"
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}
