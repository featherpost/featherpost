//! Saved versions of a rich-text post.

use anyhow::Context;
use sqlx::{SqliteConnection, SqliteExecutor};

/// A revision as stored.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct RevisionRow {
    pub id: i64,
    pub post_id: i64,
    pub title: String,
    pub content_json: String,
    pub body_html: String,
    pub body_text: String,
    /// JSON array of font names.
    pub fonts_used: String,
    pub word_count: i64,
    /// JSON array of `render::doc::Heading`.
    pub outline_json: String,
    pub is_autosave: bool,
    pub author_id: Option<i64>,
    pub created_at: String,
}

/// A line in the revision history.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct RevisionSummary {
    pub id: i64,
    pub title: String,
    pub is_autosave: bool,
    pub created_at: String,
}

/// Values for a new revision.
#[derive(Clone, Debug)]
pub struct NewRevision<'a> {
    pub post_id: i64,
    pub title: &'a str,
    pub content_json: &'a str,
    pub body_html: &'a str,
    pub body_text: &'a str,
    pub fonts_used: &'a str,
    pub word_count: u32,
    /// JSON array of `render::doc::Heading`.
    pub outline_json: &'a str,
    pub author_id: i64,
}

const COLUMNS: &str = "id, post_id, title, content_json, body_html, body_text, fonts_used, \
                       word_count, outline_json, is_autosave, author_id, created_at";

/// Insert a manual revision; returns its ID.
pub async fn insert(db: impl SqliteExecutor<'_>, rev: &NewRevision<'_>) -> anyhow::Result<i64> {
    insert_with_source(db, rev, None).await
}

