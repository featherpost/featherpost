//! JSON API v1: the media list, upload and alt text.
mod common;

use axum::body::Body;
use axum::http::{Method, Request, header};
use common::*;
use http_body_util::BodyExt;
use image::ImageEncoder;
use serde_json::{Value, json};
use tower::ServiceExt;

const HOST: &str = "localhost";
const BOUNDARY: &str = "XfpApiMediaBoundary0123";

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 7])
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
}

fn json_of(reply: &Reply) -> Value {
    serde_json::from_str(&reply.2).unwrap_or(Value::Null)
}

fn code(reply: &Reply) -> String {
    json_of(reply)["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// A request body sent in pieces, as a browser's upload arrives: each
/// piece after a pause (the reader would otherwise take them all at once).
struct Pieces(std::collections::VecDeque<axum::body::Bytes>, bool);

impl http_body::Body for Pieces {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        self.1 = !self.1;
        if self.1 {
            cx.waker().wake_by_ref();
            return std::task::Poll::Pending;
        }
        std::task::Poll::Ready(
            self.0
                .pop_front()
                .map(|piece| Ok(http_body::Frame::data(piece))),
        )
    }
}

/// POST multipart to `/api/v1/media`: one `file` part per `(name, bytes)`,
/// the CSRF header only when `csrf` is set.
async fn upload(app: &TestApp, cookie: &str, csrf: bool, files: &[(&str, &[u8])]) -> Reply {
    let mut body: Vec<u8> = Vec::new();
    for (name, bytes) in files {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/media")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, format!("https://{HOST}"))
        .header(header::COOKIE, cookie)
        // As browsers send it.
        .header(header::CONTENT_LENGTH, body.len())
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        );
    if csrf {
        req = req.header("x-csrf-token", CSRF);
    }
    let res = app
        .router
        .clone()
        .oneshot(
            req.body(Body::new(Pieces(
                body.chunks(64 * 1024).map(|c| c.to_vec().into()).collect(),
                false,
            )))
            .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let headers = res
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_string()))
        .collect();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

async fn api(app: &TestApp, method: Method, path: &str, cookie: &str, body: &str) -> Reply {
    let origin = format!("https://{HOST}");
    send(
        app,
        method,
        HOST,
        path,
        &[
            ("content-type", b"application/json"),
            ("cookie", cookie.as_bytes()),
            ("origin", origin.as_bytes()),
            ("x-csrf-token", CSRF.as_bytes()),
        ],
        body,
        None,
    )
    .await
}

async fn list(app: &TestApp, cookie: &str, query: &str) -> Reply {
    get_with(
        app,
        HOST,
        &format!("/api/v1/media{query}"),
        &[("cookie", cookie.as_bytes())],
    )
    .await
}

async fn insert_rows(app: &TestApp, n: usize) {
    for i in 0..n {
        sqlx::query(
            "INSERT INTO media (path, mime, size_bytes, width, height, original_name, sha256, created_at) \
             VALUES (?1, 'image/png', 10, 5, 5, ?2, ?3, '2026-01-01T00:00:00Z')",
        )
        .bind(format!("aa/{i:064x}.png"))
        .bind(format!("pic{i}.png"))
        .bind(format!("{i:064x}"))
        .execute(&app.db.write)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn list_pages_by_sixty_and_filters() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    insert_rows(&app, 61).await;
    let reply = list(&app, &cookie, "").await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    assert_eq!(reply.1.get("api-version").map(String::as_str), Some("1"));
    let v = json_of(&reply);
    assert_eq!(v["items"].as_array().unwrap().len(), 60);
    assert_eq!(v["page"], 1);
    assert_eq!(v["has_more"], true);
    let item = &v["items"][0];
    for key in [
        "id",
        "url",
        "thumb_url",
        "width",
        "height",
        "alt",
        "name",
        "bytes",
        "used",
    ] {
        assert!(item.get(key).is_some(), "missing {key}");
    }
    assert_eq!(item["used"], false);

    let v = json_of(&list(&app, &cookie, "?page=2").await);
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["page"], 2);
    assert_eq!(v["has_more"], false);

    let v = json_of(&list(&app, &cookie, "?q=PIC7.").await);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "pic7.png");
    assert_eq!(v["has_more"], false);
}

