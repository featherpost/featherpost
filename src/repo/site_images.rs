//! The `site_images` table: the blog's logo and page icon.

use anyhow::Context;
use sqlx::SqliteExecutor;

/// A stored image without its bytes.
#[derive(Debug, sqlx::FromRow)]
pub struct Meta {
    pub kind: String,
    pub content_type: String,
    pub width: i64,
    pub height: i64,
    pub hash: String,
    pub original_name: String,
    pub size: i64,
    pub updated_at: String,
}

/// What [`upsert`] writes.
pub struct NewImage<'a> {
    pub kind: &'a str,
    pub content_type: &'a str,
    pub bytes: &'a [u8],
    pub width: i64,
    pub height: i64,
    pub hash: &'a str,
    pub original_name: &'a str,
}

/// Metadata of every stored image (at most one per kind).
pub async fn all_meta(db: impl SqliteExecutor<'_>) -> anyhow::Result<Vec<Meta>> {
    sqlx::query_as(
        "SELECT kind, content_type, width, height, hash, original_name, \
         length(bytes) AS size, updated_at FROM site_images",
    )
    .fetch_all(db)
    .await
    .context("cannot read site images")
}

/// Insert or replace the image of its kind.
pub async fn upsert(db: impl SqliteExecutor<'_>, image: &NewImage<'_>) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO site_images (kind, content_type, bytes, width, height, hash, original_name) \
         VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(kind) DO UPDATE SET content_type = excluded.content_type, \
         bytes = excluded.bytes, width = excluded.width, height = excluded.height, \
         hash = excluded.hash, original_name = excluded.original_name, \
         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
    )
    .bind(image.kind)
    .bind(image.content_type)
    .bind(image.bytes)
    .bind(image.width)
    .bind(image.height)
    .bind(image.hash)
    .bind(image.original_name)
    .execute(db)
    .await
    .with_context(|| format!("cannot write site image {}", image.kind))?;
    Ok(())
}

/// Delete the image of `kind`; whether a row was there.
pub async fn delete(db: impl SqliteExecutor<'_>, kind: &str) -> anyhow::Result<bool> {
    let done = sqlx::query("DELETE FROM site_images WHERE kind = ?")
        .bind(kind)
        .execute(db)
        .await
        .with_context(|| format!("cannot delete site image {kind}"))?;
    Ok(done.rows_affected() > 0)
}

/// Content type, hash and bytes of the image of `kind`.
pub async fn get_bytes(
    db: impl SqliteExecutor<'_>,
    kind: &str,
) -> anyhow::Result<Option<(String, String, Vec<u8>)>> {
    sqlx::query_as("SELECT content_type, hash, bytes FROM site_images WHERE kind = ?")
        .bind(kind)
        .fetch_optional(db)
        .await
        .with_context(|| format!("cannot read site image {kind}"))
}
