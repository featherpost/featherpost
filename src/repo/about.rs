//! The About page: the post that holds it and the `about_page` row with
//! its PDF. Its content stamp is kept by triggers (migration 0018).

use sqlx::SqliteExecutor;

use super::posts::PostRow;

/// The one `about_page` row.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct AboutRow {
    /// When the page's content last changed (a new revision or HTML
    /// version, or a post became the page).
    pub content_changed_at: Option<String>,
    /// File name of the last upload and the revision or version it made.
    pub source_name: Option<String>,
    /// ID of that revision or HTML version; `None` while `source_name` is.
    pub source_content_id: Option<i64>,
    /// The PDF: all five fields are set or none.
    /// Hex SHA-256 of the file, which is also its name on disk.
    pub pdf_sha256: Option<String>,
    /// The uploaded file's cleaned name.
    pub pdf_name: Option<String>,
    /// Size in bytes.
    pub pdf_size: Option<i64>,
    /// UTC stamp of the upload.
    pub pdf_uploaded_at: Option<String>,
    /// UTC stamp of the upload or of the last "the PDF is still right".
    pub pdf_checked_at: Option<String>,
    /// The download button's text set by the owner; `None` for the
    /// theme's own. Kept apart from the PDF (migration 0019).
    pub pdf_label: Option<String>,
}

/// The `about_page` row.
pub async fn get(db: impl SqliteExecutor<'_>) -> anyhow::Result<AboutRow> {
    Ok(sqlx::query_as(
        "SELECT content_changed_at, source_name, source_content_id, pdf_sha256, pdf_name, \
         pdf_size, pdf_uploaded_at, pdf_checked_at, pdf_label FROM about_page WHERE id = 1",
    )
    .fetch_one(db)
    .await?)
}

/// The post that is the About page, if there is one.
pub async fn find_post(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<PostRow>> {
    let sql = format!(
        "SELECT {} FROM posts WHERE placement = 'about'",
        super::posts::COLUMNS
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_optional(db)
        .await?)
}

/// Whether the About page exists and is published (not in the trash).
pub async fn is_published(db: impl SqliteExecutor<'_>) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM posts WHERE placement = 'about' \
         AND status = 'published' AND deleted_at IS NULL)",
    )
    .fetch_one(db)
    .await?)
}

