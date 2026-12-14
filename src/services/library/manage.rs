//! Changing and deleting an image: alt text, and deleting an unused one.

use std::path::Path;

use serde_json::json;

use super::LibraryError;
use crate::db::Db;
use crate::repo;
use crate::repo::media::LibraryRow;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::media;
use crate::services::users::User;

/// Longest alt text, in characters (after trimming).
pub const ALT_MAX: usize = 300;

/// Whether `actor` may change or delete the image `uploaded_by` uploaded:
/// their own ([`Perm::MediaDeleteOwn`]) or anybody's
/// ([`Perm::MediaDeleteAny`]).
pub fn may_manage(actor: &User, uploaded_by: Option<i64>) -> bool {
    access::can(
        actor,
        if uploaded_by == Some(actor.id) {
            Perm::MediaDeleteOwn
        } else {
            Perm::MediaDeleteAny
        },
    )
}

/// The image row `id` inside `tx`, if `actor` may manage it (see
/// [`may_manage`]); `NotFound` otherwise, as for a missing image.
async fn managed_row(
    tx: &mut sqlx::SqliteConnection,
    actor: &User,
    id: i64,
) -> Result<LibraryRow, LibraryError> {
    repo::media::library_row(&mut *tx, id)
        .await?
        .filter(|row| may_manage(actor, row.uploaded_by))
        .ok_or(LibraryError::NotFound)
}

/// Set the alt text of image `id` (trimmed, at most [`ALT_MAX`]
/// characters, empty allowed); audited as `media.alt`. The alt text shows
/// wherever the image is used, so it follows the delete rule: an image
/// `actor` may not delete is `NotFound`.
pub async fn set_alt(db: &Db, actor: &User, id: i64, alt: &str) -> Result<(), LibraryError> {
    let alt = alt.trim();
    if alt.chars().count() > ALT_MAX {
        return Err(LibraryError::AltTooLong);
    }
    let mut tx = db.write.begin().await?;
    managed_row(&mut tx, actor, id).await?;
    if !repo::media::set_alt(&mut *tx, id, alt).await? {
        return Err(LibraryError::NotFound);
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "media.alt",
        Some(&format!("media:{id}")),
        &json!({ "alt": alt }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Delete image `id` when no post uses it: the use is checked again inside
/// the write transaction, the row and the audit entry (`media.delete`)
/// are committed, then the original and its variants are removed (unless
/// the same bytes were uploaded again in the meantime). `actor` needs
/// [`Perm::MediaDeleteOwn`] for an image they uploaded, else
/// [`Perm::MediaDeleteAny`]; a refusal is `NotFound`.
pub async fn delete(db: &Db, media_dir: &Path, actor: &User, id: i64) -> Result<(), LibraryError> {
    let mut tx = db.write.begin().await?;
    managed_row(&mut tx, actor, id).await?;
    let path = repo::media::delete_unused(&mut *tx, id, None)
        .await?
        .ok_or(LibraryError::InUse)?;
    let mut files_removed = 0;
    for file in media::files_of(&path) {
        if tokio::fs::try_exists(media_dir.join(file))
            .await
            .unwrap_or(false)
        {
            files_removed += 1;
        }
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "media.delete",
        Some(&format!("media:{id}")),
        &json!({ "path": path, "files_removed": files_removed }),
    )
    .await?;
    tx.commit().await?;
    media::remove_unused_files(db, media_dir, vec![path]).await;
    Ok(())
}
