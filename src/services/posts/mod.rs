//! Rich-text posts: drafts, revisions, tags, the life cycle and queries
//! (docs/uml/states.md §1).

use std::path::Path;

use serde_json::json;
use sqlx::SqliteConnection;

use crate::db::{self, Db};
use crate::render::doc::{self, Heading, Rendered};
use crate::repo;
use crate::repo::revisions::NewRevision;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::html_posts::{self, HtmlView};
use crate::services::media;
use crate::services::notifications::{self, Channels, Severity};
use crate::services::search::{fold_d, fts_query};
use crate::services::slugs::{MAX_SLUG_LEN, slugify, valid_slug};
use crate::services::users::User;

pub use crate::repo::posts::PostRow as Post;
pub use crate::repo::posts::TagRef;
pub use crate::repo::revisions::{RevisionRow as Revision, RevisionSummary};
pub use crate::repo::tags::Tag;

/// Most characters in a post title.
pub(crate) const MAX_TITLE_CHARS: usize = 200;
const MAX_SUMMARY_CHARS: usize = 300;
const MAX_TAGS: usize = 20;
/// Most characters in a tag name.
pub(crate) const MAX_TAG_CHARS: usize = 50;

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
    let rendered = render(doc::empty_doc())?;
    let fonts = fonts_json(&rendered);
    let outline = outline_json(&rendered);
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let id = repo::posts::insert(&mut *tx, actor.id).await?;
    let revision = repo::revisions::insert(
        &mut *tx,
        &new_revision(id, "", doc::empty_doc(), &rendered, &fonts, &outline, actor),
    )
    .await?;
    repo::posts::set_current_revision(&mut *tx, id, revision).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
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
    save_in(&mut tx, actor, &post, draft, Some(draft.tags)).await?;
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
    save_in(&mut tx, actor, &post, draft, Some(draft.tags)).await?;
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
async fn current_html_version(
    db: &Db,
    post: &Post,
) -> Result<repo::html_pages::VersionRow, ServiceError> {
    let version_id = post
        .current_html_version_id
        .ok_or_else(|| anyhow::anyhow!("HTML post {} has no current version", post.id))?;
    Ok(repo::html_pages::find_by_id(&db.read, version_id)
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
/// after [`check_previewable`]).
pub async fn check_preview_link(db: &Db, id: i64) -> Result<(), ServiceError> {
    repo::posts::find(&db.read, id)
        .await?
        .filter(|post| post.deleted_at.is_none())
        .map(|_| ())
        .ok_or(ServiceError::NotFound)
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
    save_in(&mut tx, actor, &post, &draft, None).await?;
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

/// Publish now. Needs a title; derives a slug if there is none.
pub async fn publish(db: &Db, actor: &User, id: i64) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_post(&mut tx, actor, id, PUBLISH).await?;
    if !matches!(post.status.as_str(), "draft" | "scheduled") {
        return Err(ServiceError::Conflict("wrong_status"));
    }
    ensure_slug(&mut tx, &post).await?;
    // A draft with a date was published before (then unpublished): it keeps
    // its original date. Others are published now.
    let published_at = match (&post.status[..], post.published_at) {
        ("draft", Some(earlier)) => earlier,
        _ => db::timestamp(jiff::Timestamp::now()),
    };
    repo::posts::set_status(&mut *tx, id, "published", Some(&published_at)).await?;
    audit(&mut tx, Some(actor.id), "post.published", id, json!({})).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Publish at `at`, which must be after `now`. Also moves a scheduled post.
pub async fn schedule(
    db: &Db,
    actor: &User,
    id: i64,
    at: jiff::Timestamp,
    now: jiff::Timestamp,
) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_post(&mut tx, actor, id, PUBLISH).await?;
    if !matches!(post.status.as_str(), "draft" | "scheduled") {
        return Err(ServiceError::Conflict("wrong_status"));
    }
    if at <= now {
        return Err(ServiceError::InvalidInput("error.post_schedule_past"));
    }
    ensure_slug(&mut tx, &post).await?;
    let at = db::timestamp(at);
    repo::posts::set_status(&mut *tx, id, "scheduled", Some(&at)).await?;
    audit(
        &mut tx,
        Some(actor.id),
        "post.scheduled",
        id,
        json!({ "at": at }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Scheduled → draft.
pub async fn unschedule(db: &Db, actor: &User, id: i64) -> Result<(), ServiceError> {
    back_to_draft(db, actor, id, "scheduled", "post.unscheduled").await
}

/// Published → draft, keeping `published_at` for a later republish.
pub async fn unpublish(db: &Db, actor: &User, id: i64) -> Result<(), ServiceError> {
    back_to_draft(db, actor, id, "published", "post.unpublished").await
}

async fn back_to_draft(
    db: &Db,
    actor: &User,
    id: i64,
    from: &str,
    action: &str,
) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_post(&mut tx, actor, id, PUBLISH).await?;
    if post.status != from {
        return Err(ServiceError::Conflict("wrong_status"));
    }
    // Unpublishing keeps the date so republishing restores it; a schedule
    // is cancelled together with its time.
    let keep = if from == "published" {
        post.published_at.as_deref()
    } else {
        None
    };
    repo::posts::set_status(&mut *tx, id, "draft", keep).await?;
    audit(&mut tx, Some(actor.id), action, id, json!({})).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Move to the trash. The post keeps its status.
pub async fn trash(db: &Db, actor: &User, id: i64) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    editable_post(&mut tx, actor, id, (Perm::PostTrashOwn, Perm::PostTrashAny)).await?;
    let now = db::timestamp(jiff::Timestamp::now());
    repo::posts::set_deleted(&mut *tx, id, Some(&now)).await?;
    audit(&mut tx, Some(actor.id), "post.trashed", id, json!({})).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Take out of the trash. A scheduled post comes back as a draft, so it is
/// never published by surprise.
pub async fn restore(db: &Db, actor: &User, id: i64) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = trashed_post(
        &mut tx,
        Some(actor),
        id,
        (Perm::PostRestoreOwn, Perm::PostRestoreAny),
    )
    .await?;
    if post.status == "scheduled" {
        repo::posts::set_status(&mut *tx, id, "draft", None).await?;
    }
    repo::posts::set_deleted(&mut *tx, id, None).await?;
    audit(&mut tx, Some(actor.id), "post.restored", id, json!({})).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Delete a trashed post for good, with its revisions and tag links. An
/// HTML post also loses its versions and, once the rows are gone, its
/// files in `pages_dir` (`DATA_DIR/pages`). Media the post used (in any
/// revision, or as its cover) that no other post uses (in any revision, or
/// as its cover) are deleted too, their files in `media_dir`
/// (`DATA_DIR/media`) after the commit, unless a media row names the file
/// again by then (an import stored the same bytes). Audited as
/// `post.purged` by `actor`, who needs [`Perm::PostPurge`] (else
/// `NotFound`, as for a post they may not see).
pub async fn purge(
    db: &Db,
    pages_dir: &Path,
    media_dir: &Path,
    actor: &User,
    id: i64,
) -> Result<(), ServiceError> {
    purge_checked(db, pages_dir, media_dir, Some(actor), Some(actor.id), id).await
}

/// [`purge`] for the system (cleanup runs): no role is checked, the audit
/// row names user `actor` (`None`: no user, e.g. a run whose starter was
/// deleted).
pub async fn purge_as(
    db: &Db,
    pages_dir: &Path,
    media_dir: &Path,
    actor: Option<i64>,
    id: i64,
) -> Result<(), ServiceError> {
    purge_checked(db, pages_dir, media_dir, None, actor, id).await
}

/// The purge itself; `user`, when given, is checked inside the transaction.
async fn purge_checked(
    db: &Db,
    pages_dir: &Path,
    media_dir: &Path,
    user: Option<&User>,
    actor: Option<i64>,
    id: i64,
) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = trashed_post(&mut tx, user, id, (Perm::PostPurge, Perm::PostPurge)).await?;
    repo::posts::unindex(&mut *tx, id).await?;
    // The cover is one of the post's references: let it go with them
    // (recorded first, for a cover set without one).
    if let Some(cover) = post.cover_media_id {
        repo::media::add_ref(&mut *tx, id, cover).await?;
    }
    repo::posts::set_cover(&mut *tx, id, None).await?;
    let unused_media = media::release_for_purge(&mut tx, id).await?;
    repo::posts::delete(&mut *tx, id).await?;
    audit(
        &mut tx,
        actor,
        "post.purged",
        id,
        json!({
            "title": post.title,
            "slug": post.slug,
            "kind": post.kind,
            "media_removed": unused_media.len(),
        }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    if post.kind == "html" {
        html_posts::remove_files(pages_dir, id).await;
    }
    media::remove_unused_files(db, media_dir, unused_media).await;
    Ok(())
}

/// Publish every scheduled post whose time has come (called by the
/// scheduler), with one in-admin notification per post. Returns the IDs
/// published.
pub async fn publish_due(db: &Db, now: jiff::Timestamp) -> Result<Vec<i64>, ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let due = repo::posts::due_scheduled(&mut *tx, &db::timestamp(now)).await?;
    for &id in &due {
        let post = repo::posts::find(&mut *tx, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("post {id} vanished"))?;
        repo::posts::set_status(&mut *tx, id, "published", post.published_at.as_deref()).await?;
        audit(
            &mut tx,
            None,
            "post.published",
            id,
            json!({ "by": "scheduler" }),
        )
        .await?;
        // To the post's author (administrators see it too); a locked
        // author's goes to administrators only.
        let for_user = match post.author_id {
            Some(author_id) => repo::users::find_by_id(&mut *tx, author_id)
                .await?
                .filter(|author| author.disabled_at.is_none())
                .map(|author| author.id),
            None => None,
        };
        notifications::raise(
            &mut tx,
            "post.scheduled_published",
            Severity::Info,
            &json!({ "id": id, "title": post.title }),
            for_user,
            false,
            &Channels::default(),
        )
        .await?;
    }
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(due)
}

/// Before publishing or scheduling: a title is required, and a post without
/// a slug gets one from its title (or `post-{id}`).
async fn ensure_slug(tx: &mut SqliteConnection, post: &Post) -> Result<(), ServiceError> {
    if post.title.trim().is_empty() {
        return Err(ServiceError::InvalidInput("error.post_title_required"));
    }
    if post.slug.is_some() {
        return Ok(());
    }
    let slug = match derive_slug(tx, &post.title, post.id).await? {
        Some(slug) => slug,
        None => format!("post-{}", post.id),
    };
    repo::posts::set_meta(&mut *tx, post.id, &post.title, &post.summary, Some(&slug)).await?;
    Ok(())
}

/// The post, if it exists and is in the trash. With `actor`, a post they
/// may not see, or may not act on with `perms` (own, any), is `NotFound`.
async fn trashed_post(
    tx: &mut SqliteConnection,
    actor: Option<&User>,
    id: i64,
    (own, any): (Perm, Perm),
) -> Result<Post, ServiceError> {
    let post = repo::posts::find(&mut *tx, id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    if let Some(actor) = actor {
        check(actor, &post, own, any)?;
    }
    if post.deleted_at.is_none() {
        return Err(ServiceError::Conflict("not_in_trash"));
    }
    Ok(post)
}

pub use crate::repo::posts::PostListRow as PostListItem;

const MAX_PER_PAGE: u32 = 50;

/// One page of results. `page` starts at 1.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: i64,
    pub page: u32,
    pub per_page: u32,
}

impl<T> Page<T> {
    /// Number of pages (at least 1).
    pub fn pages(&self) -> u32 {
        let per_page = i64::from(self.per_page.max(1));
        u32::try_from((self.total + per_page - 1) / per_page)
            .unwrap_or(u32::MAX)
            .max(1)
    }
}

/// Which posts the admin list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminFilter {
    /// Every post not in the trash.
    All,
    Drafts,
    Scheduled,
    Published,
    Trash,
}

/// Whose posts the admin list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorFilter {
    /// Everybody's.
    Any,
    /// The acting user's.
    Mine,
    /// One user's.
    User(i64),
}

impl AuthorFilter {
    /// The author to filter on for `actor`: someone who may not edit
    /// anybody's posts only ever sees their own.
    pub(crate) fn author_id(self, actor: &User) -> Option<i64> {
        if !access::can(actor, Perm::PostEditAny) {
            return Some(actor.id);
        }
        match self {
            AuthorFilter::Any => None,
            AuthorFilter::Mine => Some(actor.id),
            AuthorFilter::User(id) => Some(id),
        }
    }
}

/// A published post, ready for the theme.
#[derive(Clone, Debug, serde::Serialize)]
pub struct PublicPost {
    pub id: i64,
    pub slug: String,
    pub title: String,
    pub summary: String,
    pub published_at: String,
    /// Sanitised HTML from `render::doc`; empty for an HTML post (the web
    /// layer frames `html`).
    pub body_html: String,
    /// Plain text of the body, for the feed's description fallback; for an
    /// HTML post the stored excerpt of its current version.
    #[serde(skip)]
    pub body_text: String,
    pub fonts: Vec<String>,
    pub tags: Vec<Tag>,
    /// h2 and h3 headings in document order.
    pub outline: Vec<Heading>,
    /// Estimated reading time, at least 1.
    pub reading_minutes: u32,
    /// `text` or `html`.
    pub kind: String,
    /// For an HTML post: the current version to frame and the display mode.
    pub html: Option<HtmlView>,
}

/// Words read per minute for `reading_minutes`.
const WORDS_PER_MINUTE: u32 = 200;

/// Clamp paging input: page from 1, 1 to 50 per page. Returns
/// (page, per_page, limit, offset).
fn paging(page: u32, per_page: u32) -> (u32, u32, i64, i64) {
    let page = page.max(1);
    let per_page = per_page.clamp(1, MAX_PER_PAGE);
    let offset = (i64::from(page) - 1) * i64::from(per_page);
    (page, per_page, i64::from(per_page), offset)
}

/// One page of the admin list for `actor`: `filter` chooses the tab,
/// `author` whose posts (an author always gets only their own).
pub async fn list_admin(
    db: &Db,
    actor: &User,
    filter: AdminFilter,
    author: AuthorFilter,
    page: u32,
    per_page: u32,
) -> Result<Page<PostListItem>, ServiceError> {
    let author_id = author.author_id(actor);
    let (page, per_page, limit, offset) = paging(page, per_page);
    let (status, trashed) = match filter {
        AdminFilter::All => (None, false),
        AdminFilter::Drafts => (Some("draft"), false),
        AdminFilter::Scheduled => (Some("scheduled"), false),
        AdminFilter::Published => (Some("published"), false),
        AdminFilter::Trash => (None, true),
    };
    let (items, total) =
        repo::posts::list_admin(&db.read, status, trashed, author_id, limit, offset).await?;
    Ok(Page {
        items,
        total,
        page,
        per_page,
    })
}

/// A published post by slug; `None` for drafts, scheduled and trashed posts.
pub async fn published_by_slug(db: &Db, slug: &str) -> Result<Option<PublicPost>, ServiceError> {
    let Some(post) = repo::posts::find_by_slug(&db.read, slug).await? else {
        return Ok(None);
    };
    if post.status != "published" || post.deleted_at.is_some() {
        return Ok(None);
    }
    Ok(Some(public_post(db, post).await?))
}

/// The theme's view of a published post.
async fn public_post(db: &Db, post: repo::posts::PostRow) -> Result<PublicPost, ServiceError> {
    if post.kind == "html" {
        let row = current_html_version(db, &post).await?;
        let tags = repo::tags::for_post(&db.read, post.id).await?;
        let html = HtmlView::new(&post, &row);
        return Ok(html_public_post(
            PostFields {
                id: post.id,
                slug: post.slug,
                title: post.title,
                summary: post.summary,
                published_at: post.published_at,
            },
            html,
            row.excerpt,
            row.word_count,
            tags,
        ));
    }
    let revision_id = post
        .current_revision_id
        .ok_or_else(|| anyhow::anyhow!("post {} has no current revision", post.id))?;
    let revision = repo::revisions::find(&db.read, revision_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("revision {revision_id} missing"))?;
    let tags = repo::tags::for_post(&db.read, post.id).await?;
    Ok(build_public_post(
        PostFields {
            id: post.id,
            slug: post.slug,
            title: post.title,
            summary: post.summary,
            published_at: post.published_at,
        },
        RevisionFields {
            id: revision.id,
            body_html: revision.body_html,
            body_text: revision.body_text,
            fonts_used: &revision.fonts_used,
            outline_json: &revision.outline_json,
            word_count: revision.word_count,
        },
        tags,
    ))
}

/// The post columns a [`PublicPost`] is built from.
struct PostFields {
    id: i64,
    slug: Option<String>,
    title: String,
    summary: String,
    published_at: Option<String>,
}

/// The revision columns a [`PublicPost`] is built from.
struct RevisionFields<'a> {
    id: i64,
    body_html: String,
    body_text: String,
    fonts_used: &'a str,
    outline_json: &'a str,
    word_count: i64,
}

/// The one place a [`PublicPost`] is assembled, so a post page and the feed
/// cannot drift apart.
fn build_public_post(post: PostFields, revision: RevisionFields<'_>, tags: Vec<Tag>) -> PublicPost {
    PublicPost {
        id: post.id,
        slug: post.slug.unwrap_or_default(),
        title: post.title,
        summary: post.summary,
        published_at: post.published_at.unwrap_or_default(),
        body_html: revision.body_html,
        body_text: revision.body_text,
        fonts: serde_json::from_str(revision.fonts_used).unwrap_or_default(),
        tags,
        outline: parse_outline(revision.outline_json, revision.id),
        reading_minutes: reading_minutes(revision.word_count),
        kind: "text".to_string(),
        html: None,
    }
}

/// The [`PublicPost`] of an HTML post: no body (the web layer frames
/// `html`), its excerpt as the plain text, no fonts or outline.
fn html_public_post(
    post: PostFields,
    html: HtmlView,
    excerpt: String,
    word_count: i64,
    tags: Vec<Tag>,
) -> PublicPost {
    PublicPost {
        id: post.id,
        slug: post.slug.unwrap_or_default(),
        title: post.title,
        summary: post.summary,
        published_at: post.published_at.unwrap_or_default(),
        body_html: String::new(),
        body_text: excerpt,
        fonts: Vec::new(),
        tags,
        outline: Vec::new(),
        reading_minutes: reading_minutes(word_count),
        kind: "html".to_string(),
        html: Some(html),
    }
}

/// Estimated reading time for `word_count` words, at least 1.
fn reading_minutes(word_count: i64) -> u32 {
    u32::try_from(word_count)
        .unwrap_or(0)
        .div_ceil(WORDS_PER_MINUTE)
        .max(1)
}

/// A link to another post.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PostLink {
    pub slug: String,
    pub title: String,
}

/// The published posts just before and after this one, by
/// `(published_at, id)`: `(older, newer)`. Drafts, scheduled and trashed
/// posts are skipped; a post that is not public has no neighbours.
pub async fn neighbours(
    db: &Db,
    id: i64,
) -> Result<(Option<PostLink>, Option<PostLink>), ServiceError> {
    let link =
        |found: Option<(String, String)>| found.map(|(slug, title)| PostLink { slug, title });
    let older = repo::posts::neighbour(&db.read, id, true).await?;
    let newer = repo::posts::neighbour(&db.read, id, false).await?;
    Ok((link(older), link(newer)))
}

/// The newest published posts for the feed, newest first; `limit` is
/// clamped to 1..=50.
pub async fn latest_for_feed(db: &Db, limit: u32) -> Result<Vec<PublicPost>, ServiceError> {
    let limit = i64::from(limit.clamp(1, MAX_PER_PAGE));
    let rows = repo::posts::latest_published(&db.read, limit).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let fields = PostFields {
                id: row.id,
                slug: row.slug,
                title: row.title,
                summary: row.summary,
                published_at: row.published_at,
            };
            match (row.html_version, row.html_entry) {
                (Some(version), Some(entry)) if row.kind == "html" => {
                    let html = HtmlView {
                        post_id: row.id,
                        version,
                        entry,
                        mode: html_posts::DisplayMode::parse(&row.display_mode)
                            .unwrap_or(html_posts::DisplayMode::Embedded),
                    };
                    html_public_post(fields, html, row.body_text, row.word_count, row.tags)
                }
                _ => build_public_post(
                    fields,
                    RevisionFields {
                        id: row.revision_id.unwrap_or_default(),
                        body_html: row.body_html,
                        body_text: row.body_text,
                        fonts_used: &row.fonts_used,
                        outline_json: &row.outline_json,
                        word_count: row.word_count,
                    },
                    row.tags,
                ),
            }
        })
        .collect())
}

