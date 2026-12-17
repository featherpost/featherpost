//! The import service (services::import) against a real database and data
//! folder: sessions, the report, entry changes, added images, confirm into
//! a text or HTML draft, cancel and the sweep.

use std::path::PathBuf;

use serde_json::Value;
use sha2::{Digest, Sha256};

use featherpost::db::{self, Db};
use featherpost::render::i18n::Locale;
use featherpost::repo;
use featherpost::services::import::{
    self, Created, ImportParts, Kind, Outcome, Report, ReportState, Target, UploadFile,
};
use featherpost::services::staging;
use featherpost::services::users::User;
use featherpost::services::{ClearPages, ServiceError, html_posts, posts};

struct NoPages;

impl ClearPages for NoPages {
    fn clear_pages(&self) {}
}

struct Env {
    dir: tempfile::TempDir,
    db: Db,
    user: User,
}

impl Env {
    fn parts(&self) -> ImportParts<'_> {
        ImportParts {
            db: &self.db,
            tmp_dir: self.dir.path().join("tmp"),
            media_dir: self.dir.path().join("media"),
            pages_dir: self.dir.path().join("pages"),
            pages: std::sync::Arc::new(NoPages),
            site_tz: jiff::tz::TimeZone::get("Asia/Ho_Chi_Minh").unwrap(),
        }
    }

    fn tmp(&self) -> PathBuf {
        self.dir.path().join("tmp")
    }

    fn media(&self) -> PathBuf {
        self.dir.path().join("media")
    }

    async fn other_user(&self) -> User {
        let id = repo::users::insert(&self.db.write, "b@example.com", "B", None)
            .await
            .unwrap();
        repo::users::find_by_id(&self.db.read, id)
            .await
            .unwrap()
            .unwrap()
    }
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("tmp")).unwrap();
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
    Env { dir, db, user }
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

/// A zip whose entries are stored, not compressed.
fn stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        w.start_file(*name, opts).unwrap();
        std::io::Write::write_all(&mut w, data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    b
}

/// A JPEG header of `w` × `h`, with an EXIF block holding a GPS IFD
/// pointer when `gps`.
fn jpeg(w: u16, h: u16, gps: bool) -> Vec<u8> {
    let mut b = vec![0xFF, 0xD8];
    // APP1 "Exif\0\0" + little-endian TIFF with one IFD0 entry.
    let mut tiff = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    tiff.extend_from_slice(&1u16.to_le_bytes());
    let tag: u16 = if gps { 0x8825 } else { 0x010F };
    tiff.extend_from_slice(&tag.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes()); // LONG
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&26u32.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&tiff);
    b.extend_from_slice(&[0xFF, 0xE1]);
    b.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
    b.extend_from_slice(&app1);
    b.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1, 0xFF, 0xD9]);
    b
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Do what the web layer does: open a session, write the upload into it,
/// then start the analysis.
async fn upload_as(
    env: &Env,
    actor: &User,
    name: &str,
    bytes: &[u8],
    skipped: &[&str],
) -> Result<String, ServiceError> {
    let parts = env.parts();
    let permit = staging::upload_permit().await;
    let (session, permit) = import::new_session(&parts, actor, permit).await?;
    let path = match session.upload_path(name) {
        Ok(path) => path,
        Err(err) => {
            session.discard().await;
            return Err(err);
        }
    };
    std::fs::write(&path, bytes).unwrap();
    let upload = UploadFile {
        name: name.to_string(),
        path,
        size: bytes.len() as u64,
        sha256: sha(bytes),
    };
    import::start(
        &parts,
        actor,
        permit,
        session,
        upload,
        skipped.iter().map(|s| s.to_string()).collect(),
        Target::Post,
    )
    .await
}

async fn upload(env: &Env, name: &str, bytes: &[u8]) -> Result<String, ServiceError> {
    upload_as(env, &env.user, name, bytes, &[]).await
}

async fn report(env: &Env, id: &str) -> Report {
    match import::report(&env.parts(), &env.user, id).await.unwrap() {
        ReportState::Open(report) => *report,
        ReportState::Confirmed(created) => panic!("already confirmed: {created:?}"),
    }
}

async fn confirm(env: &Env, id: &str, locale: Locale) -> Result<Created, ServiceError> {
    let permit = staging::upload_permit().await;
    import::confirm(&env.parts(), &env.user, permit, id, locale).await
}

fn refusal<T: std::fmt::Debug>(result: Result<T, ServiceError>) -> &'static str {
    match result {
        Err(ServiceError::Refused { key, .. }) => key,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn session_dirs(env: &Env) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(env.tmp())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Every media file on disk, as `aa/<sha>.<ext>`.
fn media_files(env: &Env) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(dirs) = std::fs::read_dir(env.media()) else {
        return out;
    };
    for dir in dirs {
        let dir = dir.unwrap();
        if !dir.file_type().unwrap().is_dir() {
            continue;
        }
        for file in std::fs::read_dir(dir.path()).unwrap() {
            out.push(format!(
                "{}/{}",
                dir.file_name().to_string_lossy(),
                file.unwrap().file_name().to_string_lossy()
            ));
        }
    }
    out.sort();
    out
}

async fn content(env: &Env, post_id: i64) -> Value {
    let edit = posts::get_for_edit(&env.db, &env.user, post_id)
        .await
        .unwrap();
    serde_json::from_str(&edit.revision.content_json).unwrap()
}

