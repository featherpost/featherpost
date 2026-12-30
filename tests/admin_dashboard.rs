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
    assert_eq!(stat_values(&body), ["2", "1", "1", "1", "0"]);
    // Each count opens its tab of the post list.
    for status in ["published", "draft", "scheduled", "trash"] {
        let link = format!("<a class=\"stat stat-link\" href=\"/admin/posts?status={status}\">");
        assert!(body.contains(&link), "missing {link}");
    }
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
async fn dashboard_links_to_import() {
    let app = app_with(&[]).await;
    let (_, _, body) = get_signed_in(&app, HOST, "/admin", &[]).await;
    assert!(body.contains("href=\"/admin/import\""));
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

#[tokio::test]
async fn the_next_scheduled_post_shows_its_time_without_javascript() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let user = author(&app).await;
    let id = draft(&app, &user, "Hẹn giờ").await;
    let at: jiff::Timestamp = "2099-01-02T03:04:00Z".parse().unwrap();
    posts::schedule(&app.db, &user, id, at, jiff::Timestamp::now())
        .await
        .unwrap();
    let site = featherpost::services::settings::site(&app.db)
        .await
        .unwrap();
    let local = site.timezone.to_datetime(at);
    let (_, _, body) = get_with(&app, HOST, "/admin", &[("cookie", cookie.as_bytes())]).await;
    let card = body.split("data-format=\"datetime\">").nth(1).unwrap();
    let shown = card.split("</time>").next().unwrap();
    assert_eq!(shown, local.strftime("%Y-%m-%d %H:%M").to_string());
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
    // The version line links the source of the running version (AGPL-3.0 §13).
    let source = format!(
        "{}/tree/v{}",
        env!("CARGO_PKG_REPOSITORY"),
        env!("CARGO_PKG_VERSION")
    )
    .replace('/', "&#x2f;");
    assert!(more.contains(&format!("href=\"{source}\"")), "{more}");
    assert!(more.contains(">Mã nguồn</a>"), "{more}");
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

// ---- Roles: navigation, More, dashboard ----

/// The account `signed_in_as(app, role)` created.
async fn member(app: &TestApp, role: &str) -> User {
    repo::users::find_by_username(&app.db.read, &format!("{role}@example.com"))
        .await
        .unwrap()
        .unwrap()
}

async fn page_as(app: &TestApp, path: &str, cookie: &str) -> String {
    let (status, _, body) = get_with(
        app,
        HOST,
        path,
        &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
    )
    .await;
    assert_eq!(status, 200, "{path}: {body}");
    body
}

/// The hrefs of the desktop sidebar's items, in order.
fn sidebar_links(body: &str) -> Vec<String> {
    let start = body.find("<nav class=\"sidebar\"").expect("sidebar");
    let nav = &body[start..];
    let nav = &nav[..nav.find("</nav>").unwrap()];
    nav.split("<a href=\"")
        .skip(1)
        .filter(|item| item.contains("class=\"nav-item\""))
        .map(|item| item.split('"').next().unwrap().to_string())
        .collect()
}

/// The hrefs of the phone More list.
fn more_links(body: &str) -> Vec<String> {
    body.split("<a class=\"list-item\" href=\"")
        .skip(1)
        .map(|item| item.split('"').next().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn author_sidebar_has_five_items() {
    let app = app_with(&[]).await;
    for role in ["author", "editor"] {
        let cookie = signed_in_as(&app, role).await;
        let body = page_as(&app, "/admin", &cookie).await;
        assert_eq!(
            sidebar_links(&body),
            [
                "/admin",
                "/admin/posts",
                "/admin/media",
                "/admin/stats",
                "/admin/settings"
            ],
            "{role}"
        );
    }
}

#[tokio::test]
async fn admin_sidebar_has_members_item() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = page_as(&app, "/admin", &cookie).await;
    assert_eq!(
        sidebar_links(&body),
        [
            "/admin",
            "/admin/posts",
            "/admin/media",
            "/admin/stats",
            "/admin/blog",
            "/admin/portfolio",
            "/admin/storage",
            "/admin/users",
            "/admin/audit",
            "/admin/settings",
        ]
    );
}

#[tokio::test]
async fn author_more_lists_only_settings_with_the_note() {
    let app = app_with(&[]).await;
    measure_at(&app, 82).await;
    let cookie = signed_in_as(&app, "author").await;
    let body = page_as(&app, "/admin/more", &cookie).await;
    assert_eq!(more_links(&body), ["/admin/stats", "/admin/settings"]);
    assert!(
        body.contains("Blog, Lưu trữ và Thành viên do quản trị viên quản lý."),
        "{body}"
    );
    assert!(body.contains("Tác giả"), "{body}");
    assert!(nav_level(&body).is_none(), "{body}");
}

#[tokio::test]
async fn admin_more_counts_pending_invites() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let body = page_as(&app, "/admin/more", &cookie).await;
    assert_eq!(
        more_links(&body),
        [
            "/admin/stats",
            "/admin/blog",
            "/admin/portfolio",
            "/admin/storage",
            "/admin/users",
            "/admin/audit",
            "/admin/settings"
        ]
    );
    assert!(!body.contains("chờ</span>"), "{body}");
    assert!(!body.contains("Blog, Lưu trữ và Thành viên do quản trị viên quản lý."));
    let admin = author(&app).await;
    featherpost::services::accounts::invite(
        &app.db,
        &admin,
        "lan@gmail.com",
        featherpost::security::permissions::Role::Author,
        jiff::Timestamp::now(),
    )
    .await
    .unwrap();
    let body = page_as(&app, "/admin/more", &cookie).await;
    assert!(body.contains("1 chờ</span>"), "{body}");
}

#[tokio::test]
async fn author_dashboard_hides_storage_and_backup_cards() {
    let app = app_with(&[]).await;
    measure_at(&app, 82).await;
    let cookie = signed_in_as(&app, "author").await;
    let admin = author(&app).await;
    let me = member(&app, "author").await;
    for title in ["Của admin một", "Của admin hai"] {
        let id = draft(&app, &admin, title).await;
        posts::publish(&app.db, &admin, id).await.unwrap();
    }
    let gone = draft(&app, &admin, "Admin bỏ đi").await;
    posts::trash(&app.db, &admin, gone).await.unwrap();
    draft(&app, &me, "Nháp của tôi").await;

    let body = page_as(&app, "/admin", &cookie).await;
    assert!(!body.contains("stat-storage"), "{body}");
    assert!(!body.contains("stat-backup"), "{body}");
    assert!(!body.contains("storage-banner"), "{body}");
    assert!(!body.contains("href=\"/admin/storage\""), "{body}");
    assert!(nav_level(&body).is_none());
    // Only the author's own posts: 0 published, 1 draft, 0 scheduled, 0 trash.
    assert_eq!(stat_values(&body), ["0", "1", "0", "0", "0"]);
    assert!(body.contains("Nháp của tôi"));
    assert!(!body.contains("Của admin một"));
    assert_eq!(body.matches("class=\"recent-row\"").count(), 1);
}

#[tokio::test]
async fn editor_dashboard_counts_everybody() {
    let app = app_with(&[]).await;
    measure_at(&app, 82).await;
    let cookie = signed_in_as(&app, "editor").await;
    let admin = author(&app).await;
    let me = member(&app, "editor").await;
    let id = draft(&app, &admin, "Của admin").await;
    posts::publish(&app.db, &admin, id).await.unwrap();
    draft(&app, &me, "Của biên tập").await;
    let body = page_as(&app, "/admin", &cookie).await;
    assert_eq!(stat_values(&body), ["1", "1", "0", "0", "0"]);
    assert!(body.contains("Của admin") && body.contains("Của biên tập"));
    assert!(!body.contains("stat-storage"), "{body}");
    assert!(!body.contains("stat-backup"), "{body}");
}

#[tokio::test]
async fn the_dashboard_shows_views_of_seven_days() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let today = jiff::tz::TimeZone::UTC
        .to_datetime(jiff::Timestamp::now())
        .date();
    for (back, views) in [(0, 96), (3, 1317), (8, 500)] {
        let day = today.saturating_sub(jiff::ToSpan::days(back)).to_string();
        repo::views::add_site(&app.db.write, &day, views)
            .await
            .unwrap();
    }
    let body = page_as(&app, "/admin", &cookie).await;
    assert!(body.contains("Lượt xem 7 ngày"), "{body}");
    assert!(body.contains("href=\"/admin/stats\""));
    assert!(stat_values(&body).contains(&"1.413".to_string()), "{body}");
    assert!(body.contains("Hôm nay 96"), "{body}");
    assert!(body.contains("<svg class=\"spark\""), "{body}");
}

#[tokio::test]
async fn dashboard_shows_the_newest_notices() {
    use featherpost::services::notifications::{self, Channels, Severity};
    let app = app_with(&[]).await;
    for version in ["9.0.1", "9.0.2", "9.0.3", "9.0.4"] {
        let mut tx = app.db.write.begin().await.unwrap();
        notifications::raise(
            &mut tx,
            "update.available",
            Severity::Info,
            &serde_json::json!({"version": version, "url": "https://github.com/x"}),
            None,
            false,
            &Channels::default(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let (status, _, body) = get_signed_in(&app, HOST, "/admin", &[]).await;
    assert_eq!(status, 200, "{body}");
    let card = body.split("dashboard-notices").nth(1).unwrap();
    assert!(card.contains("9.0.4") && card.contains("9.0.2"), "{card}");
    assert!(!card.contains("9.0.1"), "only the three newest: {card}");
    assert!(card.contains("notifications\""), "links to the list");
}

#[tokio::test]
async fn dashboard_notices_empty() {
    let app = app_with(&[]).await;
    let (_, _, body) = get_signed_in(&app, HOST, "/admin", &[]).await;
    let card = body.split("dashboard-notices").nth(1).unwrap();
    assert!(card.contains("recent-empty"), "{card}");
}
