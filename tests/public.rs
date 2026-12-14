//! Public blog: theme assets and pages.

mod common;

use axum::http::StatusCode;
use common::*;

/// The stylesheet URL the home page links to.
async fn stylesheet_url(app: &TestApp) -> String {
    let (status, _, body) = get(app, "localhost", "/").await;
    assert_eq!(status, StatusCode::OK);
    let link = body
        .find(r#"<link rel="stylesheet" href=""#)
        .expect("home links the stylesheet");
    let start = link
        + body[link..]
            .find("/assets/default/")
            .expect("hashed stylesheet URL");
    let end = start + body[start..].find('"').unwrap();
    let url = body[start..end].to_string();
    assert!(url.ends_with("/style.css"), "{url}");
    url
}

#[tokio::test]
async fn theme_asset_is_immutable() {
    let app = app_with(&[]).await;
    let url = stylesheet_url(&app).await;
    let (status, headers, body) = get(&app, "localhost", &url).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["cache-control"].contains("immutable"));
    assert_eq!(headers["content-type"], "text/css; charset=utf-8");
    assert!(!body.is_empty());
    // The theme ships no fonts: the app's stylesheet provides them.
    assert!(!body.contains("@font-face"));
    assert!(!body.contains("fonts/"));
}

#[tokio::test]
async fn theme_asset_wrong_hash_is_404() {
    let app = app_with(&[]).await;
    let url = stylesheet_url(&app).await;
    let hash = url.split('/').nth(3).unwrap();
    assert_eq!(hash.len(), 8);
    let wrong = if hash == "00000000" {
        "11111111"
    } else {
        "00000000"
    };
    for path in [
        url.replace(hash, wrong),
        "/assets/default/00000000/nope.css".to_string(),
        url.replace("/default/", "/other/"),
    ] {
        let (status, _, _) = get(&app, "localhost", &path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn theme_asset_path_traversal_is_404() {
    let app = app_with(&[]).await;
    let url = stylesheet_url(&app).await;
    let hash = url.split('/').nth(3).unwrap();
    for path in [
        format!("/assets/default/{hash}/../theme.toml"),
        format!("/assets/default/{hash}/%2e%2e/theme.toml"),
        format!("/assets/default/{hash}/../templates/base.html"),
        format!("/assets/default/{hash}/style.css%00"),
    ] {
        let (status, _, _) = get(&app, "localhost", &path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn home_uses_site_language() {
    let app = app_with(&[]).await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(body.contains(r#"<html lang="en">"#));
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_language', '\"vi\"')")
        .execute(&app.db.write)
        .await
        .unwrap();
    app.state.pages.clear();
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(body.contains(r#"<html lang="vi">"#));
    assert!(body.contains("Bài viết"));
}

#[tokio::test]
async fn pages_get_the_default_theme_options() {
    let app = app_with(&[]).await;
    for path in ["/", "/tags", "/search", "/missing"] {
        let (_, _, body) = get(&app, "localhost", path).await;
        assert!(
            body.contains("<style>:root{--accent:#15171c}</style>"),
            "{path}: {body}"
        );
    }
}

// ---- Home, paging and post pages ----

use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;

const PUBLIC_CSP: &str = "default-src 'self'; script-src 'none'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; font-src 'self'; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'self'";

async fn author(app: &TestApp) -> User {
    services_admin(app).await;
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

async fn services_admin(app: &TestApp) {
    if repo::users::count(&app.db.read).await.unwrap() == 0 {
        featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
            .await
            .unwrap();
    }
}

fn doc(blocks: serde_json::Value) -> String {
    serde_json::json!({"type": "doc", "content": blocks}).to_string()
}

fn paragraph(text: &str) -> serde_json::Value {
    serde_json::json!({"type": "paragraph", "content": [{"type": "text", "text": text}]})
}

fn heading(text: &str) -> serde_json::Value {
    serde_json::json!({"type": "heading", "attrs": {"level": 2},
        "content": [{"type": "text", "text": text}]})
}

/// Save a draft with `title`, a paragraph `text` and `tags`.
async fn draft(app: &TestApp, title: &str, content: &str, tags: &[&str]) -> i64 {
    let user = author(app).await;
    posts::create_with(
        &app.db,
        &user,
        &Draft {
            title,
            summary: "",
            slug: None,
            content_json: content,
            tags,
            cover_media_id: None,
        },
    )
    .await
    .unwrap()
}

/// Publish a post dated `minute` minutes after a fixed time (newer = larger).
async fn published(app: &TestApp, title: &str, minute: i64, tags: &[&str]) -> i64 {
    let id = draft(
        app,
        title,
        &doc(serde_json::json!([paragraph("Body text")])),
        tags,
    )
    .await;
    let user = author(app).await;
    posts::publish(&app.db, &user, id).await.unwrap();
    set_date(app, id, minute).await;
    id
}

async fn set_date(app: &TestApp, id: i64, minute: i64) {
    let stamp = jiff::Timestamp::from_second(1_796_000_000 + minute * 60).unwrap();
    sqlx::query("UPDATE posts SET published_at = ? WHERE id = ?")
        .bind(featherpost::db::timestamp(stamp))
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
}

/// Change a setting directly, then drop the page cache as a write through
/// the admin would.
async fn set_setting(app: &TestApp, key: &str, value: &str) {
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)")
        .bind(key)
        .bind(serde_json::to_string(value).unwrap())
        .execute(&app.db.write)
        .await
        .unwrap();
    app.state.pages.clear();
}

#[tokio::test]
async fn home_lists_published_newest_first() {
    let app = app_with(&[]).await;
    published(&app, "Oldest post", 1, &[]).await;
    published(&app, "Newest post", 3, &["rust"]).await;
    published(&app, "Middle post", 2, &[]).await;
    draft(
        &app,
        "Draft post",
        &doc(serde_json::json!([paragraph("x")])),
        &[],
    )
    .await;
    let trashed = published(&app, "Trashed post", 4, &[]).await;
    posts::trash(&app.db, &author(&app).await, trashed)
        .await
        .unwrap();

    let (status, _, body) = get(&app, "localhost", "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("Draft post"));
    assert!(!body.contains("Trashed post"));
    let newest = body.find("Newest post").unwrap();
    let middle = body.find("Middle post").unwrap();
    let oldest = body.find("Oldest post").unwrap();
    assert!(newest < middle && middle < oldest);
    let lead = body.find(r#"class="lead""#).unwrap();
    let latest = body.find("Latest posts").unwrap();
    assert!(lead < newest && newest < latest && latest < middle);
    assert_eq!(body.matches("Newest post").count(), 1, "lead not repeated");
    // Sidebar tag chip.
    assert!(body.contains(r#"href="/tags/rust""#));
}

#[tokio::test]
async fn empty_blog_home() {
    let app = app_with(&[]).await;
    let (status, _, body) = get(&app, "localhost", "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("No posts yet."));
    set_setting(&app, "site_language", "vi").await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(body.contains("Chưa có bài viết nào."));
}

#[tokio::test]
async fn paging_edges() {
    let app = app_with(&[]).await;
    for i in 0..11 {
        published(&app, &format!("Post number {i:02}"), i, &[]).await;
    }
    let (status, headers, _) = get(&app, "localhost", "/page/1").await;
    assert_eq!(status, StatusCode::MOVED_PERMANENTLY);
    assert_eq!(headers["location"], "/posts");
    for path in [
        "/page/0",
        "/page/abc",
        "/page/99999999999999999999",
        "/page/3",
        "/page/02",
        "/page/-1",
    ] {
        let (status, headers, body) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(headers["cache-control"], "no-store", "{path}");
        assert!(body.contains("Page not found"), "{path}");
    }
    let (_, _, home) = get(&app, "localhost", "/").await;
    assert_eq!(home.matches("Post number").count(), 10);
    assert!(home.contains(r#"href="/page/2""#));
    let (status, _, body) = get(&app, "localhost", "/page/2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.matches("Post number").count(), 1);
    assert!(body.contains("Post number 00"));
    assert!(body.contains(r#"href="/""#));
    assert!(!body.contains(r#"class="lead""#));
}

#[tokio::test]
async fn post_page_renders_body_toc_and_neighbours() {
    let app = app_with(&[]).await;
    let user = author(&app).await;
    published(&app, "Before", 1, &[]).await;
    let content = doc(serde_json::json!([
        heading("First part"),
        paragraph("Hello readers"),
        heading("Second part"),
        paragraph("More"),
    ]));
    let id = draft(&app, "Middle", &content, &["Hà Nội"]).await;
    posts::publish(&app.db, &user, id).await.unwrap();
    set_date(&app, id, 2).await;
    published(&app, "After", 3, &[]).await;

    let (status, _, body) = get(&app, "localhost", "/posts/middle").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("<title>Middle · Featherpost</title>"),
        "{body}"
    );
    assert!(body.contains("Hello readers"));
    assert!(body.contains(r#"href="/tags/ha-noi""#));
    assert!(body.contains("#Hà Nội"));
    assert!(body.contains("1 min read"));
    assert!(body.contains("Contents"));
    assert!(body.contains(r##"href="#h-first-part""##));
    assert!(body.contains(r##"href="#h-second-part""##));
    assert!(body.contains(r#"href="/posts/before""#));
    assert!(body.contains(r#"href="/posts/after""#));
    assert!(body.contains(r#"<meta property="og:type" content="article">"#));
    assert!(body.contains(r#"<link rel="canonical" href="http://localhost/posts/middle">"#));

    // One heading only: no table of contents.
    let (_, _, before) = get(&app, "localhost", "/posts/before").await;
    assert!(!before.contains("Contents"));
}

#[tokio::test]
async fn unparseable_published_at_degrades_instead_of_failing() {
    let app = app_with(&[]).await;
    let id = published(&app, "Odd date", 1, &[]).await;
    sqlx::query("UPDATE posts SET published_at = ? WHERE id = ?")
        .bind("not a date")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    app.state.pages.clear();
    for path in ["/", "/posts/odd-date"] {
        let (status, _, body) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(body.contains("Odd date"), "{path}");
        assert!(body.contains("not a date"), "{path}");
    }
}

#[tokio::test]
async fn post_page_escapes_title_and_tags() {
    let app = app_with(&[]).await;
    let user = author(&app).await;
    let id = posts::create_with(
        &app.db,
        &user,
        &Draft {
            title: r#"<b>&"x"</b>"#,
            summary: "",
            slug: Some("escaped"),
            content_json: &doc(serde_json::json!([paragraph("x")])),
            tags: &["a<b"],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    let (status, _, body) = get(&app, "localhost", "/posts/escaped").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("<b>"), "{body}");
    assert!(!body.contains("a<b"));
    // Whether `/` is escaped is the template engine's business.
    let body = body.replace("&#x2f;", "/");
    let title = "&lt;b&gt;&amp;&quot;x&quot;&lt;/b&gt;";
    assert!(body.contains(&format!("<title>{title} · Featherpost</title>")));
    assert!(body.contains(&format!(r#"<meta property="og:title" content="{title}">"#)));
    assert!(body.contains(&format!("{title}</h1>")));
    assert!(body.contains("#a&lt;b</a>"));
    let (_, _, home) = get(&app, "localhost", "/").await;
    assert!(!home.contains("<b>&"));
    assert!(home.replace("&#x2f;", "/").contains(title));
}

#[tokio::test]
async fn draft_scheduled_trashed_posts_are_404() {
    let app = app_with(&[]).await;
    let user = author(&app).await;
    let body = doc(serde_json::json!([paragraph("x")]));
    draft(&app, "Just a draft", &body, &[]).await;
    let scheduled = draft(&app, "Later", &body, &[]).await;
    let now: jiff::Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
    posts::schedule(
        &app.db,
        &user,
        scheduled,
        now + jiff::SignedDuration::from_hours(1),
        now,
    )
    .await
    .unwrap();
    let trashed = published(&app, "Gone", 1, &[]).await;
    posts::trash(&app.db, &user, trashed).await.unwrap();
    for path in [
        "/posts/just-a-draft",
        "/posts/later",
        "/posts/gone",
        "/posts/nope",
    ] {
        let (status, headers, body) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(headers["cache-control"], "no-store", "{path}");
        assert!(body.contains("Page not found"), "{path}");
        assert!(!body.contains("Just a draft") && !body.contains("Gone"));
    }
}

#[tokio::test]
async fn slug_edges() {
    let app = app_with(&[]).await;
    published(&app, "Upper Case", 1, &[]).await;
    let (status, _, _) = get(&app, "localhost", "/posts/upper-case").await;
    assert_eq!(status, StatusCode::OK);
    for path in [
        "/posts/UPPER-CASE",
        "/posts/upper-case/",
        "/posts/x/",
        "/posts/",
    ] {
        let (status, _, _) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn public_headers_present() {
    let app = app_with(&[]).await;
    published(&app, "Hello", 1, &[]).await;
    for path in ["/", "/posts/hello"] {
        let (status, headers, body) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-security-policy"], PUBLIC_CSP, "{path}");
        assert_eq!(headers["cache-control"], "no-cache", "{path}");
        let etag = headers["etag"].clone();
        assert!(
            etag.starts_with('"') && etag.ends_with('"') && etag.len() == 18,
            "{etag}"
        );
        let (status, headers, again) = get_with(
            &app,
            "localhost",
            path,
            &[("if-none-match", etag.as_bytes())],
        )
        .await;
        assert_eq!(status, StatusCode::NOT_MODIFIED, "{path}");
        assert!(again.is_empty());
        assert_eq!(headers["etag"], etag);
        // A different tag gets the full page.
        let (status, _, full) = get_with(
            &app,
            "localhost",
            path,
            &[("if-none-match", b"\"0000000000000000\"")],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(full, body);
    }
    let (_, headers, _) = get(&app, "localhost", "/nope").await;
    assert_eq!(headers["content-security-policy"], PUBLIC_CSP);
    assert_eq!(headers["cache-control"], "no-store");
    assert!(!headers.contains_key("etag"));
    let (status, headers, _) = get(&app, "localhost", "/assets/default/00000000/style.css").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["cache-control"], "no-store");
}

#[tokio::test]
async fn public_pages_have_no_script() {
    let app = app_with(&[]).await;
    published(&app, "Hello", 1, &["tag"]).await;
    for path in ["/", "/posts/hello", "/nope"] {
        let (_, _, body) = get(&app, "localhost", path).await;
        assert!(!body.contains("<script"), "{path}");
        assert!(!has_on_attribute(&body), "{path}");
    }
}

#[tokio::test]
async fn site_language_switches_copy() {
    let app = app_with(&[]).await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(body.contains(r#"<html lang="en">"#));
    assert!(body.contains("Latest posts"));
    set_setting(&app, "site_language", "vi").await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(body.contains(r#"<html lang="vi">"#));
    assert!(body.contains("Bài mới"));
}

#[tokio::test]
async fn admin_routes_keep_admin_csp() {
    let app = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", "myblog.test")]).await;
    let (_, headers, _) = get(&app, "myblog.test", "/").await;
    assert_eq!(headers["content-security-policy"], PUBLIC_CSP);
    for path in [
        "/admin/login",
        "/admin/no-such-page",
        "/api/v1/nope",
        "/healthz",
    ] {
        let (_, headers, _) = get(&app, "myblog.test", path).await;
        assert_ne!(
            headers.get("content-security-policy").map(String::as_str),
            Some(PUBLIC_CSP),
            "{path}"
        );
    }
    let (_, headers, _) = get(&app, "myblog.test", "/admin/login").await;
    assert!(headers["content-security-policy"].contains("frame-ancestors 'none'"));
}

/// True when `html` matches `\son[a-z]+=` (an event handler attribute).
fn has_on_attribute(html: &str) -> bool {
    let bytes = html.as_bytes();
    (0..bytes.len()).any(|i| {
        if !bytes[i].is_ascii_whitespace() || !html[i + 1..].starts_with("on") {
            return false;
        }
        let rest = &bytes[i + 3..];
        let letters = rest.iter().take_while(|b| b.is_ascii_lowercase()).count();
        letters > 0 && rest.get(letters) == Some(&b'=')
    })
}

#[test]
fn on_attribute_check_works() {
    assert!(has_on_attribute(r#"<img src=x onerror=y>"#));
    assert!(has_on_attribute("<a\nonclick=\"x\">"));
    assert!(!has_on_attribute("<p>read on: online</p>"));
}

#[tokio::test]
async fn tag_page_lists_only_published() {
    let app = app_with(&[]).await;
    published(&app, "Visible rust post", 1, &["Rust"]).await;
    published(&app, "Other post", 2, &["go"]).await;
    draft(
        &app,
        "Hidden rust draft",
        &doc(serde_json::json!([paragraph("x")])),
        &["rust"],
    )
    .await;
    let (status, headers, body) = get(&app, "localhost", "/tags/rust").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-cache");
    assert!(body.contains("Posts tagged “Rust”"));
    assert!(body.contains("Visible rust post"));
    assert!(!body.contains("Hidden rust draft"));
    assert!(!body.contains("Other post"));
    // Row headings sit one level below the page's h1.
    assert!(body.contains(r#"<h2 class="post-row-title">"#));
    assert!(!body.contains("<h3"));
}

#[tokio::test]
async fn tag_used_only_by_drafts_is_404() {
    let app = app_with(&[]).await;
    draft(
        &app,
        "Secret draft",
        &doc(serde_json::json!([paragraph("x")])),
        &["secret"],
    )
    .await;
    let (status, headers, body) = get(&app, "localhost", "/tags/secret").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["cache-control"], "no-store");
    assert!(!body.contains("Secret draft"));
    let (status, _, _) = get(&app, "localhost", "/tags/never-seen").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn tag_slug_edges() {
    let app = app_with(&[]).await;
    for i in 0..11 {
        published(&app, &format!("Hanoi post {i:02}"), i, &["Hà Nội"]).await;
    }
    let (status, _, body) = get(&app, "localhost", "/tags/ha-noi").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Hà Nội"));
    assert!(body.contains(r#"href="/tags/ha-noi/page/2""#));
    let (status, _, _) = get(&app, "localhost", "/tags/H%C3%A0-N%E1%BB%99i").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for path in ["/tags/H%C3%A0-N%E1%BB%99i/page/1", "/tags/%0A/page/1"] {
        let (status, _, _) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    let (status, headers, _) = get(&app, "localhost", "/tags/ha-noi/page/1").await;
    assert_eq!(status, StatusCode::MOVED_PERMANENTLY);
    assert_eq!(headers["location"], "/tags/ha-noi");
    let (status, _, body) = get(&app, "localhost", "/tags/ha-noi/page/2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.matches("Hanoi post").count(), 1);
    for path in [
        "/tags/ha-noi/page/3",
        "/tags/ha-noi/page/0",
        "/tags/ha-noi/page/x",
    ] {
        let (status, _, _) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn tags_index_counts() {
    let app = app_with(&[]).await;
    published(&app, "One", 1, &["rust", "web"]).await;
    published(&app, "Two", 2, &["rust"]).await;
    draft(
        &app,
        "Draft",
        &doc(serde_json::json!([paragraph("x")])),
        &["draftonly"],
    )
    .await;
    let (status, _, body) = get(&app, "localhost", "/tags").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("All tags"));
    assert!(body.contains(r#"href="/tags/rust""#));
    assert!(body.contains("Posts: 2"));
    assert!(body.contains("Posts: 1"));
    assert!(!body.contains("draftonly"));
    set_setting(&app, "site_language", "vi").await;
    let (_, _, body) = get(&app, "localhost", "/tags").await;
    assert!(body.contains("Tất cả tag"));
    assert!(body.contains("2 bài"));
}

#[tokio::test]
async fn search_finds_without_accents() {
    let app = app_with(&[]).await;
    published(&app, "Hà Nội mùa thu", 1, &[]).await;
    published(&app, "Unrelated", 2, &[]).await;
    let (status, _, body) = get(&app, "localhost", "/search?q=ha%20noi").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("<mark>Hà</mark> <mark>Nội</mark> mùa thu"),
        "{body}"
    );
    assert!(!body.contains("Unrelated"));
    assert!(body.contains("<h1>Results for “ha noi”</h1>"));
    assert!(body.contains(r#"<p class="search-count">1 post</p>"#));
    assert!(body.contains(r#"<h2 class="post-row-title">"#));
    let (_, _, body) = get(&app, "localhost", "/search?q=zzzz").await;
    assert!(body.contains("<h1>No posts match “zzzz”</h1>"));
    assert!(body.contains(r#"<a href="/posts">See all posts →</a>"#));
    let (status, _, body) = get(&app, "localhost", "/search").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("No posts match"));
    assert!(!body.contains("Results for"));
    assert!(body.contains("Type a word to search the posts."));
    set_setting(&app, "site_language", "vi").await;
    let (_, _, body) = get(&app, "localhost", "/search?q=ha%20noi").await;
    assert!(body.contains("<h1>Kết quả cho «ha noi»</h1>"));
    assert!(body.contains("<title>1 kết quả cho “ha noi”"));
}

#[tokio::test]
async fn search_ignores_fts_syntax() {
    let app = app_with(&[]).await;
    published(&app, "Hello world", 1, &[]).await;
    for q in ["%22", "NEAR(", "a%20OR", "*", "title%3Ax", "-", "%22%22%22"] {
        let (status, _, _) = get(&app, "localhost", &format!("/search?q={q}")).await;
        assert_eq!(status, StatusCode::OK, "{q}");
    }
    // Longer than 200 characters: cut, not an error.
    let long = "a".repeat(500);
    let (status, _, body) = get(&app, "localhost", &format!("/search?q={long}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&"a".repeat(200)));
    assert!(!body.contains(&"a".repeat(201)));
    // A page that is not a page number is a themed 404.
    let (status, headers, _) = get(&app, "localhost", "/search?q=hello&page=abc").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["content-security-policy"], PUBLIC_CSP);
}

#[tokio::test]
async fn search_is_no_store() {
    let app = app_with(&[]).await;
    published(&app, "Hello", 1, &[]).await;
    for path in ["/search", "/search?q=hello"] {
        let (status, headers, _) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store", "{path}");
        assert!(!headers.contains_key("etag"), "{path}");
        assert_eq!(headers["content-security-policy"], PUBLIC_CSP, "{path}");
    }
}

#[tokio::test]
async fn search_escapes_query() {
    let app = app_with(&[]).await;
    let (status, _, body) = get(&app, "localhost", "/search?q=%3Cscript%3E").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("&lt;script&gt;"));
    assert!(!body.contains("<script"));
}

#[tokio::test]
async fn search_pages_keep_the_query() {
    let app = app_with(&[]).await;
    for i in 0..11 {
        published(&app, &format!("Needle {i:02}"), i, &[]).await;
    }
    let (_, _, body) = get(&app, "localhost", "/search?q=needle%20x").await;
    assert!(!body.contains("href=\"/search?q=needle"));
    let (_, _, body) = get(&app, "localhost", "/search?q=needle").await;
    assert_eq!(body.matches(r#"class="post-row""#).count(), 10);
    assert!(body.contains("/search?q=needle&amp;page=2"));
    let (_, _, body) = get(&app, "localhost", "/search?q=needle&page=2").await;
    assert_eq!(body.matches(r#"class="post-row""#).count(), 1);
    let (status, _, _) = get(&app, "localhost", "/search?q=needle&page=9").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn feed_is_linked_from_the_footer_not_the_header() {
    let app = app_with(&[]).await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    let (_, rest) = body.split_once("<header").unwrap();
    let (header, footer) = rest.split_once("</header>").unwrap();
    assert!(!header.contains(r#"href="/feed.xml""#), "{header}");
    assert!(
        footer.contains(r#"<a href="/feed.xml">RSS</a>"#),
        "{footer}"
    );
}

#[tokio::test]
async fn search_marks_matches_and_keeps_the_query_in_the_header() {
    let app = app_with(&[]).await;
    published(&app, "Ghi chép Rust <nhanh>", 1, &[]).await;
    let (_, _, body) = get(&app, "localhost", "/search?q=rust").await;
    assert!(
        body.contains("Ghi chép <mark>Rust</mark> &lt;nhanh&gt;"),
        "{body}"
    );
    let (header, _) = body.split_once("</header>").unwrap();
    assert!(header.contains(r#"name="q" value="rust""#), "{header}");
    assert!(header.contains(r#"href="/search" aria-current="page""#));
    // The page's own box (for phones) keeps the query too.
    assert!(body.contains(r#"<input type="search" name="q" value="rust" enterkeyhint="search""#));
    // Other pages leave the header box empty and do not mark anything.
    let (_, _, home) = get(&app, "localhost", "/").await;
    assert!(!home.contains(r#"value="rust""#));
    assert!(!home.contains("<mark>"));
}

#[tokio::test]
async fn the_theme_reads_the_font_variables_the_app_provides() {
    let app = app_with(&[]).await;
    let url = stylesheet_url(&app).await;
    let (_, _, css) = get(&app, "localhost", &url).await;
    assert!(css.contains("var(--font-heading,"));
    assert!(css.contains("var(--font-body,"));
    assert!(css.contains("var(--font-scale, 1)"));
    let (_, _, home) = get(&app, "localhost", "/").await;
    assert!(home.contains("/fonts/fonts.css?v="), "{home}");
}

// ---- Feed, sitemap and robots.txt ----

async fn titled(app: &TestApp, title: &str, text: &str, minute: i64, tags: &[&str]) -> i64 {
    let id = draft(app, title, &doc(serde_json::json!([paragraph(text)])), tags).await;
    let user = author(app).await;
    posts::publish(&app.db, &user, id).await.unwrap();
    set_date(app, id, minute).await;
    id
}

#[tokio::test]
async fn feed_content_has_absolute_links() {
    let app = split_app().await;
    let link = |text: &str, href: &str| {
        serde_json::json!({"type": "text", "text": text,
            "marks": [{"type": "link", "attrs": {"href": href}}]})
    };
    let body = doc(serde_json::json!([
        {"type": "paragraph", "content": [link("home", "/tags/rust"), link("up", "#top")]},
        {"type": "paragraph", "content": [link("ext", "https://example.com/x")]},
    ]));
    let id = draft(&app, "Links", &body, &[]).await;
    let user = author(&app).await;
    posts::publish(&app.db, &user, id).await.unwrap();
    set_date(&app, id, 1).await;
    let (_, _, xml) = get(&app, "blog.example.com", "/feed.xml").await;
    assert!(
        xml.contains(r#"href="https://blog.example.com/tags/rust""#),
        "{xml}"
    );
    assert!(
        xml.contains(r##"href="https://blog.example.com/posts/links#top""##),
        "{xml}"
    );
    assert!(xml.contains(r#"href="https://example.com/x""#), "{xml}");
    assert!(!xml.contains(r#"href="/"#), "{xml}");
    assert!(!xml.contains(r##"href="#"##), "{xml}");
}

#[tokio::test]
async fn feed_escapes_and_strips_control_chars() {
    let app = split_app().await;
    titled(
        &app,
        "a & <b> \u{1}",
        "code ]]> end & <i>",
        1,
        &["rust & co"],
    )
    .await;
    let (status, headers, body) = get(&app, "blog.example.com", "/feed.xml").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers["content-type"],
        "application/rss+xml; charset=utf-8"
    );
    assert_eq!(headers["cache-control"], "no-cache");
    assert!(headers.contains_key("etag"));
    assert!(!body.contains('\u{1}'));
    assert!(body.contains("<title>a &amp; &lt;b&gt; </title>"), "{body}");
    assert!(body.contains("<category>rust &amp; co</category>"));
    assert!(body.contains("<guid isPermaLink=\"true\">https://blog.example.com/posts/"));
    assert!(body.contains("<language>en</language>"));
    assert!(body.contains("<lastBuildDate>"));
    assert!(body.contains("<pubDate>"));
    assert!(body.contains("rel=\"self\""));
    // The text `]]>` is HTML-escaped in the body, and any raw terminator
    // inside content:encoded would be split: every CDATA section is closed
    // exactly where one was opened.
    let (opens, closes) = (
        body.matches("<![CDATA[").count(),
        body.matches("]]>").count(),
    );
    assert_eq!(opens, closes, "{body}");
    // Description falls back to the plain text of the body.
    assert!(
        body.contains("<description>code ]]&gt; end &amp; &lt;i&gt;</description>"),
        "{body}"
    );
    assert_eq!(body.matches("<?xml").count(), 1);
    assert_eq!(body.matches("<rss ").count(), 1);
    assert!(body.trim_end().ends_with("</rss>"));
    // Revalidation.
    let tag = headers["etag"].clone();
    let (status, _, body) = get_with(
        &app,
        "blog.example.com",
        "/feed.xml",
        &[("if-none-match", tag.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
}

#[tokio::test]
async fn feed_lists_20_newest_published() {
    let app = app_with(&[]).await;
    for i in 1..=22 {
        titled(&app, &format!("Post number {i:02}"), "text", i, &[]).await;
    }
    draft(
        &app,
        "Hidden draft",
        &doc(serde_json::json!([paragraph("x")])),
        &[],
    )
    .await;
    let (_, _, body) = get(&app, "127.0.0.1:8080", "/feed.xml").await;
    assert_eq!(body.matches("<item>").count(), 20);
    assert!(body.contains("Post number 22"));
    assert!(body.contains("Post number 03"));
    assert!(!body.contains("Post number 02"));
    assert!(!body.contains("Hidden draft"));
    assert!(body.contains("<link>http://127.0.0.1:8080/</link>"));
    assert!(body.find("Post number 22").unwrap() < body.find("Post number 21").unwrap());
}

#[tokio::test]
async fn empty_feed_is_valid() {
    let app = app_with(&[]).await;
    let (status, _, body) = get(&app, "localhost", "/feed.xml").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<channel>"));
    assert!(body.contains("</channel>"));
    assert!(!body.contains("<item>"));
    assert!(!body.contains("<lastBuildDate>"));
}

#[tokio::test]
async fn sitemap_lists_published_posts_and_tags_only() {
    let app = split_app().await;
    let id = titled(&app, "Live post", "text", 1, &["rust"]).await;
    let slug: String = sqlx::query_scalar("SELECT slug FROM posts WHERE id = ?")
        .bind(id)
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    draft(
        &app,
        "Secret draft",
        &doc(serde_json::json!([paragraph("x")])),
        &["only-draft"],
    )
    .await;
    let (status, headers, body) = get(&app, "blog.example.com", "/sitemap.xml").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/xml; charset=utf-8");
    for loc in [
        "https://blog.example.com/".to_string(),
        "https://blog.example.com/tags".to_string(),
        "https://blog.example.com/tags/rust".to_string(),
        format!("https://blog.example.com/posts/{slug}"),
    ] {
        assert!(body.contains(&format!("<loc>{loc}</loc>")), "{loc}\n{body}");
    }
    assert!(!body.contains("only-draft"));
    assert_eq!(body.matches("<loc>").count(), 4);
    assert_eq!(body.matches("<lastmod>").count(), 1);
}

#[tokio::test]
async fn robots_points_to_sitemap() {
    let app = split_app().await;
    let (status, headers, body) = get(&app, "blog.example.com", "/robots.txt").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(
        body,
        "User-agent: *\nAllow: /\nDisallow: /search\nDisallow: /preview/\nSitemap: https://blog.example.com/sitemap.xml\n"
    );
}

// ---- Page cache ----

/// The home page body.
async fn home(app: &TestApp) -> String {
    get(app, "localhost", "/").await.2
}

/// Submit the editor form of post `id` with `action` (publish, unpublish, …).
async fn editor_action(app: &TestApp, cookie: &str, id: i64, title: &str, action: &str) -> Reply {
    let content = doc(serde_json::json!([paragraph("Body text")]));
    let body = serde_urlencoded::to_string([
        ("_csrf", CSRF),
        ("title", title),
        ("content_json", content.as_str()),
        ("action", action),
    ])
    .unwrap();
    post_form_from(
        app,
        "localhost",
        &format!("/admin/posts/{id}"),
        cookie,
        &body,
        &[],
        None,
    )
    .await
}

#[tokio::test]
async fn second_request_served_from_cache() {
    let app = app_with(&[]).await;
    let id = published(&app, "Original title", 1, &[]).await;
    let (status, first, body) = get(&app, "localhost", "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Original title"));
    assert!(app.state.pages.bytes() > 0);

    // Changed behind the services' back: the cache does not know.
    sqlx::query("UPDATE posts SET title = 'Changed title' WHERE id = ?")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    let (status, second, body) = get(&app, "localhost", "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Original title"));
    assert!(!body.contains("Changed title"));
    // A hit sends the same headers as the miss.
    for name in [
        "etag",
        "cache-control",
        "content-type",
        "content-security-policy",
    ] {
        assert_eq!(first.get(name), second.get(name), "{name}");
    }

    // A hit still answers 304 to a matching If-None-Match.
    let tag = first["etag"].clone();
    let (status, headers, body) =
        get_with(&app, "localhost", "/", &[("if-none-match", tag.as_bytes())]).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    assert_eq!(headers["etag"], tag);
    assert_eq!(headers["content-security-policy"], PUBLIC_CSP);

    app.state.pages.clear();
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(body.contains("Changed title"));
}

#[tokio::test]
async fn cache_is_per_host() {
    let app = app_with(&[]).await;
    published(&app, "Hosted", 1, &[]).await;
    let (_, _, a) = get(&app, "127.0.0.1:8080", "/feed.xml").await;
    let (_, _, b) = get(&app, "localhost", "/feed.xml").await;
    assert!(a.contains("<link>http://127.0.0.1:8080/</link>"));
    assert!(b.contains("<link>http://localhost/</link>"));
}

#[tokio::test]
async fn cache_cleared_after_admin_write() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = draft(
        &app,
        "Cached post",
        &doc(serde_json::json!([paragraph("x")])),
        &[],
    )
    .await;
    assert!(!home(&app).await.contains("Cached post"));

    let reply = editor_action(&app, &cookie, id, "Cached post", "publish").await;
    assert!(
        reply.1["location"].ends_with("saved=published"),
        "{reply:?}"
    );
    assert!(home(&app).await.contains("Cached post"));

    let reply = editor_action(&app, &cookie, id, "Cached post", "unpublish").await;
    assert!(
        reply.1["location"].ends_with("saved=unpublished"),
        "{reply:?}"
    );
    assert!(!home(&app).await.contains("Cached post"));

    editor_action(&app, &cookie, id, "Cached post", "publish").await;
    assert!(home(&app).await.contains("Cached post"));
    let trash = format!("_csrf={CSRF}");
    let reply = post_form_from(
        &app,
        "localhost",
        &format!("/admin/posts/{id}/trash"),
        &cookie,
        &trash,
        &[],
        None,
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER);
    assert!(!home(&app).await.contains("Cached post"));

    let site = format!("_csrf={CSRF}&title=Renamed+blog&description=&language=en&timezone=UTC");
    let reply = post_form_from(
        &app,
        "localhost",
        "/admin/settings/site",
        &cookie,
        &site,
        &[],
        None,
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert!(home(&app).await.contains("Renamed blog"));
}

#[tokio::test]
async fn autosave_keeps_cache() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = published(&app, "Published title", 1, &[]).await;
    get(&app, "localhost", "/").await;
    let bytes = app.state.pages.bytes();
    assert!(bytes > 0);

    let reply = api_post(&app, "localhost", "/api/v1/posts", &cookie, "").await;
    assert_eq!(reply.0, StatusCode::CREATED, "{}", reply.2);
    assert_eq!(app.state.pages.bytes(), bytes);

    let body = serde_json::json!({
        "title": "Autosaved title",
        "content_json": {"type": "doc", "content": [paragraph("y")]},
    })
    .to_string();
    let path = format!("/api/v1/posts/{id}/autosave");
    let reply = api_post(&app, "localhost", &path, &cookie, &body).await;
    assert_eq!(reply.0, StatusCode::OK, "{}", reply.2);
    assert_eq!(app.state.pages.bytes(), bytes);
}

#[tokio::test]
async fn cache_key_ignores_unknown_query() {
    let app = app_with(&[]).await;
    published(&app, "Query post", 1, &[]).await;
    get(&app, "localhost", "/?a=1").await;
    let bytes = app.state.pages.bytes();
    assert!(bytes > 0);
    let (status, _, body) = get(&app, "localhost", "/?a=2").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Query post"));
    assert_eq!(app.state.pages.bytes(), bytes);
}

#[tokio::test]
async fn not_found_is_not_cached() {
    let app = app_with(&[]).await;
    published(&app, "Some post", 1, &["rust"]).await;
    for (path, status) in [
        ("/posts/missing", StatusCode::NOT_FOUND),
        ("/tags/missing", StatusCode::NOT_FOUND),
        ("/page/9", StatusCode::NOT_FOUND),
        ("/nowhere", StatusCode::NOT_FOUND),
        ("/page/1", StatusCode::MOVED_PERMANENTLY),
        ("/tags/rust/page/1", StatusCode::MOVED_PERMANENTLY),
        ("/search?q=some", StatusCode::OK),
    ] {
        assert_eq!(get(&app, "localhost", path).await.0, status, "{path}");
        assert_eq!(app.state.pages.bytes(), 0, "{path}");
    }
}

#[tokio::test]
async fn cache_cleared_after_setup() {
    let app = app_with(&[]).await;
    let token = app.state.issue_setup_token();
    assert!(home(&app).await.contains("Featherpost"));
    assert!(app.state.pages.bytes() > 0);

    let cookie = format!("{}={CSRF}", csrf_name(&app));
    let body = serde_urlencoded::to_string([
        ("_csrf", CSRF),
        ("token", token.as_str()),
        ("username", USERNAME),
        ("display_name", "Admin"),
        ("password", PASSWORD),
        ("password_confirm", PASSWORD),
        ("site_title", "Fresh blog"),
    ])
    .unwrap();
    let reply = post_form_from(&app, "localhost", "/admin/setup", &cookie, &body, &[], None).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert!(home(&app).await.contains("Fresh blog"));
}

#[tokio::test]
async fn canonical_in_local_mode_ignores_a_hostile_host() {
    let app = app_with(&[]).await;
    for host in ["a\"><b>x", "evil host", "x'y", ":", "a/b"] {
        let (status, _, body) = get(&app, host, "/").await;
        assert_eq!(status, StatusCode::OK, "{host:?}");
        assert!(
            body.contains(r#"<link rel="canonical" href="http://localhost/">"#),
            "{host:?}: {body}"
        );
        assert!(
            body.contains(r#"<meta property="og:url" content="http://localhost/">"#),
            "{host:?}"
        );
        assert!(
            !body.contains("evil host") && !body.contains("<b>x"),
            "{host:?}"
        );
    }
}

#[tokio::test]
async fn not_found_page_has_no_canonical_or_og_url() {
    let app = app_with(&[]).await;
    for path in ["/posts/nope", "/nothing-here"] {
        let (status, _, body) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert!(body.contains("noindex"), "{path}");
        assert!(!body.contains(r#"rel="canonical""#), "{path}");
        assert!(!body.contains("og:url"), "{path}");
    }
    // Real pages keep both.
    let (_, _, home) = get(&app, "localhost", "/").await;
    assert!(home.contains(r#"rel="canonical""#) && home.contains("og:url"));
}

#[tokio::test]
async fn search_reads_odd_queries_leniently() {
    let app = app_with(&[]).await;
    let user = author(&app).await;
    let id = draft(
        &app,
        "Alpha story",
        &doc(serde_json::json!([paragraph("alpha beta")])),
        &[],
    )
    .await;
    posts::publish(&app.db, &user, id).await.unwrap();
    for path in [
        "/search?q=alpha&q=beta",
        "/search?q=%FF",
        "/search?q=%FFalpha",
        "/search?q=alpha&page=1&page=2",
        "/search?q=alpha&page=1&page=%FF",
    ] {
        let (status, headers, body) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert_eq!(headers["content-security-policy"], PUBLIC_CSP, "{path}");
        assert_eq!(headers["cache-control"], "no-store", "{path}");
    }
    // The first `q` wins.
    let (_, _, body) = get(&app, "localhost", "/search?q=alpha&q=zzz").await;
    assert!(body.contains("<mark>Alpha</mark> story"), "{body}");
    // A page that cannot be read is the themed 404, with the public headers.
    let (status, headers, body) = get(&app, "localhost", "/search?q=alpha&page=%FF").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["content-security-policy"], PUBLIC_CSP);
    assert!(body.contains("Page not found"));
    // A page past the end is the themed 404.
    let (status, headers, body) = get(&app, "localhost", "/search?q=alpha&page=9").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["content-security-policy"], PUBLIC_CSP);
    assert!(body.contains("Page not found"));
}

#[tokio::test]
async fn feed_keeps_cdata_terminator_text_and_collapses_description_whitespace() {
    let app = app_with(&[]).await;
    let user = author(&app).await;
    let body = doc(serde_json::json!([
        paragraph("code ]]> end"),
        paragraph("second\n\n   paragraph"),
    ]));
    let id = draft(&app, "Terminator", &body, &[]).await;
    posts::publish(&app.db, &user, id).await.unwrap();
    let (status, _, xml) = get(&app, "localhost", "/feed.xml").await;
    assert_eq!(status, StatusCode::OK);
    // The body is escaped before it is wrapped, so the text reaches the
    // reader whole and the only `]]>` in the element is the one closing the
    // CDATA section.
    let content = xml
        .split("<content:encoded>")
        .nth(1)
        .and_then(|rest| rest.split("</content:encoded>").next())
        .unwrap();
    assert!(content.contains("code ]]&gt; end"), "{content}");
    assert_eq!(content.matches("]]>").count(), 1, "{content}");
    assert_eq!(content.matches("<![CDATA[").count(), 1, "{content}");
    let description = xml
        .split("<description>")
        .nth(2)
        .and_then(|rest| rest.split("</description>").next())
        .unwrap();
    assert!(
        description.contains("code ]]&gt; end second paragraph"),
        "{description:?}"
    );
    assert!(!description.contains('\n'));
}

// ---- Page cache: what clears it ----

/// POST a form with only the CSRF field (plus `extra`) as the signed-in user.
async fn post_action(app: &TestApp, cookie: &str, path: &str, extra: &str) -> Reply {
    let body = format!("_csrf={CSRF}{extra}");
    post_form_from(app, "localhost", path, cookie, &body, &[], None).await
}

#[tokio::test]
async fn writes_that_change_no_public_page_keep_the_cache() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = published(&app, "Kept post", 1, &[]).await;
    get(&app, "localhost", "/").await;
    let bytes = app.state.pages.bytes();
    assert!(bytes > 0);

    let reply = post_action(
        &app,
        &cookie,
        "/admin/settings/preferences",
        "&locale=auto&color_mode=dark",
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(app.state.pages.bytes(), bytes, "preferences");

    let reply = post_action(&app, &cookie, "/admin/settings/sessions", "").await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(app.state.pages.bytes(), bytes, "sessions");

    let reply = post_action(&app, &cookie, &format!("/admin/posts/{id}/preview"), "").await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(app.state.pages.bytes(), bytes, "preview");

    let reply = post_action(&app, &cookie, "/admin/logout", "").await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(app.state.pages.bytes(), bytes, "logout");
}

#[tokio::test]
async fn password_change_keeps_the_cache() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    published(&app, "Kept post", 1, &[]).await;
    get(&app, "localhost", "/").await;
    let bytes = app.state.pages.bytes();
    let new = "another correct horse staple";
    let extra = format!("&current_password={PASSWORD}&new_password={new}&password_confirm={new}");
    let reply = post_action(&app, &cookie, "/admin/settings/password", &extra).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(app.state.pages.bytes(), bytes);
}

#[tokio::test]
async fn restore_purge_and_revision_restore_clear_the_cache() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = published(&app, "First title", 1, &[]).await;
    let first = posts::revisions(&app.db, &admin_reader(), id)
        .await
        .unwrap()[0]
        .id;

    // Revision restore: a new title is live, then the first one comes back.
    let content = doc(serde_json::json!([paragraph("Body text")]));
    let d = Draft {
        title: "Second title",
        summary: "",
        slug: None,
        content_json: &content,
        tags: &[],
        cover_media_id: None,
    };
    posts::save(&app.db, &user, id, &d).await.unwrap();
    app.state.pages.clear();
    assert!(home(&app).await.contains("Second title"));
    let path = format!("/admin/posts/{id}/revisions/{first}/restore");
    let reply = post_action(&app, &cookie, &path, "").await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(app.state.pages.bytes(), 0, "revision restore");
    assert!(home(&app).await.contains("First title"));

    // Trash behind the cache's back, then restore through the admin.
    posts::trash(&app.db, &user, id).await.unwrap();
    app.state.pages.clear();
    assert!(!home(&app).await.contains("First title"));
    let reply = post_action(&app, &cookie, &format!("/admin/posts/{id}/restore"), "").await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(app.state.pages.bytes(), 0, "restore");
    assert!(home(&app).await.contains("First title"));

    // Purge.
    posts::trash(&app.db, &user, id).await.unwrap();
    assert!(home(&app).await.contains("First title"));
    assert!(app.state.pages.bytes() > 0);
    let reply = post_action(&app, &cookie, &format!("/admin/posts/{id}/purge"), "").await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(app.state.pages.bytes(), 0, "purge");
    assert!(!home(&app).await.contains("First title"));
}

#[tokio::test]
async fn local_mode_does_not_cache_unknown_hosts() {
    let app = app_with(&[]).await;
    published(&app, "Hosted", 1, &[]).await;
    let port = app.state.cfg.bind_addr.port();
    let spellings = [
        "localhost:1".to_string(),
        "localhost.".to_string(),
        format!("localhost:{port:05}"),
        format!("127.0.0.1:{}", port + 1),
        format!("[::1]:{}", port + 1),
    ];
    let unknown = ["evil.example", "evil.example:8080", "192.168.1.5"].map(String::from);
    for host in unknown.iter().chain(&spellings) {
        let (status, _, _) = get(&app, host, "/").await;
        assert_eq!(status, StatusCode::OK, "{host}");
        assert_eq!(app.state.pages.bytes(), 0, "{host}");
    }
    for host in [
        "localhost".to_string(),
        format!("localhost:{port}"),
        format!("127.0.0.1:{port}"),
        format!("[::1]:{port}"),
        "127.0.0.1".to_string(),
        "[::1]".to_string(),
    ] {
        app.state.pages.clear();
        get(&app, &host, "/").await;
        assert!(app.state.pages.bytes() > 0, "{host}");
    }
}

#[tokio::test]
async fn menu_marks_the_current_section_only() {
    let app = app_with(&[]).await;
    published(&app, "Hello menu", 0, &["rust"]).await;
    let current = |body: &str| body.match_indices("aria-current=\"page\"").count();
    let (_, _, home) = get(&app, "localhost", "/").await;
    assert_eq!(current(&home), 0, "front page marks no menu item");

    let (status, _, posts) = get(&app, "localhost", "/posts").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        posts.contains(r#"<a href="/posts" aria-current="page">"#),
        "{posts}"
    );
    assert_eq!(current(&posts), 1);
    assert!(posts.contains("Hello menu"));

    let (_, _, post) = get(&app, "localhost", "/posts/hello-menu").await;
    assert!(post.contains(r#"<a href="/posts" aria-current="page">"#));

    for path in ["/tags", "/tags/rust"] {
        let (_, _, body) = get(&app, "localhost", path).await;
        assert!(
            body.contains(r#"<a href="/tags" aria-current="page">"#),
            "{path}"
        );
        assert_eq!(current(&body), 1, "{path}");
    }
}

#[tokio::test]
async fn header_shows_logo_when_set() {
    let app = app_with(&[]).await;
    let url = save_site_image(&app, "logo", &png(200, 50)).await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    let (_, rest) = body.split_once(r#"<a class="site-title""#).unwrap();
    let (link, _) = rest.split_once("</a>").unwrap();
    assert!(
        link.contains(&format!(
            r#"<img class="site-logo" src="{url}" alt="" width="200" height="50">"#
        )),
        "{link}"
    );
    assert!(link.contains("<span>"), "{link}");
}

#[tokio::test]
async fn no_logo_keeps_header() {
    let app = app_with(&[]).await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(!body.contains("site-logo"));
    assert!(!body.contains("/site-image/"));
}

#[tokio::test]
async fn front_page_shows_the_cover_and_shares_it() {
    let app = app_with(&[]).await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(!body.contains("site-cover"), "{body}");
    assert!(!body.contains("og:image"), "{body}");

    let url = save_site_image(&app, "cover", &png(2400, 1200)).await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(
        body.contains(&format!(
            r#"<div class="site-cover"><img class="site-cover-image site-cover-center" src="{url}" alt="" width="2400" height="1200""#
        )),
        "{body}"
    );
    // The cover sits between the header and the main column.
    let header_end = body.find("</header>").unwrap();
    let cover = body.find("site-cover").unwrap();
    assert!(header_end < cover && cover < body.find("<main").unwrap());
    assert!(
        body.contains(&format!(
            r#"<meta property="og:image" content="http://localhost{url}">"#
        )),
        "{body}"
    );

    // Only the front page: the post list and the tag index have none.
    for path in ["/posts", "/tags"] {
        let (status, _, body) = get(&app, "localhost", path).await;
        assert_eq!(status, 200, "{path}");
        assert!(!body.contains("site-cover"), "{path}");
        assert!(!body.contains("og:image"), "{path}");
    }
}

#[tokio::test]
async fn cover_position_reaches_the_theme() {
    use featherpost::services::site_images::{CoverPosition, set_cover_position};
    let app = app_with(&[]).await;
    save_site_image(&app, "cover", &png(2400, 1200)).await;
    let user = featherpost::repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    set_cover_position(&app.db, &user, CoverPosition::Bottom)
        .await
        .unwrap();
    app.state.pages.clear();
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(
        body.contains(r#"class="site-cover-image site-cover-bottom""#),
        "{body}"
    );
}

#[tokio::test]
async fn icon_links() {
    let app = app_with(&[]).await;
    // A square logo alone is not the icon: the theme's default stays.
    save_site_image(&app, "logo", &png(512, 512)).await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(
        body.contains(r#"<link rel="icon" type="image/svg+xml" href="/assets/default/"#),
        "{body}"
    );
    assert!(!body.contains("apple-touch-icon"));
    let url = save_site_image(&app, "icon", &png(180, 180)).await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(
        body.contains(&format!(
            r#"<link rel="icon" type="image/png" href="{url}">"#
        )),
        "{body}"
    );
    assert!(body.contains(&format!(r#"<link rel="apple-touch-icon" href="{url}">"#)));
    assert!(!body.contains(r#"type="image/svg+xml""#));
}
