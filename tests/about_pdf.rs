//! The About page's service and its stored PDF.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::*;
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::about::{self, PDF_MAX, pdf_path};
use featherpost::services::cleanup::{self, Tool};
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;

const DOC: &str = r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"changed"}]}]}"#;
const HOUR: Duration = Duration::from_secs(3600);

async fn admin(app: &TestApp) -> User {
    signed_in(app).await;
    user(app, USERNAME).await
}

async fn user(app: &TestApp, name: &str) -> User {
    repo::users::find_by_username(&app.db.read, name)
        .await
        .unwrap()
        .unwrap()
}

fn pdf(tag: &str) -> Vec<u8> {
    format!("%PDF-1.4\n{tag}").into_bytes()
}

/// A file with `bytes` in a scratch folder; kept alive by the folder.
fn upload(dir: &tempfile::TempDir, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join(format!("up-{}", bytes.len()));
    std::fs::write(&path, bytes).unwrap();
    path
}

fn cv_dir(app: &TestApp) -> PathBuf {
    data_dir(app).join("pages/cv")
}

fn sha(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn put(app: &TestApp, actor: &User, name: &str, bytes: &[u8]) -> Result<(), ServiceError> {
    let dir = tempfile::tempdir().unwrap();
    let path = upload(&dir, bytes);
    about::set_pdf(&app.state.about_parts(), actor, name, &path).await
}

async fn stored(app: &TestApp, actor: &User) -> Option<about::Pdf> {
    about::overview(&app.state.about_parts(), actor)
        .await
        .unwrap()
        .pdf
}

/// What the admin's tab shows now, as the PDF forms send it back.
async fn shown(app: &TestApp, actor: &User) -> about::PdfShown {
    about::overview(&app.state.about_parts(), actor)
        .await
        .unwrap()
        .pdf_shown()
}

async fn stale(app: &TestApp, actor: &User) -> bool {
    stored(app, actor).await.unwrap().stale
}

/// Move the stored stamps an hour back, so the next change is newer than
/// them (stamps have millisecond resolution; no waiting for the clock).
async fn rewind(app: &TestApp) {
    sqlx::query(
        "UPDATE about_page SET \
         content_changed_at = strftime('%Y-%m-%dT%H:%M:%fZ', content_changed_at, '-1 hour'), \
         pdf_checked_at = strftime('%Y-%m-%dT%H:%M:%fZ', pdf_checked_at, '-1 hour') \
         WHERE id = 1",
    )
    .execute(&app.db.write)
    .await
    .unwrap();
}

fn refused(result: Result<(), ServiceError>, key: &str) {
    match result {
        Err(ServiceError::Refused { key: got, .. }) => assert_eq!(got, key),
        other => panic!("expected refusal {key}, got {other:?}"),
    }
}

fn files(app: &TestApp) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(cv_dir(app))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[tokio::test]
async fn pdf_needs_the_magic_bytes() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    put(&app, &admin, "cv.pdf", &pdf("one")).await.unwrap();
    let before = stored(&app, &admin).await.unwrap();

    refused(put(&app, &admin, "cv.pdf", b"hello").await, "error.cv_type");
    let mut big = pdf("");
    big.resize(PDF_MAX as usize + 1, b'x');
    refused(
        put(&app, &admin, "cv.pdf", &big).await,
        "error.cv_too_large",
    );

    let after = stored(&app, &admin).await.unwrap();
    assert_eq!(after.sha256, before.sha256);
    assert_eq!(files(&app), [format!("{}.pdf", before.sha256)]);
    // Exactly PDF_MAX is accepted.
    big.truncate(PDF_MAX as usize);
    put(&app, &admin, "cv.pdf", &big).await.unwrap();
}

#[tokio::test]
async fn replacing_removes_the_old_file() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let (a, b) = (pdf("a"), pdf("bb"));
    put(&app, &admin, "a.pdf", &a).await.unwrap();
    let path_a = pdf_path(&data_dir(&app).join("pages"), &sha(&a));
    assert!(path_a.is_file());
    put(&app, &admin, "b.pdf", &b).await.unwrap();
    assert!(!path_a.exists());
    let now = stored(&app, &admin).await.unwrap();
    assert_eq!(
        (now.sha256.as_str(), now.name.as_str()),
        (sha(&b).as_str(), "b.pdf")
    );
    assert_eq!(now.size, b.len() as i64);
    assert!(!now.missing);
    assert_eq!(files(&app), [format!("{}.pdf", sha(&b))]);
}

