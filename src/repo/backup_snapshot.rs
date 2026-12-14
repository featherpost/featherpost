//! The database copy a backup carries: made with `VACUUM INTO`, stripped
//! of what must not leave the server, and inspected before a restore.

use anyhow::Context;
use sqlx::{SqliteConnection, SqliteExecutor};

/// A consistent copy of the database at `to` (`VACUUM INTO`, which reads
/// only: run it on the read pool).
pub async fn vacuum_into(db: impl SqliteExecutor<'_>, to: &std::path::Path) -> anyhow::Result<()> {
    sqlx::query("VACUUM INTO ?")
        .bind(to.to_string_lossy().into_owned())
        .execute(db)
        .await
        .context("cannot copy the database")?;
    Ok(())
}

/// Remove what must not leave the machine from the database copy at `path`
/// (sessions, delivery errors) with `secure_delete` on, compact it, and
/// return the lines of its `PRAGMA integrity_check` (`["ok"]` when sound).
/// Uses its own connection to the copy.
pub async fn strip_snapshot(path: &std::path::Path) -> anyhow::Result<Vec<String>> {
    use sqlx::Connection as _;
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .foreign_keys(false);
    let mut conn = SqliteConnection::connect_with(&options)
        .await
        .context("cannot open the database copy")?;
    for statement in [
        "PRAGMA secure_delete = ON",
        "DELETE FROM sessions",
        "DELETE FROM notification_deliveries",
        "VACUUM",
    ] {
        sqlx::query(statement)
            .execute(&mut conn)
            .await
            .with_context(|| format!("cannot clean the database copy ({statement})"))?;
    }
    let rows: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(&mut conn)
        .await
        .context("cannot check the database copy")?;
    conn.close()
        .await
        .context("cannot close the database copy")?;
    Ok(rows)
}

/// What [`inspect_snapshot`] reads from a snapshot.
#[derive(Debug)]
pub struct SnapshotInfo {
    /// The rows of `PRAGMA integrity_check` (`["ok"]` when sound).
    pub integrity: Vec<String>,
    pub posts: i64,
    /// The newest migration applied to it (`None` when there is none).
    pub schema: Option<i64>,
}

/// Open a downloaded snapshot read-only: the rows of `PRAGMA
/// integrity_check`, the number of posts and the newest migration.
pub async fn inspect_snapshot(path: &std::path::Path) -> anyhow::Result<SnapshotInfo> {
    use sqlx::Connection as _;
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true);
    let mut conn = SqliteConnection::connect_with(&options)
        .await
        .context("cannot open the snapshot")?;
    let rows: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(&mut conn)
        .await
        .context("cannot check the snapshot")?;
    let posts = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(&mut conn)
        .await
        .context("cannot count the posts of the snapshot")?;
    let schema = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations WHERE success")
        .fetch_one(&mut conn)
        .await
        .context("cannot read the migrations of the snapshot")?;
    // Read-only: nothing to flush, so a failed close loses nothing.
    let _ = conn.close().await;
    Ok(SnapshotInfo {
        integrity: rows,
        posts,
        schema,
    })
}
