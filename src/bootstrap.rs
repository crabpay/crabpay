use crate::db::Pool;

use crate::config::{AppEnv, ConfigError, Settings};
use crate::db::{DbError, open, verify_deployment_mode};
use crate::telemetry::init_tracing;

/// Loads settings, starts tracing, and migrates the database.
///
/// # Errors
///
/// Returns a configuration or database error. The database URL is not included.
pub async fn bootstrap() -> Result<(Settings, Pool), BootstrapError> {
    let settings = Settings::from_env()?;
    init_tracing(settings.app_env);
    let pool = open(&settings.database_url).await?;
    verify_deployment_mode(&pool, settings.app_env == AppEnv::Demo).await?;
    Ok((settings, pool))
}

/// Startup failure before the server accepts traffic.
#[derive(Debug, thiserror::Error)]
pub enum BootstrapError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Database(#[from] DbError),
}
