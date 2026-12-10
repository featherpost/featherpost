//! The theme library reports codes without the `error.` prefix; the server
//! maps them to the admin catalog keys it showed before the library
//! existed. These tests pin that mapping.

mod common;

use common::*;
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::{staging, themes};
use fp_theme::archive::ArchiveError;
use fp_theme::check::ZipCheckError;
use fp_theme::{ThemeLoadError, ThemeSource};

fn refused(err: ServiceError) -> (&'static str, Option<String>) {
    match err {
        ServiceError::Refused { key, detail } => (key, detail),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn archive_errors_keep_their_catalog_keys() {
    let p = || "a/b".to_string();
    let cases = [
        (ArchiveError::NotZip, "error.zip_not_zip"),
        (ArchiveError::TooManyEntries, "error.zip_too_many"),
        (ArchiveError::TooLarge, "error.zip_too_large"),
        (ArchiveError::Ratio(p()), "error.zip_ratio"),
        (ArchiveError::UnsafePath(p()), "error.zip_unsafe_path"),
        (ArchiveError::Link(p()), "error.zip_link"),
        (ArchiveError::Duplicate(p()), "error.zip_duplicate"),
        (ArchiveError::FileFolder(p()), "error.zip_file_folder"),
    ];
    for (err, old_key) in cases {
        let code = err.code();
        assert!(!code.starts_with("error."), "{code}");
        let path = err.path().map(str::to_string);
        let (key, detail) = refused(ServiceError::from(err));
        assert_eq!(key, format!("error.{code}"));
        assert_eq!(key, old_key);
        assert_eq!(detail, path);
    }
}

#[tokio::test]
async fn a_too_large_theme_zip_is_refused_without_detail() {
    let app = app_with(&[]).await;
    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    let user = repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let err = themes::install(
        &app.state.theme_parts(),
        &user,
        &vec![0; themes::THEME_ZIP_MAX + 1],
        staging::upload_permit().await,
    )
    .await
    .unwrap_err();
    assert_eq!(refused(err), ("error.theme_too_large", None));
}

fn is_error<E: std::error::Error>(_: &E) {}

#[test]
fn zip_check_errors_display_their_cause() {
    let theme_err = ThemeLoadError::new("templates/post.html: boom");
    let shown = theme_err.to_string();
    let err = ZipCheckError::Theme(theme_err);
    is_error(&err);
    assert_eq!(err.to_string(), shown);
    assert_eq!(err.code(), "theme_invalid");

    let err = ZipCheckError::Archive(ArchiveError::NotZip);
    assert_eq!(err.to_string(), ArchiveError::NotZip.to_string());
    assert_eq!(err.code(), "zip_not_zip");

    let err = ZipCheckError::TooLarge;
    assert_eq!(err.to_string(), "theme zip larger than 20 MiB");
    assert_eq!(err.code(), "theme_too_large");

    // A real load error, from the check the upload runs.
    let load = fp_theme::Theme::from_entries(Vec::new(), ThemeSource::Uploaded).unwrap_err();
    let shown = load.to_string();
    let err = ZipCheckError::Theme(load);
    let as_dyn: &dyn std::error::Error = &err;
    assert_eq!(as_dyn.to_string(), shown);
    assert!(std::error::Error::source(&err).is_none());
}