/// The top-level blocks of a document as (type, detail) pairs: an image's
/// src, a callout's text, else the first text.
fn blocks(doc: &Value) -> Vec<(String, String)> {
    fn text(node: &Value) -> String {
        if let Some(t) = node.get("text").and_then(Value::as_str) {
            return t.to_string();
        }
        node.get("content")
            .and_then(Value::as_array)
            .map(|c| c.iter().map(text).collect())
            .unwrap_or_default()
    }
    doc["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            let ty = b["type"].as_str().unwrap().to_string();
            let detail = if ty == "image" {
                b["attrs"]["src"].as_str().unwrap().to_string()
            } else {
                text(b)
            };
            (ty, detail)
        })
        .collect()
}

async fn media_rows(env: &Env) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM media")
        .fetch_one(&env.db.read)
        .await
        .unwrap()
}

async fn post_count(env: &Env) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(&env.db.read)
        .await
        .unwrap()
}

const FRONT: &str = "---
title: \"Hello: world\"
slug: hello-imported
tags: [Rust, Notes]
description: A short summary.
date: 2024-03-05 08:30
layout: post
---

# Hello: world

Body text with a [link](https://example.com/a).
";

#[tokio::test]
async fn a_single_markdown_file_becomes_a_text_draft() {
    let env = env().await;
    let id = upload(&env, "hello.md", FRONT.as_bytes()).await.unwrap();
    assert!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));

    let report = report(&env, &id).await;
    assert_eq!(report.kind, Kind::Markdown);
    assert_eq!(report.name, "hello.md");
    assert_eq!(report.entry, "hello.md");
    assert_eq!(report.candidates, ["hello.md"]);
    assert_eq!(report.file_count, 1);
    assert_eq!(report.size_bytes, FRONT.len() as u64);
    assert_eq!(report.title.as_deref(), Some("Hello: world"));
    assert!(!report.several_entries);
    assert_eq!(report.links_external, ["https://example.com/a"]);
    assert!(report.front.used.contains(&"title".to_string()));
    assert!(report.front.ignored.contains(&"layout".to_string()));
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let created = confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(created.kind, Kind::Markdown);
    let edit = posts::get_for_edit(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    assert_eq!(edit.post.status, "draft");
    assert_eq!(edit.post.kind, "text");
    assert_eq!(edit.post.title, "Hello: world");
    assert_eq!(edit.post.slug.as_deref(), Some("hello-imported"));
    assert_eq!(edit.post.summary, "A short summary.");
    // 08:30 in Ho Chi Minh City (UTC+7).
    assert_eq!(
        edit.post.published_at.as_deref(),
        Some("2024-03-05T01:30:00.000Z")
    );
    let mut tags: Vec<&str> = edit.tags.iter().map(|t| t.name.as_str()).collect();
    tags.sort();
    assert_eq!(tags, ["Notes", "Rust"]);
    // The h1 was the title: it is not in the body.
    assert_eq!(
        blocks(&content(&env, created.post_id).await),
        [(
            "paragraph".to_string(),
            "Body text with a link.".to_string()
        )]
    );
    let source: Option<String> =
        sqlx::query_scalar("SELECT import_source FROM post_revisions WHERE post_id = ?")
            .bind(created.post_id)
            .fetch_one(&env.db.read)
            .await
            .unwrap();
    assert_eq!(source.as_deref(), Some("hello.md:hello.md"));
    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE action = 'post.created' AND target = ?",
    )
    .bind(format!("post:{}", created.post_id))
    .fetch_one(&env.db.read)
    .await
    .unwrap();
    let detail: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(detail["kind"], "text");
    assert_eq!(detail["import"]["name"], "hello.md");
    assert_eq!(detail["import"]["entry"], "hello.md");
    assert_eq!(detail["import"]["sha256"], sha(FRONT.as_bytes()));
    assert_eq!(detail["import"]["images_stored"], 0);

    // Only the marker is left in the session folder.
    let dir = env.tmp().join(format!("import-{id}"));
    let left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["meta.json"]);
}

