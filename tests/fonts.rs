//! Serving `/fonts/*` and adding the blog's fonts to every themed page.

mod common;

use axum::http::StatusCode;
use bytes::Bytes;
use common::*;
use featherpost::render::fonts::{self, inject_head};
use featherpost::repo;
use featherpost::security::preview::sign;
use featherpost::services::html_posts::{self, DisplayMode};
use featherpost::services::posts::{self, Draft};
use featherpost::services::staging;
use featherpost::services::users::User;
use fp_theme::SiteLanguage;

const BLOG: &str = "blog.example.com";
const ADMIN: &str = "admin.example.com";
const LORA: &str = "lora-latin-400-normal.woff2";

fn version() -> String {
    format!("{:016x}", fonts::catalog_version())
}

async fn set_setting(app: &TestApp, key: &str, value: &str) {
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)")
        .bind(key)
        .bind(serde_json::to_string(value).unwrap())
        .execute(&app.db.write)
        .await
        .unwrap();
    app.state.pages.clear();
}

async fn user(app: &TestApp) -> User {
    if repo::users::count(&app.db.read).await.unwrap() == 0 {
        featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
            .await
            .unwrap();
    }
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

fn doc() -> String {
    serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "Body"}]}
    ]})
    .to_string()
}

async fn published(app: &TestApp) -> i64 {
    let user = user(app).await;
    let content = doc();
    let id = posts::create_with(
        &app.db,
        &user,
        &Draft {
            title: "Fonts post",
            summary: "",
            slug: Some("fonts-post"),
            content_json: &content,
            tags: &["ha"],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    app.state.pages.clear();
    id
}

fn links(body: &str) -> usize {
    body.matches("/fonts/fonts.css?v=").count()
}

#[tokio::test]
async fn serves_a_font_file_with_its_cache_headers() {
    let app = app_with(&[]).await;
    let (status, headers, _) = get(&app, "localhost", &format!("/fonts/{LORA}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "font/woff2");
    assert_eq!(headers["cache-control"], "no-cache");
    let etag = headers["etag"].clone();

    let url = format!("/fonts/{LORA}?v={}", version());
    let (status, headers, _) = get(&app, "localhost", &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers["cache-control"],
        "public, max-age=31536000, immutable"
    );
    let (status, _, body) = get_with(
        &app,
        "localhost",
        &url,
        &[("if-none-match", etag.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
}

#[tokio::test]
async fn the_body_is_the_embedded_file() {
    let app = app_with(&[]).await;
    let face = fonts::file(LORA).unwrap();
    let res = {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        let req = Request::builder()
            .uri(format!("/fonts/{LORA}"))
            .header("host", "localhost")
            .body(Body::empty())
            .unwrap();
        app.router.clone().oneshot(req).await.unwrap()
    };
    use http_body_util::BodyExt;
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], face.bytes);
}

#[tokio::test]
async fn unknown_names_are_not_found() {
    let app = app_with(&[]).await;
    for path in [
        "/fonts/../Cargo.toml",
        "/fonts/nope.woff2",
        "/fonts/OFL-nope.txt",
        "/fonts/%2e%2e%2fCargo.toml",
    ] {
        let (status, _, _) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn serves_the_licence_text() {
    let app = app_with(&[]).await;
    let (status, headers, body) = get(&app, "localhost", "/fonts/OFL-lora.txt").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(body, fonts::license("lora").unwrap());
}

#[tokio::test]
async fn the_stylesheet_follows_the_choice_and_its_hash() {
    let app = app_with(&[]).await;
    set_setting(&app, "font_body", "Lora").await;
    let choice = featherpost::services::fonts::choice(&app.db).await.unwrap();
    let (status, headers, body) = get(&app, "localhost", &choice.stylesheet_url()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/css; charset=utf-8");
    assert_eq!(
        headers["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(headers["etag"], format!("\"{}\"", choice.hash()));
    assert_eq!(body, fonts::stylesheet(&choice));
    assert!(body.contains("--font-body"));

    let (status, headers, stale) = get(&app, "localhost", "/fonts/fonts.css?v=0000").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-cache");
    assert_eq!(stale, body);
    let (status, _, _) = get_with(
        &app,
        "localhost",
        "/fonts/fonts.css",
        &[("if-none-match", headers["etag"].as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn a_theme_preview_cookie_keeps_the_font_caching() {
    let app = app_with(&[]).await;
    let choice = featherpost::services::fonts::choice(&app.db).await.unwrap();
    let token = featherpost::security::preview::sign_theme(
        &app.state.preview_key,
        "default",
        jiff::Timestamp::now().as_second() + 600,
    );
    let cookie = format!("fp_theme_preview={token}");
    for path in [
        choice.stylesheet_url(),
        format!("/fonts/{LORA}?v={}", version()),
    ] {
        let (status, headers, _) =
            get_with(&app, "localhost", &path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(
            headers["cache-control"], "public, max-age=31536000, immutable",
            "{path}"
        );
    }
}

#[tokio::test]
async fn both_hosts_serve_fonts_without_a_session() {
    let app = split_app().await;
    for host in [BLOG, ADMIN] {
        let (status, headers, _) = get(&app, host, &format!("/fonts/{LORA}")).await;
        assert_eq!(status, StatusCode::OK, "{host}");
        assert_eq!(headers["content-type"], "font/woff2");
        let (status, headers, _) = get(&app, host, "/fonts/fonts.css").await;
        assert_eq!(status, StatusCode::OK, "{host}");
        assert_eq!(headers["content-type"], "text/css; charset=utf-8");
    }
}

#[tokio::test]
async fn every_themed_page_links_the_stylesheet_once_before_head_ends() {
    let app = app_with(&[]).await;
    let id = published(&app).await;
    let preview = format!(
        "/preview/{}",
        sign(
            &app.state.preview_key,
            id,
            jiff::Timestamp::now().as_second() + 600
        )
    );
    for path in [
        "/",
        "/posts/fonts-post",
        "/tags/ha",
        "/tags",
        "/search?q=fonts",
        "/nope",
        preview.as_str(),
    ] {
        let (_, _, body) = get(&app, "localhost", path).await;
        assert_eq!(links(&body), 1, "{path}: {body}");
        let link = body.find("/fonts/fonts.css?v=").unwrap();
        assert!(link < body.find("</head>").unwrap(), "{path}");
        let theme_css = body.find("/assets/default/").unwrap();
        assert!(theme_css < link, "{path}: after the theme's stylesheet");
    }
}

#[tokio::test]
async fn a_full_screen_html_post_has_no_font_links() {
    let app = split_app().await;
    let user = user(&app).await;
    let page = "<!doctype html><html><head><title>Demo</title></head><body><p>x</p></body></html>";
    let id = html_posts::create(
        &app.state.html_parts(),
        &user,
        "demo.html",
        Bytes::from(page),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    html_posts::set_display_mode(&app.state.html_parts(), &user, id, DisplayMode::Fullscreen)
        .await
        .unwrap();
    app.state.pages.clear();
    let (status, _, body) = get(&app, BLOG, "/posts/demo").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("/fonts/"), "{body}");
}

#[tokio::test]
async fn a_body_font_is_preloaded_for_the_blog_language() {
    let app = app_with(&[]).await;
    let (_, _, none) = get(&app, "localhost", "/").await;
    assert!(
        !none.contains("rel=\"preload\""),
        "no body font, no preload"
    );

    set_setting(&app, "font_body", "Lora").await;
    set_setting(&app, "site_language", "vi").await;
    let (_, _, vi) = get(&app, "localhost", "/").await;
    let preloads: Vec<&str> = vi.matches("rel=\"preload\"").collect();
    assert_eq!(preloads.len(), 2, "{vi}");
    let vietnamese = vi.find("lora-vietnamese-400-normal.woff2").unwrap();
    let latin = vi.find("lora-latin-400-normal.woff2").unwrap();
    let sheet = vi.find("/fonts/fonts.css?v=").unwrap();
    assert!(vietnamese < latin && latin < sheet, "{vi}");
    assert!(vi.contains("as=\"font\" type=\"font/woff2\" crossorigin"));

    set_setting(&app, "site_language", "en").await;
    let (_, _, en) = get(&app, "localhost", "/").await;
    assert_eq!(en.matches("rel=\"preload\"").count(), 1, "{en}");
    assert!(en.contains("lora-latin-400-normal.woff2"));
}

#[test]
fn inject_head_puts_the_links_before_the_first_head_end() {
    let html = "<HTML><HEAD><title>x</title></HEAD><body></body></HTML>";
    assert_eq!(
        inject_head(html, "<L>"),
        "<HTML><HEAD><title>x</title><L></HEAD><body></body></HTML>"
    );
    let commented = "<head><!-- </head> --><title>x</title></head><body></body>";
    assert_eq!(
        inject_head(commented, "<L>"),
        "<head><!-- </head> --><title>x</title><L></head><body></body>"
    );
    let bare = "<p>no head</p>";
    assert_eq!(inject_head(bare, "<L>"), bare);
}

#[test]
fn head_links_depend_on_the_language() {
    let lora = fonts::FontChoice {
        body: fonts::family("Lora"),
        ..Default::default()
    };
    assert_eq!(
        fonts::head_links(&lora, SiteLanguage::Vi)
            .matches("preload")
            .count(),
        2
    );
    assert_eq!(
        fonts::head_links(&lora, SiteLanguage::En)
            .matches("preload")
            .count(),
        1
    );
    let none = fonts::head_links(&fonts::FontChoice::default(), SiteLanguage::Vi);
    assert!(!none.contains("preload"));
    assert!(none.contains(&lora.stylesheet_url().replace(&lora.hash(), "")));
}
