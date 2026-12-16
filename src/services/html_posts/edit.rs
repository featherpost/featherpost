//! An HTML post for its edit page, and its fields (title, slug, tags,
//! summary) saved.

use serde_json::json;
use sqlx::SqliteConnection;

use crate::db::Db;
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::posts::{self, Post};
use crate::services::search::fold_d;
use crate::services::users::User;

use super::HtmlParts;
use super::versions::{DisplayMode, HtmlVersion};

/// The details of an HTML post as the admin sends them.
#[derive(Clone, Debug)]
pub struct HtmlMeta<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    /// A slug typed by the admin; `None` keeps the current one (or derives
    /// one from the title while there is none).
    pub slug: Option<&'a str>,
    pub tags: &'a [&'a str],
    pub mode: DisplayMode,
}

/// Save the title, summary, slug, tags and display mode of an HTML post,
/// checked exactly as a text post's save checks them. The search index
/// gets the new title and summary and keeps the page text. Audited as
/// `post.meta_saved`, plus `post.display_mode_changed` when the mode
/// changes. A trashed post is `Conflict("in_trash")`.
pub async fn save_meta(
    parts: &HtmlParts<'_>,
    actor: &User,
    post_id: i64,
    meta: &HtmlMeta<'_>,
) -> Result<(), ServiceError> {
    let mut tx = parts.db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_html_post(&mut tx, actor, post_id).await?;
    if post.is_about() && meta.mode == DisplayMode::Fullscreen {
        return Err(ServiceError::Conflict("about_page"));
    }
    let checked = posts::check_meta(
        &mut tx,
        &post,
        &posts::Meta {
            title: meta.title,
            summary: meta.summary,
            slug: meta.slug,
            tags: Some(meta.tags),
        },
    )
    .await?;
    posts::write_meta(&mut tx, post_id, &checked).await?;
    repo::posts::reindex_meta(
        &mut *tx,
        post_id,
        &fold_d(&checked.title),
        &fold_d(&checked.summary),
    )
    .await?;
    posts::audit(
        &mut tx,
        Some(actor.id),
        "post.meta_saved",
        post_id,
        json!({ "slug": checked.slug }),
    )
    .await?;
    if post.display_mode != meta.mode.as_str() {
        repo::posts::set_display_mode(&mut *tx, post_id, meta.mode.as_str()).await?;
        posts::audit(
            &mut tx,
            Some(actor.id),
            "post.display_mode_changed",
            post_id,
            json!({ "mode": meta.mode.as_str() }),
        )
        .await?;
    }
    tx.commit().await.map_err(anyhow::Error::from)?;
    parts.pages.clear_pages();
    Ok(())
}

/// What the admin page of an HTML post shows.
#[derive(Clone, Debug)]
pub struct HtmlPost {
    pub post: Post,
    pub tags: Vec<posts::Tag>,
    /// Newest first.
    pub versions: Vec<HtmlVersion>,
}

/// An HTML post with its tags and versions, in the trash or not.
/// `NotFound` for a text post, a missing one or one `actor` may not see.
pub async fn get(db: &Db, actor: &User, post_id: i64) -> Result<HtmlPost, ServiceError> {
    let post = repo::posts::find(&db.read, post_id)
        .await?
        .filter(|p| p.kind == "html")
        .ok_or(ServiceError::NotFound)?;
    posts::check_visible(actor, &post)?;
    let tags = repo::tags::for_post(&db.read, post_id).await?;
    let versions = repo::html_posts::list(&db.read, post_id)
        .await?
        .into_iter()
        .map(|row| HtmlVersion::from_row(row, post.current_html_version_id))
        .collect();
    Ok(HtmlPost {
        post,
        tags,
        versions,
    })
}

/// `post` if it is an HTML post `actor` may edit, not in the trash:
/// `NotFound` for a text post, a missing one or one `actor` may not edit,
/// `Conflict("in_trash")` for a trashed one.
pub(super) fn editable(actor: &User, post: Option<Post>) -> Result<Post, ServiceError> {
    let post = post
        .filter(|p| p.kind == "html")
        .ok_or(ServiceError::NotFound)?;
    posts::check(actor, &post, Perm::PostEditOwn, Perm::PostEditAny)?;
    if post.deleted_at.is_some() {
        return Err(ServiceError::Conflict("in_trash"));
    }
    Ok(post)
}

/// The HTML post `id` if it is not in the trash, see [`editable`].
pub(super) async fn editable_html_post(
    tx: &mut SqliteConnection,
    actor: &User,
    id: i64,
) -> Result<Post, ServiceError> {
    editable(actor, repo::posts::find(&mut *tx, id).await?)
}
