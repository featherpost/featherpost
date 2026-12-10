//! Saved versions of a rich-text post.

use sqlx::SqliteExecutor;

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
