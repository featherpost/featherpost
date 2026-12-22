//! Installed themes: install from a zip, list, activate, delete, options,
//! the active theme across restarts, fallbacks and theme asset headers.

mod common;

use std::path::{Path, PathBuf};

use axum::http::StatusCode;
use common::*;
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::posts::{self, Draft};
use featherpost::services::staging;
use featherpost::services::themes;
use featherpost::services::users::User;

const ASSET_CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; font-src 'self'";

async fn admin(app: &TestApp) -> User {
    if repo::users::count(&app.db.read).await.unwrap() == 0 {
        featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
            .await
            .unwrap();
    }
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

fn themes_dir(app: &TestApp) -> PathBuf {
    data_dir(app).join("themes")
}

/// Every entry directly inside `dir` (empty when it does not exist).
fn entries(dir: &Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The catalog key and detail of a refused theme operation.
fn theme_err(err: ServiceError) -> (&'static str, Option<String>) {
    match err {
        ServiceError::Refused { key, detail } => (key, detail),
        other => panic!("expected a theme error, got {other:?}"),
    }
}

async fn setting(app: &TestApp, key: &str) -> Option<serde_json::Value> {
    repo::settings::get(&app.db.read, key).await.unwrap()
}

async fn audit_actions(app: &TestApp) -> Vec<(String, Option<String>)> {
    sqlx::query_as("SELECT action, target FROM audit_log WHERE action LIKE 'theme.%' ORDER BY id")
        .fetch_all(&app.db.read)
        .await
        .unwrap()
}

async fn home(app: &TestApp) -> String {
    let (status, _, body) = get(app, "localhost", "/").await;
    assert_eq!(status, StatusCode::OK);
    body
}

#[tokio::test]
async fn install_lists_the_theme_inactive() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let installed = themes::install(
        &app.state.theme_parts(),
        &user,
        &theme_zip("paper", "1.0.0"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    assert_eq!(installed.key, "paper@1.0.0");
    assert_eq!(installed.name, "paper");
    assert_eq!(installed.version, "1.0.0");
    assert!(!installed.active && !installed.builtin);
    assert_eq!(
        installed.file_count,
        theme_files("paper", "1.0.0").len() as u64
    );

    let list = themes::list(&app.state.theme_parts()).await.unwrap();
    let keys: Vec<(&str, bool)> = list.iter().map(|t| (t.key.as_str(), t.active)).collect();
    assert_eq!(keys, [("default", true), ("paper@1.0.0", false)]);
    assert!(list[0].builtin);

    // Installed side by side, no temporary folder left behind.
    assert_eq!(entries(&themes_dir(&app).join("paper")), ["1.0.0"]);
    assert!(themes_dir(&app).join("paper/1.0.0/theme.toml").is_file());
    assert!(
        themes_dir(&app)
            .join("paper/1.0.0/templates/index.html")
            .is_file()
    );
    assert_eq!(
        audit_actions(&app).await,
        [(
            "theme.install".to_string(),
            Some("theme:paper@1.0.0".to_string())
        )]
    );
    // Installing does not change the site.
    assert!(!home(&app).await.contains("theme-marker"));
}

#[tokio::test]
async fn same_name_and_version_is_refused() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let zip = theme_zip("paper", "1.0.0");
    themes::install(
        &app.state.theme_parts(),
        &user,
        &zip,
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let err = themes::install(
        &app.state.theme_parts(),
        &user,
        &zip,
        staging::upload_permit().await,
    )
    .await
    .unwrap_err();
    assert_eq!(
        theme_err(err),
        ("error.theme_exists", Some("paper 1.0.0".into()))
    );
    assert_eq!(entries(&themes_dir(&app).join("paper")), ["1.0.0"]);
}

#[tokio::test]
async fn concurrent_installs_of_one_version_install_once() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let zip = theme_zip("paper", "1.0.0");
    let parts = app.state.theme_parts();
    // Each waits for the upload slot inside its own future.
    let install =
        || async { themes::install(&parts, &user, &zip, staging::upload_permit().await).await };
    let (a, b) = tokio::join!(install(), install());
    let refused = match (a, b) {
        (Ok(_), Err(err)) | (Err(err), Ok(_)) => err,
        (a, b) => panic!("exactly one install must succeed: {a:?} {b:?}"),
    };
    assert_eq!(theme_err(refused).0, "error.theme_exists");
    assert_eq!(entries(&themes_dir(&app).join("paper")), ["1.0.0"]);
    assert_eq!(
        themes::list(&app.state.theme_parts()).await.unwrap().len(),
        2
    );
}

#[tokio::test]
async fn install_waits_while_an_image_is_decoded() {
    // Unpacking a theme holds up to 50 MiB: it never runs alongside an
    // image decode, which has its own large peak.
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let zip = theme_zip("paper", "1.0.0");
    let parts = app.state.theme_parts();
    // The app's order: the upload slot first, then the image slot. The
    // other way round waits on the installs of the tests running beside.
    let uploading = staging::upload_permit().await;
    let decoding = staging::image_work_permit().await;
    let install = themes::install(&parts, &user, &zip, uploading);
    tokio::pin!(install);
    let waited = tokio::time::timeout(std::time::Duration::from_millis(300), &mut install).await;
    assert!(
        waited.is_err(),
        "the install did not wait for the image slot"
    );
    drop(decoding);
    install.await.unwrap();
}

#[tokio::test]
async fn broken_themes_are_refused_and_nothing_is_kept() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let base = theme_files("paper", "1.0.0");
    let cases: Vec<(Vec<u8>, &str, Option<&str>)> = vec![
        (
            zip_of(&with_file(
                base.clone(),
                "templates/post.html",
                "{% extends \"base.html\" %}{% block content %}<script>x</script>{% endblock %}",
            )),
            "error.theme_invalid",
            Some("templates/post.html"),
        ),
        (
            zip_of(&with_file(
                base.clone(),
                "templates/tag.html",
                "{% extends \"base.html\" %}{% block content %}{{ nope.deeper }}{% endblock %}",
            )),
            "error.theme_invalid",
            Some("templates/tag.html"),
        ),
        (
            zip_of(&with_file(base.clone(), "assets/app.js", "alert(1)")),
            "error.theme_invalid",
            Some("assets/app.js"),
        ),
        (
            zip_of(&with_file(base.clone(), "../evil.txt", "x")),
            "error.zip_unsafe_path",
            Some("../evil.txt"),
        ),
        (b"not a zip".to_vec(), "error.zip_not_zip", None),
        (
            vec![0; themes::THEME_ZIP_MAX + 1],
            "error.theme_too_large",
            None,
        ),
    ];
    for (zip, key, detail) in cases {
        let (got_key, got_detail) = theme_err(
            themes::install(
                &app.state.theme_parts(),
                &user,
                &zip,
                staging::upload_permit().await,
            )
            .await
            .unwrap_err(),
        );
        assert_eq!(got_key, key);
        match detail {
            Some(d) => assert!(
                got_detail.as_deref().unwrap_or_default().contains(d),
                "{got_detail:?}"
            ),
            None => assert!(got_detail.is_none(), "{got_detail:?}"),
        }
    }
    // Nothing installed: no row, no version folder, no temporary folder.
    assert_eq!(
        themes::list(&app.state.theme_parts()).await.unwrap().len(),
        1
    );
    assert!(entries(&themes_dir(&app).join("paper")).is_empty());
    assert!(!data_dir(&app).join("evil.txt").exists());
    assert!(audit_actions(&app).await.is_empty());
}

#[tokio::test]
async fn versions_sort_numerically_newest_first() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    for (name, version) in [
        ("paper", "1.2.0"),
        ("ink", "0.1.0"),
        ("paper", "1.10.0"),
        ("paper", "1.9.3"),
    ] {
        themes::install(
            &app.state.theme_parts(),
            &user,
            &theme_zip(name, version),
            staging::upload_permit().await,
        )
        .await
        .unwrap();
    }
    let keys: Vec<String> = themes::list(&app.state.theme_parts())
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.key)
        .collect();
    assert_eq!(
        keys,
        [
            "default",
            "ink@0.1.0",
            "paper@1.10.0",
            "paper@1.9.3",
            "paper@1.2.0"
        ]
    );
}