/// Insert a manual revision noting where its content was imported from
/// (`import_source`, e.g. `bundle.zip:post.md`); returns its ID.
pub async fn insert_with_source(
    db: impl SqliteExecutor<'_>,
    rev: &NewRevision<'_>,
    import_source: Option<&str>,
) -> anyhow::Result<i64> {
    let done = sqlx::query(
        "INSERT INTO post_revisions \
         (post_id, title, content_json, body_html, body_text, fonts_used, word_count, outline_json, author_id, import_source) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(rev.post_id)
    .bind(rev.title)
    .bind(rev.content_json)
    .bind(rev.body_html)
    .bind(rev.body_text)
    .bind(rev.fonts_used)
    .bind(rev.word_count)
    .bind(rev.outline_json)
    .bind(rev.author_id)
    .bind(import_source)
    .execute(db)
    .await?;
    Ok(done.last_insert_rowid())
}

/// Write the post's single autosave revision, replacing the previous one;
/// returns its ID and the time it was written (RFC 3339, UTC).
pub async fn upsert_autosave(
    db: impl SqliteExecutor<'_>,
    rev: &NewRevision<'_>,
) -> anyhow::Result<(i64, String)> {
    Ok(sqlx::query_as(
        "INSERT INTO post_revisions \
         (post_id, title, content_json, body_html, body_text, fonts_used, word_count, outline_json, author_id, is_autosave) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1) \
         ON CONFLICT (post_id) WHERE is_autosave = 1 DO UPDATE SET \
         title = excluded.title, content_json = excluded.content_json, \
         body_html = excluded.body_html, body_text = excluded.body_text, \
         fonts_used = excluded.fonts_used, word_count = excluded.word_count, \
         outline_json = excluded.outline_json, author_id = excluded.author_id, \
         created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         RETURNING id, created_at",
    )
    .bind(rev.post_id)
    .bind(rev.title)
    .bind(rev.content_json)
    .bind(rev.body_html)
    .bind(rev.body_text)
    .bind(rev.fonts_used)
    .bind(rev.word_count)
    .bind(rev.outline_json)
    .bind(rev.author_id)
    .fetch_one(db)
    .await?)
}

pub async fn delete_autosave(db: impl SqliteExecutor<'_>, post_id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM post_revisions WHERE post_id = ? AND is_autosave = 1")
        .bind(post_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn find(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<Option<RevisionRow>> {
    let sql = format!("SELECT {COLUMNS} FROM post_revisions WHERE id = ?");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(db)
        .await?)
}

pub async fn find_autosave(
    db: impl SqliteExecutor<'_>,
    post_id: i64,
) -> anyhow::Result<Option<RevisionRow>> {
    let sql = format!("SELECT {COLUMNS} FROM post_revisions WHERE post_id = ? AND is_autosave = 1");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(post_id)
        .fetch_optional(db)
        .await?)
}

/// The post's revisions, newest first.
pub async fn list(
    db: impl SqliteExecutor<'_>,
    post_id: i64,
) -> anyhow::Result<Vec<RevisionSummary>> {
    Ok(sqlx::query_as(
        "SELECT id, title, is_autosave, created_at FROM post_revisions \
         WHERE post_id = ? ORDER BY id DESC",
    )
    .bind(post_id)
    .fetch_all(db)
    .await?)
}

/// The text bytes of a revision (`content_json` + `body_html` +
/// `body_text`, in bytes, not characters).
const TEXT_BYTES: &str = "(length(CAST(content_json AS BLOB)) \
     + length(CAST(body_html AS BLOB)) + length(CAST(body_text AS BLOB)))";

/// SQL rows `(post_id, bytes, kind)` (`kind`: `text` for a revision,
/// `html` for a version), keeping `?1` per post, of posts not in
/// the trash:
/// - each old manual revision: past the `?1` newest manual ones of its
///   post and not the post's current revision (the autosave is never one);
/// - each old HTML version: past the `?1` newest and not the live one.
fn old_rows() -> String {
    format!(
        "SELECT r.post_id, r.bytes, 'text' AS kind FROM (\
           SELECT r.id, r.post_id, {TEXT_BYTES} AS bytes, \
             ROW_NUMBER() OVER (PARTITION BY r.post_id ORDER BY r.id DESC) AS pos \
           FROM post_revisions r WHERE r.is_autosave = 0) r \
         JOIN posts p ON p.id = r.post_id \
         WHERE r.pos > ?1 AND r.id IS NOT p.current_revision_id AND p.deleted_at IS NULL \
         UNION ALL \
         SELECT v.post_id, v.size_bytes AS bytes, 'html' AS kind FROM (\
           SELECT v.id, v.post_id, v.size_bytes, \
             ROW_NUMBER() OVER (PARTITION BY v.post_id ORDER BY v.version DESC) AS pos \
           FROM html_page_versions v) v \
         JOIN posts p ON p.id = v.post_id \
         WHERE v.pos > ?1 AND v.id IS NOT p.current_html_version_id AND p.deleted_at IS NULL"
    )
}

/// A post with old revisions or versions to delete.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct PrunablePost {
    pub id: i64,
    pub title: String,
    pub kind: String,
    /// How many revisions (text) or versions (HTML) would go.
    pub count: i64,
    /// Their text bytes, or the versions' `size_bytes`.
    pub bytes: i64,
}

/// The posts not in the trash with more than `keep` manual revisions or
/// versions (beside the current one), with what would go.
pub async fn prunable_posts(
    db: impl SqliteExecutor<'_>,
    keep: i64,
) -> anyhow::Result<Vec<PrunablePost>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.id, p.title, p.kind, COUNT(*) AS count, SUM(o.bytes) AS bytes \
         FROM ({}) o JOIN posts p ON p.id = o.post_id GROUP BY p.id",
        old_rows()
    )))
    .bind(keep)
    .fetch_all(db)
    .await
    .context("cannot list the old revisions")
}

/// What [`prunable_posts`] would free in all, in one aggregate: the
/// revisions' text bytes (stored in the database) and the versions'
/// `size_bytes` (stored under `pages/`).
pub async fn prunable_bytes(db: impl SqliteExecutor<'_>, keep: i64) -> anyhow::Result<(i64, i64)> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT COALESCE(SUM(CASE WHEN o.kind = 'text' THEN o.bytes END), 0), \
                COALESCE(SUM(CASE WHEN o.kind = 'html' THEN o.bytes END), 0) \
         FROM ({}) o",
        old_rows()
    )))
    .bind(keep)
    .fetch_one(db)
    .await
    .context("cannot sum the old revisions")
}

