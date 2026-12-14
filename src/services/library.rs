//! The images library: the stored images, newest first, with their use in
//! posts; upload, alt text and deletion of unused images.
//!
//! - An upload goes through [`media::check_image`] and
//!   [`media::store_file`] (metadata removed) under the app-wide heavy
//!   upload slot, then one transaction adds the row (or finds the row of
//!   the same bytes) and the audit entry; the media job is woken to make
//!   the variants.
//! - "In use" means a post references the image: from any revision, from
//!   a trashed post, or as its cover. Such an image cannot be deleted.
//!   Deleting removes the row first, then the original and its variants.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use serde::Serialize;
use serde_json::json;
use tokio::sync::{Notify, SemaphorePermit};

use crate::db::Db;
use crate::repo;
use crate::repo::media::{LibraryRow, Usage};
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::image_clean::CleanError;
use crate::services::images::file_name;
use crate::services::media::{self, Checked, IMAGE_MAX, ImageProblem};
use crate::services::posts::{AuthorFilter, Page};
use crate::services::staging;
use crate::services::users::User;

/// Images on one page of the library.
pub const PER_PAGE: u32 = 60;
/// Longest alt text, in characters (after trimming).
pub const ALT_MAX: usize = 300;
/// Posts listed under "Used in" (then "and N more").
pub const USED_BY_MAX: i64 = 10;

/// The parts of the state the library works on (built by
/// `AppState::library_parts`).
pub struct LibraryParts<'a> {
    pub db: &'a Db,
    pub media_dir: PathBuf,
    /// Wakes the media job after an upload stored a new image.
    pub media_jobs: &'a Notify,
}

/// Which images a page lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    All,
    Used,
    Unused,
}

/// What a page of the library shows.
#[derive(Clone, Debug)]
pub struct Filter {
    pub kind: Kind,
    /// Search text, matched in the file name and the alt text (any case).
    pub q: Option<String>,
    /// Starts at 1; past the end means the last page.
    pub page: u32,
}

/// A variant of an image, from the `variants` JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Variant {
    pub w: u32,
    pub h: u32,
    pub bytes: u64,
}

/// An image of the library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MediaRow {
    pub id: i64,
    /// `aa/<sha256>.<ext>` under the media folder.
    pub path: String,
    /// `/media/<path>`.
    pub url: String,
    /// The smallest variant once made, else the original.
    pub thumb_url: String,
    pub mime: String,
    /// The stored file, without its variants.
    pub size_bytes: u64,
    /// Displayed size.
    pub width: i64,
    pub height: i64,
    /// The file name it was first uploaded with.
    pub name: String,
    pub alt: String,
    pub created_at: String,
    /// `None` until the media job processed it.
    pub variants: Option<Vec<Variant>>,
    /// Why there are no variants, or `clean` when the metadata could not
    /// be removed.
    pub variant_error: Option<String>,
    pub clean: bool,
    pub used: bool,
    /// Who uploaded it first, if known.
    pub uploaded_by: Option<i64>,
}

impl From<LibraryRow> for MediaRow {
    fn from(row: LibraryRow) -> Self {
        let variants: Option<Vec<Variant>> = row
            .variants
            .as_deref()
            .map(|json| serde_json::from_str(json).unwrap_or_default());
        let url = media::media_url(&row.path);
        let thumb_url = variants
            .as_ref()
            .and_then(|v| v.iter().min_by_key(|v| v.w))
            .map_or_else(
                || url.clone(),
                |v| media::media_url(&media::variant_path(&row.path, v.w)),
            );
        Self {
            id: row.id,
            url,
            thumb_url,
            path: row.path,
            mime: row.mime,
            size_bytes: u64::try_from(row.size_bytes).unwrap_or_default(),
            width: row.width,
            height: row.height,
            name: row.original_name,
            alt: row.alt,
            created_at: row.created_at,
            variants,
            variant_error: row.variant_error,
            clean: row.clean,
            used: row.used,
            uploaded_by: row.uploaded_by,
        }
    }
}

/// A post that uses an image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PostRef {
    pub id: i64,
    pub title: String,
    /// `text` or `html`.
    pub kind: String,
}

/// Why a library change was refused.
#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("no such image")]
    NotFound,
    /// A post uses the image.
    #[error("image in use")]
    InUse,
    /// Longer than [`ALT_MAX`] characters.
    #[error("alt text too long")]
    AltTooLong,
    #[error("image refused: {0}")]
    Image(ImageProblem),
    /// The image work slot stayed busy (a large image is being processed):
    /// try again in a moment.
    #[error(transparent)]
    Busy(#[from] staging::ImageWorkBusy),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for LibraryError {
    fn from(err: sqlx::Error) -> Self {
        Self::Internal(err.into())
    }
}

/// An uploaded file waiting on disk (removed by the caller afterwards).
#[derive(Clone, Debug)]
pub struct UploadFile {
    /// The file name the browser sent.
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
}

fn usage(kind: Kind) -> Usage {
    match kind {
        Kind::All => Usage::All,
        Kind::Used => Usage::Used,
        Kind::Unused => Usage::Unused,
    }
}

/// `%text%` for `LIKE … ESCAPE '\'`, with `\`, `%` and `_` taken literally.
fn like_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('%');
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// One page of images matching `filter`, newest first. A page past the end
/// is the last page.
pub async fn list(db: &Db, filter: &Filter) -> Result<Page<MediaRow>, LibraryError> {
    let pattern = filter
        .q
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(like_pattern);
    let usage = usage(filter.kind);
    let total = repo::media::count(&db.read, usage, pattern.as_deref()).await?;
    let per_page = i64::from(PER_PAGE);
    let pages = u32::try_from((total + per_page - 1) / per_page)
        .unwrap_or(u32::MAX)
        .max(1);
    let page = filter.page.clamp(1, pages);
    let rows = repo::media::list(
        &db.read,
        usage,
        pattern.as_deref(),
        per_page,
        i64::from(page - 1) * per_page,
    )
    .await?;
    Ok(Page {
        items: rows.into_iter().map(MediaRow::from).collect(),
        total,
        page,
        per_page: PER_PAGE,
    })
}

/// How many images there are and their bytes on disk, variants included.
pub async fn summary(db: &Db) -> Result<(i64, u64), LibraryError> {
    let (count, bytes) = repo::media::totals(&db.read).await?;
    Ok((count, u64::try_from(bytes).unwrap_or_default()))
}

/// The image `id`, if any.
pub async fn get(db: &Db, id: i64) -> Result<Option<MediaRow>, LibraryError> {
    Ok(repo::media::library_row(&db.read, id)
        .await?
        .map(MediaRow::from))
}

/// Up to `limit` posts using image `id` and how many there are in all,
/// among the posts `actor` may see (an author: their own; `None`: the
/// system, every post).
pub async fn used_by(
    db: &Db,
    actor: Option<&User>,
    id: i64,
    limit: i64,
) -> anyhow::Result<(Vec<PostRef>, i64)> {
    let author_id = actor.and_then(|actor| AuthorFilter::Any.author_id(actor));
    let mut conn = db.read.acquire().await.context("cannot read media use")?;
    let (posts, total) = repo::media::used_by(&mut conn, id, author_id, limit).await?;
    let posts = posts
        .into_iter()
        .map(|p| PostRef {
            id: p.id,
            title: p.title,
            kind: p.kind,
        })
        .collect();
    Ok((posts, total))
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_patterns_take_wildcards_literally() {
        assert_eq!(like_pattern("beach"), "%beach%");
        assert_eq!(like_pattern("50%_off\\"), "%50\\%\\_off\\\\%");
    }
}
