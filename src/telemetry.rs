use tracing_subscriber::EnvFilter;

use crate::config::AppEnv;

/// Starts logging. `RUST_LOG` overrides the default `info` filter.
/// A second call is ignored so tests can start a subscriber of their own.
pub fn init_tracing(env: AppEnv) {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn"));
    let result = match env {
        AppEnv::Production => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .json()
            .try_init(),
        AppEnv::Development | AppEnv::Test | AppEnv::Demo => {
            tracing_subscriber::fmt().with_env_filter(filter).try_init()
        }
    };
    let _ = result;
}

/// Resolves on Ctrl-C, or on SIGTERM on Unix.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("install Ctrl-C handler");
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install terminate handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}
