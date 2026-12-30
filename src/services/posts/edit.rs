//! Creating and editing a rich-text post: drafts, autosave, revisions,
//! the cover.

use serde_json::json;
use sqlx::SqliteConnection;

use crate::db::Db;
use crate::render::doc::{self};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::media;
use crate::services::search::fold_d;
use crate::services::slugs::valid_slug;
use crate::services::users::User;

use super::checks::{
    EDIT, audit, check, check_visible, editable_post, editable_text_post, refuse_special,
};
use super::fields::{
    Meta, check_cover, check_meta, fonts_json, new_revision, outline_json, render, save_in,
    valid_title, write_cover, write_meta,
};
use super::{Post, Revision, RevisionSummary, Tag};

/// What the editor sends on a manual save.
#[derive(Clone, Debug)]
pub struct Draft<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    /// A slug typed by the admin; `None` keeps the current one (or derives
    /// one from the title while there is none).
    pub slug: Option<&'a str>,
    pub content_json: &'a str,
    pub tags: &'a [&'a str],
    /// The library image shown as the post's cover; `None` shows none.
    pub cover_media_id: Option<i64>,
}

/// Everything the editor needs to open a post.
#[derive(Clone, Debug)]
pub struct Editable {
    pub post: Post,
    pub revision: Revision,
    /// Unsaved work newer than `revision`, offered for recovery.
    pub autosave: Option<Revision>,
    pub tags: Vec<Tag>,
}

/// Create an empty draft; returns its ID.
pub async fn create(db: &Db, actor: &User) -> Result<i64, ServiceError> {
    access::require(actor, Perm::PostCreate)?;
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let id = create_in(&mut tx, actor).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(id)
}

/// Create an empty draft and its first revision inside `tx` (not
/// committed); the caller has checked who may create. Returns its ID.
pub(crate) async fn create_in(
    tx: &mut SqliteConnection,
    actor: &User,
) -> Result<i64, ServiceError> {
    let rendered = render(doc::empty_doc())?;
    let fonts = fonts_json(&rendered);
    let outline = outline_json(&rendered);
    let id = repo::posts::insert(&mut *tx, actor.id).await?;
    let revision = repo::revisions::insert(
        &mut *tx,
        &new_revision(id, "", doc::empty_doc(), &rendered, &fonts, &outline, actor),
    )
    .await?;
    repo::posts::set_current_revision(&mut *tx, id, revision).await?;
    Ok(id)
}

/// Create a post with its first save in one go; returns its ID. When the
/// draft is not valid nothing is stored, so a failed first save leaves no
/// empty post behind.
pub async fn create_with(db: &Db, actor: &User, draft: &Draft<'_>) -> Result<i64, ServiceError> {
    access::require(actor, Perm::PostCreate)?;
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let id = repo::posts::insert(&mut *tx, actor.id).await?;
    let post = repo::posts::find(&mut *tx, id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("post {id} vanished"))?;
    // Dropping `tx` on an error rolls the insert back.
    save_in(&mut tx, actor, &post, draft, Some(draft.tags), None).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(id)
}

/// A draft built by an import (see `services::import`).
pub(crate) struct Imported<'a> {
    /// At most [`MAX_TITLE_CHARS`] characters.
    pub title: &'a str,
    /// At most 300 characters.
    pub summary: &'a str,
    /// A slug the import asks for (front matter); used when it is valid and
    /// free, else one is derived from the title.
    pub slug: Option<&'a str>,
    pub tags: &'a [&'a str],
    pub content_json: &'a str,
    /// When the post was first published elsewhere (RFC 3339, UTC); kept
    /// so publishing the draft keeps that date.
    pub published_at: Option<&'a str>,
    /// Stored on the revision, e.g. `bundle.zip:post.md`.
    pub import_source: &'a str,
}

/// Create a draft from an import inside `tx` (not committed): the post,
/// its first revision (with `import_source`), title, summary, slug, tags,
/// search index and, when given, `published_at`. Media references and the
/// audit row are the caller's, in the same transaction. Returns the ID.
pub(crate) async fn create_imported(
    tx: &mut SqliteConnection,
    actor: &User,
    imported: &Imported<'_>,
) -> Result<i64, ServiceError> {
    let id = repo::posts::insert(&mut *tx, actor.id).await?;
    let post = repo::posts::find(&mut *tx, id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("post {id} vanished"))?;
    let slug = match imported.slug {
        Some(slug)
            if valid_slug(slug) && !repo::posts::slug_taken(&mut *tx, slug, Some(id)).await? =>
        {
            Some(slug)
        }
        _ => None,
    };
    let meta = check_meta(
        tx,
        &post,
        &Meta {
            title: imported.title,
            summary: imported.summary,
            slug,
            tags: Some(imported.tags),
        },
    )
    .await?;
    let rendered = render(imported.content_json)?;
    let fonts = fonts_json(&rendered);
    let outline = outline_json(&rendered);
    let revision = repo::revisions::insert_with_source(
        &mut *tx,
        &new_revision(
            id,
            &meta.title,
            imported.content_json,
            &rendered,
            &fonts,
            &outline,
            actor,
        ),
        Some(imported.import_source),
    )
    .await?;
    repo::posts::set_current_revision(&mut *tx, id, revision).await?;
    write_meta(tx, id, &meta).await?;
    if let Some(at) = imported.published_at {
        repo::posts::set_status(&mut *tx, id, "draft", Some(at)).await?;
    }
    repo::posts::index(
        &mut *tx,
        id,
        &fold_d(&meta.title),
        &fold_d(&meta.summary),
        &fold_d(&rendered.text),
    )
    .await?;
    Ok(id)
}

