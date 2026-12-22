//! The admin import screens: step 1 (upload), step 2 (report, entry
//! change, added images), step 3 (confirm into a draft), cancel, the
//! owner check and the refusals.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use featherpost::services::import::IMPORT_UPLOAD_MAX;
use featherpost::services::posts;

const HOST: &str = "localhost";
const BOUNDARY: &str = "XfpImportBoundary42";

fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    zip_of(
        &files
            .iter()
            .map(|(name, data)| (name.to_string(), data.to_vec()))
            .collect::<Vec<_>>(),
    )
}

/// A multipart body: `_csrf` (when given), the text `fields`, then the
/// `file` (when given).
fn multipart(csrf: Option<&str>, fields: &[(&str, &str)], file: Option<(&str, &[u8])>) -> Vec<u8> {
    let mut body = Vec::new();
    let mut text = |name: &str, value: &str| {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    };
    if let Some(csrf) = csrf {
        text("_csrf", csrf);
    }
    for (name, value) in fields {
        text(name, value);
    }
    if let Some((name, bytes)) = file {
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
    body
}

async fn send_bytes(app: &TestApp, path: &str, cookie: &str, body: Vec<u8>) -> Reply {
    use axum::body::Body;
    use axum::http::{Request, header};
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let req = Request::builder()
        .method(Method::POST)
        .uri(path)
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
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                v.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

async fn upload_to(app: &TestApp, cookie: &str, path: &str, name: &str, bytes: &[u8]) -> Reply {
    send_bytes(
        app,
        path,
        cookie,
        multipart(Some(CSRF), &[], Some((name, bytes))),
    )
    .await
}

async fn page(app: &TestApp, cookie: &str, path: &str) -> Reply {
    get_with(app, HOST, path, &[("cookie", cookie.as_bytes())]).await
}

async fn post(app: &TestApp, cookie: &str, path: &str, fields: &[(&str, &str)]) -> Reply {
    let mut pairs = vec![("_csrf", CSRF)];
    pairs.extend_from_slice(fields);
    let body = serde_urlencoded::to_string(&pairs).unwrap();
    post_form_from(app, HOST, path, cookie, &body, &[], None).await
}

fn location(reply: &Reply) -> &str {
    reply
        .1
        .get("location")
        .map(String::as_str)
        .unwrap_or_else(|| panic!("no location: {} {}", reply.0, reply.2))
}

fn unescape(body: &str) -> String {
    body.replace("&#x2f;", "/")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"")
}

/// Upload `bytes` as `name` on step 1; returns the report URL.
async fn start(app: &TestApp, cookie: &str, name: &str, bytes: &[u8]) -> String {
    let reply = upload_to(app, cookie, "/admin/import", name, bytes).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    let loc = location(&reply).to_string();
    let id = loc.strip_prefix("/admin/import/").expect("report url");
    assert_eq!(id.len(), 32, "{loc}");
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()), "{loc}");
    loc
}

async fn set_locale(app: &TestApp, locale: &str) {
    featherpost::services::users::set_preferences(&app.db, 1, Some(locale), "system")
        .await
        .unwrap();
}

