//! Databases written by earlier releases must still open, migrate and render.
//! The fixtures are built by `examples/upgrade_fixture.rs` (see the README
//! next to them) and are never edited.

use std::path::{Path, PathBuf};

use featherpost::db;
use featherpost::services::library::{self, Filter, Kind};
use featherpost::services::posts::{self, AdminFilter, AuthorFilter};
use featherpost::services::tags;
use featherpost::services::users::User;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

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

        let reader = reader();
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

/// An administrator in memory: sees every post.
fn reader() -> User {
    User {
        id: 0,
        username: "reader".to_string(),
        display_name: "Reader".to_string(),
        password_hash: None,
        role: "admin".to_string(),
        locale: None,
        color_mode: "system".to_string(),
        disabled_at: None,
        last_login_at: None,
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

/// A blog before the About page: published, draft and trashed posts of both
/// kinds, with several revisions and versions, an autosave, a tag, the
/// search index, two images in use (one of them a cover) and one unused.
const BLOG_AT_0017: &str = r#"
INSERT INTO users (id, username, display_name, role) VALUES (1, 'admin', 'Admin', 'admin');
INSERT INTO media (id, sha256, path, mime, size_bytes, width, height, original_name, alt, uploaded_by, variants, clean) VALUES
    (1, 'a1', 'a1/a1.png', 'image/png', 100, 10, 10, 'body.png', 'In a text', 1, '[{"w":640,"h":480,"bytes":50}]', 1),
    (2, 'a2', 'a2/a2.jpg', 'image/jpeg', 200, 20, 20, 'cover.jpg', '', 1, '[]', 1),
    (3, 'a3', 'a3/a3.webp', 'image/webp', 300, 30, 30, 'unused.webp', '', 1, NULL, 0);
INSERT INTO posts (id, kind, slug, title, summary, status, published_at, author_id, current_revision_id, current_html_version_id, display_mode, cover_media_id, deleted_at) VALUES
    (1, 'text', 'about', 'Text live', 'One', 'published', '2026-01-01T00:00:00.000Z', 1, 2, NULL, 'embedded', 2, NULL),
    (2, 'html', 'page', 'Html live', 'Two', 'published', '2026-02-01T00:00:00.000Z', 1, NULL, 2, 'fullscreen', NULL, NULL),
    (3, 'text', NULL, 'Text draft', '', 'draft', NULL, 1, 4, NULL, 'embedded', NULL, NULL),
    (4, 'html', 'old-page', 'Html trashed', '', 'draft', NULL, 1, NULL, 3, 'embedded', NULL, '2026-03-01T00:00:00.000Z');
INSERT INTO post_revisions (id, post_id, title, content_json, body_html, body_text, is_autosave, author_id, word_count) VALUES
    (1, 1, 'Text first', '{"type":"doc","content":[]}', '<p>first</p>', 'first', 0, 1, 1),
    (2, 1, 'Text live', '{"type":"doc","content":[]}', '<p>zebra</p>', 'zebra', 0, 1, 1),
    (3, 1, 'Text typed', '{"type":"doc","content":[]}', '<p>typed</p>', 'typed', 1, 1, 1),
    (4, 3, 'Text draft', '{"type":"doc","content":[]}', '', '', 0, 1, 0);
INSERT INTO html_page_versions (id, post_id, version, entry_file, file_count, size_bytes, sha256, word_count, excerpt, created_by) VALUES
    (1, 2, 1, 'index.html', 1, 10, 'b1', 1, 'old', 1),
    (2, 2, 2, 'index.html', 3, 30, 'b2', 2, 'zebra page', 1),
    (3, 4, 1, 'start.html', 1, 10, 'b3', 1, 'gone', 1);
INSERT INTO post_media (post_id, media_id) VALUES (1, 1), (1, 2), (3, 1);
INSERT INTO tags (id, slug, name) VALUES (1, 'zoo', 'Zoo');
INSERT INTO post_tags (post_id, tag_id) VALUES (1, 1), (2, 1), (3, 1);
INSERT INTO posts_fts (rowid, title, summary, body) VALUES
    (1, 'text live', 'one', 'zebra'), (2, 'html live', 'two', 'zebra page'),
    (3, 'text draft', '', ''), (4, 'html trashed', '', 'gone');
"#;

/// Per table, its rows as SQL literals, sorted.
type Rows = Vec<(String, Vec<String>)>;

/// The tables of the database and their columns. Left out: the migration
/// log, SQLite's own tables and the tables inside the search index.
async fn columns(pool: &SqlitePool) -> Vec<(String, Vec<String>)> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite~_%' \
         ESCAPE '~' AND name NOT LIKE 'posts_fts~_%' ESCAPE '~' AND name <> '_sqlx_migrations' \
         ORDER BY name",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut tables = Vec::new();
    for name in names {
        let columns = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
            .bind(&name)
            .fetch_all(pool)
            .await
            .unwrap();
        tables.push((name, columns));
    }
    tables
}

async fn rows(pool: &SqlitePool, tables: &[(String, Vec<String>)]) -> Rows {
    let mut all = Vec::new();
    for (table, columns) in tables {
        let values: Vec<String> = columns.iter().map(|c| format!("quote(\"{c}\")")).collect();
        let sql = format!(
            "SELECT {} AS line FROM \"{table}\" ORDER BY line",
            values.join(" || ', ' || ")
        );
        let lines = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .unwrap();
        all.push((table.clone(), lines));
    }
    all
}

#[tokio::test]
async fn migration_0018_keeps_every_row_and_makes_no_about_page() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blog.db");
    let old = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
    db::MIGRATOR.run_to(17, &old).await.unwrap();
    sqlx::raw_sql(BLOG_AT_0017).execute(&old).await.unwrap();
    let tables = columns(&old).await;
    let before = rows(&old, &tables).await;
    for (table, count) in [
        ("posts", 4),
        ("post_revisions", 4),
        ("html_page_versions", 3),
        ("media", 3),
        ("post_media", 3),
        ("posts_fts", 4),
    ] {
        let (_, lines) = before.iter().find(|(name, _)| name == table).unwrap();
        assert_eq!(lines.len(), count, "{table}");
    }
    old.close().await;

    let db = db::open(&path, &dir.path().join("backups")).await.unwrap();

    assert_eq!(rows(&db.read, &tables).await, before);
    let broken: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pragma_foreign_key_check")
        .fetch_one(&db.read)
        .await
        .unwrap();
    assert_eq!(broken, 0);

    // Every post is still a post, even one whose address is `about`.
    let placements: Vec<String> = sqlx::query_scalar("SELECT DISTINCT placement FROM posts")
        .fetch_all(&db.read)
        .await
        .unwrap();
    assert_eq!(placements, ["post"]);
    assert!(posts::published_about(&db).await.unwrap().is_none());
    let state: (i64, Option<String>, Option<String>) =
        sqlx::query_as("SELECT id, content_changed_at, source_name FROM about_page")
            .fetch_one(&db.read)
            .await
            .unwrap();
    assert_eq!(state, (1, None, None));

    // The public lists and counts.
    let page = posts::list_published(&db, 1, 10).await.unwrap();
    let ids: Vec<i64> = page.items.iter().map(|post| post.id).collect();
    assert_eq!((ids, page.total), (vec![2, 1], 2));
    let found = posts::search_published(&db, "zebra", 1, 10).await.unwrap();
    assert_eq!(found.total, 2);
    let counts = tags::published_with_counts(&db).await.unwrap();
    assert_eq!((counts.len(), counts[0].count), (1, 2));
    let post = posts::published_by_slug(&db, "about").await.unwrap();
    assert_eq!(post.unwrap().body_html, "<p>zebra</p>");

    // The admin's.
    let reader = reader();
    for (filter, expected) in [
        (AdminFilter::All, vec![1, 2, 3]),
        (AdminFilter::Published, vec![1, 2]),
        (AdminFilter::Drafts, vec![3]),
        (AdminFilter::Scheduled, vec![]),
        (AdminFilter::Trash, vec![4]),
    ] {
        let page = posts::list_admin(&db, &reader, filter, AuthorFilter::Any, 1, 50)
            .await
            .unwrap();
        let mut ids: Vec<i64> = page.items.iter().map(|post| post.id).collect();
        ids.sort_unstable();
        assert_eq!(page.total, expected.len() as i64);
        assert_eq!(ids, expected);
    }
    for (kind, expected) in [(Kind::All, 3), (Kind::Used, 2), (Kind::Unused, 1)] {
        let filter = Filter {
            kind,
            q: None,
            page: 1,
        };
        assert_eq!(library::list(&db, &filter).await.unwrap().total, expected);
    }
    let (posts, total) = library::used_by(&db, Some(&reader), 1, 10).await.unwrap();
    assert_eq!((posts.len(), total), (2, 2));
}

