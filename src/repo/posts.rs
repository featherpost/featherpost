//! Posts and their full-text index.

use sqlx::SqliteExecutor;

use super::tags::Tag;

/// A post as stored.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct PostRow {
    pub id: i64,
    pub kind: String,
    pub slug: Option<String>,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub published_at: Option<String>,
    pub author_id: Option<i64>,
    pub current_revision_id: Option<i64>,
    pub deleted_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// `embedded` or `fullscreen`; used by HTML posts only.
    pub display_mode: String,
    /// `html_page_versions.id` of the live version of an HTML post.
    pub current_html_version_id: Option<i64>,
    /// `media.id` of the cover image.
    pub cover_media_id: Option<i64>,
}

const COLUMNS: &str = "id, kind, slug, title, summary, status, published_at, author_id, \
                       current_revision_id, deleted_at, created_at, updated_at, display_mode, \
                       current_html_version_id, cover_media_id";

/// The cover of `posts` as a JSON object `{path, width, height, alt,
/// variants}` (`variants` as stored, an array or null), NULL without one.
macro_rules! cover_json {
    () => {
        "(SELECT json_object('path', m.path, 'width', m.width, 'height', m.height, \
         'alt', m.alt, 'variants', json(m.variants)) \
         FROM media m WHERE m.id = posts.cover_media_id)"
    };
}

/// Create an empty draft; returns its ID.
pub async fn insert(db: impl SqliteExecutor<'_>, author_id: i64) -> anyhow::Result<i64> {
    let done = sqlx::query("INSERT INTO posts (author_id) VALUES (?)")
        .bind(author_id)
        .execute(db)
        .await?;
    Ok(done.last_insert_rowid())
}

/// Create an empty HTML post (a draft); returns its ID.
pub async fn insert_html(db: impl SqliteExecutor<'_>, author_id: i64) -> anyhow::Result<i64> {
    let done = sqlx::query("INSERT INTO posts (kind, author_id) VALUES ('html', ?)")
        .bind(author_id)
        .execute(db)
        .await?;
    Ok(done.last_insert_rowid())
}

/// Make `version_id` the live version of an HTML post.
pub async fn set_current_html_version(
    db: impl SqliteExecutor<'_>,
    id: i64,
    version_id: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE posts SET current_html_version_id = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(version_id)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// Set how an HTML post is shown (`embedded` or `fullscreen`).
pub async fn set_display_mode(
    db: impl SqliteExecutor<'_>,
    id: i64,
    mode: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE posts SET display_mode = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(mode)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn find(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<Option<PostRow>> {
    let sql = format!("SELECT {COLUMNS} FROM posts WHERE id = ?");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(db)
        .await?)
}

/// Any post with this slug, trashed or not.
pub async fn find_by_slug(
    db: impl SqliteExecutor<'_>,
    slug: &str,
) -> anyhow::Result<Option<PostRow>> {
    let sql = format!("SELECT {COLUMNS} FROM posts WHERE slug = ?");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(slug)
        .fetch_optional(db)
        .await?)
}

/// Whether another post (not `except_id`) uses this slug.
pub async fn slug_taken(
    db: impl SqliteExecutor<'_>,
    slug: &str,
    except_id: Option<i64>,
) -> anyhow::Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM posts WHERE slug = ? AND id IS NOT ?)")
            .bind(slug)
            .bind(except_id)
            .fetch_one(db)
            .await?,
    )
}

/// Set the cover image (`None` removes it).
pub async fn set_cover(
    db: impl SqliteExecutor<'_>,
    id: i64,
    media_id: Option<i64>,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE posts SET cover_media_id = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(media_id)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// The cover of post `id` as JSON (see `cover_json!`); `None` without one.
pub async fn cover_json(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT ",
        cover_json!(),
        " FROM posts WHERE id = ?"
    ))
    .bind(id)
    .fetch_optional(db)
    .await?
    .flatten())
}

