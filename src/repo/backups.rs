//! The backup tables: runs, the remote objects this blog wrote, the packs
//! each backup needs, the files already sent, and the content change
//! counter (`content_version`, bumped by triggers) that lets a scheduled
//! run skip when nothing changed.

use std::collections::HashMap;

use anyhow::Context;
use sqlx::{SqliteConnection, SqliteExecutor};

/// One backup attempt.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct RunRow {
    pub id: i64,
    pub kind: String,
    pub status: String,
    pub destination: String,
    pub stamp: Option<String>,
    pub db_bytes: i64,
    pub files_new: i64,
    /// Files that changed or vanished while read (sent by the next run).
    pub files_dropped: i64,
    pub bytes_sent: i64,
    pub removed: i64,
    pub freed_bytes: i64,
    pub error: Option<String>,
    pub started_by: Option<i64>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

/// What a run did, stored when it ends.
#[derive(Clone, Copy, Debug, Default)]
pub struct RunCounts {
    pub db_bytes: i64,
    pub files_new: i64,
    pub files_dropped: i64,
    pub bytes_sent: i64,
    pub removed: i64,
    pub freed_bytes: i64,
}

/// A remote object this blog wrote and has not deleted.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct ObjectRow {
    pub id: i64,
    pub destination: String,
    pub chain: String,
    pub kind: String,
    pub name: String,
    pub remote_id: Option<String>,
    pub stamp: String,
    pub size: i64,
    pub sha256: String,
    pub unreadable: bool,
}

/// An [`ObjectRow`] before it has an id.
#[derive(Clone, Debug)]
pub struct NewObject {
    pub destination: String,
    pub chain: String,
    pub kind: String,
    pub name: String,
    pub remote_id: Option<String>,
    pub stamp: String,
    pub size: i64,
    pub sha256: String,
    pub unreadable: bool,
}

/// A file already sent in the current chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SentFile {
    pub size: i64,
    pub mtime_ns: i64,
    pub pack_id: i64,
}

const RUN_COLUMNS: &str = "id, kind, status, destination, stamp, db_bytes, files_new, \
     files_dropped, bytes_sent, removed, freed_bytes, error, started_by, started_at, finished_at";

/// The change counter now.
pub async fn content_seq(db: impl SqliteExecutor<'_>) -> anyhow::Result<i64> {
    sqlx::query_scalar("SELECT seq FROM content_version WHERE id = 1")
        .fetch_one(db)
        .await
        .context("cannot read the content counter")
}

/// Count a change the triggers cannot see (files removed without a row
/// change).
pub async fn bump_content(db: impl SqliteExecutor<'_>) -> anyhow::Result<()> {
    sqlx::query("UPDATE content_version SET seq = seq + 1 WHERE id = 1")
        .execute(db)
        .await
        .context("cannot bump the content counter")?;
    Ok(())
}

/// Insert a `running` run; `None` when another run is already running (the
/// unique index `backup_runs_one_running`).
pub async fn insert_run(
    db: impl SqliteExecutor<'_>,
    kind: &str,
    destination: &str,
    started_by: Option<i64>,
) -> anyhow::Result<Option<i64>> {
    sqlx::query_scalar(
        "INSERT INTO backup_runs (kind, status, destination, started_by) \
         VALUES (?, 'running', ?, ?) ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(kind)
    .bind(destination)
    .bind(started_by)
    .fetch_optional(db)
    .await
    .context("cannot start a backup run")
}

/// The run in progress, if any.
pub async fn running_run(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs WHERE status = 'running'"
    )))
    .fetch_optional(db)
    .await
    .context("cannot read the running backup run")
}

/// End a run with its status, counts and the stamp or error.
pub async fn finish_run(
    db: impl SqliteExecutor<'_>,
    id: i64,
    status: &str,
    counts: &RunCounts,
    stamp: Option<&str>,
    error: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE backup_runs SET status = ?, db_bytes = ?, files_new = ?, files_dropped = ?, \
         bytes_sent = ?, removed = ?, freed_bytes = ?, stamp = ?, error = ?, \
         finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(status)
    .bind(counts.db_bytes)
    .bind(counts.files_new)
    .bind(counts.files_dropped)
    .bind(counts.bytes_sent)
    .bind(counts.removed)
    .bind(counts.freed_bytes)
    .bind(stamp)
    .bind(error)
    .bind(id)
    .execute(db)
    .await
    .context("cannot end a backup run")?;
    Ok(())
}

