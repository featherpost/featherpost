//! Posts and their full-text index.

use sqlx::SqliteExecutor;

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
}

const COLUMNS: &str = "id, kind, slug, title, summary, status, published_at, author_id, \
                       current_revision_id, deleted_at, created_at, updated_at";

/// Create an empty draft; returns its ID.
pub async fn insert(db: impl SqliteExecutor<'_>, author_id: i64) -> anyhow::Result<i64> {
    let done = sqlx::query("INSERT INTO posts (author_id) VALUES (?)")
        .bind(author_id)
        .execute(db)
        .await?;
    Ok(done.last_insert_rowid())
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
        assert_eq!(post.title, "");
        assert!(post.slug.is_none());
        assert!(post.current_revision_id.is_none());
        assert!(find(&db.read, id + 1).await.unwrap().is_none());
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
}
