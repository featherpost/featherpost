//! Public blog: theme assets and pages.

mod common;

use axum::http::StatusCode;
use common::*;

/// The stylesheet URL the home page links to.
async fn stylesheet_url(app: &TestApp) -> String {
    let (status, _, body) = get(app, "localhost", "/").await;
    assert_eq!(status, StatusCode::OK);
    let start = body
        .find("/assets/default/")
        .expect("home links a theme asset");
    let end = start + body[start..].find('"').unwrap();
    let url = body[start..end].to_string();
    assert!(url.ends_with("/style.css"), "{url}");
    url
}

#[tokio::test]
async fn theme_asset_is_immutable() {
    let app = app_with(&[]).await;
    let url = stylesheet_url(&app).await;
    let (status, headers, body) = get(&app, "localhost", &url).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["cache-control"].contains("immutable"));
    assert_eq!(headers["content-type"], "text/css; charset=utf-8");
    assert!(!body.is_empty());
}

#[tokio::test]
async fn theme_asset_wrong_hash_is_404() {
    let app = app_with(&[]).await;
    let url = stylesheet_url(&app).await;
    let hash = url.split('/').nth(3).unwrap();
    assert_eq!(hash.len(), 8);
    let wrong = if hash == "00000000" {
        "11111111"
    } else {
        "00000000"
    };
    for path in [
        url.replace(hash, wrong),
        "/assets/default/00000000/nope.css".to_string(),
        url.replace("/default/", "/other/"),
    ] {
        let (status, _, _) = get(&app, "localhost", &path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn theme_asset_path_traversal_is_404() {
    let app = app_with(&[]).await;
    let url = stylesheet_url(&app).await;
    let hash = url.split('/').nth(3).unwrap();
    for path in [
        format!("/assets/default/{hash}/../theme.toml"),
        format!("/assets/default/{hash}/%2e%2e/theme.toml"),
        format!("/assets/default/{hash}/../templates/base.html"),
        format!("/assets/default/{hash}/style.css%00"),
    ] {
        let (status, _, _) = get(&app, "localhost", &path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn home_uses_site_language() {
    let app = app_with(&[]).await;
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(body.contains(r#"<html lang="en">"#));
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('site_language', '\"vi\"')")
        .execute(&app.db.write)
        .await
        .unwrap();
    let (_, _, body) = get(&app, "localhost", "/").await;
    assert!(body.contains(r#"<html lang="vi">"#));
    assert!(body.contains("Bài viết"));
}