/// The outline stored with a revision. Corrupt JSON gives an empty outline
/// (the page still renders) and a warning naming the revision.
fn parse_outline(json: &str, revision_id: i64) -> Vec<Heading> {
    serde_json::from_str(json).unwrap_or_else(|error| {
        tracing::warn!(revision_id, %error, "stored outline is not valid JSON");
        Vec::new()
    })
}

/// One URL of the sitemap.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SitemapEntry {
    pub slug: String,
    pub updated_at: String,
}

/// Every published post, newest first.
pub async fn sitemap_entries(db: &Db) -> Result<Vec<SitemapEntry>, ServiceError> {
    Ok(repo::posts::sitemap(&db.read)
        .await?
        .into_iter()
        .map(|(slug, updated_at)| SitemapEntry { slug, updated_at })
        .collect())
}

/// The newest `updated_at` among published posts, for the feed's
/// `lastBuildDate`.
pub async fn last_change(db: &Db) -> Result<Option<String>, ServiceError> {
    Ok(repo::posts::last_change(&db.read).await?)
}

/// Published posts, newest first.
pub async fn list_published(
    db: &Db,
    page: u32,
    per_page: u32,
) -> Result<Page<PostListItem>, ServiceError> {
    let (page, per_page, limit, offset) = paging(page, per_page);
    let (items, total) = repo::posts::list_published(&db.read, None, limit, offset).await?;
    Ok(Page {
        items,
        total,
        page,
        per_page,
    })
}

