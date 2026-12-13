//! Test helpers of the backup services: an application state on a
//! temporary data folder, a user, a Drive connection.

use crate::app::AppState;
use crate::config::{Config, Secret};
use crate::repo;
use crate::services::remote::drive::DriveToken;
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
    crate::services::remote::drive::save_token(&state.cfg.secrets_dir(), &token).unwrap();
}
