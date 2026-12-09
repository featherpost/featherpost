//! Tags as readers see them.

use super::ServiceError;
use crate::db::Db;
use crate::repo;

/// A tag with the number of published posts that use it.
#[derive(Clone, Debug, serde::Serialize)]
pub struct TagCount {
    pub name: String,
    pub slug: String,
    pub count: i64,
}

/// Tags used by published posts, most used first then by name. A tag used
/// only by drafts, scheduled or trashed posts is left out.
pub async fn published_with_counts(db: &Db) -> Result<Vec<TagCount>, ServiceError> {
    let rows = repo::tags::published_with_counts(&db.read).await?;
    Ok(rows
        .into_iter()
        .map(|row| TagCount {
            name: row.name,
            slug: row.slug,
            count: row.count,
        })
        .collect())
}
