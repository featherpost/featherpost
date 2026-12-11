//! The media job: one task that works through the media rows still
//! missing their WebP variants (`variants IS NULL`) or their metadata
//! removal (`clean = 0`, files stored before it existed), oldest first,
//! one row at a time. It is the only caller of `variants::make`, so at
//! most one picture is decoded at a time in the whole app. The cleaning
//! and the decode each hold the image work slot (`staging`), so no image
//! upload is stored meanwhile.
//!
//! For each row: count the attempt first (a crash counts too, and a row is
//! left alone after `MAX_VARIANT_ATTEMPTS`), clean the file in place when
//! needed (temporary file, then rename over the original) and store its
//! displayed size, make the variants on a blocking thread and write each
//! (temporary file, then rename), store the variants JSON or the reason
//! there are none, and clear the page cache. A failure is logged with the
//! media ID and the job goes on with the next row. A row out of attempts
//! is closed: `variants = '[]'` and `variant_error` `failed`, or `clean`
//! when its metadata could not be removed (the file is served as it is).
//!
//! It wakes on its `Notify` (after every store) and at start-up, and stops
//! when the stop signal turns true.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tracing::Instrument;

use crate::db::Db;
use crate::services::ClearPages;
use crate::services::image_clean;
use crate::services::images::{self, ImageFormat};
use crate::services::media::jobs::{self as media_rows, PendingMedia};
use crate::services::media::{self, valid_media_path, variant_path};
use crate::services::staging;
use crate::services::variants::{self, DecodeBudget, Skip};

/// Wait after a database error before trying again.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// What one step did.
enum Step {
    /// A row was processed (successfully or not).
    Worked,
    /// Nothing pending.
    Idle,
    /// The database could not be read or written.
    Failed,
}

/// Work through the pending rows, then wait for `notify` (or, after a
/// database error, [`RETRY_AFTER`]); until `stop` turns true (or its
/// sender is dropped). Each image is decoded under `budget`.
pub fn spawn(
    db: Db,
    media_dir: PathBuf,
    budget: DecodeBudget,
    pages: Arc<dyn ClearPages>,
    notify: Arc<Notify>,
    mut stop: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if *stop.borrow() {
                break;
            }
            let retry = match step(&db, &media_dir, budget, pages.as_ref()).await {
                Step::Worked => continue,
                Step::Idle => None,
                Step::Failed => Some(RETRY_AFTER),
            };
            let backoff = async {
                match retry {
                    Some(wait) => tokio::time::sleep(wait).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = notify.notified() => {}
                () = backoff => {}
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() { break; }
                }
            }
        }
    })
}

/// Close the rows out of attempts, then process the next pending row;
/// `false` when there is none (or the database cannot be used).
pub async fn run_once(
    db: &Db,
    media_dir: &Path,
    budget: DecodeBudget,
    pages: &dyn ClearPages,
) -> bool {
    matches!(step(db, media_dir, budget, pages).await, Step::Worked)
}

async fn step(db: &Db, media_dir: &Path, budget: DecodeBudget, pages: &dyn ClearPages) -> Step {
    if let Err(err) = media_rows::finish_exhausted(db).await {
        tracing::warn!(error = %format!("{err:#}"), "media job: cannot close failed media");
        return Step::Failed;
    }
    let row = match media_rows::next_pending(db).await {
        Ok(Some(row)) => row,
        Ok(None) => return Step::Idle,
        Err(err) => {
            tracing::warn!(error = %format!("{err:#}"), "media job: cannot read pending media");
            return Step::Failed;
        }
    };
    if let Err(err) = media_rows::bump_attempt(db, row.id).await {
        tracing::warn!(media = row.id, error = %format!("{err:#}"), "media job: cannot start");
        return Step::Failed;
    }
    let span = tracing::info_span!("media_job", media = row.id);
    let mut changed = false;
    let result = process(db, media_dir, budget, &row, &mut changed)
        .instrument(span)
        .await;
    if let Err(err) = result {
        tracing::warn!(
            media = row.id,
            path = row.path,
            error = %format!("{err:#}"),
            "media job: cannot process an image"
        );
    }
    if changed {
        pages.clear_pages();
    }
    Step::Worked
}