#[tokio::test]
async fn activate_switches_the_site_and_survives_a_restart() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    themes::install(
        &app.state.theme_parts(),
        &user,
        &theme_zip("paper", "1.0.0"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    // Warm the page cache with the built-in theme.
    assert!(!home(&app).await.contains("theme-marker"));
    assert!(app.state.pages.bytes() > 0);

    themes::activate(&app.state.theme_parts(), &user, "paper@1.0.0")
        .await
        .unwrap();
    assert_eq!(
        app.state.pages.bytes(),
        0,
        "activation clears the page cache"
    );
    assert_eq!(app.state.theme().key(), "paper@1.0.0");
    let body = home(&app).await;
    assert!(body.contains("theme-marker paper 1.0.0"), "{body}");
    assert!(body.contains("/assets/paper/"));
    assert_eq!(
        setting(&app, "active_theme").await,
        Some(serde_json::json!("paper@1.0.0"))
    );
    let list = themes::list(&app.state.theme_parts()).await.unwrap();
    let active: Vec<&str> = list
        .iter()
        .filter(|t| t.active)
        .map(|t| t.key.as_str())
        .collect();
    assert_eq!(active, ["paper@1.0.0"]);
    assert_eq!(
        audit_actions(&app).await.last().unwrap(),
        &(
            "theme.activate".to_string(),
            Some("theme:paper@1.0.0".to_string())
        )
    );

    let app = restart(app).await;
    assert!(home(&app).await.contains("theme-marker paper 1.0.0"));

    // Back to the built-in theme.
    let user = admin(&app).await;
    themes::activate(&app.state.theme_parts(), &user, "default")
        .await
        .unwrap();
    assert!(!home(&app).await.contains("theme-marker"));
}

#[tokio::test]
async fn unknown_keys_are_not_found() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    for key in ["paper@1.0.0", "paper", "", "../x@1.0.0", "default@1.0.0"] {
        assert!(
            matches!(
                themes::activate(&app.state.theme_parts(), &user, key).await,
                Err(ServiceError::NotFound)
            ),
            "{key}"
        );
        assert!(
            matches!(
                themes::delete(&app.state.theme_parts(), &user, key).await,
                Err(ServiceError::NotFound)
            ),
            "{key}"
        );
    }
}

