//! A packed theme installs: `pack_bytes(walk(minimal))` goes through
//! `themes::install` with the SHA-256 the check reports, activates and
//! renders the home page.

mod common;

use std::path::Path;

use common::*;
use featherpost::repo;
use featherpost::services::{staging, themes};
use fp_theme::folder::walk;
use fp_theme::pack::pack_bytes;
use fp_theme::report::{Input, check_path};

#[tokio::test]
async fn a_packed_theme_installs_and_renders() {
    let minimal =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/fp-theme/tests/fixtures/minimal");
    let report = check_path(&Input::Folder(minimal.clone()), "minimal").unwrap();
    let checked = report.checked.as_ref().expect("the minimal theme passes");
    let zip = pack_bytes(&walk(&minimal).unwrap().files);
    assert_eq!(report.zip.as_deref(), Some(zip.as_slice()));

    let app = app_with(&[]).await;
    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    let user = repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let parts = app.state.theme_parts();
    let installed = themes::install(&parts, &user, &zip, staging::upload_permit().await)
        .await
        .unwrap();
    assert_eq!(installed.key, "minimal@1.0.0");
    assert_eq!(installed.sha256, checked.sha256);

    themes::activate(&parts, &user, "minimal@1.0.0")
        .await
        .unwrap();
    let (status, _, body) = get(&app, "localhost", "/").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert!(body.contains("<!-- minimal:index.html -->"), "{body}");
}
