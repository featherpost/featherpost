//! Which requests count as a page view, and for which post.

mod common;

use std::collections::HashMap;

use axum::http::{Method, StatusCode};
use common::*;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::views;

const BROWSER: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
const HOST: &str = "localhost";

/// Publish a post at `/posts/hello`; returns its ID.
async fn publish_post(app: &TestApp) -> i64 {
    // Creates the administrator too.
    signed_in(app).await;
    let admin = repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "Hello"}]}
    ]})
    .to_string();
    let draft = Draft {
        title: "Hello",
        summary: "",
        slug: Some("hello"),
        content_json: &content,
        tags: &["news"],
        cover_media_id: None,
    };
    let id = posts::create_with(&app.db, &admin, &draft).await.unwrap();
    posts::publish(&app.db, &admin, id).await.unwrap();
    id
}

/// GET as a reader's browser, with `extra` headers.
async fn open(app: &TestApp, host: &str, path: &str, extra: &[(&str, &[u8])]) -> Reply {
    let mut headers: Vec<(&str, &[u8])> = extra.to_vec();
    headers.push(("user-agent", BROWSER.as_bytes()));
    get_with(app, host, path, &headers).await
}

/// Write what was counted since the last call; returns how many views.
async fn counted(app: &TestApp) -> u64 {
    views::flush(&app.db, &app.state.views, jiff::Timestamp::now())
        .await
        .unwrap()
}

async fn post_views(app: &TestApp) -> HashMap<i64, i64> {
    let rows: Vec<(i64, i64)> =
        sqlx::query_as("SELECT post_id, SUM(views) FROM post_views GROUP BY post_id")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    rows.into_iter().collect()
}

async fn referrers(app: &TestApp) -> Vec<(String, i64)> {
    sqlx::query_as("SELECT host, SUM(views) FROM referrer_views GROUP BY host ORDER BY host")
        .fetch_all(&app.db.read)
        .await
        .unwrap()
}

#[tokio::test]
async fn pages_count_and_other_answers_do_not() {
    let app = app_with(&[]).await;
    let post = publish_post(&app).await;
    let about = about_post(&app, "text", true).await;
    for path in [
        "/",
        "/posts",
        "/tags",
        "/tags/news",
        "/posts/hello",
        "/about",
    ] {
        assert_eq!(
            open(&app, HOST, path, &[]).await.0,
            StatusCode::OK,
            "{path}"
        );
        assert_eq!(counted(&app).await, 1, "{path}");
    }
    assert_eq!(
        post_views(&app).await,
        HashMap::from([(post, 1), (about, 1)])
    );
    for path in [
        "/search?q=hello",
        "/feed.xml",
        "/sitemap.xml",
        "/robots.txt",
        "/about/print",
        "/posts/missing",
        "/page/1",
        "/page/9",
        "/nothing",
        "/admin/login",
        "/healthz",
    ] {
        open(&app, HOST, path, &[]).await;
        assert_eq!(counted(&app).await, 0, "{path}");
    }
    let agent = [("user-agent", BROWSER.as_bytes())];
    send(&app, Method::HEAD, HOST, "/", &agent, "", None).await;
    assert_eq!(counted(&app).await, 0);
}