/// 0021: the PDF moves from the About page to the portfolio with its
/// button's text, the page stays, and nothing else changes.
#[tokio::test]
async fn migration_0021_moves_the_pdf_to_the_portfolio() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("featherpost.db");
    let old = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true),
    )
    .await
    .unwrap();
    db::MIGRATOR.run_to(17, &old).await.unwrap();
    sqlx::raw_sql(BLOG_AT_0017).execute(&old).await.unwrap();
    db::MIGRATOR.run_to(20, &old).await.unwrap();
    sqlx::raw_sql(
        "UPDATE posts SET placement = 'about', slug = NULL WHERE id = 1; \
         UPDATE about_page SET content_changed_at = '2026-12-01T00:00:00.000Z', \
         source_name = 'me.md', source_content_id = 1, pdf_sha256 = 'ab', pdf_name = 'cv.pdf', \
         pdf_size = 9, pdf_uploaded_at = '2026-12-02T00:00:00.000Z', \
         pdf_checked_at = '2026-12-03T00:00:00.000Z', pdf_label = 'Get it';",
    )
    .execute(&old)
    .await
    .unwrap();
    let posts = "SELECT id || placement || updated_at FROM posts ORDER BY id";
    let before: Vec<String> = sqlx::query_scalar(posts).fetch_all(&old).await.unwrap();
    old.close().await;

    let db = db::open(&path, &dir.path().join("backups")).await.unwrap();
    let after: Vec<String> = sqlx::query_scalar(posts).fetch_all(&db.read).await.unwrap();
    assert_eq!(after, before);
    let about: (String, String, i64) =
        sqlx::query_as("SELECT content_changed_at, source_name, source_content_id FROM about_page")
            .fetch_one(&db.read)
            .await
            .unwrap();
    assert_eq!(
        about,
        ("2026-12-01T00:00:00.000Z".into(), "me.md".into(), 1)
    );
    let row = featherpost::repo::portfolio::get(&db.read).await.unwrap();
    assert_eq!(
        (
            row.pdf_sha256.as_deref(),
            row.pdf_name.as_deref(),
            row.pdf_size
        ),
        (Some("ab"), Some("cv.pdf"), Some(9))
    );
    assert_eq!(
        row.pdf_uploaded_at.as_deref(),
        Some("2026-12-02T00:00:00.000Z")
    );
    assert_eq!(
        row.pdf_checked_at.as_deref(),
        Some("2026-12-03T00:00:00.000Z")
    );
    assert_eq!(row.pdf_label.as_deref(), Some("Get it"));
    assert!(row.pdf_from_about && row.link_to_blog && row.in_blog_menu);
    assert_eq!((row.content_changed_at, row.host), (None, None));
}
