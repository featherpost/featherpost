//! The admin dashboard page: counts, recent posts, language, empty state.
mod common;

use common::*;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::users::{self, User};

const HOST: &str = "localhost";

async fn author(app: &TestApp) -> User {
    repo::users::find_by_username(&app.db.read, USERNAME)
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
        cover_media_id: None,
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

#[tokio::test]
async fn recent_rows_show_updated_at_even_when_scheduled() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let now = jiff::Timestamp::now();
    let id = draft(&app, &user, "Hẹn giờ").await;
    let at = now + jiff::SignedDuration::from_hours(48);
    posts::schedule(&app.db, &user, id, at, now).await.unwrap();
    sqlx::query("UPDATE posts SET updated_at = '2026-12-01T08:00:00.000Z' WHERE id = ?")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();

    let (_, _, body) = get_with(&app, HOST, "/admin", &[("cookie", cookie.as_bytes())]).await;
    let recent = body.split("class=\"card recent\"").nth(1).unwrap();
    assert!(recent.contains("chip-scheduled"));
    assert!(
        recent.contains("datetime=\"2026-12-01T08:00:00.000Z\""),
        "{recent}"
    );
    let scheduled_at = featherpost::db::timestamp(at);
    assert!(!recent.contains(&scheduled_at));
    // The next scheduled time stays in the Scheduled card.
    assert!(body.contains(&format!("datetime=\"{scheduled_at}\"")));
}

// ---- Storage tile, banner and menu percent ----

use featherpost::services::storage::DiskUsage;

const VI_HDR: &[(&str, &[u8])] = &[("accept-language", b"vi")];

/// Measure the disk at `percent` of 40 GB used.
async fn measure_at(app: &TestApp, percent: u64) {
    let total = 40_000_000_000u64;
    let used = total / 100 * percent;
    *app.state.disk_probe.write().unwrap() = Some(DiskUsage::new(total, total - used));
    featherpost::jobs::storage::tick(&app.state).await.unwrap();
}

/// The sidebar's "Lưu trữ" percent chip, if any.
fn nav_level(body: &str) -> Option<String> {
    body.split("<span class=\"nav-level ")
        .nth(1)
        .map(|rest| rest.split("</span>").next().unwrap().to_string())
}

#[tokio::test]
async fn warning_shows_tile_banner_and_menu_percent() {
    let app = app_with(&[]).await;
    measure_at(&app, 82).await;
    let (_, _, body) = get_signed_in(&app, HOST, "/admin", VI_HDR).await;
    assert!(body.contains("Dung lượng"), "{body}");
    assert!(body.contains("82%"));
    assert!(body.contains("32,8 / 40 GB"));
    assert!(body.contains("href=\"/admin/storage\""));
    assert!(body.contains("Ổ đĩa đã dùng 82%. Còn 7,2 GB. Upload sẽ bị khóa khi đạt 95%."));
    let chip = nav_level(&body).expect("sidebar percent");
    assert!(chip.starts_with("level-warning\">82%"), "{chip}");
    let (_, _, more) = get_signed_in(&app, HOST, "/admin/more", VI_HDR).await;
    assert!(nav_level(&more).unwrap().starts_with("level-warning\">82%"));
}

#[tokio::test]
async fn ok_level_has_no_banner_and_no_menu_percent() {
    let app = app_with(&[]).await;
    measure_at(&app, 50).await;
    let (_, _, body) = get_signed_in(&app, HOST, "/admin", VI_HDR).await;
    assert!(body.contains("50%"));
    assert!(!body.contains("storage-banner"));
    assert!(nav_level(&body).is_none());
    let (_, _, more) = get_signed_in(&app, HOST, "/admin/more", VI_HDR).await;
    assert!(nav_level(&more).is_none());
}

#[tokio::test]
async fn blocked_level_shows_the_locked_banner() {
    let app = app_with(&[]).await;
    measure_at(&app, 96).await;
    let (_, _, body) = get_signed_in(&app, HOST, "/admin", VI_HDR).await;
    assert!(body.contains("Upload đang bị khóa"), "{body}");
    assert!(nav_level(&body).unwrap().starts_with("level-blocked\">96%"));
}

#[tokio::test]
async fn no_snapshot_shows_measuring() {
    let app = app_with(&[]).await;
    let (_, _, body) = get_signed_in(&app, HOST, "/admin", VI_HDR).await;
    assert!(body.contains("Đang đo…"), "{body}");
    assert!(!body.contains("storage-banner"));
    assert!(nav_level(&body).is_none());
}

#[tokio::test]
async fn english_uses_the_dot_separator() {
    let app = app_with(&[]).await;
    measure_at(&app, 82).await;
    let (_, _, body) = get_signed_in(&app, HOST, "/admin", &[("accept-language", b"en")]).await;
    assert!(body.contains("32.8 / 40 GB"), "{body}");
}
