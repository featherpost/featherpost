//! The media library: which rows are used, the library's lists and
//! counts, the posts using a row, and deleting an unused one.

use anyhow::Context;
use sqlx::SqliteConnection;

/// SQL condition: the media row `m` is used by a post (a reference from
/// any revision, trashed posts included, or a cover). The library queries
/// below (and the cleanup tools' in `repo::cleanup`) are built from this
/// and other constant fragments only; values are always bound.
pub(crate) const USED: &str = "(EXISTS (SELECT 1 FROM post_media pm WHERE pm.media_id = m.id) \
     OR EXISTS (SELECT 1 FROM posts p WHERE p.cover_media_id = m.id))";

/// A media row as the library shows it.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct LibraryRow {
    pub id: i64,
    pub path: String,
    pub mime: String,
    pub size_bytes: i64,
    pub width: i64,
    pub height: i64,
    pub original_name: String,
    pub alt: String,
    pub created_at: String,
    pub variants: Option<String>,
    pub variant_error: Option<String>,
    pub clean: bool,
    /// Who uploaded it first; `None` for rows from before users were kept.
    pub uploaded_by: Option<i64>,
    /// Used by at least one post.
    pub used: bool,
}

/// Which rows a library query returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Usage {
    All,
    Used,
    Unused,
}

fn library_where(usage: Usage, pattern: Option<&str>) -> String {
    let mut conds = Vec::new();
    match usage {
        Usage::All => {}
        Usage::Used => conds.push(USED.to_string()),
        Usage::Unused => conds.push(format!("NOT {USED}")),
    }
    if pattern.is_some() {
        conds
            .push("(m.original_name LIKE ?1 ESCAPE '\\' OR m.alt LIKE ?1 ESCAPE '\\')".to_string());
    }
    if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    }
}

/// The rows matching `usage` and the `LIKE` `pattern` (on the file name or
/// the alt text), newest first.
pub async fn list(
    db: impl sqlx::SqliteExecutor<'_>,
    usage: Usage,
    pattern: Option<&str>,
    limit: i64,
    offset: i64,
) -> anyhow::Result<Vec<LibraryRow>> {
    let sql = format!(
        "SELECT m.id, m.path, m.mime, m.size_bytes, m.width, m.height, m.original_name, m.alt, \
         m.created_at, m.variants, m.variant_error, m.clean, m.uploaded_by, {USED} AS used \
         FROM media m {} ORDER BY m.created_at DESC, m.id DESC LIMIT ?2 OFFSET ?3",
        library_where(usage, pattern)
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(pattern.unwrap_or_default())
        .bind(limit)
        .bind(offset)
        .fetch_all(db)
        .await
        .context("cannot list media")
}

/// How many rows [`list`] has in all.
pub async fn count(
    db: impl sqlx::SqliteExecutor<'_>,
    usage: Usage,
    pattern: Option<&str>,
) -> anyhow::Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) FROM media m {}",
        library_where(usage, pattern)
    );
    let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql));
    if let Some(pattern) = pattern {
        query = query.bind(pattern);
    }
    query.fetch_one(db).await.context("cannot count media")
}

/// The row `id`, if any.
pub async fn library_row(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
) -> anyhow::Result<Option<LibraryRow>> {
    let sql = format!(
        "SELECT m.id, m.path, m.mime, m.size_bytes, m.width, m.height, m.original_name, m.alt, \
         m.created_at, m.variants, m.variant_error, m.clean, m.uploaded_by, {USED} AS used \
         FROM media m WHERE m.id = ?"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(db)
        .await
        .with_context(|| format!("cannot read media {id}"))
}

/// The number of rows and their bytes on disk: the stored files plus the
/// variants listed in their JSON.
pub async fn totals(db: impl sqlx::SqliteExecutor<'_>) -> anyhow::Result<(i64, i64)> {
    sqlx::query_as(
        "SELECT COUNT(*), \
         COALESCE(SUM(size_bytes), 0) + COALESCE((SELECT SUM(json_extract(v.value, '$.bytes')) \
           FROM media, json_each(CASE WHEN json_valid(media.variants) \
             THEN media.variants ELSE '[]' END) v), 0) \
         FROM media",
    )
    .fetch_one(db)
    .await
    .context("cannot total media")
}

/// A post that uses a media row.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct UsedBy {
    pub id: i64,
    pub title: String,
    pub kind: String,
}