/// Delete the manual revisions of post `post_id` past its `keep` newest
/// manual ones, never its current revision nor the autosave (the rule is
/// in the statement itself); returns how many went and their text bytes.
pub async fn delete_old(
    conn: &mut SqliteConnection,
    post_id: i64,
    keep: i64,
) -> anyhow::Result<(u64, u64)> {
    let bytes: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "DELETE FROM post_revisions WHERE post_id = ?1 AND is_autosave = 0 \
           AND id IS NOT (SELECT current_revision_id FROM posts WHERE id = ?1) \
           AND id NOT IN (SELECT id FROM post_revisions \
             WHERE post_id = ?1 AND is_autosave = 0 ORDER BY id DESC LIMIT ?2) \
         RETURNING {TEXT_BYTES}"
    )))
    .bind(post_id)
    .bind(keep)
    .fetch_all(&mut *conn)
    .await
    .with_context(|| format!("cannot delete the old revisions of post {post_id}"))?;
    let freed = bytes.iter().map(|b| u64::try_from(*b).unwrap_or(0)).sum();
    Ok((bytes.len() as u64, freed))
}

/// The `content_json` of every revision of post `post_id` (the autosave
/// included).
pub async fn contents(conn: &mut SqliteConnection, post_id: i64) -> anyhow::Result<Vec<String>> {
    sqlx::query_scalar("SELECT content_json FROM post_revisions WHERE post_id = ?")
        .bind(post_id)
        .fetch_all(&mut *conn)
        .await
        .with_context(|| format!("cannot read the revisions of post {post_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::repo::posts::tests::author;

    fn rev(post_id: i64, author_id: i64, title: &'static str) -> NewRevision<'static> {
        NewRevision {
            post_id,
            title,
            content_json: r#"{"type":"doc","content":[]}"#,
            body_html: "<p>x</p>",
            body_text: "x",
            fonts_used: "[]",
            word_count: 1,
            outline_json: "[]",
            author_id,
        }
    }

    #[tokio::test]
    async fn insert_find_and_list_newest_first() {
        let (_dir, db) = test_db().await;
        let user = author(&db).await;
        let post = crate::repo::posts::insert(&db.write, user).await.unwrap();
        let a = insert(&db.write, &rev(post, user, "A")).await.unwrap();
        let b = insert(&db.write, &rev(post, user, "B")).await.unwrap();
        let found = find(&db.read, a).await.unwrap().unwrap();
        assert_eq!(
            (found.title.as_str(), found.post_id, found.is_autosave),
            ("A", post, false)
        );
        assert_eq!(found.body_html, "<p>x</p>");
        let list = list(&db.read, post).await.unwrap();
        assert_eq!(list.iter().map(|r| r.id).collect::<Vec<_>>(), [b, a]);
    }

    #[tokio::test]
    async fn one_autosave_per_post() {
        let (_dir, db) = test_db().await;
        let user = author(&db).await;
        let post = crate::repo::posts::insert(&db.write, user).await.unwrap();
        let first = upsert_autosave(&db.write, &rev(post, user, "one"))
            .await
            .unwrap();
        // Times have millisecond precision: wait so the rewrite gets a later one.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let second = upsert_autosave(&db.write, &rev(post, user, "two"))
            .await
            .unwrap();
        assert_eq!(first.0, second.0);
        assert!(second.1 > first.1, "{} then {}", first.1, second.1);
        let auto = find_autosave(&db.read, post).await.unwrap().unwrap();
        assert_eq!((auto.title.as_str(), auto.is_autosave), ("two", true));
        assert_eq!(list(&db.read, post).await.unwrap().len(), 1);
        delete_autosave(&db.write, post).await.unwrap();
        assert!(find_autosave(&db.read, post).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn revisions_go_with_the_post() {
        let (_dir, db) = test_db().await;
        let user = author(&db).await;
        let post = crate::repo::posts::insert(&db.write, user).await.unwrap();
        let id = insert(&db.write, &rev(post, user, "A")).await.unwrap();
        crate::repo::posts::delete(&db.write, post).await.unwrap();
        assert!(find(&db.read, id).await.unwrap().is_none());
    }
}