#[tokio::test]
async fn delete_refuses_active_and_builtin_and_removes_the_rest() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    for version in ["1.0.0", "1.1.0"] {
        themes::install(
            &app.state.theme_parts(),
            &user,
            &theme_zip("paper", version),
            staging::upload_permit().await,
        )
        .await
        .unwrap();
    }
    themes::activate(&app.state.theme_parts(), &user, "paper@1.1.0")
        .await
        .unwrap();
    themes::save_options(
        &app.state.theme_parts(),
        &user,
        &[("accent".into(), "#aa0000".into())],
    )
    .await
    .unwrap();

    let err = themes::delete(&app.state.theme_parts(), &user, "paper@1.1.0")
        .await
        .unwrap_err();
    assert_eq!(theme_err(err).0, "error.theme_in_use");
    let err = themes::delete(&app.state.theme_parts(), &user, "default")
        .await
        .unwrap_err();
    assert_eq!(theme_err(err).0, "error.theme_builtin");

    themes::delete(&app.state.theme_parts(), &user, "paper@1.0.0")
        .await
        .unwrap();
    assert_eq!(entries(&themes_dir(&app).join("paper")), ["1.1.0"]);
    // Another version of the name remains: its options stay.
    assert!(setting(&app, "theme_options.paper").await.is_some());
    assert_eq!(
        audit_actions(&app).await.last().unwrap(),
        &(
            "theme.delete".to_string(),
            Some("theme:paper@1.0.0".to_string())
        )
    );

    themes::activate(&app.state.theme_parts(), &user, "default")
        .await
        .unwrap();
    themes::delete(&app.state.theme_parts(), &user, "paper@1.1.0")
        .await
        .unwrap();
    assert!(!themes_dir(&app).join("paper").exists());
    assert!(setting(&app, "theme_options.paper").await.is_none());
    assert_eq!(
        themes::list(&app.state.theme_parts()).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn a_theme_that_no_longer_loads_falls_back_at_startup() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    themes::install(
        &app.state.theme_parts(),
        &user,
        &theme_zip("paper", "1.0.0"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    themes::activate(&app.state.theme_parts(), &user, "paper@1.0.0")
        .await
        .unwrap();
    std::fs::write(
        themes_dir(&app).join("paper/1.0.0/templates/index.html"),
        "{% if %}",
    )
    .unwrap();

    let app = restart(app).await;
    assert_eq!(app.state.theme().key(), "default");
    let body = home(&app).await;
    assert!(!body.contains("theme-marker"));
    assert!(body.contains("/assets/default/"));
    // The setting is kept: fixing the files and restarting brings it back.
    assert_eq!(
        setting(&app, "active_theme").await,
        Some(serde_json::json!("paper@1.0.0"))
    );
}

#[tokio::test]
async fn activating_a_theme_that_no_longer_loads_is_refused() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    themes::install(
        &app.state.theme_parts(),
        &user,
        &theme_zip("paper", "1.0.0"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    std::fs::remove_file(themes_dir(&app).join("paper/1.0.0/templates/post.html")).unwrap();
    let err = themes::activate(&app.state.theme_parts(), &user, "paper@1.0.0")
        .await
        .unwrap_err();
    let (key, detail) = theme_err(err);
    assert_eq!(key, "error.theme_invalid");
    assert!(detail.unwrap().contains("templates/post.html"));
    assert_eq!(app.state.theme().key(), "default");
    assert_eq!(setting(&app, "active_theme").await, None);
}

/// The `/assets/{theme}/…/style.css` URL the page links to.
fn stylesheet(body: &str, theme: &str) -> String {
    let end = body.find("/style.css\"").expect("stylesheet link") + "/style.css".len();
    let start = body[..end]
        .rfind(&format!("/assets/{theme}/"))
        .expect("hashed stylesheet URL");
    body[start..end].to_string()
}

#[tokio::test]
async fn theme_assets_carry_the_asset_headers() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let builtin_css = stylesheet(&home(&app).await, "default");
    themes::install(
        &app.state.theme_parts(),
        &user,
        &theme_zip("paper", "1.0.0"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    themes::activate(&app.state.theme_parts(), &user, "paper@1.0.0")
        .await
        .unwrap();
    let paper_css = stylesheet(&home(&app).await, "paper");

    // The built-in theme's assets resolve even while another theme is active.
    for url in [&paper_css, &builtin_css] {
        let (status, headers, body) = get(&app, "localhost", url).await;
        assert_eq!(status, StatusCode::OK, "{url}");
        assert!(!body.is_empty());
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["content-security-policy"], ASSET_CSP);
        assert_eq!(
            headers["cache-control"],
            "public, max-age=31536000, immutable"
        );
        assert_eq!(headers["content-type"], "text/css; charset=utf-8");
    }
    // An installed but inactive theme's assets are not served.
    themes::activate(&app.state.theme_parts(), &user, "default")
        .await
        .unwrap();
    let (status, _, _) = get(&app, "localhost", &paper_css).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn saved_options_reach_the_pages_of_that_theme() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    assert!(home(&app).await.contains("--accent:#15171c"));
    themes::save_options(
        &app.state.theme_parts(),
        &user,
        &[("accent".into(), " #AA0000 ".into())],
    )
    .await
    .unwrap();
    assert_eq!(
        app.state.pages.bytes(),
        0,
        "saving options clears the page cache"
    );
    assert!(home(&app).await.contains("--accent:#aa0000"));
    assert_eq!(
        setting(&app, "theme_options.default").await,
        Some(serde_json::json!({"accent": "#aa0000", "show_toc": false}))
    );
    assert_eq!(
        audit_actions(&app).await.last().unwrap(),
        &(
            "theme.options".to_string(),
            Some("theme:default".to_string())
        )
    );

    let err = themes::save_options(
        &app.state.theme_parts(),
        &user,
        &[("accent".into(), "red".into())],
    )
    .await
    .unwrap_err();
    assert_eq!(
        theme_err(err),
        ("error.theme_option_color", Some("accent".into()))
    );

    // Another theme starts from its own defaults.
    themes::install(
        &app.state.theme_parts(),
        &user,
        &theme_zip("paper", "1.0.0"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    themes::activate(&app.state.theme_parts(), &user, "paper@1.0.0")
        .await
        .unwrap();
    assert!(home(&app).await.contains("--accent:#15171c"));
}

#[tokio::test]
async fn a_template_failing_on_real_data_falls_back_to_the_builtin_render() {
    let app = app_with(&[]).await;
    let user = admin(&app).await;
    // Fine with the sample tags, broken for a tag named "boom".
    let files = with_file(
        theme_files("paper", "1.0.0"),
        "templates/tags.html",
        "{% extends \"base.html\" %}{% block content %}<p>paper-tags</p>\
         {% for tag in tags %}{% if tag.slug == \"boom\" %}{{ tag.missing.deeper }}{% endif %}\
         {{ tag.name }} {% endfor %}{% endblock %}",
    );
    themes::install(
        &app.state.theme_parts(),
        &user,
        &zip_of(&files),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    // A saved accent for the built-in theme must not leak into the fallback.
    themes::save_options(
        &app.state.theme_parts(),
        &user,
        &[("accent".into(), "#00aa00".into())],
    )
    .await
    .unwrap();
    themes::activate(&app.state.theme_parts(), &user, "paper@1.0.0")
        .await
        .unwrap();
    themes::save_options(
        &app.state.theme_parts(),
        &user,
        &[("accent".into(), "#aa0000".into())],
    )
    .await
    .unwrap();

    let (status, _, body) = get(&app, "localhost", "/tags").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("paper-tags"), "works without the bad tag");

    let id = posts::create_with(
        &app.db,
        &user,
        &Draft {
            title: "Boom",
            summary: "",
            slug: None,
            content_json: &serde_json::json!({"type": "doc", "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": "x"}]}
            ]})
            .to_string(),
            tags: &["Boom"],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    app.state.pages.clear();

    for _ in 0..2 {
        let (status, _, body) = get(&app, "localhost", "/tags").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!body.contains("paper-tags"));
        assert!(body.contains("Boom"));
        assert!(
            body.contains("/assets/default/"),
            "built-in render, built-in assets"
        );
        assert!(
            body.contains("--accent:#15171c"),
            "built-in default options"
        );
    }
    // Other pages still use the active theme.
    assert!(home(&app).await.contains("theme-marker paper 1.0.0"));

    // The administrators are told once (the second failing page added none).
    let mut found = Vec::new();
    for _ in 0..50 {
        found = sqlx::query_as::<_, (String, String)>(
            "SELECT severity, params FROM notifications WHERE kind = 'theme.render_failed'",
        )
        .fetch_all(&app.db.read)
        .await
        .unwrap();
        if !found.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "warning");
    assert!(
        found[0].1.contains("paper") && found[0].1.contains("tags.html"),
        "{}",
        found[0].1
    );
}

// ---- Theme preview on the public site ----

const PREVIEW_COOKIE: &str = "fp_theme_preview";

/// Install `paper@1.0.0` and return the admin.
async fn with_paper(app: &TestApp) -> User {
    let user = admin(app).await;
    themes::install(
        &app.state.theme_parts(),
        &user,
        &theme_zip("paper", "1.0.0"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    user
}

/// Follow a preview link: the token from the `Set-Cookie` of
/// `/preview/theme/{token}` as a `Cookie` header value.
async fn preview_cookie(app: &TestApp, host: &str, key: &str) -> String {
    let url = featherpost::web::preview::theme_preview_url(&app.state, key);
    let path = url
        .split_once("://")
        .map_or(url.as_str(), |(_, rest)| &rest[rest.find('/').unwrap()..]);
    let (status, headers, body) = get(app, host, path).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    let cookie = set_cookie(&headers, PREVIEW_COOKIE).expect("preview cookie");
    cookie.split(';').next().unwrap().to_string()
}

async fn get_cookie(app: &TestApp, path: &str, cookie: &str) -> common::Reply {
    get_with(app, "localhost", path, &[("cookie", cookie.as_bytes())]).await
}

/// A published post at `/posts/hello`.
async fn hello_post(app: &TestApp, user: &User) {
    let id = posts::create_with(
        &app.db,
        user,
        &Draft {
            title: "Hello",
            summary: "",
            slug: Some("hello"),
            content_json: &serde_json::json!({"type": "doc", "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": "hello words"}]}
            ]})
            .to_string(),
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::publish(&app.db, user, id).await.unwrap();
}

fn assert_cleared(headers: &std::collections::HashMap<String, String>) {
    let cleared = set_cookie(headers, PREVIEW_COOKIE).expect("the cookie is cleared");
    assert!(cleared.starts_with("fp_theme_preview=;"), "{cleared}");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
}

#[tokio::test]
async fn theme_preview_link_sets_the_cookie_and_redirects() {
    let app = app_with(&[]).await;
    with_paper(&app).await;
    let url = featherpost::web::preview::theme_preview_url(&app.state, "paper@1.0.0");
    // Local mode: a link relative to the combined host.
    assert!(url.starts_with("/preview/theme/t.paper@1.0.0."), "{url}");
    let (status, headers, _) = get(&app, "localhost", &url).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    let cookie = set_cookie(&headers, PREVIEW_COOKIE).unwrap();
    let token = url.rsplit('/').next().unwrap();
    assert!(cookie.starts_with(&format!("fp_theme_preview={token}; Path=/; HttpOnly")));
    assert!(cookie.contains("SameSite=Lax"), "{cookie}");
    assert!(
        !cookie.contains("Secure"),
        "local mode is plain HTTP: {cookie}"
    );
    assert!(!cookie.contains("Domain"), "{cookie}");
    let max_age: i64 = cookie
        .split("Max-Age=")
        .nth(1)
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1795..=1800).contains(&max_age), "{max_age}");
    // Loaded once into the preview slot.
    assert_eq!(app.state.preview_theme().unwrap().key(), "paper@1.0.0");
}

