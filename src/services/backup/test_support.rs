//! Test helpers of the backup services: an application state on a
//! temporary data folder, a user, a Drive connection, the hooks a test sets
//! inside a run, and a blog with an `FsRemote` to back up.

use std::cell::Cell;

use jiff::Timestamp;

use super::manifest::{self, Manifest};
use super::run::{RunKind, RunOutcome, run};
use super::{BackupParts, KEEP_KEY, crypt};
// The whole module is test-only (`#[cfg(test)] mod test_support`); the
// mark here keeps the layer check (tests/layers.rs) from reading it as a
// services import of `app`.
#[cfg(test)]
use crate::app::AppState;
use crate::config::{Config, Secret};
use crate::repo;
use crate::services::remote::Remote;
use crate::services::remote::drive_connect::DriveToken;
use crate::services::remote::test_support::FsRemote;
use crate::services::users::User;

pub(crate) const S3_VARS: &[(&str, &str)] = &[
    ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
    ("BACKUP_S3_BUCKET", "b"),
    ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
    ("BACKUP_S3_SECRET_KEY", "secret-key"),
];
pub(crate) const GOOGLE_VARS: &[(&str, &str)] = &[
    ("GOOGLE_CLIENT_ID", "id.apps.googleusercontent.com"),
    ("GOOGLE_CLIENT_SECRET", "client-secret"),
];

pub(crate) async fn app_state(vars: &[(&str, &str)]) -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_string_lossy().into_owned();
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let cfg = Config::from_lookup(|key| {
        if key == "DATA_DIR" {
            return Some(data.clone());
        }
        vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    })
    .unwrap();
    let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
        .await
        .unwrap();
    (dir, AppState::start(cfg, db).await.unwrap())
}

pub(crate) async fn user(state: &AppState) -> User {
    let id = repo::users::insert(&state.db.write, "a@example.com", "A", None)
        .await
        .unwrap();
    repo::users::find_by_id(&state.db.read, id)
        .await
        .unwrap()
        .unwrap()
}

pub(crate) fn connect_drive(state: &AppState) {
    let token = DriveToken {
        refresh_token: Secret::new("refresh"),
        email: "owner@gmail.com".into(),
        folder_id: "folder".into(),
        connected_at: "2026-12-12T00:00:00Z".into(),
    };
    crate::services::remote::drive_connect::save_token(&state.cfg.secrets_dir(), &token).unwrap();
}

thread_local! {
    /// Free disk bytes [`super::work::free_bytes`] reports instead of the real ones.
    pub(crate) static FAKE_FREE: Cell<Option<u64>> =
        const { Cell::new(None) };
    /// Runs once, after the skip test and before the database snapshot.
    pub(crate) static BEFORE_SNAPSHOT: Cell<Option<Box<dyn FnOnce()>>> =
        const { Cell::new(None) };
    /// Runs once, after the files are listed and before they are packed.
    pub(crate) static AFTER_WALK: Cell<Option<Box<dyn FnOnce()>>> =
        const { Cell::new(None) };
}

/// A blog with S3 configured (no passphrase) and an `FsRemote`.
pub(crate) struct Fixture {
    pub dir: tempfile::TempDir,
    pub state: AppState,
    pub remote: FsRemote,
}

impl Fixture {
    pub async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data").to_string_lossy().into_owned();
        let cfg = Config::from_lookup(|key| {
            if key == "DATA_DIR" {
                return Some(data.clone());
            }
            S3_VARS
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        })
        .unwrap();
        let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
            .await
            .unwrap();
        let state = AppState::start(cfg, db).await.unwrap();
        let remote = FsRemote::new(dir.path().join("remote"));
        Self { dir, state, remote }
    }

    pub fn write(&self, rel: &str, body: &[u8]) {
        let path = self.state.cfg.data_dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    pub fn remove(&self, rel: &str) {
        std::fs::remove_file(self.state.cfg.data_dir.join(rel)).unwrap();
    }

    /// A run at `hours` after a fixed start.
    pub async fn run_with(&self, cfg: &Config, kind: RunKind, hours: i64) -> RunOutcome {
        let parts = BackupParts {
            cfg,
            ..self.state.backup_parts()
        };
        let now: Timestamp = "2026-12-12T09:00:00Z".parse().unwrap();
        run(
            &parts,
            &self.remote,
            kind,
            None,
            now + jiff::SignedDuration::from_hours(hours),
        )
        .await
        .unwrap()
    }

    /// A run through `remote` (another place) at `hours`.
    pub async fn run_on(&self, remote: &FsRemote, kind: RunKind, hours: i64) -> RunOutcome {
        let now: Timestamp = "2026-12-12T09:00:00Z".parse().unwrap();
        let at = now + jiff::SignedDuration::from_hours(hours);
        run(&self.state.backup_parts(), remote, kind, None, at)
            .await
            .unwrap()
    }

    pub async fn run(&self, kind: RunKind, hours: i64) -> RunOutcome {
        self.run_with(&self.state.cfg, kind, hours).await
    }

    pub fn remote_names(&self, prefix: &str) -> Vec<String> {
        self.remote
            .list(prefix)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect()
    }

    pub async fn objects(&self, kind: &str) -> Vec<repo::backups::ObjectRow> {
        repo::backups::objects_of_kind(&self.state.db.read, "s3", kind)
            .await
            .unwrap()
    }

    pub async fn set_keep(&self, keep: u16) {
        repo::settings::set(&self.state.db.write, KEEP_KEY, &keep)
            .await
            .unwrap();
    }

    /// The manifest of `stamp`, read back from the remote.
    pub fn manifest(&self, stamp: &str, passphrase: Option<&str>) -> Manifest {
        let name = manifest::manifest_name(stamp, passphrase.is_some());
        let got = self.dir.path().join("got.json");
        crypt::open_file(
            &self.dir.path().join("remote").join(name),
            &got,
            true,
            passphrase,
        )
        .unwrap();
        serde_json::from_slice(&std::fs::read(got).unwrap()).unwrap()
    }

    pub fn calls(&self) -> Vec<String> {
        self.remote.calls.lock().unwrap().clone()
    }
}
