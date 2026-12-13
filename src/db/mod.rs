pub mod checkout;
pub(crate) mod query;
pub mod rpc_health;
pub mod worker_guard;

use std::time::Duration;

use sqlx::pool::PoolConnection;
use sqlx::postgres::PgPoolOptions;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{PgPool, Postgres, Sqlite, SqlitePool};

/// Database shared by the API and worker.
#[derive(Clone, Debug)]
pub enum Pool {
    Postgres(PgPool),
    Sqlite(SqlitePool),
}

impl From<PgPool> for Pool {
    fn from(pool: PgPool) -> Self {
        Self::Postgres(pool)
    }
}

pub(crate) enum Connection {
    Postgres(PoolConnection<Postgres>),
    Sqlite(PoolConnection<Sqlite>),
}

pub(crate) enum Transaction<'a> {
    Postgres(sqlx::Transaction<'a, Postgres>),
    Sqlite(sqlx::Transaction<'a, Sqlite>),
}

impl Pool {
    pub(crate) async fn acquire(&self) -> Result<Connection, sqlx::Error> {
        match self {
            Self::Postgres(pool) => Ok(Connection::Postgres(pool.acquire().await?)),
            Self::Sqlite(pool) => Ok(Connection::Sqlite(pool.acquire().await?)),
        }
    }

    pub(crate) async fn begin(&self) -> Result<Transaction<'_>, sqlx::Error> {
        match self {
            Self::Postgres(pool) => Ok(Transaction::Postgres(pool.begin().await?)),
            // Serialize writers across the API and worker before reading data to update.
            Self::Sqlite(pool) => Ok(Transaction::Sqlite(
                pool.begin_with("BEGIN IMMEDIATE").await?,
            )),
        }
    }
}

impl Transaction<'_> {
    pub(crate) async fn commit(self) -> Result<(), sqlx::Error> {
        match self {
            Self::Postgres(tx) => tx.commit().await,
            Self::Sqlite(tx) => tx.commit().await,
        }
    }
}

/// Connects and applies migrations for the database selected by the URL scheme.
///
/// # Errors
/// Returns a connection or migration error on startup failure.
pub async fn open(database_url: &str) -> Result<Pool, DbError> {
    if !database_url.starts_with("sqlite:") {
        return connect_and_migrate(database_url).await.map(Pool::Postgres);
    }
    let options = database_url
        .parse::<SqliteConnectOptions>()
        .map_err(|_| DbError::Connect)?
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(10));

    let pool = connect_sqlite(options).await?;

    // Use the same write lock as application transactions to serialize API and worker migrations.
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| DbError::Migrate)?;
    sqlx::migrate!("./migrations/sqlite")
        .run_direct(None, &mut *tx, false)
        .await
        .map_err(|err| {
            tracing::error!(error = %err, "SQLite migration failed");
            DbError::Migrate
        })?;
    tx.commit().await.map_err(|_| DbError::Migrate)?;
    Ok(Pool::Sqlite(pool))
}

async fn connect_sqlite(options: SqliteConnectOptions) -> Result<SqlitePool, DbError> {
    for attempt in 1..=10 {
        match SqlitePoolOptions::new()
            .max_connections(5)
            .acquire_timeout(Duration::from_secs(15))
            .connect_with(options.clone())
            .await
        {
            Ok(pool) => return Ok(pool),
            // Setting WAL on a new file can race with the other process opening it.
            Err(err) if attempt < 10 && sqlite_busy(&err) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(_) => {
                tracing::error!("SQLite connection failed");
                return Err(DbError::Connect);
            }
        }
    }
    Err(DbError::Connect)
}

fn sqlite_busy(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(|err| err.code())
        .and_then(|code| code.parse::<u32>().ok())
        .is_some_and(|code| matches!(code & 0xff, 5 | 6))
}

/// Database startup failure. Connection strings are excluded from startup diagnostics.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database connection failed")]
    Connect,
    #[error("database migration failed")]
    Migrate,
    #[error("database query failed")]
    Query,
    #[error("database is assigned to a different deployment mode or contains live data")]
    DeploymentMode,
}

/// Connects with a short retry and applies pending migrations.
///
/// # Errors
///
/// Returns [`DbError::Connect`] when Postgres does not accept a connection,
/// or [`DbError::Migrate`] when a migration fails.
pub async fn connect_and_migrate(database_url: &str) -> Result<PgPool, DbError> {
    let pool = connect_with_retry(database_url).await?;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .map_err(|err| {
            tracing::error!(error = %err, "migration failed");
            DbError::Migrate
        })?;
    Ok(pool)
}

/// Binds an initialized database to live or demo use before either process starts.
pub async fn verify_deployment_mode(pool: &Pool, demo: bool) -> Result<(), DbError> {
    let mut tx = pool.begin().await.map_err(|_| DbError::Query)?;
    // Serialize API and worker startup even before a mode has been assigned.
    if let Transaction::Postgres(tx) = &mut tx {
        sqlx::query("LOCK TABLE deployment_mode IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut **tx)
            .await
            .map_err(|_| DbError::Query)?;
    }
    let current: Option<String> = query::query_scalar("SELECT mode FROM deployment_mode")
        .fetch_optional(&mut tx)
        .await
        .map_err(|_| DbError::Query)?;
    let required = if demo { "demo" } else { "live" };
    if current.as_deref() == Some(required) {
        return Ok(());
    }
    if current.is_some() {
        return Err(DbError::DeploymentMode);
    }
    if demo {
        let previously_used: bool = query::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM merchants) OR EXISTS (SELECT 1 FROM scan_cursors)
                 OR EXISTS (SELECT 1 FROM chain_transfers)",
        )
        .fetch_one(&mut tx)
        .await
        .map_err(|_| DbError::Query)?;
        if previously_used {
            return Err(DbError::DeploymentMode);
        }
    }
    query::query("INSERT INTO deployment_mode (mode) VALUES ($1)")
        .bind(required)
        .execute(&mut tx)
        .await
        .map_err(|_| DbError::Query)?;
    tx.commit().await.map_err(|_| DbError::Query)
}

/// Runs `SELECT 1`.
///
/// # Errors
///
/// Returns [`DbError::Query`] when the database does not answer.
pub async fn is_ready(pool: &Pool) -> Result<(), DbError> {
    query::query("SELECT 1")
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|_| DbError::Query)
}

async fn connect_with_retry(database_url: &str) -> Result<PgPool, DbError> {
    for attempt in 1..=10 {
        match PgPoolOptions::new()
            .max_connections(5)
            .acquire_timeout(Duration::from_secs(5))
            .connect(database_url)
            .await
        {
            Ok(pool) => return Ok(pool),
            Err(_) => {
                tracing::warn!(attempt, "database is not ready");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
    tracing::error!("database connection failed after ten attempts");
    Err(DbError::Connect)
}
