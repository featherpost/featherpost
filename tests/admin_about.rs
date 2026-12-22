//! Blog › About: the empty section, the page's status and content, the CV
//! as PDF, and what the editor and the HTML post page leave out for it.

mod common;

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::*;
use featherpost::repo;
use featherpost::services::about::{self, PDF_MAX};
use featherpost::services::storage::DiskUsage;
use featherpost::services::users::User;
use tower::ServiceExt;

const HOST: &str = "localhost";
const ABOUT: &str = "/admin/blog/about";
const PDF: &[u8] = b"%PDF-1.4\nthe cv";
const MENU_ITEM: &str = r#"<a href="/about">"#;

async fn page(app: &TestApp, cookie: &str, path: &str) -> String {
    let (status, _, body) = get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

/// POST one of the section's forms (only the CSRF field).
async fn submit(app: &TestApp, cookie: &str, action: &str) -> Reply {
    let path = format!("{ABOUT}/{action}");
    post_form_from(
        app,
        HOST,
        &path,
        cookie,
        &format!("_csrf={CSRF}"),
        &[],
        None,
    )
    .await
}

async fn upload_pdf(app: &TestApp, cookie: &str, name: &str, bytes: &[u8]) -> Reply {
    let path = format!("{ABOUT}/pdf");
    post_multipart(app, HOST, &path, cookie, Some(CSRF), name, bytes).await
}

fn location(reply: &Reply) -> &str {
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    &reply.1["location"]
}

async fn admin(app: &TestApp) -> User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn stored(app: &TestApp) -> Option<about::Pdf> {
    let admin = admin(app).await;
    about::overview(&app.state.about_parts(), &admin)
        .await
        .unwrap()
        .pdf
}

/// Upload `bytes` as the page's content and confirm, as the two forms do.
async fn import(app: &TestApp, cookie: &str, name: &str, bytes: &[u8]) {
    let path = "/admin/import?target=about";
    let reply = post_multipart(app, HOST, path, cookie, Some(CSRF), name, bytes).await;
    let confirm = format!("{}/confirm", location(&reply));
    let body = format!("_csrf={CSRF}");
    let reply = post_form_from(app, HOST, &confirm, cookie, &body, &[], None).await;
    assert_eq!(location(&reply), "/admin/blog/about?saved=replaced");
}

/// Say the content changed after the PDF was last checked.
async fn make_stale(app: &TestApp) {
    sqlx::query(
        "UPDATE about_page SET content_changed_at = '2026-12-12T08:00:00.000Z', \
         pdf_checked_at = '2026-12-01T08:00:00.000Z' WHERE id = 1",
    )
    .execute(&app.db.write)
    .await
    .unwrap();
}

/// The part of `html` from the element with this `id` to the next `</section>`.
fn section<'a>(html: &'a str, id: &str) -> &'a str {
    let at = html
        .find(&format!(r#"id="{id}""#))
        .unwrap_or_else(|| panic!("no #{id}: {html}"));
    let end = html[at..].find("</section>").unwrap();
    &html[at..at + end]
}

/// No file of an upload is left in `tmp/upload/`.
fn assert_no_leftovers(app: &TestApp) {
    let dir = data_dir(app).join("tmp/upload");
    let left = std::fs::read_dir(&dir).map(Iterator::count).unwrap_or(0);
    assert_eq!(left, 0, "{}", dir.display());
}

#[tokio::test]
async fn empty_section() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, ABOUT).await;
    // The second item of the Blog menu.
    let info = body.find(r#"href="/admin/blog/info""#).unwrap();
    let item = r#"href="/admin/blog/about" aria-current="page""#;
    let about = body.find(item).unwrap();
    assert!(info < about && about < body.find(r#"href="/admin/blog/logo""#).unwrap());
    assert!(body.contains("No page yet"), "{body}");

    let card = section(&body, "about");
    assert!(card.contains(r#"action="/admin/import?target=about""#));
    assert!(card.contains(r#"<input type="hidden" name="target" value="about">"#));
    assert!(card.contains(r#"data-pick="folder""#), "{card}");
    assert!(card.contains(r#"form="about-write""#), "{card}");
    assert!(card.contains("Write it here"));
    assert!(body.contains(r#"id="about-write" method="post" action="/admin/blog/about/write""#));
    assert!(body.contains("import.js"));
    // The PDF comes after the page.
    assert!(!body.contains(r#"action="/admin/blog/about/pdf"#));
    for other in ["/admin/blog/info", "/admin/blog/logo"] {
        assert!(!page(&app, &cookie, other).await.contains("import.js"));
    }

    featherpost::services::users::set_preferences(&app.db, 1, Some("vi"), "system")
        .await
        .unwrap();
    let body = page(&app, &cookie, ABOUT).await;
    for text in ["Giới thiệu", "Nội dung trang", "Viết trực tiếp"] {
        assert!(body.contains(text), "{text}");
    }
}

#[tokio::test]
async fn write_opens_the_editor() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let first = submit(&app, &cookie, "write").await;
    let editor = location(&first).to_string();
    let id = repo::about::find_post(&app.db.read)
        .await
        .unwrap()
        .unwrap()
        .id;
    assert_eq!(editor, format!("/admin/posts/{id}/edit"));
    page(&app, &cookie, &editor).await;
    assert_eq!(location(&submit(&app, &cookie, "write").await), editor);
    // Without a title the page cannot go live: said in its card.
    let reply = submit(&app, &cookie, "publish").await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY);
    let card = section(&reply.2, "about");
    assert!(card.contains("Add a title before publishing."), "{card}");
    assert!(card.contains(r#"role="alert""#));
    assert!(card.contains("Untitled"));
}

#[tokio::test]
async fn draft_then_published() {
    for kind in ["text", "html"] {
        let app = app_with(&[]).await;
        let id = about_post(&app, kind, false).await;
        let cookie = signed_in(&app).await;
        let body = page(&app, &cookie, ABOUT).await;
        let card = section(&body, "about");
        assert!(card.contains(">Draft<"), "{card}");
        assert!(card.contains("localhost&#x2f;about"), "{card}");
        assert!(card.contains(r#"action="/admin/blog/about/preview" target="_blank""#));
        assert!(card.contains(r#"action="/admin/blog/about/publish""#));
        assert!(!card.contains("/unpublish"));
        assert!(!card.contains(r#"href="/about""#));
        let preview = submit(&app, &cookie, "preview").await;
        assert!(location(&preview).starts_with("/preview/"));
        page(&app, &cookie, location(&preview)).await;

        assert!(!page(&app, "", "/").await.contains(MENU_ITEM));
        assert!(app.state.pages.bytes() > 0, "the home page is cached");
        let reply = submit(&app, &cookie, "publish").await;
        assert_eq!(location(&reply), "/admin/blog/about?saved=published");
        page(&app, "", "/about").await;
        assert!(page(&app, "", "/").await.contains(MENU_ITEM));
        // Twice (another tab): the section shows the page as it is.
        assert_eq!(location(&submit(&app, &cookie, "publish").await), ABOUT);

        let body = page(&app, &cookie, "/admin/blog/about?saved=published").await;
        assert!(body.contains(r#"<p class="notice" role="status">Published."#));
        let card = section(&body, "about");
        assert!(card.contains(">Published<"), "{card}");
        assert!(card.contains(r#"href="/about" target="_blank" rel="noopener""#));
        assert!(card.contains(r#"action="/admin/blog/about/unpublish""#));
        assert!(!card.contains("/about/publish") && !card.contains("/about/preview"));

        let reply = submit(&app, &cookie, "unpublish").await;
        assert_eq!(location(&reply), "/admin/blog/about?saved=unpublished");
        assert_eq!(get(&app, HOST, "/about").await.0, StatusCode::NOT_FOUND);
        assert!(!page(&app, "", "/").await.contains(MENU_ITEM));
        let post = repo::posts::find(&app.db.read, id).await.unwrap().unwrap();
        assert_eq!(post.status, "draft");

        // The log says it was the About page, not "a post".
        let actions: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM audit_log WHERE target = ? \
             AND action LIKE '%publish%' ORDER BY id",
        )
        .bind(format!("post:{id}"))
        .fetch_all(&app.db.read)
        .await
        .unwrap();
        assert_eq!(actions, ["about.published", "about.unpublished"]);
        let log = page(&app, &cookie, "/admin/audit?kind=about").await;
        assert!(log.contains("Published the About page"), "{log}");
        assert!(log.contains("Took the About page off the blog"), "{log}");
    }
}

#[tokio::test]
async fn actions_need_a_page() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for action in ["publish", "unpublish", "preview"] {
        let reply = submit(&app, &cookie, action).await;
        assert_eq!(reply.0, StatusCode::NOT_FOUND, "{action}");
    }
}

#[tokio::test]
async fn split_mode_links_to_the_public_host() {
    let app = split_app().await;
    about_post(&app, "text", true).await;
    let cookie = signed_in(&app).await;
    let host = "admin.example.com";
    let headers: &[(&str, &[u8])] = &[("cookie", cookie.as_bytes())];
    let (_, _, body) = get_with(&app, host, ABOUT, headers).await;
    let card = section(&body, "about");
    assert!(card.contains("blog.example.com&#x2f;about"), "{card}");
    assert!(card.contains(r#"href="https://blog.example.com/about""#));
    let path = format!("{ABOUT}/preview");
    let form = format!("_csrf={CSRF}");
    let reply = post_form_from(&app, host, &path, &cookie, &form, &[], None).await;
    assert!(location(&reply).starts_with("https://blog.example.com/preview/"));
}

#[tokio::test]
async fn unknown_saved_values_show_nothing() {
    let app = app_with(&[]).await;
    about_post(&app, "text", false).await;
    let cookie = signed_in(&app).await;
    for value in ["nope", "logo", "site", "installed"] {
        let body = page(&app, &cookie, &format!("{ABOUT}?saved={value}")).await;
        assert!(!body.contains(r#"class="notice""#), "{value}");
    }
    for (value, text) in [
        ("replaced", "The page has the new content."),
        ("unpublished", "Unpublished."),
        ("pdf", "PDF saved."),
        ("pdf_removed", "PDF removed."),
        ("pdf_confirmed", "Noted: the PDF is still right."),
    ] {
        let body = page(&app, &cookie, &format!("{ABOUT}?saved={value}")).await;
        assert_eq!(body.matches(r#"class="notice""#).count(), 1, "{value}");
        assert!(body.contains(text), "{value}");
    }
}

#[tokio::test]
async fn content_row() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    import(&app, &cookie, "cv.md", b"# My CV\n\nMarkdown text\n").await;
    let id = repo::about::find_post(&app.db.read)
        .await
        .unwrap()
        .unwrap()
        .id;
    let body = page(&app, &cookie, ABOUT).await;
    let card = section(&body, "about");
    assert!(card.contains("<strong>cv.md</strong>"), "{card}");
    assert!(card.contains("Markdown · <time "), "{card}");
    assert!(card.contains(&format!(r#"href="/admin/posts/{id}/edit""#)));
    assert!(card.contains("Edit content") && !card.contains("Older versions"));
    assert!(card.contains(r#"href="/admin/import?target=about""#));
    assert!(card.contains("Upload a new version"));
    assert!(!card.contains("<form class=\"card import-drop"));

    // Edited since: the page's title stands for the file's name.
    let content = r#"{"type":"doc","content":[{"type":"paragraph"}]}"#;
    let form = serde_urlencoded::to_string([
        ("_csrf", CSRF),
        ("title", "Edited title"),
        ("content_json", content),
        ("action", "save"),
    ])
    .unwrap();
    let path = format!("/admin/posts/{id}");
    let reply = post_form_from(&app, HOST, &path, &cookie, &form, &[], None).await;
    location(&reply);
    let body = page(&app, &cookie, ABOUT).await;
    let card = section(&body, "about");
    assert!(card.contains("<strong>Edited title</strong>"), "{card}");
    assert!(!card.contains("cv.md"));

    // HTML: version, files and size, and its own page.
    let zip = zip_of(&[
        ("index.html".into(), b"<title>CV</title><p>Hi</p>".to_vec()),
        (
            "cv.css".into(),
            (0..4096u32).map(|n| (n * n / 7) as u8).collect(),
        ),
    ]);
    import(&app, &cookie, "cv-2026.zip", &zip).await;
    let id = repo::about::find_post(&app.db.read)
        .await
        .unwrap()
        .unwrap()
        .id;
    let body = page(&app, &cookie, ABOUT).await;
    let card = section(&body, "about");
    assert!(card.contains("<strong>cv-2026.zip</strong>"), "{card}");
    assert!(card.contains("HTML · version 1 · <time "), "{card}");
    assert!(card.contains("2 files · 4 KB"), "{card}");
    assert!(card.contains(&format!(r#"href="/admin/posts/{id}/html""#)));
    assert!(card.contains("Older versions") && !card.contains("Edit content"));
}

#[tokio::test]
async fn pdf_upload_replace_remove_confirm() {
    let app = app_with(&[]).await;
    about_post(&app, "html", true).await;
    let cookie = signed_in(&app).await;
    let card = async || {
        let body = page(&app, &cookie, ABOUT).await;
        section(&body, "cv-pdf").to_string()
    };
    let html = card().await;
    assert!(html.contains("Choose PDF") && !html.contains("/pdf/remove"));
    assert!(html.contains(r#"<span class="about-sample">Print &#x2f; Save as PDF</span>"#));
    assert!(html.contains("prints the way its own CSS says"), "{html}");

    let reply = upload_pdf(&app, &cookie, "minh-an.pdf", PDF).await;
    assert_eq!(location(&reply), "/admin/blog/about?saved=pdf#cv-pdf");
    assert_no_leftovers(&app);
    let html = card().await;
    assert!(html.contains("minh-an.pdf") && html.contains("15 B"));
    assert!(html.contains("Replace PDF") && html.contains("/pdf/remove"));
    assert!(html.contains(r#"<span class="about-sample">Download PDF</span> <span class="about-sample">Print page</span>"#), "{html}");
    assert!(!html.contains("its own CSS") && !html.contains("/pdf/confirm"));
    assert_eq!(get(&app, HOST, "/about/cv.pdf").await.0, StatusCode::OK);

    // Replaced under another name: the new file is the one served.
    upload_pdf(&app, &cookie, "new.pdf", b"%PDF-1.7 new").await;
    assert_eq!(stored(&app).await.unwrap().name, "new.pdf");
    assert_eq!(get(&app, HOST, "/about/cv.pdf").await.2, "%PDF-1.7 new");

    make_stale(&app).await;
    let html = card().await;
    assert!(html.contains("The page changed on <time "), "{html}");
    assert!(html.contains("2026-12-12"));
    assert!(html.contains("The PDF is still right"));
    let confirm = hidden_fields(&html, "pdf/confirm");
    let reply = send_form(&app, &cookie, "pdf/confirm", &confirm).await;
    let to = "/admin/blog/about?saved=pdf_confirmed#cv-pdf";
    assert_eq!(location(&reply), to);
    assert!(!card().await.contains("/pdf/confirm"));

    // Gone from the disk: said here, and readers get the print button.
    let sha256 = stored(&app).await.unwrap().sha256;
    let path = about::pdf_path(&data_dir(&app).join("pages"), &sha256);
    std::fs::remove_file(path).unwrap();
    let html = card().await;
    assert!(html.contains("The file is missing on the server"), "{html}");
    assert!(html.contains("new.pdf") && html.contains("Print &#x2f; Save as PDF"));

    let remove = hidden_fields(&html, "pdf/remove");
    let reply = send_form(&app, &cookie, "pdf/remove", &remove).await;
    let to = "/admin/blog/about?saved=pdf_removed#cv-pdf";
    assert_eq!(location(&reply), to);
    assert!(stored(&app).await.is_none());
    assert!(card().await.contains("Choose PDF"));
    // Nothing left to confirm (another tab): the card says so.
    let reply = send_form(&app, &cookie, "pdf/confirm", &confirm).await;
    assert_eq!(
        location(&reply),
        "/admin/blog/about?saved=pdf_changed#cv-pdf"
    );
}

#[tokio::test]
async fn refused_pdf_shows_in_its_card() {
    let app = app_with(&[]).await;
    about_post(&app, "text", false).await;
    let cookie = signed_in(&app).await;
    upload_pdf(&app, &cookie, "cv.pdf", PDF).await;
    let before = stored(&app).await.unwrap();

    let mut large = PDF.to_vec();
    large.resize(PDF_MAX as usize + 1, b'x');
    let mut over_the_body_limit = PDF.to_vec();
    over_the_body_limit.resize(PDF_MAX as usize + 2 * 1024 * 1024, b'x');
    let too_large = "The PDF is larger than 10 MB.";
    for (bytes, message) in [
        (b"hello".to_vec(), "The file is not a PDF."),
        (large, too_large),
        (over_the_body_limit, too_large),
        (Vec::new(), "No PDF arrived. Choose the file again."),
    ] {
        let reply = upload_pdf(&app, &cookie, "other.pdf", &bytes).await;
        assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY, "{message}");
        let card = section(&reply.2, "cv-pdf");
        let alert = format!(r#"<p class="alert" role="alert">{message}"#);
        assert!(card.contains(&alert), "{card}");
        assert!(card.contains("cv.pdf"));
        assert!(!section(&reply.2, "about").contains(r#"role="alert""#));
        assert_eq!(stored(&app).await.unwrap(), before);
        assert_no_leftovers(&app);
    }

    *app.state.disk_probe.write().unwrap() = Some(DiskUsage::new(100_000_000_000, 4_000_000_000));
    let reply = upload_pdf(&app, &cookie, "other.pdf", PDF).await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY);
    let card = section(&reply.2, "cv-pdf");
    assert!(card.contains("The disk is almost full (96%)."), "{card}");
    assert!(card.contains(r#"<a href="/admin/storage">"#));
    assert_eq!(stored(&app).await.unwrap(), before);

    // Reloading the address of a refusal leads back to the section.
    for action in ["pdf", "publish"] {
        let path = format!("{ABOUT}/{action}");
        let reply = get_with(&app, HOST, &path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(location(&reply), ABOUT);
    }
}

#[tokio::test]
async fn pdf_needs_the_token() {
    let app = app_with(&[]).await;
    about_post(&app, "text", false).await;
    let cookie = signed_in(&app).await;
    let path = format!("{ABOUT}/pdf");
    for token in [None, Some("wrong")] {
        let reply = post_multipart(&app, HOST, &path, &cookie, token, "cv.pdf", PDF).await;
        assert_eq!(reply.0, StatusCode::FORBIDDEN);
    }
    assert!(stored(&app).await.is_none());
}

/// A request body that notes when anybody reads it.
struct Watched(Arc<AtomicBool>);

impl http_body::Body for Watched {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        self.0.store(true, Ordering::SeqCst);
        Poll::Ready(None)
    }
}

#[tokio::test]
async fn editor_gets_404_before_the_body() {
    let app = app_with(&[]).await;
    about_post(&app, "text", false).await;
    let routes: Vec<_> = routes::registered_routes()
        .into_iter()
        .filter(|(_, path)| path.starts_with(&format!("{ABOUT}/")))
        .collect();
    assert!(routes.len() >= 7, "{routes:?}");
    let admin = signed_in(&app).await;
    let send = async |cookie: &str, method: &str, path: &str| {
        let read = Arc::new(AtomicBool::new(false));
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, "https://localhost")
            .header(header::COOKIE, cookie)
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=X")
            .body(Body::new(Watched(read.clone())))
            .unwrap();
        let status = app.router.clone().oneshot(req).await.unwrap().status();
        (status, read.load(Ordering::SeqCst))
    };
    // The watch works: an administrator's upload is read.
    let got = send(&admin, "POST", &format!("{ABOUT}/pdf")).await;
    assert_eq!(got, (StatusCode::FORBIDDEN, true));
    for role in ["editor", "author"] {
        let cookie = signed_in_as(&app, role).await;
        assert_eq!(
            send(&cookie, "GET", ABOUT).await,
            (StatusCode::NOT_FOUND, false)
        );
        for (method, path) in &routes {
            let got = send(&cookie, method, path).await;
            assert_eq!(
                got,
                (StatusCode::NOT_FOUND, false),
                "{role} {method} {path}"
            );
        }
    }
}

/// The editor or the HTML post page shows no control the page cannot use.
fn assert_reduced(kind: &str, body: &str) {
    for gone in [
        r#"name="slug""#,
        r#"name="tags""#,
        r#"name="cover_media_id""#,
        r#"value="schedule""#,
        r#"type="datetime-local""#,
        r#"type="radio""#,
        "/trash",
        "/cover",
        r#"class="back-link" href="/admin/posts""#,
    ] {
        assert!(!body.contains(gone), "{kind}: {gone}");
    }
}

#[tokio::test]
async fn editor_pages_hide_what_does_not_apply() {
    for (kind, place) in [("text", "edit"), ("html", "html")] {
        let app = app_with(&[]).await;
        let id = about_post(&app, kind, false).await;
        let cookie = signed_in(&app).await;
        let path = format!("/admin/posts/{id}/{place}");
        let body = page(&app, &cookie, &path).await;
        assert_reduced(kind, &body);
        assert!(body.contains(r#"class="back-link" href="/admin/blog/about""#));
        assert!(body.contains(r#"href="/admin/blog" aria-current="page""#));
        for kept in [r#"name="title""#, r#"name="summary""#, r#"value="publish""#] {
            assert!(body.contains(kept), "{kind}: {kept}");
        }

        // The form as the page sends it still saves and publishes.
        let mut fields = vec![
            ("_csrf", CSRF),
            ("title", "My CV"),
            ("summary", ""),
            ("action", "publish"),
        ];
        let target = if kind == "html" {
            assert!(body.contains(r#"<input type="hidden" name="display_mode" value="embedded">"#));
            fields.push(("display_mode", "embedded"));
            path.clone()
        } else {
            format!("/admin/posts/{id}")
        };
        let form = serde_urlencoded::to_string(&fields).unwrap();
        let reply = post_form_from(&app, HOST, &target, &cookie, &form, &[], None).await;
        assert_eq!(location(&reply), format!("{path}?saved=published"));
        let body = page(&app, &cookie, &path).await;
        assert!(body.contains(r#"value="unpublish""#), "{kind}");
        assert_reduced(kind, &body);
        if kind == "html" {
            assert!(
                body.contains(r#"href="&#x2f;about" target="_blank""#),
                "{body}"
            );
        }

        // A refused save shows the same reduced page.
        let long = "x".repeat(201);
        fields[1].1 = &long;
        let form = serde_urlencoded::to_string(&fields).unwrap();
        let reply = post_form_from(&app, HOST, &target, &cookie, &form, &[], None).await;
        assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_reduced(kind, &reply.2);
        assert!(reply.2.contains(r#"href="/admin/blog/about""#));
    }
    // An ordinary post keeps them all.
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, "/admin/posts/new").await;
    for kept in [
        r#"name="slug""#,
        r#"name="tags""#,
        r#"value="schedule""#,
        r#"class="back-link" href="/admin/posts""#,
    ] {
        assert!(body.contains(kept), "{kept}");
    }
}

/// Both languages: the page is called a page, with the section's words.
#[tokio::test]
async fn editor_pages_say_page_not_post() {
    for (kind, place) in [("text", "edit"), ("html", "html")] {
        let app = app_with(&[]).await;
        let id = about_post(&app, kind, false).await;
        let cookie = signed_in(&app).await;
        let path = format!("/admin/posts/{id}/{place}");
        for (language, publish, unpublish, gone) in [
            (
                "en",
                "Publish",
                "Unpublish",
                ["Post title", "Post text", "This post", "The post "],
            ),
            (
                "vi",
                "Đăng trang",
                "Gỡ khỏi blog",
                ["Tiêu đề bài viết", "Nội dung bài", "Gỡ bài", "Bài "],
            ),
        ] {
            featherpost::services::users::set_preferences(&app.db, 1, Some(language), "system")
                .await
                .unwrap();
            for (published, button) in [(false, publish), (true, unpublish)] {
                let status = if published { "published" } else { "draft" };
                sqlx::query("UPDATE posts SET status = ?1 WHERE id = ?2")
                    .bind(status)
                    .bind(id)
                    .execute(&app.db.write)
                    .await
                    .unwrap();
                for query in [
                    "",
                    "?saved=published",
                    "?saved=unpublished",
                    "?notice=already_published",
                    "?notice=not_published",
                ] {
                    let body = page(&app, &cookie, &format!("{path}{query}")).await;
                    // Without the navigation and the texts for editor.js.
                    let main = &body[body.find("<main").unwrap()..];
                    let main = &main[..main.find("</main>").unwrap()];
                    let main = main.split("<script").next().unwrap();
                    assert!(main.contains(button), "{kind} {language} {status}");
                    for text in gone {
                        assert!(!main.contains(text), "{kind} {language} {query}: {text}");
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn revisions_page_belongs_to_blog() {
    let app = app_with(&[]).await;
    let id = about_post(&app, "text", false).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, &format!("/admin/posts/{id}/revisions")).await;
    assert!(body.contains(r#"<a href="/admin/blog" aria-current="page" class="nav-item""#));
    assert!(body.contains(r#"<a href="/admin/more" aria-current="page" class="tab""#));
    assert!(!body.contains(r#"<a href="/admin/posts" aria-current="page" class="nav-item""#));
    assert!(body.contains(&format!(r#"href="/admin/posts/{id}/edit""#)));
}

/// On phones the section is under More: both steps of an import for the
/// page highlight that tab, and an ordinary import stays with Posts.
#[tokio::test]
async fn import_steps_belong_to_blog() {
    const BLOG: &str = r#"<a href="/admin/blog" aria-current="page" class="nav-item""#;
    const MORE: &str = r#"<a href="/admin/more" aria-current="page" class="tab""#;
    const POSTS: &str = r#"<a href="/admin/posts" aria-current="page" class="tab""#;
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for (step_one, about) in [
        ("/admin/import?target=about", true),
        ("/admin/import", false),
    ] {
        let reply =
            post_multipart(&app, HOST, step_one, &cookie, Some(CSRF), "cv.md", b"# CV").await;
        for path in [step_one, location(&reply)] {
            let body = page(&app, &cookie, path).await;
            assert_eq!(body.contains(BLOG), about, "{path}");
            assert_eq!(body.contains(MORE), about, "{path}");
            assert_eq!(body.contains(POSTS), !about, "{path}");
        }
    }
}

/// An uploaded theme may have no menu item for the page: only what every
/// theme does is stated, and the missing PDF is told for a draft too.
#[tokio::test]
async fn section_texts_hold_for_every_theme_and_state() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, ABOUT).await;
    assert!(body.contains("when the theme supports it"));
    // Dropping needs JavaScript: the text about it shows only with it.
    assert!(body.contains(r#"<h3 class="needs-js drop-wide">"#));

    about_post(&app, "text", true).await;
    let cookie = signed_in(&app).await;
    upload_pdf(&app, &cookie, "cv.pdf", PDF).await;
    let body = page(&app, &cookie, &format!("{ABOUT}?saved=published")).await;
    assert!(section(&body, "about").contains("readers can open it"));
    assert!(body.contains("Published. Readers can open the page now."));
    assert!(!body.contains("blog menu"), "no claim about the menu");
    let sha256 = stored(&app).await.unwrap().sha256;
    std::fs::remove_file(about::pdf_path(&data_dir(&app).join("pages"), &sha256)).unwrap();
    submit(&app, &cookie, "unpublish").await;
    let body = page(&app, &cookie, ABOUT).await;
    assert!(section(&body, "cv-pdf").contains("the page has the print button"));
}

/// The hidden fields of the section's form posting to `action`, as a form
/// body after the CSRF field.
fn hidden_fields(body: &str, action: &str) -> String {
    let start = body
        .find(&format!(r#"action="{ABOUT}/{action}""#))
        .unwrap_or_else(|| panic!("no form for {action}: {body}"));
    let form = &body[start..start + body[start..].find("</form>").unwrap()];
    let mut fields = vec![format!("_csrf={CSRF}")];
    for input in form.split("<input ").skip(1) {
        let attr = |name: &str| {
            let (_, rest) = input.split_once(&format!(r#"{name}=""#))?;
            Some(rest.split_once('"')?.0.to_string())
        };
        if let (Some(name), Some(value)) = (attr("name"), attr("value"))
            && name != "_csrf"
        {
            fields.push(format!("{name}={value}"));
        }
    }
    fields.join("&")
}

async fn send_form(app: &TestApp, cookie: &str, action: &str, body: &str) -> Reply {
    let path = format!("{ABOUT}/{action}");
    post_form_from(app, HOST, &path, cookie, body, &[], None).await
}

/// "Remove" and "The PDF is still right" act only on what their tab
/// showed: after a change in another tab, or from a form without the
/// fields, nothing changes and the card says why.
#[tokio::test]
async fn pdf_forms_from_an_old_tab_change_nothing() {
    let app = app_with(&[]).await;
    about_post(&app, "text", false).await;
    let cookie = signed_in(&app).await;
    let changed = "/admin/blog/about?saved=pdf_changed#cv-pdf";
    upload_pdf(&app, &cookie, "a.pdf", PDF).await;
    make_stale(&app).await;
    let old_tab = page(&app, &cookie, ABOUT).await;
    let old_remove = hidden_fields(&old_tab, "pdf/remove");
    let old_confirm = hidden_fields(&old_tab, "pdf/confirm");
    assert!(old_remove.contains("&pdf="), "{old_remove}");
    assert!(
        old_confirm.contains("&changed_at=2026-12-12T08:00:00.000Z"),
        "{old_confirm}"
    );

    // Another tab replaces the PDF.
    upload_pdf(&app, &cookie, "b.pdf", b"%PDF-1.7 b").await;
    make_stale(&app).await;
    for (action, body) in [("pdf/remove", &old_remove), ("pdf/confirm", &old_confirm)] {
        assert_eq!(
            location(&send_form(&app, &cookie, action, body).await),
            changed
        );
    }
    // Another tab changes the page.
    let tab = page(&app, &cookie, ABOUT).await;
    let confirm = hidden_fields(&tab, "pdf/confirm");
    sqlx::query("UPDATE about_page SET content_changed_at = '2026-12-13T08:00:00.000Z'")
        .execute(&app.db.write)
        .await
        .unwrap();
    let reply = send_form(&app, &cookie, "pdf/confirm", &confirm).await;
    assert_eq!(location(&reply), changed);
    // A form from before the fields existed.
    for action in ["pdf/remove", "pdf/confirm"] {
        assert_eq!(location(&submit(&app, &cookie, action).await), changed);
    }
    let pdf = stored(&app).await.unwrap();
    assert_eq!((pdf.name.as_str(), pdf.stale), ("b.pdf", true));

    for (lang, notice) in [
        ("en", "The PDF or the page changed in another tab"),
        ("vi", "PDF hoặc trang đã thay đổi ở một tab khác"),
    ] {
        let headers: &[(&str, &[u8])] = &[
            ("cookie", cookie.as_bytes()),
            ("accept-language", lang.as_bytes()),
        ];
        let (_, _, body) = get_with(&app, HOST, changed, headers).await;
        assert!(section(&body, "cv-pdf").contains(notice), "{lang}: {body}");
    }

    // The forms of the page as it is now work.
    let tab = page(&app, &cookie, ABOUT).await;
    let reply = send_form(
        &app,
        &cookie,
        "pdf/confirm",
        &hidden_fields(&tab, "pdf/confirm"),
    )
    .await;
    assert_eq!(
        location(&reply),
        "/admin/blog/about?saved=pdf_confirmed#cv-pdf"
    );
    let tab = page(&app, &cookie, ABOUT).await;
    let reply = send_form(
        &app,
        &cookie,
        "pdf/remove",
        &hidden_fields(&tab, "pdf/remove"),
    )
    .await;
    assert_eq!(
        location(&reply),
        "/admin/blog/about?saved=pdf_removed#cv-pdf"
    );
    assert!(stored(&app).await.is_none());
}

/// The placement, status and trash time of post `id`.
async fn placement(app: &TestApp, id: i64) -> (String, String, Option<String>) {
    sqlx::query_as("SELECT placement, status, deleted_at FROM posts WHERE id = ?")
        .bind(id)
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

/// "Delete page": asked first, then the page goes to the trash as a
/// draft, the PDF goes for good, and readers lose /about and the menu item.
#[tokio::test]
async fn delete_page_to_the_trash_and_the_pdf_for_good() {
    for kind in ["text", "html"] {
        let app = app_with(&[]).await;
        let id = about_post(&app, kind, true).await;
        let cookie = signed_in(&app).await;
        upload_pdf(&app, &cookie, "minh-an.pdf", PDF).await;
        let sha256 = stored(&app).await.unwrap().sha256;
        let file = about::pdf_path(&data_dir(&app).join("pages"), &sha256);
        assert!(file.exists());
        assert!(page(&app, "", "/").await.contains(MENU_ITEM));

        let body = page(&app, &cookie, ABOUT).await;
        let card = section(&body, "about");
        assert!(
            card.contains(r#"href="/admin/blog/about?delete#about-delete""#),
            "{card}"
        );
        assert!(card.contains("Delete page"));
        assert!(!body.contains(r#"id="about-delete""#) && !body.contains("has-sheet"));

        let ask = page(&app, &cookie, "/admin/blog/about?delete").await;
        assert!(ask.contains(r#"<body class="has-sheet">"#), "{ask}");
        let dialog = &ask[ask.find(r#"id="about-delete""#).unwrap()..];
        assert!(dialog.contains("Delete the About page?"));
        assert!(
            dialog.contains("<strong>minh-an.pdf</strong> is removed"),
            "{dialog}"
        );
        let form = hidden_fields(&ask, "delete");
        assert!(form.ends_with(&format!("&page={id}")), "{form}");

        let reply = send_form(&app, &cookie, "delete", &form).await;
        assert_eq!(location(&reply), "/admin/blog/about?saved=deleted");
        let (place, status, deleted_at) = placement(&app, id).await;
        assert_eq!((place.as_str(), status.as_str()), ("about_old", "draft"));
        assert!(deleted_at.is_some());
        assert!(stored(&app).await.is_none());
        assert!(!file.exists(), "{}", file.display());
        assert_eq!(get(&app, HOST, "/about").await.0, StatusCode::NOT_FOUND);
        assert_eq!(
            get(&app, HOST, "/about/cv.pdf").await.0,
            StatusCode::NOT_FOUND
        );
        assert!(!page(&app, "", "/").await.contains(MENU_ITEM));
        let (action, target): (String, String) =
            sqlx::query_as("SELECT action, target FROM audit_log ORDER BY id DESC LIMIT 1")
                .fetch_one(&app.db.read)
                .await
                .unwrap();
        assert_eq!(
            (action.as_str(), target),
            ("about.deleted", format!("post:{id}"))
        );

        // Back to the empty section, with the notice.
        let body = page(&app, &cookie, "/admin/blog/about?saved=deleted").await;
        assert!(body.contains(r#"<p class="notice notice-ok" role="status">About page deleted."#));
        assert!(section(&body, "about").contains(r#"data-import="upload""#));
        // Nothing to ask about any more.
        let body = page(&app, &cookie, "/admin/blog/about?delete").await;
        assert!(!body.contains(r#"id="about-delete""#) && !body.contains("has-sheet"));

        // Restored: an ordinary draft post.
        let admin = admin(&app).await;
        featherpost::services::posts::restore(&app.db, &admin, id)
            .await
            .unwrap();
        let (place, status, deleted_at) = placement(&app, id).await;
        assert_eq!(
            (place.as_str(), status.as_str(), deleted_at),
            ("post", "draft", None)
        );
        assert!(
            about::overview(&app.state.about_parts(), &admin)
                .await
                .unwrap()
                .content
                .is_none()
        );
    }
}

/// A delete form from a tab that showed another page, or no page field,
/// changes nothing. With no page at all there is nothing to do.
#[tokio::test]
async fn delete_from_an_old_tab_changes_nothing() {
    let app = app_with(&[]).await;
    let id = about_post(&app, "text", false).await;
    let cookie = signed_in(&app).await;
    let changed = "/admin/blog/about?saved=delete_changed";
    let other = format!("_csrf={CSRF}&page={}", id + 1);
    assert_eq!(
        location(&send_form(&app, &cookie, "delete", &other).await),
        changed
    );
    assert_eq!(location(&submit(&app, &cookie, "delete").await), changed);
    assert_eq!(placement(&app, id).await.0, "about");
    for (lang, notice) in [
        ("en", "The About page changed in another tab"),
        ("vi", "Trang Giới thiệu đã thay đổi ở một tab khác"),
    ] {
        let headers: &[(&str, &[u8])] = &[
            ("cookie", cookie.as_bytes()),
            ("accept-language", lang.as_bytes()),
        ];
        let (_, _, body) = get_with(&app, HOST, changed, headers).await;
        assert!(body.contains(notice), "{lang}: {body}");
    }

    let form = format!("_csrf={CSRF}&page={id}");
    let deleted = "/admin/blog/about?saved=deleted";
    assert_eq!(
        location(&send_form(&app, &cookie, "delete", &form).await),
        deleted
    );
    // Twice (another tab): already gone.
    assert_eq!(
        location(&send_form(&app, &cookie, "delete", &form).await),
        deleted
    );
    // Without the token: refused.
    let reply = send_form(&app, &cookie, "delete", &format!("page={id}")).await;
    assert_eq!(reply.0, StatusCode::FORBIDDEN);
    // Reloading the form's address leads back to the section.
    let reply = get_with(
        &app,
        HOST,
        &format!("{ABOUT}/delete"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(location(&reply), ABOUT);
}

/// Without a page: step 1 is the page's content, step 2 the PDF, which
/// waits for the page. A PDF dropped on step 1 is told where it goes.
#[tokio::test]
async fn empty_section_says_what_goes_where() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, ABOUT).await;
    let content = section(&body, "about");
    assert!(
        content.contains("Page content") && content.contains("Not the file to download:"),
        "{content}"
    );
    assert!(
        content.contains(r#"data-msg-pdf="{detail} is a PDF."#),
        "{content}"
    );
    let pdf = section(&body, "cv-pdf");
    assert!(
        pdf.contains(r#"aria-disabled="true""#) && pdf.contains("Optional"),
        "{pdf}"
    );
    assert!(
        pdf.contains(r#"<button class="button" type="button" disabled>"#),
        "{pdf}"
    );
    assert!(pdf.contains("once the page has content"));
    assert!(!pdf.contains("<form") && !pdf.contains("Delete page"));
    // Step 1 of the import of a post says nothing about a CV.
    assert!(
        !page(&app, &cookie, "/admin/import")
            .await
            .contains("data-msg-pdf")
    );

    let path = "/admin/import?target=about";
    let reply = post_multipart(&app, HOST, path, &cookie, Some(CSRF), "Minh An CV.pdf", PDF).await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        reply.2.contains("Minh An CV.pdf is a PDF. This box takes"),
        "{}",
        reply.2
    );
    // For a post, the usual message.
    let reply = post_multipart(
        &app,
        HOST,
        "/admin/import",
        &cookie,
        Some(CSRF),
        "cv.pdf",
        PDF,
    )
    .await;
    assert!(
        reply
            .2
            .contains("Choose a .md, .markdown, .html, .htm or .zip file.")
    );

    featherpost::services::users::set_preferences(&app.db, 1, Some("vi"), "system")
        .await
        .unwrap();
    let body = page(&app, &cookie, ABOUT).await;
    for text in [
        "Nội dung trang",
        "Không phải file tải về:",
        "File PDF",
        "Không bắt buộc",
        "(bước 1)",
    ] {
        assert!(body.contains(text), "{text}");
    }
}

/// "Button text" in the PDF card: saved, shown on the button and in the
/// admin's sample, refused past 40 characters with the text kept, reset
/// when empty, audited, and gone with the page.
#[tokio::test]
async fn the_download_button_text() {
    let app = app_with(&[]).await;
    let id = about_post(&app, "text", true).await;
    let cookie = signed_in(&app).await;
    let body = page(&app, &cookie, ABOUT).await;
    assert!(!body.contains("/pdf/label"), "no field without a PDF");
    upload_pdf(&app, &cookie, "a.pdf", PDF).await;
    let card = section(&page(&app, &cookie, ABOUT).await, "cv-pdf").to_string();
    assert!(
        card.contains(r#"action="/admin/blog/about/pdf/label#cv-pdf""#),
        "{card}"
    );
    assert!(
        card.contains(r#"maxlength="40" value="" placeholder="Download PDF""#),
        "{card}"
    );

    let reply = send_label(&app, &cookie, "  Download   portfolio ").await;
    assert_eq!(location(&reply), "/admin/blog/about?saved=pdf_label#cv-pdf");
    let body = page(&app, &cookie, "/admin/blog/about?saved=pdf_label").await;
    let card = section(&body, "cv-pdf");
    assert!(card.contains("Button text saved."), "{card}");
    assert!(card.contains(r#"value="Download portfolio""#), "{card}");
    assert!(
        card.contains(r#"<span class="about-sample">Download portfolio</span>"#),
        "{card}"
    );
    assert!(
        page(&app, "", "/about")
            .await
            .contains("Download portfolio</a>")
    );
    let (action, detail): (String, String) =
        sqlx::query_as("SELECT action, detail FROM audit_log ORDER BY id DESC LIMIT 1")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!(action, "about.pdf_label");
    assert!(detail.contains("Download portfolio"), "{detail}");

    // Too long: refused in the card, the typed text kept, nothing saved.
    let long = "x".repeat(41);
    let reply = send_label(&app, &cookie, &long).await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY);
    let card = section(&reply.2, "cv-pdf");
    assert!(
        card.contains("The button text is longer than 40 characters."),
        "{card}"
    );
    assert!(card.contains(&format!(r#"value="{long}""#)), "{card}");
    assert_eq!(
        stored(&app).await.unwrap().label.as_deref(),
        Some("Download portfolio")
    );

    // Kept when the PDF is replaced; empty means the theme's own.
    upload_pdf(&app, &cookie, "b.pdf", b"%PDF-1.7 b").await;
    assert_eq!(
        stored(&app).await.unwrap().label.as_deref(),
        Some("Download portfolio")
    );
    send_label(&app, &cookie, "   ").await;
    assert_eq!(stored(&app).await.unwrap().label, None);
    assert!(page(&app, "", "/about").await.contains("Download PDF</a>"));

    // Deleting the page forgets it.
    send_label(&app, &cookie, "Download CV").await;
    let form = format!("_csrf={CSRF}&page={id}");
    send_form(&app, &cookie, "delete", &form).await;
    let label: Option<String> = sqlx::query_scalar("SELECT pdf_label FROM about_page")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(label, None);
    // A form for it with no page: a 303 to the section.
    let reply = get_with(
        &app,
        HOST,
        &format!("{ABOUT}/pdf/label"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(location(&reply), ABOUT);
}

async fn send_label(app: &TestApp, cookie: &str, label: &str) -> Reply {
    let body = format!("_csrf={CSRF}&label={}", urlencode(label));
    send_form(app, cookie, "pdf/label", &body).await
}

/// Percent-encode a form value.
fn urlencode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}