#[tokio::test]
async fn same_file_again_keeps_it() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let a = pdf("same");
    put(&app, &admin, "a.pdf", &a).await.unwrap();
    put(&app, &admin, "renamed.pdf", &a).await.unwrap();
    let now = stored(&app, &admin).await.unwrap();
    assert_eq!(now.name, "renamed.pdf");
    assert_eq!(files(&app), [format!("{}.pdf", sha(&a))]);
    assert!(!now.missing);
}

#[tokio::test]
async fn two_uploads_at_once_leave_the_file_the_row_names() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let (a, b) = (pdf("first"), pdf("second one"));
    let parts = app.state.about_parts();
    let dir = tempfile::tempdir().unwrap();
    let (pa, pb) = (upload(&dir, &a), upload(&dir, &b));
    let (ra, rb) = tokio::join!(
        about::set_pdf(&parts, &admin, "a.pdf", &pa),
        about::set_pdf(&parts, &admin, "b.pdf", &pb)
    );
    ra.unwrap();
    rb.unwrap();
    let now = stored(&app, &admin).await.unwrap();
    assert!(!now.missing);
    assert_eq!(files(&app), [format!("{}.pdf", now.sha256)]);
}

#[tokio::test]
async fn removing_deletes_row_and_file() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    put(&app, &admin, "a.pdf", &pdf("x")).await.unwrap();
    about::remove_pdf(&app.state.about_parts(), &admin, &shown(&app, &admin).await)
        .await
        .unwrap();
    assert!(stored(&app, &admin).await.is_none());
    assert!(files(&app).is_empty());
    // Nothing to remove is not an error.
    about::remove_pdf(&app.state.about_parts(), &admin, &shown(&app, &admin).await)
        .await
        .unwrap();
}

#[tokio::test]
async fn pdf_names_are_cleaned() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let name = |n: &'static str| {
        let (app, admin) = (&app, &admin);
        async move {
            put(app, admin, n, &pdf("n")).await.unwrap();
            stored(app, admin).await.unwrap().name
        }
    };
    assert_eq!(name("../a/CV\r\nX.pdf").await, "CVX.pdf");
    let long = format!("{}.pdf", "é".repeat(200));
    let cut = {
        put(&app, &admin, &long, &pdf("n")).await.unwrap();
        stored(&app, &admin).await.unwrap().name
    };
    assert_eq!(cut.chars().count(), 120);
    assert!(cut.ends_with(".pdf"));
    assert_eq!(name("").await, "cv.pdf");
}

#[tokio::test]
async fn stale_follows_the_content() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let id = about_post(&app, "text", false).await;
    put(&app, &admin, "a.pdf", &pdf("s")).await.unwrap();
    assert!(!stale(&app, &admin).await);

    // A save.
    rewind(&app).await;
    posts::save(
        &app.db,
        &admin,
        id,
        &Draft {
            title: ABOUT_TITLE,
            summary: "",
            slug: None,
            content_json: DOC,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    assert!(stale(&app, &admin).await);

    rewind(&app).await;
    about::confirm_pdf(&app.state.about_parts(), &admin, &shown(&app, &admin).await)
        .await
        .unwrap();
    assert!(!stale(&app, &admin).await);

    // Publishing and unpublishing change no content.
    rewind(&app).await;
    posts::publish(&app.db, &admin, id).await.unwrap();
    posts::unpublish(&app.db, &admin, id).await.unwrap();
    assert!(!stale(&app, &admin).await);
}

#[tokio::test]
async fn stale_after_an_html_version_and_a_rollback() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let id = about_post(&app, "html", false).await;
    let first = repo::posts::find(&app.db.read, id)
        .await
        .unwrap()
        .unwrap()
        .current_html_version_id
        .unwrap();
    put(&app, &admin, "a.pdf", &pdf("h")).await.unwrap();
    assert!(!stale(&app, &admin).await);

    rewind(&app).await;
    let second = repo::html_posts::insert(
        &app.db.write,
        &repo::html_posts::NewVersion {
            post_id: id,
            version: 2,
            entry_file: "index.html",
            file_count: 1,
            size_bytes: 10,
            sha256: "b",
            skipped: "[]",
            word_count: 1,
            excerpt: "x",
            created_by: Some(admin.id),
        },
    )
    .await
    .unwrap();
    repo::posts::set_current_html_version(&app.db.write, id, second)
        .await
        .unwrap();
    assert!(stale(&app, &admin).await);

    rewind(&app).await;
    about::confirm_pdf(&app.state.about_parts(), &admin, &shown(&app, &admin).await)
        .await
        .unwrap();
    assert!(!stale(&app, &admin).await);

    // A rollback points the page at the first version again.
    rewind(&app).await;
    repo::posts::set_current_html_version(&app.db.write, id, first)
        .await
        .unwrap();
    assert!(stale(&app, &admin).await);
}

