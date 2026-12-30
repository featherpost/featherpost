//! Uploading Markdown or HTML as the content of the About page: the
//! import's target, the Check step, and the swap between the two kinds.

mod common;

use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode};
use common::*;
use featherpost::render::i18n::Locale;
use featherpost::repo;
use featherpost::services::import::{self, Created, Kind, Report, ReportState, Target, UploadFile};
use featherpost::services::posts::{self, Draft, Post};
use featherpost::services::users::User;
use featherpost::services::{ServiceError, about, staging};

const HOST: &str = "localhost";
const MD: &[u8] = b"# My CV\n\nMarkdown text\n";
const HTML: &[u8] = b"<title>Page title</title><p>Html text</p>";
const PUBLISHED_AT: &str = "2026-02-01T00:00:00.000Z";
const DOC: &str = r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"stale tab"}]}]}"#;

async fn admin(app: &TestApp) -> User {
    signed_in(app).await;
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

/// The same account after losing the administrator role.
fn demoted(user: &User) -> User {
    User {
        role: "editor".to_string(),
        ..user.clone()
    }
}

/// Upload `bytes` as `name` and analyse it, as the web layer does.
async fn start(
    app: &TestApp,
    actor: &User,
    name: &str,
    bytes: &[u8],
    target: Target,
) -> Result<String, ServiceError> {
    let parts = app.state.import_parts(jiff::tz::TimeZone::UTC);
    let permit = staging::upload_permit().await;
    let (session, permit) = import::new_session(&parts, actor, permit).await?;
    let path = session.upload_path(name)?;
    std::fs::write(&path, bytes).unwrap();
    let upload = UploadFile {
        name: name.to_string(),
        path,
        size: bytes.len() as u64,
        sha256: String::new(),
    };
    import::start(&parts, actor, permit, session, upload, Vec::new(), target).await
}

async fn confirm(app: &TestApp, actor: &User, id: &str) -> Result<Created, ServiceError> {
    let parts = app.state.import_parts(jiff::tz::TimeZone::UTC);
    let permit = staging::upload_permit().await;
    import::confirm(&parts, actor, permit, id, Locale::En).await
}

async fn report(app: &TestApp, actor: &User, id: &str) -> Result<ReportState, ServiceError> {
    import::report(&app.state.import_parts(jiff::tz::TimeZone::UTC), actor, id).await
}

async fn open_report(app: &TestApp, actor: &User, id: &str) -> Report {
    match report(app, actor, id).await.unwrap() {
        ReportState::Open(report) => *report,
        ReportState::Confirmed(created) => panic!("already confirmed: {created:?}"),
    }
}

/// Upload and confirm in one go, for the page.
async fn put(app: &TestApp, actor: &User, name: &str, bytes: &[u8]) -> Created {
    let id = start(app, actor, name, bytes, Target::About).await.unwrap();
    let created = confirm(app, actor, &id).await.unwrap();
    assert_eq!(created.target, Target::About);
    created
}

async fn post(app: &TestApp, id: i64) -> Post {
    repo::posts::find(&app.db.read, id).await.unwrap().unwrap()
}

async fn page(app: &TestApp) -> Post {
    repo::about::find_post(&app.db.read)
        .await
        .unwrap()
        .expect("an About page")
}

/// What the page must never have, whatever the upload asked for.
async fn assert_clean(app: &TestApp, post: &Post) {
    assert_eq!(post.slug, None);
    assert_eq!(post.cover_media_id, None);
    assert_eq!(post.display_mode, "embedded");
    assert_eq!(post.deleted_at, None);
    assert!(
        matches!(post.status.as_str(), "draft" | "published"),
        "{}",
        post.status
    );
    let tags = repo::tags::for_post(&app.db.read, post.id).await.unwrap();
    assert!(tags.is_empty(), "{tags:?}");
}

async fn source_name(app: &TestApp, actor: &User) -> Option<String> {
    about::overview(&app.state.about_parts(), actor)
        .await
        .unwrap()
        .content
        .unwrap()
        .source_name
}

/// The details of the audit rows of `action`, oldest first.
async fn audited(app: &TestApp, action: &str) -> Vec<serde_json::Value> {
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = ? ORDER BY id")
            .bind(action)
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    rows.iter()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect()
}

/// Level and text of the top-level headings of an editor document.
fn headings(content_json: &str) -> Vec<(i64, String)> {
    let doc: serde_json::Value = serde_json::from_str(content_json).unwrap();
    let blocks = doc["content"].as_array().unwrap().iter();
    blocks
        .filter(|block| block["type"] == "heading")
        .map(|block| {
            let text = block["content"][0]["text"].as_str().unwrap();
            (block["attrs"]["level"].as_i64().unwrap(), text.to_string())
        })
        .collect()
}

/// Every file and folder under `dir`, sorted.
fn tree(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(tree(&path));
        }
        found.push(path);
    }
    found.sort();
    found
}