#[tokio::test]
async fn step_one_renders_in_both_languages_with_the_mobile_choices() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let cases = [
        (
            "en",
            [
                "Import content",
                "1. Upload",
                "2. Check",
                "3. Create draft",
                "Drop files or a whole folder here",
                "Choose folder",
                "Choose .md / .html / .zip files",
                "Choose .md or .html files (several, with images)",
                "Choose a zipped folder (.zip)",
                "Phones cannot pick a whole folder.",
                "Images of a Markdown post have their camera data, GPS location included, removed when they are stored. The files of an HTML post are kept as they are.",
            ],
        ),
        (
            "vi",
            [
                "Nhập nội dung",
                "1. Tải lên",
                "2. Kiểm tra",
                "3. Tạo bản nháp",
                "Kéo thả file hoặc cả thư mục vào đây",
                "Chọn thư mục",
                "Chọn file .md / .html / .zip",
                "Chọn file .md hoặc .html (được chọn nhiều, kèm ảnh)",
                "Chọn thư mục đã nén .zip",
                "Điện thoại không chọn được cả thư mục.",
                "Ảnh của bài Markdown được xóa thông tin máy ảnh, kể cả vị trí GPS, khi lưu. File của bài HTML được giữ nguyên.",
            ],
        ),
    ];
    for (locale, texts) in cases {
        set_locale(&app, locale).await;
        let (status, _, body) = page(&app, &cookie, "/admin/import").await;
        assert_eq!(status, 200, "{body}");
        let body = unescape(&body);
        for text in texts {
            assert!(body.contains(text), "{locale}: {text}\n{body}");
        }
        // Not the old placeholder page.
        assert!(!body.contains("Coming in") && !body.contains("Sẽ có trong"));
        // The script is loaded here, and the plain form works without it.
        assert!(body.contains("/admin/assets/import.js?v="), "{body}");
        assert!(body.contains(r#"action="/admin/import""#), "{body}");
        assert!(body.contains(r#"enctype="multipart/form-data""#));
        assert!(body.contains(r#"accept=".md,.markdown,.html,.htm,.zip""#));
        assert!(body.contains("webkitdirectory"));
        // Posts stays highlighted.
        assert!(
            body.contains(r#"href="/admin/posts" aria-current="page""#),
            "{body}"
        );
    }
}

#[tokio::test]
async fn a_markdown_file_goes_to_a_report_with_title_and_counts() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let md = b"# Coffee notes\n\nText ![a](https://example.com/a.png) and ![b](missing.png)\n";
    let report = start(&app, &cookie, "coffee.md", md).await;
    let (status, _, body) = page(&app, &cookie, &report).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("coffee.md"), "{body}");
    assert!(body.contains("Coffee notes"), "{body}");
    assert!(body.contains("Images matched"));
    assert!(body.contains("External images"));
    assert!(body.contains("Kept as a link, not downloaded"));
    assert!(body.contains("missing.png"));
    assert!(body.contains("Create draft"));
    assert!(body.contains("Cancel (deleted automatically after 24 hours)"));
    // The step 1 list shows the unfinished import.
    let (_, _, step1) = page(&app, &cookie, "/admin/import").await;
    assert!(step1.contains("Unfinished imports"), "{step1}");
    assert!(unescape(&step1).contains(&report), "{step1}");
}

#[tokio::test]
async fn the_raw_html_notice_counts_in_the_singular_and_plural() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let one = b"# One\n\nText <kbd> end\n";
    let report = start(&app, &cookie, "one.md", one).await;
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(body.contains("1 piece of raw HTML was removed"), "{body}");
    let two = b"# Two\n\nText <span>x</span> end\n";
    let report = start(&app, &cookie, "two.md", two).await;
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(body.contains("pieces of raw HTML were removed"), "{body}");
    assert!(!body.contains("1 pieces"), "{body}");
}

#[tokio::test]
async fn a_zip_with_images_lists_each_reference_and_says_gps_is_removed() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let jpeg_gps = {
        // SOI, APP1 Exif with a GPS IFD pointer, EOI.
        let mut tiff = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x8825u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xE1];
        b.extend_from_slice(&u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
        b.extend_from_slice(&app1);
        // SOF0 of 4 × 3.
        b.extend_from_slice(&[0xFF, 0xC0, 0, 11, 8, 0, 3, 0, 4, 1, 1, 0x11, 0]);
        b.extend_from_slice(&[0xFF, 0xD9]);
        b
    };
    let bundle = zip(&[
        (
            "trip/README.md",
            b"# Trip\n\n![one](img/one.png)\n\n![here](here.jpg)\n\n![gone](img/gone.png)\n",
        ),
        ("trip/img/one.png", &png(4, 3)),
        ("trip/here.jpg", &jpeg_gps),
        ("trip/notes.docx", b"PK"),
    ]);
    let report = start(&app, &cookie, "trip.zip", &bundle).await;
    let (status, _, body) = page(&app, &cookie, &report).await;
    assert_eq!(status, 200, "{body}");
    let body = unescape(&body);
    assert!(body.contains("trip.zip"));
    assert!(body.contains("README.md"));
    assert!(body.contains("img/gone.png"));
    // Paths in the table may wrap after a slash rather than inside a name.
    assert!(
        body.contains(r#"<td class="cell-ref"><code>img/<wbr>one.png</code></td>"#),
        "{body}"
    );
    assert!(
        body.contains(r#"<td class="cell-found"><code>img/<wbr>one.png</code></td>"#),
        "{body}"
    );
    assert!(body.contains("Will be imported"));
    assert!(body.contains("notes.docx"), "skipped file listed");
    assert!(body.contains("Add missing images"));
    // GPS is an info (it is removed when stored), not a warning.
    assert!(
        body.contains("Some images hold the GPS location where they were taken. It is removed when they are stored."),
        "{body}"
    );
    assert!(body.contains("here.jpg"));
    assert!(!body.contains("Check before creating the draft"), "{body}");
    assert!(
        body.contains(r#"aria-labelledby="import-gps-heading""#),
        "{body}"
    );
    assert!(
        body.contains(r#"<h2 id="import-gps-heading">GPS location</h2>"#),
        "{body}"
    );
    // In Vietnamese too.
    set_locale(&app, "vi").await;
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(body.contains("Ảnh đã khớp"), "{body}");
    assert!(body.contains("Tải ảnh bù"));
    assert!(body.contains("Tạo bản nháp"));
    assert!(
        body.contains("Một số ảnh có lưu vị trí chụp (GPS). Vị trí này sẽ được xóa khi lưu ảnh."),
        "{body}"
    );
}

#[tokio::test]
async fn a_session_analysed_with_the_old_gps_warning_shows_no_warning() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let bundle = zip(&[("p.md", b"# P\n\n![](one.png)\n"), ("one.png", &png(4, 3))]);
    let report = start(&app, &cookie, "p.zip", &bundle).await;
    // A report.json written before the note became an info.
    let id = report.strip_prefix("/admin/import/").unwrap();
    let file = data_dir(&app)
        .join("tmp")
        .join(format!("import-{id}"))
        .join("report.json");
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    json["warnings"] = serde_json::json!(["import.warn_gps"]);
    json["gps"] = serde_json::json!(["one.png"]);
    std::fs::write(&file, serde_json::to_vec(&json).unwrap()).unwrap();
    let (status, _, body) = page(&app, &cookie, &report).await;
    assert_eq!(status, 200, "{body}");
    let body = unescape(&body);
    assert!(!body.contains("Check before creating the draft"), "{body}");
    assert!(!body.contains("import.warn_gps"), "{body}");
    assert!(
        body.contains("It is removed when they are stored."),
        "{body}"
    );
}

#[tokio::test]
async fn the_entry_file_can_be_changed() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let bundle = zip(&[
        ("a.md", b"# Alpha\n"),
        ("b.md", b"# Beta\n"),
        ("c.md", b"# Gamma\n"),
    ]);
    let report = start(&app, &cookie, "abc.zip", &bundle).await;
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(body.contains("Alpha"), "{body}");
    assert!(
        body.contains("Not imported: one post per import."),
        "{body}"
    );

    let reply = post(
        &app,
        &cookie,
        &format!("{report}/entry"),
        &[("entry", "b.md")],
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(location(&reply), report);
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(body.contains("Beta"), "{body}");

    // A file that is not a candidate is a bad request.
    let reply = post(
        &app,
        &cookie,
        &format!("{report}/entry"),
        &[("entry", "zzz.md")],
    )
    .await;
    assert_eq!(reply.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn missing_images_can_be_added_and_confirm_opens_the_editor_with_a_notice() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let bundle = zip(&[
        (
            "post.md",
            b"# Pics\n\n![one](img/one.png)\n\n![two](img/two.png)\n",
        ),
        ("img/one.png", &png(4, 3)),
    ]);
    let report = start(&app, &cookie, "pics.zip", &bundle).await;
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(unescape(&body).contains("img/two.png"));

    // A refused type is shown on step 2.
    let reply = upload_to(&app, &cookie, &format!("{report}/files"), "two.txt", b"x").await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", reply.2);
    assert!(reply.2.contains("Choose images"), "{}", reply.2);

    // The missing image, sent alone.
    let reply = upload_to(
        &app,
        &cookie,
        &format!("{report}/files"),
        "two.png",
        &png(5, 5),
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(location(&reply), report);
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(!body.contains("Add missing images"), "{body}");

    // A stored permit means the media job will run once it waits.
    let woken = || async {
        tokio::time::timeout(std::time::Duration::ZERO, app.state.media_jobs.notified())
            .await
            .is_ok()
    };
    assert!(!woken().await, "nothing stored yet");
    let reply = post(&app, &cookie, &format!("{report}/confirm"), &[]).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert!(woken().await, "the confirm wakes the media job");
    let to = location(&reply).to_string();
    let id: i64 = to
        .strip_prefix("/admin/posts/")
        .and_then(|rest| rest.split('/').next())
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("unexpected location {to}"));
    assert_eq!(
        to,
        format!("/admin/posts/{id}/edit?saved=imported&stored=2&missing=0")
    );
    let (status, _, body) = page(&app, &cookie, &to).await;
    assert_eq!(status, 200);
    assert!(body.contains("Imported: 2 images stored."), "{body}");
    let body = unescape(&body);
    assert!(body.contains(r#""src": "/media/"#), "{body}");
    assert_eq!(
        posts::get(&app.db, &admin_reader(), id)
            .await
            .unwrap()
            .status,
        "draft"
    );

    // Confirm again: the same post.
    let again = post(&app, &cookie, &format!("{report}/confirm"), &[]).await;
    assert_eq!(again.0, StatusCode::SEE_OTHER);
    assert_eq!(location(&again), to);
    // The report URL now leads to the post.
    let reply = page(&app, &cookie, &report).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER);
    assert_eq!(location(&reply), format!("/admin/posts/{id}/edit"));
    let list = posts::list_admin(
        &app.db,
        &admin_reader(),
        posts::AdminFilter::All,
        posts::AuthorFilter::Any,
        1,
        20,
    )
    .await
    .unwrap();
    assert_eq!(list.total, 1);
}

#[tokio::test]
async fn an_image_that_failed_its_check_is_offered_for_replacement() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let bundle = zip(&[
        ("post.md", b"![bad](img/bad.png)\n"),
        ("img/bad.png", b"not a png"),
    ]);
    let report = start(&app, &cookie, "bad.zip", &bundle).await;
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(body.contains("Add missing images"), "{body}");
    assert!(body.contains("not usable"), "{body}");

    let reply = upload_to(
        &app,
        &cookie,
        &format!("{report}/files"),
        "bad.png",
        &png(2, 2),
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(!body.contains("Add missing images"), "{body}");
}

#[tokio::test]
async fn the_import_notice_takes_only_small_numbers() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let report = start(&app, &cookie, "n.md", b"# N\n\n![x](x.png)\n").await;
    let reply = post(&app, &cookie, &format!("{report}/confirm"), &[]).await;
    let to = location(&reply).to_string();
    assert!(to.ends_with("?saved=imported&stored=0&missing=1"), "{to}");
    let (_, _, body) = page(&app, &cookie, &to).await;
    assert!(
        body.contains("Imported: 0 images stored, 1 missing."),
        "{body}"
    );
    let base = to.split('?').next().unwrap();
    for query in [
        "?saved=imported&stored=-1&missing=1",
        "?saved=imported&stored=99999999999&missing=1",
        "?saved=imported&stored=%3Cb%3E&missing=1",
        "?saved=imported&stored=1",
    ] {
        let (status, _, body) = page(&app, &cookie, &format!("{base}{query}")).await;
        assert_eq!(status, 200, "{query}");
        assert!(!body.contains("images stored"), "{query}: {body}");
        assert!(!body.contains("<b>"), "{query}");
    }
}

#[tokio::test]
async fn an_html_zip_becomes_an_html_post() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let bundle = zip(&[
        (
            "index.html",
            b"<html><head><title>Map</title></head><body><p>Hi</p></body></html>",
        ),
        ("css/site.css", b"p{}"),
    ]);
    let report = start(&app, &cookie, "map.zip", &bundle).await;
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(body.contains("HTML"), "{body}");
    assert!(body.contains("index.html"));
    let reply = post(&app, &cookie, &format!("{report}/confirm"), &[]).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    let to = location(&reply).to_string();
    assert!(
        to.starts_with("/admin/posts/") && to.ends_with("/html?saved=imported"),
        "{to}"
    );
    let (status, _, body) = page(&app, &cookie, &to).await;
    assert_eq!(status, 200);
    assert!(body.contains("Imported as an HTML post."), "{body}");
}

#[tokio::test]
async fn cancel_deletes_the_session() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let report = start(&app, &cookie, "c.md", b"# C\n").await;
    let reply = post(&app, &cookie, &format!("{report}/cancel"), &[]).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    assert_eq!(location(&reply), "/admin/import?notice=cancelled");
    let (_, _, body) = page(&app, &cookie, location(&reply)).await;
    assert!(body.contains("The import was cancelled"), "{body}");
    let (status, _, _) = page(&app, &cookie, &report).await;
    assert_eq!(status, 404);
    let tmp = data_dir(&app).join("tmp");
    let left: Vec<_> = std::fs::read_dir(&tmp)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("import-"))
        .collect();
    assert!(left.is_empty());
}

#[tokio::test]
async fn unknown_foreign_and_malformed_ids_are_the_import_not_found_page() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let report = start(&app, &cookie, "mine.md", b"# Mine\n").await;
    // Another user.
    let hash = featherpost::security::passwords::hash(PASSWORD.to_string())
        .await
        .unwrap();
    featherpost::repo::users::insert(&app.db.write, "b@example.com", "B", Some(&hash))
        .await
        .unwrap();
    let session = featherpost::services::auth::sign_in(&app.db, "b@example.com", PASSWORD, None)
        .await
        .unwrap();
    let paths = [
        "/admin/import/00000000000000000000000000000000".to_string(),
        "/admin/import/not-an-id".to_string(),
        "/admin/import/ABCDEF00000000000000000000000000".to_string(),
    ];
    for path in &paths {
        let (status, _, body) = page(&app, &cookie, path).await;
        assert_eq!(status, 404, "{path}");
        assert!(
            unescape(&body).contains(r#"href="/admin/import""#),
            "{path} {body}"
        );
        for action in ["entry", "confirm", "cancel"] {
            let reply = post(
                &app,
                &cookie,
                &format!("{path}/{action}"),
                &[("entry", "a.md")],
            )
            .await;
            assert_eq!(reply.0, 404, "{path}/{action}");
        }
        let reply = upload_to(&app, &cookie, &format!("{path}/files"), "a.png", &png(1, 1)).await;
        assert_eq!(reply.0, 404, "{path}/files");
    }
    let other = format!(
        "{}={}; {}={CSRF}",
        session_name(&app),
        session.token,
        csrf_name(&app)
    );
    let (status, _, _) = page(&app, &other, &report).await;
    assert_eq!(status, 404);
    let reply = post(&app, &other, &format!("{report}/confirm"), &[]).await;
    assert_eq!(reply.0, 404);
    let reply = post(&app, &other, &format!("{report}/cancel"), &[]).await;
    assert_eq!(reply.0, 404);
    // Still there for its owner.
    let (status, _, _) = page(&app, &cookie, &report).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn every_write_needs_the_csrf_token() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let report = start(&app, &cookie, "x.md", b"# X\n").await;
    let file = Some(("y.md", b"# Y\n" as &[u8]));
    for path in ["/admin/import".to_string(), format!("{report}/files")] {
        let reply = send_bytes(&app, &path, &cookie, multipart(None, &[], file)).await;
        assert_eq!(reply.0, StatusCode::FORBIDDEN, "{path}");
        let reply = send_bytes(&app, &path, &cookie, multipart(Some("wrong"), &[], file)).await;
        assert_eq!(reply.0, StatusCode::FORBIDDEN, "{path}");
    }
    for action in ["entry", "confirm", "cancel"] {
        let path = format!("{report}/{action}");
        let body = serde_urlencoded::to_string([("entry", "x.md")]).unwrap();
        let reply = post_form_from(&app, HOST, &path, &cookie, &body, &[], None).await;
        assert_eq!(reply.0, StatusCode::FORBIDDEN, "{path}");
    }
    // Nothing changed.
    let (status, _, _) = page(&app, &cookie, &report).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn refused_uploads_are_shown_on_step_one() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (status, _, body) = upload_to(&app, &cookie, "/admin/import", "notes.docx", b"PK").await;
    assert_eq!(status, 422, "{body}");
    assert!(
        body.contains("Choose a .md, .markdown, .html, .htm or .zip file."),
        "{body}"
    );
    assert!(body.contains("Drop files or a whole folder here"));

    let (status, _, body) = upload_to(&app, &cookie, "/admin/import", "", b"").await;
    assert_eq!(status, 422, "{body}");

    let none = zip(&[("a.txt", b"x")]);
    let (status, _, body) = upload_to(&app, &cookie, "/admin/import", "none.zip", &none).await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("holds no Markdown"), "{body}");

    // No session left behind.
    let tmp = data_dir(&app).join("tmp");
    let left = std::fs::read_dir(&tmp)
        .map(|d| {
            d.filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().starts_with("import-"))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(left, 0);
}

#[tokio::test]
async fn several_file_fields_are_refused_not_dropped() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let mut body = multipart(Some(CSRF), &[], Some(("post.md", b"# Hi\n\n![](do.png)\n")));
    // A second `file` field after the first one.
    body.truncate(body.len() - format!("--{BOUNDARY}--\r\n").len());
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"do.png\"\r\nContent-Type: image/png\r\n\r\nPNG\r\n--{BOUNDARY}--\r\n"
        )
        .as_bytes(),
    );
    let (status, _, body) = send_bytes(&app, "/admin/import", &cookie, body).await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("Send one file"), "{body}");
    let tmp = data_dir(&app).join("tmp");
    let left = std::fs::read_dir(&tmp)
        .map(|d| {
            d.filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().starts_with("import-"))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(left, 0);
}

