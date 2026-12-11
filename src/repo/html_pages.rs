//! The `html_page_versions` table: the uploaded versions of HTML posts.

use anyhow::Context;
use sqlx::SqliteExecutor;

/// One stored version.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct VersionRow {
    pub id: i64,
    pub post_id: i64,
    pub version: i64,
    pub entry_file: String,
    pub file_count: i64,
    pub size_bytes: i64,
    pub sha256: String,
    /// JSON array of the paths that were not stored.
    pub skipped: String,
    /// Words of the entry page's visible text.
    pub word_count: i64,
    /// The start of that text (at most 300 characters).
    pub excerpt: String,
    pub created_at: String,
    pub created_by: Option<i64>,
}

/// What [`insert`] writes.
pub struct NewVersion<'a> {
    pub post_id: i64,
    pub version: i64,
    pub entry_file: &'a str,
    pub file_count: i64,
    pub size_bytes: i64,
    pub sha256: &'a str,
    pub skipped: &'a str,
    pub word_count: i64,
    pub excerpt: &'a str,
    pub created_by: Option<i64>,
}

const COLUMNS: &str = "id, post_id, version, entry_file, file_count, size_bytes, sha256, \
                       skipped, word_count, excerpt, created_at, created_by";

/// Insert a version; returns its ID.
pub async fn insert(db: impl SqliteExecutor<'_>, v: &NewVersion<'_>) -> anyhow::Result<i64> {
    let done = sqlx::query(
        "INSERT INTO html_page_versions \
         (post_id, version, entry_file, file_count, size_bytes, sha256, skipped, word_count, \
         excerpt, created_by) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(v.post_id)
    .bind(v.version)
    .bind(v.entry_file)
    .bind(v.file_count)
    .bind(v.size_bytes)
    .bind(v.sha256)
    .bind(v.skipped)
    .bind(v.word_count)
    .bind(v.excerpt)
    .bind(v.created_by)
    .execute(db)
    .await
    .with_context(|| format!("cannot record version {} of post {}", v.version, v.post_id))?;
    Ok(done.last_insert_rowid())
}

/// The number the next version of `post_id` gets (1 for the first).
pub async fn next_version(db: impl SqliteExecutor<'_>, post_id: i64) -> anyhow::Result<i64> {
    sqlx::query_scalar(
        "SELECT COALESCE(MAX(version), 0) + 1 FROM html_page_versions WHERE post_id = ?",
    )
    .bind(post_id)
    .fetch_one(db)
    .await
    .with_context(|| format!("cannot number the next version of post {post_id}"))
}

/// Version `version` of `post_id`, if stored.
pub async fn find(
    db: impl SqliteExecutor<'_>,
    post_id: i64,
    version: i64,
) -> anyhow::Result<Option<VersionRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM html_page_versions WHERE post_id = ? AND version = ?"
    )))
    .bind(post_id)
    .bind(version)
    .fetch_optional(db)
    .await
    .with_context(|| format!("cannot read version {version} of post {post_id}"))
}

/// The version with this ID, if stored.
pub async fn find_by_id(
    db: impl SqliteExecutor<'_>,
    id: i64,
) -> anyhow::Result<Option<VersionRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM html_page_versions WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(db)
    .await
    .with_context(|| format!("cannot read HTML version {id}"))
}

/// Every version of `post_id`, newest first.
pub async fn list(db: impl SqliteExecutor<'_>, post_id: i64) -> anyhow::Result<Vec<VersionRow>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM html_page_versions WHERE post_id = ? ORDER BY version DESC"
    )))
    .bind(post_id)
    .fetch_all(db)
    .await
    .with_context(|| format!("cannot list the versions of post {post_id}"))
}

/// IDs of the HTML posts in the trash.
pub async fn trashed_post_ids(db: impl SqliteExecutor<'_>) -> anyhow::Result<Vec<i64>> {
    sqlx::query_scalar("SELECT id FROM posts WHERE kind = 'html' AND deleted_at IS NOT NULL")
        .fetch_all(db)
        .await
        .context("cannot list trashed HTML posts")
}

/// Delete the versions of post `post_id` past its `keep` newest, never
/// its live version (the rule is in the statement itself); returns the
/// numbers and `size_bytes` of the deleted ones. Remove their folders
/// after the commit.
pub async fn delete_old(
    conn: &mut sqlx::SqliteConnection,
    post_id: i64,
    keep: i64,
) -> anyhow::Result<Vec<(i64, i64)>> {
    sqlx::query_as(
        "DELETE FROM html_page_versions WHERE post_id = ?1 \
           AND id IS NOT (SELECT current_html_version_id FROM posts WHERE id = ?1) \
           AND id NOT IN (SELECT id FROM html_page_versions \
             WHERE post_id = ?1 ORDER BY version DESC LIMIT ?2) \
         RETURNING version, size_bytes",
    )
    .bind(post_id)
    .bind(keep)
    .fetch_all(&mut *conn)
    .await
    .with_context(|| format!("cannot delete the old versions of post {post_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::repo::posts::tests::author;

    fn new(post_id: i64, version: i64) -> NewVersion<'static> {
        NewVersion {
            post_id,
            version,
            entry_file: "index.html",
            file_count: 1,
            size_bytes: 10,
            sha256: "ab",
            skipped: "[]",
            word_count: 3,
            excerpt: "a b c",
            created_by: None,
        }
    }

    #[tokio::test]
    async fn versions_are_numbered_listed_and_cascade() {
        let (_dir, db) = test_db().await;
        let user = author(&db).await;
        let post = crate::repo::posts::insert_html(&db.write, user)
            .await
            .unwrap();
        assert_eq!(next_version(&db.read, post).await.unwrap(), 1);
        let a = insert(&db.write, &new(post, 1)).await.unwrap();
        assert!(insert(&db.write, &new(post, 1)).await.is_err());
        insert(&db.write, &new(post, 2)).await.unwrap();
        assert_eq!(next_version(&db.read, post).await.unwrap(), 3);
        let rows = list(&db.read, post).await.unwrap();
        assert_eq!(rows.iter().map(|r| r.version).collect::<Vec<_>>(), [2, 1]);
        let row = find(&db.read, post, 1).await.unwrap().unwrap();
        assert_eq!(row.id, a);
        assert!(row.created_at.ends_with('Z'));
        assert_eq!((row.word_count, row.excerpt.as_str()), (3, "a b c"));
        assert_eq!(find_by_id(&db.read, a).await.unwrap().unwrap().version, 1);
        assert!(find(&db.read, post, 3).await.unwrap().is_none());
        crate::repo::posts::delete(&db.write, post).await.unwrap();
        assert!(list(&db.read, post).await.unwrap().is_empty());
    }
}