/// Set title, summary and slug (`None` leaves the slug NULL).
pub async fn set_meta(
    db: impl SqliteExecutor<'_>,
    id: i64,
    title: &str,
    summary: &str,
    slug: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE posts SET title = ?, summary = ?, slug = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(title)
    .bind(summary)
    .bind(slug)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn set_current_revision(
    db: impl SqliteExecutor<'_>,
    id: i64,
    revision_id: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE posts SET current_revision_id = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(revision_id)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn set_status(
    db: impl SqliteExecutor<'_>,
    id: i64,
    status: &str,
    published_at: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE posts SET status = ?, published_at = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(status)
    .bind(published_at)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// Move to the trash (`Some(time)`) or restore (`None`).
pub async fn set_deleted(
    db: impl SqliteExecutor<'_>,
    id: i64,
    deleted_at: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE posts SET deleted_at = ?, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?",
    )
    .bind(deleted_at)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// Delete the post; revisions and tag links cascade.
pub async fn delete(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM posts WHERE id = ?")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Scheduled posts whose time has come, not in the trash.
pub async fn due_scheduled(db: impl SqliteExecutor<'_>, now: &str) -> anyhow::Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM posts WHERE status = 'scheduled' AND published_at <= ? \
         AND deleted_at IS NULL ORDER BY published_at, id",
    )
    .bind(now)
    .fetch_all(db)
    .await?)
}

/// A post as shown in lists.
#[derive(Clone, Debug, sqlx::FromRow, serde::Serialize)]
pub struct PostListRow {
    pub id: i64,
    pub slug: Option<String>,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub published_at: Option<String>,
    pub updated_at: String,
    pub deleted_at: Option<String>,
    /// Tags in alphabetical order. A name may contain a comma, so they are
    /// read from a JSON array, never split from a joined string.
    #[sqlx(try_from = "TagsJson")]
    pub tags: Vec<TagRef>,
    /// Estimated reading time from the current revision (or, for an HTML
    /// post, its current version), at least 1.
    pub reading_minutes: i64,
    /// `text` or `html`.
    pub kind: String,
    /// `embedded` or `fullscreen` (HTML posts).
    pub display_mode: String,
    /// Number of the current version of an HTML post.
    pub html_version: Option<i64>,
    /// Entry file of that version.
    pub html_entry: Option<String>,
    /// The stored excerpt of that version; empty for text posts.
    pub excerpt: String,
    /// The cover image as JSON (see `cover_json!`); `None` without one.
    #[serde(skip)]
    pub cover_json: Option<String>,
    /// Display name of the post's author; empty when it has none.
    pub author_name: String,
}

impl PostListRow {
    /// The summary, or for an HTML post without one the excerpt of its
    /// current version.
    pub fn summary_or_excerpt(&self) -> &str {
        if self.summary.trim().is_empty() {
            &self.excerpt
        } else {
            &self.summary
        }
    }
}

/// A tag as shown next to a post.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TagRef {
    pub name: String,
    pub slug: String,
}

/// The `tags` column of [`PostListRow`]: a JSON array of objects.
#[derive(sqlx::Type)]
#[sqlx(transparent)]
pub struct TagsJson(String);

impl TryFrom<TagsJson> for Vec<TagRef> {
    type Error = serde_json::Error;

    fn try_from(json: TagsJson) -> Result<Self, Self::Error> {
        serde_json::from_str(&json.0)
    }
}

const LIST_COLUMNS: &str = concat!(
    "posts.id, posts.slug, posts.title, posts.summary, posts.status, posts.published_at, \
     posts.updated_at, posts.deleted_at, \
     COALESCE((SELECT json_group_array(json_object('name', name, 'slug', slug)) FROM \
     (SELECT tags.name, tags.slug FROM post_tags JOIN tags ON tags.id = post_tags.tag_id \
     WHERE post_tags.post_id = posts.id ORDER BY tags.name)), '[]') AS tags, \
     MAX(1, (COALESCE((SELECT word_count FROM post_revisions \
     WHERE post_revisions.id = posts.current_revision_id), \
     (SELECT word_count FROM html_page_versions \
     WHERE html_page_versions.id = posts.current_html_version_id), 0) + 199) / 200) \
     AS reading_minutes, \
     posts.kind, posts.display_mode, \
     (SELECT version FROM html_page_versions \
     WHERE html_page_versions.id = posts.current_html_version_id) AS html_version, \
     (SELECT entry_file FROM html_page_versions \
     WHERE html_page_versions.id = posts.current_html_version_id) AS html_entry, \
     COALESCE((SELECT excerpt FROM html_page_versions \
     WHERE html_page_versions.id = posts.current_html_version_id), '') AS excerpt, ",
    cover_json!(),
    " AS cover_json, \
     COALESCE((SELECT display_name FROM users WHERE users.id = posts.author_id), '') \
     AS author_name"
);

/// One page of posts for the admin, most recently changed first: trashed
/// posts only (`trashed`), or live posts, optionally with one status and
/// one author (`author_id`).
pub async fn list_admin<'c, E>(
    db: E,
    status: Option<&str>,
    trashed: bool,
    author_id: Option<i64>,
    limit: i64,
    offset: i64,
) -> anyhow::Result<(Vec<PostListRow>, i64)>
where
    E: SqliteExecutor<'c> + Copy,
{
    let trash = if trashed { "IS NOT NULL" } else { "IS NULL" };
    let filter = format!(
        "WHERE deleted_at {trash} AND (?1 IS NULL OR status = ?1) \
         AND (?2 IS NULL OR author_id = ?2)"
    );
    let rows = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {LIST_COLUMNS} FROM posts {filter} ORDER BY updated_at DESC, id DESC LIMIT ?3 OFFSET ?4"
    )))
    .bind(status)
    .bind(author_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(db)
    .await?;
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM posts {filter}"
    )))
    .bind(status)
    .bind(author_id)
    .fetch_one(db)
    .await?;
    Ok((rows, total))
}