fn not_found<T: std::fmt::Debug>(result: Result<T, ServiceError>) {
    assert!(matches!(result, Err(ServiceError::NotFound)), "{result:?}");
}

fn session_dir(app: &TestApp, id: &str) -> PathBuf {
    data_dir(app).join("tmp").join(format!("import-{id}"))
}

fn multipart(fields: &[(&str, &str)], name: &str, bytes: &str) -> String {
    let mut body = String::new();
    for (field, value) in [("_csrf", CSRF)].iter().chain(fields) {
        body.push_str(&format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n"
        ));
    }
    body.push_str(&format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n{bytes}\r\n--{BOUNDARY}--\r\n"
    ));
    body
}

const BOUNDARY: &str = "XfpAboutImport42";

/// Step 1 through the admin, with the form the page shows.
async fn upload(app: &TestApp, cookie: &str, name: &str, bytes: &[u8]) -> Reply {
    let body = multipart(
        &[("target", "about")],
        name,
        std::str::from_utf8(bytes).unwrap(),
    );
    send(
        app,
        Method::POST,
        HOST,
        "/admin/import?target=about",
        &[
            ("cookie", cookie.as_bytes()),
            ("origin", b"https://localhost"),
            (
                "content-type",
                format!("multipart/form-data; boundary={BOUNDARY}").as_bytes(),
            ),
        ],
        &body,
        None,
    )
    .await
}

async fn show(app: &TestApp, cookie: &str, path: &str) -> Reply {
    get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await
}

async fn submit(app: &TestApp, cookie: &str, path: &str) -> Reply {
    post_form_from(app, HOST, path, cookie, &format!("_csrf={CSRF}"), &[], None).await
}

fn tab_title(body: &str) -> &str {
    let (_, rest) = body.split_once("<title>").unwrap();
    rest.split_once("</title>").unwrap().0
}

fn location(reply: &Reply) -> &str {
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    &reply.1["location"]
}

#[tokio::test]
async fn first_upload_makes_a_draft() {
    for (name, bytes, kind, title) in [
        ("cv.md", MD, "text", "My CV"),
        ("cv.html", HTML, "html", "Page title"),
    ] {
        let app = app_with(&[]).await;
        let admin = admin(&app).await;
        let created = put(&app, &admin, name, bytes).await;
        let page = page(&app).await;
        assert_eq!(page.id, created.post_id);
        assert_eq!(
            (page.kind.as_str(), page.status.as_str()),
            (kind, "draft"),
            "{name}"
        );
        assert_eq!(page.title, title);
        assert_eq!(page.published_at, None);
        assert_clean(&app, &page).await;
        assert_eq!(source_name(&app, &admin).await.as_deref(), Some(name));
        assert_eq!(audited(&app, "about.created").await.len(), 1);
        assert_eq!(
            audited(&app, "post.created").await[0]["import"]["name"],
            name
        );
        assert!(audited(&app, "about.replaced").await.is_empty());
    }
}

#[tokio::test]
async fn same_kind_adds_a_revision_or_version() {
    for (kind, name, bytes) in [("text", "cv.md", MD), ("html", "cv.html", HTML)] {
        for published in [false, true] {
            let app = app_with(&[]).await;
            let admin = admin(&app).await;
            let id = about_post(&app, kind, published).await;
            let before = post(&app, id).await;
            if kind == "text" {
                posts::autosave(&app.db, &admin, id, "Unsaved", DOC)
                    .await
                    .unwrap();
            }

            let created = put(&app, &admin, name, bytes).await;
            assert_eq!(created.post_id, id);
            let after = page(&app).await;
            assert_eq!(after.id, id);
            assert_eq!(after.status, before.status);
            assert_eq!(after.published_at, before.published_at);
            assert_clean(&app, &after).await;
            assert_eq!(source_name(&app, &admin).await.as_deref(), Some(name));
            if kind == "text" {
                let old = before.current_revision_id.unwrap();
                let current = after.current_revision_id.unwrap();
                assert_ne!(old, current);
                let listed: Vec<i64> = posts::revisions(&app.db, &admin, id)
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| r.id)
                    .collect();
                // The autosave is gone, the older revision still listed.
                assert_eq!(listed, [current, old]);
                let revision = posts::revision(&app.db, &admin, id, current).await.unwrap();
                assert!(revision.body_text.contains("Markdown text"));
            } else {
                let versions = repo::html_posts::list(&app.db.read, id).await.unwrap();
                assert_eq!(
                    versions.iter().map(|v| v.version).collect::<Vec<_>>(),
                    [2, 1]
                );
                assert_eq!(after.current_html_version_id, Some(versions[0].id));
                let file = data_dir(&app).join(format!("pages/{id}/v2/index.html"));
                assert_eq!(std::fs::read(file).unwrap(), HTML);
            }
            assert!(audited(&app, "about.replaced").await.is_empty());
        }
    }
}

