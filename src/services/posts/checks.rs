//! Who may do what to a post, the post loaded for a change, and its
//! audit row.

use sqlx::SqliteConnection;

use crate::repo;
use crate::security::permissions::Perm;
use crate::services::ServiceError;
use crate::services::access;
use crate::services::users::User;

use super::{Post, Special};

/// Editing a post: own, any.
pub(super) const EDIT: (Perm, Perm) = (Perm::PostEditOwn, Perm::PostEditAny);
/// Publishing, scheduling, unscheduling, unpublishing: own, any.
pub(super) const PUBLISH: (Perm, Perm) = (Perm::PostPublishOwn, Perm::PostPublishAny);

/// `NotFound` unless `actor` may see `post`: their own, or anybody's for a
/// role that edits anybody's posts. The About page, the portfolio and
/// former ones are for those who manage the blog only.
pub(crate) fn check_visible(actor: &User, post: &Post) -> Result<(), ServiceError> {
    if post.for_admins_only() {
        access::require(actor, Perm::BlogManage)?;
    }
    access::require_post(actor, post.author_id, Perm::PostEditOwn, Perm::PostEditAny)
}

/// `Conflict("about_page")` for the About page, `Conflict("portfolio_page")`
/// for the portfolio: neither can be scheduled, trashed, tagged, given a
/// cover or a display mode.
pub(crate) fn refuse_special(post: &Post) -> Result<(), ServiceError> {
    match post.special() {
        None => Ok(()),
        Some(Special::About) => Err(ServiceError::Conflict("about_page")),
        Some(Special::Portfolio) => Err(ServiceError::Conflict("portfolio_page")),
    }
}

/// `actor` may see `post` and act on it: `own` when it is theirs, else
/// `any`. Every refusal is `NotFound`.
pub(crate) fn check(actor: &User, post: &Post, own: Perm, any: Perm) -> Result<(), ServiceError> {
    check_visible(actor, post)?;
    access::require_post(actor, post.author_id, own, any)
}

/// The post, if it exists, `actor` may act on it with `perms` (own, any;
/// else `NotFound`) and it is not in the trash (else `Conflict("in_trash")`).
pub(super) async fn editable_post(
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
pub(super) async fn editable_text_post(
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
