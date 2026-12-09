//! Admin error pages and the coming-later sections.
mod common;

use common::*;

const HOST: &str = "localhost";

#[tokio::test]
async fn unknown_admin_path_is_localised_404() {
    let app = app_with(&[]).await;
    let (status, headers, body) = get_signed_in(&app, HOST, "/admin/nope", &[]).await;
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("Page not found"));
    assert!(body.contains("class=\"sidebar\""));
    assert_eq!(headers["cache-control"], "no-store");
    assert!(headers.contains_key("content-security-policy"));
    assert_eq!(headers["x-robots-tag"], "noindex, nofollow");
    assert!(headers["content-type"].starts_with("text/html"));
}

#[tokio::test]
async fn not_found_signed_in_uses_admin_layout() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    featherpost::services::users::set_preferences(&app.db, 1, Some("vi"), "system")
        .await
        .unwrap();
    let (status, _, body) =
        get_with(&app, HOST, "/admin/nope", &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(status, 404);
    assert!(body.contains("Không tìm thấy trang"));
    assert!(body.contains("class=\"sidebar\""));
}

#[tokio::test]
async fn unknown_admin_path_without_session_redirects_to_login() {
    let app = app_with(&[]).await;
    let (status, headers, _) = get(&app, HOST, "/admin/nope").await;
    assert_eq!(status, 303);
    assert!(headers["location"].starts_with("/admin/login"));
}