#[tokio::test]
async fn upload_returns_201_with_the_item() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = upload(&app, &cookie, true, &[("beach.jpg", &jpeg(40, 30))]).await;
    assert_eq!(reply.0, 201, "{}", reply.2);
    assert_eq!(reply.1.get("api-version").map(String::as_str), Some("1"));
    let v = json_of(&reply);
    let url = v["url"].as_str().unwrap();
    assert!(url.starts_with("/media/") && url.ends_with(".jpg"), "{url}");
    assert_eq!(v["name"], "beach.jpg");
    assert_eq!(
        (v["width"].as_i64(), v["height"].as_i64()),
        (Some(40), Some(30))
    );
    assert_eq!(v["thumb_url"], v["url"]);
    assert_eq!(v["used"], false);
    assert_eq!(v["alt"], "");
    // The same bytes again: the same row.
    let again = json_of(&upload(&app, &cookie, true, &[("other.jpg", &jpeg(40, 30))]).await);
    assert_eq!(again["id"], v["id"]);
    let listed = json_of(&list(&app, &cookie, "").await);
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn upload_without_the_csrf_header_is_403() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = upload(&app, &cookie, false, &[("a.jpg", &jpeg(8, 8))]).await;
    assert_eq!(reply.0, 403, "{}", reply.2);
    assert_eq!(code(&reply), "csrf");
}

#[tokio::test]
async fn upload_over_20_mib_is_413() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let mut big = jpeg(8, 8);
    big.resize(20 * 1024 * 1024 + 1, 0);
    let reply = upload(&app, &cookie, true, &[("big.jpg", &big)]).await;
    assert_eq!(reply.0, 413, "{}", reply.2);
    assert_eq!(code(&reply), "too_large");
}

#[tokio::test]
async fn upload_body_over_21_mib_is_413() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let mut big = jpeg(8, 8);
    big.resize(22 * 1024 * 1024, 0);
    let reply = upload(&app, &cookie, true, &[("huge.jpg", &big)]).await;
    assert_eq!(reply.0, 413, "{}", reply.2);
    assert_eq!(code(&reply), "too_large");
}

#[tokio::test]
async fn unsupported_and_invalid_files_are_422() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = upload(&app, &cookie, true, &[("logo.svg", b"<svg/>")]).await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert_eq!(code(&reply), "unsupported_type");
    let reply = upload(&app, &cookie, true, &[("fake.jpg", b"not an image at all")]).await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert_eq!(code(&reply), "invalid");
}