#[tokio::test]
async fn an_upload_over_100_mib_is_refused() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let big = vec![b'a'; usize::try_from(IMPORT_UPLOAD_MAX).unwrap() + 1];
    let (status, _, body) = upload_to(&app, &cookie, "/admin/import", "big.zip", &big).await;
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("The upload is larger than 100 MB."), "{body}");
    let tmp = data_dir(&app).join("tmp");
    let left = std::fs::read_dir(&tmp)
        .map(|d| {
            d.filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().starts_with("import-"))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(left, 0);
}

#[tokio::test]
async fn files_skipped_by_the_browser_are_listed() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let bundle = zip(&[("post.md", b"# Post\n")]);
    let reply = send_bytes(
        &app,
        "/admin/import",
        &cookie,
        multipart(
            Some(CSRF),
            &[("skipped", "video.mov\nslides.pdf")],
            Some(("post.zip", &bundle)),
        ),
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    let (_, _, body) = page(&app, &cookie, location(&reply)).await;
    assert!(body.contains("video.mov"), "{body}");
    assert!(body.contains("slides.pdf"), "{body}");
}

#[tokio::test]
async fn the_posts_list_and_the_html_upload_page_link_to_import() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let (_, _, body) = page(&app, &cookie, "/admin/posts").await;
    let body = unescape(&body);
    assert!(body.contains(r#"href="/admin/import""#), "{body}");
    // One name for every way in (.md, .html, .zip, a folder), the same as
    // the import page's title.
    assert!(body.contains(">Import content</a>"), "{body}");
    let (_, _, body) = page(&app, &cookie, "/admin/posts/html/new").await;
    assert!(
        unescape(&body).contains(r#"href="/admin/import""#),
        "{body}"
    );
}

#[tokio::test]
async fn import_pages_need_a_session() {
    let app = app_with(&[]).await;
    for path in [
        "/admin/import",
        "/admin/import/00000000000000000000000000000000",
    ] {
        let (status, headers, _) = get(&app, HOST, path).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{path}");
        assert!(headers["location"].starts_with("/admin/login"), "{path}");
    }
}

#[tokio::test]
async fn a_full_disk_refuses_import_uploads() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    *app.state.disk_probe.write().unwrap() = Some(featherpost::services::storage::DiskUsage::new(
        100_000_000_000,
        4_000_000_000,
    ));
    let bytes = zip(&[("post.md", b"# Hi\n\ntext")]);
    let (status, _, body) = upload_to(&app, &cookie, "/admin/import", "a.zip", &bytes).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("The disk is almost full (96%)."), "{body}");
    assert!(
        body.contains(r#"<a href="/admin/storage">Open Storage</a>"#),
        "{body}"
    );
    // No import session was opened.
    assert!(!body.contains("/cancel"), "{body}");
}

#[tokio::test]
async fn author_import_skips_html_entries() {
    let app = app_with(&[]).await;
    let cookie = signed_in_as(&app, "author").await;
    let refused = "Authors cannot import HTML posts yet";

    // Step 1 offers an author Markdown only, before anything is sent.
    let body = page(&app, &cookie, "/admin/import").await.2;
    assert!(body.contains("Choose .md &#x2f; .zip files"), "{body}");
    assert!(body.contains("Choose .md files (several, with images)"));
    assert!(body.contains("HTML posts are uploaded by editors and administrators."));
    assert!(body.contains(r#"data-accepted="md markdown zip""#));
    assert!(body.contains(r#"accept=".md,.markdown,.zip""#));
    assert!(body.contains("A .md or .zip file"), "{body}");
    assert!(!body.contains(".html"), "{body}");

    // A single HTML file: refused on step 1.
    let page_html = b"<html><head><title>Map</title></head><body><p>Hi</p></body></html>";
    let reply = upload_to(&app, &cookie, "/admin/import", "map.html", page_html).await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", reply.2);
    assert!(reply.2.contains(refused), "{}", reply.2);
    // A zip with only HTML: refused too.
    let only_html = zip(&[("index.html", page_html.as_slice())]);
    let reply = upload_to(&app, &cookie, "/admin/import", "map.zip", &only_html).await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", reply.2);
    assert!(reply.2.contains(refused), "{}", reply.2);

    // A zip with both: the Markdown entry is chosen, the HTML one reported.
    let mixed = zip(&[
        ("index.html", page_html.as_slice()),
        ("post.md", b"# From Markdown\n\nText.\n"),
    ]);
    let report = start(&app, &cookie, "mixed.zip", &mixed).await;
    let (_, _, body) = page(&app, &cookie, &report).await;
    assert!(body.contains("From Markdown"), "{body}");
    assert!(body.contains(refused), "{body}");
    // Choosing the HTML entry is refused and changes nothing.
    let reply = post(
        &app,
        &cookie,
        &format!("{report}/entry"),
        &[("entry", "index.html")],
    )
    .await;
    assert_eq!(reply.0, StatusCode::UNPROCESSABLE_ENTITY, "{}", reply.2);
    assert!(reply.2.contains(refused), "{}", reply.2);
    let reply = post(&app, &cookie, &format!("{report}/confirm"), &[]).await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);
    let to = location(&reply).to_string();
    assert!(to.contains("/edit?saved=imported"), "{to}");
    let author = featherpost::repo::users::find_by_username(&app.db.read, "author@example.com")
        .await
        .unwrap()
        .unwrap();
    let page = posts::list_admin(
        &app.db,
        &author,
        posts::AdminFilter::All,
        posts::AuthorFilter::Any,
        1,
        50,
    )
    .await
    .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].kind, "text");
    assert_eq!(page.items[0].title, "From Markdown");
}
