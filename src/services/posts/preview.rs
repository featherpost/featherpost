//! The preview of a post as readers would see it, and who may open it.

use crate::db::Db;
use crate::render::doc::Heading;
use crate::repo;
use crate::services::ServiceError;
use crate::services::html_posts::HtmlView;
use crate::services::users::User;

use super::checks::{EDIT, check};
use super::public::{parse_outline, reading_minutes};
use super::{Post, Special, Tag};

/// What a preview link shows.
#[derive(Clone, Debug)]
pub struct PreviewPost {
    pub id: i64,
    pub title: String,
    pub summary: String,
    /// The publication time, or now for a post that is not published yet.
    pub published_at: String,
    /// Sanitised HTML from `render::doc`.
    pub body_html: String,
    pub tags: Vec<Tag>,
    pub outline: Vec<Heading>,
    pub reading_minutes: u32,
    /// `text` or `html`.
    pub kind: String,
    /// For an HTML post: its current version, framed by the web layer
    /// (`body_html` is then empty).
    pub html: Option<HtmlView>,
    /// The special page it is, if any: each is shown in its own way.
    pub special: Option<Special>,
}

/// The newest text of a post for its preview: the autosave if there is one,
/// else the current revision, whatever the status. A trashed post is
/// `NotFound`. A post without a publish date shows `now` as its date. An
/// HTML post shows its current version, whatever the status. No user is
/// checked: the caller holds a preview link, signed only for a user who
/// passed [`check_previewable`].
pub async fn preview(db: &Db, id: i64, now: jiff::Timestamp) -> Result<PreviewPost, ServiceError> {
    let post = repo::posts::find(&db.read, id)
        .await?
        .filter(|post| post.deleted_at.is_none())
        .ok_or(ServiceError::NotFound)?;
    if post.kind == "html" {
        let row = current_html_version(db, &post).await?;
        let tags = repo::tags::for_post(&db.read, id).await?;
        return Ok(PreviewPost {
            id,
            html: Some(HtmlView::new(&post, &row)),
            special: post.special(),
            title: post.title,
            summary: post.summary,
            published_at: post.published_at.unwrap_or_else(|| now.to_string()),
            body_html: String::new(),
            tags,
            outline: Vec::new(),
            reading_minutes: reading_minutes(row.word_count),
            kind: post.kind,
        });
    }
    let revision = match repo::revisions::find_autosave(&db.read, id).await? {
        Some(autosave) => autosave,
        None => {
            let revision_id = post
                .current_revision_id
                .ok_or_else(|| anyhow::anyhow!("post {id} has no current revision"))?;
            repo::revisions::find(&db.read, revision_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("revision {revision_id} missing"))?
        }
    };
    let tags = repo::tags::for_post(&db.read, id).await?;
    Ok(PreviewPost {
        id,
        special: post.special(),
        title: revision.title,
        summary: post.summary,
        published_at: post.published_at.unwrap_or_else(|| now.to_string()),
        body_html: revision.body_html,
        tags,
        outline: parse_outline(&revision.outline_json, revision.id),
        reading_minutes: reading_minutes(revision.word_count),
        kind: post.kind,
        html: None,
    })
}

/// The live version of an HTML post; a missing one is an internal error
/// (every HTML post is created with its first version).
pub(super) async fn current_html_version(
    db: &Db,
    post: &Post,
) -> Result<repo::html_posts::VersionRow, ServiceError> {
    let version_id = post
        .current_html_version_id
        .ok_or_else(|| anyhow::anyhow!("HTML post {} has no current version", post.id))?;
    Ok(repo::html_posts::find_by_id(&db.read, version_id)
        .await?
        .filter(|row| row.post_id == post.id)
        .ok_or_else(|| anyhow::anyhow!("HTML version {version_id} missing"))?)
}

/// `Ok` when `actor` may make a preview link for the post: it exists, is
/// not in the trash, and `actor` may edit it. Reads only the post row, not
/// its text.
pub async fn check_previewable(db: &Db, actor: &User, id: i64) -> Result<(), ServiceError> {
    let post = repo::posts::find(&db.read, id)
        .await?
        .filter(|post| post.deleted_at.is_none())
        .ok_or(ServiceError::NotFound)?;
    check(actor, &post, EDIT.0, EDIT.1)
}

/// `Ok` while a signed preview link of the post may be served: it exists
/// and is not in the trash. The link itself is the permission (signed
/// after [`check_previewable`]). Returns the special page it is, if any.
pub async fn check_preview_link(db: &Db, id: i64) -> Result<Option<Special>, ServiceError> {
    repo::posts::find(&db.read, id)
        .await?
        .filter(|post| post.deleted_at.is_none())
        .map(|post| post.special())
        .ok_or(ServiceError::NotFound)
}