/// Mark the runs a stop left `running` as interrupted; returns how many.
pub async fn interrupt_running(db: impl SqliteExecutor<'_>) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "UPDATE backup_runs SET status = 'interrupted', \
         finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE status = 'running'",
    )
    .execute(db)
    .await
    .context("cannot mark the backup runs interrupted")?;
    Ok(done.rows_affected())
}

/// One page of runs, newest first (`page` from 1), and the total count.
pub async fn runs_page(
    db: &crate::db::Db,
    page: u32,
    per_page: u32,
) -> anyhow::Result<(Vec<RunRow>, i64)> {
    let offset = i64::from(page.saturating_sub(1)) * i64::from(per_page);
    let rows = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs ORDER BY started_at DESC, id DESC \
         LIMIT ? OFFSET ?"
    )))
    .bind(i64::from(per_page))
    .bind(offset)
    .fetch_all(&db.read)
    .await
    .context("cannot list the backup runs")?;
    let total = sqlx::query_scalar("SELECT COUNT(*) FROM backup_runs")
        .fetch_one(&db.read)
        .await
        .context("cannot count the backup runs")?;
    Ok((rows, total))
}

/// The newest run of a kind (`scheduled`, `manual`, `restore_check`).
pub async fn last_run(db: impl SqliteExecutor<'_>, kind: &str) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs WHERE kind = ? \
         ORDER BY started_at DESC, id DESC LIMIT 1"
    )))
    .bind(kind)
    .fetch_optional(db)
    .await
    .context("cannot read the last backup run")
}

/// One run.
pub async fn run_by_id(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(db)
    .await
    .context("cannot read a backup run")
}

/// The newest run of a kind started before run `before` (by id).
pub async fn previous_run(
    db: impl SqliteExecutor<'_>,
    kind: &str,
    before: i64,
) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs WHERE kind = ? AND id < ? \
         ORDER BY id DESC LIMIT 1"
    )))
    .bind(kind)
    .bind(before)
    .fetch_optional(db)
    .await
    .context("cannot read the previous backup run")
}

/// The newest finished backup run (scheduled or manual, not a restore
/// check), whatever its result.
pub async fn last_finished_backup(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs \
         WHERE kind IN ('scheduled', 'manual') AND status != 'running' \
         ORDER BY started_at DESC, id DESC LIMIT 1"
    )))
    .fetch_optional(db)
    .await
    .context("cannot read the last backup run")
}

/// The newest successful backup run (scheduled or manual).
pub async fn last_success(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<RunRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM backup_runs \
         WHERE kind IN ('scheduled', 'manual') AND status = 'success' \
         ORDER BY started_at DESC, id DESC LIMIT 1"
    )))
    .fetch_optional(db)
    .await
    .context("cannot read the last successful backup")
}

/// Delete the finished runs started before `cutoff` (an ISO timestamp);
/// returns how many.
pub async fn purge_runs_before(db: impl SqliteExecutor<'_>, cutoff: &str) -> anyhow::Result<u64> {
    let done = sqlx::query("DELETE FROM backup_runs WHERE started_at < ? AND status != 'running'")
        .bind(cutoff)
        .execute(db)
        .await
        .context("cannot purge old backup runs")?;
    Ok(done.rows_affected())
}

/// Record a remote object; returns its id.
pub async fn insert_object(conn: &mut SqliteConnection, new: &NewObject) -> anyhow::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO backup_objects \
         (destination, chain, kind, name, remote_id, stamp, size, sha256, unreadable) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(&new.destination)
    .bind(&new.chain)
    .bind(&new.kind)
    .bind(&new.name)
    .bind(&new.remote_id)
    .bind(&new.stamp)
    .bind(new.size)
    .bind(&new.sha256)
    .bind(new.unreadable)
    .fetch_one(conn)
    .await
    .with_context(|| format!("cannot record the backup object {}", new.name))
}

