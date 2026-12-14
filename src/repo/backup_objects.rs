//! The remote objects this blog wrote, the packs each backup needs, and
//! the files already sent to each destination.

use std::collections::HashMap;

use anyhow::Context;
use sqlx::{SqliteConnection, SqliteExecutor};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;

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