/// Post totals for the dashboard; trashed posts count only in `trash`.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct StatusCounts {
    pub published: i64,
    pub published_this_month: i64,
    pub drafts: i64,
    pub scheduled: i64,
    /// Earliest `published_at` among live scheduled posts.
    pub next_scheduled_at: Option<String>,
    pub trash: i64,
}

/// Count posts by status in one pass. `month_start_utc` is the start of the
/// current month in the stored timestamp format.
pub async fn status_counts(
    db: impl SqliteExecutor<'_>,
    month_start_utc: &str,
    author_id: Option<i64>,
) -> anyhow::Result<StatusCounts> {
    Ok(sqlx::query_as(
        "SELECT \
         COALESCE(SUM(deleted_at IS NULL AND status = 'published'), 0) AS published, \
         COALESCE(SUM(deleted_at IS NULL AND status = 'published' AND published_at >= ?1), 0) \
             AS published_this_month, \
         COALESCE(SUM(deleted_at IS NULL AND status = 'draft'), 0) AS drafts, \
         COALESCE(SUM(deleted_at IS NULL AND status = 'scheduled'), 0) AS scheduled, \
         MIN(CASE WHEN deleted_at IS NULL AND status = 'scheduled' THEN published_at END) \
             AS next_scheduled_at, \
         COALESCE(SUM(deleted_at IS NOT NULL), 0) AS trash \
         FROM posts WHERE (?2 IS NULL OR author_id = ?2)",
    )
    .bind(month_start_utc)
    .bind(author_id)
    .fetch_one(db)
    .await?)
}

/// The most recently updated live posts, newest first, optionally only
/// one author's.
pub async fn recent(
    db: impl SqliteExecutor<'_>,
    author_id: Option<i64>,
    limit: i64,
) -> anyhow::Result<Vec<PostListRow>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {LIST_COLUMNS} FROM posts WHERE deleted_at IS NULL \
         AND (?2 IS NULL OR author_id = ?2) ORDER BY updated_at DESC, id DESC LIMIT ?1"
    )))
    .bind(limit)
    .bind(author_id)
    .fetch_all(db)
    .await?)
}

/// One page of published posts, newest first, optionally with one tag.
pub async fn list_published<'c, E>(
    db: E,
    tag_id: Option<i64>,
    limit: i64,
    offset: i64,
) -> anyhow::Result<(Vec<PostListRow>, i64)>
where
    E: SqliteExecutor<'c> + Copy,
{
    let filter = "WHERE posts.status = 'published' AND posts.deleted_at IS NULL \
                  AND (?1 IS NULL OR EXISTS (SELECT 1 FROM post_tags \
                  WHERE post_tags.post_id = posts.id AND post_tags.tag_id = ?1))";
    let rows = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {LIST_COLUMNS} FROM posts {filter} \
         ORDER BY posts.published_at DESC, posts.id DESC LIMIT ?2 OFFSET ?3"
    )))
    .bind(tag_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(db)
    .await?;
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM posts {filter}"
    )))
    .bind(tag_id)
    .fetch_one(db)
    .await?;
    Ok((rows, total))
}