#[tokio::test]
async fn other_kind_swaps() {
    let stated: &[u8] =
        b"---\ntitle: CV\nslug: my-cv\ntags: [one]\ndate: 2020-01-01\n---\nMarkdown text\n";
    for (kind, name, bytes) in [("text", "cv.html", HTML), ("html", "cv.md", stated)] {
        for published in [false, true] {
            let app = app_with(&[]).await;
            let admin = admin(&app).await;
            let old_id = about_post(&app, kind, published).await;
            let created = put(&app, &admin, name, bytes).await;

            let new = page(&app).await;
            assert_eq!(new.id, created.post_id);
            assert_ne!(new.id, old_id);
            assert_ne!(new.kind, kind);
            let (status, at) = if published {
                ("published", Some(PUBLISHED_AT))
            } else {
                ("draft", None)
            };
            assert_eq!(
                (new.status.as_str(), new.published_at.as_deref()),
                (status, at)
            );
            assert_clean(&app, &new).await;

            let old = post(&app, old_id).await;
            assert_eq!(
                (old.placement.as_str(), old.status.as_str()),
                ("about_old", "draft")
            );
            assert!(old.deleted_at.is_some());
            assert_eq!(source_name(&app, &admin).await.as_deref(), Some(name));
            let replaced = audited(&app, "about.replaced").await;
            assert_eq!(replaced.len(), 1);
            assert_eq!(replaced[0]["old_post_id"], old_id);
            assert_eq!(replaced[0]["new_post_id"], new.id);

            // The old page comes back as an ordinary draft, beside the new one.
            posts::restore(&app.db, &admin, old_id).await.unwrap();
            let old = post(&app, old_id).await;
            assert_eq!(
                (old.placement.as_str(), old.status.as_str()),
                ("post", "draft")
            );
            assert_eq!(page(&app).await.id, new.id);
        }
    }
}

/// Deleting a replaced page for good takes its own rows, files and images,
/// and nothing of the page that replaced it.
#[tokio::test]
async fn a_replaced_page_is_purged_for_good() {
    for (first, first_bytes, second, second_bytes, text) in [
        ("cv.md", MD, "cv.html", HTML, "Html text"),
        ("cv.html", HTML, "cv.md", MD, "Markdown text"),
    ] {
        let app = app_with(&[]).await;
        let admin = admin(&app).await;
        let old = put(&app, &admin, first, first_bytes).await.post_id;
        let new = put(&app, &admin, second, second_bytes).await.post_id;
        assert_ne!(old, new);
        posts::publish(&app.db, &admin, new).await.unwrap();
        app.state.pages.clear();
        // An image only the old page shows, and one both show.
        for (media, users) in [(1, vec![old]), (2, vec![old, new])] {
            sqlx::query(
                "INSERT INTO media (id, sha256, path, mime, size_bytes, width, height, \
                 original_name, clean) VALUES (?1, ?2, ?2, 'image/png', 1, 1, 1, 'a.png', 1)",
            )
            .bind(media)
            .bind(format!("aa/{media}.png"))
            .execute(&app.db.write)
            .await
            .unwrap();
            for user in users {
                repo::media::add_ref(&app.db.write, user, media)
                    .await
                    .unwrap();
            }
        }
        let live = post(&app, new).await;
        let state = format!("{:?}", repo::about::get(&app.db.read).await.unwrap());

        let cookie = signed_in(&app).await;
        let reply = submit(&app, &cookie, &format!("/admin/posts/{old}/purge")).await;
        assert!(location(&reply).contains("notice=purged"), "{reply:?}");

        assert!(
            repo::posts::find(&app.db.read, old)
                .await
                .unwrap()
                .is_none()
        );
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM post_revisions WHERE post_id = ?1) \
             + (SELECT COUNT(*) FROM html_page_versions WHERE post_id = ?1) \
             + (SELECT COUNT(*) FROM posts_fts WHERE rowid = ?1)",
        )
        .bind(old)
        .fetch_one(&app.db.read)
        .await
        .unwrap();
        assert_eq!(left, 0, "{first}");
        assert!(!data_dir(&app).join(format!("pages/{old}")).exists());
        let images: Vec<i64> = sqlx::query_scalar("SELECT id FROM media")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
        assert_eq!(images, [2], "{first}");
        assert_eq!(audited(&app, "post.purged").await.len(), 1);

        assert_eq!(format!("{:?}", page(&app).await), format!("{live:?}"));
        let after = repo::about::get(&app.db.read).await.unwrap();
        assert_eq!(format!("{after:?}"), state);
        let (status, _, body) = get(&app, HOST, "/about").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if live.kind == "html" {
            let address = format!("/p/{new}/v1/index.html");
            assert!(body.contains(&address), "{body}");
            let (status, _, framed) = get(&app, HOST, &address).await;
            assert_eq!(status, StatusCode::OK);
            assert!(framed.contains(text), "{framed}");
        } else {
            assert!(body.contains(text), "{body}");
        }
    }
}