/// Forget a remote object (its manifest links go with it).
pub async fn delete_object(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM backup_objects WHERE id = ?")
        .bind(id)
        .execute(db)
        .await
        .context("cannot forget a backup object")?;
    Ok(())
}

/// The manifests of a destination, oldest first.
pub async fn manifests(
    db: impl SqliteExecutor<'_>,
    destination: &str,
) -> anyhow::Result<Vec<ObjectRow>> {
    objects_of_kind(db, destination, "manifest").await
}

/// The objects of a kind at a destination, oldest first.
pub async fn objects_of_kind(
    db: impl SqliteExecutor<'_>,
    destination: &str,
    kind: &str,
) -> anyhow::Result<Vec<ObjectRow>> {
    sqlx::query_as(
        "SELECT id, destination, chain, kind, name, remote_id, stamp, size, sha256, unreadable \
         FROM backup_objects WHERE destination = ? AND kind = ? ORDER BY stamp, id",
    )
    .bind(destination)
    .bind(kind)
    .fetch_all(db)
    .await
    .context("cannot list the backup objects")
}

/// Record the packs a manifest needs.
pub async fn link_manifest_packs(
    conn: &mut SqliteConnection,
    manifest_id: i64,
    pack_ids: &[i64],
) -> anyhow::Result<()> {
    for pack_id in pack_ids {
        sqlx::query(
            "INSERT INTO backup_manifest_packs (manifest_id, pack_id) VALUES (?, ?) \
             ON CONFLICT DO NOTHING",
        )
        .bind(manifest_id)
        .bind(pack_id)
        .execute(&mut *conn)
        .await
        .context("cannot link a manifest to its pack")?;
    }
    Ok(())
}

/// The packs of a destination that none of the kept manifests needs.
pub async fn unreferenced_packs(
    db: impl SqliteExecutor<'_>,
    destination: &str,
    kept_manifest_ids: &[i64],
) -> anyhow::Result<Vec<ObjectRow>> {
    let kept = serde_json::to_string(kept_manifest_ids)?;
    sqlx::query_as(
        "SELECT id, destination, chain, kind, name, remote_id, stamp, size, sha256, unreadable \
         FROM backup_objects WHERE destination = ? AND kind = 'pack' AND id NOT IN \
         (SELECT pack_id FROM backup_manifest_packs \
          WHERE manifest_id IN (SELECT value FROM json_each(?))) \
         ORDER BY stamp, id",
    )
    .bind(destination)
    .bind(kept)
    .fetch_all(db)
    .await
    .context("cannot list the unreferenced packs")
}

/// The files already sent in the current chain, by path.
pub async fn sent_files(db: impl SqliteExecutor<'_>) -> anyhow::Result<HashMap<String, SentFile>> {
    let rows: Vec<(String, i64, i64, i64)> =
        sqlx::query_as("SELECT path, size, mtime_ns, pack_id FROM backup_files")
            .fetch_all(db)
            .await
            .context("cannot read the sent files")?;
    Ok(rows
        .into_iter()
        .map(|(path, size, mtime_ns, pack_id)| {
            (
                path,
                SentFile {
                    size,
                    mtime_ns,
                    pack_id,
                },
            )
        })
        .collect())
}

/// Record files sent in a pack: `(path, size, mtime_ns, pack_id)`.
pub async fn upsert_sent_files(
    conn: &mut SqliteConnection,
    files: &[(String, i64, i64, i64)],
) -> anyhow::Result<()> {
    for (path, size, mtime_ns, pack_id) in files {
        sqlx::query(
            "INSERT INTO backup_files (path, size, mtime_ns, pack_id) VALUES (?, ?, ?, ?) \
             ON CONFLICT(path) DO UPDATE SET size = excluded.size, \
             mtime_ns = excluded.mtime_ns, pack_id = excluded.pack_id",
        )
        .bind(path)
        .bind(size)
        .bind(mtime_ns)
        .bind(pack_id)
        .execute(&mut *conn)
        .await
        .context("cannot record a sent file")?;
    }
    Ok(())
}

/// Forget every sent file (a new chain starts).
pub async fn clear_sent_files(db: impl SqliteExecutor<'_>) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM backup_files")
        .execute(db)
        .await
        .context("cannot clear the sent files")?;
    Ok(())
}

