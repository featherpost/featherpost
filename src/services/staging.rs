//! Writing uploaded files to disk safely: into a temporary `.tmp-<random>`
//! folder first, then renamed into place in one step, so a reader never
//! sees half an upload. Shared by theme uploads and HTML posts.

use std::path::{Path, PathBuf};

use anyhow::Context;

/// A fresh temporary folder name inside `parent` (not created yet).
pub(crate) fn temp_dir_in(parent: &Path) -> PathBuf {
    let random = crate::security::tokens::random_hex();
    parent.join(format!(".tmp-{}", &random[..16]))
}

/// Create `dir` and write `files` (relative `/`-separated paths from
/// `archive::read_zip`: no `..`, no absolute paths) into it. Returns the
/// bytes written. On failure `dir` is removed.
pub(crate) fn write_files<'a>(
    dir: &Path,
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
) -> anyhow::Result<u64> {
    let write = || -> anyhow::Result<u64> {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        let mut size = 0;
        for (path, bytes) in files {
            let target = dir.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("cannot create {}", parent.display()))?;
            }
            std::fs::write(&target, bytes)
                .with_context(|| format!("cannot write {}", target.display()))?;
            size += bytes.len() as u64;
        }
        Ok(size)
    };
    write().inspect_err(|_| remove_dir(dir))
}

/// Move the staged folder `tmp` to `target`, creating its parent. A folder
/// already at `target` is a leftover of an interrupted upload or delete
/// (callers check their rows first) and is replaced.
pub(crate) fn move_into_place(tmp: &Path, target: &Path) -> anyhow::Result<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    if target.exists() {
        std::fs::remove_dir_all(target)
            .with_context(|| format!("cannot replace {}", target.display()))?;
    }
    std::fs::rename(tmp, target)
        .with_context(|| format!("cannot move files to {}", target.display()))
}

/// Remove a folder and everything in it; a missing folder is fine, any
/// other failure is logged.
pub(crate) fn remove_dir(dir: &Path) {
    if let Err(err) = std::fs::remove_dir_all(dir)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(dir = %dir.display(), error = %err, "cannot remove folder");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_then_move_into_place() {
        let root = tempfile::tempdir().unwrap();
        let tmp = temp_dir_in(root.path());
        assert!(
            tmp.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".tmp-")
        );
        let size = write_files(&tmp, [("a.txt", &b"ab"[..]), ("d/b.txt", &b"c"[..])]).unwrap();
        assert_eq!(size, 3);
        let target = root.path().join("x/v1");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("old.txt"), b"old").unwrap();
        move_into_place(&tmp, &target).unwrap();
        assert!(!tmp.exists());
        assert!(!target.join("old.txt").exists());
        assert_eq!(std::fs::read(target.join("d/b.txt")).unwrap(), b"c");
        remove_dir(&target);
        assert!(!target.exists());
        remove_dir(&target);
    }

    #[test]
    fn a_failed_write_leaves_nothing() {
        let root = tempfile::tempdir().unwrap();
        let tmp = temp_dir_in(root.path());
        // A file and a folder with the same path cannot both exist.
        let err = write_files(&tmp, [("a", &b"1"[..]), ("a/b", &b"2"[..])]);
        assert!(err.is_err());
        assert!(!tmp.exists());
    }
}