/// Kind of the page before, its title, the file, its content, then the
/// title and the summary after.
type TitleCase = (
    Option<&'static str>,
    &'static str,
    &'static str,
    &'static [u8],
    &'static str,
    &'static str,
);

#[tokio::test]
async fn title_and_summary_rules() {
    const KEPT: &str = "zebra summary";
    let cases: &[TitleCase] = &[
        (
            Some("text"),
            ABOUT_TITLE,
            "a.md",
            b"---\ntitle: Front\nsummary: New\n---\ntext",
            "Front",
            "New",
        ),
        (
            Some("text"),
            ABOUT_TITLE,
            "a.md",
            b"# Heading\n\ntext",
            "Heading",
            KEPT,
        ),
        (
            Some("text"),
            ABOUT_TITLE,
            "cv-final-2.md",
            b"text",
            ABOUT_TITLE,
            KEPT,
        ),
        (
            Some("html"),
            ABOUT_TITLE,
            "cv-final-2.md",
            b"text",
            ABOUT_TITLE,
            KEPT,
        ),
        (
            Some("html"),
            ABOUT_TITLE,
            "a.md",
            b"# Heading\n\ntext",
            "Heading",
            KEPT,
        ),
        (Some("html"), ABOUT_TITLE, "a.html", HTML, ABOUT_TITLE, KEPT),
        (Some("text"), ABOUT_TITLE, "a.html", HTML, ABOUT_TITLE, KEPT),
        // The first of several h1 is the title too, as in many CVs.
        (
            Some("text"),
            ABOUT_TITLE,
            "a.md",
            b"# Jane Doe\n\n# Experience\n\n# Education",
            "Jane Doe",
            KEPT,
        ),
        // An empty value states nothing.
        (
            Some("text"),
            ABOUT_TITLE,
            "a.md",
            b"---\ntitle: \"\"\nsummary:\n---\ntext",
            ABOUT_TITLE,
            KEPT,
        ),
        (
            Some("text"),
            ABOUT_TITLE,
            "a.md",
            b"---\ntitle: \"\"\nsummary: \"\"\n---\n# Heading\n\ntext",
            "Heading",
            KEPT,
        ),
        // A page written in the editor may not have a title yet.
        (Some("text"), "", "a.html", HTML, "Page title", KEPT),
        (Some("html"), "", "a.html", HTML, "Page title", KEPT),
        (Some("text"), "", "cv-2.md", b"text", "cv-2", KEPT),
        (None, "", "a.html", HTML, "Page title", ""),
        (None, "", "cv-2.html", b"<p>x</p>", "cv-2", ""),
        (None, "", "cv-2.md", b"text", "cv-2", ""),
    ];
    for (before, title, name, bytes, want_title, want_summary) in cases {
        let case = format!("{before:?} {title:?} {name}");
        let app = app_with(&[]).await;
        let admin = admin(&app).await;
        if let Some(kind) = before {
            let id = about_post(&app, kind, false).await;
            repo::posts::set_meta(&app.db.write, id, title, KEPT, None)
                .await
                .unwrap();
        }
        let id = start(&app, &admin, name, bytes, Target::About)
            .await
            .unwrap();
        let report = open_report(&app, &admin, &id).await;
        assert_eq!(report.change.unwrap().title, *want_title, "{case}");
        assert_eq!(report.title.as_deref(), Some(*want_title), "{case}");
        confirm(&app, &admin, &id).await.unwrap();
        let page = page(&app).await;
        assert_eq!(
            (page.title.as_str(), page.summary.as_str()),
            (*want_title, *want_summary),
            "{case}"
        );
    }
}

#[tokio::test]
async fn the_first_of_several_h1_leaves_the_text() {
    let md = b"# Jane Doe\n\n# Experience\n\n## Acme\n\n# Education";
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    put(&app, &admin, "cv.md", md).await;
    let page = page(&app).await;
    assert_eq!(page.title, "Jane Doe");
    let revision = posts::revision(&app.db, &admin, page.id, page.current_revision_id.unwrap())
        .await
        .unwrap();
    let rest = [(2, "Experience"), (3, "Acme"), (2, "Education")]
        .map(|(level, text)| (level, text.to_string()));
    assert_eq!(headings(&revision.content_json), rest);

    // An ordinary import keeps every h1 and falls back to the file name.
    let id = start(&app, &admin, "cv.md", md, Target::Post)
        .await
        .unwrap();
    let created = confirm(&app, &admin, &id).await.unwrap();
    let made = post(&app, created.post_id).await;
    assert_eq!(made.title, "cv");
    let revision = posts::revision(&app.db, &admin, made.id, made.current_revision_id.unwrap())
        .await
        .unwrap();
    let kept = headings(&revision.content_json);
    assert_eq!(kept[0], (2, "Jane Doe".to_string()));
    assert_eq!(kept[1..], rest);
}

