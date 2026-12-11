//! The background media job: WebP variants, cleaning of files stored
//! before metadata removal, the attempts cap, and the variant files on
//! `/media/…` and on purge. Driven through `run_once`, one row at a time.

mod common;

use std::path::PathBuf;

use axum::http::StatusCode;
use common::*;
use featherpost::jobs::media_variants::run_once;
use featherpost::repo;
use featherpost::services::posts::{self, Draft};
use featherpost::services::variants::DecodeBudget;
use image::ImageEncoder;
use sha2::Digest;

const IMMUTABLE: &str = "public, max-age=31536000, immutable";

fn media_dir(app: &TestApp) -> PathBuf {
    data_dir(app).join("media")
}

/// A plain `w` × `h` JPEG.
fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
}

/// A little-endian Exif block: orientation, a description and a GPS IFD.
fn gps_exif(orientation: u16) -> Vec<u8> {
    let description = b"SECRET 48.8584N 2.2945E\0";
    let mut t = b"II*\0".to_vec();
    t.extend_from_slice(&8u32.to_le_bytes());
    // IFD0 at 8: three entries, ends at 8 + 2 + 36 + 4 = 50.
    let entry = |t: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: [u8; 4]| {
        t.extend_from_slice(&tag.to_le_bytes());
        t.extend_from_slice(&kind.to_le_bytes());
        t.extend_from_slice(&count.to_le_bytes());
        t.extend_from_slice(&value);
    };
    t.extend_from_slice(&3u16.to_le_bytes());
    entry(
        &mut t,
        0x010E,
        2,
        description.len() as u32,
        68u32.to_le_bytes(),
    );
    let o = orientation.to_le_bytes();
    entry(&mut t, 0x0112, 3, 1, [o[0], o[1], 0, 0]);
    entry(&mut t, 0x8825, 4, 1, 50u32.to_le_bytes());
    t.extend_from_slice(&0u32.to_le_bytes());
    // GPS IFD at 50: one entry, ends at 50 + 2 + 12 + 4 = 68.
    t.extend_from_slice(&1u16.to_le_bytes());
    entry(&mut t, 0x0001, 2, 2, *b"N\0\0\0");
    t.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(t.len(), 68);
    t.extend_from_slice(description);
    let mut data = b"Exif\0\0".to_vec();
    data.extend(t);
    data
}

