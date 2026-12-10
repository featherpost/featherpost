//! `GET /media/{aa}/{file}`: stored images, served by the app on the public,
//! admin and combined hosts with fixed headers; never on the pages host.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use sha2::Digest;

const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const CSP: &str = "default-src 'none'; sandbox";

/// Write `bytes` where the media store keeps them; returns the URL.
fn put_media(app: &TestApp, bytes: &[u8], ext: &str) -> String {
    let sha: String = sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path = format!("{}/{sha}.{ext}", &sha[..2]);
    let file = data_dir(app).join("media").join(&path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, bytes).unwrap();
    format!("/media/{path}")
}

async fn assert_served(app: &TestApp, host: &str, url: &str, bytes: &[u8], mime: &str) {
    let (status, headers, body) = get_raw(app, host, url).await;
    assert_eq!(status, StatusCode::OK, "{host}{url}");
    assert_eq!(body, bytes, "{host}{url}");
    assert_eq!(headers["content-type"], mime, "{host}{url}");
    assert_eq!(headers["content-length"], bytes.len().to_string());
    assert_eq!(headers["cache-control"], IMMUTABLE);
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["content-security-policy"], CSP);
    assert!(!headers.contains_key("set-cookie"), "{headers:?}");
    assert_ne!(
        headers.get("accept-ranges").map(String::as_str),
        Some("bytes")
    );
}

async fn assert_not_found(app: &TestApp, host: &str, url: &str) {
    let (status, headers, _) = get(app, host, url).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{host}{url}");
    assert_eq!(headers["cache-control"], "no-store", "{host}{url}");
    assert_eq!(headers["x-content-type-options"], "nosniff", "{host}{url}");
}

#[tokio::test]
async fn split_serves_media_on_the_public_and_admin_hosts_only() {
    let app = split_app().await;
    let bytes = png(3, 2);
    let url = put_media(&app, &bytes, "png");
    assert_served(&app, "blog.example.com", &url, &bytes, "image/png").await;
    assert_served(&app, "admin.example.com", &url, &bytes, "image/png").await;
    let (status, _, _) = get(&app, "pages.example.com", &url).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn single_and_local_serve_media_on_the_one_host() {
    let single = app_with(&[("DEPLOY_MODE", "single"), ("PUBLIC_HOST", "myblog.test")]).await;
    let local = app_with(&[]).await;
    for (app, host) in [(&single, "myblog.test"), (&local, "localhost")] {
        for (ext, mime) in [
            ("png", "image/png"),
            ("jpg", "image/jpeg"),
            ("gif", "image/gif"),
            ("webp", "image/webp"),
        ] {
            let bytes = format!("bytes of a {ext}").into_bytes();
            let url = put_media(app, &bytes, ext);
            assert_served(app, host, &url, &bytes, mime).await;
        }
        // Not below the pages prefix either.
        let url = put_media(app, b"x", "png");
        let (status, _, _) = get(app, host, &format!("/p{url}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn only_exact_names_of_existing_files_are_served() {
    let app = split_app().await;
    // Content whose hash starts with a letter, so the folder has a case.
    let (content, url) = (0..)
        .map(|i| format!("stored {i}").into_bytes())
        .map(|bytes| {
            let url = put_media(&app, &bytes, "png");
            (bytes, url)
        })
        .find(|(_, url)| url.as_bytes()["/media/".len()].is_ascii_alphabetic())
        .unwrap();
    let path = url.strip_prefix("/media/").unwrap();
    let (aa, file) = path.split_once('/').unwrap();
    let sha = file.strip_suffix(".png").unwrap();
    // The file exists under these names too, but they are not media names.
    let other_dir = data_dir(&app).join("media").join("zz");
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::write(other_dir.join(format!("{sha}.png")), b"x").unwrap();
    std::fs::write(data_dir(&app).join("secret.png"), b"x").unwrap();
    let wrong_prefix = if aa == "00" { "01" } else { "00" };
    for bad in [
        format!("/media/{aa}/{}.png", "0".repeat(64)), // unknown
        format!("/media/{aa}/{}.png", sha.to_uppercase()),
        format!("/media/{}/{sha}.png", aa.to_uppercase()),
        format!("/media/{wrong_prefix}/{sha}.png"),
        format!("/media/zz/{sha}.png"),
        format!("/media/{aa}/{sha}.PNG"),
        format!("/media/{aa}/{sha}.svg"),
        format!("/media/{aa}/{sha}.jpg"), // other extension: no such file
        format!("/media/{aa}/{sha}"),
        format!("/media/{aa}/{sha}.png/x"),
        format!("/media/{aa}/{}.png", &sha[1..]),
        format!("/media/{aa}/x{sha}.png"),
        format!("/media/{aa}/../{aa}/{sha}.png"),
        "/media/../secret.png".to_string(),
        "/media/..%2Fsecret.png".to_string(),
        format!("/media/{aa}/..%2F..%2Fsecret.png"),
        format!("/media/{aa}"),
        "/media/".to_string(),
        "/media".to_string(),
    ] {
        for host in ["blog.example.com", "admin.example.com"] {
            assert_not_found(&app, host, &bad).await;
        }
    }
    assert_served(&app, "blog.example.com", &url, &content, "image/png").await;
}

#[tokio::test]
async fn head_gives_the_headers_without_the_body() {
    let app = split_app().await;
    let bytes = png(4, 4);
    let url = put_media(&app, &bytes, "png");
    let (status, headers, body) =
        send(&app, Method::HEAD, "blog.example.com", &url, &[], "", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty(), "{body}");
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(headers["content-length"], bytes.len().to_string());
    assert_eq!(headers["cache-control"], IMMUTABLE);
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["content-security-policy"], CSP);
    // Other methods are a plain 404, also on the admin host (no CSRF check).
    let (status, headers, _) =
        send(&app, Method::POST, "admin.example.com", &url, &[], "", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["cache-control"], "no-store");
}

#[tokio::test]
async fn a_post_shows_its_media_and_the_feed_makes_it_absolute() {
    let app = split_app().await;
    let url = put_media(&app, &png(2, 2), "png");
    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    let user = repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "image", "attrs": {"src": url, "alt": "pic"}}
    ]})
    .to_string();
    let id = posts::create_with(
        &app.db,
        &user,
        &Draft {
            title: "Pictures",
            summary: "",
            slug: None,
            content_json: &content,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::publish(&app.db, &user, id).await.unwrap();
    app.state.pages.clear();
    let (status, _, page) = get(&app, "blog.example.com", "/posts/pictures").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains(&format!(r#"<img src="{url}""#)), "{page}");
    let (_, _, xml) = get(&app, "blog.example.com", "/feed.xml").await;
    assert!(
        xml.contains(&format!(r#"src="https://blog.example.com{url}""#)),
        "{xml}"
    );
}