#[tokio::test]
async fn theme_preview_in_split_mode_is_public_only_and_secure() {
    let app = split_app().await;
    with_paper(&app).await;
    let url = featherpost::web::preview::theme_preview_url(&app.state, "paper@1.0.0");
    assert!(
        url.starts_with("https://blog.example.com/preview/theme/t.paper@1.0.0."),
        "{url}"
    );
    let path = url.strip_prefix("https://blog.example.com").unwrap();
    let (status, headers, _) = get(&app, "blog.example.com", path).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = set_cookie(&headers, PREVIEW_COOKIE).unwrap();
    assert!(cookie.contains("; Secure"), "{cookie}");
    assert!(!cookie.contains("Domain"), "{cookie}");

    // Never on the admin host.
    let (status, headers, _) = get(&app, "admin.example.com", path).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(set_cookie(&headers, PREVIEW_COOKIE).is_none());
    let (status, _, _) = get(&app, "admin.example.com", "/preview/theme/exit").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bad_theme_preview_links_are_plain_404s() {
    let app = app_with(&[]).await;
    with_paper(&app).await;
    let key = &app.state.preview_key;
    let now = jiff::Timestamp::now().as_second();
    let good = featherpost::security::preview::sign_theme(key, "paper@1.0.0", now + 600);
    let mut tampered = good.clone().into_bytes();
    let last = tampered.len() - 1;
    tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).unwrap();
    for token in [
        tampered,
        // Expired.
        featherpost::security::preview::sign_theme(key, "paper@1.0.0", now - 1),
        // Not installed.
        featherpost::security::preview::sign_theme(key, "ghost@1.0.0", now + 600),
        // Not a theme key.
        featherpost::security::preview::sign_theme(key, "paper", now + 600),
        featherpost::security::preview::sign_theme(key, "..@1.0.0", now + 600),
        // A post preview token.
        featherpost::security::preview::sign(key, 1, now + 600),
        "garbage".to_string(),
    ] {
        let (status, headers, body) =
            get(&app, "localhost", &format!("/preview/theme/{token}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{token}");
        assert_eq!(body.trim(), "Not found", "plain, not themed: {token}");
        assert!(set_cookie(&headers, PREVIEW_COOKIE).is_none(), "{token}");
    }
    assert!(app.state.preview_theme().is_none());
}

#[tokio::test]
async fn preview_renders_every_page_in_the_theme_with_a_banner() {
    let app = app_with(&[]).await;
    let user = with_paper(&app).await;
    hello_post(&app, &user).await;
    let cookie = preview_cookie(&app, "localhost", "paper@1.0.0").await;

    let (status, headers, body) = get_cookie(&app, "/", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("theme-marker paper 1.0.0"), "{body}");
    assert!(body.contains("/assets/paper/"), "{body}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["x-robots-tag"], "noindex");
    assert!(!headers.contains_key("etag"));
    assert!(set_cookie(&headers, PREVIEW_COOKIE).is_none());
    assert!(
        headers["content-security-policy"].contains("style-src 'self' 'unsafe-inline'"),
        "the banner's inline styles are allowed"
    );
    // The banner sits right after the opening body tag.
    let body_tag = body.find("<body").unwrap();
    let after = body_tag + body[body_tag..].find('>').unwrap() + 1;
    let banner = &body[after..];
    assert!(banner.starts_with("<div "), "{banner}");
    let banner = &banner[..banner.find("</div>").unwrap()];
    assert!(banner.contains("Previewing theme paper 1.0.0"), "{banner}");
    assert!(banner.contains(r#"href="/preview/theme/exit""#), "{banner}");
    assert!(banner.contains("Exit preview"), "{banner}");
    assert!(banner.contains("position:fixed"), "{banner}");

    // A post page and a themed 404 too.
    let (status, _, body) = get_cookie(&app, "/posts/hello", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("hello words"));
    assert!(body.contains("/assets/paper/"), "{body}");
    assert!(body.contains("Previewing theme paper 1.0.0"));
    let (status, headers, body) = get_cookie(&app, "/nope", &cookie).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("/assets/paper/"), "{body}");
    assert!(body.contains("Previewing theme paper 1.0.0"));
    assert_eq!(headers["cache-control"], "no-store");

    // The preview theme's assets are served.
    let css = body
        .split("/assets/paper/")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let (status, _, _) = get(&app, "localhost", &format!("/assets/paper/{css}")).await;
    assert_eq!(status, StatusCode::OK);

    // In the site language.
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_language', '\"vi\"')")
        .execute(&app.db.write)
        .await
        .unwrap();
    let (_, _, body) = get_cookie(&app, "/", &cookie).await;
    assert!(body.contains("Đang xem trước theme paper 1.0.0"), "{body}");
    assert!(body.contains("Thoát xem trước"), "{body}");
}

#[tokio::test]
async fn preview_uses_the_saved_options_of_its_theme() {
    let app = app_with(&[]).await;
    with_paper(&app).await;
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES ('theme_options.paper', '{\"accent\":\"#123456\"}')",
    )
    .execute(&app.db.write)
    .await
    .unwrap();
    let cookie = preview_cookie(&app, "localhost", "paper@1.0.0").await;
    let (_, _, body) = get_cookie(&app, "/", &cookie).await;
    assert!(body.contains("--accent:#123456"), "{body}");
    // The active (built-in) theme keeps its own options.
    let body = home(&app).await;
    assert!(!body.contains("--accent:#123456"), "{body}");
}

#[tokio::test]
async fn preview_never_touches_the_page_cache() {
    let app = app_with(&[]).await;
    with_paper(&app).await;
    let cookie = preview_cookie(&app, "localhost", "paper@1.0.0").await;

    // Not written.
    for path in ["/", "/posts", "/tags", "/feed.xml"] {
        let (status, _, _) = get_cookie(&app, path, &cookie).await;
        assert_eq!(status, StatusCode::OK, "{path}");
    }
    assert_eq!(app.state.pages.bytes(), 0);

    // Normal visitors still get the active theme, from the cache.
    let (_, headers, body) = get(&app, "localhost", "/").await;
    assert!(!body.contains("theme-marker"), "{body}");
    assert!(!body.contains("Previewing theme"));
    assert!(app.state.pages.bytes() > 0);
    let etag = headers["etag"].clone();
    let (status, _, _) = get_with(
        &app,
        "localhost",
        "/",
        &[("if-none-match", etag.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    let bytes = app.state.pages.bytes();

    // Not read: the cached page and the browser's copy are both bypassed.
    let (status, headers, body) = get_with(
        &app,
        "localhost",
        "/",
        &[
            ("cookie", cookie.as_bytes()),
            ("if-none-match", etag.as_bytes()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("theme-marker paper 1.0.0"), "{body}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(app.state.pages.bytes(), bytes);

    // Previewing the active theme renders the same page as the cached one,
    // plus the banner: the browser's copy must not answer for it.
    let active = preview_cookie(&app, "localhost", "default").await;
    let (status, _, body) = get_with(
        &app,
        "localhost",
        "/",
        &[
            ("cookie", active.as_bytes()),
            ("if-none-match", etag.as_bytes()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Previewing theme default 1.1.0"), "{body}");
}

#[tokio::test]
async fn tampered_or_expired_preview_cookies_are_ignored_and_cleared() {
    let app = app_with(&[]).await;
    with_paper(&app).await;
    let good = preview_cookie(&app, "localhost", "paper@1.0.0").await;
    let key = &app.state.preview_key;
    let now = jiff::Timestamp::now().as_second();
    let expired = featherpost::security::preview::sign_theme(key, "paper@1.0.0", now - 1);
    let post_token = featherpost::security::preview::sign(key, 1, now + 600);
    for cookie in [
        format!("{good}x"),
        format!("{PREVIEW_COOKIE}={expired}"),
        format!("{PREVIEW_COOKIE}={post_token}"),
        format!("{PREVIEW_COOKIE}=nonsense"),
    ] {
        let (status, headers, body) = get_cookie(&app, "/", &cookie).await;
        assert_eq!(status, StatusCode::OK, "{cookie}");
        assert!(!body.contains("theme-marker"), "{cookie}");
        assert!(!body.contains("Previewing theme"), "{cookie}");
        assert_eq!(headers["cache-control"], "no-cache", "a normal page");
        assert_cleared(&headers);
    }
}

#[tokio::test]
async fn preview_of_a_deleted_theme_ends() {
    let app = app_with(&[]).await;
    let user = with_paper(&app).await;
    let cookie = preview_cookie(&app, "localhost", "paper@1.0.0").await;
    themes::delete(&app.state.theme_parts(), &user, "paper@1.0.0")
        .await
        .unwrap();
    let (status, headers, body) = get_cookie(&app, "/", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("theme-marker"));
    assert!(!body.contains("Previewing theme"));
    assert_cleared(&headers);
}

#[tokio::test]
async fn activating_a_theme_ends_older_previews() {
    let app = app_with(&[]).await;
    let user = with_paper(&app).await;
    let cookie = preview_cookie(&app, "localhost", "paper@1.0.0").await;
    let (_, _, body) = get_cookie(&app, "/", &cookie).await;
    assert!(body.contains("theme-marker"), "{body}");
    // Tokens carry whole seconds: activate in a later second than the
    // preview started.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    themes::activate(&app.state.theme_parts(), &user, "default")
        .await
        .unwrap();
    // The page shows the theme just activated, and the cookie goes.
    let (status, headers, body) = get_cookie(&app, "/", &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("theme-marker"));
    assert!(!body.contains("Previewing theme"));
    assert_cleared(&headers);
    // A preview started after the activation works.
    let cookie = preview_cookie(&app, "localhost", "paper@1.0.0").await;
    let (_, _, body) = get_cookie(&app, "/", &cookie).await;
    assert!(body.contains("theme-marker"), "{body}");
}

#[tokio::test]
async fn the_preview_slot_follows_the_cookie() {
    let app = app_with(&[]).await;
    let user = with_paper(&app).await;
    themes::install(
        &app.state.theme_parts(),
        &user,
        &theme_zip("paper", "2.0.0"),
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    let one = preview_cookie(&app, "localhost", "paper@1.0.0").await;
    let two = preview_cookie(&app, "localhost", "paper@2.0.0").await;
    assert_eq!(app.state.preview_theme().unwrap().key(), "paper@2.0.0");
    // A cookie for another theme than the slot holds loads it again.
    let (_, _, body) = get_cookie(&app, "/", &one).await;
    assert!(body.contains("theme-marker paper 1.0.0"), "{body}");
    assert_eq!(app.state.preview_theme().unwrap().key(), "paper@1.0.0");
    let (_, _, body) = get_cookie(&app, "/", &two).await;
    assert!(body.contains("theme-marker paper 2.0.0"), "{body}");
}

#[tokio::test]
async fn the_builtin_theme_can_be_previewed() {
    let app = app_with(&[]).await;
    let user = with_paper(&app).await;
    themes::activate(&app.state.theme_parts(), &user, "paper@1.0.0")
        .await
        .unwrap();
    let cookie = preview_cookie(&app, "localhost", "default").await;
    let (_, _, body) = get_cookie(&app, "/", &cookie).await;
    assert!(!body.contains("theme-marker"), "{body}");
    assert!(body.contains("/assets/default/"), "{body}");
    assert!(body.contains("Previewing theme default 1.1.0"), "{body}");
    assert!(home(&app).await.contains("theme-marker paper 1.0.0"));
}

#[tokio::test]
async fn exit_clears_the_preview_cookie() {
    let app = app_with(&[]).await;
    with_paper(&app).await;
    let cookie = preview_cookie(&app, "localhost", "paper@1.0.0").await;
    // `/preview/theme/exit` is its own route, not a token.
    let (status, headers, _) = get_cookie(&app, "/preview/theme/exit", &cookie).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/");
    assert_eq!(headers["cache-control"], "no-store");
    assert_cleared(&headers);
    // Without a cookie too.
    let (status, headers, _) = get(&app, "localhost", "/preview/theme/exit").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_cleared(&headers);
}

#[test]
fn check_zip_gives_the_upload_verdict_without_installing() {
    use fp_theme::archive::ArchiveError;
    use fp_theme::check::{ZipCheckError, check_zip};

    let err = check_zip(&vec![0; themes::THEME_ZIP_MAX + 1]).unwrap_err();
    assert!(matches!(err, ZipCheckError::TooLarge), "{err:?}");
    assert_eq!(err.code(), "theme_too_large");

    let err = check_zip(b"not a zip").unwrap_err();
    assert!(
        matches!(err, ZipCheckError::Archive(ArchiveError::NotZip)),
        "{err:?}"
    );
    assert_eq!(err.code(), "zip_not_zip");

    let files: Vec<_> = theme_files("paper", "1.0.0")
        .into_iter()
        .filter(|(path, _)| path != "templates/404.html")
        .collect();
    let err = check_zip(&zip_of(&files)).unwrap_err();
    match &err {
        ZipCheckError::Theme(e) => {
            assert_eq!(e.path.as_deref(), Some("templates/404.html"), "{e}")
        }
        other => panic!("expected a theme error, got {other:?}"),
    }
    assert_eq!(err.code(), "theme_invalid");

    let zip = theme_zip("paper", "1.0.0");
    let checked = check_zip(&zip).unwrap();
    assert_eq!(checked.theme.key(), "paper@1.0.0");
    assert_eq!(checked.files.len(), theme_files("paper", "1.0.0").len());
    assert_eq!(checked.sha256.len(), 64);
}

#[tokio::test]
async fn check_zip_hashes_the_zip_as_install_stores_it() {
    use fp_theme::check::check_zip;

    let app = app_with(&[]).await;
    let user = admin(&app).await;
    let zip = theme_zip("paper", "1.0.0");
    let checked = check_zip(&zip).unwrap();
    let installed = themes::install(
        &app.state.theme_parts(),
        &user,
        &zip,
        staging::upload_permit().await,
    )
    .await
    .unwrap();
    assert_eq!(installed.sha256, checked.sha256);
    let row = repo::themes::find(&app.db.read, "paper", "1.0.0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.sha256, checked.sha256);
}