/// `jpeg` with an APP1 segment holding `exif` right after SOI.
fn with_app1(jpeg: &[u8], exif: &[u8]) -> Vec<u8> {
    let mut out = jpeg[..2].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(exif);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn sha_hex(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Write `bytes` into the media store and add its row as an upload
/// (`clean`) or as a row from before metadata removal would be; returns
/// the row ID and the stored path.
async fn store(
    app: &TestApp,
    bytes: &[u8],
    ext: &str,
    mime: &str,
    (width, height): (i64, i64),
    clean: bool,
) -> (i64, String) {
    let sha = sha_hex(bytes);
    let path = format!("{}/{sha}.{ext}", &sha[..2]);
    let file = media_dir(app).join(&path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, bytes).unwrap();
    let mut conn = app.db.write.acquire().await.unwrap();
    let id = repo::media::insert_or_get(
        &mut conn,
        &repo::media::NewMedia {
            sha256: &sha,
            path: &path,
            mime,
            size_bytes: bytes.len() as i64,
            width,
            height,
            original_name: &format!("upload.{ext}"),
            uploaded_by: None,
            clean,
        },
    )
    .await
    .unwrap();
    (id, path)
}

async fn work(app: &TestApp) -> bool {
    run_once(
        &app.db,
        &media_dir(app),
        DecodeBudget::default(),
        app.state.pages.as_ref(),
    )
    .await
}

type Row = (Option<String>, Option<String>, i64, i64, i64, i64, i64);

/// `(variants, variant_error, variant_attempts, clean, width, height, size_bytes)`.
async fn row(app: &TestApp, id: i64) -> Row {
    sqlx::query_as(
        "SELECT variants, variant_error, variant_attempts, clean, width, height, size_bytes \
         FROM media WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&app.db.read)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_large_jpeg_gets_three_served_variants() {
    let app = split_app().await;
    let bytes = jpeg(3000, 2000);
    let (id, path) = store(&app, &bytes, "jpg", "image/jpeg", (3000, 2000), true).await;
    assert!(work(&app).await);

    let stem = path.strip_suffix(".jpg").unwrap();
    let mut expected = Vec::new();
    for (w, h) in [(640, 427), (1280, 853), (1920, 1280)] {
        let file = media_dir(&app).join(format!("{stem}-{w}.webp"));
        let on_disk = std::fs::read(&file).unwrap();
        let img = image::load_from_memory_with_format(&on_disk, image::ImageFormat::WebP).unwrap();
        assert_eq!((img.width(), img.height()), (w, h));
        expected.push(serde_json::json!({"w": w, "h": h, "bytes": on_disk.len()}));
    }
    let (variants, error, attempts, clean, ..) = row(&app, id).await;
    let variants: serde_json::Value = serde_json::from_str(&variants.unwrap()).unwrap();
    assert_eq!(variants, serde_json::Value::Array(expected));
    assert_eq!((error, attempts, clean), (None, 1, 1));
    // Nothing left to do; no temporary folder left behind.
    assert!(!work(&app).await);
    let leftovers: Vec<_> = std::fs::read_dir(media_dir(&app))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let url = format!("/media/{stem}-640.webp");
    let (status, headers, body) = get_raw(&app, "blog.example.com", &url).await;
    assert_eq!(status, StatusCode::OK, "{url}");
    assert_eq!(headers["content-type"], "image/webp");
    assert_eq!(headers["cache-control"], IMMUTABLE);
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(body.len() as u64, variants[0]["bytes"].as_u64().unwrap());
    for bad in [
        format!("/media/{stem}-641.webp"),
        format!("/media/{stem}-640.png"),
        format!("/media/{stem}-640.jpg"),
        format!("/media/{stem}-0640.webp"),
    ] {
        // The file exists under the odd names too: only the name decides.
        let name = bad.strip_prefix("/media/").unwrap();
        std::fs::write(media_dir(&app).join(name), b"x").unwrap();
        let (status, headers, _) = get(&app, "blog.example.com", &bad).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad}");
        assert_eq!(headers["cache-control"], "no-store", "{bad}");
    }
}

#[tokio::test]
async fn processing_clears_the_page_cache() {
    let app = app_with(&[]).await;
    let before = app.state.pages.generation();
    store(
        &app,
        &jpeg(1000, 600),
        "jpg",
        "image/jpeg",
        (1000, 600),
        true,
    )
    .await;
    assert!(work(&app).await);
    assert!(app.state.pages.generation() > before, "cache cleared");
}

#[tokio::test]
async fn an_old_file_is_cleaned_in_place_and_its_size_turned() {
    let app = app_with(&[]).await;
    let original = with_app1(&jpeg(400, 300), &gps_exif(6));
    // As 0009 stored it: the bytes as uploaded, the size from the header.
    let (id, path) = store(&app, &original, "jpg", "image/jpeg", (400, 300), false).await;
    assert!(work(&app).await);

    let on_disk = std::fs::read(media_dir(&app).join(&path)).unwrap();
    assert!(!on_disk.windows(6).any(|w| w == b"SECRET"), "metadata left");
    assert!(
        on_disk.windows(6).any(|w| w == b"Exif\0\0"),
        "orientation kept"
    );
    assert!(on_disk.len() < original.len());
    let img = image::load_from_memory_with_format(&on_disk, image::ImageFormat::Jpeg).unwrap();
    assert_eq!((img.width(), img.height()), (400, 300));
    let (variants, error, attempts, clean, width, height, size) = row(&app, id).await;
    assert_eq!((clean, width, height), (1, 300, 400), "displayed size");
    assert_eq!(size, on_disk.len() as i64);
    // 300 px wide as shown: no variants.
    assert_eq!(variants.as_deref(), Some("[]"));
    assert_eq!(error.as_deref(), Some("small"));
    assert_eq!(attempts, 1);
    assert!(!work(&app).await);
}

#[tokio::test]
async fn a_corrupt_file_is_marked_and_not_picked_again() {
    let app = app_with(&[]).await;
    // A real header (SOF says 1600 × 1200) but no picture data at all.
    let full = jpeg(1600, 1200);
    let sos = full.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let mut cut = full[..sos].to_vec();
    cut.extend_from_slice(&[0xFF, 0xD9]);
    let (id, _) = store(&app, &cut, "jpg", "image/jpeg", (1600, 1200), true).await;
    // A healthy row after it is still processed.
    let (next, _) = store(&app, &png(300, 200), "png", "image/png", (300, 200), true).await;

    assert!(work(&app).await);
    let (variants, error, attempts, ..) = row(&app, id).await;
    assert_eq!(variants.as_deref(), Some("[]"));
    assert_eq!(error.as_deref(), Some("decode"));
    assert_eq!(attempts, 1);

    assert!(work(&app).await);
    assert_eq!(row(&app, next).await.1.as_deref(), Some("small"));
    assert!(!work(&app).await);
    assert_eq!(row(&app, id).await.2, 1, "not tried again");
}

#[tokio::test]
async fn an_interrupted_row_is_retried_up_to_three_attempts() {
    let app = app_with(&[]).await;
    // The file is gone: every attempt fails, and is counted.
    let (gone, path) = store(&app, &jpeg(800, 600), "jpg", "image/jpeg", (800, 600), true).await;
    std::fs::remove_file(media_dir(&app).join(&path)).unwrap();
    for attempt in 1..=3 {
        assert!(work(&app).await, "attempt {attempt}");
        let (variants, _, attempts, ..) = row(&app, gone).await;
        assert_eq!((variants, attempts), (None, attempt));
    }
    assert!(!work(&app).await, "skipped after three attempts");
    let (variants, error, attempts, ..) = row(&app, gone).await;
    assert_eq!(
        (variants.as_deref(), error.as_deref(), attempts),
        (Some("[]"), Some("failed"), 3),
        "finished as failed"
    );

    // A row two crashed runs left behind gets its third and last attempt.
    let (crashed, _) = store(&app, &png(300, 200), "png", "image/png", (300, 200), true).await;
    sqlx::query("UPDATE media SET variant_attempts = 2 WHERE id = ?")
        .bind(crashed)
        .execute(&app.db.write)
        .await
        .unwrap();
    assert!(work(&app).await);
    let (variants, error, attempts, ..) = row(&app, crashed).await;
    assert_eq!(
        (variants.as_deref(), error.as_deref(), attempts),
        (Some("[]"), Some("small"), 3)
    );
    assert!(!work(&app).await);
}

#[tokio::test]
async fn purging_the_last_post_removes_the_original_and_its_variants() {
    let app = app_with(&[]).await;
    let (_, path) = store(
        &app,
        &jpeg(1400, 700),
        "jpg",
        "image/jpeg",
        (1400, 700),
        true,
    )
    .await;
    assert!(work(&app).await);
    let stem = path.strip_suffix(".jpg").unwrap().to_string();
    let files = [
        path.clone(),
        format!("{stem}-640.webp"),
        format!("{stem}-1280.webp"),
    ];
    for file in &files {
        assert!(media_dir(&app).join(file).is_file(), "{file}");
    }

    featherpost::services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    let user = repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "image", "attrs": {"src": format!("/media/{path}"), "alt": ""}}
    ]})
    .to_string();
    let id = posts::create_with(
        &app.db,
        &user,
        &Draft {
            title: "Wide",
            summary: "",
            slug: None,
            content_json: &content,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap();
    posts::trash(&app.db, &user, id).await.unwrap();
    posts::purge(
        &app.db,
        &data_dir(&app).join("pages"),
        &media_dir(&app),
        &user,
        id,
    )
    .await
    .unwrap();
    for file in &files {
        assert!(!media_dir(&app).join(file).exists(), "{file} left");
    }
}

#[tokio::test]
async fn rows_from_before_0010_read_back_unprocessed_and_unclean() {
    let app = app_with(&[]).await;
    let sha = "ab".repeat(32);
    // The columns 0009 knew, nothing else.
    sqlx::query(
        "INSERT INTO media (sha256, path, mime, size_bytes, width, height, original_name) \
         VALUES (?, ?, 'image/png', 10, 3, 2, 'a.png')",
    )
    .bind(&sha)
    .bind(format!("ab/{sha}.png"))
    .execute(&app.db.write)
    .await
    .unwrap();
    let (variants, error, attempts, clean): (Option<String>, Option<String>, i64, i64) =
        sqlx::query_as("SELECT variants, variant_error, variant_attempts, clean FROM media")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!((variants, error, attempts, clean), (None, None, 0, 0));
    let cover: Option<i64> = sqlx::query_scalar("SELECT cover_media_id FROM posts LIMIT 1")
        .fetch_optional(&app.db.read)
        .await
        .unwrap()
        .flatten();
    assert_eq!(cover, None);
}

#[tokio::test]
async fn an_old_file_that_cannot_be_cleaned_is_kept_and_marked() {
    let app = app_with(&[]).await;
    // A valid header, then an APP1 segment longer than the file.
    let mut bytes = jpeg(300, 200);
    bytes.truncate(bytes.len() - 2);
    bytes.extend_from_slice(&[0xFF, 0xE1, 0xFF, 0xFF, b'E', b'x']);
    let (id, path) = store(&app, &bytes, "jpg", "image/jpeg", (300, 200), false).await;
    for attempt in 1..=3 {
        assert!(work(&app).await, "attempt {attempt}");
        let (variants, error, attempts, clean, ..) = row(&app, id).await;
        assert_eq!(
            (variants.as_deref(), error.as_deref(), attempts, clean),
            (Some("[]"), Some("small"), attempt, 0)
        );
    }
    assert!(!work(&app).await);
    let (variants, error, attempts, clean, ..) = row(&app, id).await;
    assert_eq!(
        (variants.as_deref(), error.as_deref(), attempts, clean),
        (Some("[]"), Some("clean"), 3, 0),
        "metadata could not be removed"
    );
    // Still served as it was; nothing left to do.
    assert_eq!(std::fs::read(media_dir(&app).join(&path)).unwrap(), bytes);
    assert!(!work(&app).await);
    assert_eq!(row(&app, id).await.1.as_deref(), Some("clean"));
}

#[tokio::test]
async fn an_old_file_that_cannot_be_cleaned_still_gets_its_displayed_size() {
    let app = app_with(&[]).await;
    // Turned (orientation 6), and cut before its end marker: the cleaner
    // refuses it, the header still says 400 × 300.
    let whole = with_app1(&jpeg(400, 300), &gps_exif(6));
    let cut = &whole[..whole.len() - 2];
    let (id, _) = store(&app, cut, "jpg", "image/jpeg", (400, 300), false).await;
    while work(&app).await {}
    let (variants, error, attempts, clean, width, height, _) = row(&app, id).await;
    assert_eq!((clean, width, height), (0, 300, 400), "displayed size");
    assert!(variants.is_some());
    assert_eq!(error.as_deref(), Some("clean"));
    assert_eq!(attempts, 3);
}

#[tokio::test]
async fn an_old_row_whose_file_is_gone_ends_as_failed() {
    let app = app_with(&[]).await;
    let (id, path) = store(
        &app,
        &jpeg(800, 600),
        "jpg",
        "image/jpeg",
        (800, 600),
        false,
    )
    .await;
    std::fs::remove_file(media_dir(&app).join(&path)).unwrap();
    while work(&app).await {}
    let (variants, error, attempts, clean, ..) = row(&app, id).await;
    assert_eq!(
        (variants.as_deref(), error.as_deref(), attempts, clean),
        (Some("[]"), Some("failed"), 3, 0)
    );
    // Closed: not changed again.
    assert_eq!(
        featherpost::repo::media::finish_exhausted(&app.db.write)
            .await
            .unwrap(),
        0
    );
}
