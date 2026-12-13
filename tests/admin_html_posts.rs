//! The admin screens of HTML posts: create by upload, the HTML post page
//! (details, display mode, status actions, preview, versions), the posts
//! list, the editor redirect and the trash / purge flow.

mod common;

use axum::http::StatusCode;
use common::*;
use featherpost::repo;
use featherpost::services::html_posts::{self, HTML_FILE_MAX, HTML_ZIP_MAX};
use featherpost::services::posts::{self, Draft};
use featherpost::services::staging;
use featherpost::services::users::User;

const HOST: &str = "localhost";

fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    zip_of(
        &files
            .iter()
            .map(|(name, data)| (name.to_string(), data.to_vec()))
            .collect::<Vec<_>>(),
    )
}

/// A zip whose files are stored without compression.
fn stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        w.start_file(*name, opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// A bundle with a page, a stylesheet and two files of refused types.
fn bundle() -> Vec<u8> {
    zip(&[
        (
            "index.html",
            b"<html><head><title>Coffee map</title></head><body><p>Zebracorn beans</p></body></html>",
        ),
        ("css/site.css", b"p { color: red }"),
        ("tools/setup.exe", b"MZ"),
        ("notes.docx", b"PK"),
    ])
}

async fn admin(app: &TestApp) -> User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn page(app: &TestApp, cookie: &str, path: &str) -> Reply {
    get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await
}

async fn post(app: &TestApp, cookie: &str, path: &str, body: &str) -> Reply {
    post_form_from(app, HOST, path, cookie, body, &[], None).await
}

async fn upload(app: &TestApp, cookie: &str, path: &str, name: &str, bytes: &[u8]) -> Reply {
    post_multipart(app, HOST, path, cookie, Some(CSRF), name, bytes).await
}

fn location(reply: &Reply) -> &str {
    reply
        .1
        .get("location")
        .map(String::as_str)
        .unwrap_or_else(|| panic!("no location: {} {}", reply.0, reply.2))
}

/// Upload `bundle()` as a new HTML post; returns its id.
async fn create(app: &TestApp, cookie: &str) -> i64 {
    let reply = upload(app, cookie, "/admin/posts/html/new", "map.zip", &bundle()).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    let loc = location(&reply);
    let id = loc
        .strip_prefix("/admin/posts/")
        .and_then(|rest| rest.split('/').next())
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("unexpected location {loc}"));
    assert_eq!(loc, format!("/admin/posts/{id}/html?saved=created"));
    id
}

fn form(fields: &[(&str, &str)]) -> String {
    let mut pairs = vec![("_csrf", CSRF)];
    pairs.extend_from_slice(fields);
    serde_urlencoded::to_string(&pairs).unwrap()
}

/// A meta form with the post's current values and `action`.
fn meta_form(title: &str, slug: &str, mode: &str, action: &str) -> String {
    form(&[
        ("title", title),
        ("slug", slug),
        ("summary", ""),
        ("tags", ""),
        ("display_mode", mode),
        ("action", action),
    ])
}

