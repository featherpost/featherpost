//! The public About page: `/about`, the menu item and the sitemap entry, with the built-in theme and with a theme
//! that has no `about.html`, and the preview of a draft.

mod common;

use std::collections::HashMap;

use axum::http::StatusCode;
use common::*;
use featherpost::repo;
use featherpost::security::preview::sign;
use featherpost::services::users::User;
use featherpost::services::{staging, themes};
use featherpost::web::frame::{LISTENER_JS, listener_hash};

const HOST: &str = "localhost";
const BLOG: &str = "blog.example.com";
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
        // No page at all, then a draft: both like any other path.
        for path in ["/about", "/about/cv.pdf"] {
            assert_eq!(comparable(get(&app, HOST, path).await), unknown, "{path}");
        }
        about_post(&app, kind, false).await;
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
    let (headers, body) = page(&app, BLOG, "/about").await;

    let heading = format!("<h1 class=\"post-title\">{ABOUT_TITLE}</h1>");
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
        "about-action",
        "/about/print",
        "cv.pdf",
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
async fn old_theme_shows_the_page() {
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
        assert!(!body.contains("about-action"), "{body}");
        let content = if kind == "html" {
            "<div class=\"fp-html-frame\"><iframe"
        } else {
            "<p>zebra</p>"
        };
        assert!(body.contains(content), "{body}");
        let listener = format!("</iframe></div><script>{LISTENER_JS}</script>");
        assert_eq!(body.contains(&listener), kind == "html");
        assert_eq!(
            headers["content-security-policy"].contains(listener_hash()),
            kind == "html"
        );
        page(&app, HOST, &preview_path(&app, id)).await;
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
        assert!(!body.contains("about-action"), "{body}");
        assert!(!body.contains("rel=\"canonical\""), "{body}");
        assert!(!body.contains("min read"), "{body}");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body.contains("<iframe src=\"/p/t/"), kind == "html");
        assert_eq!(
            headers["content-security-policy"].contains(listener_hash()),
            kind == "html"
        );
    }
}

/// The print version is gone: its address answers like an unknown one.
#[tokio::test]
async fn there_is_no_print_version() {
    let app = app_with(&[]).await;
    about_post(&app, "text", true).await;
    let unknown = comparable(get(&app, HOST, "/nowhere").await);
    let print = comparable(get(&app, HOST, "/about/print").await);
    assert_eq!(print, unknown);
}
