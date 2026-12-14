//! Measuring what the blog's own files take: a walk of `media/` and
//! `pages/`, the database files, and the orphan files.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Context;

use super::{Parts, Snapshot, StorageParts, cached, level, read_disk};
use crate::repo;
use crate::services::media::files_of;

/// Read the disk and work out the parts, and count the orphan files: the
/// folders are walked on a blocking thread.
pub async fn measure(parts: &StorageParts<'_>) -> anyhow::Result<Snapshot> {
    let trashed_html = repo::html_posts::trashed_post_ids(&parts.db.read).await?;
    let trashed_media = repo::media::trashed_only_paths(&parts.db.read).await?;
    let revisions = crate::services::cleanup::revisions::bytes(parts.db).await?;

    let disk = read_disk(parts).context("cannot read the data disk")?;
    let media_dir = parts.media_dir.clone();
    let pages_dir = parts.pages_dir.clone();
    let database_path = parts.database_path.to_path_buf();
    let walked = tokio::task::spawn_blocking(move || {
        walk_parts(
            &media_dir,
            &pages_dir,
            &database_path,
            &trashed_html,
            &trashed_media,
        )
    })
    .await
    .context("the storage walk stopped")?;

    // The old revisions are stored inside the HTML folders and the
    // database: carved out of them so no byte counts twice.
    let mut found = Parts {
        html: walked.html.saturating_sub(revisions.html),
        database: walked.database.saturating_sub(revisions.text),
        revisions: revisions.total(),
        ..walked
    };
    let sum = found
        .images
        .saturating_add(found.html)
        .saturating_add(found.trash)
        .saturating_add(found.revisions)
        .saturating_add(found.database);
    found.other = disk.used.saturating_sub(sum);
    // A failed orphan walk only leaves the tool's estimate unknown.
    let orphans = crate::services::cleanup::orphans::totals(
        parts.db,
        crate::services::cleanup::orphans::Roots {
            media: parts.media_dir.clone(),
            pages: parts.pages_dir.clone(),
            themes: parts.data_dir.join("themes"),
        },
    )
    .await
    .inspect_err(
        |err| tracing::warn!(error = %format!("{err:#}"), "storage: the orphan walk failed"),
    )
    .ok();
    Ok(Snapshot {
        disk,
        level: level(&disk),
        parts: Some(found),
        orphans,
        measured_at: jiff::Timestamp::now().to_string(),
    })
}

/// Read only the disk, keeping the parts and orphans of the last full
/// [`measure`] (their `other` follows the new disk use): the folder walks
/// are what costs, the disk read is one system call.
pub async fn measure_disk(parts: &StorageParts<'_>) -> anyhow::Result<Snapshot> {
    let disk = read_disk(parts).context("cannot read the data disk")?;
    let previous = cached(parts).await;
    let (found, orphans) = previous.map_or((None, None), |snap| (snap.parts, snap.orphans));
    let found = found.map(|mut found| {
        let sum = found
            .images
            .saturating_add(found.html)
            .saturating_add(found.trash)
            .saturating_add(found.revisions)
            .saturating_add(found.database);
        found.other = disk.used.saturating_sub(sum);
        found
    });
    Ok(Snapshot {
        disk,
        level: level(&disk),
        parts: found,
        orphans,
        measured_at: jiff::Timestamp::now().to_string(),
    })
}

/// The file parts (`revisions` and `other` left at 0).
fn walk_parts(
    media_dir: &Path,
    pages_dir: &Path,
    database_path: &Path,
    trashed_html: &[i64],
    trashed_media: &[String],
) -> Parts {
    let media_total = dir_size(media_dir);
    let mut media_trash = 0u64;
    for path in trashed_media {
        for file in files_of(path) {
            media_trash = media_trash.saturating_add(file_size(&media_dir.join(file)));
        }
    }

    // pages/<post_id>/…: sizes per post folder.
    let mut per_post: HashMap<String, u64> = HashMap::new();
    let mut pages_total = 0u64;
    if let Ok(entries) = std::fs::read_dir(pages_dir) {
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let size = if kind.is_dir() {
                dir_size(&entry.path())
            } else if kind.is_file() {
                entry.metadata().map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };
            pages_total = pages_total.saturating_add(size);
            per_post.insert(entry.file_name().to_string_lossy().into_owned(), size);
        }
    }
    let trashed: HashSet<String> = trashed_html.iter().map(i64::to_string).collect();
    let html_trash: u64 = per_post
        .iter()
        .filter(|(name, _)| trashed.contains(*name))
        .map(|(_, size)| *size)
        .sum();

    let database = database_bytes(database_path);

    Parts {
        images: media_total.saturating_sub(media_trash),
        html: pages_total.saturating_sub(html_trash),
        trash: media_trash.saturating_add(html_trash),
        database,
        ..Parts::default()
    }
}

/// The bytes of the database: the main file with its `-wal` and `-shm`
/// (0 for a missing file). The one measure of the database's size: the
/// storage parts, "Largest files" and "Compact the database" use it.
pub(crate) fn database_bytes(path: &Path) -> u64 {
    let mut total = file_size(path);
    for suffix in ["-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        total = total.saturating_add(file_size(Path::new(&name)));
    }
    total
}

/// The size of a regular file (0 for anything else or a missing file);
/// a symlink is not followed.
fn file_size(path: &Path) -> u64 {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => meta.len(),
        _ => 0,
    }
}

/// The bytes of the regular files below `dir`, symlinks not followed.
/// Unreadable entries count as 0.
pub(crate) fn dir_size(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            // `file_type` does not follow a symlink.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
            }
        }
    }
    total
}