#[tokio::test]
async fn a_future_or_unreadable_date_is_ignored_with_a_warning() {
    let env = env().await;
    let md = "---\ntitle: Later\ndate: 2999-01-01\n---\nText\n";
    let id = upload(&env, "later.md", md.as_bytes()).await.unwrap();
    assert_eq!(
        report(&env, &id).await.warnings,
        ["import.warn_date_future"]
    );
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    let post = posts::get(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    assert_eq!(post.published_at, None);
    assert_eq!(post.slug.as_deref(), Some("later"));

    let md = "---\ntitle: Odd\ndate: last tuesday\n---\nText\n";
    let id = upload(&env, "odd.md", md.as_bytes()).await.unwrap();
    assert_eq!(
        report(&env, &id).await.warnings,
        ["import.warn_date_invalid"]
    );
    // RFC 3339 is read as written.
    let md = "+++\ntitle = \"Toml\"\ndate = 2020-01-02T03:04:05Z\n+++\nText\n";
    let id = upload(&env, "toml.md", md.as_bytes()).await.unwrap();
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    let post = posts::get(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    assert_eq!(
        post.published_at.as_deref(),
        Some("2020-01-02T03:04:05.000Z")
    );
}

#[tokio::test]
async fn front_matter_slug_that_is_taken_or_invalid_falls_back() {
    let env = env().await;
    let first = upload(&env, "a.md", b"---\ntitle: One\nslug: same\n---\nx\n")
        .await
        .unwrap();
    confirm(&env, &first, Locale::En).await.unwrap();
    let second = upload(&env, "b.md", b"---\ntitle: Two\nslug: same\n---\nx\n")
        .await
        .unwrap();
    assert_eq!(
        report(&env, &second).await.warnings,
        ["import.warn_slug_taken"]
    );
    let created = confirm(&env, &second, Locale::En).await.unwrap();
    let post = posts::get(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    assert_eq!(post.slug.as_deref(), Some("two"));

    let third = upload(
        &env,
        "c.md",
        b"---\ntitle: Three\nslug: Not A Slug\n---\nx\n",
    )
    .await
    .unwrap();
    assert_eq!(
        report(&env, &third).await.warnings,
        ["import.warn_slug_invalid"]
    );
}

#[tokio::test]
async fn the_title_falls_back_to_the_file_name_and_is_cut() {
    let env = env().await;
    let id = upload(&env, "My notes.markdown", b"Just text.\n")
        .await
        .unwrap();
    assert_eq!(report(&env, &id).await.title.as_deref(), Some("My notes"));

    let long = format!("# {}\n\ntext\n", "é".repeat(250));
    let id = upload(&env, "long.md", long.as_bytes()).await.unwrap();
    let report = report(&env, &id).await;
    assert_eq!(report.title.as_ref().unwrap().chars().count(), 200);
    assert_eq!(report.warnings, ["import.warn_title_cut"]);
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    let post = posts::get(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    assert_eq!(post.title.chars().count(), 200);
}

const BUNDLE_MD: &str = "# Trip

Intro.

![A](./img/a.png)

![Out](../x.png)

![B](pics/b.png)

![Gone](missing.png)

![Remote](https://cdn.example/r.png)

![Logo](logo.svg)

![Fake](fake.png)

![Data](data:image/png;base64,AAAA)

![Again](img/a.png)

End.
";

fn bundle() -> Vec<u8> {
    zip_of(&[
        ("post.md", BUNDLE_MD.as_bytes()),
        ("img/a.png", &png(10, 20)),
        ("Pics/B.PNG", &png(30, 40)),
        ("logo.svg", b"<svg/>"),
        ("fake.png", b"not a png at all"),
        ("notes.txt", b"hello"),
    ])
}

#[tokio::test]
async fn a_markdown_bundle_is_reported_row_by_row() {
    let env = env().await;
    let id = upload_as(
        &env,
        &env.user,
        "trip.zip",
        &bundle(),
        &["video.mov", "notes.txt"],
    )
    .await
    .unwrap();
    let report = report(&env, &id).await;
    assert_eq!(report.kind, Kind::Markdown);
    assert_eq!(report.entry, "post.md");
    assert_eq!(report.file_count, 6);
    assert_eq!(report.title.as_deref(), Some("Trip"));
    let rows: Vec<(&str, Option<&str>, Outcome)> = report
        .images
        .iter()
        .map(|r| (r.reference.as_str(), r.found.as_deref(), r.outcome))
        .collect();
    assert_eq!(
        rows,
        [
            ("./img/a.png", Some("img/a.png"), Outcome::Stored),
            ("../x.png", None, Outcome::UnsupportedSource),
            ("pics/b.png", Some("Pics/B.PNG"), Outcome::Case),
            ("missing.png", None, Outcome::Missing),
            ("https://cdn.example/r.png", None, Outcome::External),
            ("logo.svg", None, Outcome::UnsupportedType),
            ("fake.png", Some("fake.png"), Outcome::Invalid),
            (
                "data:image/png;base64,AAAA",
                None,
                Outcome::UnsupportedSource
            ),
            ("img/a.png", Some("img/a.png"), Outcome::Stored),
        ]
    );
    let counts = report.counts();
    assert_eq!(
        (
            counts.found,
            counts.missing,
            counts.external,
            counts.skipped
        ),
        (3, 5, 1, 3)
    );
    // Server and client skipped files, sorted, without duplicates.
    assert_eq!(report.skipped, ["logo.svg", "notes.txt", "video.mov"]);
    assert!(report.other_markdown.is_empty());
    // Nothing is stored before the confirm.
    assert!(media_files(&env).is_empty());

    // The report is JSON for the screens.
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["kind"], "markdown");
    assert_eq!(json["images"][2]["outcome"], "case");
    assert_eq!(json["counts"]["missing"], 5);
}

#[tokio::test]
async fn import_analysis_and_confirm_wait_for_the_image_work_slot() {
    use std::time::Duration;
    let env = env().await;
    // The media job holds the slot: the analysis (which reads and cleans
    // each image) waits, then goes on.
    let held = staging::image_work_permit().await;
    let zip = bundle();
    let started = upload(&env, "trip.zip", &zip);
    tokio::pin!(started);
    assert!(
        tokio::time::timeout(Duration::from_millis(400), &mut started)
            .await
            .is_err(),
        "the analysis ran during image work"
    );
    drop(held);
    let id = started.await.unwrap();

    // The same for confirm: it waits, then stores the images.
    let held = staging::image_work_permit().await;
    let confirmed = confirm(&env, &id, Locale::En);
    tokio::pin!(confirmed);
    assert!(
        tokio::time::timeout(Duration::from_millis(400), &mut confirmed)
            .await
            .is_err(),
        "the confirm stored images during image work"
    );
    assert!(media_files(&env).is_empty());
    drop(held);
    let created = confirmed.await.unwrap();
    assert_eq!(created.images_stored, 2);
    assert_eq!(media_files(&env).len(), 2);
}

#[tokio::test]
async fn confirming_a_bundle_stores_the_images_in_place() {
    let env = env().await;
    let id = upload(&env, "trip.zip", &bundle()).await.unwrap();
    let created = confirm(&env, &id, Locale::Vi).await.unwrap();
    assert_eq!(created.images_stored, 2);
    assert_eq!(created.images_missing, 5);

    let a = format!("{}.png", sha(&png(10, 20)));
    let b = format!("{}.png", sha(&png(30, 40)));
    let url = |name: &str| format!("/media/{}/{name}", &name[..2]);
    let blocks = blocks(&content(&env, created.post_id).await);
    let callout = |reference: &str| ("callout".to_string(), format!("Thiếu ảnh: {reference}"));
    assert_eq!(
        blocks,
        [
            ("paragraph".to_string(), "Intro.".to_string()),
            ("image".to_string(), url(&a)),
            callout("../x.png"),
            ("image".to_string(), url(&b)),
            callout("missing.png"),
            ("image".to_string(), "https://cdn.example/r.png".to_string()),
            callout("logo.svg"),
            callout("fake.png"),
            callout("data:image/png;base64,AAAA"),
            ("image".to_string(), url(&a)),
            ("paragraph".to_string(), "End.".to_string()),
        ]
    );
    let mut expect = vec![format!("{}/{a}", &a[..2]), format!("{}/{b}", &b[..2])];
    expect.sort();
    assert_eq!(media_files(&env), expect);
    assert_eq!(media_rows(&env).await, 2);
    let refs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM post_media WHERE post_id = ?")
        .bind(created.post_id)
        .fetch_one(&env.db.read)
        .await
        .unwrap();
    assert_eq!(refs, 2);
    let name: String = sqlx::query_scalar("SELECT original_name FROM media WHERE sha256 = ?")
        .bind(&b[..64])
        .fetch_one(&env.db.read)
        .await
        .unwrap();
    assert_eq!(name, "B.PNG");
    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE action = 'post.created' AND target = ?",
    )
    .bind(format!("post:{}", created.post_id))
    .fetch_one(&env.db.read)
    .await
    .unwrap();
    let detail: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(detail["import"]["images_stored"], 2);
    assert_eq!(detail["import"]["images_missing"], 5);
    assert_eq!(detail["import"]["images_external"], 1);
}

#[tokio::test]
async fn missing_image_boxes_use_the_admins_language() {
    let env = env().await;
    let id = upload(&env, "m.md", b"![x](gone.png)\n").await.unwrap();
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(
        blocks(&content(&env, created.post_id).await),
        [("callout".to_string(), "Missing image: gone.png".to_string())]
    );
}

#[tokio::test]
async fn the_same_image_is_one_media_row_across_imports() {
    let env = env().await;
    let one = zip_of(&[
        ("p.md", b"![](a.png)\n\n![](b.png)\n"),
        ("a.png", &png(5, 5)),
        ("b.png", &png(5, 5)),
    ]);
    let id = upload(&env, "one.zip", &one).await.unwrap();
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(created.images_stored, 1);
    assert_eq!(media_rows(&env).await, 1);
    let first_id: i64 = sqlx::query_scalar("SELECT id FROM media")
        .fetch_one(&env.db.read)
        .await
        .unwrap();

    let two = zip_of(&[("q.md", b"![](c.png)\n"), ("c.png", &png(5, 5))]);
    let id = upload(&env, "two.zip", &two).await.unwrap();
    let second = confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(media_rows(&env).await, 1);
    let used: Vec<i64> = sqlx::query_scalar("SELECT media_id FROM post_media WHERE post_id = ?")
        .bind(second.post_id)
        .fetch_all(&env.db.read)
        .await
        .unwrap();
    assert_eq!(used, [first_id]);
    assert_eq!(media_files(&env).len(), 1);
}

#[tokio::test]
async fn several_markdown_files_pick_an_entry_that_can_be_changed() {
    let env = env().await;
    // README.md wins at the root; others are listed.
    let zip = zip_of(&[
        ("README.md", b"# Readme\n"),
        ("b.md", b"# B\n"),
        ("docs/c.md", b"# C\n"),
    ]);
    let id = upload(&env, "s.zip", &zip).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.entry, "README.md");
    assert!(!r.several_entries);
    assert_eq!(r.candidates, ["README.md", "b.md", "docs/c.md"]);
    assert_eq!(r.other_markdown, ["b.md", "docs/c.md"]);

    // No index or readme, several at the root: the first, flagged.
    let zip = zip_of(&[("z.md", b"# Z\n"), ("a.md", b"# A\n"), ("x/y.md", b"y")]);
    let id = upload(&env, "s.zip", &zip).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.entry, "a.md");
    assert!(r.several_entries);
    assert!(
        r.warnings
            .contains(&"import.warn_several_entries".to_string())
    );

    // The only root file wins over nested ones.
    let zip = zip_of(&[("only.md", b"# O\n"), ("sub/n.md", b"n")]);
    let id2 = upload(&env, "s.zip", &zip).await.unwrap();
    assert_eq!(report(&env, &id2).await.entry, "only.md");

    // Switch the entry of the first session.
    let permit = staging::upload_permit().await;
    import::set_entry(&env.parts(), &env.user, permit, &id, "z.md")
        .await
        .unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.entry, "z.md");
    assert_eq!(r.title.as_deref(), Some("Z"));
    assert!(!r.several_entries);
    assert_eq!(r.other_markdown, ["a.md", "x/y.md"]);

    // Not a candidate.
    let permit = staging::upload_permit().await;
    let err = import::set_entry(&env.parts(), &env.user, permit, &id, "nope.md").await;
    assert!(
        matches!(err, Err(ServiceError::InvalidInput("error.import_entry"))),
        "{err:?}"
    );
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    let post = posts::get(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    assert_eq!(post.title, "Z");
}

#[tokio::test]
async fn every_entry_candidate_is_listed_for_the_select() {
    let env = env().await;
    // More Markdown files than a report list holds: the entry select still
    // offers each one `set_entry` accepts.
    let names: Vec<String> = (0..600).map(|i| format!("p{i:03}.md")).collect();
    let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    let id = upload(&env, "many.zip", &zip_of(&files)).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.candidates, names);
}

