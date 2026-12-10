//! Installed themes: install from a zip, list, activate, delete, options,
//! the active theme across restarts, fallbacks and theme asset headers.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};

use axum::http::StatusCode;
use common::*;
use featherpost::repo;
use featherpost::services::ServiceError;
use featherpost::services::posts::{self, Draft};
use featherpost::services::themes;
use featherpost::services::users::User;

const ASSET_CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; font-src 'self'";

/// The files of the built-in theme, read from the source tree.
fn builtin_files() -> Vec<(String, Vec<u8>)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/default");
    let mut files = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(&root).unwrap().to_string_lossy();
                files.push((rel.replace('\\', "/"), std::fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

/// The built-in theme renamed to `name` `version`, whose home page shows
/// `theme-marker {name} {version}`.
fn theme_files(name: &str, version: &str) -> Vec<(String, Vec<u8>)> {
    let mut files = builtin_files();
    for (path, bytes) in &mut files {
        let text = || String::from_utf8(bytes.clone()).unwrap();
        if path == "theme.toml" {
            *bytes = text()
                .replace(r#"name = "default""#, &format!(r#"name = "{name}""#))
                .replace(r#"version = "1.0.0""#, &format!(r#"version = "{version}""#))
                .into_bytes();
        } else if path == "templates/index.html" {
            *bytes = text()
                .replacen(
                    "{% block content %}",
                    &format!("{{% block content %}}<p>theme-marker {name} {version}</p>"),
                    1,
                )
                .into_bytes();
        }
    }
    files
}

/// `files` with `path` set to `content` (added when missing).
fn with_file(
    mut files: Vec<(String, Vec<u8>)>,
    path: &str,
    content: &str,
) -> Vec<(String, Vec<u8>)> {
    files.retain(|(p, _)| p != path);
    files.push((path.to_string(), content.as_bytes().to_vec()));
    files
}

fn zip_of(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        w.start_file(name.as_str(), opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn theme_zip(name: &str, version: &str) -> Vec<u8> {
    zip_of(&theme_files(name, version))
}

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
        ServiceError::Theme { key, detail } => (key, detail),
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
    )
    .await
    .unwrap();
    assert_eq!(installed.key, "paper@1.0.0");
    assert_eq!(installed.name, "paper");
    assert_eq!(installed.version, "1.0.0");
    assert!(!installed.active && !installed.builtin);
    assert_eq!(installed.file_count, builtin_files().len() as u64);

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
    themes::install(&app.state.theme_parts(), &user, &zip)
        .await
        .unwrap();
    let err = themes::install(&app.state.theme_parts(), &user, &zip)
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
    let (a, b) = tokio::join!(
        themes::install(&parts, &user, &zip),
        themes::install(&parts, &user, &zip)
    );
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
            themes::install(&app.state.theme_parts(), &user, &zip)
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
        themes::install(&app.state.theme_parts(), &user, &theme_zip(name, version))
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
    themes::install(&app.state.theme_parts(), &user, &zip_of(&files))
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
}
