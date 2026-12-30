//! Posts as lists: the admin's list and counts, the blog's pages, the
//! feed and the sitemap.

use sqlx::SqliteExecutor;

use super::tags::Tag;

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
/// one author (`author_id`), one kind (`text` or `html`) and one tag
/// (`tag_id`). The About page is never listed; `about` (the reader may
/// manage it) adds a replaced About page to the trash.
#[allow(clippy::too_many_arguments)]
pub async fn list_admin<'c, E>(
    db: E,
    status: Option<&str>,
    trashed: bool,
    author_id: Option<i64>,
    kind: Option<&str>,
    tag_id: Option<i64>,
    limit: i64,
    offset: i64,
    about: bool,
) -> anyhow::Result<(Vec<PostListRow>, i64)>
where
    E: SqliteExecutor<'c> + Copy,
{
    let trash = if trashed { "IS NOT NULL" } else { "IS NULL" };
    // A former About page or portfolio is always trashed, so it only ever matches there.
    let filter = format!(
        "WHERE deleted_at {trash} AND (placement = 'post' OR (?3 AND placement IN ('about_old', 'portfolio_old'))) \
         AND (?1 IS NULL OR status = ?1) AND (?2 IS NULL OR author_id = ?2) \
         AND (?6 IS NULL OR kind = ?6) \
         AND (?7 IS NULL OR id IN (SELECT post_id FROM post_tags WHERE tag_id = ?7))"
    );
    let rows = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {LIST_COLUMNS} FROM posts {filter} ORDER BY updated_at DESC, id DESC LIMIT ?4 OFFSET ?5"
    )))
    .bind(status)
    .bind(author_id)
    .bind(about)
    .bind(limit)
    .bind(offset)
    .bind(kind)
    .bind(tag_id)
    .fetch_all(db)
    .await?;
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM posts {filter}"
    )))
    .bind(status)
    .bind(author_id)
    .bind(about)
    .bind(limit)
    .bind(offset)
    .bind(kind)
    .bind(tag_id)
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
/// current month in the stored timestamp format. The About page is never
/// counted; `about` (the reader may manage it) counts a replaced one in
/// `trash`.
pub async fn status_counts(
    db: impl SqliteExecutor<'_>,
    month_start_utc: &str,
    author_id: Option<i64>,
    about: bool,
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
         FROM posts WHERE (?2 IS NULL OR author_id = ?2) \
         AND (placement = 'post' OR (?3 AND placement IN ('about_old', 'portfolio_old')))",
    )
    .bind(month_start_utc)
    .bind(author_id)
    .bind(about)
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
         AND placement = 'post' AND (?2 IS NULL OR author_id = ?2) ORDER BY updated_at DESC, id DESC LIMIT ?1"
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
                  AND posts.placement = 'post' \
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
         AND placement = 'post' AND (published_at, id) {cmp} \
         (SELECT published_at, id FROM posts WHERE id = ?1 \
          AND status = 'published' AND deleted_at IS NULL AND placement = 'post') \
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
         AND posts.slug IS NOT NULL AND posts.placement = 'post' \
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
         AND deleted_at IS NULL AND slug IS NOT NULL AND placement = 'post' \
         ORDER BY published_at DESC, id DESC",
    )
    .fetch_all(db)
    .await?)
}

/// The newest `updated_at` among published posts.
pub async fn last_change(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT max(updated_at) FROM posts WHERE status = 'published' \
         AND deleted_at IS NULL AND slug IS NOT NULL AND placement = 'post'",
    )
    .fetch_one(db)
    .await?)
}
