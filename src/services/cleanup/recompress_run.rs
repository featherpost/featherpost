//! Tool "Recompress large originals": the run on one image ([`run_one`]):
//! checked again, recompressed on a blocking thread, put in place of the
//! original, and the row updated (see `recompress` for the rules).

use std::io::Write;
use std::path::Path;

use anyhow::Context;
use serde_json::json;

use super::recompress::{MAX_WIDTH, format_of, qualifies, sync_row};
use super::{CleanupSource, Outcome};
use crate::repo;
use crate::services::images::ImageFormat;
use crate::services::media::{self, valid_media_path};
use crate::services::staging;
use crate::services::variants::{self, DecodeBudget, Shrink};

/// What the work on one file did.
enum Shrunk {
    /// Left as it is; with what its header says when it was read.
    Skipped(Option<(Shrink, u64)>),
    /// Replaced: its bytes before and after, its new size as shown.
    Done {
        before: u64,
        after: u64,
        w: u32,
        h: u32,
    },
}

/// Recompress image `key` (a media ID) if it still qualifies, on behalf
/// of user `actor`. Skipped when the row is gone, no longer a JPEG, PNG
/// or WebP, recompressed before or not cleaned yet, when the file no longer qualifies by its header (animated,
/// narrow and small, too large to decode, a WebP with an ICC profile),
/// cannot be decoded, or would not
/// get smaller. An error (a write failure: disk full) leaves the original
/// as it was.
pub async fn run_one(
    state: &impl CleanupSource,
    key: &str,
    actor: Option<i64>,
) -> anyhow::Result<Outcome> {
    let Ok(id) = key.parse::<i64>() else {
        return Ok(Outcome::Skipped);
    };
    let parts = state.cleanup_parts();
    let Some(row) = repo::media::recompressible(&parts.db.read, id).await? else {
        return Ok(Outcome::Skipped);
    };
    let Some(format) = format_of(&row.mime) else {
        return Ok(Outcome::Skipped);
    };
    // Done once already (only quality to lose), or the media job is still
    // rewriting the file and its size.
    if row.recompressed_at.is_some() || !row.clean || !valid_media_path(&row.path) {
        return Ok(Outcome::Skipped);
    }
    let file = parts.media_dir.join(&row.path);
    let budget = parts.decode_budget;
    // No image upload is stored, and the media job decodes nothing, while
    // this image is in memory; the slot is let go once the file is in
    // place, before the database is written.
    let work = staging::image_work_permit().await;
    let span = tracing::info_span!("recompress", media = id);
    let shrunk = tokio::task::spawn_blocking(move || {
        let _work = work;
        span.in_scope(|| shrink_file(&file, format, budget))
    })
    .await
    .context("the recompression stopped")??;
    let (before, after, w, h) = match shrunk {
        Shrunk::Done {
            before,
            after,
            w,
            h,
        } => (before, after, w, h),
        Shrunk::Skipped(seen) => {
            if let Some((shrink, len)) = seen
                && sync_row(parts.db, &row, &shrink, len).await?
            {
                parts.pages.clear_pages();
            }
            return Ok(Outcome::Skipped);
        }
    };

    let n = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
    let at = crate::db::timestamp(jiff::Timestamp::now());
    let mut tx = parts.db.write.begin().await?;
    let kept = repo::media::set_recompressed(
        &mut *tx,
        id,
        &row.path,
        (i64::from(w), i64::from(h)),
        n(after),
        &at,
    )
    .await?;
    if !kept {
        drop(tx);
        // Deleted meanwhile: the file just written is nobody's.
        media::remove_unused_files(parts.db, &parts.media_dir, vec![row.path]).await;
        return Ok(Outcome::Skipped);
    }
    repo::audit::insert(
        &mut *tx,
        actor,
        "media.recompress",
        Some(&format!("media:{id}")),
        &json!({
            "bytes_before": before,
            "bytes_after": after,
            "width": w,
            "height": h,
        }),
    )
    .await
    .context("cannot audit the recompression")?;
    tx.commit().await?;
    Ok(Outcome::Done {
        freed: before.saturating_sub(after),
    })
}

