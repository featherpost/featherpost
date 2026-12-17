//! The public About page: `/about`, its button, the PDF download, the menu
//! item and the sitemap entry, with the built-in theme and with a theme
//! that has no `about.html`, and the preview of a draft.

mod common;

use std::collections::HashMap;

use axum::http::{Method, StatusCode};
use common::*;
use featherpost::repo;
use featherpost::security::preview::sign;
use featherpost::services::users::User;
use featherpost::services::{about, staging, themes};
use featherpost::web::frame::{LISTENER_JS, listener_hash};

const HOST: &str = "localhost";
const BLOG: &str = "blog.example.com";
const PDF: &[u8] = b"%PDF-1.4\nthe cv";
const MENU_ITEM: &str = r#"<a href="/about">"#;
const CURRENT_ITEM: &str = r#"<a href="/about" aria-current="page">"#;

async fn admin(app: &TestApp) -> User {
    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn put_pdf(app: &TestApp, name: &str) {
    let admin = admin(app).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("upload");
    std::fs::write(&path, PDF).unwrap();
    about::set_pdf(&app.state.about_parts(), &admin, name, &path)
        .await
        .unwrap();
}

async fn vietnamese(app: &TestApp) {
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_language', '\"vi\"')")
        .execute(&app.db.write)
        .await
        .unwrap();
    app.state.pages.clear();
}

/// A page that answers `200`.
async fn page(app: &TestApp, host: &str, path: &str) -> (HashMap<String, String>, String) {
    let (status, headers, body) = get(app, host, path).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    (headers, body)
}

/// The reply without what differs between any two requests.
fn comparable((status, mut headers, body): Reply) -> (StatusCode, Vec<(String, String)>, String) {
    headers.remove("x-request-id");
    let mut headers: Vec<_> = headers.into_iter().collect();
    headers.sort();
    (status, headers, body)
}

/// The opening tag of the element whose class is or starts with `class`.
fn tag_with_class<'a>(html: &'a str, class: &str) -> &'a str {
    let at = html
        .find(&format!("class=\"{class}"))
        .unwrap_or_else(|| panic!("no {class}: {html}"));
    let start = html[..at].rfind('<').unwrap();
    let end = at + html[at..].find('>').unwrap();
    &html[start..=end]
}

/// The button's `<a …>` tag on a page of the built-in theme.
fn button(html: &str) -> &str {
    tag_with_class(html, "button about-button")
}