/// Forget every object of `destination` with its manifest links, and every
/// sent file (a restore rebuilds them from the remote listing).
pub async fn forget_destination(
    conn: &mut SqliteConnection,
    destination: &str,
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM backup_files")
        .execute(&mut *conn)
        .await
        .context("cannot clear the sent files")?;
    sqlx::query(
        "DELETE FROM backup_manifest_packs WHERE manifest_id IN \
         (SELECT id FROM backup_objects WHERE destination = ?1) \
         OR pack_id IN (SELECT id FROM backup_objects WHERE destination = ?1)",
    )
    .bind(destination)
    .execute(&mut *conn)
    .await
    .context("cannot forget the manifest links")?;
    sqlx::query("DELETE FROM backup_objects WHERE destination = ?")
        .bind(destination)
        .execute(&mut *conn)
        .await
        .context("cannot forget the backup objects")?;
    Ok(())
}

/// Forget the objects of `destination` (with their manifest links) whose
/// chain does not start with `place`: they are at a place the backups no
/// longer go to.
pub async fn forget_other_places(
    conn: &mut SqliteConnection,
    destination: &str,
    place: &str,
) -> anyhow::Result<()> {
    const ELSEWHERE: &str = "SELECT id FROM backup_objects \
         WHERE destination = ?1 AND substr(chain, 1, length(?2)) != ?2";
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM backup_manifest_packs WHERE manifest_id IN ({ELSEWHERE}) \
         OR pack_id IN ({ELSEWHERE})"
    )))
    .bind(destination)
    .bind(place)
    .execute(&mut *conn)
    .await
    .context("cannot forget the manifest links of an earlier place")?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM backup_objects WHERE id IN ({ELSEWHERE})"
    )))
    .bind(destination)
    .bind(place)
    .execute(&mut *conn)
    .await
    .context("cannot forget the backup objects of an earlier place")?;
    Ok(())
}

/// Forget the files a pack holds (it is gone from the remote).
pub async fn clear_sent_files_for_pack(
    db: impl SqliteExecutor<'_>,
    pack_id: i64,
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM backup_files WHERE pack_id = ?")
        .bind(pack_id)
        .execute(db)
        .await
        .context("cannot clear the files of a pack")?;
    Ok(())
}

/// Bytes this blog holds at a destination.
pub async fn remote_bytes(db: impl SqliteExecutor<'_>, destination: &str) -> anyhow::Result<i64> {
    sqlx::query_scalar("SELECT COALESCE(SUM(size), 0) FROM backup_objects WHERE destination = ?")
        .bind(destination)
        .fetch_one(db)
        .await
        .context("cannot total the backup bytes")
}

/// How many objects of a kind this blog holds at a destination.
pub async fn count_objects(
    db: impl SqliteExecutor<'_>,
    destination: &str,
    kind: &str,
) -> anyhow::Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM backup_objects WHERE destination = ? AND kind = ?")
        .bind(destination)
        .bind(kind)
        .fetch_one(db)
        .await
        .context("cannot count the backup objects")
}

/// Whether an object of `destination` already uses `stamp`.
pub async fn stamp_taken(
    db: impl SqliteExecutor<'_>,
    destination: &str,
    stamp: &str,
) -> anyhow::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM backup_objects WHERE destination = ? AND stamp = ?)",
    )
    .bind(destination)
    .bind(stamp)
    .fetch_one(db)
    .await
    .context("cannot look up a backup stamp")
}

/// The objects with these ids, oldest first.
pub async fn objects_by_ids(
    db: impl SqliteExecutor<'_>,
    ids: &[i64],
) -> anyhow::Result<Vec<ObjectRow>> {
    let ids = serde_json::to_string(ids)?;
    sqlx::query_as(
        "SELECT id, destination, chain, kind, name, remote_id, stamp, size, sha256, unreadable \
         FROM backup_objects WHERE id IN (SELECT value FROM json_each(?)) ORDER BY stamp, id",
    )
    .bind(ids)
    .fetch_all(db)
    .await
    .context("cannot read the backup objects")
}

