//! The admin Blog page: Blog info, Logo and icon, Theme and Fonts, one
//! section at a time, and the old addresses that lead to it.
mod common;

use common::*;

const HOST: &str = "localhost";

async fn page(app: &TestApp, cookie: &str, path: &str) -> (u16, String) {
    let (status, _, body) = get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
    (status.as_u16(), body)
}

#[tokio::test]
async fn index_lists_the_sections_and_shows_blog_info() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, body) = page(&app, &cookie, "/admin/blog").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("<title>Blog · Featherpost</title>"), "{body}");
    assert!(body.contains(r#"data-index="true""#));
    // The phone list and the wide-screen nav both name the four sections.
    for title in ["Blog info", "Logo and icon", "Theme", "Fonts"] {
        assert!(body.matches(title).count() >= 2, "{title}");
    }
    assert!(body.contains(r#"class="list section-list""#));
    assert!(body.contains(r#"class="section-nav""#));
    for id in ["info", "logo", "theme", "fonts"] {
        assert!(
            body.contains(&format!(r#"href="/admin/blog/{id}""#)),
            "{id}"
        );
    }
    assert!(body.contains(r#"href="/admin/blog/info" aria-current="page""#));
    // Summaries under each row.
    assert!(body.contains("Featherpost · English · UTC"), "{body}");
    assert!(body.contains("No logo, default icon"), "{body}");
    assert!(body.contains("Default 1.1.0"), "{body}");
    assert!(body.contains("Theme default · Normal"), "{body}");
    // The info section only.
    assert!(body.contains(r#"action="/admin/settings/site""#));
    assert!(!body.contains(r#"action="/admin/settings/logo""#));
    assert!(!body.contains(r#"action="/admin/themes/upload""#));
    // Sidebar item Blog; on phones the More tab.
    assert!(body.contains(r#"href="/admin/blog" aria-current="page""#));
    assert!(body.contains(r#"href="/admin/more" aria-current="page""#));
    // No back link on the index.
    assert!(!body.contains("section-back"));
}

#[tokio::test]
async fn sections_show_only_themselves() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;

    let (status, body) = page(&app, &cookie, "/admin/blog/theme").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#"data-index="false""#));
    assert!(body.contains(r#"class="theme-grid""#));
    assert!(body.contains(r#"action="/admin/themes/upload""#));
    assert!(body.contains("Fonts are set in Blog › Fonts and apply to every theme."));
    assert!(!body.contains(r#"action="/admin/settings/site""#));
    assert!(body.contains(r#"href="/admin/blog/theme" aria-current="page""#));
    assert!(body.contains(r#"class="section-back" href="/admin/blog""#));
    assert!(body.contains(r#"aria-label="Back to Blog""#));

    let (status, body) = page(&app, &cookie, "/admin/blog/logo").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#"action="/admin/settings/logo""#));
    assert!(body.contains(r#"action="/admin/settings/icon""#));
    assert!(!body.contains(r#"action="/admin/settings/site""#));
    assert!(!body.contains(r#"class="theme-grid""#));

    let (status, body) = page(&app, &cookie, "/admin/blog/info").await;
    assert_eq!(status, 200);
    assert!(body.contains(r#"action="/admin/settings/site""#));
    assert!(!body.contains(r#"action="/admin/settings/logo""#));

    let (status, body) = page(&app, &cookie, "/admin/blog/fonts").await;
    assert_eq!(status, 200);
    assert!(body.contains("Font settings arrive with this release."));
    assert!(!body.contains(r#"action="/admin/settings/site""#));

    let (status, _) = page(&app, &cookie, "/admin/blog/nope").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn vietnamese_copy() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    featherpost::services::users::set_preferences(&app.db, 1, Some("vi"), "system")
        .await
        .unwrap();
    let (_, body) = page(&app, &cookie, "/admin/blog/theme").await;
    for text in [
        "Thông tin blog",
        "Logo và icon",
        "Phông chữ",
        "Quay lại Blog",
        "Phông chữ chỉnh ở Blog › Phông chữ, dùng chung cho mọi theme.",
        "Theo theme · Vừa",
    ] {
        assert!(body.contains(text), "{text}");
    }
    let (_, body) = page(&app, &cookie, "/admin/blog/fonts").await;
    assert!(body.contains("Phần chọn phông chữ sẽ có trong bản này."));
}

#[tokio::test]
async fn summaries_follow_the_stored_values() {
    let app = app_with(&[]).await;
    save_site_image(&app, "logo", &png(200, 50)).await;
    let cookie = signed_in(&app).await;
    let user = featherpost::repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    featherpost::services::fonts::save(
        &app.db,
        &user,
        &featherpost::services::fonts::FontsInput {
            heading: "Lora",
            body: "",
            scale: "large",
        },
    )
    .await
    .unwrap();
    let (_, body) = page(&app, &cookie, "/admin/blog").await;
    assert!(body.contains("Logo set, default icon"), "{body}");
    assert!(body.contains("Lora · Large"), "{body}");
}

#[tokio::test]
async fn old_theme_and_site_addresses_redirect() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for (path, to) in [
        ("/admin/themes", "/admin/blog/theme"),
        (
            "/admin/themes?saved=options",
            "/admin/blog/theme?saved=options",
        ),
        (
            "/admin/themes?saved=installed&theme=paper@1.0.0",
            "/admin/blog/theme?saved=installed&theme=paper@1.0.0",
        ),
        ("/admin/settings/site", "/admin/blog/info"),
    ] {
        let (status, headers, _) =
            get_with(&app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(status, 303, "{path}");
        assert_eq!(headers["location"], to, "{path}");
    }
}

#[tokio::test]
async fn saving_lands_on_the_section() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, headers, body) = post_form(
        &app,
        HOST,
        "/admin/settings/site",
        &cookie,
        &format!("_csrf={CSRF}&title=Blog&description=&language=en&timezone=UTC"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303, "{body}");
    assert_eq!(headers["location"], "/admin/blog/info?saved=site");
    let (_, body) = page(&app, &cookie, "/admin/blog/info?saved=site").await;
    assert!(body.contains(r#"role="status""#));

    let (status, headers, body) = post_form(
        &app,
        HOST,
        "/admin/themes/default/activate",
        &cookie,
        &format!("_csrf={CSRF}"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303, "{body}");
    assert!(
        headers["location"].starts_with("/admin/blog/theme?saved=activated"),
        "{}",
        headers["location"]
    );

    // A refused site form comes back on its section.
    let (status, _, body) = post_form(
        &app,
        HOST,
        "/admin/settings/site",
        &cookie,
        &format!("_csrf={CSRF}&title=Blog&description=&language=en&timezone=Mars%2FBase"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 422);
    assert!(body.contains(r#"data-index="false""#));
    assert!(body.contains(r#"href="/admin/blog/info" aria-current="page""#));
}

#[tokio::test]
async fn menu_names_blog_instead_of_themes() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (_, body) = page(&app, &cookie, "/admin").await;
    assert!(
        body.contains(r#"href="/admin/blog" class="nav-item">"#),
        "{body}"
    );
    assert!(body.contains("<span>Blog</span>"));
    assert!(!body.contains("/admin/themes"));
    assert!(body.contains(r#"href="/admin/settings/account""#));

    let (_, body) = page(&app, &cookie, "/admin/more").await;
    assert!(body.contains(r#"href="/admin/blog""#));
    assert!(body.contains("Name, logo, theme, fonts"));
    // minijinja writes "/" as an entity.
    assert!(body.contains("Sign-in, alerts, language, light&#x2f;dark"));
    assert!(!body.contains("/admin/themes"));
    assert!(body.contains(r#"href="/admin/settings/account""#));
}
