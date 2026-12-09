use std::collections::HashMap;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use featherpost::app::{self, AppState};
use featherpost::config::Config;
use featherpost::db;

struct TestApp {
    router: Router,
    db: db::Db,
    _dir: tempfile::TempDir,
}

async fn app_with(vars: &[(&str, &str)]) -> TestApp {
    let dir = tempfile::tempdir().unwrap();
    let mut map: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    map.insert("DATA_DIR".into(), dir.path().to_string_lossy().into_owned());
    let cfg = Config::from_lookup(|k| map.get(k).cloned()).unwrap();
    let database = db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
        .await
        .unwrap();
    let router = app::router(AppState::new(cfg, database.clone()).unwrap());
    TestApp {
        router,
        db: database,
        _dir: dir,
    }
}

async fn split_app() -> TestApp {
    app_with(&[
        ("DEPLOY_MODE", "split"),
        ("PUBLIC_HOST", "blog.example.com"),
        ("ADMIN_HOST", "admin.example.com"),
        ("PAGES_HOST", "pages.example.com"),
    ])
    .await
}

async fn get(
    app: &TestApp,
    host: &str,
    path: &str,
) -> (StatusCode, HashMap<String, String>, String) {
    get_with(app, host, path, &[]).await
}

async fn get_with(
    app: &TestApp,
    host: &str,
    path: &str,
    extra: &[(&str, &str)],
) -> (StatusCode, HashMap<String, String>, String) {
    let mut builder = Request::builder().uri(path).header(header::HOST, host);
    for (name, value) in extra {
        builder = builder.header(*name, *value);
    }
    let req = builder.body(Body::empty()).unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                v.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn healthz_answers_on_any_host() {
    let app = split_app().await;
    for host in [
        "localhost",
        "blog.example.com",
        "admin.example.com",
        "random.test",
    ] {
        let (status, _, body) = get(&app, host, "/healthz").await;
        assert_eq!(status, StatusCode::OK, "host {host}");
        assert!(body.contains("\"status\":\"ok\""));
    }
}

#[tokio::test]
async fn split_mode_separates_public_and_admin() {
    let app = split_app().await;

    let (status, headers, body) = get(&app, "blog.example.com", "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Featherpost"));
    assert_eq!(headers["x-content-type-options"], "nosniff");

    // The public host must never expose admin routes.
    let (status, _, _) = get(&app, "blog.example.com", "/admin").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, headers, body) = get(&app, "admin.example.com", "/admin").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Featherpost"));
    assert_eq!(headers["x-robots-tag"], "noindex, nofollow");
    assert!(headers["content-security-policy"].contains("frame-ancestors 'none'"));

    let (status, headers, _) = get(&app, "admin.example.com", "/").await;
    assert!(status.is_redirection());
    assert_eq!(headers["location"], "/admin");
}

#[tokio::test]
async fn split_mode_rejects_unknown_and_pages_hosts() {
    let app = split_app().await;
    for host in ["evil.test", "pages.example.com"] {
        let (status, _, _) = get(&app, host, "/").await;
        assert_eq!(status, StatusCode::MISDIRECTED_REQUEST, "host {host}");
    }
}

#[tokio::test]
async fn local_mode_serves_everything_on_one_host() {
    let app = app_with(&[]).await;
    let (status, _, _) = get(&app, "localhost:3000", "/").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = get(&app, "192.168.1.20:3000", "/admin").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Featherpost"));
}

#[tokio::test]
async fn single_mode_only_serves_its_host() {
    let app = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", "myblog.test")]).await;
    let (status, _, _) = get(&app, "myblog.test", "/admin").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = get(&app, "other.test", "/").await;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test]
async fn reopening_database_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("featherpost.db");
    let backups = dir.path().join("backups");
    let first = db::open(&path, &backups).await.unwrap();
    first.close().await;
    let second = db::open(&path, &backups).await.unwrap();
    second.ping().await.unwrap();
    // No migration was pending on the second open, so no backup was taken.
    assert!(!backups.exists());
}