/// The packs a manifest needs.
pub async fn manifest_pack_ids(
    db: impl SqliteExecutor<'_>,
    manifest_id: i64,
) -> anyhow::Result<Vec<i64>> {
    sqlx::query_scalar("SELECT pack_id FROM backup_manifest_packs WHERE manifest_id = ?")
        .bind(manifest_id)
        .fetch_all(db)
        .await
        .context("cannot read the packs of a manifest")
}

/// Forget these sent files (gone from the data folder, or left out of the
/// last backup).
pub async fn delete_sent_files(
    conn: &mut SqliteConnection,
    paths: &[String],
) -> anyhow::Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    sqlx::query("DELETE FROM backup_files WHERE path IN (SELECT value FROM json_each(?))")
        .bind(serde_json::to_string(paths)?)
        .execute(conn)
        .await
        .context("cannot forget sent files")?;
    Ok(())
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::repo::{notifications, settings, users};

    async fn seq(db: &crate::db::Db) -> i64 {
        content_seq(&db.read).await.unwrap()
    }

    fn object(kind: &str, name: &str, stamp: &str) -> NewObject {
        NewObject {
            destination: "s3".into(),
            chain: "c".into(),
            kind: kind.into(),
            name: name.into(),
            remote_id: None,
            stamp: stamp.into(),
            size: 10,
            sha256: "00".into(),
            unreadable: false,
        }
    }

    async fn add(db: &crate::db::Db, kind: &str, name: &str, stamp: &str) -> i64 {
        let mut conn = db.write.acquire().await.unwrap();
        insert_object(&mut conn, &object(kind, name, stamp))
            .await
            .unwrap()
    }

    /// `users_content_update` names its columns by hand: every `users`
    /// column but `last_login_at` must be in it, or a change to a new
    /// column would not count as content for the backup job.
    #[tokio::test]
    async fn users_trigger_watches_every_column_but_last_login() {
        let (_dir, db) = test_db().await;
        let sql: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'users_content_update'",
        )
        .fetch_one(&db.read)
        .await
        .unwrap();
        let start = sql.find("UPDATE OF").expect("UPDATE OF") + "UPDATE OF".len();
        let end = sql.find(" ON users").expect("ON users");
        let mut watched: Vec<String> = sql[start..end]
            .split(',')
            .map(|c| c.trim().to_string())
            .collect();
        watched.sort();
        let mut columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('users')")
                .fetch_all(&db.read)
                .await
                .unwrap();
        columns.retain(|c| c != "last_login_at");
        columns.sort();
        assert_eq!(watched, columns);
    }

    #[tokio::test]
    async fn counter_bumps_on_content_tables() {
        let (_dir, db) = test_db().await;
        let before = seq(&db).await;
        let user = users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let after_user = seq(&db).await;
        assert!(after_user > before);
        crate::repo::posts::insert(&db.write, user).await.unwrap();
        assert!(seq(&db).await > after_user);
    }

    const CONTENT_TABLES: [&str; 11] = [
        "users",
        "user_identities",
        "posts",
        "post_revisions",
        "tags",
        "post_tags",
        "site_images",
        "themes",
        "html_page_versions",
        "media",
        "post_media",
    ];

    #[tokio::test]
    async fn every_content_table_has_insert_update_and_delete_triggers() {
        let (_dir, db) = test_db().await;
        let names: Vec<String> =
            sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'trigger'")
                .fetch_all(&db.read)
                .await
                .unwrap();
        for table in CONTENT_TABLES {
            for event in ["insert", "update", "delete"] {
                let name = format!("{table}_content_{event}");
                assert!(names.contains(&name), "missing trigger {name}");
            }
        }
        for event in ["insert", "update", "delete"] {
            let name = format!("settings_content_{event}");
            assert!(names.contains(&name), "missing trigger {name}");
        }
        assert_eq!(names.len(), CONTENT_TABLES.len() * 3 + 3);
    }

    #[tokio::test]
    async fn content_updates_and_deletes_bump() {
        let (_dir, db) = test_db().await;
        let user = users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let post = crate::repo::posts::insert(&db.write, user).await.unwrap();
        let before = seq(&db).await;
        sqlx::query("UPDATE posts SET updated_at = updated_at WHERE id = ?")
            .bind(post)
            .execute(&db.write)
            .await
            .unwrap();
        let updated = seq(&db).await;
        assert!(updated > before);
        sqlx::query("DELETE FROM posts WHERE id = ?")
            .bind(post)
            .execute(&db.write)
            .await
            .unwrap();
        assert!(seq(&db).await > updated);
    }

    #[tokio::test]
    async fn content_setting_update_and_delete_bump() {
        let (_dir, db) = test_db().await;
        let before = seq(&db).await;
        settings::set(&db.write, "site_title", "Một").await.unwrap();
        let inserted_or_updated = seq(&db).await;
        assert!(inserted_or_updated > before);
        settings::set(&db.write, "site_title", "Hai").await.unwrap();
        let updated = seq(&db).await;
        assert!(updated > inserted_or_updated);
        settings::delete(&db.write, "site_title").await.unwrap();
        assert!(seq(&db).await > updated);
    }

    #[tokio::test]
    async fn counter_ignores_noisy_settings() {
        let (_dir, db) = test_db().await;
        let before = seq(&db).await;
        for key in [
            "storage_snapshot",
            "alert_disk_level",
            "update_latest",
            "backup_keep",
        ] {
            settings::set(&db.write, key, "x").await.unwrap();
            settings::set(&db.write, key, "y").await.unwrap();
            settings::delete(&db.write, key).await.unwrap();
        }
        assert_eq!(seq(&db).await, before);
        settings::set(&db.write, "site_title", "Mới").await.unwrap();
        assert!(seq(&db).await > before);
    }

    #[tokio::test]
    async fn counter_ignores_sessions_and_notifications() {
        let (_dir, db) = test_db().await;
        let user = users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap();
        let before = seq(&db).await;
        sqlx::query(
            "INSERT INTO sessions (id, user_id, expires_at) VALUES ('s', ?, '2999-01-01T00:00:00Z')",
        )
        .bind(user)
        .execute(&db.write)
        .await
        .unwrap();
        notifications::insert(&db.write, "x.y", "info", &serde_json::json!({}), None)
            .await
            .unwrap();
        assert_eq!(seq(&db).await, before);
    }

    #[tokio::test]
    async fn bump_content_adds_one() {
        let (_dir, db) = test_db().await;
        let before = seq(&db).await;
        bump_content(&db.write).await.unwrap();
        assert_eq!(seq(&db).await, before + 1);
    }

    #[tokio::test]
    async fn one_running_run() {
        let (_dir, db) = test_db().await;
        let first = insert_run(&db.write, "manual", "s3", None).await.unwrap();
        assert!(first.is_some());
        assert!(
            insert_run(&db.write, "scheduled", "s3", None)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            running_run(&db.read).await.unwrap().unwrap().id,
            first.unwrap()
        );
        finish_run(
            &db.write,
            first.unwrap(),
            "success",
            &RunCounts::default(),
            Some("t"),
            None,
        )
        .await
        .unwrap();
        assert!(
            insert_run(&db.write, "scheduled", "s3", None)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn interrupt_running_marks_interrupted() {
        let (_dir, db) = test_db().await;
        let id = insert_run(&db.write, "manual", "s3", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(interrupt_running(&db.write).await.unwrap(), 1);
        assert_eq!(interrupt_running(&db.write).await.unwrap(), 0);
        let (runs, total) = runs_page(&db, 1, 10).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(runs[0].id, id);
        assert_eq!(runs[0].status, "interrupted");
        assert!(runs[0].finished_at.is_some());
    }

    #[tokio::test]
    async fn purge_removes_old_finished_runs_only() {
        let (_dir, db) = test_db().await;
        let id = insert_run(&db.write, "manual", "s3", None)
            .await
            .unwrap()
            .unwrap();
        finish_run(
            &db.write,
            id,
            "failed",
            &RunCounts::default(),
            None,
            Some("e"),
        )
        .await
        .unwrap();
        let running = insert_run(&db.write, "manual", "s3", None)
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE backup_runs SET started_at = '2000-01-01T00:00:00.000Z'")
            .execute(&db.write)
            .await
            .unwrap();
        assert_eq!(
            purge_runs_before(&db.write, "2001-01-01T00:00:00.000Z")
                .await
                .unwrap(),
            1
        );
        assert_eq!(running_run(&db.read).await.unwrap().unwrap().id, running);
        assert!(last_run(&db.read, "scheduled").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn unreferenced_packs_excludes_linked() {
        let (_dir, db) = test_db().await;
        let m1 = add(&db, "manifest", "m1", "1").await;
        let m2 = add(&db, "manifest", "m2", "2").await;
        let a = add(&db, "pack", "a", "1").await;
        let b = add(&db, "pack", "b", "1").await;
        let c = add(&db, "pack", "c", "2").await;
        let mut conn = db.write.acquire().await.unwrap();
        link_manifest_packs(&mut conn, m1, &[a, b]).await.unwrap();
        link_manifest_packs(&mut conn, m2, &[a, c]).await.unwrap();
        drop(conn);
        let ids = |rows: Vec<ObjectRow>| rows.into_iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(
            ids(unreferenced_packs(&db.read, "s3", &[m2]).await.unwrap()),
            vec![b]
        );
        assert_eq!(
            ids(unreferenced_packs(&db.read, "s3", &[m1, m2]).await.unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(
            ids(unreferenced_packs(&db.read, "drive", &[m2]).await.unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(manifests(&db.read, "s3").await.unwrap().len(), 2);
        assert_eq!(remote_bytes(&db.read, "s3").await.unwrap(), 50);
        // Forgetting a manifest drops its links.
        delete_object(&db.write, m1).await.unwrap();
        assert_eq!(
            ids(unreferenced_packs(&db.read, "s3", &[m2]).await.unwrap()),
            vec![b]
        );
    }

    #[tokio::test]
    async fn sent_files_round_trip() {
        let (_dir, db) = test_db().await;
        let pack = add(&db, "pack", "a", "1").await;
        let mut conn = db.write.acquire().await.unwrap();
        upsert_sent_files(&mut conn, &[("media/x".into(), 5, 7, pack)])
            .await
            .unwrap();
        upsert_sent_files(&mut conn, &[("media/x".into(), 6, 8, pack)])
            .await
            .unwrap();
        drop(conn);
        let sent = sent_files(&db.read).await.unwrap();
        assert_eq!(
            sent["media/x"],
            SentFile {
                size: 6,
                mtime_ns: 8,
                pack_id: pack
            }
        );
        clear_sent_files_for_pack(&db.write, pack).await.unwrap();
        assert!(sent_files(&db.read).await.unwrap().is_empty());
        clear_sent_files(&db.write).await.unwrap();
    }

    async fn run(db: &crate::db::Db, kind: &str, status: &str) -> i64 {
        let id = insert_run(&db.write, kind, "s3", None)
            .await
            .unwrap()
            .unwrap();
        finish_run(&db.write, id, status, &RunCounts::default(), None, None)
            .await
            .unwrap();
        id
    }

    #[tokio::test]
    async fn last_finished_and_last_success_skip_checks_and_running() {
        let (_dir, db) = test_db().await;
        assert!(last_finished_backup(&db.read).await.unwrap().is_none());
        assert!(last_success(&db.read).await.unwrap().is_none());
        let ok = run(&db, "scheduled", "success").await;
        let failed = run(&db, "manual", "failed").await;
        run(&db, "restore_check", "success").await;
        insert_run(&db.write, "scheduled", "s3", None)
            .await
            .unwrap();
        assert_eq!(
            last_finished_backup(&db.read).await.unwrap().unwrap().id,
            failed
        );
        assert_eq!(last_success(&db.read).await.unwrap().unwrap().id, ok);
    }

    #[tokio::test]
    async fn count_objects_by_destination_and_kind() {
        let (_dir, db) = test_db().await;
        add(&db, "manifest", "m1", "1").await;
        add(&db, "manifest", "m2", "2").await;
        add(&db, "pack", "p1", "1").await;
        assert_eq!(count_objects(&db.read, "s3", "manifest").await.unwrap(), 2);
        assert_eq!(count_objects(&db.read, "s3", "pack").await.unwrap(), 1);
        assert_eq!(
            count_objects(&db.read, "drive", "manifest").await.unwrap(),
            0
        );
    }
}
