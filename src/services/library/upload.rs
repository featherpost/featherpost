//! Uploading an image to the library.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use serde_json::json;
use tokio::sync::SemaphorePermit;

use super::{LibraryError, LibraryParts, MediaRow, get};
use crate::repo;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::image_clean::CleanError;
use crate::services::images::file_name;
use crate::services::media::{self, Checked, IMAGE_MAX, ImageProblem};
use crate::services::staging;
use crate::services::users::User;

/// An uploaded file waiting on disk (removed by the caller afterwards).
#[derive(Clone, Debug)]
pub struct UploadFile {
    /// The file name the browser sent.
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
}

/// Store an uploaded image and return its row (the existing row when the
/// same bytes were uploaded before). The checks and the copy run on a
/// blocking thread holding a share of the upload slot `permit`, so the
/// slot stays taken while they run even if the request is dropped; the
/// read and the copy also wait for the image work slot (no variant decode
/// meanwhile, [`staging::image_work_permit_blocking`]).
/// Audited as `media.upload` (`existing` says the bytes were known).
pub async fn upload(
    parts: &LibraryParts<'_>,
    actor: &User,
    permit: &Arc<SemaphorePermit<'static>>,
    file: UploadFile,
) -> Result<MediaRow, LibraryError> {
    if !access::can(actor, Perm::MediaUpload) {
        return Err(LibraryError::NotFound);
    }
    let name = file_name(&file.name);
    let (checked, stored) = {
        let (permit, media_dir) = (Arc::clone(permit), parts.media_dir.clone());
        let file = file.clone();
        tokio::task::spawn_blocking(move || {
            let _slot = permit;
            check_and_store(&media_dir, &file)
        })
        .await
        .context("image upload task failed")??
    };
    let mut created: Vec<String> = Vec::new();
    if stored.created_file {
        created.push(stored.path.clone());
    }
    let recorded = record(
        parts,
        actor,
        permit,
        &file,
        &name,
        &checked,
        &stored,
        &mut created,
    )
    .await;
    match recorded {
        Ok((id, existing)) => {
            if !existing {
                parts.media_jobs.notify_one();
            }
            get(parts.db, id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("media {id} gone after upload").into())
        }
        Err(err) => {
            media::remove_unused_files(parts.db, &parts.media_dir, created).await;
            Err(err)
        }
    }
}

/// Check the file (type, size, dimensions) and copy it, cleaned, into the
/// media store. Blocking.
fn check_and_store(
    media_dir: &Path,
    file: &UploadFile,
) -> Result<(Checked, media::Stored), LibraryError> {
    // Defensive: the upload extractors already refuse files over the limit.
    if file.size > IMAGE_MAX {
        // The name's type is checked first, as for any image.
        return Err(LibraryError::Image(
            media::check_image(&file.name, &[], file.size)
                .err()
                .unwrap_or(ImageProblem::TooLarge),
        ));
    }
    // Not while the media job decodes an image (`staging::IMAGE_WORK`).
    let _work = staging::image_work_permit_blocking()?;
    // Read once: the same bytes are checked, then stored.
    let bytes = media::read_image_file(&file.path)?;
    let checked =
        media::check_image(&file.name, &bytes, bytes.len() as u64).map_err(LibraryError::Image)?;
    let stored = media::store_bytes(media_dir, bytes, checked.format).map_err(|err| {
        // Blocks that cannot be parsed: not an image this store takes.
        if err.downcast_ref::<CleanError>().is_some() {
            LibraryError::Image(ImageProblem::Invalid)
        } else {
            LibraryError::Internal(err)
        }
    })?;
    Ok((checked, stored))
}

/// The upload's transaction: the row (or the existing one), the stored
/// file checked again (a purge may have removed a file that existed when
/// it was stored: it is copied again; `created` gets it), the audit entry.
/// Returns the row's ID and whether it existed.
#[allow(clippy::too_many_arguments)]
async fn record(
    parts: &LibraryParts<'_>,
    actor: &User,
    permit: &Arc<SemaphorePermit<'static>>,
    file: &UploadFile,
    name: &str,
    checked: &Checked,
    stored: &media::Stored,
    created: &mut Vec<String>,
) -> Result<(i64, bool), LibraryError> {
    let mut tx = parts.db.write.begin().await?;
    let existing = repo::media::id_by_sha256(&mut *tx, &stored.sha256)
        .await?
        .is_some();
    let id = media::upsert(&mut tx, stored, checked, name, actor).await?;
    // Checked (and copied again) inside the transaction, as the import does:
    // a purge removes unused files while it holds the write connection, so
    // only a check made under that connection cannot miss one. Rare (the
    // file must go between the store above and this point), and one image.
    if !tokio::fs::try_exists(parts.media_dir.join(&stored.path))
        .await
        .unwrap_or(false)
    {
        let (permit, media_dir) = (Arc::clone(permit), parts.media_dir.clone());
        let (source, format) = (file.path.clone(), checked.format);
        // This waits for the image work slot inside the write transaction:
        // acceptable because it is rare (a purge must remove the file
        // between the store and here) and the media job never holds the
        // slot across a database call, so the wait is one image's work at
        // most and cannot wait on this transaction.
        let again = tokio::task::spawn_blocking(move || -> Result<_, LibraryError> {
            let _slot = permit;
            let _work = staging::image_work_permit_blocking()?;
            Ok(media::store_file(&media_dir, &source, format)?)
        })
        .await
        .context("image upload task failed")??;
        if again.created_file {
            created.push(again.path);
        }
    }
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "media.upload",
        Some(&format!("media:{id}")),
        &json!({
            "name": name,
            "sha256": stored.sha256,
            "bytes": stored.size,
            "existing": existing,
        }),
    )
    .await?;
    tx.commit().await?;
    Ok((id, existing))
}
