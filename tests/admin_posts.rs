//! The admin post list: tabs, search, paging, escaping and language.
mod common;

use common::*;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::User;

const HOST: &str = "localhost";

async fn author(app: &TestApp) -> User {
    repo::users::find_by_email(&app.db.read, EMAIL)
        .await
        .unwrap()
        .unwrap()
}

/// A draft with a title and a one-paragraph body.
async fn draft(app: &TestApp, user: &User, title: &str) -> i64 {
    let id = posts::create(&app.db, user).await.unwrap();
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "body"}]}
    ]})
    .to_string();
    let d = Draft {
        title,
        summary: "",
        slug: None,
        content_json: &content,
        tags: &["rust"],
    };
    posts::save(&app.db, user, id, &d).await.unwrap();
    id
}

async fn list(app: &TestApp, cookie: &str, query: &str, extra: &[(&str, &[u8])]) -> Reply {
    let mut headers: Vec<(&str, &[u8])> = extra.to_vec();
    headers.push(("cookie", cookie.as_bytes()));
    let reply = get_with(app, HOST, &format!("/admin/posts{query}"), &headers).await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    reply
}

#[tokio::test]
async fn list_requires_session() {
    let app = app_with(&[]).await;
    let reply = get(&app, HOST, "/admin/posts").await;
    assert_eq!(reply.0, 303);
    assert_eq!(reply.1["location"], "/admin/login?next=%2Fadmin%2Fposts");
}

#[tokio::test]
async fn list_tabs_filter() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    draft(&app, &user, "Bản nháp một").await;
    let live = draft(&app, &user, "Bài đã đăng").await;
    posts::publish(&app.db, &user, live).await.unwrap();
    let trashed = draft(&app, &user, "Bài đã xóa").await;
    posts::trash(&app.db, &user, trashed).await.unwrap();

    let body = list(&app, &cookie, "?status=draft", &[]).await.2;
    assert!(body.contains("Bản nháp một"));
    assert!(!body.contains("Bài đã đăng"));
    assert!(!body.contains("Bài đã xóa"));

    let body = list(&app, &cookie, "?status=trash", &[]).await.2;
    assert!(body.contains("Bài đã xóa"));
    assert!(!body.contains("Bản nháp một"));
    assert!(body.contains(&format!("/admin/posts/{trashed}/purge")));

    let body = list(&app, &cookie, "?status=published", &[]).await.2;
    assert!(body.contains("Bài đã đăng"));
    assert!(!body.contains("Bản nháp một"));
    assert!(body.contains("target=\"_blank\""));

    let body = list(&app, &cookie, "", &[]).await.2;
    assert!(body.contains("Bản nháp một") && body.contains("Bài đã đăng"));
    assert!(!body.contains("Bài đã xóa"));
    assert!(body.contains("rust"));

    let body = list(&app, &cookie, "?status=nonsense", &[]).await.2;
    assert!(body.contains("Bài đã đăng") && !body.contains("Bài đã xóa"));
}

#[tokio::test]
async fn list_marks_only_the_active_tab() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = list(&app, &cookie, "?status=trash", &[]).await.2;
    let tabs = body.split("class=\"tabs\"").nth(1).unwrap();
    let tabs = tabs.split("</nav>").next().unwrap();
    assert_eq!(tabs.matches("aria-current=\"page\"").count(), 1);
    let at = tabs.find("aria-current=\"page\"").unwrap();
    assert!(tabs[at..].contains("Thùng rác") || tabs[at..].contains("Trash"));
}

#[tokio::test]
async fn list_search_by_title() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    draft(&app, &user, "Đường về nhà").await;
    draft(&app, &user, "Chuyện khác").await;
    let trashed = draft(&app, &user, "Đường đã xóa").await;
    posts::trash(&app.db, &user, trashed).await.unwrap();
    let body = list(&app, &cookie, "?q=duong", &[]).await.2;
    assert!(body.contains("Đường về nhà"));
    assert!(!body.contains("Chuyện khác"));
    assert!(!body.contains("Đường đã xóa"));
    // q is ignored outside the All tab.
    let body = list(&app, &cookie, "?status=draft&q=duong", &[]).await.2;
    assert!(body.contains("Chuyện khác"));
}

#[tokio::test]
async fn list_paginates() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    for i in 0..21 {
        draft(&app, &user, &format!("Bài số {i:02}")).await;
    }
    let body = list(&app, &cookie, "", &[]).await.2;
    assert_eq!(body.matches("class=\"post-title\"").count(), 20);
    assert!(body.contains("page=2"));
    let body = list(&app, &cookie, "?page=2", &[]).await.2;
    assert_eq!(body.matches("class=\"post-title\"").count(), 1);
    assert!(body.contains("rel=\"prev\""));
}

#[tokio::test]
async fn list_escapes_titles() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    draft(&app, &user, "<img src=x onerror=1>").await;
    let body = list(&app, &cookie, "", &[]).await.2;
    assert!(!body.contains("<img src=x"));
    assert!(body.contains("&lt;img src=x onerror=1&gt;"));
}

#[tokio::test]
async fn list_is_bilingual() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let en = list(&app, &cookie, "", &[("accept-language", b"en")])
        .await
        .2;
    assert!(en.contains("Write a post"));
    let vi = list(&app, &cookie, "", &[("accept-language", b"vi")])
        .await
        .2;
    assert!(vi.contains("Viết bài mới"));
}

#[tokio::test]
async fn list_view_link_uses_public_host_in_split_mode() {
    let app = split_app().await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Xin chào").await;
    posts::publish(&app.db, &user, id).await.unwrap();
    let reply = get_with(
        &app,
        "admin.example.com",
        "/admin/posts?status=published",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    // The template escapes "/" in attribute values; browsers read it back.
    let html = reply.2.replace("&#x2f;", "/");
    assert!(html.contains("href=\"https://blog.example.com/posts/xin-chao\""));
}
