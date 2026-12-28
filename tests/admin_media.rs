//! The admin Images library: upload, filters, search, alt text, delete.

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::*;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use http_body_util::BodyExt;
use image::ImageEncoder;
use tower::ServiceExt;

const HOST: &str = "localhost";

/// A real PNG of `w` × `h` whose pixels depend on `seed`.
fn png_image(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, seed])
    });
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
}

/// POST `multipart/form-data` to `/admin/media`: `_csrf`, then one `file`
/// part per `(name, bytes)`.
async fn upload_files(app: &TestApp, cookie: &str, files: &[(&str, &[u8])]) -> Reply {
    const BOUNDARY: &str = "XfpMediaBoundary0123456789";
    let mut body: Vec<u8> =
        format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{CSRF}\r\n")
            .into_bytes();
    for (name, bytes) in files {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    let req = Request::builder()
        .method(Method::POST)
        .uri("/admin/media")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, format!("https://{HOST}"))
        .header(header::COOKIE, cookie)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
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

/// Upload one file and return the new row's ID (from the redirect).
async fn upload_one(app: &TestApp, cookie: &str, name: &str, bytes: &[u8]) -> i64 {
    let (status, headers, body) = upload_files(app, cookie, &[(name, bytes)]).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    let location = &headers["location"];
    location
        .strip_prefix("/admin/media?id=")
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("unexpected location {location}"))
}

async fn page(app: &TestApp, cookie: &str, query: &str) -> (StatusCode, String) {
    let (status, _, body) = get_with(
        app,
        HOST,
        &format!("/admin/media{query}"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    (status, body)
}

async fn post(app: &TestApp, cookie: &str, path: &str, body: &str) -> Reply {
    post_form_from(app, HOST, path, cookie, body, &[], None).await
}

async fn media_count(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM media")
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

async fn media_path(app: &TestApp, id: i64) -> String {
    sqlx::query_scalar("SELECT path FROM media WHERE id = ?")
        .bind(id)
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

async fn audits(app: &TestApp, action: &str) -> Vec<(String, serde_json::Value)> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT target, detail FROM audit_log WHERE action = ? ORDER BY id")
            .bind(action)
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    rows.into_iter()
        .map(|(t, d)| (t, serde_json::from_str(&d).unwrap()))
        .collect()
}

/// The files under the media folder (temporary folders included).
fn media_files(app: &TestApp) -> Vec<String> {
    let root = data_dir(app).join("media");
    let mut found = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push(
                    path.strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    found.sort();
    found
}

async fn admin(app: &TestApp) -> featherpost::services::users::User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

/// A text post titled `title` whose body shows the image at `path`.
async fn post_using(app: &TestApp, title: &str, path: &str) -> i64 {
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "image", "attrs": {"src": format!("/media/{path}"), "alt": ""}}
    ]})
    .to_string();
    posts::create_with(
        &app.db,
        &admin(app).await,
        &Draft {
            title,
            summary: "",
            slug: None,
            content_json: &content,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap()
}

/// The grid tiles' IDs, in page order.
fn tiles(body: &str) -> Vec<i64> {
    body.split("data-media=\"")
        .skip(1)
        .map(|rest| rest[..rest.find('"').unwrap()].parse().unwrap())
        .collect()
}

#[tokio::test]
async fn a_png_upload_stores_a_row_and_opens_its_details() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let bytes = png_image(800, 600, 1);
    let id = upload_one(&app, &cookie, "Sunset.png", &bytes).await;

    let row: (String, i64, i64, String, bool, Option<i64>) = sqlx::query_as(
        "SELECT mime, width, height, original_name, clean, uploaded_by FROM media WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&app.db.read)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "image/png".into(),
            800,
            600,
            "Sunset.png".into(),
            true,
            Some(1)
        )
    );
    let path = media_path(&app, id).await;
    assert!(data_dir(&app).join("media").join(&path).is_file());
    let audit = audits(&app, "media.upload").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].0, format!("media:{id}"));
    assert_eq!(audit[0].1["name"], "Sunset.png");
    assert_eq!(audit[0].1["existing"], false);
    assert_eq!(audit[0].1["sha256"].as_str().unwrap().len(), 64);
    assert!(audit[0].1["bytes"].as_u64().unwrap() > 0);

    let (status, body) = page(&app, &cookie, &format!("?id={id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Sunset.png"), "{body}");
    assert!(body.contains("800×600"), "{body}");
    assert!(
        body.contains(&format!("<code>/media/{path}</code>")),
        "{body}"
    );
    assert!(
        body.contains(&format!("data-copy=\"/media/{path}\"")),
        "{body}"
    );
    assert!(body.contains("Making sizes…"), "{body}");
    assert!(body.contains(&format!("href=\"/admin/media/{id}/delete\"")));
}

