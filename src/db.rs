//! SQLite connection pools and migrations.
//!
//! SQLite allows a single writer at a time, so writes go through a pool with
//! exactly one connection while reads use a small read-only pool.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

#[derive(Clone, Debug)]
pub struct Db {
    pub read: SqlitePool,
    pub write: SqlitePool,
}

fn base_options(path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(path)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5))
}

/// Open the database (creating it if needed), back it up if migrations are
/// pending, run migrations, and return the read/write pools.
pub async fn open(path: &Path, backup_dir: &Path) -> anyhow::Result<Db> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create data directory {}", parent.display()))?;
    }

    let write = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(base_options(path).create_if_missing(true))
        .await
        .with_context(|| format!("cannot open database {}", path.display()))?;

    backup_before_migrations(&write, backup_dir).await?;
    MIGRATOR
        .run(&write)
        .await
        .context("database migration failed")?;

    let read = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(base_options(path).read_only(true))
        .await
        .context("cannot open read-only database pool")?;

    Ok(Db { read, write })
}

/// Number of migrations already applied (0 for a fresh database).
async fn applied_migrations(pool: &SqlitePool) -> anyhow::Result<i64> {
    let table_exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_one(pool)
    .await?;
    if table_exists == 0 {
        return Ok(0);
    }
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE success = 1")
            .fetch_one(pool)
            .await?,
    )
}

/// Before upgrading an existing database, write a consistent copy with
/// `VACUUM INTO` so a failed upgrade can be rolled back by hand.
async fn backup_before_migrations(pool: &SqlitePool, backup_dir: &Path) -> anyhow::Result<()> {
    let applied = applied_migrations(pool).await?;
    let known = MIGRATOR.iter().count() as i64;
    if applied == 0 || applied >= known {
        return Ok(());
    }

    std::fs::create_dir_all(backup_dir)
        .with_context(|| format!("cannot create backup directory {}", backup_dir.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let target = backup_dir.join(format!("pre-migrate-{applied}-to-{known}-{stamp}.db"));

    sqlx::query("VACUUM INTO ?")
        .bind(target.to_string_lossy().into_owned())
        .execute(pool)
        .await
        .with_context(|| format!("pre-migration backup to {} failed", target.display()))?;
    tracing::info!(backup = %target.display(), "database backed up before migration");
    Ok(())
}

impl Db {
    /// A write transaction that takes SQLite's write lock at once
    /// (`BEGIN IMMEDIATE`), so a count read inside it cannot change before
    /// the transaction commits.
    pub async fn begin_immediate(
        &self,
    ) -> anyhow::Result<sqlx::Transaction<'static, sqlx::Sqlite>> {
        Ok(self.write.begin_with("BEGIN IMMEDIATE").await?)
    }

    /// Cheap liveness check used by `/healthz`.
    pub async fn ping(&self) -> anyhow::Result<()> {
        sqlx::query_scalar::<_, i64>("SELECT 1")
            .fetch_one(&self.read)
            .await?;
        Ok(())
    }

    /// Flush the WAL into the main file and truncate it.
    pub async fn checkpoint(&self) -> anyhow::Result<()> {
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.write)
            .await?;
        Ok(())
    }

    /// Let SQLite refresh query-planner statistics (`PRAGMA optimize`).
    pub async fn optimize(&self) -> anyhow::Result<()> {
        sqlx::query("PRAGMA optimize").execute(&self.write).await?;
        Ok(())
    }

    /// Run `PRAGMA integrity_check`; true when it reports a single "ok".
    pub async fn integrity_check(&self) -> anyhow::Result<bool> {
        let rows: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_all(&self.read)
            .await?;
        Ok(rows == ["ok"])
    }

    /// Flush the WAL and close all connections.
    pub async fn close(&self) {
        let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.write)
            .await;
        self.read.close().await;
        self.write.close().await;
    }
}

/// A time in the stored timestamp format (`%Y-%m-%dT%H:%M:%fZ`, UTC,
/// milliseconds), so it compares correctly with SQLite's `strftime` values.
pub fn timestamp(t: jiff::Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// A fresh, migrated database in a temporary directory (tests only).
#[cfg(test)]
pub(crate) async fn test_db() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = open(&dir.path().join("t.db"), &dir.path().join("backups"))
        .await
        .expect("open test database");
    (dir, db)
}