#[tokio::test]
async fn an_html_bundle_becomes_an_html_post() {
    let env = env().await;
    let page = b"<html><head><title>Page</title><link href=\"css/a.css\" rel=stylesheet>\
        <script src=\"https://cdn.example/x.js\"></script></head>\
        <body><img src=\"img/gone.png\"><a href=\"other.html\">o</a></body></html>";
    let zip = zip_of(&[
        ("index.html", page),
        ("README.md", b"# Readme"),
        ("css/a.css", b"p{}"),
    ]);
    let id = upload(&env, "site.zip", &zip).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.kind, Kind::Html);
    assert_eq!(r.entry, "index.html");
    assert_eq!(r.candidates, ["README.md", "index.html"]);
    assert_eq!(r.title.as_deref(), Some("Page"));
    assert_eq!(r.skipped, ["README.md"]);
    let html = r.html.as_ref().unwrap();
    assert_eq!(html.title.as_deref(), Some("Page"));
    assert_eq!(html.missing_local, ["img/gone.png", "other.html"]);
    assert_eq!(html.external, ["https://cdn.example/x.js"]);
    assert!(r.images.is_empty());

    let created = confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(created.kind, Kind::Html);
    let post = html_posts::get(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    assert_eq!(post.post.kind, "html");
    assert_eq!(post.post.status, "draft");
    assert_eq!(post.post.title, "Page");
    assert_eq!(post.versions.len(), 1);
    assert_eq!(post.versions[0].entry, "index.html");
    assert!(
        env.dir
            .path()
            .join(format!("pages/{}/v1/css/a.css", created.post_id))
            .exists()
    );
    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE action = 'post.created' AND target = ?",
    )
    .bind(format!("post:{}", created.post_id))
    .fetch_one(&env.db.read)
    .await
    .unwrap();
    let detail: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(detail["kind"], "html");
    assert_eq!(detail["version"], 1);
    assert_eq!(detail["import"]["name"], "site.zip");
    assert_eq!(detail["import"]["entry"], "index.html");
    assert_eq!(detail["import"]["sha256"], sha(&zip));

    // Switching to the Markdown file turns the session into Markdown.
    let id = upload(&env, "site.zip", &zip).await.unwrap();
    let permit = staging::upload_permit().await;
    import::set_entry(&env.parts(), &env.user, permit, &id, "README.md")
        .await
        .unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.kind, Kind::Markdown);
    assert_eq!(r.title.as_deref(), Some("Readme"));
    assert!(r.html.is_none());
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(created.kind, Kind::Markdown);
}