#[tokio::test]
async fn cached_and_revalidated_pages_count() {
    let app = app_with(&[]).await;
    let post = publish_post(&app).await;
    let (_, headers, _) = open(&app, HOST, "/posts/hello", &[]).await;
    // Served from the page cache, then as a 304.
    open(&app, HOST, "/posts/hello", &[]).await;
    let etag = headers["etag"].as_bytes();
    let (status, ..) = open(&app, HOST, "/posts/hello", &[("if-none-match", etag)]).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    // A path the cache leaves out.
    let (status, ..) = open(&app, HOST, "/posts/hell%6F", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(counted(&app).await, 4);
    assert_eq!(post_views(&app).await, HashMap::from([(post, 4)]));
}

#[tokio::test]
async fn bots_prefetches_frames_and_the_owner_do_not_count() {
    let app = app_with(&[]).await;
    publish_post(&app).await;
    let cookie = signed_in(&app).await;
    let cases: [(&str, &[u8]); 4] = [
        ("sec-purpose", b"prefetch;prerender"),
        ("purpose", b"prefetch"),
        ("sec-fetch-dest", b"iframe"),
        ("cookie", cookie.as_bytes()),
    ];
    for header in cases {
        let (status, ..) = open(&app, HOST, "/posts/hello", &[header]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(counted(&app).await, 0, "{}", header.0);
    }
    get(&app, HOST, "/posts/hello").await; // no User-Agent
    get_with(&app, HOST, "/", &[("user-agent", b"curl/8.7.1")]).await;
    assert_eq!(counted(&app).await, 0);
    open(&app, HOST, "/", &[("sec-fetch-dest", b"document")]).await;
    assert_eq!(counted(&app).await, 1);
}

#[tokio::test]
async fn previews_do_not_count() {
    let app = app_with(&[]).await;
    publish_post(&app).await;
    let url = featherpost::web::preview::theme_preview_url(&app.state, "default");
    let token = url.rsplit('/').next().unwrap();
    let cookie = format!("fp_theme_preview={token}");
    let (_, _, body) = open(&app, HOST, "/", &[("cookie", cookie.as_bytes())]).await;
    assert!(
        body.contains("/preview/theme/exit"),
        "not a preview: {body}"
    );
    assert_eq!(counted(&app).await, 0);
}

#[tokio::test]
async fn referrers_keep_only_other_sites() {
    let app = app_with(&[]).await;
    publish_post(&app).await;
    for referrer in [
        "https://www.google.com/",
        "https://google.com/search?q=private",
        "http://localhost/posts",
        "nonsense",
    ] {
        open(&app, HOST, "/", &[("referer", referrer.as_bytes())]).await;
    }
    assert_eq!(counted(&app).await, 4);
    assert_eq!(referrers(&app).await, [("google.com".to_string(), 2)]);
}

#[tokio::test]
async fn split_mode_leaves_out_links_from_the_admin() {
    let app = split_app().await;
    publish_post(&app).await;
    let blog = "blog.example.com";
    let from = |url: &'static str| [("referer", url.as_bytes())];
    open(&app, blog, "/", &from("https://admin.example.com/")).await;
    assert_eq!(counted(&app).await, 0);
    open(&app, blog, "/", &from("https://blog.example.com/posts")).await;
    open(&app, blog, "/", &from("https://news.example.org/x")).await;
    assert_eq!(counted(&app).await, 2);
    assert_eq!(referrers(&app).await, [("news.example.org".to_string(), 1)]);
}

#[tokio::test]
async fn html_posts_count_in_both_display_modes() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let id = repo::posts::insert_html(&app.db.write, 1).await.unwrap();
    let version = repo::html_posts::insert(
        &app.db.write,
        &repo::html_posts::NewVersion {
            post_id: id,
            version: 1,
            entry_file: "index.html",
            file_count: 1,
            size_bytes: 10,
            sha256: "a",
            skipped: "[]",
            word_count: 1,
            excerpt: "",
            created_by: None,
        },
    )
    .await
    .unwrap();
    repo::posts::set_current_html_version(&app.db.write, id, version)
        .await
        .unwrap();
    for mode in ["embedded", "fullscreen"] {
        sqlx::query(
            "UPDATE posts SET title = 'H', slug = 'h', status = 'published', \
             published_at = '2026-12-01T00:00:00.000Z', display_mode = ? WHERE id = ?",
        )
        .bind(mode)
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
        app.state.pages.clear();
        let (status, _, body) = open(&app, HOST, "/posts/h", &[]).await;
        assert_eq!(status, StatusCode::OK, "{mode}");
        assert!(body.contains("<iframe"), "{mode}: {body}");
        assert_eq!(counted(&app).await, 1, "{mode}");
    }
    assert_eq!(post_views(&app).await, HashMap::from([(id, 2)]));
}

#[tokio::test]
async fn split_mode_with_only_www_between_blog_and_admin() {
    let app = app_with(&[
        ("DEPLOY_MODE", "split"),
        ("PUBLIC_HOST", "www.example.com"),
        ("ADMIN_HOST", "example.com"),
        ("PAGES_HOST", "pages.example.com"),
    ])
    .await;
    let blog = "www.example.com";
    open(&app, blog, "/", &[("referer", b"https://www.example.com/")]).await;
    assert_eq!(counted(&app).await, 1);
    open(&app, blog, "/", &[("referer", b"https://example.com/")]).await;
    assert_eq!(counted(&app).await, 0);
}

/// On its own domain the blog's session is not seen: the admin's link says
/// where it was opened, a reader's click in the blog's menu counts.
#[tokio::test]
async fn portfolio_opened_from_the_admin_does_not_count() {
    let app = portfolio_app().await;
    portfolio_post(&app, true).await;
    let from = |referer: &'static str| [("referer", referer.as_bytes())];
    for admin in [
        "https://localhost/admin/portfolio",
        "https://localhost/admin",
    ] {
        let reply = open(&app, PORTFOLIO_HOST, "/", &from(admin)).await;
        assert_eq!(reply.0, StatusCode::OK);
        assert_eq!(counted(&app).await, 0, "{admin}");
    }
    for reader in [
        "https://localhost/",
        "https://localhost/administration",
        "https://other.example/admin",
    ] {
        open(&app, PORTFOLIO_HOST, "/", &from(reader)).await;
        assert_eq!(counted(&app).await, 1, "{reader}");
    }
    // The screen's link sends the whole address.
    let cookie = signed_in(&app).await;
    let (_, _, body) = get_with(
        &app,
        HOST,
        "/admin/portfolio",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert!(body.contains(r#"referrerpolicy="unsafe-url""#), "{body}");
}