#[tokio::test]
async fn slug_tags_and_date_are_ignored() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let md =
        b"---\ntitle: CV\nslug: Not Valid\ntags: [a, b]\ndate: 2999-01-01\nlayout: x\n---\ntext";
    let id = start(&app, &admin, "cv.md", md, Target::About)
        .await
        .unwrap();
    let report = open_report(&app, &admin, &id).await;
    assert_eq!(report.target, Target::About);
    assert_eq!(report.front.used, ["title"]);
    assert_eq!(report.front.ignored, ["slug", "tags", "date", "layout"]);
    // Nothing to warn about: these values are not used at all.
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    confirm(&app, &admin, &id).await.unwrap();
    let page = page(&app).await;
    assert_eq!(page.published_at, None);
    assert_clean(&app, &page).await;
}

#[tokio::test]
async fn check_step_says_what_will_happen() {
    const LIVE: &str = "the new content goes live as soon as you confirm";
    const TRASH: &str = "moves to the trash";
    for (kind, published, name, bytes) in [
        (None, false, "cv.md", MD),
        (Some("text"), false, "cv.md", MD),
        (Some("text"), true, "cv.md", MD),
        (Some("text"), true, "cv.html", HTML),
        (Some("html"), false, "cv.md", MD),
        (Some("html"), true, "cv.html", HTML),
        (None, false, "cv.md", b"# My CV\n\n![me](me.png)\n"),
    ] {
        let app = app_with(&[]).await;
        let admin = admin(&app).await;
        if let Some(kind) = kind {
            about_post(&app, kind, published).await;
        }
        let cookie = another_session(&app).await;
        let case = format!("{kind:?} {published} {name}");
        let reply = upload(&app, &cookie, name, bytes).await;
        let path = location(&reply).to_string();
        let (status, _, body) = show(&app, &cookie, &path).await;
        assert_eq!(status, StatusCode::OK, "{case}: {body}");

        let uploaded = if name == "cv.md" { "text" } else { "html" };
        let swaps = kind.is_some_and(|kind| kind != uploaded);
        assert_eq!(body.contains(LIVE), published, "{case}");
        assert_eq!(body.contains(TRASH), swaps, "{case}");
        assert!(body.contains("Use for the About page"), "{case}");
        assert!(
            tab_title(&body).contains("Content of the About page"),
            "{case}"
        );
        assert!(!body.contains("Create draft"), "{case}");
        // The same report serves posts: it must not call the page one.
        for text in ["The post uses", "In the post", "Used in the post"] {
            assert!(!body.contains(text), "{case}: {text}");
        }

        let id = path.strip_prefix("/admin/import/").unwrap();
        let change = open_report(&app, &admin, id).await.change.unwrap();
        let replaced = swaps.then_some(if uploaded == "text" {
            Kind::Html
        } else {
            Kind::Markdown
        });
        assert_eq!(
            (change.published, change.replaces_kind),
            (published, replaced),
            "{case}"
        );
    }
}

#[tokio::test]
async fn check_step_follows_the_page() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let page = about_post(&app, "text", false).await;
    let id = start(&app, &admin, "cv.md", b"text", Target::About)
        .await
        .unwrap();
    assert!(
        !open_report(&app, &admin, &id)
            .await
            .change
            .unwrap()
            .published
    );
    // Published and renamed in another tab while the Check step is open.
    repo::posts::set_meta(&app.db.write, page, "Renamed", "", None)
        .await
        .unwrap();
    posts::publish(&app.db, &admin, page).await.unwrap();
    let change = open_report(&app, &admin, &id).await.change.unwrap();
    assert!(change.published);
    assert_eq!(change.title, "Renamed");
}

#[tokio::test]
async fn step_one_keeps_the_target() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let field = r#"<input type="hidden" name="target" value="about">"#;
    let (status, _, body) = show(&app, &cookie, "/admin/import?target=about").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(field), "{body}");
    assert!(tab_title(&body).contains("Content of the About page"));
    let (_, _, plain) = show(&app, &cookie, "/admin/import").await;
    assert!(!plain.contains(field));
    assert!(!tab_title(&plain).contains("About"));

    // A refused upload shows the same step again, still for the page.
    let (status, _, body) = upload(&app, &cookie, "cv.docx", b"PK").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains(field), "{body}");
}

