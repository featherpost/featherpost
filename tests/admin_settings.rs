//! The admin Settings page: the Site section.
mod common;

use common::*;

const HOST: &str = "localhost";

fn form(title: &str, zone: &str) -> String {
    format!("_csrf={CSRF}&title={title}&description=Ghi+ch%C3%BA&language=vi&timezone={zone}")
}

#[tokio::test]
async fn site_settings_form_saves_and_redirects() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = post_form(
        &app,
        HOST,
        "/admin/settings/site",
        &cookie,
        &form("Nh%E1%BA%ADt+k%C3%BD", "Asia%2FHo_Chi_Minh"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(reply.1["location"], "/admin/settings?saved=site");

    let site = featherpost::services::settings::site(&app.db)
        .await
        .unwrap();
    assert_eq!(site.title, "Nhật ký");
    assert_eq!(site.description, "Ghi chú");
    assert_eq!(site.language.code(), "vi");
    assert_eq!(site.timezone_name, "Asia/Ho_Chi_Minh");

    let page = get_with(
        &app,
        HOST,
        "/admin/settings?saved=site",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(page.0, 200);
    assert!(page.2.contains("value=\"Asia"));
    assert!(page.2.contains("Ho_Chi_Minh\""));
    assert!(!page.2.contains("<b>"));
    assert!(page.2.contains("Nhật ký"));
}

#[tokio::test]
async fn site_settings_rejects_bad_zone_with_422() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = post_form(
        &app,
        HOST,
        "/admin/settings/site",
        &cookie,
        &form("Blog", "Mars%2FBase"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    // What was typed comes back in the form.
    assert!(reply.2.contains("value=\"Mars"));
    assert!(reply.2.contains("Base\""));
    assert!(reply.2.contains("value=\"Blog\""));
    assert!(reply.2.contains(">Ghi chú</textarea>"));
    assert!(
        reply.2.contains("<option value=\"vi\" selected>"),
        "{}",
        reply.2
    );
    assert!(reply.2.contains("role=\"alert\""));
    let site = featherpost::services::settings::site(&app.db)
        .await
        .unwrap();
    assert_eq!(site.title, "Featherpost");
}

// ---- Logo and page icon ----

async fn settings_page(app: &TestApp, cookie: &str, query: &str) -> String {
    let (status, _, body) = get_with(
        app,
        HOST,
        &format!("/admin/settings{query}"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, 200);
    body
}

#[tokio::test]
async fn upload_logo_saves_and_redirects() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, headers, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "ghi-chep.png",
        &png(200, 50),
    )
    .await;
    assert_eq!(status, 303, "{body}");
    assert_eq!(headers["location"], "/admin/settings?saved=logo#site");
    let page = settings_page(&app, &cookie, "?saved=logo").await;
    assert!(page.contains("Logo changed. The blog shows it now."));
    assert!(page.contains(r#"src="/site-image/logo-"#), "{page}");
    assert!(page.contains("ghi-chep.png"));
    assert!(page.contains("200 × 50"));
    assert!(page.contains(r#"aria-label="Remove logo""#));
    assert!(page.contains("Change image"));
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action = 'settings.logo'")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn upload_without_csrf_is_403() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for csrf in [None, Some("wrong-token")] {
        let (status, _, _) = post_multipart(
            &app,
            HOST,
            "/admin/settings/logo",
            &cookie,
            csrf,
            "a.png",
            &png(200, 50),
        )
        .await;
        assert_eq!(status, 403, "{csrf:?}");
    }
    assert!(
        featherpost::services::site_images::branding(&app.db)
            .await
            .unwrap()
            .logo
            .is_none()
    );
}

#[tokio::test]
async fn upload_svg_is_422_with_message() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "logo.svg",
        svg,
    )
    .await;
    assert_eq!(status, 422);
    assert!(body.contains("Could not change the logo:"), "{body}");
    assert!(
        body.contains("“logo.svg” is not a PNG, JPG or WebP image."),
        "{body}"
    );
    assert!(
        featherpost::services::site_images::branding(&app.db)
            .await
            .unwrap()
            .logo
            .is_none()
    );
}

#[tokio::test]
async fn upload_over_2mb_is_422() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let mut big = png(200, 50);
    big.resize(2 * 1024 * 1024 + 10, 0);
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "big.png",
        &big,
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("“big.png” is larger than 2 MB."), "{body}");
    let mut huge = png(200, 50);
    huge.resize(5 * 1024 * 1024, 0);
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "huge.png",
        &huge,
    )
    .await;
    // Well past 2 MB the rest of the body is read and dropped, so the
    // answer still names the file (and the browser gets it, not a reset).
    assert_eq!(status, 422);
    assert!(body.contains("“huge.png” is larger than 2 MB."), "{body}");
}

