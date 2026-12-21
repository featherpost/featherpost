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
    assert!(
        body.contains("Chưa có bài nào được xem trong 30 ngày qua."),
        "{body}"
    );
    assert!(body.contains("Chưa có trang nào dẫn người đọc tới trong 30 ngày qua."));
    assert!(!body.contains("so với"));
}

#[tokio::test]
async fn a_post_has_its_own_page() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let admin = user(&app, USERNAME).await;
    let id = publish(&app, &admin, "Self-hosting on a small VPS", "vps").await;
    views(&app, None, 9).await;
    views(&app, Some(id), 6).await;

    let (status, body) = page(&app, &cookie, &format!("/admin/posts/{id}/stats")).await;
    assert_eq!(status, 200, "{body}");
    for text in [
        "<h1>Self-hosting on a small VPS</h1>",
        "Từ khi đăng",
        "<span class=\"stat-value\">6</span>",
        "href=\"/admin/stats\"",
        "/posts/vps",
        "<svg class=\"views-svg\"",
    ] {
        assert!(body.contains(text), "{text}: {body}");
    }
    // Published today: nothing earlier to compare with.
    assert!(!body.contains("so với"), "{body}");
}

#[tokio::test]
async fn other_authors_posts_and_the_about_page_are_hidden() {
    let app = app_with(&[]).await;
    // Resets the administrator, which signs them out: before the sign-ins.
    let about = about_post(&app, "text", true).await;
    let author = signed_in_as(&app, "author").await;
    let admin_cookie = signed_in(&app).await;
    let admin = user(&app, USERNAME).await;
    let id = publish(&app, &admin, "Admin only", "admin-only").await;
    let (status, _) = page(&app, &author, &format!("/admin/posts/{id}/stats")).await;
    assert_eq!(status, 404);
    let (status, _) = page(&app, &admin_cookie, &format!("/admin/posts/{about}/stats")).await;
    assert_eq!(status, 404);
    let (status, _) = page(&app, &admin_cookie, "/admin/posts/999/stats").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn an_old_post_says_since_when_it_is_counted() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let admin = user(&app, USERNAME).await;
    let id = publish(&app, &admin, "Old post", "old").await;
    sqlx::query("UPDATE posts SET published_at = '2025-03-01T00:00:00Z' WHERE id = ?")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    views(&app, None, 9).await;
    views(&app, Some(id), 6).await;
    let (status, body) = page(&app, &cookie, &format!("/admin/posts/{id}/stats")).await;
    assert_eq!(status, 200, "{body}");
    // Today counts: one day.
    assert!(body.contains("1 ngày, đếm từ"), "{body}");
    assert!(body.contains("đăng 01/03/2025"), "{body}");
}

#[tokio::test]
async fn a_trashed_post_without_author_shows_no_public_path() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let admin = user(&app, USERNAME).await;
    let id = publish(&app, &admin, "Gone", "gone").await;
    posts::trash(&app.db, &admin, id).await.unwrap();
    sqlx::query("UPDATE posts SET author_id = NULL WHERE id = ?")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    let (status, body) = page(&app, &cookie, &format!("/admin/posts/{id}/stats")).await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains("/posts/gone"), "{body}");
    assert!(!body.contains(" · đăng"), "{body}");
    assert!(body.contains("Đăng "), "{body}");
}

#[tokio::test]
async fn views_without_referrers_say_so_and_keep_the_numbers() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    views(&app, None, 96).await;
    let (_, body) = page(&app, &cookie, "/admin/stats").await;
    assert!(
        body.contains("<span class=\"stat-value\">96</span>"),
        "{body}"
    );
    assert!(body.contains("Chưa có trang nào dẫn người đọc tới trong 30 ngày qua."));
}

#[tokio::test]
async fn editors_open_any_post_and_authors_their_own() {
    let app = app_with(&[]).await;
    let editor = signed_in_as(&app, "editor").await;
    let author_cookie = signed_in_as(&app, "author").await;
    let admin = user(&app, USERNAME).await;
    let author = user(&app, "author@example.com").await;
    let admins = publish(&app, &admin, "By the admin", "by-admin").await;
    let own = publish(&app, &author, "By the author", "by-author").await;
    let (status, body) = page(&app, &editor, &format!("/admin/posts/{admins}/stats")).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = page(&app, &author_cookie, &format!("/admin/posts/{own}/stats")).await;
    assert_eq!(status, 200, "{body}");
    // Authors are not told where readers come from.
    assert!(!body.contains("Người đọc đến từ"), "{body}");
}
