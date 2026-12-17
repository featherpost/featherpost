//! Writing uploaded files to disk safely: into a temporary `.tmp-<random>`
//! folder first, then renamed into place in one step, so a reader never
//! sees half an upload. Shared by theme uploads and HTML posts. Also the
//! app-wide slot of heavy uploads, the image work slot and the sweep of
//! orphaned temporary folders.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use tokio::sync::{Semaphore, SemaphorePermit};

/// One heavy upload (a theme, an HTML post or version, an import) is read
/// and unpacked at a time, app-wide: each may hold a 100 MiB body and write
/// up to 200 MiB, so two at once would double the memory and disk churn.
static UPLOADS: Semaphore = Semaphore::const_new(1);

/// Wait for the heavy upload slot. The upload extractor takes it before
/// the request body is read; the service moves it into the blocking work
/// that unpacks, so it stays taken until that work ends, even when the
/// client disconnects and the request future is dropped.
pub async fn upload_permit() -> SemaphorePermit<'static> {
    // The semaphore is never closed.
    UPLOADS
        .acquire()
        .await
        .expect("upload semaphore is never closed")
}

/// How long an upload waits for the heavy upload slot before it is
/// answered "busy, try again" instead of waiting without end.
pub const UPLOAD_WAIT: Duration = Duration::from_secs(30);

/// The wait in use, in milliseconds: [`UPLOAD_WAIT`] unless a test
/// binary shortened it with [`set_upload_wait`].
static UPLOAD_WAIT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(UPLOAD_WAIT.as_millis() as u64);

/// The wait an upload extractor gives the heavy upload slot.
pub fn upload_wait() -> Duration {
    Duration::from_millis(UPLOAD_WAIT_MS.load(std::sync::atomic::Ordering::Relaxed))
}

/// For tests only: shorten the wait for the whole process. Use it in a
/// test binary of its own, since it changes every test running beside it.
#[doc(hidden)]
pub fn set_upload_wait(wait: Duration) {
    let ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
    UPLOAD_WAIT_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

/// An upload body that sends nothing for this long is dropped, so a
/// stalled client cannot keep the upload slot.
pub const UPLOAD_IDLE: Duration = Duration::from_secs(60);

static UPLOAD_IDLE_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(UPLOAD_IDLE.as_millis() as u64);

/// The idle limit in use: [`UPLOAD_IDLE`] unless a test binary shortened
/// it with [`set_upload_idle`].
pub fn upload_idle() -> Duration {
    Duration::from_millis(UPLOAD_IDLE_MS.load(std::sync::atomic::Ordering::Relaxed))
}

/// For tests only, like [`set_upload_wait`].
#[doc(hidden)]
pub fn set_upload_idle(idle: Duration) {
    let ms = u64::try_from(idle.as_millis()).unwrap_or(u64::MAX);
    UPLOAD_IDLE_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

/// The heavy upload slot within `wait`, else `None` (another upload holds
/// it: one at a time, app-wide).
pub async fn upload_permit_within(wait: Duration) -> Option<SemaphorePermit<'static>> {
    match tokio::time::timeout(wait, upload_permit()).await {
        Ok(permit) => Some(permit),
        Err(_) => {
            tracing::warn!(
                wait_s = wait.as_secs(),
                "upload slot still busy: refused for now"
            );
            None
        }
    }
}

/// The heavy upload slot if it is free now, else `None`.
pub fn try_upload_permit() -> Option<SemaphorePermit<'static>> {
    UPLOADS.try_acquire().ok()
}

/// One piece of image work runs at a time, app-wide: storing an image
/// (read into memory, metadata removed, written), checking the images of
/// an import (read and cleaned in memory), or the media job's work on one
/// (cleaning a file stored by v0.2, making its variants). A variant decode
/// may take up to the decode budget, so a 20 MiB image handled at the same
/// moment could take the app past its memory limit; the later one waits.
/// Waiters are served in the order they came (the semaphore is fair, and
/// blocking waiters queue on it too), so the media job gets a turn between
/// the images of a long import, and an upload gets one between images of a
/// long variant backlog.
///
/// Order: an upload takes the heavy upload slot first and this one inside
/// it; the media job takes only this one, never the upload slot, and holds
/// it only around file and image work (no database access), so neither can
/// wait on the other in a cycle. The permit is not re-entrant: work that
/// holds it must not ask for it again.
static IMAGE_WORK: Semaphore = Semaphore::const_new(1);

/// How long image work on behalf of a request waits for the image work
/// slot before it gives up with [`ImageWorkBusy`]: a variant decode takes
/// a few seconds.
pub const IMAGE_WORK_WAIT: Duration = Duration::from_secs(30);

/// The image work slot stayed taken for [`IMAGE_WORK_WAIT`]: the server is
/// still busy with a large image. Shown as "try again in a moment".
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("the server is still busy with a large image")]
pub struct ImageWorkBusy;

/// Wait for the image work slot (the media job).
pub async fn image_work_permit() -> SemaphorePermit<'static> {
    // The semaphore is never closed.
    IMAGE_WORK
        .acquire()
        .await
        .expect("image work semaphore is never closed")
}

/// Wait for the image work slot on a blocking thread (`spawn_blocking`),
/// at most [`IMAGE_WORK_WAIT`], in line with the other waiters. Outside a
/// runtime (synchronous unit tests) a small one is made for the wait.
pub fn image_work_permit_blocking() -> Result<SemaphorePermit<'static>, ImageWorkBusy> {
    let wait = async {
        tokio::time::timeout(IMAGE_WORK_WAIT, IMAGE_WORK.acquire())
            .await
            .map(|permit| permit.expect("image work semaphore is never closed"))
    };
    let waited = match tokio::runtime::Handle::try_current() {
        // Legal on a blocking thread, which is where this is called.
        Ok(handle) => handle.block_on(wait),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime for the wait")
            .block_on(wait),
    };
    waited.map_err(|_| {
        tracing::warn!(
            wait_s = IMAGE_WORK_WAIT.as_secs(),
            "image work slot still busy: refused for now"
        );
        ImageWorkBusy
    })
}