#[tokio::test]
async fn an_html_bundle_with_two_root_pages_needs_an_entry_choice() {
    let env = env().await;
    let zip = zip_of(&[
        ("b.html", b"<title>B</title>b"),
        ("a.html", b"<title>A</title>a"),
    ]);
    let id = upload(&env, "two.zip", &zip).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.kind, Kind::Html);
    assert_eq!(r.entry, "a.html");
    assert!(r.several_entries);
    let permit = staging::upload_permit().await;
    import::set_entry(&env.parts(), &env.user, permit, &id, "b.html")
        .await
        .unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.entry, "b.html");
    assert_eq!(r.title.as_deref(), Some("B"));
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    let post = html_posts::get(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    assert_eq!(post.versions[0].entry, "b.html");
    assert_eq!(post.post.title, "B");
}

#[tokio::test]
async fn a_single_html_file_is_an_html_post() {
    let env = env().await;
    let id = upload(&env, "page.HTM", b"<title>Solo</title><p>x</p>")
        .await
        .unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.kind, Kind::Html);
    assert_eq!(r.entry, "index.html");
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    let post = html_posts::get(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    assert_eq!(post.post.title, "Solo");
}

#[tokio::test]
async fn added_images_fill_missing_references() {
    let env = env().await;
    let zip = zip_of(&[(
        "post.md",
        b"![](img/one.png)\n\n![](img/two.png)\n\n![[three.png]]\n",
    )]);
    let id = upload(&env, "p.zip", &zip).await.unwrap();
    assert_eq!(report(&env, &id).await.counts().missing, 3);

    // One image as a file (any case), then two in a zip with an unused one.
    let add = |name: &'static str, bytes: Vec<u8>| {
        let env = &env;
        let id = id.clone();
        async move {
            let parts = env.parts();
            let permit = staging::upload_permit().await;
            let path = import::added_upload_path(&parts, &env.user, &id, name)
                .await
                .unwrap();
            std::fs::write(&path, &bytes).unwrap();
            let upload = UploadFile {
                name: name.to_string(),
                path,
                size: bytes.len() as u64,
                sha256: sha(&bytes),
            };
            import::add_files(&parts, &env.user, permit, &id, upload).await
        }
    };
    add("ONE.png", png(1, 1)).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.images[0].outcome, Outcome::Stored);
    assert_eq!(r.images[0].found.as_deref(), Some("img/one.png"));
    assert_eq!(r.counts().missing, 2);
    assert!(r.unused_added.is_empty());

    let images = zip_of(&[
        ("x/two.png", &png(2, 2)),
        ("three.png", &png(3, 3)),
        ("extra.png", &png(4, 4)),
        ("readme.txt", b"t"),
    ]);
    add("more.zip", images).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.counts().found, 3);
    assert_eq!(r.counts().missing, 0);
    assert_eq!(r.images[2].found.as_deref(), Some("three.png"));
    assert_eq!(r.unused_added, ["extra.png", "readme.txt"]);

    // A missing image below what is a file in the upload cannot be placed.
    let zip = zip_of(&[("p.md", b"![](p.md/x.png)\n")]);
    let other = upload(&env, "q.zip", &zip).await.unwrap();
    let parts = env.parts();
    let path = import::added_upload_path(&parts, &env.user, &other, "x.png")
        .await
        .unwrap();
    std::fs::write(&path, png(1, 1)).unwrap();
    let upload = UploadFile {
        name: "x.png".into(),
        path,
        size: 0,
        sha256: String::new(),
    };
    let permit = staging::upload_permit().await;
    import::add_files(&parts, &env.user, permit, &other, upload)
        .await
        .unwrap();
    let r = report(&env, &other).await;
    assert_eq!(r.unused_added, ["x.png"]);
    assert_eq!(r.counts().missing, 1);

    // Not an image or zip.
    let err = import::added_upload_path(&parts, &env.user, &id, "x.md").await;
    assert_eq!(refusal(err), "error.import_add_type");

    let created = confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(created.images_stored, 3);
    assert_eq!(created.images_missing, 0);
}

