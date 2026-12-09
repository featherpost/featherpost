//! The admin dashboard page: counts, recent posts, language, empty state.
mod common;

use common::*;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::{self, User};

const HOST: &str = "localhost";

async fn author(app: &TestApp) -> User {
    repo::users::find_by_email(&app.db.read, EMAIL)
        .await
        .unwrap()
        .unwrap()
}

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
        tags: &[],
    };
    posts::save(&app.db, user, id, &d).await.unwrap();
    id
}

/// The text of every `<span class="stat-value">`, in page order.
fn stat_values(body: &str) -> Vec<String> {
    body.split("<span class=\"stat-value\">")
        .skip(1)
        .map(|rest| rest.split('<').next().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn dashboard_shows_counts_and_recent() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let now = jiff::Timestamp::now();
    for title in ["Một", "Hai"] {
        let id = draft(&app, &user, title).await;
        posts::publish(&app.db, &user, id).await.unwrap();
    }
    let drafted = draft(&app, &user, "Nháp").await;
    let scheduled = draft(&app, &user, "Hẹn giờ").await;
    let at = now + jiff::SignedDuration::from_hours(48);
    posts::schedule(&app.db, &user, scheduled, at, now)
        .await
        .unwrap();
    let trashed = draft(&app, &user, "Đã xóa").await;
    posts::trash(&app.db, &user, trashed).await.unwrap();

    let (status, _, body) = get_with(&app, HOST, "/admin", &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body.matches("class=\"stat\"").count() + body.matches("class=\"stat stat-link\"").count(),
        4
    );
    assert_eq!(stat_values(&body), ["2", "1", "1", "1"]);
    assert!(body.contains("href=\"/admin/posts?status=trash\""));
    assert!(body.contains("data-format=\"datetime\""));
    for id in [drafted, scheduled] {
        assert!(body.contains(&format!("href=\"/admin/posts/{id}/edit\"")));
    }
    assert!(!body.contains(&format!("href=\"/admin/posts/{trashed}/edit\"")));
    assert_eq!(body.matches("class=\"recent-row\"").count(), 4);
    assert!(body.contains("chip-scheduled"));
}

#[tokio::test]
async fn dashboard_in_vietnamese() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    users::set_preferences(&app.db, user.id, Some("vi"), "system")
        .await
        .unwrap();
    let (status, _, body) = get_with(&app, HOST, "/admin", &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(status, 200, "{body}");
    for text in ["Tổng quan", "Viết bài mới", "Bài gần đây"] {
        assert!(body.contains(text), "missing {text}");
    }
}

#[tokio::test]
async fn dashboard_empty_state() {
    let app = app_with(&[]).await;
    let (status, _, body) = get_signed_in(&app, HOST, "/admin", &[]).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("class=\"page-head page-head-dashboard\""));
    assert!(body.contains("No posts yet."));
    assert!(!body.contains("class=\"recent-row\""));
    assert!(body.contains("href=\"/admin/posts/new\""));
}

#[tokio::test]
async fn dashboard_has_no_import_link() {
    let app = app_with(&[]).await;
    let (_, _, body) = get_signed_in(&app, HOST, "/admin", &[]).await;
    assert!(!body.contains("href=\"/admin/import\""));
}