#[tokio::test]
async fn upload_takes_exactly_one_file() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (a, b) = (jpeg(10, 10), jpeg(12, 12));
    let reply = upload(&app, &cookie, true, &[("a.jpg", &a), ("b.jpg", &b)]).await;
    assert_eq!(reply.0, 400, "{}", reply.2);
    assert_eq!(code(&reply), "bad_request");
    let reply = upload(&app, &cookie, true, &[]).await;
    assert_eq!(reply.0, 400, "{}", reply.2);
    let listed = json_of(&list(&app, &cookie, "").await);
    assert!(listed["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn patch_sets_the_alt_text() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = json_of(&upload(&app, &cookie, true, &[("a.jpg", &jpeg(10, 10))]).await)["id"]
        .as_i64()
        .unwrap();
    let path = format!("/api/v1/media/{id}");
    let reply = api(
        &app,
        Method::PATCH,
        &path,
        &cookie,
        &json!({"alt": "  A beach  "}).to_string(),
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    assert_eq!(json_of(&reply)["alt"], "A beach");
    assert_eq!(json_of(&reply)["id"], id);

    let long = json!({"alt": "x".repeat(301)}).to_string();
    let reply = api(&app, Method::PATCH, &path, &cookie, &long).await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert_eq!(code(&reply), "alt_too_long");

    let reply = api(&app, Method::PATCH, &path, &cookie, "{}").await;
    assert_eq!(reply.0, 400, "{}", reply.2);
    assert_eq!(code(&reply), "bad_request");

    let reply = api(
        &app,
        Method::PATCH,
        "/api/v1/media/99999",
        &cookie,
        r#"{"alt":"x"}"#,
    )
    .await;
    assert_eq!(reply.0, 404, "{}", reply.2);
    assert_eq!(code(&reply), "not_found");
}

#[tokio::test]
async fn patch_needs_the_csrf_header() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let origin = format!("https://{HOST}");
    let reply = send(
        &app,
        Method::PATCH,
        HOST,
        "/api/v1/media/1",
        &[
            ("content-type", b"application/json"),
            ("cookie", cookie.as_bytes()),
            ("origin", origin.as_bytes()),
        ],
        r#"{"alt":"x"}"#,
        None,
    )
    .await;
    assert_eq!(reply.0, 403, "{}", reply.2);
    assert_eq!(code(&reply), "csrf");
}

#[tokio::test]
async fn signed_out_is_401() {
    let app = app_with(&[]).await;
    let reply = list(&app, "", "").await;
    assert_eq!(reply.0, 401);
    assert_eq!(code(&reply), "unauthenticated");
    let reply = upload(&app, "", true, &[("a.jpg", &jpeg(8, 8))]).await;
    assert_eq!(reply.0, 401);
    let reply = api(&app, Method::PATCH, "/api/v1/media/1", "", r#"{"alt":"x"}"#).await;
    assert_eq!(reply.0, 401);
}

fn probe(app: &TestApp, total: u64, free: u64) {
    use featherpost::services::storage::DiskUsage;
    *app.state.disk_probe.write().unwrap() = Some(DiskUsage::new(total, free));
}

#[tokio::test]
async fn upload_on_a_full_disk_is_507_disk_full() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    // 96 % used, then 50 % used with only 400 MB free.
    for (total, free, percent) in [
        (100_000_000_000, 4_000_000_000, 96),
        (800_000_000, 400_000_000, 50),
    ] {
        probe(&app, total, free);
        let reply = upload(&app, &cookie, true, &[("a.jpg", &jpeg(40, 30))]).await;
        assert_eq!(reply.0, 507, "{}", reply.2);
        assert_eq!(code(&reply), "disk_full");
        // The used percent travels with the code, for the editor's message.
        assert_eq!(json_of(&reply)["error"]["percent"], percent, "{}", reply.2);
    }
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(n, 0);
    // The CSRF check still comes first.
    let reply = upload(&app, &cookie, false, &[("a.jpg", &jpeg(40, 30))]).await;
    assert_eq!(reply.0, 403, "{}", reply.2);
}

#[tokio::test]
async fn author_changes_own_image_not_others() {
    let app = app_with(&[]).await;
    let author = signed_in_as(&app, "author").await;
    let admin = signed_in(&app).await;
    let theirs = json_of(&upload(&app, &admin, true, &[("a.jpg", &jpeg(10, 10))]).await)["id"]
        .as_i64()
        .unwrap();
    let reply = upload(&app, &author, true, &[("b.jpg", &jpeg(12, 12))]).await;
    assert_eq!(reply.0, 201, "{}", reply.2);
    let mine = json_of(&reply)["id"].as_i64().unwrap();

    let alt = json!({"alt": "mine"}).to_string();
    let reply = api(
        &app,
        Method::PATCH,
        &format!("/api/v1/media/{theirs}"),
        &author,
        &alt,
    )
    .await;
    assert_eq!(reply.0, 404, "{}", reply.2);
    assert_eq!(code(&reply), "not_found");
    let reply = api(
        &app,
        Method::PATCH,
        &format!("/api/v1/media/{mine}"),
        &author,
        &alt,
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    // Both still listed: the library is shared.
    let reply = list(&app, &author, "").await;
    assert_eq!(reply.0, 200);
    assert_eq!(json_of(&reply)["items"].as_array().unwrap().len(), 2);
    let editor = signed_in_as(&app, "editor").await;
    let reply = api(
        &app,
        Method::PATCH,
        &format!("/api/v1/media/{theirs}"),
        &editor,
        &alt,
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
}
