//! Walking a theme folder into the files a zip of it would hold, so a
//! folder is checked as "the zip `pack` would make" (see [`crate::report`]).
//!
//! Every regular file below the folder, by `/`-separated NFC path, sorted
//! by UTF-8 bytes. Skipped and listed: any path segment starting with `.`,
//! the segments `__MACOSX`, `Thumbs.db`, `desktop.ini` and `node_modules`,
//! a segment ending in `~`, and a top-level `*.zip` (earlier `pack`
//! output). Symbolic links and special files are refused as in a zip
//! ([`ArchiveError::Link`]), as is a name that is not UTF-8
//! ([`ArchiveError::UnsafePath`]). The walk stops past
//! [`THEME_ZIP_LIMITS`]: file 501 or more than 50 MiB, before anything is
//! read into a zip.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bytes::Bytes;
use unicode_normalization::UnicodeNormalization;

use crate::archive::ArchiveError;
use crate::check::THEME_ZIP_LIMITS;

/// The files of a theme folder, and what was skipped.
#[derive(Debug)]
pub struct Walked {
    /// Path (NFC, `/`-separated) and bytes, sorted by path bytes.
    pub files: Vec<(String, Bytes)>,
    /// What the skip list left out, sorted: a file by its path, a folder as
    /// `x/ (N files)`.
    pub skipped: Vec<String>,
}

/// Why a folder could not be walked.
#[derive(Debug, thiserror::Error)]
pub enum FolderError {
    /// It could not be read; the message names the path.
    #[error("{0}")]
    Io(String),
    /// The upload would refuse it, with the code of a zip holding the same.
    #[error(transparent)]
    Refused(ArchiveError),
}

/// One file the walk keeps.
struct Found {
    path: String,
    disk: PathBuf,
    meta: fs::Metadata,
}

/// Walk `dir`: every file it would pack, read into memory, with the skip
/// list applied and the archive limits enforced before any zip exists.
pub fn walk(dir: &Path) -> Result<Walked, FolderError> {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    let mut total: u64 = 0;
    visit(dir, Some(&mut skipped), &mut |found| {
        if files.len() >= THEME_ZIP_LIMITS.max_entries {
            return Err(FolderError::Refused(ArchiveError::TooManyEntries));
        }
        let too_large = |n: u64| n > THEME_ZIP_LIMITS.max_total_bytes;
        // Refuse from the size on disk before reading anything.
        if too_large(total.saturating_add(found.meta.len())) {
            return Err(FolderError::Refused(ArchiveError::TooLarge));
        }
        // A file that grew since its metadata is read only to one byte
        // past what the limit leaves.
        let remaining = THEME_ZIP_LIMITS.max_total_bytes - total;
        let bytes = read_at_most(&found.disk, remaining).map_err(|e| io(&found.path, &e))?;
        total = total.saturating_add(bytes.len() as u64);
        if too_large(total) {
            return Err(FolderError::Refused(ArchiveError::TooLarge));
        }
        files.push((found.path, Bytes::from(bytes)));
        Ok(())
    })?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    no_duplicates(files.iter().map(|(p, _)| p.as_str()))?;
    skipped.sort();
    Ok(Walked { files, skipped })
}

/// Path, size and modification time of every file [`walk`] would read,
/// without reading any (for a watcher to notice edits). The skip list and
/// the refusal of links apply. It never opens a skipped folder (a
/// `node_modules` costs nothing), and it stops at the file past
/// [`THEME_ZIP_LIMITS`]`.max_entries` with
/// `Refused(ArchiveError::TooManyEntries)`, as [`walk`] does, so a watcher
/// polling a huge folder stays cheap and sees the change when it shrinks.
pub fn fingerprint(dir: &Path) -> Result<Vec<(String, u64, SystemTime)>, FolderError> {
    let mut prints = Vec::new();
    visit(dir, None, &mut |found| {
        if prints.len() >= THEME_ZIP_LIMITS.max_entries {
            return Err(FolderError::Refused(ArchiveError::TooManyEntries));
        }
        let modified = found.meta.modified().map_err(|e| io(&found.path, &e))?;
        prints.push((found.path, found.meta.len(), modified));
        Ok(())
    })?;
    prints.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(prints)
}

/// The file at `path`, read to at most `cap + 1` bytes: more than `cap`
/// bytes means it is over the limit, whatever its metadata said.
pub(crate) fn read_at_most(path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(cap.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn io(path: &str, err: &std::io::Error) -> FolderError {
    let shown = if path.is_empty() { "." } else { path };
    FolderError::Io(format!("cannot read {shown}: {err}"))
}

/// Whether the skip list leaves out the segment `name` (at the top level
/// when `top`, a file when `file`).
fn skipped_name(name: &str, top: bool, file: bool) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "__MACOSX" | "Thumbs.db" | "desktop.ini" | "node_modules"
        )
        || name.ends_with('~')
        || (top && file && name.to_ascii_lowercase().ends_with(".zip"))
}