/// List rows for these IDs, in the order given.
pub async fn list_by_ids(
    db: impl SqliteExecutor<'_>,
    ids: &[i64],
) -> anyhow::Result<Vec<PostListRow>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let json = serde_json::to_string(ids)?;
    let rows: Vec<PostListRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {LIST_COLUMNS} FROM posts WHERE posts.id IN (SELECT value FROM json_each(?))"
    )))
    .bind(json)
    .fetch_all(db)
    .await?;
    let mut ordered = Vec::with_capacity(rows.len());
    for id in ids {
        if let Some(row) = rows.iter().find(|row| row.id == *id) {
            ordered.push(row.clone());
        }
    }
    Ok(ordered)
}

/// The published, live post just older than this one by `(published_at, id)`
/// (`older`) or just newer: `(id, slug, title)`.
pub async fn neighbour(
    db: impl SqliteExecutor<'_>,
    id: i64,
    older: bool,
) -> anyhow::Result<Option<(String, String)>> {
    let (cmp, order) = if older { ("<", "DESC") } else { (">", "ASC") };
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT slug, title FROM posts \
         WHERE status = 'published' AND deleted_at IS NULL AND slug IS NOT NULL \
         AND (published_at, id) {cmp} \
         (SELECT published_at, id FROM posts WHERE id = ?1 \
          AND status = 'published' AND deleted_at IS NULL) \
         ORDER BY published_at {order}, id {order} LIMIT 1"
    )))
    .bind(id)
    .fetch_optional(db)
    .await?)
}

/// A published post with its current revision (or HTML version) and tags,
/// for the feed. For an HTML post the revision columns are empty,
/// `body_text` is the version's excerpt and `word_count` its word count.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct FeedRow {
    pub id: i64,
    pub revision_id: Option<i64>,
    pub slug: Option<String>,
    pub title: String,
    pub summary: String,
    pub published_at: Option<String>,
    pub body_html: String,
    pub body_text: String,
    pub fonts_used: String,
    pub word_count: i64,
    pub outline_json: String,
    /// Tags by name, read from a JSON array (names may contain commas).
    #[sqlx(try_from = "TagsJson")]
    pub tags: Vec<Tag>,
    pub kind: String,
    pub display_mode: String,
    pub html_version: Option<i64>,
    pub html_entry: Option<String>,
}

impl TryFrom<TagsJson> for Vec<Tag> {
    type Error = serde_json::Error;

    fn try_from(json: TagsJson) -> Result<Self, Self::Error> {
        let mut tags: Vec<Tag> = serde_json::from_str(&json.0)?;
        // The statement orders them too, but the order of an aggregate over
        // a subquery is not guaranteed; this is the order `tags::for_post`
        // gives (SQLite NOCASE folds ASCII only), ties broken by id.
        tags.sort_by_cached_key(|tag| (tag.name.to_ascii_lowercase(), tag.id));
        Ok(tags)
    }
}