#[tokio::test]
async fn editor_is_not_found() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    about_post(&app, "text", true).await;
    put(&app, &admin, "a.pdf", &pdf("e")).await.unwrap();
    signed_in_as(&app, "editor").await;
    let editor = user(&app, "editor@example.com").await;
    let parts = app.state.about_parts();
    let dir = tempfile::tempdir().unwrap();
    let path = upload(&dir, &pdf("z"));

    assert!(matches!(
        about::overview(&parts, &editor).await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        about::start_blank(&parts, &editor).await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        about::set_pdf(&parts, &editor, "x.pdf", &path).await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        about::remove_pdf(&parts, &editor, &about::PdfShown::default()).await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        about::confirm_pdf(&parts, &editor, &about::PdfShown::default()).await,
        Err(ServiceError::NotFound)
    ));
    // Nothing changed.
    assert_eq!(stored(&app, &admin).await.unwrap().name, "a.pdf");
}

#[tokio::test]
async fn overview_names_the_content() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let parts = app.state.about_parts();
    let empty = about::overview(&parts, &admin).await.unwrap();
    assert!(empty.content.is_none() && empty.pdf.is_none());

    let id = about_post(&app, "text", false).await;
    let content = about::overview(&parts, &admin)
        .await
        .unwrap()
        .content
        .unwrap();
    assert_eq!((content.post_id, content.kind.as_str()), (id, "text"));
    assert_eq!(content.title, ABOUT_TITLE);
    assert!(!content.published);
    assert!(content.source_name.is_none() && content.version.is_none());

    // The upload's name stands while the upload's revision is current.
    let post = repo::posts::find(&app.db.read, id).await.unwrap().unwrap();
    repo::about::set_source(&app.db.write, Some("cv.md"), post.current_revision_id)
        .await
        .unwrap();
    let content = about::overview(&parts, &admin)
        .await
        .unwrap()
        .content
        .unwrap();
    assert_eq!(content.source_name.as_deref(), Some("cv.md"));
    repo::about::set_source(&app.db.write, Some("cv.md"), Some(999_999))
        .await
        .unwrap();
    let content = about::overview(&parts, &admin)
        .await
        .unwrap()
        .content
        .unwrap();
    assert!(content.source_name.is_none());
}

#[tokio::test]
async fn overview_of_an_html_page_has_version_and_size() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    about_post(&app, "html", true).await;
    let content = about::overview(&app.state.about_parts(), &admin)
        .await
        .unwrap()
        .content
        .unwrap();
    assert_eq!(content.kind, "html");
    assert!(content.published);
    assert_eq!(
        (content.version, content.size_bytes, content.file_count),
        (Some(1), Some(10), Some(1))
    );
}

