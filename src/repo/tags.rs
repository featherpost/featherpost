//! Tags and the posts they label.

use sqlx::SqliteExecutor;

#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow, serde::Serialize, serde::Deserialize)]
pub struct Tag {
    pub id: i64,
    pub slug: String,
    pub name: String,
}

/// The ID of the tag with this slug, creating it with `name` if needed.
/// An existing tag keeps its name.
pub async fn upsert(db: impl SqliteExecutor<'_>, slug: &str, name: &str) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "INSERT INTO tags (slug, name) VALUES (?, ?) \
         ON CONFLICT (slug) DO UPDATE SET name = name RETURNING id",
    )
    .bind(slug)
    .bind(name)
    .fetch_one(db)
    .await?)
}

/// Replace the post's tags with `tag_ids`.
pub async fn set_for_post(
    db: &mut sqlx::SqliteConnection,
    post_id: i64,
    tag_ids: &[i64],
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM post_tags WHERE post_id = ?")
        .bind(post_id)
        .execute(&mut *db)
        .await?;
    for tag_id in tag_ids {
        sqlx::query("INSERT OR IGNORE INTO post_tags (post_id, tag_id) VALUES (?, ?)")
            .bind(post_id)
            .bind(tag_id)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

/// The post's tags, by name.
pub async fn for_post(db: impl SqliteExecutor<'_>, post_id: i64) -> anyhow::Result<Vec<Tag>> {
    Ok(sqlx::query_as(
        "SELECT tags.id, tags.slug, tags.name FROM tags \
         JOIN post_tags ON post_tags.tag_id = tags.id \
         WHERE post_tags.post_id = ? ORDER BY tags.name COLLATE NOCASE",
    )
    .bind(post_id)
    .fetch_all(db)
    .await?)
}

pub async fn find_by_slug(db: impl SqliteExecutor<'_>, slug: &str) -> anyhow::Result<Option<Tag>> {
    Ok(
        sqlx::query_as("SELECT id, slug, name FROM tags WHERE slug = ?")
            .bind(slug)
            .fetch_optional(db)
            .await?,
    )
}

/// Tags on at least one post of the admin list (any status, the trash
/// included), only on posts of `author_id` when given; by name.
pub async fn used_in_admin(
    db: impl SqliteExecutor<'_>,
    author_id: Option<i64>,
) -> anyhow::Result<Vec<Tag>> {
    Ok(sqlx::query_as(
        "SELECT DISTINCT tags.id, tags.slug, tags.name FROM tags \
         JOIN post_tags ON post_tags.tag_id = tags.id \
         JOIN posts ON posts.id = post_tags.post_id \
         WHERE posts.placement = 'post' AND (?1 IS NULL OR posts.author_id = ?1) \
         ORDER BY tags.name COLLATE NOCASE, tags.id",
    )
    .bind(author_id)
    .fetch_all(db)
    .await?)
}

/// A tag with the number of published posts that use it.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct TagCountRow {
    pub name: String,
    pub slug: String,
    pub count: i64,
}

/// Tags used by at least one published, live post: most used first, then
/// by name.
pub async fn published_with_counts(
    db: impl SqliteExecutor<'_>,
) -> anyhow::Result<Vec<TagCountRow>> {
    Ok(sqlx::query_as(
        "SELECT tags.name, tags.slug, count(*) AS count FROM tags \
         JOIN post_tags ON post_tags.tag_id = tags.id \
         JOIN posts ON posts.id = post_tags.post_id \
         WHERE posts.status = 'published' AND posts.deleted_at IS NULL \
         AND posts.placement = 'post' \
         GROUP BY tags.id ORDER BY count DESC, tags.name COLLATE NOCASE, tags.id",
    )
    .fetch_all(db)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::repo::posts::tests::author;

    #[tokio::test]
    async fn upsert_keeps_first_name() {
        let (_dir, db) = test_db().await;
        let a = upsert(&db.write, "rust", "Rust").await.unwrap();
        let b = upsert(&db.write, "rust", "RUST").await.unwrap();
        assert_eq!(a, b);
        let tag = find_by_slug(&db.read, "rust").await.unwrap().unwrap();
        assert_eq!((tag.id, tag.name.as_str()), (a, "Rust"));
        assert!(find_by_slug(&db.read, "nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn set_for_post_replaces() {
        let (_dir, db) = test_db().await;
        let post = crate::repo::posts::insert(&db.write, author(&db).await)
            .await
            .unwrap();
        let a = upsert(&db.write, "sqlite", "SQLite").await.unwrap();
        let b = upsert(&db.write, "devops", "devops").await.unwrap();
        set_for_post(&mut db.write.acquire().await.unwrap(), post, &[a, b])
            .await
            .unwrap();
        let names: Vec<_> = for_post(&db.read, post)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(names, ["devops", "SQLite"]);
        set_for_post(&mut db.write.acquire().await.unwrap(), post, &[b])
            .await
            .unwrap();
        let ids: Vec<_> = for_post(&db.read, post)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, [b]);
        set_for_post(&mut db.write.acquire().await.unwrap(), post, &[])
            .await
            .unwrap();
        assert!(for_post(&db.read, post).await.unwrap().is_empty());
    }
}