/// Published posts with a tag; `None` when the tag does not exist or no
/// published post uses it (so drafts do not reveal their tags).
pub async fn list_published_by_tag(
    db: &Db,
    tag_slug: &str,
    page: u32,
    per_page: u32,
) -> Result<Option<(Tag, Page<PostListItem>)>, ServiceError> {
    let Some(tag) = repo::tags::find_by_slug(&db.read, tag_slug).await? else {
        return Ok(None);
    };
    let (page, per_page, limit, offset) = paging(page, per_page);
    let (items, total) = repo::posts::list_published(&db.read, Some(tag.id), limit, offset).await?;
    if total == 0 {
        return Ok(None);
    }
    Ok(Some((
        tag,
        Page {
            items,
            total,
            page,
            per_page,
        },
    )))
}

/// Search published posts, ignoring accents. Anything a reader types is
/// safe: it never reaches FTS5 as query syntax.
pub async fn search_published(
    db: &Db,
    query: &str,
    page: u32,
    per_page: u32,
) -> Result<Page<PostListItem>, ServiceError> {
    let (page, per_page, limit, offset) = paging(page, per_page);
    let Some(fts) = fts_query(query) else {
        return Ok(Page {
            items: Vec::new(),
            total: 0,
            page,
            per_page,
        });
    };
    let (ids, total) = repo::posts::search(&db.read, &fts, true, true, None, limit, offset).await?;
    let items = repo::posts::list_by_ids(&db.read, &ids).await?;
    Ok(Page {
        items,
        total,
        page,
        per_page,
    })
}

