//! Page views summed per day: the whole blog, each post, and the hosts
//! readers came from. Days are `YYYY-MM-DD` in the site time zone.

use sqlx::SqliteExecutor;

/// Add `views` to the blog's total of `day`.
pub async fn add_site(db: impl SqliteExecutor<'_>, day: &str, views: i64) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO site_views (day, views) VALUES (?, ?) \
         ON CONFLICT (day) DO UPDATE SET views = views + excluded.views",
    )
    .bind(day)
    .bind(views)
    .execute(db)
    .await?;
    Ok(())
}

/// Add `views` to a post's total of `day`; nothing when the post is gone.
pub async fn add_post(
    db: impl SqliteExecutor<'_>,
    post_id: i64,
    day: &str,
    views: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO post_views (post_id, day, views) SELECT id, ?, ? FROM posts WHERE id = ? \
         ON CONFLICT (post_id, day) DO UPDATE SET views = views + excluded.views",
    )
    .bind(day)
    .bind(views)
    .bind(post_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Add `views` to `host` on `day`, unless the host is new and the day
/// already has `max_hosts` named hosts. Returns whether they were added.
pub async fn add_referrer(
    db: impl SqliteExecutor<'_>,
    day: &str,
    host: &str,
    views: i64,
    max_hosts: i64,
) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "INSERT INTO referrer_views (day, host, views) SELECT ?1, ?2, ?3 \
         WHERE ?2 = '' \
            OR EXISTS (SELECT 1 FROM referrer_views WHERE day = ?1 AND host = ?2) \
            OR (SELECT COUNT(*) FROM referrer_views WHERE day = ?1 AND host <> '') < ?4 \
         ON CONFLICT (day, host) DO UPDATE SET views = views + excluded.views",
    )
    .bind(day)
    .bind(host)
    .bind(views)
    .bind(max_hosts)
    .execute(db)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// `(day, views)` from `since` on, oldest first, days without views left
/// out: the whole blog, or the posts of `author_id` together.
pub async fn by_day(
    db: impl SqliteExecutor<'_>,
    author_id: Option<i64>,
    since: &str,
) -> anyhow::Result<Vec<(String, i64)>> {
    let query = match author_id {
        None => sqlx::query_as("SELECT day, views FROM site_views WHERE day >= ? ORDER BY day")
            .bind(since),
        Some(author) => sqlx::query_as(
            "SELECT v.day, SUM(v.views) FROM post_views v JOIN posts p ON p.id = v.post_id \
             WHERE v.day >= ? AND p.author_id = ? AND p.placement = 'post' \
             GROUP BY v.day ORDER BY v.day",
        )
        .bind(since)
        .bind(author),
    };
    Ok(query.fetch_all(db).await?)
}

/// The first day anything was counted, if any.
pub async fn first_day(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar("SELECT MIN(day) FROM site_views")
        .fetch_one(db)
        .await?)
}

/// The first day post `post_id` was viewed, if ever.
pub async fn first_post_day(
    db: impl SqliteExecutor<'_>,
    post_id: i64,
) -> anyhow::Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT MIN(day) FROM post_views WHERE post_id = ?")
            .bind(post_id)
            .fetch_one(db)
            .await?,
    )
}

/// `(day, views)` of post `post_id` from `since` on, oldest first, days
/// without views left out.
pub async fn post_by_day(
    db: impl SqliteExecutor<'_>,
    post_id: i64,
    since: &str,
) -> anyhow::Result<Vec<(String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT day, views FROM post_views WHERE post_id = ? AND day >= ? ORDER BY day",
    )
    .bind(post_id)
    .bind(since)
    .fetch_all(db)
    .await?)
}

/// One post in the list of most viewed posts.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PostViews {
    pub id: i64,
    pub title: String,
    pub views: i64,
    /// RFC 3339 UTC; `None` for a post never published.
    pub published_at: Option<String>,
}

/// The most viewed posts from `since` on, most views first; trashed posts
/// and the About page are left out.
pub async fn top_posts(
    db: impl SqliteExecutor<'_>,
    author_id: Option<i64>,
    since: &str,
    limit: i64,
) -> anyhow::Result<Vec<PostViews>> {
    Ok(sqlx::query_as(
        "SELECT p.id, p.title, SUM(v.views) AS views, p.published_at \
         FROM post_views v JOIN posts p ON p.id = v.post_id \
         WHERE v.day >= ?1 AND (?2 IS NULL OR p.author_id = ?2) \
           AND p.placement = 'post' AND p.deleted_at IS NULL \
         GROUP BY p.id ORDER BY views DESC, p.id DESC LIMIT ?3",
    )
    .bind(since)
    .bind(author_id)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// `(host, views)` from `since` on, most views first.
pub async fn top_referrers(
    db: impl SqliteExecutor<'_>,
    since: &str,
    limit: i64,
) -> anyhow::Result<Vec<(String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT host, SUM(views) AS total FROM referrer_views WHERE day >= ? \
         GROUP BY host ORDER BY total DESC, host LIMIT ?",
    )
    .bind(since)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

/// `(post id, all its views)` for those of `ids` that have any: ordinary
/// posts only, and only those of `author_id` when given.
pub async fn totals(
    db: impl SqliteExecutor<'_>,
    author_id: Option<i64>,
    ids: &[i64],
) -> anyhow::Result<Vec<(i64, i64)>> {
    Ok(sqlx::query_as(
        "SELECT v.post_id, SUM(v.views) FROM post_views v JOIN posts p ON p.id = v.post_id \
         WHERE v.post_id IN (SELECT value FROM json_each(?1)) \
           AND (?2 IS NULL OR p.author_id = ?2) AND p.placement = 'post' \
         GROUP BY v.post_id",
    )
    .bind(serde_json::to_string(ids)?)
    .bind(author_id)
    .fetch_all(db)
    .await?)
}

/// Delete the referrer rows of days before `day`; returns how many.
pub async fn delete_referrers_before(
    db: impl SqliteExecutor<'_>,
    day: &str,
) -> anyhow::Result<u64> {
    let done = sqlx::query("DELETE FROM referrer_views WHERE day < ?")
        .bind(day)
        .execute(db)
        .await?;
    Ok(done.rows_affected())
}