/// The newest published posts with their current revision (text posts) or
/// current version (HTML posts) and tags, newest first, in one statement
/// (so one consistent snapshot). A post missing its revision or version is
/// left out.
pub async fn latest_published(
    db: impl SqliteExecutor<'_>,
    limit: i64,
) -> anyhow::Result<Vec<FeedRow>> {
    Ok(sqlx::query_as(
        "SELECT posts.id, post_revisions.id AS revision_id, posts.slug, posts.title, \
         posts.summary, posts.published_at, \
         COALESCE(post_revisions.body_html, '') AS body_html, \
         COALESCE(post_revisions.body_text, v.excerpt, '') AS body_text, \
         COALESCE(post_revisions.fonts_used, '[]') AS fonts_used, \
         COALESCE(post_revisions.word_count, v.word_count, 0) AS word_count, \
         COALESCE(post_revisions.outline_json, '[]') AS outline_json, \
         COALESCE((SELECT json_group_array(json_object('id', id, 'slug', slug, 'name', name)) \
         FROM (SELECT tags.id, tags.slug, tags.name FROM post_tags \
         JOIN tags ON tags.id = post_tags.tag_id WHERE post_tags.post_id = posts.id \
         ORDER BY tags.name COLLATE NOCASE)), '[]') AS tags, \
         posts.kind, posts.display_mode, v.version AS html_version, \
         v.entry_file AS html_entry \
         FROM posts \
         LEFT JOIN post_revisions ON post_revisions.id = posts.current_revision_id \
         LEFT JOIN html_page_versions AS v ON v.id = posts.current_html_version_id \
         AND posts.kind = 'html' \
         WHERE posts.status = 'published' AND posts.deleted_at IS NULL \
         AND posts.slug IS NOT NULL \
         AND (post_revisions.id IS NOT NULL OR v.id IS NOT NULL) \
         ORDER BY posts.published_at DESC, posts.id DESC LIMIT ?",
    )
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// `(slug, updated_at)` of every published post, newest first.
pub async fn sitemap(db: impl SqliteExecutor<'_>) -> anyhow::Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT slug, updated_at FROM posts WHERE status = 'published' \
         AND deleted_at IS NULL AND slug IS NOT NULL \
         ORDER BY published_at DESC, id DESC",
    )
    .fetch_all(db)
    .await?)
}

/// The newest `updated_at` among published posts.
pub async fn last_change(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT max(updated_at) FROM posts WHERE status = 'published' \
         AND deleted_at IS NULL AND slug IS NOT NULL",
    )
    .fetch_one(db)
    .await?)
}

/// Put a post into the search index, replacing its previous entry. Callers
/// pass text already folded with `services::search::fold_d`.
pub async fn index(
    db: impl SqliteExecutor<'_>,
    id: i64,
    title: &str,
    summary: &str,
    body: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT OR REPLACE INTO posts_fts (rowid, title, summary, body) VALUES (?, ?, ?, ?)",
    )
    .bind(id)
    .bind(title)
    .bind(summary)
    .bind(body)
    .execute(db)
    .await?;
    Ok(())
}