/// Read, check, recompress and replace the `format` file at `file`.
/// Blocking; the caller holds the image work slot.
fn shrink_file(file: &Path, format: ImageFormat, budget: DecodeBudget) -> anyhow::Result<Shrunk> {
    let bytes = match media::read_image_file(file) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(file = %file.display(), error = %format!("{err:#}"), "recompress: cannot read the file");
            return Ok(Shrunk::Skipped(None));
        }
    };
    let before = bytes.len() as u64;
    let plan = match variants::decodable(format, &bytes, budget, MAX_WIDTH) {
        Ok(plan) => plan,
        Err(_) => return Ok(Shrunk::Skipped(None)),
    };
    let seen = Some((plan, before));
    if !qualifies(&plan, before) {
        return Ok(Shrunk::Skipped(seen));
    }
    // Give freed memory back first and after: the decode is the peak.
    variants::release_free_memory();
    let made = variants::shrink(format, &bytes, budget, MAX_WIDTH);
    drop(bytes);
    variants::release_free_memory();
    let (shrink, out) = match made {
        Ok(made) => made,
        Err(skip) => {
            tracing::warn!(file = %file.display(), reason = skip.as_str(), "recompress: cannot recompress");
            return Ok(Shrunk::Skipped(seen));
        }
    };
    let after = out.len() as u64;
    if after >= before {
        return Ok(Shrunk::Skipped(seen));
    }
    replace(file, &out)?;
    Ok(Shrunk::Done {
        before,
        after,
        w: shrink.to_w,
        h: shrink.to_h,
    })
}

/// Put `bytes` in place of `file`: written to `<name>.tmp-<random>` in the
/// same folder and synced, then renamed over it, so the file is always the
/// old or the new one. On failure the temporary file is removed and the
/// original is left as it was.
fn replace(file: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let name = file
        .file_name()
        .context("a media file has a name")?
        .to_string_lossy();
    let random = crate::security::tokens::random_hex();
    let tmp = file.with_file_name(format!("{name}.tmp-{}", &random[..16]));
    let written = (|| {
        let mut out = std::fs::File::create_new(&tmp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&tmp, file)
    })();
    if let Err(err) = written {
        if let Err(remove) = std::fs::remove_file(&tmp)
            && remove.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(file = %tmp.display(), error = %remove, "recompress: cannot remove the temporary file");
        }
        return Err(write_error(file, &err));
    }
    // The rename itself is made durable with the folder.
    #[cfg(unix)]
    if let Some(dir) = file.parent()
        && let Ok(dir) = std::fs::File::open(dir)
    {
        // Best effort: the rename is done; syncing the folder only makes it durable sooner.
        let _ = dir.sync_all();
    }
    Ok(())
}

/// The error of a failed write of the new `file`: "disk full" first when
/// the disk is (the usual cause), else with the system's reason.
fn write_error(file: &Path, err: &std::io::Error) -> anyhow::Error {
    if err.kind() == std::io::ErrorKind::StorageFull {
        // Stored as the code `disk_full` (`cleanup::failure_text`).
        anyhow::Error::new(super::Failure::DiskFull).context(format!(
            "disk full: cannot write the recompressed {}; the original is kept",
            file.display()
        ))
    } else {
        anyhow::anyhow!(
            "cannot write the recompressed {} (disk full or not writable: {err}); the original \
             is kept",
            file.display()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_write_leaves_the_original_and_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jpg");
        std::fs::write(&file, b"original").unwrap();
        replace(&file, b"new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

        // The target is a folder: the rename fails after the write.
        let folder = dir.path().join("b.jpg");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("x"), b"x").unwrap();
        let err = replace(&folder, b"new").unwrap_err();
        assert!(format!("{err:#}").contains("disk full"), "{err:#}");
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!names.iter().any(|n| n.contains(".tmp-")), "{names:?}");
    }
}