/// Search the posts `actor` may see by title, summary and text, ignoring
/// accents, among those of `author` (an author always searches only their
/// own). Drafts and scheduled posts are included, the trash is not.
pub async fn search_admin(
    db: &Db,
    actor: &User,
    query: &str,
    author: AuthorFilter,
    page: u32,
    per_page: u32,
) -> Result<Page<PostListItem>, ServiceError> {
    let author_id = author.author_id(actor);
    let (page, per_page, limit, offset) = paging(page, per_page);
    let Some(fts) = fts_query(query) else {
        return Ok(Page {
            items: Vec::new(),
            total: 0,
            page,
            per_page,
        });
    };
    let (ids, total) =
        repo::posts::search(&db.read, &fts, false, true, author_id, limit, offset).await?;
    let items = repo::posts::list_by_ids(&db.read, &ids).await?;
    Ok(Page {
        items,
        total,
        page,
        per_page,
    })
}

/// The shared body of `save` and `restore_revision`; `tags: None` keeps the
/// post's tags.
async fn save_in(
    tx: &mut SqliteConnection,
    actor: &User,
    post: &Post,
    draft: &Draft<'_>,
    tags: Option<&[&str]>,
) -> Result<(), ServiceError> {
    let meta = check_meta(
        tx,
        post,
        &Meta {
            title: draft.title,
            summary: draft.summary,
            slug: draft.slug,
            tags,
        },
    )
    .await?;
    check_cover(tx, draft.cover_media_id).await?;
    let rendered = render(draft.content_json)?;
    let fonts = fonts_json(&rendered);
    let outline = outline_json(&rendered);

    let revision = repo::revisions::insert(
        &mut *tx,
        &new_revision(
            post.id,
            &meta.title,
            draft.content_json,
            &rendered,
            &fonts,
            &outline,
            actor,
        ),
    )
    .await?;
    repo::revisions::delete_autosave(&mut *tx, post.id).await?;
    repo::posts::set_current_revision(&mut *tx, post.id, revision).await?;
    media::sync_refs(tx, post.id, draft.content_json).await?;
    write_cover(tx, actor, post, draft.cover_media_id).await?;
    write_meta(tx, post.id, &meta).await?;
    repo::posts::index(
        &mut *tx,
        post.id,
        &fold_d(&meta.title),
        &fold_d(&meta.summary),
        &fold_d(&rendered.text),
    )
    .await?;
    Ok(())
}