#[tokio::test]
async fn an_image_that_failed_its_check_can_be_replaced() {
    let env = env().await;
    let zip = zip_of(&[
        ("post.md", b"![](img/bad.png)\n\n![](good.png)\n"),
        ("img/bad.png", b"not a png"),
        ("good.png", &png(2, 2)),
    ]);
    let id = upload(&env, "p.zip", &zip).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.images[0].outcome, Outcome::Invalid);
    assert_eq!(r.images[1].outcome, Outcome::Stored);

    let add = async |name: &str, bytes: Vec<u8>| {
        let parts = env.parts();
        let permit = staging::upload_permit().await;
        let path = import::added_upload_path(&parts, &env.user, &id, name)
            .await
            .unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let upload = UploadFile {
            name: name.to_string(),
            path,
            size: bytes.len() as u64,
            sha256: sha(&bytes),
        };
        import::add_files(&parts, &env.user, permit, &id, upload).await
    };
    // A file that passed its check is not replaced.
    add("good.png", png(5, 5)).await.unwrap();
    assert_eq!(report(&env, &id).await.unused_added, ["good.png"]);
    // The one that failed is.
    add("BAD.png", png(3, 3)).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.images[0].outcome, Outcome::Stored);
    assert_eq!(r.images[0].found.as_deref(), Some("img/bad.png"));
    assert!(r.unused_added.is_empty(), "{:?}", r.unused_added);
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(created.images_stored, 2);
}

#[tokio::test]
async fn adding_images_to_an_html_session_is_refused() {
    let env = env().await;
    let id = upload(&env, "p.html", b"<p>x</p>").await.unwrap();
    let err = import::added_upload_path(&env.parts(), &env.user, &id, "a.png").await;
    assert!(
        matches!(err, Err(ServiceError::Conflict("wrong_kind"))),
        "{err:?}"
    );
}

