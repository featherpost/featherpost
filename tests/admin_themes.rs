//! Blog › Theme: list, upload, preview, activate, delete, options.

mod common;

use common::*;
use featherpost::repo;
use featherpost::services::{staging, themes};

const HOST: &str = "localhost";

async fn page(app: &TestApp, cookie: &str, query: &str) -> (u16, String) {
    let (status, _, body) = get_with(
        app,
        HOST,
        &format!("/admin/blog/theme{query}"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    (status.as_u16(), body)
}

async fn post(app: &TestApp, cookie: &str, path: &str, body: &str) -> Reply {
    post_form_from(app, HOST, path, cookie, body, &[], None).await
}

fn csrf_body() -> String {
    format!("_csrf={CSRF}")
}

async fn upload(app: &TestApp, cookie: &str, zip: &[u8]) -> Reply {
    post_multipart(
        app,
        HOST,
        "/admin/themes/upload",
        cookie,
        Some(CSRF),
        "theme.zip",
        zip,
    )
    .await
}

/// The card of the theme `key` in the page (from its opening tag to the next card).
fn card<'a>(body: &'a str, key: &str) -> &'a str {
    let marker = format!("data-theme=\"{key}\"");
    let start = body
        .find(&marker)
        .unwrap_or_else(|| panic!("no card {key}"));
    let rest = &body[start..];
    let end = rest[1..]
        .find("data-theme=\"")
        .map_or(rest.len(), |i| i + 1);
    &rest[..end]
}

