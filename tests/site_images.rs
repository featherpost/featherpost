//! `GET /site-image/{kind}-{hash16}.{ext}`: the blog's logo, page icon and
//! cover.

mod common;

use axum::http::StatusCode;
use common::*;

#[tokio::test]
async fn serves_logo_by_hash() {
    let app = app_with(&[]).await;
    let data = png(200, 50);
    let url = save_site_image(&app, "logo", &data).await;
    let (status, headers, body) = get_raw(&app, "localhost", &url).await;
    assert_eq!(status, StatusCode::OK, "{url}");
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(
        headers["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(body, data);
}

#[tokio::test]
async fn serves_cover_by_hash() {
    let app = app_with(&[]).await;
    let data = png(2400, 1200);
    let url = save_site_image(&app, "cover", &data).await;
    assert!(url.starts_with("/site-image/cover-"), "{url}");
    let (status, headers, body) = get_raw(&app, "localhost", &url).await;
    assert_eq!(status, StatusCode::OK, "{url}");
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(body, data);
    let logo = url.replacen("/cover-", "/logo-", 1);
    let (status, _, _) = get_raw(&app, "localhost", &logo).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn stale_or_bad_names_are_404() {
    let app = app_with(&[]).await;
    let url = save_site_image(&app, "logo", &png(200, 50)).await;
    let hash16 = &url["/site-image/logo-".len().."/site-image/logo-".len() + 16];
    for path in [
        "/site-image/logo-0000000000000000.png".to_string(),
        "/site-image/logo.png".to_string(),
        format!("/site-image/other-{hash16}.png"),
        format!("/site-image/icon-{hash16}.png"),
        format!("/site-image/logo-{hash16}.jpg"),
        format!("/site-image/logo-{}.png", hash16.to_uppercase()),
        format!("/site-image/logo-{hash16}.png.png"),
        "/site-image/..%2fsecret".to_string(),
    ] {
        let (status, headers, _) = get_raw(&app, "localhost", &path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(headers["cache-control"], "no-store", "{path}");
    }
}

#[tokio::test]
async fn served_on_both_hosts_in_split_mode() {
    let app = split_app().await;
    let url = save_site_image(&app, "icon", &png(180, 180)).await;
    for host in ["blog.example.com", "admin.example.com"] {
        let (status, headers, _) = get_raw(&app, host, &url).await;
        assert_eq!(status, StatusCode::OK, "{host}");
        assert_eq!(
            headers["cache-control"], "public, max-age=31536000, immutable",
            "{host}"
        );
    }
}