#[tokio::test]
async fn confirm_is_idempotent() {
    let env = env().await;
    let id = upload(&env, "a.md", b"# A\n").await.unwrap();
    let first = confirm(&env, &id, Locale::En).await.unwrap();
    let again = confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(post_count(&env).await, 1);
    match import::report(&env.parts(), &env.user, &id).await.unwrap() {
        ReportState::Confirmed(created) => assert_eq!(created, first),
        ReportState::Open(_) => panic!("still open"),
    }
    // A confirmed session is no longer listed as unfinished.
    assert!(
        import::open_sessions(&env.parts(), &env.user)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn cancel_removes_the_session() {
    let env = env().await;
    let id = upload(&env, "a.md", b"# A\n").await.unwrap();
    let open = import::open_sessions(&env.parts(), &env.user)
        .await
        .unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, id);
    assert_eq!(open[0].name, "a.md");
    import::cancel(&env.parts(), &env.user, &id).await.unwrap();
    assert!(session_dirs(&env).is_empty());
    assert!(matches!(
        import::report(&env.parts(), &env.user, &id).await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn another_users_or_a_malformed_session_is_not_found() {
    let env = env().await;
    let id = upload(&env, "a.md", b"# A\n").await.unwrap();
    let other = env.other_user().await;
    let parts = env.parts();
    assert!(matches!(
        import::report(&parts, &other, &id).await,
        Err(ServiceError::NotFound)
    ));
    let permit = staging::upload_permit().await;
    assert!(matches!(
        import::confirm(&parts, &other, permit, &id, Locale::En).await,
        Err(ServiceError::NotFound)
    ));
    let permit = staging::upload_permit().await;
    assert!(matches!(
        import::set_entry(&parts, &other, permit, &id, "a.md").await,
        Err(ServiceError::NotFound)
    ));
    assert!(matches!(
        import::cancel(&parts, &other, &id).await,
        Err(ServiceError::NotFound)
    ));
    assert!(
        import::open_sessions(&parts, &other)
            .await
            .unwrap()
            .is_empty()
    );
    for bad in [
        "",
        "../x",
        &id.to_uppercase(),
        &id[..31],
        "0123456789abcdef0123456789abcdeg",
    ] {
        assert!(
            matches!(
                import::report(&parts, &env.user, bad).await,
                Err(ServiceError::NotFound)
            ),
            "{bad}"
        );
    }
    // The owner still sees it.
    report(&env, &id).await;
}

#[tokio::test]
async fn expired_sessions_are_swept() {
    let env = env().await;
    let id = upload(&env, "a.md", b"# A\n").await.unwrap();
    // A folder without a readable meta.json goes by its age.
    std::fs::create_dir_all(env.tmp().join("import-0123456789abcdef0123456789abcdef")).unwrap();
    // Other folders are not the sweep's.
    std::fs::create_dir_all(env.tmp().join("keep-me")).unwrap();
    let now = jiff::Timestamp::now();
    assert_eq!(import::sweep(&env.tmp(), now).await, 0);
    report(&env, &id).await;
    let later = now + jiff::SignedDuration::from_hours(25);
    assert_eq!(import::sweep(&env.tmp(), later).await, 2);
    assert_eq!(session_dirs(&env), ["keep-me"]);
    assert!(matches!(
        import::report(&env.parts(), &env.user, &id).await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn a_fourth_session_deletes_the_oldest() {
    let env = env().await;
    let mut ids = Vec::new();
    for n in 0..4 {
        ids.push(upload(&env, &format!("{n}.md"), b"# x\n").await.unwrap());
    }
    assert!(matches!(
        import::report(&env.parts(), &env.user, &ids[0]).await,
        Err(ServiceError::NotFound)
    ));
    let open = import::open_sessions(&env.parts(), &env.user)
        .await
        .unwrap();
    let mut listed: Vec<String> = open.into_iter().map(|s| s.id).collect();
    listed.sort();
    let mut expect = ids[1..].to_vec();
    expect.sort();
    assert_eq!(listed, expect);
    // Another user's sessions do not count.
    let other = env.other_user().await;
    upload_as(&env, &other, "o.md", b"# o\n", &[])
        .await
        .unwrap();
    assert_eq!(
        import::open_sessions(&env.parts(), &env.user)
            .await
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn a_failed_confirm_leaves_no_new_file_and_no_post() {
    let env = env().await;
    // An image already in the store from an earlier import.
    let old = zip_of(&[("o.md", b"![](a.png)\n"), ("a.png", &png(7, 7))]);
    let id = upload(&env, "old.zip", &old).await.unwrap();
    confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(media_files(&env).len(), 1);
    let posts_before = post_count(&env).await;

    let zip = zip_of(&[
        ("n.md", b"![](a.png)\n\n![](b.png)\n"),
        ("a.png", &png(7, 7)),
        ("b.png", &png(8, 8)),
    ]);
    let id = upload(&env, "new.zip", &zip).await.unwrap();
    // The audit insert, the last step before the commit, fails.
    sqlx::query(
        "CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log \
         BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .execute(&env.db.write)
    .await
    .unwrap();
    let err = confirm(&env, &id, Locale::En).await;
    assert!(matches!(err, Err(ServiceError::Internal(_))), "{err:?}");
    // The earlier file stays, the new one is gone; no post, one media row.
    assert_eq!(media_files(&env).len(), 1);
    assert_eq!(post_count(&env).await, posts_before);
    assert_eq!(media_rows(&env).await, 1);
    // The session is still open and can be confirmed once fixed.
    sqlx::query("DROP TRIGGER fail_audit")
        .execute(&env.db.write)
        .await
        .unwrap();
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    assert_eq!(created.images_stored, 2);
    assert_eq!(media_files(&env).len(), 2);
}

#[tokio::test]
async fn more_than_500_images_are_refused() {
    let env = env().await;
    let mut md = String::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for n in 0..501u32 {
        md.push_str(&format!("![](i{n}.png)\n\n"));
        files.push((format!("i{n}.png"), png(n + 1, 1)));
    }
    let mut entries: Vec<(&str, &[u8])> = vec![("p.md", md.as_bytes())];
    entries.extend(files.iter().map(|(n, b)| (n.as_str(), b.as_slice())));
    let zip = zip_of(&entries);
    assert_eq!(
        refusal(upload(&env, "many.zip", &zip).await),
        "error.import_too_many_images"
    );
    assert!(session_dirs(&env).is_empty());
}

#[tokio::test]
async fn refused_uploads_keep_no_session() {
    let env = env().await;
    assert_eq!(
        refusal(upload(&env, "a.docx", b"PK").await),
        "error.import_type"
    );
    assert_eq!(
        refusal(upload(&env, "a.png", &png(1, 1)).await),
        "error.import_type"
    );
    let zip = zip_of(&[("a.txt", b"x"), ("b.png", &png(1, 1))]);
    assert_eq!(
        refusal(upload(&env, "a.zip", &zip).await),
        "error.import_no_entry"
    );
    assert_eq!(
        refusal(upload(&env, "a.zip", b"nope").await),
        "error.zip_not_zip"
    );
    let big = vec![b'a'; import::MD_FILE_MAX + 1];
    assert_eq!(
        refusal(upload(&env, "a.md", &big).await),
        "error.import_md_too_large"
    );
    let zip = stored_zip(&[("a.md", &big)]);
    assert_eq!(
        refusal(upload(&env, "a.zip", &zip).await),
        "error.import_md_too_large"
    );
    assert!(session_dirs(&env).is_empty());
}

#[tokio::test]
async fn jpegs_with_a_gps_location_are_listed_without_a_warning() {
    let env = env().await;
    let zip = zip_of(&[
        ("p.md", b"![](here.jpg)\n\n![](plain.jpeg)\n"),
        ("here.jpg", &jpeg(4, 3, true)),
        ("plain.jpeg", &jpeg(4, 3, false)),
    ]);
    let id = upload(&env, "g.zip", &zip).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.images[0].outcome, Outcome::Stored);
    assert_eq!(r.images[1].outcome, Outcome::Stored);
    assert_eq!(r.gps, ["here.jpg"]);
    // The location is removed when stored: an info, not a warning.
    assert!(r.warnings.is_empty());

    let zip = zip_of(&[
        ("p.md", b"![](plain.jpg)\n"),
        ("plain.jpg", &jpeg(4, 3, false)),
    ]);
    let id = upload(&env, "g.zip", &zip).await.unwrap();
    let r = report(&env, &id).await;
    assert!(r.gps.is_empty());
    assert!(r.warnings.is_empty());
}

#[tokio::test]
async fn every_message_key_has_both_languages() {
    use featherpost::render::i18n::translate;
    assert!(import::MESSAGE_KEYS.contains(&"import.warn_tag_cut"));
    for key in import::MESSAGE_KEYS {
        for locale in [Locale::En, Locale::Vi] {
            assert!(translate(locale, key).is_some(), "{key} {locale:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_confirms_of_one_session_make_one_post() {
    for kind in ["md", "html"] {
        let env = env().await;
        let id = if kind == "md" {
            let zip = zip_of(&[("p.md", b"# P\n\n![](a.png)\n"), ("a.png", &png(9, 9))]);
            upload(&env, "p.zip", &zip).await.unwrap()
        } else {
            upload(&env, "p.html", b"<title>P</title>").await.unwrap()
        };
        let (a, b) = tokio::join!(
            confirm(&env, &id, Locale::En),
            confirm(&env, &id, Locale::En)
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a, b, "{kind}");
        assert_eq!(post_count(&env).await, 1, "{kind}");
    }
}

#[tokio::test]
async fn a_file_equal_to_another_but_for_case_is_no_entry_choice() {
    let env = env().await;
    let zip = zip_of(&[
        ("a.md", b"# Lower\n"),
        ("A.md", b"# Upper\n"),
        ("index.html", b"<title>I</title>"),
    ]);
    let id = upload(&env, "c.zip", &zip).await.unwrap();
    let r = report(&env, &id).await;
    assert_eq!(r.candidates, ["a.md", "index.html"]);
    let permit = staging::upload_permit().await;
    let err = import::set_entry(&env.parts(), &env.user, permit, &id, "A.md").await;
    assert!(
        matches!(err, Err(ServiceError::InvalidInput("error.import_entry"))),
        "{err:?}"
    );
    let permit = staging::upload_permit().await;
    import::set_entry(&env.parts(), &env.user, permit, &id, "a.md")
        .await
        .unwrap();
    assert_eq!(report(&env, &id).await.title.as_deref(), Some("Lower"));
}

#[tokio::test]
async fn long_tags_are_cut_with_a_warning_and_the_date_survives_publishing() {
    let env = env().await;
    let long = "t".repeat(60);
    let md = format!("---\ntitle: Old\ndate: 2020-05-06\ntags: [short, {long}]\n---\nText\n");
    let id = upload(&env, "old.md", md.as_bytes()).await.unwrap();
    assert_eq!(report(&env, &id).await.warnings, ["import.warn_tag_cut"]);
    let created = confirm(&env, &id, Locale::En).await.unwrap();
    let edit = posts::get_for_edit(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    let mut tags: Vec<usize> = edit.tags.iter().map(|t| t.name.chars().count()).collect();
    tags.sort();
    assert_eq!(tags, [5, 50]);
    let before = edit.post.published_at.clone();
    assert_eq!(before.as_deref(), Some("2020-05-05T17:00:00.000Z"));
    posts::publish(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    let post = posts::get(&env.db, &env.user, created.post_id)
        .await
        .unwrap();
    assert_eq!(post.status, "published");
    assert_eq!(post.published_at, before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_waits_for_the_upload_slot() {
    let env = env().await;
    let id = upload(&env, "a.md", b"# A\n").await.unwrap();
    let busy = staging::upload_permit().await;
    let cancel = {
        let (db, user, dir) = (
            env.db.clone(),
            env.user.clone(),
            env.dir.path().to_path_buf(),
        );
        let id = id.clone();
        tokio::spawn(async move {
            let parts = ImportParts {
                db: &db,
                tmp_dir: dir.join("tmp"),
                media_dir: dir.join("media"),
                pages_dir: dir.join("pages"),
                pages: std::sync::Arc::new(NoPages),
                site_tz: jiff::tz::TimeZone::UTC,
            };
            import::cancel(&parts, &user, &id).await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!cancel.is_finished(), "cancel did not wait for the slot");
    assert_eq!(session_dirs(&env).len(), 1);
    drop(busy);
    cancel.await.unwrap().unwrap();
    assert!(session_dirs(&env).is_empty());
}