/// Save the editor's content as a new revision. An HTML post is
/// `NotFound`: its content is its uploaded versions.
pub async fn save(db: &Db, actor: &User, id: i64, draft: &Draft<'_>) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_text_post(&mut tx, actor, id).await?;
    save_in(&mut tx, actor, &post, draft, Some(draft.tags), None).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Store unsaved work. Readers keep seeing the last manual save.
/// Returns when it was stored (RFC 3339, UTC). An HTML post is `NotFound`,
/// as for [`save`]: it has no rich text.
pub async fn autosave(
    db: &Db,
    actor: &User,
    id: i64,
    title: &str,
    content_json: &str,
) -> Result<String, ServiceError> {
    let title = valid_title(title)?;
    let rendered = render(content_json)?;
    let fonts = fonts_json(&rendered);
    let outline = outline_json(&rendered);
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    editable_text_post(&mut tx, actor, id).await?;
    let (_, saved_at) = repo::revisions::upsert_autosave(
        &mut *tx,
        &new_revision(id, title, content_json, &rendered, &fonts, &outline, actor),
    )
    .await?;
    media::sync_refs(&mut tx, id, content_json).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(saved_at)
}

/// A rich-text post for the editor; an HTML post is `NotFound`, and so is
/// a post `actor` may not edit.
pub async fn get_for_edit(db: &Db, actor: &User, id: i64) -> Result<Editable, ServiceError> {
    let post = repo::posts::find(&db.read, id)
        .await?
        .filter(|post| post.kind != "html")
        .ok_or(ServiceError::NotFound)?;
    check(actor, &post, EDIT.0, EDIT.1)?;
    let revision_id = post
        .current_revision_id
        .ok_or_else(|| anyhow::anyhow!("post {id} has no current revision"))?;
    let revision = repo::revisions::find(&db.read, revision_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("revision {revision_id} missing"))?;
    // A manual save deletes the autosave, so one that exists is newer.
    let autosave = repo::revisions::find_autosave(&db.read, id).await?;
    let tags = repo::tags::for_post(&db.read, id).await?;
    Ok(Editable {
        post,
        revision,
        autosave,
        tags,
    })
}

/// Any post, text or HTML, in the trash or not (for admin pages that only
/// need its row, such as the delete-forever confirmation). `NotFound` when
/// `actor` may not see it (an author and someone else's post).
pub async fn get(db: &Db, actor: &User, id: i64) -> Result<Post, ServiceError> {
    let post = repo::posts::find(&db.read, id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    check_visible(actor, &post)?;
    Ok(post)
}

/// The post's revisions, newest first; `NotFound` for a post `actor` may
/// not edit.
pub async fn revisions(
    db: &Db,
    actor: &User,
    id: i64,
) -> Result<Vec<RevisionSummary>, ServiceError> {
    let post = repo::posts::find(&db.read, id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    check(actor, &post, EDIT.0, EDIT.1)?;
    Ok(repo::revisions::list(&db.read, id).await?)
}

/// One revision of a post; `NotFound` when it belongs to another post or
/// `actor` may not edit the post.
pub async fn revision(
    db: &Db,
    actor: &User,
    id: i64,
    revision_id: i64,
) -> Result<Revision, ServiceError> {
    let post = repo::posts::find(&db.read, id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    check(actor, &post, EDIT.0, EDIT.1)?;
    repo::revisions::find(&db.read, revision_id)
        .await?
        .filter(|rev| rev.post_id == id)
        .ok_or(ServiceError::NotFound)
}

/// Make an old revision current again, as a new revision. Summary, slug and
/// tags stay as they are. The current revision itself is
/// `Conflict("already_current")`: restoring it would only add a copy.
pub async fn restore_revision(
    db: &Db,
    actor: &User,
    id: i64,
    revision_id: i64,
) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_text_post(&mut tx, actor, id).await?;
    let old = repo::revisions::find(&mut *tx, revision_id)
        .await?
        .filter(|rev| rev.post_id == id)
        .ok_or(ServiceError::NotFound)?;
    if post.current_revision_id == Some(revision_id) {
        return Err(ServiceError::Conflict("already_current"));
    }
    let draft = Draft {
        title: &old.title,
        summary: &post.summary,
        slug: None,
        content_json: &old.content_json,
        tags: &[],
        cover_media_id: post.cover_media_id,
    };
    save_in(&mut tx, actor, &post, &draft, None, None).await?;
    audit(
        &mut tx,
        Some(actor.id),
        "post.revision_restored",
        id,
        json!({ "revision_id": revision_id }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Set or remove (`None`) the cover of post `id`, text or HTML, without
/// saving anything else: the library's "choose" form. An unknown image is
/// `InvalidInput("error.post_cover")`, a trashed post `Conflict("in_trash")`.
pub async fn set_cover(
    db: &Db,
    actor: &User,
    id: i64,
    cover: Option<i64>,
) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_post(&mut tx, actor, id, EDIT).await?;
    if cover.is_some() {
        refuse_special(&post)?;
    }
    check_cover(&mut tx, cover).await?;
    write_cover(&mut tx, actor, &post, cover).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}
