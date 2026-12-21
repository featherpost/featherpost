//! The Statistics page and the statistics of one post.

mod common;

use common::*;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;

const HOST: &str = "localhost";

async fn page(app: &TestApp, cookie: &str, path: &str) -> (u16, String) {
    let (status, _, body) = get_with(
        app,
        HOST,
        path,
        &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
    )
    .await;
    (status.as_u16(), body.replace("&#x2f;", "/"))
}

async fn user(app: &TestApp, username: &str) -> User {
    repo::users::find_by_username(&app.db.read, username)
        .await
        .unwrap()
        .unwrap()
}

/// A published post of `owner`; returns its ID.
async fn publish(app: &TestApp, owner: &User, title: &str, slug: &str) -> i64 {
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "Hello"}]}
    ]})
    .to_string();
    let draft = Draft {
        title,
        summary: "",
        slug: Some(slug),
        content_json: &content,
        tags: &[],
        cover_media_id: None,
    };
    let id = posts::create_with(&app.db, owner, &draft).await.unwrap();
    posts::publish(&app.db, owner, id).await.unwrap();
    id
}

/// Today in the site time zone of a fresh blog (UTC).
fn today() -> String {
    jiff::tz::TimeZone::UTC
        .to_datetime(jiff::Timestamp::now())
        .date()
        .to_string()
}

async fn views(app: &TestApp, post: Option<i64>, n: i64) {
    match post {
        Some(id) => repo::views::add_post(&app.db.write, id, &today(), n)
            .await
            .unwrap(),
        None => repo::views::add_site(&app.db.write, &today(), n)
            .await
            .unwrap(),
    }
}

#[tokio::test]
async fn admin_sees_the_blog_and_referrers() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let admin = user(&app, USERNAME).await;
    let id = publish(&app, &admin, "A <b> post", "a-post").await;
    views(&app, None, 96).await;
    views(&app, Some(id), 40).await;
    repo::views::add_referrer(&app.db.write, &today(), "google.com", 12, 200)
        .await
        .unwrap();

    let (status, body) = page(&app, &cookie, "/admin/stats").await;
    assert_eq!(status, 200, "{body}");
    for text in [
        "<h1>Thống kê</h1>",
        "<span class=\"stat-value\">96</span>",
        "Lượt xem mỗi ngày",
        "Bài xem nhiều nhất",
        "A &lt;b&gt; post",
        &format!("href=\"/admin/posts/{id}/stats\""),
        "Người đọc đến từ",
        "google.com",
        "<svg class=\"views-svg\"",
        "Xem số từng ngày",
        "aria-current=\"page\" class=\"nav-item\"",
    ] {
        assert!(body.contains(text), "{text}: {body}");
    }
    assert!(!body.contains("A <b> post"));
}

#[tokio::test]
async fn author_sees_only_their_posts() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "author").await;
    let admin = user(&app, USERNAME).await;
    let author = user(&app, "author@example.com").await;
    let theirs = publish(&app, &author, "Their own post", "own").await;
    let other = publish(&app, &admin, "The admin's post", "admins").await;
    views(&app, None, 45).await;
    views(&app, Some(theirs), 5).await;
    views(&app, Some(other), 40).await;

    let (status, body) = page(&app, &cookie, "/admin/stats").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Bài của bạn xem nhiều nhất"), "{body}");
    assert!(body.contains("Their own post"));
    assert!(!body.contains("The admin&#x27;s post"));
    assert!(!body.contains("Người đọc đến từ"));
    assert!(
        body.contains("<span class=\"stat-value\">5</span>"),
        "{body}"
    );
}

#[tokio::test]
async fn an_empty_blog_still_shows_the_page() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, body) = page(&app, &cookie, "/admin/stats").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Chưa có lượt xem nào trong 30 ngày qua."));
    assert!(!body.contains("so với"));
}