#[tokio::test]
async fn unfinished_imports_say_what_they_are_for() {
    const LABEL: &str = r#"<span class="chip">About page</span>"#;
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let cookie = another_session(&app).await;
    start(&app, &admin, "note.md", MD, Target::Post)
        .await
        .unwrap();
    let (_, _, body) = show(&app, &cookie, "/admin/import").await;
    assert!(body.contains("note.md") && !body.contains(LABEL), "{body}");
    start(&app, &admin, "cv.md", MD, Target::About)
        .await
        .unwrap();
    let (_, _, body) = show(&app, &cookie, "/admin/import").await;
    assert_eq!(body.matches(LABEL).count(), 1, "{body}");
}

#[tokio::test]
async fn editor_cannot_start_see_or_confirm() {
    let app = app_with(&[]).await;
    let editor = signed_in_as(&app, "editor").await;
    let cookie = another_session(&app).await;
    let (status, _, _) = show(&app, &editor, "/admin/import?target=about").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = upload(&app, &editor, "cv.md", MD).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let left = std::fs::read_dir(data_dir(&app).join("tmp"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("import-"))
        .count();
    assert_eq!(left, 0, "the refused upload left its session");

    let reply = upload(&app, &cookie, "cv.md", MD).await;
    let path = location(&reply).to_string();
    assert_eq!(show(&app, &editor, &path).await.0, StatusCode::NOT_FOUND);
    for step in ["confirm", "cancel"] {
        let reply = submit(&app, &editor, &format!("{path}/{step}")).await;
        assert_eq!(reply.0, StatusCode::NOT_FOUND, "{step}");
    }
    assert!(
        repo::about::find_post(&app.db.read)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_demoted_user_loses_the_session() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let former = demoted(&admin);
    let parts = app.state.import_parts(jiff::tz::TimeZone::UTC);
    let id = start(&app, &admin, "cv.md", MD, Target::About)
        .await
        .unwrap();

    not_found(start(&app, &former, "cv.md", MD, Target::About).await);
    not_found(report(&app, &former, &id).await);
    let permit = staging::upload_permit().await;
    not_found(import::set_entry(&parts, &former, permit, &id, "cv.md").await);
    not_found(import::added_upload_path(&parts, &former, &id, "a.png").await);
    let path = session_dir(&app, &id).join("added.png");
    std::fs::write(&path, png(2, 2)).unwrap();
    let image = UploadFile {
        name: "a.png".to_string(),
        path,
        size: 1,
        sha256: String::new(),
    };
    let permit = staging::upload_permit().await;
    not_found(import::add_files(&parts, &former, permit, &id, image).await);
    not_found(confirm(&app, &former, &id).await);
    not_found(import::cancel(&parts, &former, &id).await);
    assert!(
        import::open_sessions(&parts, &former)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        import::open_sessions(&parts, &admin).await.unwrap().len(),
        1
    );

    // Nor may they learn what a confirmed one became.
    confirm(&app, &admin, &id).await.unwrap();
    not_found(report(&app, &former, &id).await);
    not_found(confirm(&app, &former, &id).await);
}

#[tokio::test]
async fn cancel_and_confirm_return_to_blog_about() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = upload(&app, &cookie, "cv.md", MD).await;
    let path = location(&reply).to_string();
    // The target is in the session, not in the address.
    assert!(!path.contains('?'), "{path}");
    let reply = submit(&app, &cookie, &format!("{path}/cancel")).await;
    assert_eq!(location(&reply), "/admin/blog/about?saved=cancelled");
    let (_, _, body) = show(&app, &cookie, "/admin/blog/about?saved=cancelled").await;
    assert!(body.contains("Upload cancelled."), "{body}");

    for (name, bytes) in [("cv.md", MD), ("cv.html", HTML)] {
        let reply = upload(&app, &cookie, name, bytes).await;
        let path = location(&reply).to_string();
        // Twice, as a double click does: the same answer.
        for _ in 0..2 {
            let reply = submit(&app, &cookie, &format!("{path}/confirm")).await;
            assert_eq!(location(&reply), "/admin/blog/about?saved=replaced");
        }
        let reply = show(&app, &cookie, &path).await;
        assert_eq!(location(&reply), "/admin/blog/about");
    }
}

#[tokio::test]
async fn old_session_without_target_is_a_post() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let about_id = about_post(&app, "text", true).await;
    let id = start(&app, &admin, "note.md", MD, Target::Post)
        .await
        .unwrap();
    // As a version without the About page wrote them.
    for (file, keys) in [
        ("meta.json", &["target"][..]),
        ("report.json", &["target", "change", "title_stated"][..]),
    ] {
        let path = session_dir(&app, &id).join(file);
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for key in keys {
            let removed = value.as_object_mut().unwrap().remove(*key);
            assert!(removed.is_some(), "{file} has no {key}");
        }
        std::fs::write(&path, value.to_string()).unwrap();
    }
    let report = open_report(&app, &admin, &id).await;
    assert_eq!((report.target, report.change), (Target::Post, None));
    let created = confirm(&app, &admin, &id).await.unwrap();
    assert_eq!(created.target, Target::Post);
    let made = post(&app, created.post_id).await;
    assert_eq!(
        (made.placement.as_str(), made.slug.as_deref()),
        ("post", Some("my-cv"))
    );
    assert_eq!(page(&app).await.id, about_id);
}

