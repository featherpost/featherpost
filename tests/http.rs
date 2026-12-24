mod common;

use axum::http::StatusCode;

use common::{app_with, get, get_signed_in, get_with, split_app};
use featherpost::db;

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

    let (status, headers, body) = get_signed_in(&app, "admin.example.com", "/admin", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Featherpost"));
    assert_eq!(headers["x-robots-tag"], "noindex, nofollow");
    assert!(headers["content-security-policy"].contains("frame-ancestors 'none'"));

    let (status, headers, _) = get(&app, "admin.example.com", "/").await;
    assert!(status.is_redirection());
    assert_eq!(headers["location"], "/admin");
}

#[tokio::test]
async fn split_mode_rejects_unknown_hosts() {
    let app = split_app().await;
    let (status, _, _) = get(&app, "evil.test", "/").await;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
    // The pages host answers, but only for the files of HTML posts
    // (tests/html_post_pages.rs): its root is a plain 404.
    let (status, headers, _) = get(&app, "pages.example.com", "/").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        headers["content-security-policy"],
        "sandbox allow-scripts allow-popups allow-forms; frame-ancestors https://blog.example.com"
    );
}

#[tokio::test]
async fn local_mode_serves_everything_on_one_host() {
    let app = app_with(&[]).await;
    let (status, _, _) = get(&app, "localhost:3000", "/").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = get_signed_in(&app, "192.168.1.20:3000", "/admin", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Featherpost"));
}

#[tokio::test]
async fn single_mode_only_serves_its_host() {
    let app = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", "myblog.test")]).await;
    let (status, _, _) = get_signed_in(&app, "myblog.test", "/admin", &[]).await;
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
    assert!(body.contains("&lt;b&gt;Blog&lt;"));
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
async fn admin_pages_have_the_logo_as_tab_icon() {
    let app = app_with(&[]).await;
    let (status, headers, body) = get(&app, "localhost", "/admin/assets/favicon.svg").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/svg+xml");
    assert!(body.contains("<svg"));
    let link = r#"<link rel="icon" type="image/svg+xml" href="/admin/assets/favicon.svg?v="#;
    // The sign-in page (auth layout) and a signed-in page (shared layout).
    let (_, _, body) = get(&app, "localhost", "/admin/login").await;
    assert!(body.contains(link), "{body}");
    let (_, _, body) = get_signed_in(&app, "localhost", "/admin/more", &[]).await;
    assert!(body.contains(link), "{body}");
    // The logo and name lead to the dashboard, in the sidebar and the phone top bar.
    assert_eq!(
        body.matches(r#"<a class="brand-link" href="/admin">"#)
            .count(),
        2
    );
}

#[tokio::test]
async fn admin_scripts_are_served() {
    let app = app_with(&[]).await;
    for (name, content_type) in [
        ("admin.js", "text/javascript; charset=utf-8"),
        ("editor.js", "text/javascript; charset=utf-8"),
        ("editor.css", "text/css; charset=utf-8"),
    ] {
        let (status, headers, _) = get(&app, "localhost", &format!("/admin/assets/{name}")).await;
        assert_eq!(status, StatusCode::OK, "{name}");
        assert_eq!(headers["content-type"], content_type, "{name}");
    }
    // The shared layout (every signed-in page) loads admin.js.
    let (_, _, body) = get_signed_in(&app, "localhost", "/admin/more", &[]).await;
    assert!(body.contains("/admin/assets/admin.js?v="));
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

const VI: (&str, &[u8]) = ("accept-language", b"vi-VN,vi;q=0.9");

#[tokio::test]
async fn admin_shell_in_vietnamese() {
    let app = app_with(&[]).await;
    let (status, headers, body) = get_signed_in(&app, "localhost", "/admin", &[VI]).await;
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
    let (_, _, body) = get_signed_in(&app, "localhost", "/admin", &[]).await;
    assert!(body.contains(r#"lang="en""#));
    assert!(body.contains("Overview"));
    assert!(body.contains("New post"));
}

#[tokio::test]
async fn admin_more_page() {
    let app = app_with(&[]).await;
    let (status, _, body) = get_signed_in(&app, "localhost", "/admin/more", &[VI]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Tên, logo, theme, phông chữ"));
    assert!(body.contains(r#"href="/admin/blog""#));
    assert!(!body.contains("/admin/themes"));
    assert!(body.contains(r#"href="/admin/more" aria-current="page""#));
    assert!(!body.contains(r#"href="/admin" aria-current="page""#));
}

#[tokio::test]
async fn admin_pages_have_no_inline_style_or_script() {
    // Pages before sign-in: setup (needs a fresh app and its token) and login.
    let fresh = app_with(&[]).await;
    let setup = format!("/admin/setup?token={}", fresh.state.issue_setup_token());
    for path in [setup.as_str(), "/admin/login"] {
        for lang in ["en", "vi"] {
            let (status, _, body) = get_with(
                &fresh,
                "localhost",
                path,
                &[("accept-language", lang.as_bytes())],
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{path}");
            for bad in ["style=", "<style", "<script"] {
                assert!(!body.contains(bad), "{path} ({lang}) contains {bad}");
            }
        }
    }
    let app = app_with(&[]).await;
    for path in [
        "/admin",
        "/admin/more",
        "/admin/settings",
        "/admin/settings/appearance",
        "/admin/blog",
        "/admin/blog/logo",
        "/admin/blog/theme",
        "/admin/blog/fonts",
    ] {
        for lang in ["en", "vi"] {
            let (status, _, body) = get_signed_in(
                &app,
                "localhost",
                path,
                &[("accept-language", lang.as_bytes())],
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{path}");
            // External, same-origin scripts are fine; inline ones are not.
            let body = body.replace(r#"<script src="/admin/assets/"#, "");
            for bad in ["style=", "<style", "<script"] {
                assert!(!body.contains(bad), "{path} ({lang}) contains {bad}");
            }
        }
    }
}

#[tokio::test]
async fn admin_shell_survives_odd_accept_language() {
    let app = app_with(&[]).await;
    let cases: [(&[u8], &str); 6] = [
        (b"*", "en"),
        (b";;q=abc", "en"),
        (b"fr", "en"),
        (b"", "en"),
        (b"vi-VN;q=0.8, en;q=0.9", "en"),
        (b"vi\xff", "vi"),
    ];
    for (value, lang) in cases {
        let (status, _, body) =
            get_signed_in(&app, "localhost", "/admin", &[("accept-language", value)]).await;
        assert_eq!(status, StatusCode::OK, "header {value:?}");
        assert!(
            body.contains(&format!(r#"lang="{lang}""#)),
            "header {value:?}"
        );
    }
}

fn asset_href(body: &str, prefix: &str) -> String {
    let start = body.find(prefix).unwrap();
    let end = start + body[start..].find('"').unwrap();
    body[start..end].to_string()
}

#[tokio::test]
async fn only_versioned_asset_urls_are_immutable() {
    let app = app_with(&[]).await;
    let (_, _, page) = get_signed_in(&app, "localhost", "/admin", &[]).await;
    let css_url = asset_href(&page, "/admin/assets/admin.css?v=");

    let (status, headers, css) = get(&app, "localhost", &css_url).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["cache-control"].contains("immutable"));

    // Font URLs inside the stylesheet carry their own content hash.
    let font_url = asset_href(&css, "fonts/be-vietnam-pro-latin-400-normal.woff2?v=");
    let (status, headers, _) = get(&app, "localhost", &format!("/admin/assets/{font_url}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["cache-control"].contains("immutable"));

    // Without the right version the response must be revalidated.
    for url in [
        "/admin/assets/admin.css",
        "/admin/assets/admin.css?v=0000000000000000",
    ] {
        let (status, headers, _) = get(&app, "localhost", url).await;
        assert_eq!(status, StatusCode::OK, "{url}");
        assert_eq!(headers["cache-control"], "no-cache", "{url}");
        assert!(headers.contains_key("etag"), "{url}");
    }

    let (_, headers, _) = get(&app, "localhost", "/admin/assets/admin.css").await;
    let etag = headers["etag"].clone();
    let (status, _, body) = get_with(
        &app,
        "localhost",
        "/admin/assets/admin.css",
        &[("if-none-match", etag.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
}

#[tokio::test]
async fn every_answer_names_its_request() {
    let app = split_app().await;
    let (_, first, _) = get(&app, "blog.example.com", "/").await;
    let (_, second, _) = get_with(
        &app,
        "admin.example.com",
        "/admin/login",
        &[("x-request-id", b"chosen-by-the-client")],
    )
    .await;
    let (a, b) = (&first["x-request-id"], &second["x-request-id"]);
    for id in [a, b] {
        assert_eq!(id.len(), 16, "{id}");
        assert!(id.bytes().all(|c| c.is_ascii_hexdigit()), "{id}");
    }
    assert_ne!(a, b);
}

#[tokio::test]
async fn healthz_tells_the_version_only_on_the_admin_host() {
    let app = split_app().await;
    let (_, _, admin) = get(&app, "admin.example.com", "/healthz").await;
    assert!(admin.contains(env!("CARGO_PKG_VERSION")), "{admin}");
    let (_, _, public) = get(&app, "blog.example.com", "/healthz").await;
    assert_eq!(public, r#"{"status":"ok"}"#);
}

#[tokio::test]
async fn healthz_fails_when_the_data_disk_takes_no_write() {
    let app = split_app().await;
    let tmp = common::data_dir(&app).join("tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    // A file where the folder should be: nothing can be written there.
    std::fs::write(&tmp, b"").unwrap();
    let (status, _, body) = get(&app, "admin.example.com", "/healthz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains(r#""reason":"disk""#), "{body}");
    std::fs::remove_file(&tmp).unwrap();
    assert_eq!(
        get(&app, "admin.example.com", "/healthz").await.0,
        StatusCode::OK
    );
}