/// The work on one row; `changed` turns true once a row update is stored.
async fn process(
    db: &Db,
    media_dir: &Path,
    budget: DecodeBudget,
    row: &PendingMedia,
    changed: &mut bool,
) -> anyhow::Result<()> {
    anyhow::ensure!(valid_media_path(&row.path), "unexpected path");
    let format = format_of_mime(&row.mime).context("unexpected type")?;
    let file = media_dir.join(&row.path);

    // The image work slot (`staging::IMAGE_WORK`) is taken before the file
    // is read and let go before any database call: no image upload is
    // stored while this one is in memory.
    if !row.clean {
        let work = staging::image_work_permit().await;
        let bytes = match read_file(&file).await {
            Ok(bytes) => bytes,
            Err(err) => {
                drop(work);
                return missing(db, row.id, err).await;
            }
        };
        let (result, original) =
            blocking(move || (image_clean::clean(format, &bytes), bytes)).await?;
        match result {
            Ok(cleaned) => {
                let bytes = if cleaned != original {
                    drop(original);
                    let (dir, path, data) = (media_dir.to_path_buf(), row.path.clone(), cleaned);
                    blocking(move || {
                        write_in_place(&dir, &[(path, data.as_slice())]).map(|()| data)
                    })
                    .await??
                } else {
                    original
                };
                let (size, len) = (displayed_size(format, &bytes), bytes.len() as u64);
                drop(bytes);
                drop(work);
                let size = size.context("cannot read the size")?;
                let kept = media_rows::set_clean(db, row.id, size, len).await?;
                if !kept {
                    return forget(db, media_dir, &row.path).await;
                }
                *changed = true;
            }
            Err(err) => {
                // Left as it is; the attempts cap ends the retries. Its
                // displayed size is still read, for `width`, `height` and
                // `srcset`.
                let size = displayed_size(format, &original);
                drop(original);
                drop(work);
                tracing::warn!(media = row.id, error = %err, "media job: cannot clean a file");
                if let Some(size) = size {
                    if !media_rows::set_size(db, row.id, size).await? {
                        return forget(db, media_dir, &row.path).await;
                    }
                    *changed = true;
                }
            }
        }
    }
    if row.has_variants {
        return Ok(());
    }

    // No image is stored while this one is read and decoded.
    let work = staging::image_work_permit().await;
    let bytes = match read_file(&file).await {
        Ok(bytes) => bytes,
        Err(err) => {
            drop(work);
            return missing(db, row.id, err).await;
        }
    };
    let made = blocking(move || {
        let _work = work;
        // Give freed memory back first and after: the decode is the peak.
        release_free_memory();
        let made = variants::make(format, &bytes, budget);
        drop(bytes);
        release_free_memory();
        made
    })
    .await?;
    let (json, error) = match made {
        Ok(made) => {
            let (dir, path) = (media_dir.to_path_buf(), row.path.clone());
            let made = blocking(move || {
                let files: Vec<(String, &[u8])> = made
                    .iter()
                    .map(|v| (variant_path(&path, v.w), v.bytes.as_slice()))
                    .collect();
                write_in_place(&dir, &files).map(|()| made)
            })
            .await??;
            let list: Vec<serde_json::Value> = made
                .iter()
                .map(|v| serde_json::json!({"w": v.w, "h": v.h, "bytes": v.bytes.len()}))
                .collect();
            (serde_json::Value::Array(list).to_string(), None)
        }
        Err(skip) => {
            if skip == Skip::Decode {
                tracing::warn!(
                    media = row.id,
                    path = row.path,
                    "media job: cannot decode an image"
                );
            }
            ("[]".to_string(), Some(skip.as_str()))
        }
    };
    if !media_rows::set_variants(db, row.id, &json, error).await? {
        return forget(db, media_dir, &row.path).await;
    }
    *changed = true;
    Ok(())
}

/// The bytes of a stored file.
async fn read_file(file: &Path) -> Result<Vec<u8>, (std::io::Error, PathBuf)> {
    tokio::fs::read(file)
        .await
        .map_err(|err| (err, file.to_path_buf()))
}

/// A stored file could not be read: a missing one marks its row
/// (`repo::media::mark_missing`); either way the row's work fails.
async fn missing(db: &Db, id: i64, (err, file): (std::io::Error, PathBuf)) -> anyhow::Result<()> {
    if err.kind() == std::io::ErrorKind::NotFound {
        media_rows::mark_missing(db, id).await?;
    }
    Err(err).with_context(|| format!("cannot read {}", file.display()))
}

/// The row went away meanwhile (a purge): remove what this run wrote,
/// unless a row names the file again.
async fn forget(db: &Db, media_dir: &Path, path: &str) -> anyhow::Result<()> {
    tracing::info!(path, "media job: the image was deleted meanwhile");
    media::remove_unused_files(db, media_dir, vec![path.to_string()]).await;
    Ok(())
}

/// The size of an image as shown: width and height swapped for a JPEG
/// turned by its Exif orientation.
fn displayed_size(format: ImageFormat, bytes: &[u8]) -> Option<(u32, u32)> {
    let (w, h) = images::dimensions(bytes)?;
    Some(if media::is_turned(format, bytes) {
        (h, w)
    } else {
        (w, h)
    })
}

fn format_of_mime(mime: &str) -> Option<ImageFormat> {
    match mime {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::Webp),
        _ => None,
    }
}

/// Write each `(path, bytes)` below `media_dir`: into a `.tmp-*` folder
/// there first, then renamed over its final path. The folder is removed
/// either way.
fn write_in_place(media_dir: &Path, files: &[(String, &[u8])]) -> anyhow::Result<()> {
    let tmp = staging::temp_dir_in(media_dir);
    std::fs::create_dir_all(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
    let result = (|| {
        for (i, (path, bytes)) in files.iter().enumerate() {
            let staged = tmp.join(i.to_string());
            write_synced(&staged, bytes)?;
            let target = media_dir.join(path);
            std::fs::rename(&staged, &target)
                .with_context(|| format!("cannot move a file to {}", target.display()))?;
        }
        Ok(())
    })();
    staging::remove_dir(&tmp);
    result
}

fn write_synced(file: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let mut out =
        std::fs::File::create(file).with_context(|| format!("cannot create {}", file.display()))?;
    out.write_all(bytes)
        .and_then(|()| out.sync_all())
        .with_context(|| format!("cannot write {}", file.display()))
}

/// Return the allocator's free memory to the system (glibc keeps it per
/// arena otherwise, which adds to the next decode's peak). No-op elsewhere.
fn release_free_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` only releases free heap pages; it takes no
    // pointers and is safe to call from any thread.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Run `f` on a blocking thread, in the current span; a panic is an error.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> anyhow::Result<T> {
    let span = tracing::Span::current();
    tokio::task::spawn_blocking(move || span.in_scope(f))
        .await
        .context("the work stopped")
}