/// A cover must be an image of the library.
async fn check_cover(tx: &mut SqliteConnection, cover: Option<i64>) -> Result<(), ServiceError> {
    match cover {
        Some(id) if !repo::media::exists(&mut *tx, id).await? => {
            Err(ServiceError::InvalidInput("error.post_cover"))
        }
        _ => Ok(()),
    }
}

/// Give `post` the cover `cover` (checked). A new cover is recorded as a
/// use of the image, like an image in the text, and the reference stays
/// when the cover is removed or changed (as for every reference while the
/// post exists). A change is audited as `post.meta_saved` with
/// `cover_media_id`.
async fn write_cover(
    tx: &mut SqliteConnection,
    actor: &User,
    post: &Post,
    cover: Option<i64>,
) -> Result<(), ServiceError> {
    if post.cover_media_id == cover {
        return Ok(());
    }
    if let Some(media_id) = cover {
        repo::media::add_ref(&mut *tx, post.id, media_id).await?;
    }
    repo::posts::set_cover(&mut *tx, post.id, cover).await?;
    audit(
        tx,
        Some(actor.id),
        "post.meta_saved",
        post.id,
        json!({ "cover_media_id": cover }),
    )
    .await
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
    check_cover(&mut tx, cover).await?;
    write_cover(&mut tx, actor, &post, cover).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// The details a save may change, as sent. Shared by text posts and HTML
/// posts so both check them the same way.
pub(crate) struct Meta<'a> {
    pub title: &'a str,
    pub summary: &'a str,
    /// A slug typed by the admin; `None` keeps the current one (or derives
    /// one from the title while there is none).
    pub slug: Option<&'a str>,
    /// `None` keeps the post's tags.
    pub tags: Option<&'a [&'a str]>,
}

