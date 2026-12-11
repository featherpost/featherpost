//! Blog › Blog info and Blog › Logo and icon (their forms still post to
//! `/admin/settings/…`), and the Settings sections.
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
    assert_eq!(reply.1["location"], "/admin/blog/info?saved=site");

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
        "/admin/blog/info?saved=site",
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

async fn logo_page(app: &TestApp, cookie: &str, query: &str) -> String {
    let (status, _, body) = get_with(
        app,
        HOST,
        &format!("/admin/blog/logo{query}"),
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
    assert_eq!(headers["location"], "/admin/blog/logo?saved=logo");
    let page = logo_page(&app, &cookie, "?saved=logo").await;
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
    let page = logo_page(&app, &cookie, "").await;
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
    assert_eq!(headers["location"], "/admin/blog/logo?saved=logo_removed");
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
    assert_eq!(headers["location"], "/admin/blog/logo?saved=icon_removed");
    let page = logo_page(&app, &cookie, "?saved=icon_removed").await;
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
async fn logo_section_without_images() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let page = logo_page(&app, &cookie, "").await;
    assert!(page.contains("No logo"));
    assert!(page.contains("Upload image"));
    assert!(page.contains("Default Featherpost icon"));
    assert!(page.contains("Upload own icon"));
    assert!(page.contains(r#"enctype="multipart/form-data""#));
    assert!(page.contains(r#"accept="image/png,image/jpeg,image/webp""#));
    assert!(page.contains(r#"accept="image/png,image/jpeg,image/webp,image/x-icon""#));
    assert!(!page.contains("Remove logo"));
}

// ---- Settings: one section at a time ----

async fn page_at(app: &TestApp, cookie: &str, path: &str) -> (u16, String) {
    let (status, _, body) = get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
    (status.as_u16(), body)
}

#[tokio::test]
async fn settings_index_lists_its_sections_and_shows_the_account() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, body) = page_at(&app, &cookie, "/admin/settings").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#"data-index="true""#));
    assert!(body.contains(r#"class="section-nav""#));
    assert!(body.contains(r#"href="/admin/settings/account" aria-current="page""#));
    assert!(body.contains(r#"href="/admin/settings/appearance""#));
    // The phone list: both sections with their summaries.
    assert!(body.contains("Account &amp; sign-in"));
    assert!(body.contains("Admin appearance"));
    assert!(body.contains(&format!("@{USERNAME}")));
    assert!(body.contains("Same as the browser · System"), "{body}");
    // Only the account section is shown, and no Site form at all.
    assert!(body.contains(r#"action="/admin/settings/password""#));
    assert!(!body.contains(r#"action="/admin/settings/preferences""#));
    assert!(!body.contains(r#"action="/admin/settings/site""#));
    assert!(!body.contains(r#"action="/admin/settings/logo""#));
}

#[tokio::test]
async fn settings_sections_show_only_themselves() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, body) = page_at(&app, &cookie, "/admin/settings/appearance").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#"data-index="false""#));
    assert!(body.contains(r#"href="/admin/settings/appearance" aria-current="page""#));
    assert!(body.contains(r#"action="/admin/settings/preferences""#));
    assert!(!body.contains(r#"action="/admin/settings/password""#));
    assert!(!body.contains(r#"action="/admin/settings/site""#));
    // The phone header: back to the index.
    assert!(body.contains(r#"class="section-back" href="/admin/settings""#));
    assert!(body.contains(r#"aria-label="Back to Settings""#));

    let (status, body) = page_at(&app, &cookie, "/admin/settings/account").await;
    assert_eq!(status, 200);
    assert!(body.contains(r#"action="/admin/settings/password""#));
    assert!(!body.contains(r#"action="/admin/settings/preferences""#));

    let (status, _) = page_at(&app, &cookie, "/admin/settings/nope").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn old_settings_addresses_land_on_their_section() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for (path, to) in [
        ("/admin/settings/site", "/admin/blog/info"),
        ("/admin/settings/logo", "/admin/blog/logo"),
        ("/admin/settings/icon", "/admin/blog/logo"),
        ("/admin/settings/username", "/admin/settings/account"),
        ("/admin/settings/password", "/admin/settings/account"),
        ("/admin/settings/sessions", "/admin/settings/account"),
        ("/admin/settings/preferences", "/admin/settings/appearance"),
    ] {
        let (status, headers, _) =
            get_with(&app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(status, 303, "{path}");
        assert_eq!(headers["location"], to, "{path}");
    }
}

#[tokio::test]
async fn preferences_error_shows_the_appearance_section() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = post_form(
        &app,
        HOST,
        "/admin/settings/preferences",
        &cookie,
        &format!("_csrf={CSRF}&locale=xx&color_mode=light"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert!(reply.2.contains(r#"action="/admin/settings/preferences""#));
    assert!(!reply.2.contains(r#"action="/admin/settings/password""#));
    assert!(reply.2.contains(r#"data-index="false""#));
}
