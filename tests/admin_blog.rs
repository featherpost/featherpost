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
    // The phone list and the wide-screen nav both name the five sections.
    for title in [
        "Blog info",
        "About",
        "Logo, icon and cover",
        "Theme",
        "Fonts",
    ] {
        assert!(body.matches(title).count() >= 2, "{title}");
    }
    assert!(body.contains(r#"class="list section-list""#));
    assert!(body.contains(r#"class="section-nav""#));
    for id in ["info", "about", "logo", "theme", "fonts"] {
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
    assert!(body.contains(r#"action="/admin/blog/fonts""#));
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
        "Logo, icon, ảnh bìa",
        "Phông chữ",
        "Quay lại Blog",
        "Phông chữ chỉnh ở Blog › Phông chữ, dùng chung cho mọi theme.",
        "Theo theme · Vừa",
    ] {
        assert!(body.contains(text), "{text}");
    }
    let (_, body) = page(&app, &cookie, "/admin/blog/fonts").await;
    assert!(body.contains("Dùng chung cho mọi theme."));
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
    assert!(body.contains("Lora &#x2f; Theme default · Large"), "{body}");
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
async fn time_zone_is_chosen_from_a_list() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (_, body) = page(&app, &cookie, "/admin/blog/info").await;
    assert!(
        body.contains(r#"<select id="site-timezone" name="timezone""#),
        "{body}"
    );
    assert!(
        body.contains(r#"<option value="UTC" selected>UTC"#),
        "{body}"
    );
    assert!(body.contains(r#"<optgroup label="Asia">"#));
    assert!(
        body.contains(r#"<option value="Asia&#x2f;Ho_Chi_Minh">Ho Chi Minh (UTC+07)</option>"#)
    );
    assert!(body.contains("data-tz-suggest hidden"));

    let (status, _, body) = post_form(
        &app,
        HOST,
        "/admin/settings/site",
        &cookie,
        &format!("_csrf={CSRF}&title=Blog&description=&language=en&timezone=Asia%2FHo_Chi_Minh"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303, "{body}");
    let (_, body) = page(&app, &cookie, "/admin/blog/info").await;
    assert!(
        body.contains(r#"<option value="Asia&#x2f;Ho_Chi_Minh" selected>"#),
        "{body}"
    );
    assert!(body.contains(r#"<option value="UTC">UTC"#));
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
    assert!(body.contains("Sign-in, alerts, backups, language, light&#x2f;dark"));
    assert!(!body.contains("/admin/themes"));
    assert!(body.contains(r#"href="/admin/settings/account""#));
}

fn select_of<'a>(body: &'a str, name: &str) -> &'a str {
    let start = body.find(&format!(r#"<select id="fonts-{name}""#)).unwrap();
    let end = body[start..].find("</select>").unwrap();
    &body[start..start + end]
}

#[tokio::test]
async fn fonts_section_lists_the_catalog_and_links_the_stylesheet() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, body) = page(&app, &cookie, "/admin/blog/fonts").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("/fonts/fonts.css?v="), "{body}");
    assert!(body.contains(r#"action="/admin/blog/fonts""#));
    for name in ["heading", "body"] {
        let select = select_of(&body, name);
        assert_eq!(select.matches("<option").count(), 11, "{name}");
        assert!(select.contains(r#"<option value="" selected>Theme default</option>"#));
        assert!(select.contains(r#"<optgroup label="Serif">"#));
        assert!(select.contains(r#"<optgroup label="Sans">"#));
        let sans = &select[select.find(r#"<optgroup label="Sans">"#).unwrap()..];
        assert_eq!(sans.matches("<option").count(), 4, "{name}");
        let serif = &select[..select.find(r#"<optgroup label="Sans">"#).unwrap()];
        assert_eq!(serif.matches("<option").count(), 7, "{name}");
    }
    assert_eq!(body.matches(r#"name="scale""#).count(), 3);
    // The text size group reuses the shared segmented control.
    assert_eq!(
        body.matches(r#"<label class="segment"><input type="radio" name="scale""#)
            .count(),
        3
    );
    assert!(body.contains("data-fonts="));
    assert!(body.contains("Write simply, read with ease"));
    // Literata (the theme default) has an italic line.
    assert!(body.contains("font-literata"));
}

#[tokio::test]
async fn saving_fonts_changes_the_stylesheet_of_the_blog() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let url_of = |body: &str| {
        let at = body.find("/fonts/fonts.css?v=").unwrap();
        body[at..at + "/fonts/fonts.css?v=".len() + 16].to_string()
    };
    let (_, _, before) = get(&app, "localhost", "/").await;
    let before = url_of(&before);

    let (status, headers, body) = post_form(
        &app,
        HOST,
        "/admin/blog/fonts",
        &cookie,
        &format!("_csrf={CSRF}&heading=Merriweather&body=Nunito&scale=small"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303, "{body}");
    assert_eq!(headers["location"], "/admin/blog/fonts?saved=fonts");
    let (_, body) = page(&app, &cookie, "/admin/blog/fonts?saved=fonts").await;
    assert!(body.contains(r#"role="status""#));
    assert!(
        body.contains(r#"<option value="Merriweather" selected>"#),
        "{body}"
    );

    let (_, _, home) = get(&app, "localhost", "/").await;
    let after = url_of(&home);
    assert_ne!(before, after);
    let (status, _, css) = get(&app, "localhost", &after).await;
    assert_eq!(status, 200);
    assert!(css.contains(r#"--font-heading:"Merriweather""#), "{css}");
}

#[tokio::test]
async fn an_unknown_family_is_refused_and_nothing_is_saved() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, body) = post_form(
        &app,
        HOST,
        "/admin/blog/fonts",
        &cookie,
        &format!("_csrf={CSRF}&heading=Comic+Sans&body=&scale=normal"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains(r#"role="alert""#));
    assert!(body.contains(r#"href="/admin/blog/fonts" aria-current="page""#));
    let (_, body) = page(&app, &cookie, "/admin/blog/fonts").await;
    assert!(!body.contains("Comic Sans"));
    assert!(body.contains(r#"<option value="" selected>Theme default</option>"#));
}

#[tokio::test]
async fn the_italic_line_is_absent_for_a_family_without_italic() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (_, body) = page(&app, &cookie, "/admin/blog/fonts").await;
    assert!(body.contains("preview-italic"));
    let (status, _, _) = post_form(
        &app,
        HOST,
        "/admin/blog/fonts",
        &cookie,
        &format!("_csrf={CSRF}&heading=Playfair+Display&body=&scale=normal"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(status, 303);
    let (_, body) = page(&app, &cookie, "/admin/blog/fonts").await;
    let heading = &body[body.find(r#"data-role="heading""#).unwrap()..];
    let heading = &heading[..heading.find(r#"data-role="body""#).unwrap()];
    assert!(heading.contains("font-playfair-display"));
    assert!(!heading.contains("preview-italic"), "{heading}");
}

/// One definition of the segmented control; the Fonts text size reuses it, and
/// the section pattern switches to its phone form together with the tab bar.
#[test]
fn admin_css_has_one_segmented_control_and_aligned_breakpoints() {
    let css = include_str!("../assets/admin/admin.css");
    assert_eq!(css.matches("\n.segmented {").count(), 1);
    assert_eq!(css.matches("\n.segment span {").count(), 1);
    assert!(css.contains("@media (max-width: 767px) {\n  .sections {"));
    assert!(!css.contains("@media (max-width: 640px) {\n  .sections {"));
}

#[tokio::test]
async fn get_on_the_image_remove_addresses_redirects_to_the_logo_section() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for path in ["/admin/settings/logo/remove", "/admin/settings/icon/remove"] {
        let (status, headers, _) =
            get_with(&app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(status, 303, "{path}");
        assert_eq!(headers["location"], "/admin/blog/logo", "{path}");
        let (_, headers, _) = get_with(&app, HOST, path, &[]).await;
        assert_ne!(
            headers.get("location").map(|v| v.as_bytes()),
            Some(b"/admin/blog/logo".as_slice()),
            "{path} without a session"
        );
    }
}