#[tokio::test]
async fn a_pdf_waits_without_a_page_and_a_missing_file_shows() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    put(&app, &admin, "a.pdf", &pdf("w")).await.unwrap();
    let ov = about::overview(&app.state.about_parts(), &admin)
        .await
        .unwrap();
    assert!(ov.content.is_none() && ov.pdf.is_some());

    let id = about_post(&app, "text", true).await;
    let parts = app.state.about_parts();
    let (found, path) = about::published_pdf(&parts).await.unwrap().unwrap();
    assert_eq!(found.name, "a.pdf");
    assert_eq!(path, pdf_path(&data_dir(&app).join("pages"), &found.sha256));

    std::fs::remove_file(&path).unwrap();
    assert!(about::published_pdf(&parts).await.unwrap().is_none());
    assert!(stored(&app, &admin).await.unwrap().missing);

    // A draft page gives no download.
    std::fs::write(&path, pdf("w")).unwrap();
    assert!(about::published_pdf(&parts).await.unwrap().is_some());
    posts::unpublish(&app.db, &admin, id).await.unwrap();
    assert!(about::published_pdf(&parts).await.unwrap().is_none());
}

#[tokio::test]
async fn start_blank_makes_one_empty_text_draft() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let parts = app.state.about_parts();
    let (a, b) = tokio::join!(
        about::start_blank(&parts, &admin),
        about::start_blank(&parts, &admin)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a, b);
    let post = repo::about::find_post(&app.db.read).await.unwrap().unwrap();
    assert_eq!(post.id, a);
    assert_eq!(
        (post.kind.as_str(), post.status.as_str()),
        ("text", "draft")
    );
    assert!(post.slug.is_none() && post.current_revision_id.is_some());
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(about::start_blank(&parts, &admin).await.unwrap(), a);
}

fn age(path: &Path, ago: Duration) {
    let file = std::fs::File::open(path).unwrap();
    file.set_modified(SystemTime::now() - ago).unwrap();
}

#[tokio::test]
async fn orphans_keep_the_current_cv_and_list_a_stray() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let bytes = pdf("cur");
    put(&app, &admin, "a.pdf", &bytes).await.unwrap();
    let current = cv_dir(&app).join(format!("{}.pdf", sha(&bytes)));
    let stray_hash = sha(b"stray");
    let stray = cv_dir(&app).join(format!("{stray_hash}.pdf"));
    std::fs::write(&stray, b"%PDF-stray").unwrap();
    let tmp = cv_dir(&app).join(".tmp-abc");
    std::fs::write(&tmp, b"half").unwrap();
    let other = cv_dir(&app).join("notes.txt");
    std::fs::write(&other, b"x").unwrap();

    let listed = |preview: &cleanup::Preview| -> Vec<String> {
        let mut k: Vec<String> = preview.items.iter().map(|i| i.key.clone()).collect();
        k.sort();
        k
    };
    // Fresh files are an upload in progress: none is listed.
    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Orphans)
        .await
        .unwrap();
    assert!(listed(&preview).is_empty());

    for path in [&current, &stray, &tmp, &other] {
        age(path, 2 * HOUR);
    }
    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Orphans)
        .await
        .unwrap();
    assert_eq!(
        listed(&preview),
        [
            "pages/cv/.tmp-abc".to_string(),
            format!("pages/cv/{stray_hash}.pdf")
        ]
    );
    let notes: Vec<_> = preview
        .items
        .iter()
        .filter(|i| i.key.ends_with(".pdf"))
        .map(|i| i.note.clone().unwrap())
        .collect();
    assert_eq!(notes, ["storage.orphan_cv"]);
}

#[tokio::test]
async fn audit_rows() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let parts = app.state.about_parts();
    put(&app, &admin, "a.pdf", &pdf("au")).await.unwrap();
    about::confirm_pdf(&parts, &admin, &shown(&app, &admin).await)
        .await
        .unwrap();
    about::remove_pdf(&parts, &admin, &shown(&app, &admin).await)
        .await
        .unwrap();
    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_log WHERE action LIKE 'about.%' ORDER BY id")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    assert_eq!(
        actions,
        [
            "about.pdf_uploaded",
            "about.pdf_confirmed",
            "about.pdf_removed"
        ]
    );
}