#[tokio::test]
async fn public_index_shows_site_title_escaped() {
    let app = app_with(&[]).await;
    sqlx::query("UPDATE settings SET value = ? WHERE key = 'site_title'")
        .bind(r#""<b>Blog</b>""#)
        .execute(&app.db.write)
        .await
        .unwrap();
    let (status, _, body) = get(&app, "localhost", "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("&lt;b&gt;Blog&lt;/b&gt;"));
    assert!(!body.contains("<b>Blog</b>"));
}

#[tokio::test]
async fn database_failure_gives_generic_500() {
    let app = app_with(&[]).await;
    app.db.read.close().await;
    let (status, _, body) = get(&app, "localhost", "/").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, "Something went wrong. Please try again.");
}

#[tokio::test]
async fn admin_assets_are_served_immutable() {
    let app = app_with(&[]).await;
    let (status, headers, _) = get(&app, "localhost", "/admin/assets/admin.css").await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["content-type"].starts_with("text/css"));
    assert!(headers["cache-control"].contains("immutable"));
    let (status, headers, _) = get(
        &app,
        "localhost",
        "/admin/assets/fonts/be-vietnam-pro-vietnamese-400-normal.woff2",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "font/woff2");
}

#[tokio::test]
async fn admin_assets_reject_unknown_and_traversal() {
    let app = app_with(&[]).await;
    for path in [
        "/admin/assets/nope.css",
        "/admin/assets/../Cargo.toml",
        "/admin/assets/%2e%2e/Cargo.toml",
        "/admin/assets/admin.css%00",
    ] {
        let (status, _, _) = get(&app, "localhost", path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "path {path}");
    }
}

#[tokio::test]
async fn public_host_does_not_serve_admin_assets() {
    let app = split_app().await;
    let (status, _, _) = get(&app, "blog.example.com", "/admin/assets/admin.css").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

const VI: (&str, &str) = ("accept-language", "vi-VN,vi;q=0.9");

#[tokio::test]
async fn admin_shell_in_vietnamese() {
    let app = app_with(&[]).await;
    let (status, headers, body) = get_with(&app, "localhost", "/admin", &[VI]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/html; charset=utf-8");
    for needle in [
        r#"lang="vi""#,
        r#"data-color-mode="system""#,
        "Tổng quan",
        "Cài đặt",
        "Viết bài mới",
        r#"href="/admin/posts/new""#,
        "/admin/assets/admin.css?v=",
        r#"href="/admin" aria-current="page""#,
    ] {
        assert!(body.contains(needle), "missing {needle}");
    }
}

#[tokio::test]
async fn admin_shell_defaults_to_english() {
    let app = app_with(&[]).await;
    let (_, _, body) = get(&app, "localhost", "/admin").await;
    assert!(body.contains(r#"lang="en""#));
    assert!(body.contains("Overview"));
    assert!(body.contains("New post"));
}

#[tokio::test]
async fn admin_more_page() {
    let app = app_with(&[]).await;
    let (status, _, body) = get_with(&app, "localhost", "/admin/more", &[VI]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Đổi giao diện, kho theme"));
    assert!(body.contains(r#"href="/admin/themes""#));
    assert!(body.contains(r#"href="/admin/more" aria-current="page""#));
    assert!(!body.contains(r#"href="/admin" aria-current="page""#));
}

#[tokio::test]
async fn admin_pages_have_no_inline_style_or_script() {
    let app = app_with(&[]).await;
    for path in ["/admin", "/admin/more"] {
        for lang in ["en", "vi"] {
            let (_, _, body) =
                get_with(&app, "localhost", path, &[("accept-language", lang)]).await;
            for bad in ["style=", "<style", "<script"] {
                assert!(!body.contains(bad), "{path} ({lang}) contains {bad}");
            }
        }
    }
}
