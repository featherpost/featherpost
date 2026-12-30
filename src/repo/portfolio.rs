//! The portfolio: the post that holds it and the `portfolio_page` row with
//! its PDF and its two links to and from the blog. Its content stamp is kept
//! by triggers (migration 0021).

use sqlx::SqliteExecutor;

use super::posts::PostRow;

/// Set or clear the page's own domain.
pub async fn set_host(db: impl SqliteExecutor<'_>, host: Option<&str>) -> anyhow::Result<()> {
    sqlx::query("UPDATE portfolio_page SET host = ? WHERE id = 1")
        .bind(host)
        .execute(db)
        .await?;
    Ok(())
}

/// The one `portfolio_page` row.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct PortfolioRow {
    /// When the page's content last changed (a new HTML version, or a post
    /// became the page).
    pub content_changed_at: Option<String>,
    /// File name of the last upload and the version it made.
    pub source_name: Option<String>,
    /// ID of that HTML version; `None` while `source_name` is.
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
    /// default. Kept apart from the PDF.
    pub pdf_label: Option<String>,
    /// The PDF came from the About page and was not replaced since.
    pub pdf_from_about: bool,
    /// The page shows a link to the blog.
    pub link_to_blog: bool,
    /// The blog's menu (and sitemap) lists the page.
    pub in_blog_menu: bool,
    /// The page's own domain, lowercase ASCII; `None` while it is at
    /// `/portfolio` of the blog.
    pub host: Option<String>,
}

/// The `portfolio_page` row.
pub async fn get(db: impl SqliteExecutor<'_>) -> anyhow::Result<PortfolioRow> {
    Ok(sqlx::query_as(
        "SELECT content_changed_at, source_name, source_content_id, pdf_sha256, pdf_name, \
         pdf_size, pdf_uploaded_at, pdf_checked_at, pdf_label, pdf_from_about, link_to_blog, \
         in_blog_menu, host FROM portfolio_page WHERE id = 1",
    )
    .fetch_one(db)
    .await?)
}

/// The post that is the portfolio, if there is one.
pub async fn find_post(db: impl SqliteExecutor<'_>) -> anyhow::Result<Option<PostRow>> {
    let sql = format!(
        "SELECT {} FROM posts WHERE placement = 'portfolio'",
        super::posts::COLUMNS
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_optional(db)
        .await?)
}

/// Whether the portfolio exists and is published (not in the trash).
pub async fn is_published(db: impl SqliteExecutor<'_>) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM posts WHERE placement = 'portfolio' \
         AND status = 'published' AND deleted_at IS NULL)",
    )
    .fetch_one(db)
    .await?)
}

/// Whether the blog's menu lists the portfolio: it is published and the
/// owner wants it there.
pub async fn in_menu(db: impl SqliteExecutor<'_>) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM posts, portfolio_page WHERE placement = 'portfolio' \
         AND status = 'published' AND deleted_at IS NULL AND in_blog_menu = 1)",
    )
    .fetch_one(db)
    .await?)
}

/// Record the file name of the last upload and the version it created
/// (`None`, `None` forgets them).
pub async fn set_source(
    db: impl SqliteExecutor<'_>,
    name: Option<&str>,
    content_id: Option<i64>,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE portfolio_page SET source_name = ?, source_content_id = ? WHERE id = 1")
        .bind(name)
        .bind(content_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Set the page's link to the blog and its place in the blog's menu.
pub async fn set_links(
    db: impl SqliteExecutor<'_>,
    to_blog: bool,
    in_menu: bool,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE portfolio_page SET link_to_blog = ?, in_blog_menu = ? WHERE id = 1")
        .bind(to_blog)
        .bind(in_menu)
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
        "UPDATE portfolio_page SET pdf_sha256 = ?, pdf_name = ?, pdf_size = ?, pdf_from_about = 0, \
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

/// Set the download button's text; `None` for the default.
pub async fn set_pdf_label(db: impl SqliteExecutor<'_>, label: Option<&str>) -> anyhow::Result<()> {
    sqlx::query("UPDATE portfolio_page SET pdf_label = ? WHERE id = 1")
        .bind(label)
        .execute(db)
        .await?;
    Ok(())
}

/// Forget the PDF.
pub async fn clear_pdf(db: impl SqliteExecutor<'_>) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE portfolio_page SET pdf_sha256 = NULL, pdf_name = NULL, pdf_size = NULL, \
         pdf_uploaded_at = NULL, pdf_checked_at = NULL, pdf_from_about = 0 WHERE id = 1",
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Say the PDF still matches the page, as of now. `false` when there is
/// no PDF.
pub async fn confirm_pdf(db: impl SqliteExecutor<'_>) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE portfolio_page SET pdf_checked_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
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
    use crate::repo::posts::{insert_html, set_current_html_version, set_placement, set_status};

    #[tokio::test]
    async fn one_portfolio_beside_one_about_page() {
        let (_dir, db) = test_db().await;
        let user = author(&db).await;
        let a = insert_html(&db.write, user).await.unwrap();
        let b = insert_html(&db.write, user).await.unwrap();
        assert!(find_post(&db.read).await.unwrap().is_none());
        set_placement(&db.write, a, "portfolio").await.unwrap();
        assert_eq!(find_post(&db.read).await.unwrap().unwrap().id, a);
        assert!(set_placement(&db.write, b, "portfolio").await.is_err());
        set_placement(&db.write, b, "about").await.unwrap();
        set_placement(&db.write, a, "portfolio_old").await.unwrap();
        assert!(find_post(&db.read).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn the_menu_needs_a_published_page_and_the_switch() {
        let (_dir, db) = test_db().await;
        let row = get(&db.read).await.unwrap();
        assert!(row.link_to_blog && row.in_blog_menu && !row.pdf_from_about);
        let id = insert_html(&db.write, author(&db).await).await.unwrap();
        set_placement(&db.write, id, "portfolio").await.unwrap();
        assert!(!in_menu(&db.read).await.unwrap());
        set_status(&db.write, id, "published", Some("2026-01-01T00:00:00.000Z"))
            .await
            .unwrap();
        assert!(is_published(&db.read).await.unwrap() && in_menu(&db.read).await.unwrap());
        set_links(&db.write, true, false).await.unwrap();
        assert!(is_published(&db.read).await.unwrap() && !in_menu(&db.read).await.unwrap());
    }

    #[tokio::test]
    async fn a_new_version_stamps_only_the_portfolio() {
        let (_dir, db) = test_db().await;
        let id = insert_html(&db.write, author(&db).await).await.unwrap();
        set_placement(&db.write, id, "portfolio").await.unwrap();
        sqlx::query("UPDATE portfolio_page SET content_changed_at = 'old'")
            .execute(&db.write)
            .await
            .unwrap();
        set_current_html_version(&db.write, id, 9).await.unwrap();
        assert_ne!(
            get(&db.read).await.unwrap().content_changed_at.as_deref(),
            Some("old")
        );
        let about = crate::repo::about::get(&db.read).await.unwrap();
        assert!(about.content_changed_at.is_none());
    }

    #[tokio::test]
    async fn the_pdf_columns_are_all_set_or_none() {
        let (_dir, db) = test_db().await;
        set_pdf(&db.write, "a", "cv.pdf", 1).await.unwrap();
        assert!(
            sqlx::query("UPDATE portfolio_page SET pdf_name = NULL")
                .execute(&db.write)
                .await
                .is_err()
        );
        clear_pdf(&db.write).await.unwrap();
        assert!(get(&db.read).await.unwrap().pdf_sha256.is_none());
    }
}