/// Up to `limit` posts using media `id` (most recently updated first) and
/// how many there are in all. The About page (and a replaced one) is
/// listed only with `about`.
pub async fn used_by(
    conn: &mut SqliteConnection,
    id: i64,
    author_id: Option<i64>,
    limit: i64,
    about: bool,
) -> anyhow::Result<(Vec<UsedBy>, i64)> {
    const USERS: &str = "SELECT post_id FROM post_media WHERE media_id = ?1 \
         UNION SELECT id FROM posts WHERE cover_media_id = ?1";
    const FILTER: &str = "(?2 IS NULL OR author_id = ?2) AND (placement = 'post' OR ?3)";
    let posts = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, title, kind FROM posts WHERE id IN ({USERS}) AND {FILTER} \
         ORDER BY updated_at DESC, id DESC LIMIT ?4"
    )))
    .bind(id)
    .bind(author_id)
    .bind(about)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
    .with_context(|| format!("cannot read the posts using media {id}"))?;
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM posts WHERE id IN ({USERS}) AND {FILTER}"
    )))
    .bind(id)
    .bind(author_id)
    .bind(about)
    .fetch_one(&mut *conn)
    .await
    .with_context(|| format!("cannot count the posts using media {id}"))?;
    Ok((posts, total))
}

/// Delete media `id` unless a post uses it ([`USED`]) and, with `before`
/// (the stored RFC 3339 form), only when it was created before then;
/// returns its path, or `None` when it was kept (or gone: check with
/// [`library_row`] first). One statement: the check and the delete are
/// atomic.
pub async fn delete_unused(
    db: impl sqlx::SqliteExecutor<'_>,
    id: i64,
    before: Option<&str>,
) -> anyhow::Result<Option<String>> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "DELETE FROM media WHERE id = ?1 AND (?2 IS NULL OR created_at < ?2) AND NOT EXISTS \
         (SELECT 1 FROM media m WHERE m.id = media.id AND {USED}) RETURNING path"
    )))
    .bind(id)
    .bind(before)
    .fetch_optional(db)
    .await
    .with_context(|| format!("cannot delete media {id}"))
}

/// Media row `m` is used only by trashed posts: some trashed post uses it
/// (in a revision or as its cover), no live post does.
pub(crate) const TRASHED_ONLY: &str = "(EXISTS (SELECT 1 FROM post_media pm JOIN posts p ON p.id = pm.post_id \
                  WHERE pm.media_id = m.id AND p.deleted_at IS NOT NULL) \
       OR EXISTS (SELECT 1 FROM posts p \
                  WHERE p.cover_media_id = m.id AND p.deleted_at IS NOT NULL)) \
     AND NOT EXISTS (SELECT 1 FROM post_media pm JOIN posts p ON p.id = pm.post_id \
                     WHERE pm.media_id = m.id AND p.deleted_at IS NULL) \
     AND NOT EXISTS (SELECT 1 FROM posts p \
                     WHERE p.cover_media_id = m.id AND p.deleted_at IS NULL)";

/// Paths of the images that only trashed posts use: some trashed post
/// uses each (as an image or as its cover), no live post does.
pub async fn trashed_only_paths(db: impl sqlx::SqliteExecutor<'_>) -> anyhow::Result<Vec<String>> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT m.path FROM media m WHERE {TRASHED_ONLY}"
    )))
    .fetch_all(db)
    .await
    .context("cannot list the images of trashed posts")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;

    #[tokio::test]
    async fn cover_lookups_read_the_cover_index() {
        let (_dir, db) = test_db().await;
        use sqlx::Row;
        for condition in [USED, TRASHED_ONLY] {
            let plan: Vec<String> = sqlx::query(sqlx::AssertSqlSafe(format!(
                "EXPLAIN QUERY PLAN SELECT m.id FROM media m WHERE {condition}"
            )))
            .fetch_all(&db.read)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect();
            assert!(plan.iter().any(|d| d.contains("posts_cover")), "{plan:?}");
            assert!(!plan.iter().any(|d| d == "SCAN p"), "{plan:?}");
        }
    }
}