/// [`Meta`] once checked: trimmed, the slug chosen, tags as (slug, name).
pub(crate) struct CheckedMeta {
    pub title: String,
    pub summary: String,
    pub slug: Option<String>,
    pub tags: Option<Vec<(String, String)>>,
}

/// Check the details `meta` would give `post`: title length (and a title
/// at all once the post is not a draft), summary length, tags, and a
/// typed slug's form and that no other post uses it.
pub(crate) async fn check_meta(
    tx: &mut SqliteConnection,
    post: &Post,
    meta: &Meta<'_>,
) -> Result<CheckedMeta, ServiceError> {
    let title = valid_title(meta.title)?;
    // Readers see published posts and will see scheduled ones: keep a title.
    if title.is_empty() && post.status != "draft" {
        return Err(ServiceError::InvalidInput("error.post_title_required"));
    }
    let summary = meta.summary.trim();
    if summary.chars().count() > MAX_SUMMARY_CHARS {
        return Err(ServiceError::InvalidInput("error.post_summary"));
    }
    let tags = meta.tags.map(valid_tags).transpose()?;
    let slug = match meta.slug {
        Some(slug) => {
            if !valid_slug(slug) {
                return Err(ServiceError::InvalidInput("error.post_slug"));
            }
            if repo::posts::slug_taken(&mut *tx, slug, Some(post.id)).await? {
                return Err(ServiceError::Conflict("slug_taken"));
            }
            Some(slug.to_string())
        }
        None => match &post.slug {
            Some(slug) => Some(slug.clone()),
            None => derive_slug(tx, title, post.id).await?,
        },
    };
    Ok(CheckedMeta {
        title: title.to_string(),
        summary: summary.to_string(),
        slug,
        tags,
    })
}