async fn install(app: &TestApp, name: &str, version: &str) {
    let user = admin_user(app).await;
    themes::install(
        &app.state.theme_parts(),
        &user,
        &theme_zip(name, version),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
}

async fn admin_user(app: &TestApp) -> featherpost::services::users::User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

/// The page text with the `/` minijinja escapes put back.
fn unescape(body: &str) -> String {
    body.replace("&#x2f;", "/")
}

async fn home(app: &TestApp) -> String {
    get(app, HOST, "/").await.2
}

#[tokio::test]
async fn page_lists_the_builtin_theme_as_active() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, body) = page(&app, &cookie, "").await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains("Coming in"), "no placeholder");
    assert!(body.contains("Upload theme .zip"));
    assert!(body.contains(r#"action="/admin/themes/upload""#));
    assert!(body.contains(r#"enctype="multipart/form-data""#));
    let builtin = card(&body, "default");
    assert!(builtin.contains("chip-published"), "{builtin}");
    assert!(builtin.contains("Active"));
    assert!(builtin.contains("1.1.0"));
    assert!(builtin.contains(r#"action="/admin/themes/default/preview""#));
    assert!(builtin.contains(r#"target="_blank""#));
    // The built-in theme cannot be deleted, and it is already active.
    assert!(!builtin.contains("/delete"));
    assert!(!builtin.contains("/activate"));
    // Options of the built-in theme, from its declarations.
    assert!(body.contains(r#"action="/admin/themes/options""#));
    assert!(body.contains(r#"type="color""#));
    assert!(body.contains(r##"value="#15171c""##));
    assert!(body.contains("Accent colour"));
    // Quick picks beside the colour field, shown by the script.
    assert!(body.contains(r#"data-swatches="option-accent" hidden"#));
    assert!(body.contains(r##"data-color="#2448a8""##));
    assert!(body.contains(r#"aria-label="Blue""#));
    assert!(body.contains(r#"name="show_toc""#));
    assert!(body.contains("Show the table of contents"));
    // The sidebar item is highlighted; on phones the "More" tab.
    assert!(body.contains(r#"href="/admin/blog" aria-current="page""#));
    assert!(body.contains(r#"href="/admin/more" aria-current="page""#));

    featherpost::services::users::set_preferences(&app.db, 1, Some("vi"), "system")
        .await
        .unwrap();
    let (_, body) = page(&app, &cookie, "").await;
    assert!(body.contains("Tải theme .zip lên"));
    assert!(card(&body, "default").contains("Đang dùng"));
    assert!(body.contains("Màu nhấn"));
}

#[tokio::test]
async fn upload_installs_and_lists_the_theme() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, headers, body) = upload(&app, &cookie, &theme_zip("paper", "1.0.0")).await;
    assert_eq!(status, 303, "{body}");
    assert!(
        headers["location"].starts_with("/admin/blog/theme?saved=installed&theme=paper@1.0.0"),
        "{headers:?}"
    );
    let (status, body) = page(&app, &cookie, "?saved=installed&theme=paper@1.0.0").await;
    assert_eq!(status, 200);
    assert!(body.contains("paper 1.0.0 is installed"), "{body}");
    let paper = card(&body, "paper@1.0.0");
    assert!(paper.contains("Installed"));
    assert!(!paper.contains("chip-published"));
    assert!(paper.contains(r#"action="/admin/themes/paper@1.0.0/activate""#));
    assert!(paper.contains(">Activate<"));
    assert!(paper.contains(r#"action="/admin/themes/paper@1.0.0/delete""#));
    assert!(paper.contains(r#"action="/admin/themes/paper@1.0.0/preview""#));
    // Nothing changed on the public site.
    assert!(!home(&app).await.contains("theme-marker"));
}

#[tokio::test]
async fn upload_warnings_are_shown_after_the_install() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    // No screenshot, LICENSE or README.
    let (status, headers, body) = upload(&app, &cookie, &theme_zip("paper", "1.0.0")).await;
    assert_eq!(status, 303, "{body}");
    let location = &headers["location"];
    assert_eq!(
        location,
        "/admin/blog/theme?saved=installed&theme=paper@1.0.0&warn=no_screenshot,no_license,no_readme"
    );
    let query = location.trim_start_matches("/admin/blog/theme");
    let (status, body) = page(&app, &cookie, query).await;
    assert_eq!(status, 200);
    assert!(body.contains("paper 1.0.0 is installed"), "{body}");
    assert!(body.contains("no screenshot"), "{body}");
    assert!(body.contains("no LICENSE"), "{body}");
    assert!(body.contains("no README"), "{body}");
    // Unknown codes are ignored.
    let (_, body) = page(
        &app,
        &cookie,
        "?saved=installed&theme=paper@1.0.0&warn=%3Cb%3Ex,nope",
    )
    .await;
    assert!(!body.contains("theme-warnings"), "{body}");

    // A theme with all three: no warnings.
    let mut files = theme_files("ink", "1.0.0");
    files.push(("assets/screenshot.png".into(), png(32, 20)));
    files.push(("LICENSE".into(), b"MIT".to_vec()));
    files.push(("README.md".into(), b"# Ink".to_vec()));
    let (status, headers, body) = upload(&app, &cookie, &zip_of(&files)).await;
    assert_eq!(status, 303, "{body}");
    assert_eq!(
        headers["location"],
        "/admin/blog/theme?saved=installed&theme=ink@1.0.0"
    );
}

#[tokio::test]
async fn a_broken_upload_shows_the_reason() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let broken = zip_of(&with_file(
        theme_files("paper", "1.0.0"),
        "templates/post.html",
        "{% extends \"base.html\" %}{% block content %}<script>x</script>{% endblock %}",
    ));
    let (status, _, body) = upload(&app, &cookie, &broken).await;
    assert_eq!(status, 422, "{body}");
    assert!(
        unescape(&body).contains("The theme was refused: templates/post.html: line 1:"),
        "{body}"
    );
    assert!(body.contains(r#"role="alert""#));
    // The page is still the full Themes page.
    assert!(body.contains(r#"data-theme="default""#));
    assert!(!body.contains(r#"data-theme="paper@1.0.0""#));

    // A reason without a file.
    let (status, _, body) = upload(&app, &cookie, b"not a zip").await;
    assert_eq!(status, 422);
    assert!(body.contains("The file is not a zip archive"), "{body}");
    assert!(!body.contains("{detail}"));

    // No file at all.
    let (status, _, body) = upload(&app, &cookie, b"").await;
    assert_eq!(status, 422);
    assert!(body.contains("Choose a theme .zip file first."), "{body}");

    // Already installed.
    install(&app, "paper", "1.0.0").await;
    let (status, _, body) = upload(&app, &cookie, &theme_zip("paper", "1.0.0")).await;
    assert_eq!(status, 422);
    assert!(body.contains("paper 1.0.0 is already installed"), "{body}");
}

#[tokio::test]
async fn an_upload_over_the_limit_is_refused_with_the_size() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let big = vec![0u8; themes::THEME_ZIP_MAX + 1];
    let (status, _, body) = upload(&app, &cookie, &big).await;
    assert_eq!(status, 422, "{body}");
    assert!(
        body.contains("The theme file is larger than 20 MB."),
        "{body}"
    );
}

#[tokio::test]
async fn activate_moves_the_chip_and_changes_the_site() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    install(&app, "paper", "1.0.0").await;
    install(&app, "paper", "1.1.0").await;
    let (status, headers, body) = post(
        &app,
        &cookie,
        "/admin/themes/paper@1.1.0/activate",
        &csrf_body(),
    )
    .await;
    assert_eq!(status, 303, "{body}");
    assert_eq!(
        headers["location"],
        "/admin/blog/theme?saved=activated&theme=paper@1.1.0"
    );
    assert!(home(&app).await.contains("theme-marker paper 1.1.0"));

    let (_, body) = page(&app, &cookie, "?saved=activated&theme=paper@1.1.0").await;
    assert!(
        body.contains("paper 1.1.0 is now the site’s theme."),
        "{body}"
    );
    let active = card(&body, "paper@1.1.0");
    assert!(active.contains("chip-published") && active.contains("Active"));
    assert!(
        !active.contains("/delete"),
        "the active version cannot be deleted"
    );
    let older = card(&body, "paper@1.0.0");
    assert!(older.contains("Older version"), "{older}");
    assert!(older.contains("Roll back to this version"));
    let builtin = card(&body, "default");
    assert!(builtin.contains("Installed") && builtin.contains(">Activate<"));
    assert!(!builtin.contains("chip-published"));

    // Roll back.
    let (status, _, _) = post(
        &app,
        &cookie,
        "/admin/themes/paper@1.0.0/activate",
        &csrf_body(),
    )
    .await;
    assert_eq!(status, 303);
    assert!(home(&app).await.contains("theme-marker paper 1.0.0"));

    // Unknown versions are not found.
    let (status, _, _) = post(
        &app,
        &cookie,
        "/admin/themes/paper@9.9.9/activate",
        &csrf_body(),
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn activating_a_version_that_no_longer_loads_shows_the_reason() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    install(&app, "paper", "1.0.0").await;
    std::fs::write(
        data_dir(&app).join("themes/paper/1.0.0/templates/index.html"),
        "{% if %}",
    )
    .unwrap();
    let (status, _, body) = post(
        &app,
        &cookie,
        "/admin/themes/paper@1.0.0/activate",
        &csrf_body(),
    )
    .await;
    assert_eq!(status, 422);
    assert!(
        unescape(&body).contains("The theme was refused: templates/index.html"),
        "{body}"
    );
    assert!(card(&body, "default").contains("chip-published"));
}

#[tokio::test]
async fn preview_redirects_to_the_public_preview_link() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    install(&app, "paper", "1.0.0").await;
    let (status, headers, _) = post(
        &app,
        &cookie,
        "/admin/themes/paper@1.0.0/preview",
        &csrf_body(),
    )
    .await;
    assert_eq!(status, 303);
    let location = &headers["location"];
    assert!(location.starts_with("/preview/theme/"), "{location}");
    // The link starts the preview of that theme.
    let (status, _, _) = get(&app, HOST, location).await;
    assert_eq!(status, 303);

    let (status, _, _) = post(
        &app,
        &cookie,
        "/admin/themes/nope@1.0.0/preview",
        &csrf_body(),
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn preview_in_split_mode_goes_to_the_public_host() {
    let app = split_app().await;
    let cookie = signed_in(&app).await;
    let (status, headers, _) = post_form_from(
        &app,
        "admin.example.com",
        "/admin/themes/default/preview",
        &cookie,
        &csrf_body(),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303);
    assert!(
        headers["location"].starts_with("https://blog.example.com/preview/theme/"),
        "{}",
        headers["location"]
    );
}

#[tokio::test]
async fn delete_removes_an_inactive_version_only() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    install(&app, "paper", "1.0.0").await;
    let (_, body) = page(&app, &cookie, "").await;
    let paper = card(&body, "paper@1.0.0");
    // A confirm step without JavaScript.
    assert!(paper.contains("<details"), "{paper}");
    assert!(paper.contains("Delete paper 1.0.0?"), "{paper}");

    let (status, headers, _) = post(
        &app,
        &cookie,
        "/admin/themes/paper@1.0.0/delete",
        &csrf_body(),
    )
    .await;
    assert_eq!(status, 303);
    assert_eq!(
        headers["location"],
        "/admin/blog/theme?saved=deleted&theme=paper@1.0.0"
    );
    let (_, body) = page(&app, &cookie, "?saved=deleted&theme=paper@1.0.0").await;
    assert!(body.contains("paper 1.0.0 is deleted."), "{body}");
    assert!(!body.contains(r#"data-theme="paper@1.0.0""#));
    assert!(!data_dir(&app).join("themes/paper/1.0.0").exists());

    // The active theme and the built-in one are refused with a message.
    let (status, _, body) = post(&app, &cookie, "/admin/themes/default/delete", &csrf_body()).await;
    assert_eq!(status, 422);
    assert!(
        body.contains("The built-in theme cannot be deleted."),
        "{body}"
    );
    install(&app, "paper", "2.0.0").await;
    post(
        &app,
        &cookie,
        "/admin/themes/paper@2.0.0/activate",
        &csrf_body(),
    )
    .await;
    let (status, _, body) = post(
        &app,
        &cookie,
        "/admin/themes/paper@2.0.0/delete",
        &csrf_body(),
    )
    .await;
    assert_eq!(status, 422);
    assert!(body.contains("This version is the active theme."), "{body}");
}

#[tokio::test]
async fn options_form_saves_and_the_site_uses_the_values() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    assert!(home(&app).await.contains("--accent:#15171c"));
    let (status, headers, body) = post(
        &app,
        &cookie,
        "/admin/themes/options",
        &format!("_csrf={CSRF}&accent=%23aa0000"),
    )
    .await;
    assert_eq!(status, 303, "{body}");
    assert_eq!(
        headers["location"],
        "/admin/blog/theme?saved=options#options"
    );
    assert!(home(&app).await.contains("--accent:#aa0000"));
    let (_, body) = page(&app, &cookie, "?saved=options").await;
    assert!(body.contains("Options saved."));
    assert!(body.contains(r##"value="#aa0000""##));
    // The unchecked box was saved as off.
    let toc = &body[body.find(r#"name="show_toc""#).unwrap()..];
    let toc = &toc[..toc.find('>').unwrap()];
    assert!(!toc.contains("checked"), "show_toc is off: {toc}");

    let (status, _, body) = post(
        &app,
        &cookie,
        "/admin/themes/options",
        &format!("_csrf={CSRF}&accent=red&show_toc=true"),
    )
    .await;
    assert_eq!(status, 422);
    assert!(
        body.contains("Enter a colour as # followed by six hex digits"),
        "{body}"
    );
    assert!(
        home(&app).await.contains("--accent:#aa0000"),
        "nothing saved"
    );
}

#[tokio::test]
async fn every_write_needs_the_csrf_token() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    install(&app, "paper", "1.0.0").await;
    for path in [
        "/admin/themes/paper@1.0.0/activate",
        "/admin/themes/paper@1.0.0/preview",
        "/admin/themes/paper@1.0.0/delete",
        "/admin/themes/options",
    ] {
        for body in ["", "_csrf=wrong"] {
            let (status, _, _) = post(&app, &cookie, path, body).await;
            assert_eq!(status, 403, "{path} {body:?}");
        }
    }
    for csrf in [None, Some("wrong")] {
        let (status, _, _) = post_multipart(
            &app,
            HOST,
            "/admin/themes/upload",
            &cookie,
            csrf,
            "t.zip",
            &theme_zip("mono", "1.0.0"),
        )
        .await;
        assert_eq!(status, 403, "{csrf:?}");
    }
    let list = themes::list(&app.state.theme_parts()).await.unwrap();
    assert_eq!(list.len(), 2, "nothing installed or deleted");
    assert!(list[0].active, "nothing activated");
}

#[tokio::test]
async fn pages_need_a_session() {
    let app = app_with(&[]).await;
    for path in ["/admin/themes", "/admin/blog", "/admin/blog/theme"] {
        let (status, headers, _) = get(&app, HOST, path).await;
        assert_eq!(status, 303, "{path}");
        assert!(headers["location"].starts_with("/admin/login"), "{path}");
    }
}

#[tokio::test]
async fn a_startup_fallback_is_shown_on_the_page() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    install(&app, "paper", "1.0.0").await;
    let user = admin_user(&app).await;
    themes::activate(&app.state.theme_parts(), &user, "paper@1.0.0")
        .await
        .unwrap();
    std::fs::write(
        data_dir(&app).join("themes/paper/1.0.0/templates/index.html"),
        "{% if %}",
    )
    .unwrap();
    let app = restart(app).await;
    let (status, body) = page(&app, &cookie, "").await;
    assert_eq!(status, 200);
    assert!(
        body.contains(
            "Theme paper 1.0.0 could not be loaded; the built-in theme is being served. See the server log."
        ),
        "{body}"
    );
    featherpost::services::users::set_preferences(&app.db, 1, Some("vi"), "system")
        .await
        .unwrap();
    let (_, body) = page(&app, &cookie, "").await;
    assert!(body.contains("Không tải được theme paper 1.0.0"), "{body}");
}

#[tokio::test]
async fn screenshots_are_served_for_installed_themes() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let png = png(320, 200);
    let files = theme_files("paper", "1.0.0");
    let mut files = files;
    files.push(("assets/screenshot.png".into(), png.clone()));
    let user = admin_user(&app).await;
    themes::install(
        &app.state.theme_parts(),
        &user,
        &zip_of(&files),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let (_, body) = page(&app, &cookie, "").await;
    let paper = card(&body, "paper@1.0.0");
    let start = paper
        .find("/admin/themes/paper@1.0.0/screenshot.png?v=")
        .unwrap_or_else(|| panic!("{paper}"));
    let url = &paper[start..paper[start..].find('"').unwrap() + start];
    // The built-in theme ships one too.
    assert!(card(&body, "default").contains("/admin/themes/default/screenshot.png?v="));
    let (status, headers, _) = get_with(
        &app,
        HOST,
        "/admin/themes/default/screenshot.png",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-type"], "image/png");

    let (status, headers, _) = get_with(&app, HOST, url, &[("cookie", cookie.as_bytes())]).await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert!(headers["cache-control"].contains("immutable"));
    // Unknown or malformed keys.
    for path in [
        "/admin/themes/paper@9.0.0/screenshot.png",
        "/admin/themes/..%2F..@1.0.0/screenshot.png",
    ] {
        let (status, _, _) = get_with(&app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(status, 404, "{path}");
    }
}

#[tokio::test]
async fn a_theme_downloads_as_a_zip_that_installs_again() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    install(&app, "paper", "1.0.0").await;
    let (_, body) = page(&app, &cookie, "").await;
    let body = unescape(&body);
    for key in ["default", "paper@1.0.0"] {
        assert!(
            card(&body, key).contains(&format!("/admin/themes/{key}/download\"")),
            "{key}"
        );
    }

    let get = |path: &'static str| {
        let cookie = cookie.clone();
        let app = &app;
        async move { get_raw_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await }
    };
    // An uploaded version: the files it was installed from.
    let (status, headers, zip) = get("/admin/themes/paper@1.0.0/download").await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-type"], "application/zip");
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename=\"paper-1.0.0.zip\""
    );
    assert_eq!(headers["cache-control"], "no-store");
    let checked = fp_theme::check::check_zip(&zip).unwrap();
    assert_eq!(checked.theme.name(), "paper");
    let mut sent: Vec<_> = theme_files("paper", "1.0.0")
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    sent.sort();
    let mut got: Vec<_> = checked.files.iter().map(|(path, _)| path.clone()).collect();
    got.sort();
    assert_eq!(got, sent);
    // The same files give the same bytes.
    assert_eq!(get("/admin/themes/paper@1.0.0/download").await.2, zip);

    // The built-in theme comes renamed, so it can be uploaded as it is.
    let (status, headers, zip) = get("/admin/themes/default/download").await;
    assert_eq!(status, 200);
    let version = app.state.theme_parts().builtin.version().to_string();
    assert_eq!(
        headers["content-disposition"],
        format!("attachment; filename=\"default-copy-{version}.zip\"")
    );
    let reply = upload(&app, &cookie, &zip).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert!(
        repo::themes::find(&app.db.read, "default-copy", &version)
            .await
            .unwrap()
            .is_some()
    );

    // Unknown or malformed keys.
    for path in [
        "/admin/themes/paper@9.0.0/download",
        "/admin/themes/..%2F..@1.0.0/download",
        "/admin/themes/nope/download",
    ] {
        assert_eq!(get(path).await.0, 404, "{path}");
    }
}

#[tokio::test]
async fn theme_uploads_wait_for_the_upload_slot() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let held = staging::upload_permit().await;
    let zip = theme_zip("paper", "1.0.0");
    let pending = upload(&app, &cookie, &zip);
    tokio::pin!(pending);
    // The upload waits while another heavy upload holds the slot.
    let early = tokio::time::timeout(std::time::Duration::from_millis(300), &mut pending).await;
    assert!(early.is_err(), "answered while another upload ran");
    drop(held);
    let reply = pending.await;
    assert_eq!(reply.0, 303, "{}", reply.2);
}

#[tokio::test]
async fn get_on_post_only_theme_addresses_redirects_to_the_section() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    for path in ["/admin/themes/upload", "/admin/themes/options"] {
        let (status, headers, _) =
            get_with(&app, HOST, path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(status, 303, "{path}");
        assert_eq!(headers["location"], "/admin/blog/theme", "{path}");
        let (_, headers, _) = get_with(&app, HOST, path, &[]).await;
        assert_ne!(
            headers.get("location").map(|v| v.as_bytes()),
            Some(b"/admin/blog/theme".as_slice()),
            "{path} without a session"
        );
    }
}

#[tokio::test]
async fn a_full_disk_refuses_theme_uploads() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    *app.state.disk_probe.write().unwrap() = Some(featherpost::services::storage::DiskUsage::new(
        100_000_000_000,
        4_000_000_000,
    ));
    let (status, _, body) = upload(&app, &cookie, &theme_zip("paper", "1.0.0")).await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("The disk is almost full (96%)."), "{body}");
    assert!(
        body.contains(r#"<a href="/admin/storage">Open Storage</a>"#),
        "{body}"
    );
    assert!(
        repo::themes::find(&app.db.read, "paper", "1.0.0")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn editor_theme_upload_refused_before_body() {
    let app = app_with(&[]).await;
    let editor = signed_in_as(&app, "editor").await;
    let big = vec![0u8; themes::THEME_ZIP_MAX + 2 * 1024 * 1024];
    let (status, _, _) = upload(&app, &editor, &big).await;
    assert_eq!(status, 404);
    // The refusal came before the upload slot was taken.
    let permit =
        tokio::time::timeout(std::time::Duration::from_secs(10), staging::upload_permit()).await;
    assert!(permit.is_ok(), "the refused upload kept the slot");
}
