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

pub async fn unindex(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM posts_fts WHERE rowid = ?")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Post IDs matching an FTS5 query (built by `services::search::fts_query`),
/// best match first, and the total number of matches.
pub async fn search<'c, E>(
    db: E,
    fts_query: &str,
    published_only: bool,
    limit: i64,
    offset: i64,
) -> anyhow::Result<(Vec<i64>, i64)>
where
    E: SqliteExecutor<'c> + Copy,
{
    let filter = if published_only {
        " AND posts.status = 'published' AND posts.deleted_at IS NULL"
    } else {
        ""
    };
    let from = format!(
        "FROM posts_fts JOIN posts ON posts.id = posts_fts.rowid WHERE posts_fts MATCH ?{filter}"
    );
    let ids = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT posts.id {from} ORDER BY bm25(posts_fts), posts.id DESC LIMIT ? OFFSET ?"
    )))
    .bind(fts_query)
    .bind(limit)
    .bind(offset)
    .fetch_all(db)
    .await?;
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) {from}")))
        .bind(fts_query)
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

    async fn published(db: &crate::db::Db, title: &str, body: &str) -> i64 {
        let id = insert(&db.write, author_once(db).await).await.unwrap();
        index(&db.write, id, title, "", body).await.unwrap();
        id
    }

    async fn author_once(db: &crate::db::Db) -> i64 {
        match crate::repo::users::first_email(&db.read).await.unwrap() {
            Some(email) => {
                crate::repo::users::find_by_email(&db.read, &email)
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
        let (ids, total) = search(&db.read, r#""sao" "luu"*"#, false, 10, 0)
            .await
            .unwrap();
        assert_eq!((ids, total), (vec![id], 1));
        let (ids, _) = search(&db.read, r#""khac"*"#, false, 10, 0).await.unwrap();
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
        let (ids, total) = search(&db.read, r#""rust"*"#, false, 10, 0).await.unwrap();
        assert_eq!((ids.len(), total), (3, 3));
        let (ids, total) = search(&db.read, r#""rust"*"#, true, 10, 0).await.unwrap();
        assert_eq!(total, 2);
        assert!(!ids.contains(&draft));
        let (page2, total) = search(&db.read, r#""rust"*"#, true, 1, 1).await.unwrap();
        assert_eq!((page2.len(), total), (1, 2));
        set_deleted(&db.write, a, Some("2026-01-02T00:00:00.000Z"))
            .await
            .unwrap();
        assert_eq!(
            search(&db.read, r#""rust"*"#, true, 10, 0).await.unwrap().1,
            1
        );
    }

    #[tokio::test]
    async fn index_replaces_and_unindex_removes() {
        let (_dir, db) = test_db().await;
        let id = published(&db, "old", "").await;
        index(&db.write, id, "new", "", "").await.unwrap();
        assert!(
            search(&db.read, r#""old"*"#, false, 10, 0)
                .await
                .unwrap()
                .0
                .is_empty()
        );
        assert_eq!(
            search(&db.read, r#""new"*"#, false, 10, 0).await.unwrap().0,
            [id]
        );
        unindex(&db.write, id).await.unwrap();
        assert!(
            search(&db.read, r#""new"*"#, false, 10, 0)
                .await
                .unwrap()
                .0
                .is_empty()
        );
    }
}