/// Store checked details: title, summary, slug and, when given, the tags.
pub(crate) async fn write_meta(
    tx: &mut SqliteConnection,
    id: i64,
    meta: &CheckedMeta,
) -> Result<(), ServiceError> {
    repo::posts::set_meta(
        &mut *tx,
        id,
        &meta.title,
        &meta.summary,
        meta.slug.as_deref(),
    )
    .await?;
    if let Some(tags) = &meta.tags {
        let mut ids = Vec::with_capacity(tags.len());
        for (slug, name) in tags {
            ids.push(repo::tags::upsert(&mut *tx, slug, name).await?);
        }
        repo::tags::set_for_post(tx, id, &ids).await?;
    }
    Ok(())
}

/// A free slug derived from the title: `base`, `base-2` … `base-99`, then
/// `base-{id}`. `None` when the title gives no slug.
pub(crate) async fn derive_slug(
    tx: &mut SqliteConnection,
    title: &str,
    id: i64,
) -> Result<Option<String>, ServiceError> {
    let base = slugify(title);
    if base.is_empty() {
        return Ok(None);
    }
    for n in 1..=100 {
        let candidate = if n == 1 {
            base.clone()
        } else if n < 100 {
            with_suffix(&base, &n.to_string())
        } else {
            with_suffix(&base, &id.to_string())
        };
        if !repo::posts::slug_taken(&mut *tx, &candidate, Some(id)).await? {
            return Ok(Some(candidate));
        }
    }
    Err(ServiceError::Conflict("slug_taken"))
}

/// `base-suffix`, shortening `base` so the result stays within the limit.
fn with_suffix(base: &str, suffix: &str) -> String {
    let room = MAX_SLUG_LEN - suffix.len() - 1;
    let base = base[..base.len().min(room)].trim_end_matches('-');
    format!("{base}-{suffix}")
}

fn valid_title(title: &str) -> Result<&str, ServiceError> {
    let title = title.trim();
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(ServiceError::InvalidInput("error.post_title"));
    }
    Ok(title)
}

