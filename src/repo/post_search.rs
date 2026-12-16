//! The posts' full-text index (FTS5).

use sqlx::SqliteExecutor;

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
/// `published_only`); `author_id` keeps one author's posts. The About page
/// is never found.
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
         AND posts.placement = 'post' AND (?2 IS NULL OR posts.author_id = ?2)"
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
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::repo::posts::tests::author;
    use crate::repo::posts::{insert, set_deleted, set_status};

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