#[tokio::test]
async fn an_svg_named_png_is_refused_and_nothing_is_stored() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#;
    let (status, _, body) = upload_files(&app, &cookie, &[("logo.png", svg)]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("“logo.png” is not a valid image"), "{body}");
    assert_eq!(media_count(&app).await, 0);
    assert_eq!(media_files(&app), Vec::<String>::new());
    assert!(audits(&app, "media.upload").await.is_empty());

    // An SVG by name is refused as a type.
    let (status, _, body) = upload_files(&app, &cookie, &[("logo.svg", svg)]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body.contains("“logo.svg”: only PNG, JPEG, GIF and WebP images"),
        "{body}"
    );
}

#[tokio::test]
async fn an_image_whose_metadata_cannot_be_removed_is_refused() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    // Cut inside its last chunk: the size reads, the blocks do not.
    let mut cut = png_image(40, 30, 1);
    cut.truncate(cut.len() - 6);
    let (status, _, body) = upload_files(&app, &cookie, &[("cut.png", &cut)]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("“cut.png” is not a valid image"), "{body}");
    assert_eq!(media_count(&app).await, 0);
    assert_eq!(media_files(&app), Vec::<String>::new());
}

#[tokio::test]
async fn several_files_are_stored_one_by_one_and_failures_listed() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (a, b) = (png_image(50, 40, 1), png_image(60, 40, 2));
    let (status, _, body) = upload_files(
        &app,
        &cookie,
        &[("a.png", &a), ("notes.txt", b"hello"), ("b.png", &b)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(media_count(&app).await, 2);
    assert!(body.contains("“notes.txt”: only PNG"), "{body}");
    // The last stored image is open.
    let last: i64 = sqlx::query_scalar("SELECT id FROM media WHERE original_name = 'b.png'")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert!(
        body.contains(&format!("href=\"/admin/media/{last}/delete\"")),
        "{body}"
    );

    // All good: back to the page with the last one open.
    let (status, headers, _) = upload_files(
        &app,
        &cookie,
        &[
            ("c.png", &png_image(20, 20, 3)),
            ("d.png", &png_image(20, 20, 4)),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let last: i64 = sqlx::query_scalar("SELECT id FROM media WHERE original_name = 'd.png'")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(headers["location"], format!("/admin/media?id={last}"));

    // No file at all.
    let (status, _, body) = upload_files(&app, &cookie, &[]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body.contains("Choose at least one image."), "{body}");
}

#[tokio::test]
async fn the_same_bytes_twice_are_one_row() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let bytes = png_image(64, 48, 7);
    let first = upload_one(&app, &cookie, "one.png", &bytes).await;
    let second = upload_one(&app, &cookie, "two.png", &bytes).await;
    assert_eq!(first, second);
    assert_eq!(media_count(&app).await, 1);
    let audit = audits(&app, "media.upload").await;
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[0].1["existing"], false);
    assert_eq!(audit[1].1["existing"], true);
    assert_eq!(audit[1].1["name"], "two.png");
    // One file on disk, and no temporary folder left behind.
    assert_eq!(media_files(&app), vec![media_path(&app, first).await]);
}

#[tokio::test]
async fn upload_needs_the_csrf_token() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, _) = post_multipart(
        &app,
        HOST,
        "/admin/media",
        &cookie,
        Some("wrong"),
        "a.png",
        &png_image(10, 10, 1),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(media_count(&app).await, 0);
}