/// A failure after the new files are in place: nothing of them is left, the
/// page is as it was, and the same session can be confirmed again.
#[tokio::test]
async fn a_failed_html_confirm_leaves_the_page_alone() {
    for kind in ["html", "text"] {
        let app = app_with(&[]).await;
        let admin = admin(&app).await;
        // Uploaded, so the HTML page has its version on disk.
        let first: (&str, &[u8]) = match kind {
            "html" => ("old.html", b"<title>Old</title><p>Old</p>"),
            _ => ("old.md", b"# Old\n\ntext"),
        };
        let old_id = put(&app, &admin, first.0, first.1).await.post_id;
        posts::publish(&app.db, &admin, old_id).await.unwrap();
        let before = page(&app).await;
        let id = start(&app, &admin, "cv.html", HTML, Target::About)
            .await
            .unwrap();
        let pages = data_dir(&app).join("pages");
        let files = tree(&pages);
        // The source is recorded after the files moved, before the commit.
        sqlx::query(
            "CREATE TRIGGER refuse_source BEFORE UPDATE OF source_name ON about_page \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(&app.db.write)
        .await
        .unwrap();

        let failed = confirm(&app, &admin, &id).await;
        assert!(
            matches!(failed, Err(ServiceError::Internal(_))),
            "{failed:?}"
        );
        assert_eq!(tree(&pages), files, "{kind}");
        let after = page(&app).await;
        assert_eq!(
            (after.id, after.status.as_str(), after.deleted_at),
            (old_id, "published", None)
        );
        assert_eq!(
            (after.current_revision_id, after.current_html_version_id),
            (before.current_revision_id, before.current_html_version_id)
        );
        let posts: i64 = sqlx::query_scalar("SELECT count(*) FROM posts")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
        assert_eq!(posts, 1);
        open_report(&app, &admin, &id).await;

        sqlx::query("DROP TRIGGER refuse_source")
            .execute(&app.db.write)
            .await
            .unwrap();
        confirm(&app, &admin, &id).await.unwrap();
        assert_ne!(tree(&pages), files, "{kind}");
    }
}

/// Confirm without the app-wide upload slot, which would run the confirms
/// one after the other: only the write transaction orders these.
async fn confirm_unslotted(app: &TestApp, actor: &User, id: &str) -> Result<Created, ServiceError> {
    static PERMITS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let parts = app.state.import_parts(jiff::tz::TimeZone::UTC);
    let permit = PERMITS.acquire().await.unwrap();
    import::confirm(&parts, actor, permit, id, Locale::En).await
}

/// The page changes kind while a confirm waits for the write connection: the
/// confirm must go by the page it finds then, not by the one before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiting_confirm_goes_by_the_page_at_its_turn() {
    for (kind, name, bytes) in [("html", "cv.html", HTML), ("text", "cv.md", MD)] {
        let app = std::sync::Arc::new(app_with(&[]).await);
        let admin = admin(&app).await;
        let first = about_post(&app, kind, true).await;
        let id = start(&app, &admin, name, bytes, Target::About)
            .await
            .unwrap();

        let mut tx = app.db.write.begin().await.unwrap();
        let waiting = tokio::spawn({
            let (app, admin) = (app.clone(), admin.clone());
            async move { confirm(&app, &admin, &id).await }
        });
        // Turns for the confirm to come as far as it can. Too few would
        // only make this test prove less, never fail.
        for _ in 0..500 {
            repo::about::find_post(&app.db.read).await.unwrap();
        }
        assert!(!waiting.is_finished());
        repo::posts::set_placement(&mut *tx, first, "about_old")
            .await
            .unwrap();
        repo::posts::set_deleted(&mut *tx, first, Some(PUBLISHED_AT))
            .await
            .unwrap();
        let second = match kind {
            "html" => repo::posts::insert(&mut *tx, admin.id).await,
            _ => repo::posts::insert_html(&mut *tx, admin.id).await,
        }
        .unwrap();
        repo::posts::set_placement(&mut *tx, second, "about")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let created = waiting.await.unwrap().unwrap();
        let page = page(&app).await;
        assert_eq!(page.id, created.post_id, "{kind}");
        assert_eq!(page.kind, kind);
        assert!(page.id != first && page.id != second, "{kind}");
        let replaced = post(&app, second).await;
        assert_eq!(replaced.placement, "about_old", "{kind}");
        assert!(replaced.deleted_at.is_some(), "{kind}");
    }
}

