//! Tool "Largest files" (view only): the 20 biggest stored items among
//! media rows (the original and its variants), HTML post versions and the
//! database, each with the posts using it.

use crate::render::media_url::{media_url, variant_path};
use crate::repo;
use crate::services::library::{self, PostRef, Variant};
use crate::services::storage::database_bytes;

use super::{CleanupSource, Item, Preview, Tool};

/// How many items the list shows.
pub const TOP: usize = 20;

/// How many posts each item lists.
const USED_BY_MAX: i64 = 5;

/// The 20 largest items, largest first.
pub async fn preview(state: &impl CleanupSource) -> Result<Preview, crate::services::ServiceError> {
    let parts = state.cleanup_parts();
    let db = parts.db;
    let limit = TOP as i64;
    let mut items = Vec::new();

    for row in repo::cleanup::largest_media(&db.read, limit).await? {
        let variants: Vec<Variant> = row
            .variants
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default();
        let thumb = variants.iter().min_by_key(|v| v.w).map_or_else(
            || media_url(&row.path),
            |v| media_url(&variant_path(&row.path, v.w)),
        );
        let (used_by, _) = library::used_by(db, None, row.id, USED_BY_MAX).await?;
        items.push(Item {
            key: format!("media:{}", row.id),
            label: row.original_name,
            bytes: u64::try_from(row.bytes).unwrap_or(0),
            ticked: false,
            tickable: false,
            note: Some("storage.kind_image".into()),
            count: None,
            used_by,
            thumb: Some(thumb),
            when: None,
            resize: None,
        });
    }

    for row in repo::cleanup::largest_versions(&db.read, limit).await? {
        items.push(Item {
            key: format!("html:{}", row.id),
            label: format!("{} · v{}", row.title, row.version),
            bytes: u64::try_from(row.size_bytes).unwrap_or(0),
            ticked: false,
            tickable: false,
            note: Some("storage.kind_html".into()),
            count: None,
            used_by: vec![PostRef {
                id: row.post_id,
                title: row.title,
                kind: row.kind,
            }],
            thumb: None,
            when: None,
            resize: None,
        });
    }

    let path = parts.database_path.to_path_buf();
    let db_bytes = tokio::task::spawn_blocking(move || database_bytes(&path))
        .await
        .map_err(anyhow::Error::from)?;
    items.push(Item {
        key: "db".into(),
        label: parts
            .database_path
            .file_name()
            .map_or_else(|| "database".into(), |n| n.to_string_lossy().into_owned()),
        bytes: db_bytes,
        ticked: false,
        tickable: false,
        note: Some("storage.kind_database".into()),
        count: None,
        used_by: Vec::new(),
        thumb: None,
        when: None,
        resize: None,
    });

    let mut preview = Preview::new(Tool::Largest, items);
    preview.items.truncate(TOP);
    preview.more = 0;
    preview.total_bytes = preview.items.iter().map(|i| i.bytes).sum();
    Ok(preview)
}
