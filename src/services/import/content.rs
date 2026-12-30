//! The post a Markdown confirm writes: a new draft, or the About page's new
//! content.

use sqlx::SqliteConnection;

use crate::db;
use crate::repo;
use crate::services::ServiceError;
use crate::services::media;
use crate::services::posts::special::{Stated, put_text};
use crate::services::posts::{self, Imported};
use crate::services::users::User;

use super::confirm::StoredImport;
use super::session::Meta;
use super::{Target, refused};

/// Write the converted entry to its target, inside `tx` (not committed).
/// Returns the post ID and the action the caller audits.
pub(super) async fn put_content(
    tx: &mut SqliteConnection,
    actor: &User,
    meta: &Meta,
    stored: &StoredImport,
) -> Result<(i64, &'static str), ServiceError> {
    match meta.target {
        Target::Post => Ok((create_post(tx, actor, meta, stored).await?, "post.created")),
        Target::About => put_on_about_page(tx, actor, meta, stored).await,
        // The upload is refused in step 1; a session cannot get here.
        Target::Portfolio => Err(refused("error.import_portfolio_md")),
    }
}

/// The draft of a Markdown import and its media references.
async fn create_post(
    tx: &mut SqliteConnection,
    actor: &User,
    meta: &Meta,
    stored: &StoredImport,
) -> Result<i64, ServiceError> {
    let fields = &stored.fields;
    let tags: Vec<&str> = fields.tags.iter().map(String::as_str).collect();
    let published_at = fields.published_at.map(db::timestamp);
    let source = format!("{}:{}", meta.name, meta.entry.as_deref().unwrap_or(""));
    let post_id = posts::create_imported(
        tx,
        actor,
        &Imported {
            title: &fields.title,
            summary: &fields.summary,
            slug: fields.slug.as_deref(),
            tags: &tags,
            content_json: &stored.content_json,
            published_at: published_at.as_deref(),
            import_source: &source,
        },
    )
    .await?;
    media::sync_refs(tx, post_id, &stored.content_json).await?;
    Ok(post_id)
}

/// Make a Markdown import the About page's content. Returns the page's post
/// ID and the audit action: a new post, or a revision of the page.
async fn put_on_about_page(
    tx: &mut SqliteConnection,
    actor: &User,
    meta: &Meta,
    stored: &StoredImport,
) -> Result<(i64, &'static str), ServiceError> {
    let before = repo::about::find_post(&mut *tx).await?.map(|page| page.id);
    let fields = &stored.fields;
    let stated = Stated {
        title: fields.title_stated.then_some(fields.title.as_str()),
        summary: Some(fields.summary.as_str()).filter(|summary| !summary.is_empty()),
        fallback_title: &fields.title,
    };
    let id = put_text(tx, actor, &stored.content_json, &stated, &meta.name).await?;
    let action = if before == Some(id) {
        "post.revision_added"
    } else {
        "post.created"
    };
    Ok((id, action))
}