#[tokio::test]
async fn the_orphan_run_removes_a_stray_and_keeps_the_named_pdf() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let bytes = pdf("named");
    put(&app, &admin, "a.pdf", &bytes).await.unwrap();
    let current = cv_dir(&app).join(format!("{}.pdf", sha(&bytes)));
    let stray_hash = sha(b"stray");
    let stray = cv_dir(&app).join(format!("{stray_hash}.pdf"));
    std::fs::write(&stray, b"%PDF-stray").unwrap();
    age(&current, 2 * HOUR);
    age(&stray, 2 * HOUR);

    let key = format!("pages/cv/{}.pdf", sha(&bytes));
    let kept = cleanup::run_one(&app.state, Tool::Orphans, &key, Some(admin.id))
        .await
        .unwrap();
    assert!(matches!(kept, cleanup::Outcome::Skipped));
    assert!(current.is_file());
    let key = format!("pages/cv/{stray_hash}.pdf");
    let gone = cleanup::run_one(&app.state, Tool::Orphans, &key, Some(admin.id))
        .await
        .unwrap();
    assert!(matches!(gone, cleanup::Outcome::Done { .. }));
    assert!(!stray.exists() && current.is_file());
}

#[tokio::test]
async fn a_fresh_upload_over_an_old_stray_is_not_removed() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let bytes = pdf("again");
    std::fs::create_dir_all(cv_dir(&app)).unwrap();
    let path = cv_dir(&app).join(format!("{}.pdf", sha(&bytes)));
    std::fs::write(&path, &bytes).unwrap();
    age(&path, 2 * HOUR);
    put(&app, &admin, "a.pdf", &bytes).await.unwrap();
    let key = format!("pages/cv/{}.pdf", sha(&bytes));
    let out = cleanup::run_one(&app.state, Tool::Orphans, &key, Some(admin.id))
        .await
        .unwrap();
    assert!(matches!(out, cleanup::Outcome::Skipped));
    assert!(!stored(&app, &admin).await.unwrap().missing);
}

#[tokio::test]
async fn two_uploads_of_the_same_bytes_keep_the_file() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let bytes = pdf("twin");
    let parts = app.state.about_parts();
    let dir = tempfile::tempdir().unwrap();
    let path = upload(&dir, &bytes);
    let (a, b) = tokio::join!(
        about::set_pdf(&parts, &admin, "a.pdf", &path),
        about::set_pdf(&parts, &admin, "b.pdf", &path)
    );
    a.unwrap();
    b.unwrap();
    let now = stored(&app, &admin).await.unwrap();
    assert!(!now.missing);
    assert_eq!(files(&app), [format!("{}.pdf", sha(&bytes))]);
}

fn cached() -> featherpost::page_cache::CachedPage {
    featherpost::page_cache::CachedPage {
        view: None,
        status: 200,
        content_type: "text/html",
        body: bytes::Bytes::from_static(b"x"),
        etag: "\"x\"".into(),
        csp: None,
    }
}

#[tokio::test]
async fn a_dropped_request_still_ends_consistent() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let (old, new) = (pdf("old"), pdf("new"));
    put(&app, &admin, "old.pdf", &old).await.unwrap();
    app.state.pages.insert("/about".into(), cached());

    let parts = app.state.about_parts();
    let dir = tempfile::tempdir().unwrap();
    let path = upload(&dir, &new);
    // Polled once, then dropped, as when the client disconnects.
    let early = tokio::time::timeout(
        Duration::ZERO,
        about::set_pdf(&parts, &admin, "new.pdf", &path),
    )
    .await;
    assert!(early.is_err());

    // The change runs on its own task: give it turns until it is done.
    let mut done = false;
    for _ in 0..1_000_000 {
        if stored(&app, &admin).await.unwrap().name == "new.pdf"
            && !files(&app).contains(&format!("{}.pdf", sha(&old)))
        {
            done = true;
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(done, "the change did not finish");
    let now = stored(&app, &admin).await.unwrap();
    assert_eq!(now.sha256, sha(&new));
    assert!(!now.missing);
    assert_eq!(files(&app), [format!("{}.pdf", sha(&new))]);
    assert!(app.state.pages.get("/about").is_none());
}