async fn text_post(app: &TestApp, title: &str, slug: &str) -> i64 {
    let user = admin(app).await;
    posts::create_with(
        &app.db,
        &user,
        &Draft {
            title,
            summary: "",
            slug: Some(slug),
            content_json: r#"{"type":"doc","content":[{"type":"paragraph"}]}"#,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap()
}

fn unescape(body: &str) -> String {
    body.replace("&#x2f;", "/")
}

#[tokio::test]
async fn upload_creates_a_draft_listed_with_an_html_chip() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;

    // The posts page has two actions: import (which takes .html and .zip
    // pages too) and "Write a post"; the upload form has no button of its own.
    let (status, _, body) = page(&app, &cookie, "/admin/posts").await;
    assert_eq!(status, 200);
    let head = body.split(r#"<div class="actions">"#).nth(1).unwrap();
    let head = head.split("</div>").next().unwrap();
    assert_eq!(head.matches("<a ").count(), 2, "{head}");
    assert!(head.contains(r#"href="/admin/import""#), "{head}");
    assert!(head.contains(r#"href="/admin/posts/new""#), "{head}");
    assert!(!body.contains(r#"href="/admin/posts/html/new""#), "{body}");

    let (status, _, body) = page(&app, &cookie, "/admin/posts/html/new").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#"action="/admin/posts/html/new""#));
    assert!(body.contains(r#"enctype="multipart/form-data""#));
    assert!(body.contains(r#"accept=".html,.htm,.zip""#));
    assert!(body.contains(r#"name="_csrf""#));
    assert!(body.contains(r#"href="/admin/posts" aria-current="page""#));

    let id = create(&app, &cookie).await;
    let (status, _, body) = page(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/html?saved=created"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("HTML post created as a draft."), "{body}");
    assert!(body.contains(r#"value="Coffee map""#));
    assert!(body.contains(r#"value="coffee-map""#));
    // The files that were not stored are listed under the current version.
    let body = unescape(&body);
    assert!(body.contains("tools/setup.exe"), "{body}");
    assert!(body.contains("notes.docx"));
    assert!(body.contains("Not stored"));

    let post = posts::get(&app.db, &admin_reader(), id).await.unwrap();
    assert_eq!(post.kind, "html");
    assert_eq!(post.status, "draft");

    let (_, _, list) = page(&app, &cookie, "/admin/posts").await;
    let edit = format!(r#"href="/admin/posts/{id}/html""#);
    assert_eq!(
        list.matches(&edit).count(),
        2,
        "title and edit action: {list}"
    );
    assert!(!list.contains(&format!("/admin/posts/{id}/edit")), "{list}");
    assert!(
        list.contains(r#"<span class="chip chip-kind">HTML</span>"#),
        "{list}"
    );
    assert!(list.contains("chip-draft"));

    // A text post keeps its editor link and has no chip.
    let text = text_post(&app, "Plain", "plain").await;
    let (_, _, list) = page(&app, &cookie, "/admin/posts").await;
    assert!(list.contains(&format!(r#"href="/admin/posts/{text}/edit""#)));
    assert_eq!(list.matches("chip-kind").count(), 1);
}

#[tokio::test]
async fn a_single_html_file_becomes_a_post_without_skipped_files() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = upload(
        &app,
        &cookie,
        "/admin/posts/html/new",
        "Slides.html",
        b"<p>No title here</p>",
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    let (_, _, body) = page(&app, &cookie, location(&reply)).await;
    assert!(body.contains(r#"value="Slides""#), "{body}");
    assert!(!body.contains("Not stored"));
    assert!(body.contains("index.html"));
}

#[tokio::test]
async fn uploads_are_streamed_to_disk_and_removed_afterwards() {
    // A bundle goes to tmp/upload/ (never whole into memory), and the copy
    // is gone once the post is made or the upload refused.
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let dir = app.state.cfg.upload_tmp_dir();
    let left = || {
        std::fs::read_dir(&dir)
            .map(|d| d.count())
            .unwrap_or_default()
    };
    let reply = upload(
        &app,
        &cookie,
        "/admin/posts/html/new",
        "Deck.html",
        b"<title>Deck</title><p>x</p>",
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert!(dir.is_dir());
    assert_eq!(left(), 0);
    let id: i64 = location(&reply)
        .trim_start_matches("/admin/posts/")
        .split('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let reply = upload(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/html/versions"),
        "notes.txt",
        b"not a page",
    )
    .await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", reply.2);
    assert_eq!(left(), 0);
}

#[tokio::test]
async fn html_uploads_run_one_at_a_time() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    for (path, expected) in [
        ("/admin/posts/html/new".to_string(), None),
        (
            format!("/admin/posts/{id}/html/versions"),
            Some(format!("/admin/posts/{id}/html?saved=version")),
        ),
    ] {
        let held = staging::upload_permit().await;
        let pending = upload(&app, &cookie, &path, "p.html", b"<p>second</p>");
        tokio::pin!(pending);
        // The second upload waits while another one holds the slot.
        let early = tokio::time::timeout(std::time::Duration::from_millis(300), &mut pending).await;
        assert!(early.is_err(), "{path}: answered while another upload ran");
        drop(held);
        let reply = pending.await;
        assert_eq!(reply.0, StatusCode::SEE_OTHER, "{path}: {}", reply.2);
        if let Some(expected) = expected {
            assert_eq!(location(&reply), expected);
        }
    }
    assert_eq!(
        html_posts::versions(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn html_write_routes_ignore_text_posts() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let text = text_post(&app, "Plain", "plain").await;
    let before = format!(
        "{:?}",
        posts::get(&app.db, &admin_reader(), text).await.unwrap()
    );
    let audits = |app: &TestApp| {
        let db = app.db.read.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_log")
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    let audit_count = audits(&app).await;

    for action in ["save", "publish"] {
        let reply = post(
            &app,
            &cookie,
            &format!("/admin/posts/{text}/html"),
            &meta_form("Changed", "changed", "fullscreen", action),
        )
        .await;
        assert_eq!(reply.0, StatusCode::NOT_FOUND, "{action}: {}", reply.2);
    }
    let reply = upload(
        &app,
        &cookie,
        &format!("/admin/posts/{text}/html/versions"),
        "p.html",
        b"<p>x</p>",
    )
    .await;
    assert_eq!(reply.0, StatusCode::NOT_FOUND, "{}", reply.2);
    let reply = post(
        &app,
        &cookie,
        &format!("/admin/posts/{text}/html/versions/1/current"),
        &form(&[]),
    )
    .await;
    assert_eq!(reply.0, StatusCode::NOT_FOUND, "{}", reply.2);

    let after = format!(
        "{:?}",
        posts::get(&app.db, &admin_reader(), text).await.unwrap()
    );
    assert_eq!(before, after);
    assert_eq!(audits(&app).await, audit_count);
    assert!(!app.state.cfg.pages_dir().join(text.to_string()).exists());
}

#[tokio::test]
async fn refused_uploads_say_why_and_store_nothing() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let cases: [(&str, Vec<u8>, &str); 6] = [
        (
            "doc.pdf",
            b"%PDF".to_vec(),
            "Choose a .html, .htm or .zip file.",
        ),
        (
            "x.zip",
            zip(&[("a.html", b"a"), ("b.html", b"b")]),
            "The zip has no index.html at its top level",
        ),
        (
            "x.zip",
            b"not a zip".to_vec(),
            "The file is not a zip archive",
        ),
        (
            "big.html",
            vec![b'a'; HTML_FILE_MAX + 1],
            "The HTML file is larger than 10 MB.",
        ),
        (
            "x.zip",
            stored_zip(&[
                ("index.html", b"<p>x</p>"),
                ("pages/big.html", &vec![b'a'; HTML_FILE_MAX + 1]),
            ]),
            "pages&#x2f;big.html is larger than 10 MB; HTML files in a bundle must be 10 MB or smaller.",
        ),
        (
            "x.zip",
            zip(&[
                ("index.html", b"<p>x</p>"),
                ("a.html", b"1"),
                ("a.html/b.html", b"2"),
            ]),
            "a.html is both a file and a folder in the zip.",
        ),
    ];
    for (name, bytes, message) in cases {
        let (status, _, body) = upload(&app, &cookie, "/admin/posts/html/new", name, &bytes).await;
        assert_eq!(status, 422, "{name}: {body}");
        assert!(body.contains(message), "{name}: {body}");
        assert!(body.contains(r#"role="alert""#));
    }
    // No file at all.
    let (status, _, body) = upload(&app, &cookie, "/admin/posts/html/new", "", b"").await;
    assert_eq!(status, 422);
    assert!(
        body.contains("Choose a .html or .zip file first."),
        "{body}"
    );
    let list = posts::list_admin(
        &app.db,
        &admin_reader(),
        posts::AdminFilter::All,
        posts::AuthorFilter::Any,
        1,
        20,
    )
    .await
    .unwrap();
    assert_eq!(list.total, 0);
}

#[tokio::test]
async fn an_upload_over_the_limit_is_refused_with_the_size() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let big = vec![0u8; HTML_ZIP_MAX + 1];
    let (status, _, body) = upload(&app, &cookie, "/admin/posts/html/new", "big.zip", &big).await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("The file is larger than 100 MB."), "{body}");
}

#[tokio::test]
async fn a_new_version_becomes_current_and_rollback_switches_back() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    let versions_url = format!("/admin/posts/{id}/html/versions");

    let reply = upload(&app, &cookie, &versions_url, "v2.html", b"<p>Second</p>").await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(
        location(&reply),
        format!("/admin/posts/{id}/html?saved=version")
    );
    let versions = html_posts::versions(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert_eq!(versions.len(), 2);
    assert!(versions[0].current && versions[0].version == 2);

    let (_, _, body) = page(&app, &cookie, location(&reply)).await;
    let body = unescape(&body);
    assert!(
        body.contains("New version uploaded. It is now the current one."),
        "{body}"
    );
    assert!(body.contains(&format!(
        r#"action="/admin/posts/{id}/html/versions/1/current""#
    )));
    assert!(!body.contains(&format!("/admin/posts/{id}/html/versions/2/current")));
    // v2 had no skipped files: the old list is not shown.
    assert!(!body.contains("tools/setup.exe"), "{body}");

    let reply = post(
        &app,
        &cookie,
        &format!("{versions_url}/1/current"),
        &form(&[]),
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(
        location(&reply),
        format!("/admin/posts/{id}/html?saved=rolled_back")
    );
    let versions = html_posts::versions(&app.db, &admin_reader(), id)
        .await
        .unwrap();
    assert!(versions[1].current && versions[1].version == 1);
    // Nothing deleted.
    for v in [1, 2] {
        assert!(html_posts::version_dir(&app.state.cfg.pages_dir(), id, v).is_dir());
    }
    let (_, _, body) = page(&app, &cookie, location(&reply)).await;
    assert!(body.contains("This version is now the current one."));
    assert!(
        unescape(&body).contains("tools/setup.exe"),
        "v1's list is back"
    );

    // Already current, unknown version.
    let reply = post(
        &app,
        &cookie,
        &format!("{versions_url}/1/current"),
        &form(&[]),
    )
    .await;
    assert_eq!(
        location(&reply),
        format!("/admin/posts/{id}/html?notice=already_current")
    );
    let (status, _, _) = post(
        &app,
        &cookie,
        &format!("{versions_url}/9/current"),
        &form(&[]),
    )
    .await;
    assert_eq!(status, 404);

    // A refused version shows the reason on the page and keeps v1.
    let (status, _, body) = upload(&app, &cookie, &versions_url, "x.pdf", b"%PDF").await;
    assert_eq!(status, 422);
    assert!(
        body.contains("Choose a .html, .htm or .zip file."),
        "{body}"
    );
    assert!(body.contains(r#"value="Coffee map""#));
    assert_eq!(
        html_posts::versions(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn details_and_display_mode_are_saved() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    let url = format!("/admin/posts/{id}/html");
    let body = form(&[
        ("title", "Hanoi coffee"),
        ("slug", "hanoi-coffee"),
        ("summary", "Where to drink"),
        ("tags", "hà nội, coffee"),
        ("display_mode", "fullscreen"),
        ("action", "save"),
    ]);
    let reply = post(&app, &cookie, &url, &body).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(location(&reply), format!("{url}?saved=draft"));
    let post_row = posts::get(&app.db, &admin_reader(), id).await.unwrap();
    assert_eq!(post_row.title, "Hanoi coffee");
    assert_eq!(post_row.slug.as_deref(), Some("hanoi-coffee"));
    assert_eq!(post_row.summary, "Where to drink");
    assert_eq!(post_row.display_mode, "fullscreen");
    let tags: Vec<String> = repo::tags::for_post(&app.db.read, id)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(tags.len(), 2, "{tags:?}");
    // The search index has the new title and still the page text.
    for q in ["hanoi", "zebracorn"] {
        let found =
            posts::search_admin(&app.db, &admin_reader(), q, posts::AuthorFilter::Any, 1, 20)
                .await
                .unwrap();
        assert_eq!(found.total, 1, "{q}");
    }
    let (_, _, page_body) = page(&app, &cookie, &format!("{url}?saved=draft")).await;
    assert!(page_body.contains("Changes saved."));
    assert!(
        page_body.contains(r#"value="fullscreen" checked"#),
        "{page_body}"
    );
    assert!(page_body.contains("hà nội, coffee") || page_body.contains("coffee, hà nội"));
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action IN ('post.meta_saved', 'post.display_mode_changed')",
    )
    .fetch_one(&app.db.read)
    .await
    .unwrap();
    assert_eq!(audit, 2);

    // Field errors: 422, the message next to the field, the values kept.
    text_post(&app, "Other", "taken").await;
    let cases = [
        (
            meta_form("Hanoi coffee", "Bad Slug!", "embedded", "save"),
            "slug-error",
        ),
        (
            meta_form("Hanoi coffee", "taken", "embedded", "save"),
            "slug-error",
        ),
        (
            meta_form(&"x".repeat(201), "ok", "embedded", "save"),
            "title-error",
        ),
        (
            meta_form("Hanoi coffee", "ok", "embedded", "schedule"),
            "publish-at-error",
        ),
    ];
    for (body, field) in cases {
        let (status, _, page_body) = post(&app, &cookie, &url, &body).await;
        assert_eq!(status, 422, "{body}: {page_body}");
        assert!(
            page_body.contains(&format!(r#"id="{field}""#)),
            "{field}: {page_body}"
        );
        assert!(page_body.contains(r#"aria-invalid="true""#));
    }
    let (_, _, page_body) = post(
        &app,
        &cookie,
        &url,
        &meta_form("Hanoi coffee", "taken", "embedded", "save"),
    )
    .await;
    assert!(page_body.contains("Another post already uses this link."));
    assert!(
        page_body.contains(r#"value="taken""#),
        "submitted value kept"
    );
    // Nothing of the refused forms was stored.
    let post_row = posts::get(&app.db, &admin_reader(), id).await.unwrap();
    assert_eq!(post_row.slug.as_deref(), Some("hanoi-coffee"));
    assert_eq!(post_row.display_mode, "fullscreen");

    // Unknown action or mode: a bad request.
    for body in [
        meta_form("t", "ok", "embedded", "explode"),
        meta_form("t", "ok", "sideways", "save"),
    ] {
        let (status, _, _) = post(&app, &cookie, &url, &body).await;
        assert_eq!(status, 400, "{body}");
    }
}

#[tokio::test]
async fn publish_shows_the_frame_and_the_life_cycle_works() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    let url = format!("/admin/posts/{id}/html");

    let (status, _, _) = get(&app, HOST, "/posts/coffee-map").await;
    assert_eq!(status, 404, "a draft is not public");

    let reply = post(
        &app,
        &cookie,
        &url,
        &meta_form("Coffee map", "coffee-map", "embedded", "publish"),
    )
    .await;
    assert_eq!(location(&reply), format!("{url}?saved=published"));
    let (status, _, body) = get(&app, HOST, "/posts/coffee-map").await;
    assert_eq!(status, 200, "{body}");
    let body = unescape(&body);
    assert!(body.contains("<iframe"), "{body}");
    assert!(body.contains(&format!("/p/{id}/v1/index.html")), "{body}");

    // The page now offers a link to the public post and "Unpublish".
    let (_, _, admin_page) = page(&app, &cookie, &url).await;
    let admin_page = unescape(&admin_page);
    assert!(
        admin_page.contains(r#"href="/posts/coffee-map""#),
        "{admin_page}"
    );
    assert!(admin_page.contains(r#"value="unpublish""#));

    // Publishing again: a notice, nothing breaks.
    let reply = post(
        &app,
        &cookie,
        &url,
        &meta_form("Coffee map", "coffee-map", "embedded", "publish"),
    )
    .await;
    assert_eq!(location(&reply), format!("{url}?notice=already_published"));

    let reply = post(
        &app,
        &cookie,
        &url,
        &meta_form("Coffee map", "coffee-map", "embedded", "unpublish"),
    )
    .await;
    assert_eq!(location(&reply), format!("{url}?saved=unpublished"));
    let (status, _, _) = get(&app, HOST, "/posts/coffee-map").await;
    assert_eq!(status, 404);

    let at = (jiff::Timestamp::now() + jiff::SignedDuration::from_hours(48)).to_string();
    let mut fields = vec![
        ("title", "Coffee map"),
        ("slug", "coffee-map"),
        ("display_mode", "embedded"),
        ("action", "schedule"),
    ];
    fields.push(("publish_at", &at));
    let reply = post(&app, &cookie, &url, &form(&fields)).await;
    assert_eq!(location(&reply), format!("{url}?saved=scheduled"));
    assert_eq!(
        posts::get(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .status,
        "scheduled"
    );
    let (_, _, admin_page) = page(&app, &cookie, &url).await;
    assert!(admin_page.contains(r#"value="unschedule""#));

    let past = (jiff::Timestamp::now() - jiff::SignedDuration::from_hours(1)).to_string();
    let mut fields = fields.clone();
    fields.pop();
    fields.push(("publish_at", &past));
    let (status, _, body) = post(&app, &cookie, &url, &form(&fields)).await;
    assert_eq!(status, 422);
    assert!(body.contains("Choose a time in the future."), "{body}");

    let reply = post(
        &app,
        &cookie,
        &url,
        &meta_form("Coffee map", "coffee-map", "embedded", "unschedule"),
    )
    .await;
    assert_eq!(location(&reply), format!("{url}?saved=unscheduled"));
    assert_eq!(
        posts::get(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .status,
        "draft"
    );

    // Publishing needs a title.
    let (status, _, body) = post(
        &app,
        &cookie,
        &url,
        &meta_form("", "coffee-map", "embedded", "publish"),
    )
    .await;
    assert_eq!(status, 422);
    assert!(body.contains("Add a title before publishing."), "{body}");
}

#[tokio::test]
async fn preview_opens_a_signed_link_that_frames_the_draft() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    let (_, _, body) = page(&app, &cookie, &format!("/admin/posts/{id}/html")).await;
    assert!(
        body.contains(&format!(r#"action="/admin/posts/{id}/preview""#)),
        "{body}"
    );
    assert!(body.contains(r#"target="_blank""#));
    let reply = post(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/preview"),
        &form(&[]),
    )
    .await;
    let loc = location(&reply).to_string();
    assert!(loc.starts_with("/preview/"), "{loc}");
    let (status, _, body) = get(&app, HOST, &loc).await;
    assert_eq!(status, 200, "{body}");
    assert!(unescape(&body).contains("/p/t/"), "{body}");
}

#[tokio::test]
async fn the_editor_url_of_an_html_post_redirects_to_its_page() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    let reply = page(&app, &cookie, &format!("/admin/posts/{id}/edit")).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER);
    assert_eq!(location(&reply), format!("/admin/posts/{id}/html"));

    // A text post has no HTML page; unknown posts are 404 on both.
    let text = text_post(&app, "Plain", "plain").await;
    let (status, _, _) = page(&app, &cookie, &format!("/admin/posts/{text}/html")).await;
    assert_eq!(status, 404);
    let (status, _, _) = page(&app, &cookie, &format!("/admin/posts/{text}/edit")).await;
    assert_eq!(status, 200);
    for path in ["/admin/posts/999/html", "/admin/posts/999/edit"] {
        let (status, _, _) = page(&app, &cookie, path).await;
        assert_eq!(status, 404, "{path}");
    }
    // The rich-text save refuses it.
    let (status, _, _) = post(
        &app,
        &cookie,
        &format!("/admin/posts/{id}"),
        &form(&[("title", "x"), ("action", "save")]),
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn trash_restore_and_purge_work_and_purge_removes_the_files() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    let dir = app.state.cfg.pages_dir().join(id.to_string());
    assert!(dir.is_dir());
    let url = format!("/admin/posts/{id}/html");

    let (_, _, body) = page(&app, &cookie, &url).await;
    assert!(body.contains(&format!(r#"action="/admin/posts/{id}/trash""#)));
    let reply = post(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/trash"),
        &form(&[]),
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER);
    assert!(dir.is_dir(), "trash keeps the files");

    // The page says the post is in the trash and offers Restore only.
    let (status, _, body) = page(&app, &cookie, &url).await;
    assert_eq!(status, 200);
    assert!(body.contains("This post is in the Trash."), "{body}");
    assert!(body.contains(&format!(r#"action="/admin/posts/{id}/restore""#)));
    assert!(!body.contains(r#"value="publish""#));
    // Actions on a trashed post change nothing.
    let reply = post(
        &app,
        &cookie,
        &url,
        &meta_form("New", "new", "embedded", "save"),
    )
    .await;
    assert_eq!(location(&reply), url);
    let reply = upload(
        &app,
        &cookie,
        &format!("{url}/versions"),
        "v.html",
        b"<p>x</p>",
    )
    .await;
    assert_eq!(location(&reply), url);
    assert_eq!(
        posts::get(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .title,
        "Coffee map"
    );
    assert_eq!(
        html_posts::versions(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .len(),
        1
    );

    let (_, _, trash) = page(&app, &cookie, "/admin/posts?status=trash").await;
    assert!(trash.contains("Coffee map"));
    assert!(trash.contains("chip-kind"));
    assert!(trash.contains(&format!(r#"href="/admin/posts/{id}/purge""#)));

    let reply = post(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/restore"),
        &form(&[]),
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER);
    assert!(
        posts::get(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .deleted_at
            .is_none()
    );
    post(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/trash"),
        &form(&[]),
    )
    .await;

    let (status, _, body) = page(&app, &cookie, &format!("/admin/posts/{id}/purge")).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Coffee map"));
    let reply = post(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/purge"),
        &form(&[]),
    )
    .await;
    assert_eq!(location(&reply), "/admin/posts?status=trash&notice=purged");
    assert!(!dir.exists(), "purge removes the files");
    let (status, _, _) = page(&app, &cookie, &url).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn every_write_needs_the_csrf_token() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    let html = format!("/admin/posts/{id}/html");
    for path in [
        "/admin/posts/html/new".to_string(),
        format!("{html}/versions"),
    ] {
        for csrf in [None, Some("wrong")] {
            let (status, _, _) =
                post_multipart(&app, HOST, &path, &cookie, csrf, "p.html", b"<p>x</p>").await;
            assert_eq!(status, 403, "{path} {csrf:?}");
        }
    }
    for path in [html.clone(), format!("{html}/versions/1/current")] {
        for token in ["", "_csrf=wrong&"] {
            let body =
                format!("{token}title=Changed&slug=changed&display_mode=fullscreen&action=save");
            let (status, _, _) = post(&app, &cookie, &path, &body).await;
            assert_eq!(status, 403, "{path} {token:?}");
        }
    }
    let list = posts::list_admin(
        &app.db,
        &admin_reader(),
        posts::AdminFilter::All,
        posts::AuthorFilter::Any,
        1,
        20,
    )
    .await
    .unwrap();
    assert_eq!(list.total, 1);
    let post_row = posts::get(&app.db, &admin_reader(), id).await.unwrap();
    assert_eq!(post_row.title, "Coffee map");
    assert_eq!(post_row.display_mode, "embedded");
    assert_eq!(
        html_posts::versions(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn pages_are_in_vietnamese_for_a_vietnamese_account() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    featherpost::services::users::set_preferences(&app.db, 1, Some("vi"), "system")
        .await
        .unwrap();
    let (_, _, list) = page(&app, &cookie, "/admin/posts").await;
    assert!(list.contains(r#"href="/admin/import""#), "{list}");
    assert!(list.contains("Nhập nội dung"), "{list}");
    let (_, _, new) = page(&app, &cookie, "/admin/posts/html/new").await;
    assert!(new.contains("Bài HTML mới"));
    let (_, _, body) = page(&app, &cookie, &format!("/admin/posts/{id}/html")).await;
    for text in [
        "Tải phiên bản mới",
        "Hiện trong khung theme",
        "Toàn màn hình",
        "Bản hiện tại",
    ] {
        assert!(body.contains(text), "{text}: {body}");
    }
    upload(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/html/versions"),
        "v.html",
        b"<p>2</p>",
    )
    .await;
    let (_, _, body) = page(&app, &cookie, &format!("/admin/posts/{id}/html")).await;
    assert!(body.contains("Dùng bản này"), "{body}");
}

#[tokio::test]
async fn pages_need_a_session() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    for path in [
        "/admin/posts/html/new".to_string(),
        format!("/admin/posts/{id}/html"),
    ] {
        let (status, headers, _) = get(&app, HOST, &path).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{path}");
        assert!(headers["location"].starts_with("/admin/login"), "{path}");
    }
}

#[tokio::test]
async fn a_full_disk_refuses_html_uploads_and_new_versions() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = create(&app, &cookie).await;
    *app.state.disk_probe.write().unwrap() = Some(featherpost::services::storage::DiskUsage::new(
        100_000_000_000,
        4_000_000_000,
    ));
    let posts_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    for path in [
        "/admin/posts/html/new".to_string(),
        format!("/admin/posts/{id}/html/versions"),
    ] {
        let (status, _, body) = upload(&app, &cookie, &path, "p.html", b"<p>x</p>").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {body}");
        assert!(
            body.contains("The disk is almost full (96%)."),
            "{path}: {body}"
        );
        assert!(
            body.contains(r#"<a href="/admin/storage">Open Storage</a>"#),
            "{path}: {body}"
        );
    }
    let posts_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(posts_after, posts_before);
    assert_eq!(
        html_posts::versions(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .len(),
        1
    );
}

/// In `single` mode an HTML post's script is served on the admin's origin,
/// but the admin policy does not allow it.
#[tokio::test]
async fn html_post_script_not_allowed_on_admin() {
    const BLOG: &str = "myblog.test";
    let app = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)]).await;
    let cookie = signed_in(&app).await;
    let files = zip(&[
        (
            "index.html",
            b"<title>T</title><script src=\"app.js\"></script>",
        ),
        ("app.js", b"console.log(1)"),
    ]);
    let reply = post_multipart(
        &app,
        BLOG,
        "/admin/posts/html/new",
        &cookie,
        Some(CSRF),
        "site.zip",
        &files,
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    let id: i64 = location(&reply)
        .strip_prefix("/admin/posts/")
        .and_then(|rest| rest.split('/').next())
        .and_then(|id| id.parse().ok())
        .unwrap();
    posts::publish(&app.db, &admin(&app).await, id)
        .await
        .unwrap();

    // The script is reachable on the admin's own origin...
    let url = featherpost::web::pages::page_url(&app.state.cfg, id, 1, "app.js");
    let origin = format!("https://{BLOG}");
    // Single mode serves it under `/p/` of the same host.
    let path = url.strip_prefix(&origin).unwrap_or(&url);
    assert!(path.starts_with("/p/"), "{url}");
    let (status, _, _) = get(&app, BLOG, path).await;
    assert_eq!(status, 200, "{path}");

    // ...but no `script-src` source of the admin policy covers it.
    let (_, headers, _) = get_with(&app, BLOG, "/admin", &[("cookie", cookie.as_bytes())]).await;
    let csp = &headers["content-security-policy"];
    let sources: Vec<&str> = csp
        .split(';')
        .map(str::trim)
        .find_map(|d| d.strip_prefix("script-src "))
        .expect("script-src")
        .split_whitespace()
        .collect();
    assert!(!sources.is_empty());
    for source in sources {
        let allowed = match source {
            "'self'" | "*" | "https:" | "http:" => true,
            _ => match source.strip_prefix(&origin) {
                // A host-only source covers every path of the origin.
                Some("") => true,
                Some(prefix) => prefix.ends_with('/') && path.starts_with(prefix),
                None => false,
            },
        };
        assert!(!allowed, "{source} allows {path}");
    }
}

#[tokio::test]
async fn author_cannot_upload_html_post() {
    let app = app_with(&[]).await;
    let admin_cookie = signed_in(&app).await;
    let existing = create(&app, &admin_cookie).await;
    let cookie = signed_in_as(&app, "author").await;
    let reply = page(&app, &cookie, "/admin/posts/html/new").await;
    assert_eq!(reply.0, StatusCode::NOT_FOUND);
    let reply = upload(&app, &cookie, "/admin/posts/html/new", "map.zip", &bundle()).await;
    assert_eq!(reply.0, StatusCode::NOT_FOUND, "{}", reply.2);
    // Someone else's HTML post: not even its page.
    let reply = page(&app, &cookie, &format!("/admin/posts/{existing}/html")).await;
    assert_eq!(reply.0, StatusCode::NOT_FOUND);
    let reply = upload(
        &app,
        &cookie,
        &format!("/admin/posts/{existing}/html/versions"),
        "map.zip",
        &bundle(),
    )
    .await;
    assert_eq!(reply.0, StatusCode::NOT_FOUND);
    let reply = post(
        &app,
        &cookie,
        &format!("/admin/posts/{existing}/html"),
        &meta_form("Taken", "", "embedded", "publish"),
    )
    .await;
    assert_eq!(reply.0, StatusCode::NOT_FOUND);
    let admin = admin(&app).await;
    assert_eq!(
        posts::list_admin(
            &app.db,
            &admin,
            posts::AdminFilter::All,
            posts::AuthorFilter::Any,
            1,
            50,
        )
        .await
        .unwrap()
        .total,
        1
    );
    let stored = html_posts::get(&app.db, &admin, existing).await.unwrap();
    assert_eq!(stored.versions.len(), 1);
    assert_eq!(stored.post.status, "draft");
}

#[tokio::test]
async fn editor_uploads_html_post() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "editor").await;
    let reply = page(&app, &cookie, "/admin/posts/html/new").await;
    assert_eq!(reply.0, StatusCode::OK);
    let id = create(&app, &cookie).await;
    let reply = upload(
        &app,
        &cookie,
        &format!("/admin/posts/{id}/html/versions"),
        "map.zip",
        &bundle(),
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    let editor = repo::users::find_by_username(&app.db.read, "editor@example.com")
        .await
        .unwrap()
        .unwrap();
    let stored = html_posts::get(&app.db, &editor, id).await.unwrap();
    assert_eq!(stored.post.author_id, Some(editor.id));
    assert_eq!(stored.versions.len(), 2);
}

#[tokio::test]
async fn author_html_upload_refused_before_body() {
    let app = app_with(&[]).await;
    let admin_cookie = signed_in(&app).await;
    let existing = create(&app, &admin_cookie).await;
    let cookie = signed_in_as(&app, "author").await;
    let big = vec![0u8; HTML_ZIP_MAX + 2 * 1024 * 1024];
    for path in [
        "/admin/posts/html/new".to_string(),
        format!("/admin/posts/{existing}/html/versions"),
    ] {
        // Someone else holds the upload slot: the refusal must not wait
        // for it (nor read the body).
        let held = staging::upload_permit().await;
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            upload(&app, &cookie, &path, "big.zip", &big),
        )
        .await
        .unwrap_or_else(|_| panic!("{path}: the refusal waited for the upload slot"));
        assert_eq!(reply.0, StatusCode::NOT_FOUND, "{path}");
        drop(held);
        let permit =
            tokio::time::timeout(std::time::Duration::from_secs(10), staging::upload_permit())
                .await;
        assert!(permit.is_ok(), "{path}: the refused upload kept the slot");
    }
}