/// `fs::read_dir`, counted in tests.
fn read_dir(path: &Path) -> std::io::Result<fs::ReadDir> {
    #[cfg(test)]
    tests::DIRS_READ.with(|n| n.set(n.get() + 1));
    fs::read_dir(path)
}

/// Depth-first over `root`, in name order, handing each kept file to
/// `keep`. Skipped entries go to `skipped` when it is given, a skipped
/// folder with its file count; without it, skipped folders are never
/// opened.
fn visit(
    root: &Path,
    mut skipped: Option<&mut Vec<String>>,
    keep: &mut dyn FnMut(Found) -> Result<(), FolderError>,
) -> Result<(), FolderError> {
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let mut entries = Vec::new();
        for entry in read_dir(&dir).map_err(|e| io(prefix.trim_end_matches('/'), &e))? {
            let entry = entry.map_err(|e| io(prefix.trim_end_matches('/'), &e))?;
            let raw = entry.file_name();
            let Some(name) = raw.to_str() else {
                return Err(FolderError::Refused(ArchiveError::UnsafePath(format!(
                    "{prefix}{}",
                    raw.to_string_lossy()
                ))));
            };
            let name: String = name.nfc().collect();
            entries.push((name, entry));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        // Folders are visited after this folder's files, in name order.
        let mut folders = Vec::new();
        for (name, entry) in entries {
            let rel = format!("{prefix}{name}");
            let kind = entry.file_type().map_err(|e| io(&rel, &e))?;
            if skipped_name(&name, prefix.is_empty(), !kind.is_dir()) {
                if let Some(skipped) = skipped.as_deref_mut() {
                    skipped.push(if kind.is_dir() {
                        let n = count_files(&entry.path());
                        let files = if n == 1 { "file" } else { "files" };
                        format!("{rel}/ ({n} {files})")
                    } else {
                        rel
                    });
                }
                continue;
            }
            if kind.is_symlink() {
                return Err(FolderError::Refused(ArchiveError::Link(rel)));
            } else if kind.is_dir() {
                folders.push((entry.path(), format!("{rel}/")));
            } else if kind.is_file() {
                let meta = entry.metadata().map_err(|e| io(&rel, &e))?;
                keep(Found {
                    path: rel,
                    disk: entry.path(),
                    meta,
                })?;
            } else {
                return Err(FolderError::Refused(ArchiveError::Link(rel)));
            }
        }
        // Popped from the end: push in reverse to visit in name order.
        stack.extend(folders.into_iter().rev());
    }
    Ok(())
}

/// Files below a skipped folder, for the listing (links not followed,
/// unreadable parts not counted).
fn count_files(dir: &Path) -> usize {
    let mut count = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(entry.path()),
                Ok(_) => count += 1,
                Err(_) => {}
            }
        }
    }
    count
}

/// Two names that are equal after NFC (possible on file systems that do
/// not normalise) would collide in a zip.
fn no_duplicates<'a>(paths: impl Iterator<Item = &'a str>) -> Result<(), FolderError> {
    let mut seen = HashSet::new();
    for path in paths {
        if !seen.insert(path) {
            return Err(FolderError::Refused(ArchiveError::Duplicate(
                path.to_string(),
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    thread_local! {
        /// Folders opened by [`read_dir`] on this thread.
        pub(super) static DIRS_READ: Cell<usize> = const { Cell::new(0) };
    }

    #[test]
    fn read_at_most_stops_one_byte_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        fs::write(&path, b"0123456789").unwrap();
        assert_eq!(read_at_most(&path, 3).unwrap(), b"0123");
        assert_eq!(read_at_most(&path, 10).unwrap(), b"0123456789");
        assert_eq!(read_at_most(&path, 0).unwrap(), b"0");
    }

    #[test]
    fn fingerprint_never_opens_a_skipped_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("theme.toml"), b"x").unwrap();
        for sub in ["node_modules", ".git", "__MACOSX"] {
            for i in 0..20 {
                let folder = dir.path().join(sub).join(format!("d{i}"));
                fs::create_dir_all(&folder).unwrap();
                fs::write(folder.join("f"), b"").unwrap();
            }
        }
        DIRS_READ.with(|n| n.set(0));
        assert_eq!(fingerprint(dir.path()).unwrap().len(), 1);
        // Only the theme folder itself.
        assert_eq!(DIRS_READ.with(Cell::get), 1);
        // The walk still counts them for its listing.
        DIRS_READ.with(|n| n.set(0));
        let walked = walk(dir.path()).unwrap();
        assert_eq!(walked.skipped[0], ".git/ (20 files)");
        assert!(DIRS_READ.with(Cell::get) > 1);
    }
}
