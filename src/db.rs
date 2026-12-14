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

/// How many pre-migration copies are kept; older ones are removed once a
/// new one is written.
const PRE_MIGRATE_KEEP: usize = 3;

/// Free disk space asked for on top of the copy's size, so the copy never
/// fills the disk the blog writes to.
const PRE_MIGRATE_MARGIN: u64 = 64 * 1024 * 1024;

/// Before upgrading an existing database, write a consistent copy with
/// `VACUUM INTO` so a failed upgrade can be rolled back by hand.
///
/// A migration that fails stops the start-up, and a container restarts
/// again and again: the copy for the same upgrade (`<applied>-to-<known>`)
/// is written once and found on the next starts. It is written under a
/// `.partial` name and renamed when complete, so a start-up killed while
/// copying never leaves a half copy that looks whole. There must be room
/// for it, and only the last [`PRE_MIGRATE_KEEP`] copies are kept.
async fn backup_before_migrations(pool: &SqlitePool, backup_dir: &Path) -> anyhow::Result<()> {
    let applied = applied_migrations(pool).await?;
    let known = MIGRATOR.iter().count() as i64;
    if applied == 0 || applied >= known {
        return Ok(());
    }

    std::fs::create_dir_all(backup_dir)
        .with_context(|| format!("cannot create backup directory {}", backup_dir.display()))?;
    let prefix = format!("pre-migrate-{applied}-to-{known}-");
    let copies = pre_migrate_copies(backup_dir)?;
    for (_, path) in &copies {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.ends_with(".partial") {
            // Left by a start-up that was killed while copying.
            let _ = std::fs::remove_file(path);
        } else if name.starts_with(&prefix) {
            tracing::info!(
                backup = %path.display(),
                "database already backed up before this migration"
            );
            return Ok(());
        }
    }

    // The copy is at most the database's pages.
    let db_bytes: i64 = sqlx::query_scalar(
        "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
    )
    .fetch_one(pool)
    .await?;
    let need = u64::try_from(db_bytes)
        .unwrap_or(0)
        .saturating_add(PRE_MIGRATE_MARGIN);
    let free = rustix::fs::statvfs(backup_dir)
        .map(|st| st.f_bavail.saturating_mul(st.f_frsize))
        .with_context(|| format!("cannot read the free space of {}", backup_dir.display()))?;
    if free < need {
        anyhow::bail!(
            "not enough disk space for the copy before the database upgrade: \
             {free} bytes free, {need} needed in {}",
            backup_dir.display()
        );
    }

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let target = backup_dir.join(format!("{prefix}{stamp}.db"));
    let partial = backup_dir.join(format!("{prefix}{stamp}.db.partial"));
    sqlx::query("VACUUM INTO ?")
        .bind(partial.to_string_lossy().into_owned())
        .execute(pool)
        .await
        .with_context(|| format!("pre-migration backup to {} failed", partial.display()))?;
    std::fs::rename(&partial, &target)
        .with_context(|| format!("cannot rename {}", partial.display()))?;
    tracing::info!(backup = %target.display(), "database backed up before migration");

    // Keep the newest copies (by modification time).
    let mut whole: Vec<_> = pre_migrate_copies(backup_dir)?
        .into_iter()
        .filter(|(_, p)| p.extension().is_some_and(|e| e == "db"))
        .collect();
    whole.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, old) in whole.into_iter().skip(PRE_MIGRATE_KEEP) {
        match std::fs::remove_file(&old) {
            Ok(()) => tracing::info!(backup = %old.display(), "old pre-migration copy removed"),
            Err(err) => tracing::warn!(%err, backup = %old.display(), "cannot remove an old copy"),
        }
    }
    Ok(())
}

/// The `pre-migrate-*` files in `backup_dir`, with their modification time.
fn pre_migrate_copies(
    backup_dir: &Path,
) -> anyhow::Result<Vec<(std::time::SystemTime, std::path::PathBuf)>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(backup_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("pre-migrate-") || !entry.file_type()?.is_file() {
            continue;
        }
        let modified = entry.metadata()?.modified()?;
        out.push((modified, entry.path()));
    }
    Ok(out)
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
        // Best effort on close: SQLite replays the WAL at the next open.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn copies(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|d| {
                d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// Mark the last migration as failed, like a broken upgrade: the next
    /// open sees it pending (and copies the database), then sqlx refuses
    /// the dirty migration. This does not depend on whether the last
    /// migration could run twice.
    async fn break_last_migration(path: &Path) {
        let pool = SqlitePoolOptions::new()
            .connect_with(base_options(path))
            .await
            .unwrap();
        sqlx::query("UPDATE _sqlx_migrations SET success = 0 WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    #[tokio::test]
    async fn a_failing_upgrade_is_copied_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blog.db");
        let backups = dir.path().join("backups");
        open(&path, &backups).await.unwrap().write.close().await;
        assert!(
            copies(&backups).is_empty(),
            "a fresh database is not copied"
        );
        break_last_migration(&path).await;

        // A start-up loop: every start fails, one copy only.
        for _ in 0..3 {
            assert!(open(&path, &backups).await.is_err());
        }
        let names = copies(&backups);
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].starts_with("pre-migrate-"), "{names:?}");
        assert!(names[0].ends_with(".db"), "{names:?}");
    }

    #[tokio::test]
    async fn half_copies_are_removed_and_only_three_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blog.db");
        let backups = dir.path().join("backups");
        open(&path, &backups).await.unwrap().write.close().await;
        break_last_migration(&path).await;
        // Copies from earlier upgrades, oldest first, and a half copy.
        std::fs::create_dir_all(&backups).unwrap();
        for n in 1..=4 {
            std::fs::write(
                backups.join(format!("pre-migrate-{n}-to-{}-1.db", n + 1)),
                b"x",
            )
            .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::write(backups.join("pre-migrate-9-to-10-1.db.partial"), b"x").unwrap();

        assert!(open(&path, &backups).await.is_err());
        let names = copies(&backups);
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(!names.iter().any(|n| n.ends_with(".partial")), "{names:?}");
        assert!(
            !names.iter().any(|n| n.starts_with("pre-migrate-1-to-2-")),
            "{names:?}"
        );
        assert!(
            !names.iter().any(|n| n.starts_with("pre-migrate-2-to-3-")),
            "{names:?}"
        );
    }
}
