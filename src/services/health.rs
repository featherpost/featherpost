//! Whether the blog can serve: the database answers and the data disk
//! takes a write. `/healthz` and the heartbeat ask the same check.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::db::Db;

/// What stops the blog from serving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Problem {
    /// The database does not answer.
    Database,
    /// The data disk takes no write (full, read-only or gone).
    Disk,
}

impl Problem {
    /// The reason as `/healthz` and the heartbeat name it.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Database => "database",
            Self::Disk => "disk",
        }
    }
}

/// Numbers the probe files, so checks running at the same time (Docker's
/// and a monitor's) never remove each other's file.
static PROBE: AtomicU64 = AtomicU64::new(0);

/// Ask the database for one row, then write and remove a 2-byte file in
/// `tmp_dir` (made if missing). The cause of a failure is logged.
pub(crate) async fn check(db: &Db, tmp_dir: PathBuf) -> Result<(), Problem> {
    if let Err(err) = db.ping().await {
        tracing::error!(error = %err, "health check: database unavailable");
        return Err(Problem::Database);
    }
    let number = PROBE.fetch_add(1, Ordering::Relaxed);
    let probe = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        std::fs::create_dir_all(&tmp_dir)?;
        let file = tmp_dir.join(format!(".healthz-{number}"));
        std::fs::write(&file, b"ok")?;
        std::fs::remove_file(&file)
    })
    .await;
    match probe {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => {
            tracing::error!(error = %err, "health check: the data disk takes no write");
            Err(Problem::Disk)
        }
        Err(err) => {
            tracing::error!(error = %err, "health check: the disk probe stopped");
            Err(Problem::Disk)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_healthy_blog_passes_and_leaves_no_file() {
        let (dir, db) = crate::db::test_db().await;
        let tmp = dir.path().join("tmp");
        let mut checks = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let (db, tmp) = (db.clone(), tmp.clone());
            checks.spawn(async move { check(&db, tmp).await });
        }
        for result in checks.join_all().await {
            assert_eq!(result, Ok(()));
        }
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_disk_that_takes_no_write_is_reported() {
        let (dir, db) = crate::db::test_db().await;
        // A file where the folder should be: the folder cannot be made.
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"").unwrap();
        assert_eq!(check(&db, blocked).await, Err(Problem::Disk));
        assert_eq!(Problem::Disk.as_str(), "disk");
    }

    #[tokio::test]
    async fn a_closed_database_is_reported() {
        let (dir, db) = crate::db::test_db().await;
        db.close().await;
        assert_eq!(
            check(&db, dir.path().join("tmp")).await,
            Err(Problem::Database)
        );
        assert_eq!(Problem::Database.as_str(), "database");
    }
}
