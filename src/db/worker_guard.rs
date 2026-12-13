//! Prevent accidental concurrent workers on one database. No automatic failover.
use super::Pool;
use anyhow::{Context, ensure};
use sqlx::Connection;
use std::{fs::File, time::Duration};

pub enum WorkerGuard {
    Sqlite(File),
    Postgres(Box<sqlx::PgConnection>),
}

impl WorkerGuard {
    /// Hold an OS file lock or a dedicated PostgreSQL session for the worker lifetime.
    pub async fn acquire(pool: &Pool) -> anyhow::Result<Self> {
        match pool {
            Pool::Sqlite(db) => {
                let path: String =
                    sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name = 'main'")
                        .fetch_one(db)
                        .await?;
                ensure!(
                    !path.is_empty(),
                    "worker requires a file-backed SQLite database"
                );
                let file = File::options()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(format!("{path}.worker.lock"))
                    .context("cannot open worker lock")?;
                file.try_lock()
                    .context("cannot lock database for worker, check for a running worker")?;
                Ok(Self::Sqlite(file))
            }
            Pool::Postgres(db) => {
                // Never return a connection holding a session lock to the pool.
                let mut conn = db.acquire().await?.detach();
                let acquired: bool =
                    sqlx::query_scalar("SELECT pg_try_advisory_lock(1129464144, 1)")
                        .fetch_one(&mut conn)
                        .await?;
                ensure!(acquired, "another worker already holds this database");
                Ok(Self::Postgres(Box::new(conn)))
            }
        }
    }

    pub async fn monitor(&mut self) -> anyhow::Result<()> {
        match self {
            Self::Sqlite(_) => std::future::pending().await,
            Self::Postgres(conn) => loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                tokio::time::timeout(Duration::from_secs(5), conn.ping())
                    .await
                    .context("worker lock heartbeat timed out")?
                    .context("worker lock connection lost")?;
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sqlite_excludes_a_second_worker_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}/guard.db", dir.path().display());
        let db = crate::db::open(&url).await.unwrap();
        let other = crate::db::open(&url).await.unwrap();
        let guard = WorkerGuard::acquire(&db).await.unwrap();
        assert!(WorkerGuard::acquire(&other).await.is_err());
        drop(guard);
        assert!(WorkerGuard::acquire(&other).await.is_ok());
    }
}