#[tokio::test]
async fn forbidden_without_session_uses_auth_layout() {
    let app = app_with(&[]).await;
    let (status, headers, body) = send(
        &app,
        axum::http::Method::POST,
        HOST,
        "/admin/login",
        &[("content-type", b"application/x-www-form-urlencoded")],
        "username=a&password=b",
        None,
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert!(headers["content-type"].starts_with("text/html"));
    assert!(body.contains("Request not allowed"));
    assert!(!body.contains("class=\"account\""));
    assert!(!body.contains("class=\"sidebar\""));
    assert_eq!(headers["cache-control"], "no-store");
}

#[tokio::test]
async fn error_pages_leave_forms_api_and_assets_alone() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;

    let reply = post_form(
        &app,
        HOST,
        "/admin/settings/site",
        &cookie,
        &format!("_csrf={CSRF}&title=Blog&description=&language=vi&timezone=Mars%2FBase"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert!(reply.2.contains("<form"));

    let reply = send(
        &app,
        axum::http::Method::POST,
        HOST,
        "/api/v1/posts",
        &[("content-type", b"application/json")],
        "{}",
        None,
    )
    .await;
    assert_eq!(reply.0, 403);
    assert!(reply.1["content-type"].starts_with("application/json"));
    assert!(reply.2.trim_start().starts_with('{'));

    let reply = get(&app, HOST, "/admin/assets/nope.css").await;
    assert_eq!(reply.0, 404);
    assert!(reply.1["content-type"].starts_with("text/plain"));

    let (status, headers, _) = get_with(
        &app,
        HOST,
        "/admin/posts/new",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, 200);
    assert_ne!(
        headers["content-security-policy"],
        "default-src 'self'; frame-ancestors 'none'; base-uri 'self'"
    );
}

/// The text of the element that carries `aria-current="page"` inside the
/// `<nav class="{nav}">`, in page order (the item's visible label).
fn current_items(body: &str, nav: &str) -> Vec<String> {
    let start = body.find(&format!("<nav class=\"{nav}\"")).unwrap();
    let block = &body[start..start + body[start..].find("</nav>").unwrap()];
    block
        .split("<a ")
        .filter(|a| a.contains("aria-current=\"page\""))
        .map(|a| {
            let end = a.find("</a>").unwrap();
            let inner = &a[a.find('>').unwrap() + 1..end];
            // Drop tags, keep the label text.
            let mut text = String::new();
            let mut in_tag = false;
            for c in inner.chars() {
                match c {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    c if !in_tag => text.push(c),
                    _ => {}
                }
            }
            text
        })
        .collect()
}

#[tokio::test]
async fn coming_soon_sections_render() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    // Path, English name, Vietnamese name, version, English hint, Vietnamese hint.
    let sections = [
        (
            "/admin/media",
            "Images",
            "Ảnh",
            "v0.3",
            "Upload and manage images for your posts.",
            "Tải lên và quản lý ảnh cho bài viết.",
        ),
        (
            "/admin/themes",
            "Themes",
            "Theme",
            "v0.2",
            "The default theme is active. Theme upload and options come later.",
            "Đang dùng theme mặc định. Tải lên và tùy chọn theme sẽ có sau.",
        ),
        (
            "/admin/storage",
            "Storage",
            "Lưu trữ",
            "v0.3",
            "Disk usage, alerts and backups.",
            "Dung lượng đĩa, cảnh báo và sao lưu.",
        ),
        (
            "/admin/import",
            "Import",
            "Nhập file",
            "v0.2",
            "Import Markdown and HTML files or folders as drafts.",
            "Nhập file hoặc thư mục Markdown và HTML thành bản nháp.",
        ),
        (
            "/admin/notifications",
            "Notifications",
            "Thông báo",
            "v0.3",
            "Alerts about storage, backups and updates.",
            "Cảnh báo về dung lượng, sao lưu và bản cập nhật.",
        ),
    ];
    for (locale, vi) in [("en", false), ("vi", true)] {
        featherpost::services::users::set_preferences(&app.db, 1, Some(locale), "system")
            .await
            .unwrap();
        for section in sections {
            let (name, hint, soon) = if vi {
                (section.2, section.5, format!("Sẽ có trong {}.", section.3))
            } else {
                (section.1, section.4, format!("Coming in {}.", section.3))
            };
            let (status, _, body) =
                get_with(&app, HOST, section.0, &[("cookie", cookie.as_bytes())]).await;
            assert_eq!(status, 200, "{} {body}", section.0);
            assert!(body.contains(name), "{} {locale}", section.0);
            assert!(body.contains(&soon), "{} {locale}", section.0);
            assert!(body.contains(hint), "{} {locale}", section.0);
        }
    }
}

#[tokio::test]
async fn coming_soon_sections_highlight_the_right_nav_items() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    // Path, sidebar item, tab bar item (English labels).
    let cases: [(&str, &[&str], &[&str]); 5] = [
        ("/admin/media", &["Images"], &["Images"]),
        ("/admin/themes", &["Themes"], &["More"]),
        ("/admin/storage", &["Storage"], &["More"]),
        ("/admin/import", &["Posts"], &["Posts"]),
        ("/admin/notifications", &[], &["More"]),
    ];
    for (path, sidebar, tabs) in cases {
        let (status, _, body) = get_with(&app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(status, 200, "{path}");
        assert_eq!(current_items(&body, "sidebar"), sidebar, "{path} sidebar");
        assert_eq!(current_items(&body, "tabbar"), tabs, "{path} tabbar");
    }
}

#[tokio::test]
async fn trailing_slash_redirects_to_admin_signed_in_and_out() {
    let app = app_with(&[]).await;
    let (status, headers, _) = get(&app, HOST, "/admin/").await;
    assert_eq!(status, 308);
    assert_eq!(headers["location"], "/admin");
    assert_eq!(headers["x-robots-tag"], "noindex, nofollow");
    assert!(headers.contains_key("content-security-policy"));

    let cookie = signed_in(&app).await;
    let (status, headers, _) =
        get_with(&app, HOST, "/admin/", &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(status, 308);
    assert_eq!(headers["location"], "/admin");
    assert_eq!(headers["x-robots-tag"], "noindex, nofollow");
}

#[tokio::test]
async fn rendering_an_error_page_does_not_refresh_the_session() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    sqlx::query(
        "UPDATE sessions SET last_seen_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hour')",
    )
    .execute(&app.db.write)
    .await
    .unwrap();
    let before: String = sqlx::query_scalar("SELECT last_seen_at FROM sessions")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    // A public route, so only the error page looks at the session: no origin
    // header makes the write a 403 page.
    let (status, _, body) = send(
        &app,
        axum::http::Method::POST,
        HOST,
        "/admin/login",
        &[
            ("content-type", b"application/x-www-form-urlencoded"),
            ("cookie", cookie.as_bytes()),
        ],
        "username=a&password=b",
        None,
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("class=\"sidebar\""), "page knows the user");
    let after: String = sqlx::query_scalar("SELECT last_seen_at FROM sessions")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(before, after);
}

#[tokio::test]
async fn non_numeric_post_ids_are_a_404_page() {
    let app = app_with(&[]).await;
    for path in [
        "/admin/posts/abc/edit",
        "/admin/posts/abc/revisions",
        "/admin/posts/abc/purge",
    ] {
        let (status, _, body) = get_signed_in(&app, HOST, path, &[]).await;
        assert_eq!(status, 404, "{path} {body}");
        assert!(body.contains("Page not found"), "{path}");
    }
}

#[tokio::test]
async fn trailing_slash_redirect_is_admin_host_only_in_split_mode() {
    let app = split_app().await;
    let (status, headers, _) = get(&app, "admin.example.com", "/admin/").await;
    assert_eq!(status, 308);
    assert_eq!(headers["location"], "/admin");
    assert_eq!(headers["x-robots-tag"], "noindex, nofollow");

    let (status, headers, _) = get(&app, "blog.example.com", "/admin/").await;
    assert_eq!(status, 404);
    assert!(!headers.contains_key("location"));
}
