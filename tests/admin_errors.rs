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
        "email=a&password=b",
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

#[tokio::test]
async fn coming_soon_sections_render() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let sections = [
        ("/admin/media", "Images", "Ảnh", "v0.3"),
        ("/admin/themes", "Themes", "Theme", "v0.2"),
        ("/admin/storage", "Storage", "Lưu trữ", "v0.3"),
        ("/admin/import", "Import", "Nhập file", "v0.2"),
        ("/admin/notifications", "Notifications", "Thông báo", "v0.3"),
    ];
    for (locale, pick) in [("en", 0), ("vi", 1)] {
        featherpost::services::users::set_preferences(&app.db, 1, Some(locale), "system")
            .await
            .unwrap();
        for section in sections {
            let name = if pick == 0 { section.1 } else { section.2 };
            let (status, _, body) =
                get_with(&app, HOST, section.0, &[("cookie", cookie.as_bytes())]).await;
            assert_eq!(status, 200, "{} {body}", section.0);
            assert!(body.contains(name), "{} {locale}", section.0);
            assert!(body.contains(section.3), "{} {locale}", section.0);
        }
    }
}