/// Set a post's placement (`post`, `about` or `about_old`). Fails when it
/// would make a second About page.
pub async fn set_placement(
    db: impl SqliteExecutor<'_>,
    id: i64,
    placement: &str,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE posts SET placement = ? WHERE id = ?")
        .bind(placement)
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Record the file name of the last upload and the revision or version it
/// created (`None`, `None` forgets them).
pub async fn set_source(
    db: impl SqliteExecutor<'_>,
    name: Option<&str>,
    content_id: Option<i64>,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE about_page SET source_name = ?, source_content_id = ? WHERE id = 1")
        .bind(name)
        .bind(content_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Store the PDF (`sha256`, file `name`, `size`), uploaded and checked now.
pub async fn set_pdf(
    db: impl SqliteExecutor<'_>,
    sha256: &str,
    name: &str,
    size: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE about_page SET pdf_sha256 = ?, pdf_name = ?, pdf_size = ?, \
         pdf_uploaded_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), \
         pdf_checked_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = 1",
    )
    .bind(sha256)
    .bind(name)
    .bind(size)
    .execute(db)
    .await?;
    Ok(())
}

/// Set the download button's text; `None` for the theme's own.
pub async fn set_pdf_label(db: impl SqliteExecutor<'_>, label: Option<&str>) -> anyhow::Result<()> {
    sqlx::query("UPDATE about_page SET pdf_label = ? WHERE id = 1")
        .bind(label)
        .execute(db)
        .await?;
    Ok(())
}

/// Forget the PDF.
pub async fn clear_pdf(db: impl SqliteExecutor<'_>) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE about_page SET pdf_sha256 = NULL, pdf_name = NULL, pdf_size = NULL, \
         pdf_uploaded_at = NULL, pdf_checked_at = NULL WHERE id = 1",
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Say the PDF still matches the page, as of now. `false` when there is
/// no PDF.
pub async fn confirm_pdf(db: impl SqliteExecutor<'_>) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE about_page SET pdf_checked_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         WHERE id = 1 AND pdf_sha256 IS NOT NULL",
    )
    .execute(db)
    .await?;
    Ok(done.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_db;
    use crate::repo::posts::tests::author;
    use crate::repo::posts::{insert, set_current_revision, set_display_mode};

    #[tokio::test]
    async fn only_one_about_row() {
        let (_dir, db) = test_db().await;
        let user = author(&db).await;
        let a = insert(&db.write, user).await.unwrap();
        let b = insert(&db.write, user).await.unwrap();
        assert!(find_post(&db.read).await.unwrap().is_none());
        set_placement(&db.write, a, "about").await.unwrap();
        assert_eq!(find_post(&db.read).await.unwrap().unwrap().id, a);
        assert!(set_placement(&db.write, b, "about").await.is_err());
        set_placement(&db.write, a, "about_old").await.unwrap();
        set_placement(&db.write, b, "about").await.unwrap();
        assert_eq!(find_post(&db.read).await.unwrap().unwrap().id, b);
        assert!(set_placement(&db.write, b, "other").await.is_err());
    }

    #[tokio::test]
    async fn about_row_starts_empty_and_published_follows_status() {
        let (_dir, db) = test_db().await;
        let row = get(&db.read).await.unwrap();
        assert!(row.content_changed_at.is_none() && row.pdf_sha256.is_none());
        let id = insert(&db.write, author(&db).await).await.unwrap();
        set_placement(&db.write, id, "about").await.unwrap();
        assert!(!is_published(&db.read).await.unwrap());
        crate::repo::posts::set_status(
            &db.write,
            id,
            "published",
            Some("2026-01-01T00:00:00.000Z"),
        )
        .await
        .unwrap();
        assert!(is_published(&db.read).await.unwrap());
        crate::repo::posts::set_deleted(&db.write, id, Some("2026-01-02T00:00:00.000Z"))
            .await
            .unwrap();
        assert!(!is_published(&db.read).await.unwrap());
    }

    #[tokio::test]
    async fn content_change_is_stamped() {
        let (_dir, db) = test_db().await;
        let id = insert(&db.write, author(&db).await).await.unwrap();
        // A normal post never touches the stamp.
        set_current_revision(&db.write, id, 1).await.unwrap();
        assert!(get(&db.read).await.unwrap().content_changed_at.is_none());

        // Becoming the page stamps it.
        set_placement(&db.write, id, "about").await.unwrap();
        let placed = get(&db.read).await.unwrap().content_changed_at;
        assert!(placed.is_some());

        sqlx::query("UPDATE about_page SET content_changed_at = 'old'")
            .execute(&db.write)
            .await
            .unwrap();
        set_display_mode(&db.write, id, "fullscreen").await.unwrap();
        assert_eq!(
            get(&db.read).await.unwrap().content_changed_at.as_deref(),
            Some("old")
        );
        // Writing the same revision again is not a change.
        set_current_revision(&db.write, id, 1).await.unwrap();
        assert_eq!(
            get(&db.read).await.unwrap().content_changed_at.as_deref(),
            Some("old")
        );
        set_current_revision(&db.write, id, 2).await.unwrap();
        assert_ne!(
            get(&db.read).await.unwrap().content_changed_at.as_deref(),
            Some("old")
        );

        sqlx::query("UPDATE about_page SET content_changed_at = 'old'")
            .execute(&db.write)
            .await
            .unwrap();
        crate::repo::posts::set_current_html_version(&db.write, id, 9)
            .await
            .unwrap();
        assert_ne!(
            get(&db.read).await.unwrap().content_changed_at.as_deref(),
            Some("old")
        );
    }

    #[tokio::test]
    async fn about_page_changes_bump_content_version() {
        let (_dir, db) = test_db().await;
        let seq = || async {
            sqlx::query_scalar::<_, i64>("SELECT seq FROM content_version WHERE id = 1")
                .fetch_one(&db.read)
                .await
                .unwrap()
        };
        let before = seq().await;
        set_source(&db.write, Some("cv.md"), Some(3)).await.unwrap();
        let after_source = seq().await;
        assert!(after_source > before);
        sqlx::query(
            "UPDATE about_page SET pdf_sha256 = 'a', pdf_name = 'cv.pdf', pdf_size = 1, \
             pdf_uploaded_at = 'now', pdf_checked_at = 'now'",
        )
        .execute(&db.write)
        .await
        .unwrap();
        assert!(seq().await > after_source);
        // The PDF columns are all set or all NULL.
        assert!(
            sqlx::query("UPDATE about_page SET pdf_name = NULL")
                .execute(&db.write)
                .await
                .is_err()
        );
    }
}
