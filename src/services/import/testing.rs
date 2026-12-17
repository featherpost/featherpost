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

/// A hook set for one test. It holds [`HOOK_TESTS`], so no other test sets
/// a hook meanwhile, and clears the hook when dropped, on a panic too.
#[must_use = "the hook is cleared as soon as the guard is dropped"]
pub(super) struct HookGuard {
    store: fn(Option<ConfirmHook>),
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

impl HookGuard {
    /// Wait for the other hook tests, then put `hook` in place with `store`.
    pub(super) async fn set(store: fn(Option<ConfirmHook>), hook: ConfirmHook) -> Self {
        let serial = HOOK_TESTS.lock().await;
        store(Some(hook));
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
    }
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