/// Prefix of every temporary folder.
const TEMP_PREFIX: &str = ".tmp-";

/// Age after which a temporary folder is an orphan of an interrupted
/// upload: no upload takes that long.
pub const TEMP_MAX_AGE: Duration = Duration::from_secs(3600);

#[cfg(test)]
type Hook = std::sync::Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
static BLOCKING_HOOK: std::sync::Mutex<Option<Hook>> = std::sync::Mutex::new(None);

/// Test seam: run `hook` first in the blocking work of every heavy upload
/// until the guard is dropped. Set it only while holding the upload slot,
/// so it never runs in another test's upload.
#[cfg(test)]
pub(crate) fn set_blocking_hook(hook: Hook) -> BlockingHookGuard {
    *BLOCKING_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    BlockingHookGuard
}

/// Clears the blocking hook when dropped, on a panic too.
#[cfg(test)]
#[must_use = "the hook is cleared as soon as the guard is dropped"]
pub(crate) struct BlockingHookGuard;

#[cfg(test)]
impl Drop for BlockingHookGuard {
    fn drop(&mut self) {
        *BLOCKING_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Called first in the blocking work of a heavy upload: does nothing
/// outside unit tests.
pub(crate) fn blocking_hook() {
    #[cfg(test)]
    {
        let hook = BLOCKING_HOOK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }
}

/// Remove the `.tmp-*` folders directly inside each of `dirs` whose
/// modification time is more than [`TEMP_MAX_AGE`] before `now`: what an
/// interrupted upload left behind. Links are never followed and only
/// folders are removed; a missing folder in `dirs` is skipped. Errors are
/// logged and the sweep goes on. Returns the number of folders removed.
pub fn sweep_temp(dirs: &[PathBuf], now: SystemTime) -> u64 {
    let mut removed = 0;
    for dir in dirs {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                tracing::warn!(dir = %dir.display(), error = %err, "sweep: cannot list folder");
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    tracing::warn!(dir = %dir.display(), error = %err, "sweep: cannot list folder");
                    break;
                }
            };
            let is_temp = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(TEMP_PREFIX));
            if !is_temp {
                continue;
            }
            let path = entry.path();
            // `symlink_metadata`: a link is never followed, nor removed.
            let old = match path.symlink_metadata() {
                Ok(meta) if meta.is_dir() => meta
                    .modified()
                    .ok()
                    .and_then(|mtime| now.duration_since(mtime).ok())
                    .is_some_and(|age| age > TEMP_MAX_AGE),
                Ok(_) => false,
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "sweep: cannot read folder");
                    false
                }
            };
            if !old {
                continue;
            }
            match std::fs::remove_dir_all(&path) {
                Ok(()) => {
                    tracing::info!(path = %path.display(), "removed an orphaned temporary folder");
                    removed += 1;
                }
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "sweep: cannot remove folder");
                }
            }
        }
    }
    removed
}

/// A fresh temporary folder name inside `parent` (not created yet).
pub(crate) fn temp_dir_in(parent: &Path) -> PathBuf {
    let random = crate::security::tokens::random_hex();
    parent.join(format!("{TEMP_PREFIX}{}", &random[..16]))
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

    fn set_age(path: &Path, age: Duration) {
        std::fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
    }

    #[test]
    fn sweep_removes_only_old_temp_folders() {
        let root = tempfile::tempdir().unwrap();
        let (pages, themes) = (root.path().join("pages"), root.path().join("themes"));
        let old = pages.join(".tmp-old");
        let fresh = pages.join(".tmp-fresh");
        let theme_old = themes.join(".tmp-x");
        let kept = pages.join("12");
        let nested = pages.join("12/.tmp-nested");
        for dir in [&old, &fresh, &theme_old, &kept, &nested] {
            std::fs::create_dir_all(dir.join("sub")).unwrap();
            std::fs::write(dir.join("sub/f.txt"), b"x").unwrap();
        }
        let file = pages.join(".tmp-file");
        std::fs::write(&file, b"x").unwrap();
        let hours = |n: u64| Duration::from_secs(n * 3600);
        for path in [&old, &theme_old, &kept, &nested, &file] {
            set_age(path, hours(2));
        }
        set_age(&fresh, Duration::from_secs(50 * 60));
        let missing = root.path().join("media");

        let removed = sweep_temp(&[pages.clone(), themes, missing], SystemTime::now());
        assert_eq!(removed, 2);
        assert!(!old.exists() && !theme_old.exists());
        // Fresh, not `.tmp-`, not directly under a listed folder, not a folder.
        for path in [&fresh, &kept, &nested, &file] {
            assert!(path.exists(), "{}", path.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn sweep_does_not_follow_links() {
        let root = tempfile::tempdir().unwrap();
        let pages = root.path().join("pages");
        std::fs::create_dir_all(&pages).unwrap();
        let target = root.path().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(&target, pages.join(".tmp-link")).unwrap();
        let later = SystemTime::now() + Duration::from_secs(24 * 3600);
        assert_eq!(sweep_temp(std::slice::from_ref(&pages), later), 0);
        assert!(target.join("keep.txt").exists());
        assert!(pages.join(".tmp-link").symlink_metadata().is_ok());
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