/// Replace the title and summary of a post in the search index, keeping
/// its body text.
pub async fn reindex_meta(
    db: impl SqliteExecutor<'_>,
    id: i64,
    title: &str,
    summary: &str,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE posts_fts SET title = ?, summary = ? WHERE rowid = ?")
        .bind(title)
        .bind(summary)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn unindex(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM posts_fts WHERE rowid = ?")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Post IDs matching an FTS5 query (built by `services::search::fts_query`),
/// best match first, and the total number of matches. `published_only` keeps
/// published posts; `exclude_trashed` drops trashed ones (implied by
/// `published_only`); `author_id` keeps one author's posts.
pub async fn search<'c, E>(
    db: E,
    fts_query: &str,
    published_only: bool,
    exclude_trashed: bool,
    author_id: Option<i64>,
    limit: i64,
    offset: i64,
) -> anyhow::Result<(Vec<i64>, i64)>
where
    E: SqliteExecutor<'c> + Copy,
{
    let filter = if published_only {
        " AND posts.status = 'published' AND posts.deleted_at IS NULL"
    } else if exclude_trashed {
        " AND posts.deleted_at IS NULL"
    } else {
        ""
    };
    let from = format!(
        "FROM posts_fts JOIN posts ON posts.id = posts_fts.rowid WHERE posts_fts MATCH ?1{filter} \
         AND (?2 IS NULL OR posts.author_id = ?2)"
    );
    let ids = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT posts.id {from} ORDER BY bm25(posts_fts), posts.id DESC LIMIT ?3 OFFSET ?4"
    )))
    .bind(fts_query)
    .bind(author_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(db)
    .await?;
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) {from}")))
        .bind(fts_query)
        .bind(author_id)
        .fetch_one(db)
        .await?;
    Ok((ids, total))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::test_db;

    pub(crate) async fn author(db: &crate::db::Db) -> i64 {
        crate::repo::users::insert(&db.write, "a@example.com", "A", None)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn insert_and_find_post() {
        let (_dir, db) = test_db().await;
        let id = insert(&db.write, author(&db).await).await.unwrap();
        let post = find(&db.read, id).await.unwrap().unwrap();
        assert_eq!(post.status, "draft");
        assert_eq!(post.kind, "text");
        assert_eq!(post.display_mode, "embedded");
        assert!(post.current_html_version_id.is_none());
        assert_eq!(post.title, "");
        assert!(post.slug.is_none());
        assert!(post.current_revision_id.is_none());
        assert!(find(&db.read, id + 1).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn html_posts_and_display_mode() {
        let (_dir, db) = test_db().await;
        let id = insert_html(&db.write, author(&db).await).await.unwrap();
        let post = find(&db.read, id).await.unwrap().unwrap();
        assert_eq!(
            (post.kind.as_str(), post.status.as_str()),
            ("html", "draft")
        );
        set_display_mode(&db.write, id, "fullscreen").await.unwrap();
        assert!(set_display_mode(&db.write, id, "other").await.is_err());
        set_current_html_version(&db.write, id, 7).await.unwrap();
        let post = find(&db.read, id).await.unwrap().unwrap();
        assert_eq!(post.display_mode, "fullscreen");
        assert_eq!(post.current_html_version_id, Some(7));
    }

    #[tokio::test]
    async fn slug_is_unique_but_null_repeats() {
        let (_dir, db) = test_db().await;
        let user = author(&db).await;
        let a = insert(&db.write, user).await.unwrap();
        let b = insert(&db.write, user).await.unwrap();
        set_meta(&db.write, a, "A", "", Some("a")).await.unwrap();
        assert!(set_meta(&db.write, b, "B", "", Some("a")).await.is_err());
        assert!(slug_taken(&db.read, "a", None).await.unwrap());
        assert!(!slug_taken(&db.read, "a", Some(a)).await.unwrap());
        assert!(!slug_taken(&db.read, "b", None).await.unwrap());
        assert_eq!(find_by_slug(&db.read, "a").await.unwrap().unwrap().id, a);
        set_meta(&db.write, b, "B", "s", None).await.unwrap();
        let post = find(&db.read, b).await.unwrap().unwrap();
        assert_eq!(
            (post.title.as_str(), post.summary.as_str(), post.slug),
            ("B", "s", None)
        );
    }

    #[tokio::test]
    async fn status_and_trash() {
        let (_dir, db) = test_db().await;
        let id = insert(&db.write, author(&db).await).await.unwrap();
        set_status(&db.write, id, "published", Some("2026-01-01T00:00:00.000Z"))
            .await
            .unwrap();
        set_deleted(&db.write, id, Some("2026-01-02T00:00:00.000Z"))
            .await
            .unwrap();
        let post = find(&db.read, id).await.unwrap().unwrap();
        assert_eq!(post.status, "published");
        assert_eq!(
            post.published_at.as_deref(),
            Some("2026-01-01T00:00:00.000Z")
        );
        assert!(post.deleted_at.is_some());
        set_deleted(&db.write, id, None).await.unwrap();
        assert!(
            find(&db.read, id)
                .await
                .unwrap()
                .unwrap()
                .deleted_at
                .is_none()
        );
        delete(&db.write, id).await.unwrap();
        assert!(find(&db.read, id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn due_scheduled_filters() {
        let (_dir, db) = test_db().await;
        let user = author(&db).await;
        let due = insert(&db.write, user).await.unwrap();
        let trashed = insert(&db.write, user).await.unwrap();
        let future = insert(&db.write, user).await.unwrap();
        let draft = insert(&db.write, user).await.unwrap();
        for id in [due, trashed] {
            set_status(&db.write, id, "scheduled", Some("2026-01-01T00:00:00.000Z"))
                .await
                .unwrap();
        }
        set_status(
            &db.write,
            future,
            "scheduled",
            Some("2026-02-01T00:00:00.000Z"),
        )
        .await
        .unwrap();
        set_deleted(&db.write, trashed, Some("2026-01-01T00:00:00.000Z"))
            .await
            .unwrap();
        // Kept only so the draft exists; the query must not return it.
        let _ = draft;
        assert_eq!(
            due_scheduled(&db.read, "2026-01-02T00:00:00.000Z")
                .await
                .unwrap(),
            [due]
        );
    }

    #[tokio::test]
    async fn fts5_is_available() {
        let (_dir, db) = test_db().await;
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM posts_fts")
            .fetch_one(&db.read)
            .await
            .unwrap();
        assert_eq!(n, 0);
    }

    async fn published(db: &crate::db::Db, title: &str, body: &str) -> i64 {
        let id = insert(&db.write, author_once(db).await).await.unwrap();
        index(&db.write, id, title, "", body).await.unwrap();
        id
    }

    async fn author_once(db: &crate::db::Db) -> i64 {
        match crate::repo::users::first_username(&db.read).await.unwrap() {
            Some(name) => {
                crate::repo::users::find_by_username(&db.read, &name)
                    .await
                    .unwrap()
                    .unwrap()
                    .id
            }
            None => author(db).await,
        }
    }

    #[tokio::test]
    async fn search_matches_without_accents() {
        let (_dir, db) = test_db().await;
        let id = published(&db, "Sao lưu dữ liệu", "").await;
        let (ids, total) = search(&db.read, r#""sao" "luu"*"#, false, false, None, 10, 0)
            .await
            .unwrap();
        assert_eq!((ids, total), (vec![id], 1));
        let (ids, _) = search(&db.read, r#""khac"*"#, false, false, None, 10, 0)
            .await
            .unwrap();
        assert!(ids.is_empty());
    }

    #[tokio::test]
    async fn search_published_only_and_paging() {
        let (_dir, db) = test_db().await;
        let draft = published(&db, "rust", "").await;
        let a = published(&db, "rust rust rust", "").await;
        let b = published(&db, "rust", "rust").await;
        for id in [a, b] {
            set_status(&db.write, id, "published", Some("2026-01-01T00:00:00.000Z"))
                .await
                .unwrap();
        }
        let (ids, total) = search(&db.read, r#""rust"*"#, false, false, None, 10, 0)
            .await
            .unwrap();
        assert_eq!((ids.len(), total), (3, 3));
        let (ids, total) = search(&db.read, r#""rust"*"#, true, false, None, 10, 0)
            .await
            .unwrap();
        assert_eq!(total, 2);
        assert!(!ids.contains(&draft));
        let (page2, total) = search(&db.read, r#""rust"*"#, true, false, None, 1, 1)
            .await
            .unwrap();
        assert_eq!((page2.len(), total), (1, 2));
        set_deleted(&db.write, a, Some("2026-01-02T00:00:00.000Z"))
            .await
            .unwrap();
        assert_eq!(
            search(&db.read, r#""rust"*"#, true, false, None, 10, 0)
                .await
                .unwrap()
                .1,
            1
        );
    }

    #[tokio::test]
    async fn search_can_exclude_trashed() {
        let (_dir, db) = test_db().await;
        let live = published(&db, "zebra", "").await;
        let gone = published(&db, "zebra", "").await;
        set_deleted(&db.write, gone, Some("2026-01-02T00:00:00.000Z"))
            .await
            .unwrap();
        let (ids, total) = search(&db.read, r#""zebra"*"#, false, false, None, 10, 0)
            .await
            .unwrap();
        assert_eq!((ids.len(), total), (2, 2));
        let (ids, total) = search(&db.read, r#""zebra"*"#, false, true, None, 10, 0)
            .await
            .unwrap();
        assert_eq!((ids, total), (vec![live], 1));
    }

    #[tokio::test]
    async fn index_replaces_and_unindex_removes() {
        let (_dir, db) = test_db().await;
        let id = published(&db, "old", "").await;
        index(&db.write, id, "new", "", "").await.unwrap();
        assert!(
            search(&db.read, r#""old"*"#, false, false, None, 10, 0)
                .await
                .unwrap()
                .0
                .is_empty()
        );
        assert_eq!(
            search(&db.read, r#""new"*"#, false, false, None, 10, 0)
                .await
                .unwrap()
                .0,
            [id]
        );
        unindex(&db.write, id).await.unwrap();
        assert!(
            search(&db.read, r#""new"*"#, false, false, None, 10, 0)
                .await
                .unwrap()
                .0
                .is_empty()
        );
    }
}
