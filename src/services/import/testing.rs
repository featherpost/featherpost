//! Shared by the importer's unit tests: a database with one user, the
//! service parts on a temporary folder, and the guard of the test hooks.

#![cfg(test)]

use std::path::Path;

use super::ImportParts;
use crate::db::Db;
use crate::repo;
use crate::services::ClearPages;
use crate::services::users::User;

/// A hook a test runs inside the service (see `set_confirm_hook` and
/// `set_session_hook`).
pub(super) type ConfirmHook = std::sync::Arc<dyn Fn(&Path) + Send + Sync>;

/// The test hooks are global: tests that set one run one at a time.
static HOOK_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The thread of the test that holds [`HOOK_TESTS`]. A test body runs on
/// its own thread (`block_on`), so a second hook in the same test is seen
/// here instead of waiting for itself.
static HOLDER: std::sync::Mutex<Option<std::thread::ThreadId>> = std::sync::Mutex::new(None);

/// A hook set for one test. It holds [`HOOK_TESTS`], so no other test sets
/// a hook meanwhile; it runs only for the test's own folder, so another
/// test's upload or confirm passes by it; and it is cleared when the guard
/// drops, on a panic too.
#[must_use = "the hook is cleared as soon as the guard is dropped"]
pub(super) struct HookGuard {
    store: fn(Option<ConfirmHook>),
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

impl HookGuard {
    /// Wait for the other hook tests, then put `hook` in place with
    /// `store`, called only with the folder `ours`. Panics when this test
    /// already holds a hook.
    pub(super) async fn set(
        store: fn(Option<ConfirmHook>),
        ours: &Path,
        hook: ConfirmHook,
    ) -> Self {
        let me = std::thread::current().id();
        assert!(
            *holder() != Some(me),
            "this test already holds a test hook: drop that guard first"
        );
        let serial = HOOK_TESTS.lock().await;
        *holder() = Some(me);
        let ours = ours.to_path_buf();
        store(Some(std::sync::Arc::new(move |path: &Path| {
            if path == ours {
                hook(path);
            }
        })));
        Self {
            store,
            _serial: serial,
        }
    }
}

impl Drop for HookGuard {
    // Runs before the fields drop: the hook is gone before the lock is.
    fn drop(&mut self) {
        (self.store)(None);
        *holder() = None;
    }
}

fn holder() -> std::sync::MutexGuard<'static, Option<std::thread::ThreadId>> {
    HOLDER.lock().unwrap_or_else(|e| e.into_inner())
}

struct NoPages;

impl ClearPages for NoPages {
    fn clear_pages(&self) {}
}

pub(super) async fn setup(root: &Path) -> (Db, User) {
    let db = crate::db::open(&root.join("db.sqlite"), &root.join("b"))
        .await
        .unwrap();
    let uid = repo::users::insert(&db.write, "a@example.com", "A", None)
        .await
        .unwrap();
    let actor = repo::users::find_by_id(&db.read, uid)
        .await
        .unwrap()
        .unwrap();
    (db, actor)
}

pub(super) fn parts_of<'a>(db: &'a Db, root: &Path) -> ImportParts<'a> {
    ImportParts {
        db,
        tmp_dir: root.join("tmp"),
        media_dir: root.join("media"),
        pages_dir: root.join("pages"),
        pages: std::sync::Arc::new(NoPages),
        site_tz: jiff::tz::TimeZone::UTC,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_nowhere(_: Option<ConfirmHook>) {}

    static SLOT: std::sync::Mutex<Option<ConfirmHook>> = std::sync::Mutex::new(None);

    fn store_in_slot(hook: Option<ConfirmHook>) {
        *SLOT.lock().unwrap() = hook;
    }

    /// The hook runs for its own test's folder only, and is gone once the
    /// guard drops: another test's upload passes by it.
    #[tokio::test]
    async fn a_hook_runs_only_for_its_own_folder() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let guard = HookGuard::set(
            store_in_slot,
            Path::new("/ours"),
            std::sync::Arc::new(move |_: &Path| {
                counted.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .await;
        let hook = SLOT.lock().unwrap().clone().unwrap();
        hook(Path::new("/another-test"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        hook(Path::new("/ours"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        drop(guard);
        assert!(SLOT.lock().unwrap().is_none());
    }

    /// A second hook set in the same test would wait for the first guard,
    /// which that test still holds: it fails at once instead.
    #[tokio::test]
    #[should_panic(expected = "already holds a test hook")]
    async fn a_second_hook_in_one_test_fails_loudly() {
        let ours = Path::new("/ours");
        let _first = HookGuard::set(store_nowhere, ours, std::sync::Arc::new(|_: &Path| {})).await;
        let _second = HookGuard::set(store_nowhere, ours, std::sync::Arc::new(|_: &Path| {})).await;
    }
}