/// Install and activate a theme made before `about.html` and `nav.about`
/// existed.
async fn use_old_theme(app: &TestApp) {
    let mut files = theme_files("paper", "1.0.0");
    files.retain(|(path, _)| path != "templates/about.html");
    let base = files
        .iter()
        .find(|(path, _)| path == "templates/base.html")
        .map(|(_, bytes)| String::from_utf8(bytes.clone()).unwrap())
        .unwrap();
    let start = base.find("{% if nav.about %}").unwrap();
    let end = base.find("</nav>").unwrap();
    let base = format!("{}{}", &base[..start], &base[end..]);
    assert!(!base.contains("about"), "{base}");
    let files = with_file(files, "templates/base.html", &base);
    let admin = admin(app).await;
    themes::install(
        &app.state.theme_parts(),
        &admin,
        &zip_of(&files),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    themes::activate(&app.state.theme_parts(), &admin, "paper@1.0.0")
        .await
        .unwrap();
}

#[tokio::test]
async fn draft_is_404_and_menu_has_no_item() {
    for kind in ["text", "html"] {
        let app = app_with(&[]).await;
        let unknown = comparable(get(&app, HOST, "/nowhere").await);
        assert_eq!(unknown.0, StatusCode::NOT_FOUND);
        // No page at all, then a draft with a PDF: both like any other path.
        for path in ["/about", "/about/cv.pdf"] {
            assert_eq!(comparable(get(&app, HOST, path).await), unknown, "{path}");
        }
        about_post(&app, kind, false).await;
        put_pdf(&app, "cv.pdf").await;
        for path in ["/about", "/about/cv.pdf"] {
            assert_eq!(comparable(get(&app, HOST, path).await), unknown, "{path}");
        }
        let (_, home) = page(&app, HOST, "/").await;
        assert!(!home.contains("/about"), "{home}");
    }
}

#[tokio::test]
async fn menu_item_follows_publishing_on_cached_pages() {
    let app = app_with(&[]).await;
    let id = about_post(&app, "text", false).await;
    let cookie = signed_in(&app).await;
    let act = async |action: &str| {
        let content = r#"{"type":"doc","content":[{"type":"paragraph"}]}"#;
        let body = serde_urlencoded::to_string([
            ("_csrf", CSRF),
            ("title", ABOUT_TITLE),
            ("content_json", content),
            ("action", action),
        ])
        .unwrap();
        let path = format!("/admin/posts/{id}");
        let reply = post_form_from(&app, HOST, &path, &cookie, &body, &[], None).await;
        assert_eq!(reply.0, StatusCode::SEE_OTHER, "{action}: {}", reply.2);
    };

    assert!(!page(&app, HOST, "/").await.1.contains(MENU_ITEM));
    assert!(app.state.pages.bytes() > 0, "the home page is cached");
    act("publish").await;
    assert!(page(&app, HOST, "/").await.1.contains(MENU_ITEM));
    assert!(page(&app, HOST, "/about").await.1.contains(CURRENT_ITEM));
    assert!(app.state.pages.bytes() > 0, "the home page is cached");
    act("unpublish").await;
    assert!(!page(&app, HOST, "/").await.1.contains(MENU_ITEM));
    assert_eq!(get(&app, HOST, "/about").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn published_markdown_page() {
    let app = split_app().await;
    about_post(&app, "text", true).await;
    put_pdf(&app, "cv.pdf").await;
    let (headers, body) = page(&app, BLOG, "/about").await;

    let heading =
        format!("<h1 class=\"post-title\">{ABOUT_TITLE}</h1>\n<p class=\"about-action\">");
    assert!(body.contains(&heading), "{body}");
    assert_eq!(body.matches("<h1").count(), 1);
    assert!(body.contains("<p>zebra</p>"), "{body}");
    assert!(body.contains(CURRENT_ITEM), "{body}");
    assert_eq!(body.matches("aria-current=\"page\"").count(), 1);
    assert!(
        body.contains(r#"<link rel="canonical" href="https://blog.example.com/about">"#),
        "{body}"
    );
    for absent in [
        "2026-02-01",
        "February 1, 2026",
        "min read",
        "class=\"neighbours\"",
        "fp-html-frame",
        "fp-about-action",
        "<script",
    ] {
        assert!(!body.contains(absent), "{absent}: {body}");
    }
    assert!(headers["content-security-policy"].contains("script-src 'none'"));
    assert_eq!(headers["cache-control"], "no-cache");
    assert!(headers.contains_key("etag"));
}

#[tokio::test]
async fn published_html_page() {
    let single: &[(&str, &str)] = &[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", BLOG)];
    for (app, host, origin, source) in [
        (app_with(&[]).await, HOST, "/p", "'self'"),
        (app_with(single).await, BLOG, "/p", "'self'"),
        (
            split_app().await,
            BLOG,
            "https://pages.example.com",
            "https://pages.example.com",
        ),
    ] {
        let id = about_post(&app, "html", true).await;
        // Behind the services' back: the page is never shown full screen.
        sqlx::query("UPDATE posts SET display_mode = 'fullscreen' WHERE id = ?")
            .bind(id)
            .execute(&app.db.write)
            .await
            .unwrap();
        let (headers, body) = page(&app, host, "/about").await;
        assert!(
            body.contains("<h1 class=\"about-title\">About</h1>"),
            "{body}"
        );
        assert_eq!(body.matches("<h1").count(), 1);
        assert_eq!(body.matches("<iframe").count(), 1);
        let frame = format!(
            r#"<iframe src="{origin}/{id}/v1/index.html" sandbox="allow-scripts allow-popups allow-forms""#
        );
        assert!(body.contains(&frame), "{body}");
        assert!(body.contains(&format!("<script>{LISTENER_JS}</script>")));
        assert!(body.contains(CURRENT_ITEM));
        let csp = &headers["content-security-policy"];
        assert!(
            csp.contains(&format!("script-src {};", listener_hash())),
            "{csp}"
        );
        assert!(
            csp.contains(&format!("https://player.vimeo.com {source};")),
            "{csp}"
        );
        // A cache hit sends the same policy.
        let (hit, _) = page(&app, host, "/about").await;
        assert_eq!(&hit["content-security-policy"], csp);

        vietnamese(&app).await;
        let (_, body) = page(&app, host, "/about").await;
        assert!(
            body.contains("<h1 class=\"about-title\">Giới thiệu</h1>"),
            "{body}"
        );
    }
}

#[tokio::test]
async fn button_follows_the_pdf() {
    for kind in ["text", "html"] {
        let app = app_with(&[]).await;
        about_post(&app, kind, true).await;
        vietnamese(&app).await;

        let (_, body) = page(&app, HOST, "/about").await;
        assert!(body.contains("In &#x2f; Lưu PDF"), "{body}");
        assert!(!body.contains("Tải PDF") && !body.contains("about-print"));
        let print = button(&body);
        assert!(print.contains(r#"href="/about/print""#), "{print}");
        assert!(
            print.contains(r#"target="_blank" rel="noopener""#),
            "{print}"
        );

        put_pdf(&app, "cv.pdf").await;
        sqlx::query(
            "UPDATE about_page SET pdf_uploaded_at = '2026-12-01T05:00:00.000Z', pdf_size = 182000",
        )
        .execute(&app.db.write)
        .await
        .unwrap();
        let (_, body) = page(&app, HOST, "/about").await;
        assert!(body.contains("Tải PDF</a>"), "{body}");
        assert!(!body.contains("In &#x2f; Lưu PDF"));
        // The print version is the second button.
        let print = tag_with_class(&body, "button about-button about-print");
        assert!(
            print.contains(r#"href="/about/print" target="_blank" rel="noopener""#),
            "{print}"
        );
        assert!(body.contains("In trang</a>"), "{body}");
        // The owner's text replaces the theme's own, escaped.
        let owner = admin(&app).await;
        about::set_pdf_label(&app.state.about_parts(), &owner, "Tải <portfolio>")
            .await
            .unwrap();
        let (_, body) = page(&app, HOST, "/about").await;
        assert!(body.contains("Tải &lt;portfolio&gt;</a>"), "{body}");
        assert!(!body.contains("Tải PDF</a>"), "{body}");
        let download = button(&body);
        assert!(download.contains(r#"href="/about/cv.pdf""#), "{download}");
        assert!(!download.contains("target="), "{download}");
        assert!(
            body.contains("182 kB · cập nhật 1 tháng 12, 2026"),
            "{body}"
        );

        let admin = admin(&app).await;
        let parts = app.state.about_parts();
        let shown = about::overview(&parts, &admin).await.unwrap().pdf_shown();
        about::remove_pdf(&parts, &admin, &shown).await.unwrap();
        let (_, body) = page(&app, HOST, "/about").await;
        assert!(body.contains("In &#x2f; Lưu PDF"), "{body}");
    }
}

#[tokio::test]
async fn pdf_headers() {
    let app = split_app().await;
    about_post(&app, "text", true).await;
    put_pdf(&app, "cv.pdf").await;
    let (status, headers, bytes) = get_raw(&app, BLOG, "/about/cv.pdf").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, PDF);
    assert_eq!(headers["content-type"], "application/pdf");
    assert_eq!(headers["content-length"], PDF.len().to_string());
    assert!(headers["content-disposition"].starts_with("attachment; "));
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(
        headers["content-security-policy"],
        "default-src 'none'; sandbox"
    );
    assert_eq!(headers["cache-control"], "no-cache");
    assert_eq!(app.state.pages.bytes(), 0, "never in the page cache");

    let tag = headers["etag"].clone();
    let fresh = [("if-none-match", tag.as_bytes())];
    let (status, again, body) = get_with(&app, BLOG, "/about/cv.pdf", &fresh).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    for name in [
        "etag",
        "cache-control",
        "content-security-policy",
        "content-disposition",
        "x-content-type-options",
    ] {
        assert_eq!(again.get(name), headers.get(name), "{name}");
    }
    let old = [("if-none-match", b"\"0000\"".as_slice())];
    let (status, _, _) = get_with(&app, BLOG, "/about/cv.pdf", &old).await;
    assert_eq!(status, StatusCode::OK);
    // No range support: the whole file, and the header says so.
    let range = [("range", b"bytes=0-3".as_slice())];
    let (status, ranged, body) = get_with(&app, BLOG, "/about/cv.pdf", &range).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_bytes(), PDF);
    assert_eq!(ranged["accept-ranges"], "none");
    assert!(!ranged.contains_key("content-range"));
    let head = send(&app, Method::HEAD, BLOG, "/about/cv.pdf", &[], "", None).await;
    assert_eq!(head.0, StatusCode::OK);
    assert!(head.2.is_empty());
}

#[tokio::test]
async fn without_a_stored_pdf_the_download_is_404() {
    let app = app_with(&[]).await;
    about_post(&app, "text", true).await;
    let unknown = comparable(get(&app, HOST, "/nowhere").await);
    let download = comparable(get(&app, HOST, "/about/cv.pdf").await);
    assert_eq!(download, unknown);

    put_pdf(&app, "cv.pdf").await;
    let (_, path) = about::published_pdf(&app.state.about_parts())
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let download = comparable(get(&app, HOST, "/about/cv.pdf").await);
    assert_eq!(download, unknown);
    // The page offers what works.
    let (_, body) = page(&app, HOST, "/about").await;
    assert!(button(&body).contains("/about/print"), "{body}");
}

#[tokio::test]
async fn pdf_name_is_safe_in_the_header() {
    let app = app_with(&[]).await;
    about_post(&app, "text", true).await;
    let disposition = async |app: &TestApp| {
        let (status, headers, _) = get_raw(app, HOST, "/about/cv.pdf").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!headers.contains_key("x-evil"));
        headers["content-disposition"].clone()
    };
    for (name, expected) in [
        (
            "CV \"Huy\"\n.pdf",
            "attachment; filename=\"CV _Huy_.pdf\"; filename*=UTF-8''CV%20%22Huy%22.pdf",
        ),
        (
            "Hồ sơ.pdf",
            "attachment; filename=\"H_ s_.pdf\"; filename*=UTF-8''H%E1%BB%93%20s%C6%A1.pdf",
        ),
        (
            "../secret/CV.pdf",
            "attachment; filename=\"CV.pdf\"; filename*=UTF-8''CV.pdf",
        ),
    ] {
        put_pdf(&app, name).await;
        assert_eq!(disposition(&app).await, expected, "{name:?}");
    }
    // A name that did not go through the upload's cleaning (an old backup,
    // a hand-edited row) cannot break the header either.
    sqlx::query("UPDATE about_page SET pdf_name = ?")
        .bind("a\r\nX-Evil: 1\\\";x.pdf")
        .execute(&app.db.write)
        .await
        .unwrap();
    let value = disposition(&app).await;
    assert_eq!(value.matches('"').count(), 2, "{value}");
    assert!(!value.contains(['\r', '\n', '\\']), "{value}");
}

#[tokio::test]
async fn sitemap_lists_about_while_published() {
    let loc = "<loc>https://blog.example.com/about</loc>";
    for published in [true, false] {
        let app = split_app().await;
        about_post(&app, "text", published).await;
        let (_, body) = page(&app, BLOG, "/sitemap.xml").await;
        assert_eq!(body.matches(loc).count(), usize::from(published), "{body}");
    }
}

#[tokio::test]
async fn old_theme_shows_the_page_and_button() {
    for kind in ["text", "html"] {
        let app = app_with(&[]).await;
        let id = about_post(&app, kind, true).await;
        use_old_theme(&app).await;

        let (headers, body) = page(&app, HOST, "/about").await;
        assert!(
            body.contains("/assets/paper/"),
            "the uploaded theme: {body}"
        );
        assert!(
            body.contains(&format!("<h1 class=\"post-title\">{ABOUT_TITLE}</h1>")),
            "through post.html: {body}"
        );
        assert!(!body.contains(MENU_ITEM), "{body}");
        assert_eq!(body.matches("fp-about-action").count(), 1);
        let print = "<p class=\"fp-about-action\"><a href=\"/about/print\" target=\"_blank\" \
                     rel=\"noopener\">Print / Save as PDF</a></p>";
        let content = if kind == "html" {
            "<div class=\"fp-html-frame\"><iframe"
        } else {
            "<p>zebra</p>"
        };
        assert!(body.contains(&format!("{print}{content}")), "{body}");
        let listener = format!("</iframe></div><script>{LISTENER_JS}</script>");
        assert_eq!(body.contains(&listener), kind == "html");
        assert_eq!(
            headers["content-security-policy"].contains(listener_hash()),
            kind == "html"
        );

        put_pdf(&app, "cv.pdf").await;
        vietnamese(&app).await;
        let (_, body) = page(&app, HOST, "/about").await;
        let download = "<p class=\"fp-about-action\"><a href=\"/about/cv.pdf\">Tải PDF</a> \
                        <a href=\"/about/print\" target=\"_blank\" rel=\"noopener\">In trang</a></p>";
        assert!(body.contains(&format!("{download}{content}")), "{body}");

        // The preview has the same button, without an address.
        let (_, preview) = page(&app, HOST, &preview_path(&app, id)).await;
        let inert = "<p class=\"fp-about-action\"><a aria-disabled=\"true\">Tải PDF</a> \
                     <a aria-disabled=\"true\">In trang</a></p>";
        assert!(preview.contains(inert), "{preview}");
    }
}

fn preview_path(app: &TestApp, id: i64) -> String {
    let expires_at = jiff::Timestamp::now().as_second() + 600;
    format!("/preview/{}", sign(&app.state.preview_key, id, expires_at))
}

#[tokio::test]
async fn preview_shows_the_page() {
    for kind in ["text", "html"] {
        let app = app_with(&[]).await;
        let id = about_post(&app, kind, false).await;
        let path = preview_path(&app, id);
        let (headers, body) = page(&app, HOST, &path).await;
        assert!(body.contains("Preview, not published."), "{body}");
        assert!(body.contains("Print &#x2f; Save as PDF"), "{body}");
        assert!(!button(&body).contains("href"), "{body}");
        assert!(!body.contains("rel=\"canonical\""), "{body}");
        assert!(!body.contains("min read"), "{body}");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body.contains("<iframe src=\"/p/t/"), kind == "html");
        assert_eq!(
            headers["content-security-policy"].contains(listener_hash()),
            kind == "html"
        );

        // The PDF shows before the page is published.
        put_pdf(&app, "cv.pdf").await;
        let (_, body) = page(&app, HOST, &path).await;
        assert!(body.contains("Download PDF"), "{body}");
        assert!(!body.contains("/about/cv.pdf"), "{body}");
    }
}
