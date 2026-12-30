//! HTML posts (services::html_posts) against a real database and data
//! folder: create, versions, rollback, display mode, trash and purge.

use bytes::Bytes;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use featherpost::db::{self, Db};
use featherpost::repo;
use featherpost::services::html_posts::{self, DisplayMode, HtmlParts};
use featherpost::services::posts;
use featherpost::services::staging;
use featherpost::services::users::User;
use featherpost::services::{ClearPages, ServiceError};

#[derive(Default)]
struct Clears(AtomicUsize);

impl ClearPages for Clears {
    fn clear_pages(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct Env {
    dir: tempfile::TempDir,
    db: Db,
    user: User,
    clears: Clears,
}

impl Env {
    fn parts(&self) -> HtmlParts<'_> {
        HtmlParts {
            db: &self.db,
            pages_dir: self.pages_dir(),
            pages: &self.clears,
        }
    }

    fn pages_dir(&self) -> PathBuf {
        self.dir.path().join("pages")
    }

    fn clears(&self) -> usize {
        self.clears.0.load(Ordering::SeqCst)
    }
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let db = db::open(&dir.path().join("t.db"), &dir.path().join("b"))
        .await
        .unwrap();
    let id = repo::users::insert(&db.write, "a@example.com", "A", None)
        .await
        .unwrap();
    let user = repo::users::find_by_id(&db.read, id)
        .await
        .unwrap()
        .unwrap();
    Env {
        dir,
        db,
        user,
        clears: Clears::default(),
    }
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        w.start_file(*name, opts).unwrap();
        std::io::Write::write_all(&mut w, data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// Every file under `dir`, relative, sorted (empty when it does not exist).
fn files_under(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in read {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap();
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

async fn audit(e: &Env, action: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = ? ORDER BY id")
        .bind(action)
        .fetch_all(&e.db.read)
        .await
        .unwrap()
}

async fn admin_search(e: &Env, q: &str) -> Vec<i64> {
    posts::search_admin(&e.db, &e.user, q, posts::AuthorFilter::Any, 1, 10)
        .await
        .unwrap()
        .items
        .iter()
        .map(|p| p.id)
        .collect()
}

const PAGE: &[u8] = b"<!doctype html><html><head><title>S\xc3\xb3ng &amp; gi\xc3\xb3</title>\
    <style>.x{color:red}</style><script>var hidden = 'scriptword';</script></head>\
    <body><h1>Hello</h1><p>Visible quokka text</p></body></html>";

#[tokio::test]
async fn create_from_a_single_file_makes_a_draft_with_version_one() {
    let e = env().await;
    let id = html_posts::create(
        &e.parts(),
        &e.user,
        "page.html",
        Bytes::copy_from_slice(PAGE),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let post = repo::posts::find(&e.db.read, id).await.unwrap().unwrap();
    assert_eq!(post.kind, "html");
    assert_eq!(post.status, "draft");
    assert_eq!(post.title, "Sóng & gió");
    assert_eq!(post.slug.as_deref(), Some("song-gio"));
    assert_eq!(post.display_mode, "embedded");
    assert!(post.current_revision_id.is_none());

    let versions = html_posts::versions(&e.db, &e.user, id).await.unwrap();
    assert_eq!(versions.len(), 1);
    let v1 = &versions[0];
    assert_eq!((v1.version, v1.entry.as_str()), (1, "index.html"));
    assert_eq!(v1.file_count, 1);
    assert_eq!(v1.size_bytes, PAGE.len() as i64);
    assert_eq!(v1.sha256.len(), 64);
    assert!(v1.current);
    assert!(v1.skipped.is_empty());
    assert_eq!(post.current_html_version_id, Some(v1.id));

    let dir = e.pages_dir().join(id.to_string());
    assert_eq!(files_under(&dir), ["v1/index.html"]);
    assert_eq!(std::fs::read(dir.join("v1/index.html")).unwrap(), PAGE);
    // No temporary folder is left behind.
    assert_eq!(files_under(&e.pages_dir()), [format!("{id}/v1/index.html")]);

    let detail = audit(&e, "post.created").await;
    assert_eq!(detail.len(), 1);
    assert!(detail[0].contains(r#""kind":"html""#), "{}", detail[0]);

    // Search finds the visible text, not the script.
    assert_eq!(admin_search(&e, "quokka").await, [id]);
    assert!(admin_search(&e, "scriptword").await.is_empty());
}

#[tokio::test]
async fn create_from_a_zip_lists_skipped_files() {
    let e = env().await;
    let zip = zip_of(&[
        ("site/index.html", b"<p>zip body</p>"),
        ("site/css/a.css", b"p{}"),
        ("site/run.exe", b"MZ"),
        ("site/notes.docx", b"x"),
    ]);
    let id = html_posts::create(
        &e.parts(),
        &e.user,
        "My Site.zip",
        Bytes::copy_from_slice(&zip),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let post = repo::posts::find(&e.db.read, id).await.unwrap().unwrap();
    // No <title>: the file name without its extension.
    assert_eq!(post.title, "My Site");
    assert_eq!(post.slug.as_deref(), Some("my-site"));
    let v = &html_posts::versions(&e.db, &e.user, id).await.unwrap()[0];
    assert_eq!(v.skipped, ["notes.docx", "run.exe"]);
    assert_eq!(v.file_count, 2);
    assert_eq!(
        files_under(&e.pages_dir().join(id.to_string())),
        ["v1/css/a.css", "v1/index.html"]
    );
}

#[tokio::test]
async fn refused_uploads_store_nothing() {
    let e = env().await;
    let err = html_posts::create(
        &e.parts(),
        &e.user,
        "a.pdf",
        Bytes::copy_from_slice(b"%PDF"),
        staging::upload_permit().await,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            ServiceError::Refused {
                key: "error.html_type",
                ..
            }
        ),
        "{err:?}"
    );
    let zip = zip_of(&[("a.html", b"a"), ("b.html", b"b")]);
    let err = html_posts::create(
        &e.parts(),
        &e.user,
        "x.zip",
        Bytes::copy_from_slice(&zip),
        staging::upload_permit().await,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            ServiceError::Refused {
                key: "error.html_no_entry",
                ..
            }
        ),
        "{err:?}"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM posts")
        .fetch_one(&e.db.read)
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(files_under(&e.pages_dir()).is_empty());
}

#[tokio::test]
async fn add_version_and_rollback_keep_every_version() {
    let e = env().await;
    let id = html_posts::create(
        &e.parts(),
        &e.user,
        "p.html",
        Bytes::copy_from_slice(b"<p>first wombat</p>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let before = e.clears();
    html_posts::add_version(
        &e.parts(),
        &e.user,
        id,
        "p.zip",
        Bytes::from(zip_of(&[
            ("index.html", b"<p>second numbat</p>"),
            ("app.js", b"1"),
        ])),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    assert!(e.clears() > before);

    let versions = html_posts::versions(&e.db, &e.user, id).await.unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|v| (v.version, v.current))
            .collect::<Vec<_>>(),
        [(2, true), (1, false)]
    );
    let post = repo::posts::find(&e.db.read, id).await.unwrap().unwrap();
    assert_eq!(post.current_html_version_id, Some(versions[0].id));
    assert_eq!(admin_search(&e, "numbat").await, [id]);
    assert!(admin_search(&e, "wombat").await.is_empty());
    assert_eq!(audit(&e, "post.html_version_added").await.len(), 1);

    let before = e.clears();
    html_posts::rollback(&e.parts(), &e.user, id, 1)
        .await
        .unwrap();
    assert!(e.clears() > before);
    let versions = html_posts::versions(&e.db, &e.user, id).await.unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|v| (v.version, v.current))
            .collect::<Vec<_>>(),
        [(2, false), (1, true)]
    );
    assert_eq!(admin_search(&e, "wombat").await, [id]);
    assert!(admin_search(&e, "numbat").await.is_empty());
    // Version 2 stays on disk.
    assert_eq!(
        files_under(&e.pages_dir().join(id.to_string())),
        ["v1/index.html", "v2/app.js", "v2/index.html"]
    );
    assert_eq!(audit(&e, "post.html_rolled_back").await.len(), 1);

    // Already current, unknown version.
    assert!(matches!(
        html_posts::rollback(&e.parts(), &e.user, id, 1).await,
        Err(ServiceError::Conflict("already_current"))
    ));
    assert!(matches!(
        html_posts::rollback(&e.parts(), &e.user, id, 9).await,
        Err(ServiceError::NotFound)
    ));
    // The title is the admin's to change: a new version keeps it.
    let post = repo::posts::find(&e.db.read, id).await.unwrap().unwrap();
    assert_eq!(post.title, "p");
}

#[tokio::test]
async fn a_refused_version_changes_nothing() {
    let e = env().await;
    let id = html_posts::create(
        &e.parts(),
        &e.user,
        "p.html",
        Bytes::copy_from_slice(b"<p>x</p>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let err = html_posts::add_version(
        &e.parts(),
        &e.user,
        id,
        "p.txt",
        Bytes::copy_from_slice(b"x"),
        staging::upload_permit().await,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ServiceError::Refused { .. }), "{err:?}");
    assert_eq!(
        html_posts::versions(&e.db, &e.user, id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        files_under(&e.pages_dir().join(id.to_string())),
        ["v1/index.html"]
    );
}

#[tokio::test]
async fn text_posts_are_not_html_posts() {
    let e = env().await;
    let id = posts::create(&e.db, &e.user).await.unwrap();
    let post = repo::posts::find(&e.db.read, id).await.unwrap().unwrap();
    assert_eq!(
        (post.kind.as_str(), post.display_mode.as_str()),
        ("text", "embedded")
    );
    assert!(post.current_html_version_id.is_none());
    assert!(matches!(
        html_posts::add_version(
            &e.parts(),
            &e.user,
            id,
            "p.html",
            Bytes::copy_from_slice(b"x"),
            staging::upload_permit().await
        )
        .await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        html_posts::set_display_mode(&e.parts(), &e.user, id, DisplayMode::Fullscreen).await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        html_posts::versions(&e.db, &e.user, id).await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn display_mode_is_saved() {
    let e = env().await;
    let id = html_posts::create(
        &e.parts(),
        &e.user,
        "p.html",
        Bytes::copy_from_slice(b"<p>x</p>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let before = e.clears();
    html_posts::set_display_mode(&e.parts(), &e.user, id, DisplayMode::Fullscreen)
        .await
        .unwrap();
    assert!(e.clears() > before);
    let post = repo::posts::find(&e.db.read, id).await.unwrap().unwrap();
    assert_eq!(post.display_mode, "fullscreen");
    assert_eq!(DisplayMode::parse("embedded"), Some(DisplayMode::Embedded));
    assert_eq!(DisplayMode::parse("other"), None);
    assert_eq!(audit(&e, "post.display_mode_changed").await.len(), 1);
}

#[tokio::test]
async fn public_version_is_only_the_current_version_of_a_published_post() {
    let e = env().await;
    let id = html_posts::create(
        &e.parts(),
        &e.user,
        "p.html",
        Bytes::copy_from_slice(b"<title>T</title>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    html_posts::add_version(
        &e.parts(),
        &e.user,
        id,
        "p.html",
        Bytes::copy_from_slice(b"<p>2</p>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    // Draft: nothing is public.
    assert!(
        html_posts::public_version(&e.db, id, 2)
            .await
            .unwrap()
            .is_none()
    );
    posts::publish(&e.db, &e.user, id).await.unwrap();
    let v = html_posts::public_version(&e.db, id, 2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v.version.version, 2);
    assert_eq!(v.special, None);
    assert!(
        html_posts::public_version(&e.db, id, 1)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        html_posts::public_version(&e.db, id + 1, 1)
            .await
            .unwrap()
            .is_none()
    );
    // A preview may open any version of a live post.
    assert_eq!(
        html_posts::find_version(&e.db, id, 1)
            .await
            .unwrap()
            .unwrap()
            .version,
        1
    );
    posts::trash(&e.db, &e.user, id).await.unwrap();
    assert!(
        html_posts::public_version(&e.db, id, 2)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        html_posts::version_dir(&e.pages_dir(), id, 2),
        e.pages_dir().join(id.to_string()).join("v2")
    );
}

#[tokio::test]
async fn trash_keeps_the_files_and_purge_removes_them() {
    let e = env().await;
    let id = html_posts::create(
        &e.parts(),
        &e.user,
        "p.html",
        Bytes::copy_from_slice(b"<p>x</p>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    html_posts::add_version(
        &e.parts(),
        &e.user,
        id,
        "p.html",
        Bytes::copy_from_slice(b"<p>y</p>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let other = html_posts::create(
        &e.parts(),
        &e.user,
        "q.html",
        Bytes::copy_from_slice(b"<p>z</p>"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let dir = e.pages_dir().join(id.to_string());
    posts::trash(&e.db, &e.user, id).await.unwrap();
    assert_eq!(files_under(&dir).len(), 2);
    // A trashed post takes no new versions.
    assert!(matches!(
        html_posts::add_version(
            &e.parts(),
            &e.user,
            id,
            "p.html",
            Bytes::copy_from_slice(b"z"),
            staging::upload_permit().await
        )
        .await,
        Err(ServiceError::Conflict("in_trash"))
    ));
    posts::restore(&e.db, &e.user, id).await.unwrap();
    assert_eq!(files_under(&dir).len(), 2);
    posts::trash(&e.db, &e.user, id).await.unwrap();
    posts::purge(
        &e.db,
        &e.pages_dir(),
        &e.dir.path().join("media"),
        &e.user,
        id,
    )
    .await
    .unwrap();
    assert!(!dir.exists());
    let versions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM html_page_versions WHERE post_id = ?")
            .bind(id)
            .fetch_one(&e.db.read)
            .await
            .unwrap();
    assert_eq!(versions, 0);
    // Other posts keep theirs.
    assert_eq!(
        files_under(&e.pages_dir().join(other.to_string())),
        ["v1/index.html"]
    );
}