#[tokio::test]
async fn icon_not_square_is_422() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/icon",
        &cookie,
        Some(CSRF),
        "wide.png",
        &png(800, 600),
    )
    .await;
    assert_eq!(status, 422);
    assert!(body.contains("Could not change the page icon:"), "{body}");
    assert!(
        body.contains("“wide.png” is 800 × 600; the icon must be square."),
        "{body}"
    );
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/icon",
        &cookie,
        Some(CSRF),
        "tiny.png",
        &png(64, 64),
    )
    .await;
    assert_eq!(status, 422);
    assert!(
        body.contains("“tiny.png” is 64 × 64; the icon must be at least 180 × 180."),
        "{body}"
    );
}

#[tokio::test]
async fn upload_without_a_file_is_422() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "",
        b"",
    )
    .await;
    assert_eq!(status, 422);
    assert!(body.contains("Choose an image first."), "{body}");
}

#[tokio::test]
async fn remove_logo_and_icon() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "l.png",
        &png(200, 50),
    )
    .await;
    post_multipart(
        &app,
        HOST,
        "/admin/settings/icon",
        &cookie,
        Some(CSRF),
        "i.png",
        &png(512, 512),
    )
    .await;
    let page = settings_page(&app, &cookie, "").await;
    assert!(page.contains(r#"aria-label="Remove own icon""#));
    assert!(page.contains(r#"src="/site-image/icon-"#));
    let (status, headers, _) = post_form(
        &app,
        HOST,
        "/admin/settings/logo/remove",
        &cookie,
        &format!("_csrf={CSRF}"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(
        headers["location"],
        "/admin/settings?saved=logo_removed#site"
    );
    let (status, headers, _) = post_form(
        &app,
        HOST,
        "/admin/settings/icon/remove",
        &cookie,
        &format!("_csrf={CSRF}"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(
        headers["location"],
        "/admin/settings?saved=icon_removed#site"
    );
    let page = settings_page(&app, &cookie, "?saved=icon_removed").await;
    assert!(page.contains("Own icon removed. The blog uses the default icon."));
    assert!(!page.contains("/site-image/"));
    assert!(page.contains("Upload image"));
    assert!(page.contains("Default Featherpost icon"));
    // A remove without the token changes nothing and is refused.
    let (status, _, _) = post_form(
        &app,
        HOST,
        "/admin/settings/logo/remove",
        &cookie,
        "",
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn logo_change_clears_cached_pages() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    get(&app, HOST, "/").await;
    let (_, _, home) = get(&app, HOST, "/").await;
    assert!(!home.contains("site-logo"));
    post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "l.png",
        &png(200, 50),
    )
    .await;
    let (_, _, home) = get(&app, HOST, "/").await;
    assert!(home.contains("site-logo"), "{home}");
}

#[tokio::test]
async fn settings_page_without_images() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let page = settings_page(&app, &cookie, "").await;
    assert!(page.contains("No logo"));
    assert!(page.contains("Upload image"));
    assert!(page.contains("Default Featherpost icon"));
    assert!(page.contains("Upload own icon"));
    assert!(page.contains(r#"enctype="multipart/form-data""#));
    assert!(page.contains(r#"accept="image/png,image/jpeg,image/webp""#));
    assert!(page.contains(r#"accept="image/png,image/jpeg,image/webp,image/x-icon""#));
    assert!(!page.contains("Remove logo"));
}
