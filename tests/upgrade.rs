//! Databases written by earlier releases must still open, migrate and render.
//! The fixtures are built by `examples/upgrade_fixture.rs` (see the README
//! next to them) and are never edited.

use std::path::{Path, PathBuf};

use featherpost::db;
use featherpost::services::posts::{self, AdminFilter};
use sha2::{Digest, Sha256};

fn fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/upgrade");
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "db"))
        .collect();
    found.sort();
    found
}

fn sha256(path: &Path) -> Vec<u8> {
    Sha256::digest(std::fs::read(path).unwrap()).to_vec()
}

#[test]
fn upgrade_fixtures_exist() {
    assert!(!fixtures().is_empty(), "no release fixture found");
}

#[tokio::test]
async fn every_release_fixture_upgrades_and_renders() {
    for fixture in fixtures() {
        let name = fixture.file_name().unwrap().to_string_lossy().into_owned();
        let before = sha256(&fixture);
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("blog.db");
        std::fs::copy(&fixture, &copy).unwrap();

        let db = db::open(&copy, &dir.path().join("backups"))
            .await
            .unwrap_or_else(|e| panic!("{name}: cannot open: {e:#}"));

        let post = posts::published_by_slug(&db, "xin-chao")
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("{name}: published post missing"));
        assert!(post.body_html.contains(r#"id="h-mo-dau""#), "{name}");
        let tags: Vec<&str> = post.tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(tags, ["Hà Nội", "rust"], "{name}");

        // An administrator in memory: sees every post.
        let reader = featherpost::services::users::User {
            id: 0,
            username: "reader".to_string(),
            display_name: "Reader".to_string(),
            password_hash: None,
            role: "admin".to_string(),
            locale: None,
            color_mode: "system".to_string(),
            disabled_at: None,
            last_login_at: None,
        };
        for (filter, label) in [
            (AdminFilter::Published, "published"),
            (AdminFilter::Drafts, "draft"),
            (AdminFilter::Scheduled, "scheduled"),
            (AdminFilter::Trash, "trash"),
        ] {
            let page = posts::list_admin(&db, &reader, filter, posts::AuthorFilter::Any, 1, 50)
                .await
                .unwrap();
            assert_eq!(page.total, 1, "{name}: {label} count");
        }

        // Every fixture predates the newest migration, so opening it took
        // a full copy first, and that copy is the fixture as it was.
        let copies: Vec<_> = std::fs::read_dir(dir.path().join("backups"))
            .unwrap_or_else(|e| panic!("{name}: no pre-migration copy: {e}"))
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(copies.len(), 1, "{name}: {copies:?}");
        let copy_name = copies[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            copy_name.starts_with("pre-migrate-") && copy_name.ends_with(".db"),
            "{name}: {copy_name}"
        );
        let old = posts_in(&copies[0]).await;
        assert_eq!(old, 4, "{name}: posts in the pre-migration copy");

        drop(db);
        assert_eq!(before, sha256(&fixture), "{name}: fixture was modified");
    }
}

/// The posts in a database file, read without migrating it.
async fn posts_in(path: &Path) -> i64 {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true);
    let mut conn = sqlx::ConnectOptions::connect(&options).await.unwrap();
    let count = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    sqlx::Connection::close(conn).await.unwrap();
    count
}