/// The order is up to the scheduler, so each start is raced a few times.
/// This shows that overlapping confirms end well; that each reads the page
/// at its turn is shown by the test above.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_confirms_keep_one_about_page() {
    for before in [None, Some("text"), Some("html")].repeat(4) {
        let app = app_with(&[]).await;
        let admin = admin(&app).await;
        if let Some(kind) = before {
            about_post(&app, kind, true).await;
        }
        let md = start(&app, &admin, "cv.md", MD, Target::About)
            .await
            .unwrap();
        let html = start(&app, &admin, "cv.html", HTML, Target::About)
            .await
            .unwrap();
        let (a, b) = tokio::join!(
            confirm_unslotted(&app, &admin, &md),
            confirm_unslotted(&app, &admin, &html)
        );
        let made = [a.unwrap().post_id, b.unwrap().post_id];

        let rows: Vec<(i64, String, String, bool)> = sqlx::query_as(
            "SELECT id, placement, status, deleted_at IS NOT NULL FROM posts ORDER BY id",
        )
        .fetch_all(&app.db.read)
        .await
        .unwrap();
        let (pages, rest): (Vec<_>, Vec<_>) = rows.iter().partition(|row| row.1 == "about");
        assert_eq!(pages.len(), 1, "{before:?}: {rows:?}");
        assert!(made.contains(&pages[0].0), "{before:?}: {rows:?}");
        let status = if before.is_some() {
            "published"
        } else {
            "draft"
        };
        assert_eq!((pages[0].2.as_str(), pages[0].3), (status, false));
        assert!(!rest.is_empty());
        for row in rest {
            assert_eq!(
                (row.1.as_str(), row.2.as_str(), row.3),
                ("about_old", "draft", true),
                "{before:?}: {rows:?}"
            );
        }
    }
}

#[tokio::test]
async fn confirm_clears_the_cache_without_the_client() {
    for (name, bytes) in [("cv.md", MD), ("cv.html", HTML)] {
        let app = app_with(&[]).await;
        let admin = admin(&app).await;
        about_post(&app, "text", true).await;
        let id = start(&app, &admin, name, bytes, Target::About)
            .await
            .unwrap();
        assert_eq!(get(&app, HOST, "/").await.0, StatusCode::OK);
        assert!(app.state.pages.bytes() > 0, "the home page is not cached");

        let parts = app.state.import_parts(jiff::tz::TimeZone::UTC);
        let permit = staging::upload_permit().await;
        // Polled once, then dropped, as when the client disconnects.
        let early = tokio::time::timeout(
            std::time::Duration::ZERO,
            import::confirm(&parts, &admin, permit, &id, Locale::En),
        )
        .await;
        assert!(early.is_err());
        // The confirm holds the upload slot until it ends.
        drop(staging::upload_permit().await);

        assert!(matches!(
            report(&app, &admin, &id).await.unwrap(),
            ReportState::Confirmed(_)
        ));
        assert_eq!(app.state.pages.bytes(), 0, "{name}");
    }
}

#[tokio::test]
async fn a_post_import_keeps_the_cache() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let id = start(&app, &admin, "note.md", MD, Target::Post)
        .await
        .unwrap();
    get(&app, HOST, "/").await;
    let cached = app.state.pages.bytes();
    assert!(cached > 0);
    confirm(&app, &admin, &id).await.unwrap();
    assert_eq!(app.state.pages.bytes(), cached);
}

#[tokio::test]
async fn stale_editor_cannot_touch_the_new_page() {
    let app = app_with(&[]).await;
    let admin = admin(&app).await;
    let old = about_post(&app, "text", true).await;
    put(&app, &admin, "cv.html", HTML).await;
    let live = page(&app).await;

    let draft = Draft {
        title: "Stale",
        summary: "",
        slug: None,
        content_json: DOC,
        tags: &[],
        cover_media_id: None,
    };
    let saved = posts::save(&app.db, &admin, old, &draft).await;
    assert!(
        matches!(saved, Err(ServiceError::Conflict("in_trash"))),
        "{saved:?}"
    );
    let saved = posts::autosave(&app.db, &admin, old, "Stale", DOC).await;
    assert!(
        matches!(saved, Err(ServiceError::Conflict("in_trash"))),
        "{saved:?}"
    );
    let published = posts::publish(&app.db, &admin, old).await;
    assert!(
        matches!(published, Err(ServiceError::Conflict("in_trash"))),
        "{published:?}"
    );

    let after = page(&app).await;
    assert_eq!(
        (after.id, after.title, after.updated_at),
        (live.id, live.title, live.updated_at)
    );
    assert_eq!(after.current_html_version_id, live.current_html_version_id);
    assert_eq!(post(&app, old).await.title, ABOUT_TITLE);
}