/// Tag names as (slug, name), deduplicated by slug, first spelling wins.
/// Blank names and names without a usable slug are skipped.
fn valid_tags(names: &[&str]) -> Result<Vec<(String, String)>, ServiceError> {
    let mut tags: Vec<(String, String)> = Vec::new();
    for name in names {
        let name = name.trim();
        if name.chars().count() > MAX_TAG_CHARS {
            return Err(ServiceError::InvalidInput("error.post_tags"));
        }
        let slug = slugify(name);
        if slug.is_empty() || tags.iter().any(|(s, _)| *s == slug) {
            continue;
        }
        tags.push((slug, name.to_string()));
    }
    if tags.len() > MAX_TAGS {
        return Err(ServiceError::InvalidInput("error.post_tags"));
    }
    Ok(tags)
}

/// Render a document. One over the size limit gets its own message: the
/// writer has to shorten it, not fix it.
fn render(content_json: &str) -> Result<Rendered, ServiceError> {
    doc::render(content_json).map_err(|err| match err {
        doc::DocError::TooLarge => ServiceError::InvalidInput("error.post_content_too_large"),
        doc::DocError::TooDeep | doc::DocError::Invalid => {
            ServiceError::InvalidInput("error.post_content")
        }
    })
}

fn new_revision<'a>(
    post_id: i64,
    title: &'a str,
    content_json: &'a str,
    rendered: &'a Rendered,
    fonts: &'a str,
    outline: &'a str,
    actor: &User,
) -> NewRevision<'a> {
    NewRevision {
        post_id,
        title,
        content_json,
        body_html: &rendered.html,
        body_text: &rendered.text,
        fonts_used: fonts,
        word_count: rendered.word_count,
        outline_json: outline,
        author_id: actor.id,
    }
}

/// `outline_json` as stored: a JSON array of headings.
fn outline_json(rendered: &Rendered) -> String {
    serde_json::to_string(&rendered.outline).unwrap_or_else(|_| "[]".to_string())
}

/// `fonts_used` as stored: a JSON array of font names.
fn fonts_json(rendered: &Rendered) -> String {
    serde_json::to_string(&rendered.fonts).unwrap_or_else(|_| "[]".to_string())
}

/// Editing a post: own, any.
const EDIT: (Perm, Perm) = (Perm::PostEditOwn, Perm::PostEditAny);
/// Publishing, scheduling, unscheduling, unpublishing: own, any.
const PUBLISH: (Perm, Perm) = (Perm::PostPublishOwn, Perm::PostPublishAny);

/// `NotFound` unless `actor` may see `post`: their own, or anybody's for a
/// role that edits anybody's posts.
pub(crate) fn check_visible(actor: &User, post: &Post) -> Result<(), ServiceError> {
    access::require_post(actor, post.author_id, Perm::PostEditOwn, Perm::PostEditAny)
}

/// `actor` may see `post` and act on it: `own` when it is theirs, else
/// `any`. Every refusal is `NotFound`.
pub(crate) fn check(actor: &User, post: &Post, own: Perm, any: Perm) -> Result<(), ServiceError> {
    check_visible(actor, post)?;
    access::require_post(actor, post.author_id, own, any)
}

/// The post, if it exists, `actor` may act on it with `perms` (own, any;
/// else `NotFound`) and it is not in the trash (else `Conflict("in_trash")`).
async fn editable_post(
    tx: &mut SqliteConnection,
    actor: &User,
    id: i64,
    (own, any): (Perm, Perm),
) -> Result<Post, ServiceError> {
    let post = repo::posts::find(&mut *tx, id)
        .await?
        .ok_or(ServiceError::NotFound)?;
    check(actor, &post, own, any)?;
    if post.deleted_at.is_some() {
        return Err(ServiceError::Conflict("in_trash"));
    }
    Ok(post)
}

/// The post, if it is a rich-text post `actor` may edit, not in the trash:
/// an HTML post is `NotFound` (it has no revisions to edit), a trashed one
/// `Conflict("in_trash")`.
async fn editable_text_post(
    tx: &mut SqliteConnection,
    actor: &User,
    id: i64,
) -> Result<Post, ServiceError> {
    let post = editable_post(tx, actor, id, EDIT).await?;
    if post.kind == "html" {
        return Err(ServiceError::NotFound);
    }
    Ok(post)
}

/// Record `action` on post `id` in the audit log.
pub(crate) async fn audit(
    tx: &mut SqliteConnection,
    user_id: Option<i64>,
    action: &str,
    id: i64,
    detail: serde_json::Value,
) -> Result<(), ServiceError> {
    repo::audit::insert(
        &mut *tx,
        user_id,
        action,
        Some(&format!("post:{id}")),
        &detail,
    )
    .await?;
    Ok(())
}
