//! The life cycle of a post (docs/uml/states.md §1): publish, schedule,
//! back to draft, trash, restore, purge, and the scheduled publishing.

use std::path::Path;

use serde_json::json;
use sqlx::SqliteConnection;

use crate::db::{self, Db};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::html_posts::{self};
use crate::services::media;
use crate::services::notifications::{self, Channels, Severity};
use crate::services::users::User;

use super::Post;
use super::checks::{PUBLISH, audit, check, editable_post, refuse_special};
use super::fields::derive_slug;

/// Publish now. Needs a title; derives a slug if there is none. The
/// portfolio is refused: `portfolio::publish` checks its domain first.
pub async fn publish(db: &Db, actor: &User, id: i64) -> Result<(), ServiceError> {
    publish_post(db, actor, id, false).await
}

/// [`publish`] for the portfolio, and only for it.
pub(in crate::services) async fn publish_portfolio(
    db: &Db,
    actor: &User,
    id: i64,
) -> Result<(), ServiceError> {
    publish_post(db, actor, id, true).await
}

async fn publish_post(db: &Db, actor: &User, id: i64, portfolio: bool) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_post(&mut tx, actor, id, PUBLISH).await?;
    if (post.special() == Some(repo::posts::Special::Portfolio)) != portfolio {
        return Err(ServiceError::Conflict("portfolio_page"));
    }
    if !matches!(post.status.as_str(), "draft" | "scheduled") {
        return Err(ServiceError::Conflict("wrong_status"));
    }
    ensure_slug(&mut tx, &post).await?;
    // A draft with a date was published before (then unpublished): it keeps
    // its original date. Others are published now.
    let action = page_action(&post, "post.published");
    let published_at = match (&post.status[..], post.published_at) {
        ("draft", Some(earlier)) => earlier,
        _ => db::timestamp(jiff::Timestamp::now()),
    };
    repo::posts::set_status(&mut *tx, id, "published", Some(&published_at)).await?;
    audit(&mut tx, Some(actor.id), action, id, json!({})).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// The audit action for `post`: `action` (`post.published`,
/// `post.unpublished`), or its twin for the special page `post` is, so the
/// log says which it was and the page's own filter finds it.
fn page_action(post: &Post, action: &'static str) -> &'static str {
    match (post.placement.as_str(), action) {
        ("about", "post.published") => "about.published",
        ("about", "post.unpublished") => "about.unpublished",
        ("portfolio", "post.published") => "portfolio.published",
        ("portfolio", "post.unpublished") => "portfolio.unpublished",
        _ => action,
    }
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
    refuse_special(&post)?;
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
    action: &'static str,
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
    let action = page_action(&post, action);
    audit(&mut tx, Some(actor.id), action, id, json!({})).await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Move to the trash. The post keeps its status.
pub async fn trash(db: &Db, actor: &User, id: i64) -> Result<(), ServiceError> {
    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    let post = editable_post(&mut tx, actor, id, (Perm::PostTrashOwn, Perm::PostTrashAny)).await?;
    refuse_special(&post)?;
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
    if post.for_admins_only() {
        // A former About page or portfolio comes back as an ordinary draft.
        repo::posts::set_placement(&mut *tx, id, "post").await?;
        repo::posts::set_status(&mut *tx, id, "draft", post.published_at.as_deref()).await?;
    } else if post.status == "scheduled" {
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
/// a slug gets one from its title (or `post-{id}`). A special page
/// keeps no slug.
async fn ensure_slug(tx: &mut SqliteConnection, post: &Post) -> Result<(), ServiceError> {
    if post.title.trim().is_empty() {
        return Err(ServiceError::InvalidInput("error.post_title_required"));
    }
    if post.special().is_some() || post.slug.is_some() {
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