#[tokio::test]
async fn filters_and_search() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let used = upload_one(&app, &cookie, "used.png", &png_image(30, 30, 1)).await;
    let free = upload_one(&app, &cookie, "free.png", &png_image(30, 30, 2)).await;
    let beach = upload_one(&app, &cookie, "IMG_0001.png", &png_image(30, 30, 3)).await;
    post_using(&app, "Uses one", &media_path(&app, used).await).await;
    let (status, _, _) = post(
        &app,
        &cookie,
        &format!("/admin/media/{beach}"),
        &format!("_csrf={CSRF}&alt=Sunset+on+the+beach"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    // Newest first.
    let (_, body) = page(&app, &cookie, "").await;
    assert_eq!(tiles(&body), vec![beach, free, used]);
    let (_, body) = page(&app, &cookie, "?filter=unused").await;
    assert_eq!(tiles(&body), vec![beach, free]);
    assert!(body.contains("Unused"), "{body}");
    let (_, body) = page(&app, &cookie, "?filter=used").await;
    assert_eq!(tiles(&body), vec![used]);

    // By description, any case; by file name.
    let (_, body) = page(&app, &cookie, "?q=BEACH").await;
    assert_eq!(tiles(&body), vec![beach]);
    let (_, body) = page(&app, &cookie, "?q=free").await;
    assert_eq!(tiles(&body), vec![free]);
    // `%` and `_` are literal.
    let (_, body) = page(&app, &cookie, "?q=%25").await;
    assert_eq!(tiles(&body), Vec::<i64>::new());
    let (_, body) = page(&app, &cookie, "?q=e_").await;
    assert_eq!(tiles(&body), Vec::<i64>::new());
    let (_, body) = page(&app, &cookie, "?q=G_0001").await;
    assert_eq!(tiles(&body), vec![beach]);
}

#[tokio::test]
async fn alt_text_is_saved_audited_and_limited() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = upload_one(&app, &cookie, "a.png", &png_image(30, 30, 1)).await;
    let (status, headers, _) = post(
        &app,
        &cookie,
        &format!("/admin/media/{id}"),
        &format!("_csrf={CSRF}&alt=++A+red+boat++&filter=unused"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(
        headers["location"],
        format!("/admin/media?filter=unused&id={id}&saved=alt")
    );
    let alt: String = sqlx::query_scalar("SELECT alt FROM media WHERE id = ?")
        .bind(id)
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(alt, "A red boat");
    let audit = audits(&app, "media.alt").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].0, format!("media:{id}"));
    assert_eq!(audit[0].1["alt"], "A red boat");
    let (_, body) = page(&app, &cookie, &format!("?id={id}&saved=alt")).await;
    assert!(body.contains("Description saved."), "{body}");
    assert!(body.contains("alt=\"A red boat\""), "{body}");

    // 300 characters (not bytes) pass; 301 do not.
    let ok = "ả".repeat(300);
    let (status, _, _) = post(
        &app,
        &cookie,
        &format!("/admin/media/{id}"),
        &format!("_csrf={CSRF}&alt={}", urlencode(&ok)),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let long = "x".repeat(301);
    let (status, _, body) = post(
        &app,
        &cookie,
        &format!("/admin/media/{id}"),
        &format!("_csrf={CSRF}&alt={long}"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body.contains("The description can be at most 300 characters."),
        "{body}"
    );
    let alt: String = sqlx::query_scalar("SELECT alt FROM media WHERE id = ?")
        .bind(id)
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(alt, ok);
    assert_eq!(audits(&app, "media.alt").await.len(), 2);

    // Unknown image.
    let (status, _, _) = post(
        &app,
        &cookie,
        "/admin/media/999",
        &format!("_csrf={CSRF}&alt=x"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

fn urlencode(text: &str) -> String {
    serde_urlencoded::to_string([("v", text)]).unwrap()[2..].to_string()
}

#[tokio::test]
async fn deleting_an_unused_image_removes_its_row_and_files() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = upload_one(&app, &cookie, "a.png", &png_image(900, 600, 1)).await;
    let path = media_path(&app, id).await;
    // Pretend the variants exist.
    let variant = path.replace(".png", "-640.webp");
    std::fs::write(data_dir(&app).join("media").join(&variant), b"webp").unwrap();

    let (status, _, body) = get_with(
        &app,
        HOST,
        &format!("/admin/media/{id}/delete"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Delete image?"), "{body}");
    assert!(body.contains("Delete for good"), "{body}");

    let (status, headers, _) = post(
        &app,
        &cookie,
        &format!("/admin/media/{id}/delete"),
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/admin/media?deleted=1");
    assert_eq!(media_count(&app).await, 0);
    assert_eq!(media_files(&app), Vec::<String>::new());
    let audit = audits(&app, "media.delete").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].0, format!("media:{id}"));
    assert_eq!(audit[0].1["path"], path);
    let (_, body) = page(&app, &cookie, "?deleted=1").await;
    assert!(body.contains("Image deleted."), "{body}");

    // Gone now.
    let (status, _, _) = post(
        &app,
        &cookie,
        &format!("/admin/media/{id}/delete"),
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_image_used_by_a_trashed_post_cannot_be_deleted() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = upload_one(&app, &cookie, "a.png", &png_image(30, 30, 1)).await;
    let path = media_path(&app, id).await;
    let post_id = post_using(&app, "Old trip", &path).await;
    posts::trash(&app.db, &admin(&app).await, post_id)
        .await
        .unwrap();

    let (status, _, body) = get_with(
        &app,
        HOST,
        &format!("/admin/media/{id}/delete"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Old trip"), "{body}");
    assert!(!body.contains("Delete for good"), "{body}");

    let (status, _, body) = post(
        &app,
        &cookie,
        &format!("/admin/media/{id}/delete"),
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("Old trip"), "{body}");
    assert!(body.contains("In use, cannot be deleted"), "{body}");
    assert_eq!(media_count(&app).await, 1);
    assert!(data_dir(&app).join("media").join(&path).is_file());

    // The details say where it is used.
    let (_, body) = page(&app, &cookie, &format!("?id={id}")).await;
    assert!(body.contains("Old trip"), "{body}");
    assert!(
        body.contains(&format!("/admin/posts/{post_id}/edit")),
        "{body}"
    );
    assert!(!body.contains(&format!("href=\"/admin/media/{id}/delete\"")));
}

#[tokio::test]
async fn an_image_in_an_old_revision_of_another_post_cannot_be_deleted() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = upload_one(&app, &cookie, "a.png", &png_image(30, 30, 1)).await;
    let path = media_path(&app, id).await;
    let post_id = post_using(&app, "Rewritten", &path).await;
    // The current version no longer shows it; an older revision does.
    posts::save(
        &app.db,
        &admin(&app).await,
        post_id,
        &Draft {
            title: "Rewritten",
            summary: "",
            slug: None,
            content_json: r#"{"type":"doc","content":[{"type":"paragraph"}]}"#,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    let (status, _, body) = post(
        &app,
        &cookie,
        &format!("/admin/media/{id}/delete"),
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("Rewritten"), "{body}");
    assert_eq!(media_count(&app).await, 1);
}

#[tokio::test]
async fn the_used_in_list_stops_at_ten() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = upload_one(&app, &cookie, "a.png", &png_image(30, 30, 1)).await;
    let path = media_path(&app, id).await;
    for n in 0..12 {
        post_using(&app, &format!("Post number {n:02}"), &path).await;
    }
    let (_, body) = page(&app, &cookie, &format!("?id={id}")).await;
    let listed = body.matches("Post number ").count();
    assert_eq!(listed, 10, "{body}");
    assert!(body.contains("and 2 more"), "{body}");
}

#[tokio::test]
async fn the_header_counts_images_and_their_variants() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = upload_one(&app, &cookie, "a.png", &png_image(30, 30, 1)).await;
    sqlx::query("UPDATE media SET size_bytes = 1048576, variants = ? WHERE id = ?")
        .bind(r#"[{"w":640,"h":480,"bytes":524288}]"#)
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    let (_, body) = page(&app, &cookie, "").await;
    assert!(body.contains("1 image · 1.5 MB"), "{body}");
    featherpost::services::users::set_preferences(&app.db, 1, Some("vi"), "system")
        .await
        .unwrap();
    let (_, body) = page(&app, &cookie, "").await;
    assert!(body.contains("1 ảnh · 1,5 MB"), "{body}");
    // The thumbnail is the 640 variant once made.
    let path = media_path(&app, id).await;
    let thumb = path.replace(".png", "-640.webp");
    assert!(body.contains(&format!("src=\"/media/{thumb}\"")), "{body}");
    let (_, body) = page(&app, &cookie, &format!("?id={id}")).await;
    assert!(body.contains("đã tạo WebP 1 cỡ"), "{body}");
}

#[tokio::test]
async fn the_page_speaks_both_languages() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, body) = page(&app, &cookie, "").await;
    assert_eq!(status, StatusCode::OK);
    for text in [
        "Images",
        "Upload images",
        "In use",
        "Unused",
        "Search by name or description",
        "No images yet",
        "Select an image to see its details",
        "Only PNG, JPEG, GIF and WebP images can be uploaded here.",
    ] {
        assert!(body.contains(text), "{text}: {body}");
    }
    assert!(!body.contains("Coming in"), "{body}");
    featherpost::services::users::set_preferences(&app.db, 1, Some("vi"), "system")
        .await
        .unwrap();
    let (_, body) = page(&app, &cookie, "").await;
    for text in [
        "Ảnh",
        "Tải ảnh lên",
        "Đang dùng",
        "Chưa dùng",
        "Tìm theo tên hoặc mô tả",
        "Chưa có ảnh nào",
        "Chọn một ảnh để xem chi tiết",
    ] {
        assert!(body.contains(text), "{text}: {body}");
    }
    assert!(!body.contains("Sẽ có trong"), "{body}");
}

#[tokio::test]
async fn the_sidebar_and_tab_bar_lead_here() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (_, _, dashboard) = get_with(&app, HOST, "/admin", &[("cookie", cookie.as_bytes())]).await;
    assert!(dashboard.contains("href=\"/admin/media\""), "{dashboard}");
    let (_, body) = page(&app, &cookie, "").await;
    assert!(
        body.contains("href=\"/admin/media\" aria-current=\"page\""),
        "{body}"
    );
}

#[tokio::test]
async fn signed_out_visitors_are_sent_to_sign_in() {
    let app = app_with(&[]).await;
    signed_in(&app).await;
    let (status, headers, _) = get(&app, HOST, "/admin/media").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(headers["location"].starts_with("/admin/login"));
}

#[tokio::test]
async fn names_and_descriptions_are_escaped() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let id = upload_one(&app, &cookie, "a.png", &png_image(30, 30, 1)).await;
    sqlx::query("UPDATE media SET original_name = ?, alt = ? WHERE id = ?")
        .bind("<b>x\".png")
        .bind("<b>x\"")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    let raw = "<b>x\"";
    let escaped = "&lt;b&gt;x&quot;";

    // The grid and the details.
    let (_, body) = page(&app, &cookie, &format!("?id={id}")).await;
    assert!(!body.contains(raw), "{body}");
    assert!(body.contains(&format!("{escaped}.png")), "{body}");
    assert!(body.contains(&format!("alt=\"{escaped}\"")), "{body}");
    assert!(body.contains(&format!(">{escaped}</textarea>")), "{body}");

    // The delete confirmation.
    let (_, _, body) = get_with(
        &app,
        HOST,
        &format!("/admin/media/{id}/delete"),
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert!(!body.contains(raw), "{body}");
    assert!(body.contains(&format!("{escaped}.png")), "{body}");

    // The list of refused uploads.
    let (_, _, body) = upload_files(&app, &cookie, &[("<b>x'.svg", b"<svg/>")]).await;
    assert!(!body.contains("<b>x'"), "{body}");
    assert!(body.contains("“&lt;b&gt;x&#x27;.svg”"), "{body}");
}

#[tokio::test]
async fn upload_refusals_are_not_hidden_behind_the_phone_sheet() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, body) = upload_files(
        &app,
        &cookie,
        &[("a.png", &png_image(20, 20, 1)), ("b.svg", b"<svg/>")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("media-errors"), "{body}");
    // The details show (wide screens) but not as an open sheet.
    assert!(body.contains("class=\"media-panel\""), "{body}");
    assert!(!body.contains("is-open"), "{body}");
    assert!(!body.contains("has-media-sheet"), "{body}");
    assert!(!body.contains("media-backdrop"), "{body}");
    // Opened from the grid, it is a sheet again.
    let (_, body) = page(&app, &cookie, "?id=1").await;
    assert!(body.contains("media-panel is-open"), "{body}");
    // Its own class: `has-sheet` stops the page's scrolling at every width,
    // and on wide screens the details are part of the page.
    assert!(body.contains(r#"<body class="has-media-sheet">"#), "{body}");
}

/// Fix the disk reading at 96 % used (blocked).
fn disk_full(app: &TestApp) {
    use featherpost::services::storage::DiskUsage;
    *app.state.disk_probe.write().unwrap() = Some(DiskUsage::new(100_000_000_000, 4_000_000_000));
}

#[tokio::test]
async fn a_full_disk_refuses_library_uploads_with_a_link_to_storage() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    disk_full(&app);
    let (status, _, body) = upload_files(&app, &cookie, &[("a.png", &png_image(40, 30, 1))]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body.contains(
            "The disk is almost full (96%). Free some space under Storage to upload again."
        ),
        "{body}"
    );
    assert!(
        body.contains(r#"<a href="/admin/storage">Open Storage</a>"#),
        "{body}"
    );
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(n, 0);
    assert!(
        std::fs::read_dir(app.state.cfg.media_dir())
            .map(|mut d| d.next().is_none())
            .unwrap_or(true)
    );
}

#[tokio::test]
async fn a_full_disk_still_takes_the_logo() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    disk_full(&app);
    let (status, headers, body) = post_multipart(
        &app,
        HOST,
        "/admin/settings/logo",
        &cookie,
        Some(CSRF),
        "logo.png",
        &png(200, 50),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    assert_eq!(headers["location"], "/admin/blog/logo?saved=logo");
}

#[tokio::test]
async fn author_deletes_own_image_not_others() {
    let app = app_with(&[]).await;
    let author_cookie = signed_in_as(&app, "author").await;
    let admin_cookie = signed_in(&app).await;
    let theirs = upload_one(&app, &admin_cookie, "a.png", &png_image(40, 30, 1)).await;
    let mine = upload_one(&app, &author_cookie, "b.png", &png_image(40, 30, 2)).await;

    let delete = |id: i64| format!("/admin/media/{id}/delete");
    let (status, _, _) = get_with(
        &app,
        HOST,
        &delete(theirs),
        &[("cookie", author_cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = post(
        &app,
        &author_cookie,
        &delete(theirs),
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Nor its alt text.
    let (status, _, _) = post(
        &app,
        &author_cookie,
        &format!("/admin/media/{theirs}"),
        &format!("_csrf={CSRF}&alt=mine"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(media_count(&app).await, 2);

    let (status, _, _) = get_with(
        &app,
        HOST,
        &delete(mine),
        &[("cookie", author_cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, headers, _) = post(
        &app,
        &author_cookie,
        &delete(mine),
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers["location"], "/admin/media?deleted=1");
    assert_eq!(media_count(&app).await, 1);

    // An editor deletes anybody's.
    let editor_cookie = signed_in_as(&app, "editor").await;
    let (status, _, _) = post(
        &app,
        &editor_cookie,
        &delete(theirs),
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(media_count(&app).await, 0);
}

#[tokio::test]
async fn author_sees_only_own_posts_among_an_images_users() {
    let app = app_with(&[]).await;
    let author_cookie = signed_in_as(&app, "author").await;
    let admin_cookie = signed_in(&app).await;
    let id = upload_one(&app, &author_cookie, "a.png", &png_image(40, 30, 3)).await;
    let path = media_path(&app, id).await;
    let theirs = post_using(&app, "Bản nháp bí mật của quản trị", &path).await;

    let (status, body) = page(&app, &author_cookie, &format!("?id={id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("Bản nháp bí mật"), "{body}");
    assert!(
        !body.contains(&format!("/admin/posts/{theirs}/edit")),
        "{body}"
    );
    let (status, _, body) = get_with(
        &app,
        HOST,
        &format!("/admin/media/{id}/delete"),
        &[("cookie", author_cookie.as_bytes())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("Bản nháp bí mật"), "{body}");
    // The administrator sees it.
    let (_, body) = page(&app, &admin_cookie, &format!("?id={id}")).await;
    assert!(body.contains("Bản nháp bí mật của quản trị"), "{body}");
}

/// An image used only by what the reader may not open: the page says so
/// without naming it, instead of "not used" or an offer to delete.
#[tokio::test]
async fn a_hidden_use_is_told_without_saying_what_uses_the_image() {
    let app = app_with(&[]).await;
    let editor_cookie = signed_in_as(&app, "editor").await;
    let author_cookie = signed_in_as(&app, "author").await;
    let in_about = upload_one(&app, &editor_cookie, "a.png", &png_image(40, 30, 1)).await;
    let about = about_post(&app, "text", false).await;
    sqlx::query("INSERT INTO post_media (post_id, media_id) VALUES (?, ?)")
        .bind(about)
        .bind(in_about)
        .execute(&app.db.write)
        .await
        .unwrap();
    let in_post = upload_one(&app, &author_cookie, "b.png", &png_image(40, 30, 2)).await;
    let path = media_path(&app, in_post).await;
    let theirs = post_using(&app, "Secret draft", &path).await;

    for (cookie, id, title, user) in [
        (&editor_cookie, in_about, ABOUT_TITLE, about),
        (&author_cookie, in_post, "Secret draft", theirs),
    ] {
        for (language, hidden, unused, confirm) in [
            (
                "en",
                "Used somewhere you cannot open.",
                "Not used by any post",
                "Delete for good",
            ),
            (
                "vi",
                "Đang dùng ở nơi bạn không mở được.",
                "Chưa bài nào dùng",
                "Xóa vĩnh viễn",
            ),
        ] {
            let headers: &[(&str, &[u8])] = &[
                ("cookie", cookie.as_bytes()),
                ("accept-language", language.as_bytes()),
            ];
            let delete = format!("/admin/media/{id}/delete");
            let form = format!("_csrf={CSRF}");
            let details = get_with(&app, HOST, &format!("/admin/media?id={id}"), headers).await;
            let page = get_with(&app, HOST, &delete, headers).await;
            let refused =
                post_form_from(&app, HOST, &delete, cookie, &form, &headers[1..], None).await;
            for ((status, _, body), expected) in [
                (details, StatusCode::OK),
                (page, StatusCode::OK),
                (refused, StatusCode::CONFLICT),
            ] {
                assert_eq!(status, expected, "{body}");
                assert!(body.contains(hidden), "{language}: {body}");
                assert!(!body.contains(unused), "{language}: {body}");
                assert!(!body.contains(confirm), "{language}: {body}");
                assert!(!body.contains(title), "{language}: {body}");
                assert!(!body.contains(&format!("/admin/posts/{user}/")), "{body}");
            }
        }
    }
    assert_eq!(media_count(&app).await, 2);

    // The administrator still gets the link.
    let admin_cookie = signed_in(&app).await;
    let (_, body) = page(&app, &admin_cookie, &format!("?id={in_about}")).await;
    assert!(body.contains(ABOUT_TITLE), "{body}");
    assert!(!body.contains("Used somewhere you cannot open."), "{body}");
}

/// An image used by posts the reader may open and by something they may
/// not: the list of their posts says it is also used elsewhere, without
/// naming it, on the details and on the delete page; with only uses they
/// may open, it says nothing more.
#[tokio::test]
async fn a_hidden_use_beside_visible_ones_is_told() {
    let app = app_with(&[]).await;
    let editor_cookie = signed_in_as(&app, "editor").await;
    let id = upload_one(&app, &editor_cookie, "a.png", &png_image(40, 30, 4)).await;
    let path = media_path(&app, id).await;
    let visible = post_using(&app, "Visible post", &path).await;
    // Only uses the editor may open: no sentence about other ones.
    for path in [
        format!("/admin/media?id={id}"),
        format!("/admin/media/{id}/delete"),
    ] {
        let headers: &[(&str, &[u8])] = &[("cookie", editor_cookie.as_bytes())];
        let (status, _, body) = get_with(&app, HOST, &path, headers).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("Visible post"), "{body}");
        assert!(
            !body.contains("It is also used somewhere"),
            "{path}: {body}"
        );
    }
    let about = about_post(&app, "text", false).await;
    sqlx::query("INSERT INTO post_media (post_id, media_id) VALUES (?, ?)")
        .bind(about)
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();

    for (language, also) in [
        ("en", "It is also used somewhere you cannot open."),
        ("vi", "Ảnh còn được dùng ở nơi bạn không mở được."),
    ] {
        let headers: &[(&str, &[u8])] = &[
            ("cookie", editor_cookie.as_bytes()),
            ("accept-language", language.as_bytes()),
        ];
        let details = get_with(&app, HOST, &format!("/admin/media?id={id}"), headers).await;
        let delete = get_with(&app, HOST, &format!("/admin/media/{id}/delete"), headers).await;
        for (status, _, body) in [details, delete] {
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(body.contains("Visible post"), "{body}");
            assert!(body.contains(also), "{language}: {body}");
            assert!(!body.contains(ABOUT_TITLE), "{body}");
            assert!(!body.contains(&format!("/admin/posts/{about}/")), "{body}");
        }
    }

    // The administrator sees every use: nothing is hidden from them.
    let admin_cookie = signed_in(&app).await;
    let (_, body) = page(&app, &admin_cookie, &format!("?id={id}")).await;
    assert!(
        body.contains(&format!("/admin/posts/{visible}/edit")),
        "{body}"
    );
    assert!(!body.contains("It is also used somewhere"), "{body}");
}
