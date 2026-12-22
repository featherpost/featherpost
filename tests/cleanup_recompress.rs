//! The cleanup tool "Recompress large originals": what it lists (from each
//! file's header), what a run makes of a file (smaller, same hash and
//! path, variants kept), and that a file is always the old one or the new
//! one: a write failure or a restart never leaves half a file.

mod common;

use std::path::PathBuf;

use common::*;
use featherpost::repo;
use featherpost::services::cleanup::{self, Outcome, Tool};
use featherpost::services::users::User;
use image::ImageEncoder;
use sha2::Digest;

const HOST: &str = "localhost";
const VI: &[(&str, &[u8])] = &[("accept-language", b"vi")];
const MIB: u64 = 1024 * 1024;

async fn admin(app: &TestApp) -> User {
    signed_in(app).await;
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

fn media_dir(app: &TestApp) -> PathBuf {
    data_dir(app).join("media")
}

fn sha_hex(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A tiny pseudo-random generator (the same picture every run).
struct Noise(u32);

impl Noise {
    fn next(&mut self) -> u8 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 24) as u8
    }
}

/// A `w` × `h` RGB picture: a smooth gradient with noise of `amount`.
fn picture(w: u32, h: u32, amount: u8, seed: u32) -> image::RgbImage {
    let mut noise = Noise(seed);
    image::RgbImage::from_fn(w, h, |x, y| {
        let mut n = || noise.next() % amount.max(1);
        image::Rgb([
            ((x * 255 / w) as u8).wrapping_add(n()),
            ((y * 255 / h) as u8).wrapping_add(n()),
            (((x + y) / 16) as u8).wrapping_add(n()),
        ])
    })
}

fn jpeg_of(img: &image::RgbImage, quality: u8) -> Vec<u8> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

fn png_of(img: &image::RgbImage) -> Vec<u8> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::NoFilter)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

/// A 4000 × 3000 JPEG of more than 2 MiB.
fn big_jpeg(seed: u32) -> Vec<u8> {
    let bytes = jpeg_of(&picture(4000, 3000, 24, seed), 92);
    assert!(bytes.len() as u64 > 2 * MIB, "{} bytes", bytes.len());
    bytes
}

/// Store `bytes` as an upload would (file named by its hash, a clean
/// row) with a 640 px variant file; returns the row ID and stored path.
async fn store(
    app: &TestApp,
    bytes: &[u8],
    ext: &str,
    mime: &str,
    (w, h): (i64, i64),
) -> (i64, String) {
    let sha = sha_hex(bytes);
    let path = format!("{}/{sha}.{ext}", &sha[..2]);
    let file = media_dir(app).join(&path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, bytes).unwrap();
    std::fs::write(variant_file(app, &path), b"variant bytes").unwrap();
    let mut conn = app.db.write.acquire().await.unwrap();
    let id = repo::media::insert_or_get(
        &mut conn,
        &repo::media::NewMedia {
            sha256: &sha,
            path: &path,
            mime,
            size_bytes: bytes.len() as i64,
            width: w,
            height: h,
            original_name: &format!("photo.{ext}"),
            uploaded_by: None,
            clean: true,
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE media SET variants = '[{\"w\":640,\"h\":480,\"bytes\":13}]' WHERE id = ?")
        .bind(id)
        .execute(&mut *conn)
        .await
        .unwrap();
    (id, path)
}

fn variant_file(app: &TestApp, path: &str) -> PathBuf {
    let (stem, _) = path.rsplit_once('.').unwrap();
    media_dir(app).join(format!("{stem}-640.webp"))
}

type Row = (String, String, i64, i64, i64, Option<String>, i64);

/// `(sha256, path, size_bytes, width, height, recompressed_at, clean)`.
async fn row(app: &TestApp, id: i64) -> Row {
    sqlx::query_as(
        "SELECT sha256, path, size_bytes, width, height, recompressed_at, clean \
         FROM media WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&app.db.read)
    .await
    .unwrap()
}

/// Start a run on `ids` and work it through; `(status, done, skipped,
/// freed, error)`.
async fn run(app: &TestApp, ids: &[i64]) -> (String, i64, i64, i64, Option<String>) {
    let keys = ids.iter().map(i64::to_string).collect();
    let id = cleanup::start(&app.state, &admin(app).await, Tool::Recompress, keys)
        .await
        .unwrap();
    featherpost::jobs::cleanup::run_pending(&app.state)
        .await
        .unwrap();
    run_row(app, id).await
}

async fn run_row(app: &TestApp, id: i64) -> (String, i64, i64, i64, Option<String>) {
    sqlx::query_as(
        "SELECT status, done, skipped, freed_bytes, error FROM cleanup_runs WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&app.db.read)
    .await
    .unwrap()
}

fn temp_files(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp-"))
        .collect()
}

#[tokio::test]
async fn a_wide_jpeg_is_scaled_to_2560_keeping_its_hash_path_and_variants() {
    let app = app_with(&[]).await;
    let original = big_jpeg(1);
    let (id, path) = store(&app, &original, "jpg", "image/jpeg", (4000, 3000)).await;
    let before = row(&app, id).await;

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Recompress)
        .await
        .unwrap();
    assert_eq!(preview.items.len(), 1);
    let item = &preview.items[0];
    assert_eq!(item.key, id.to_string());
    assert!(item.tickable && item.ticked);
    let resize = item.resize.unwrap();
    assert_eq!((resize.w, resize.h, resize.to_w), (4000, 3000, Some(2560)));
    assert_eq!(resize.size, original.len() as u64);
    let after = featherpost::services::cleanup::recompress::estimate_after(
        "image/jpeg",
        4000,
        3000,
        original.len() as u64,
    );
    assert_eq!(resize.after, Some(after));
    assert_eq!(item.bytes, original.len() as u64 - after);
    let estimate = cleanup::estimate(&app.state, Tool::Recompress)
        .await
        .unwrap();
    assert_eq!(estimate, item.bytes);

    let (status, done, skipped, freed, error) = run(&app, &[id]).await;
    assert_eq!(
        (status.as_str(), done, skipped),
        ("done", 1, 0),
        "{error:?}"
    );

    let file = media_dir(&app).join(&path);
    let stored = std::fs::read(&file).unwrap();
    assert!(stored.len() < original.len());
    assert_eq!(freed, (original.len() - stored.len()) as i64);
    let img = image::load_from_memory_with_format(&stored, image::ImageFormat::Jpeg).unwrap();
    assert_eq!((img.width(), img.height()), (2560, 1920));
    let after = row(&app, id).await;
    assert_eq!(after.0, before.0, "same sha256");
    assert_eq!(after.1, path, "same path");
    assert_eq!(
        (after.2, after.3, after.4),
        (stored.len() as i64, 2560, 1920)
    );
    assert!(after.5.is_some(), "recompressed_at set");
    assert_eq!(after.6, 1);
    assert_eq!(
        std::fs::read(variant_file(&app, &path)).unwrap(),
        b"variant bytes"
    );
    assert!(temp_files(file.parent().unwrap()).is_empty());

    // One audit entry for the image (bytes before and after), one for the run.
    let (detail,): (String,) = sqlx::query_as(
        "SELECT detail FROM audit_log WHERE action = 'media.recompress' AND target = ?",
    )
    .bind(format!("media:{id}"))
    .fetch_one(&app.db.read)
    .await
    .unwrap();
    let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(detail["bytes_before"], original.len() as u64);
    assert_eq!(detail["bytes_after"], stored.len() as u64);
    let runs: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'storage.recompress'")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!(runs, 1);

    // Done once: not offered again.
    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Recompress)
        .await
        .unwrap();
    assert!(preview.items.is_empty());

    // Uploading the original again finds this row and keeps the new file.
    let cookie = signed_in(&app).await;
    let (status, _, body) = post_multipart(
        &app,
        HOST,
        "/admin/media",
        &cookie,
        Some(CSRF),
        "photo.jpg",
        &original,
    )
    .await;
    assert!(
        status.is_success() || status.is_redirection(),
        "{status} {body}"
    );
    let rows: Vec<i64> = sqlx::query_scalar("SELECT id FROM media")
        .fetch_all(&app.db.read)
        .await
        .unwrap();
    assert_eq!(rows, [id]);
    assert_eq!(std::fs::read(&file).unwrap(), stored);
}

#[tokio::test]
async fn a_narrow_heavy_png_keeps_its_size_and_is_kept_when_not_smaller() {
    let app = app_with(&[]).await;
    // Compressible: the best compression makes it smaller.
    let soft = png_of(&picture(1200, 1000, 4, 2));
    assert!(soft.len() as u64 > 2 * MIB, "{} bytes", soft.len());
    let (soft_id, soft_path) = store(&app, &soft, "png", "image/png", (1200, 1000)).await;
    // Pure noise: nothing to gain, the file stays as it is.
    let mut noise = Noise(3);
    let rough = image::RgbImage::from_fn(1200, 1000, |_, _| {
        image::Rgb([noise.next(), noise.next(), noise.next()])
    });
    let rough = png_of(&rough);
    assert!(rough.len() as u64 > 2 * MIB);
    let (rough_id, rough_path) = store(&app, &rough, "png", "image/png", (1200, 1000)).await;

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Recompress)
        .await
        .unwrap();
    assert_eq!(preview.items.len(), 2);
    for item in &preview.items {
        let resize = item.resize.unwrap();
        assert_eq!((resize.w, resize.to_w), (1200, None), "keeps its size");
        // × 0.8 for a PNG.
        assert_eq!(
            resize.after,
            Some((resize.size as f64 * 0.8).round() as u64)
        );
    }
    let (_, _, body) = get_signed_in(&app, HOST, "/admin/storage/recompress", VI).await;
    assert!(body.contains("1200 × 1000 · giữ kích thước"), "{body}");
    // The summary: how many, what they take now and after, what is freed.
    for label in ["Ảnh sẽ nén", "Hiện chiếm", "Sau khi nén", "Giải phóng"] {
        assert!(body.contains(label), "{label}: {body}");
    }
    assert!(body.contains("Chọn tất cả (2)"), "{body}");
    assert!(body.contains("data-select-all"), "{body}");
    // The script keeps the confirm button's number in step with the ticks.
    assert!(body.contains(r#"data-count-label="Nén {n} ảnh""#), "{body}");
    assert!(
        body.contains("Lớn nhất trước · danh sách tính lúc <time datetime=\""),
        "{body}"
    );
    assert!(body.contains(r#"data-format="time""#), "{body}");

    let (status, done, skipped, _, error) = run(&app, &[soft_id, rough_id]).await;
    assert_eq!(
        (status.as_str(), done, skipped),
        ("done", 1, 1),
        "{error:?}"
    );
    let soft_now = std::fs::read(media_dir(&app).join(&soft_path)).unwrap();
    assert!(soft_now.len() < soft.len());
    let img = image::load_from_memory_with_format(&soft_now, image::ImageFormat::Png).unwrap();
    assert_eq!((img.width(), img.height()), (1200, 1000));
    assert_eq!(row(&app, soft_id).await.2, soft_now.len() as i64);
    // Skipped: byte for byte the same, the row untouched.
    assert_eq!(
        std::fs::read(media_dir(&app).join(&rough_path)).unwrap(),
        rough
    );
    let rough_row = row(&app, rough_id).await;
    assert_eq!(rough_row.2, rough.len() as i64);
    assert!(rough_row.5.is_none());
}

/// A WebP header with the VP8X animation flag (nothing else is read).
fn animated_webp(w: u32, h: u32) -> Vec<u8> {
    let mut b = b"RIFF\x1a\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x02\x00\x00\x00".to_vec();
    b.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
    b.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
    b
}

#[tokio::test]
async fn animated_images_are_not_listed_and_a_forged_one_is_skipped() {
    let app = app_with(&[]).await;
    let webp = animated_webp(3000, 2000);
    let (webp_id, webp_path) = store(&app, &webp, "webp", "image/webp", (3000, 2000)).await;
    // A GIF is never a candidate.
    let mut gif = Vec::new();
    {
        let frame = || {
            image::Frame::new(image::RgbaImage::from_pixel(
                3000,
                10,
                image::Rgba([1, 2, 3, 255]),
            ))
        };
        let mut enc = image::codecs::gif::GifEncoder::new(&mut gif);
        enc.encode_frames([frame(), frame()]).unwrap();
    }
    let (gif_id, _) = store(&app, &gif, "gif", "image/gif", (3000, 10)).await;

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Recompress)
        .await
        .unwrap();
    assert!(preview.items.is_empty(), "{:?}", preview.items);

    let (status, done, skipped, _, _) = run(&app, &[webp_id, gif_id]).await;
    assert_eq!((status.as_str(), done, skipped), ("done", 0, 2));
    assert_eq!(
        std::fs::read(media_dir(&app).join(&webp_path)).unwrap(),
        webp
    );
}

#[tokio::test]
async fn an_image_over_the_decode_budget_is_listed_untickable_and_a_forged_post_skips_it() {
    // 64 MiB: a 4000 × 3000 RGB picture needs about 74 MB to recompress.
    let app = app_with(&[("MEDIA_DECODE_BUDGET_MIB", "64")]).await;
    let flat = jpeg_of(&picture(4000, 3000, 1, 4), 80);
    let (id, path) = store(&app, &flat, "jpg", "image/jpeg", (4000, 3000)).await;

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Recompress)
        .await
        .unwrap();
    assert_eq!(preview.items.len(), 1);
    let item = &preview.items[0];
    assert!(!item.tickable && !item.ticked);
    assert_eq!(item.note.as_deref(), Some("storage.recompress_too_large"));
    assert_eq!(item.bytes, 0, "frees nothing");

    let (_, _, body) = get_signed_in(&app, HOST, "/admin/storage/recompress", VI).await;
    assert!(body.contains("bỏ qua: quá lớn để giải mã"), "{body}");
    assert!(
        !body.contains(&format!("name=\"item\" value=\"{id}\"")),
        "not posted: {body}"
    );

    // Posted anyway: the run checks again and skips it.
    let cookie = signed_in(&app).await;
    let (status, _, body) = post_form_from(
        &app,
        HOST,
        "/admin/storage/recompress",
        &cookie,
        &format!("_csrf={CSRF}&item={id}"),
        &[],
        None,
    )
    .await;
    assert_eq!(status, 303, "{body}");
    featherpost::jobs::cleanup::run_pending(&app.state)
        .await
        .unwrap();
    let (status, done, skipped, freed, _): (String, i64, i64, i64, Option<String>) =
        sqlx::query_as("SELECT status, done, skipped, freed_bytes, error FROM cleanup_runs")
            .fetch_one(&app.db.read)
            .await
            .unwrap();
    assert_eq!((status.as_str(), done, skipped, freed), ("done", 0, 1, 0));
    assert_eq!(std::fs::read(media_dir(&app).join(&path)).unwrap(), flat);
}

#[cfg(unix)]
#[tokio::test]
async fn a_write_failure_fails_the_run_and_keeps_the_original() {
    use std::os::unix::fs::PermissionsExt;
    let app = app_with(&[]).await;
    let original = big_jpeg(5);
    let (id, path) = store(&app, &original, "jpg", "image/jpeg", (4000, 3000)).await;
    let file = media_dir(&app).join(&path);
    let dir = file.parent().unwrap().to_path_buf();
    // No room for the temporary file: the folder takes no new file.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::File::create(dir.join("probe")).is_ok() {
        // Running as root: permissions do not stop a write.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped: the folder stays writable for this user");
        return;
    }

    let (status, done, skipped, _, error) = run(&app, &[id]).await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!((status.as_str(), done, skipped), ("failed", 0, 0));
    let error = error.unwrap();
    assert!(error.contains("disk full"), "{error}");
    assert_eq!(std::fs::read(&file).unwrap(), original, "original intact");
    assert!(temp_files(&dir).is_empty(), "{:?}", temp_files(&dir));
    let row = row(&app, id).await;
    assert_eq!((row.2, row.3, row.4), (original.len() as i64, 4000, 3000));
    assert!(row.5.is_none());
    // The tools are free again.
    assert!(cleanup::current(&app.db).await.unwrap().unwrap().status == "failed");
}

#[tokio::test]
async fn a_restart_mid_run_leaves_each_file_whole_and_matching_its_row() {
    let app = app_with(&[]).await;
    let first = big_jpeg(6);
    let second = big_jpeg(7);
    let (a, a_path) = store(&app, &first, "jpg", "image/jpeg", (4000, 3000)).await;
    let (b, b_path) = store(&app, &second, "jpg", "image/jpeg", (4000, 3000)).await;
    let run_id = cleanup::start(
        &app.state,
        &admin(&app).await,
        Tool::Recompress,
        vec![a.to_string(), b.to_string()],
    )
    .await
    .unwrap();
    // The runner does the first image, then the app stops.
    let mut claimed = cleanup::claim(&app.db).await.unwrap().unwrap();
    let outcome = cleanup::run_one(&app.state, Tool::Recompress, &a.to_string(), None)
        .await
        .unwrap();
    assert!(matches!(outcome, Outcome::Done { .. }));
    claimed.record(outcome);
    cleanup::save_progress(&app.db, &claimed).await.unwrap();

    let app = restart(app).await;
    let (status, done, skipped, _, _) = run_row(&app, run_id).await;
    assert_eq!((status.as_str(), done, skipped), ("interrupted", 1, 0));

    for (id, path, original, done) in [(a, &a_path, &first, true), (b, &b_path, &second, false)] {
        let file = media_dir(&app).join(path);
        let bytes = std::fs::read(&file).unwrap();
        if done {
            assert!(bytes.len() < original.len());
        } else {
            assert_eq!(&bytes, original);
        }
        let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).unwrap();
        let row = row(&app, id).await;
        assert_eq!(
            (row.2, row.3, row.4),
            (
                bytes.len() as i64,
                i64::from(img.width()),
                i64::from(img.height())
            ),
            "media {id}"
        );
        assert!(temp_files(file.parent().unwrap()).is_empty());
    }
    // The next preview offers the image not done yet.
    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Recompress)
        .await
        .unwrap();
    let keys: Vec<&str> = preview.items.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(keys, [b.to_string().as_str()]);
}

#[tokio::test]
async fn the_preview_page_shows_the_warning_and_the_sizes() {
    let app = app_with(&[]).await;
    let original = big_jpeg(8);
    store(&app, &original, "jpg", "image/jpeg", (4000, 3000)).await;
    let (status, _, body) = get_signed_in(&app, HOST, "/admin/storage/recompress", VI).await;
    assert_eq!(status, 200);
    assert!(body.contains("Không lấy lại được ảnh gốc."), "{body}");
    assert!(body.contains("JPEG chất lượng 85, PNG nén lại"), "{body}");
    assert!(body.contains("4000 × 3000 → 2560 px"), "{body}");
    assert!(body.contains("→ ≈ "), "{body}");
    assert!(body.contains("Nén 1 ảnh"), "{body}");
    assert!(!body.contains("style="));

    let (_, _, body) = get_signed_in(&app, HOST, "/admin/storage/recompress", &[]).await;
    assert!(
        body.contains("The originals cannot be recovered."),
        "{body}"
    );

    // Listed on the Storage page with its estimate.
    let (_, _, body) = get_signed_in(&app, HOST, "/admin/storage", VI).await;
    assert!(
        body.contains("href=\"/admin/storage/recompress\""),
        "{body}"
    );
}

#[tokio::test]
async fn an_image_recompressed_before_is_skipped_when_posted_again() {
    let app = app_with(&[]).await;
    // Recompressed once and still over 2 MiB by its header.
    let (id, path) = store(&app, &big_jpeg(9), "jpg", "image/jpeg", (4000, 3000)).await;
    sqlx::query("UPDATE media SET recompressed_at = '2026-12-01T00:00:00Z' WHERE id = ?")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    let file = media_dir(&app).join(&path);
    let once = std::fs::read(&file).unwrap();
    let row_once = row(&app, id).await;
    assert!(
        cleanup::preview(&app.state, &admin_reader(), Tool::Recompress)
            .await
            .unwrap()
            .items
            .is_empty()
    );

    // A stale tab confirmed again, or a forged post: never encoded twice.
    let (status, done, skipped, freed, _) = run(&app, &[id]).await;
    assert_eq!((status.as_str(), done, skipped, freed), ("done", 0, 1, 0));
    assert_eq!(std::fs::read(&file).unwrap(), once);
    assert_eq!(row(&app, id).await, row_once);
}

#[tokio::test]
async fn an_image_the_media_job_has_not_cleaned_is_left_alone() {
    let app = app_with(&[]).await;
    let original = big_jpeg(10);
    let (id, path) = store(&app, &original, "jpg", "image/jpeg", (4000, 3000)).await;
    sqlx::query("UPDATE media SET clean = 0 WHERE id = ?")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Recompress)
        .await
        .unwrap();
    assert!(preview.items.is_empty());
    assert_eq!(
        cleanup::estimate(&app.state, Tool::Recompress)
            .await
            .unwrap(),
        0
    );
    let (status, done, skipped, _, _) = run(&app, &[id]).await;
    assert_eq!((status.as_str(), done, skipped), ("done", 0, 1));
    assert_eq!(
        std::fs::read(media_dir(&app).join(&path)).unwrap(),
        original
    );
}

#[tokio::test]
async fn a_row_left_stale_after_the_rename_is_corrected_to_its_file() {
    let app = app_with(&[]).await;
    // Two images whose file was replaced by a run that never updated the
    // row (the app stopped, or the commit failed, after the rename).
    let smaller = jpeg_of(&picture(2000, 1500, 2, 11), 85);
    assert!((smaller.len() as u64) < 2 * MIB);
    let (a, a_path) = store(&app, &big_jpeg(12), "jpg", "image/jpeg", (4000, 3000)).await;
    let (b, b_path) = store(&app, &big_jpeg(13), "jpg", "image/jpeg", (4000, 3000)).await;
    for path in [&a_path, &b_path] {
        std::fs::write(media_dir(&app).join(path), &smaller).unwrap();
    }
    assert!(
        cleanup::estimate(&app.state, Tool::Recompress)
            .await
            .unwrap()
            > 0
    );

    // The next run: skipped, its row set to the file.
    let (status, done, skipped, _, _) = run(&app, &[b]).await;
    assert_eq!((status.as_str(), done, skipped), ("done", 0, 1));
    let row_b = row(&app, b).await;
    assert_eq!(
        (row_b.2, row_b.3, row_b.4),
        (smaller.len() as i64, 2000, 1500)
    );
    assert!(row_b.5.is_some(), "marked recompressed");

    // The next preview: not listed, its row set to the file.
    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Recompress)
        .await
        .unwrap();
    assert!(preview.items.is_empty(), "{:?}", preview.items);
    let row_a = row(&app, a).await;
    assert_eq!(
        (row_a.2, row_a.3, row_a.4),
        (smaller.len() as i64, 2000, 1500)
    );
    assert!(row_a.5.is_some(), "marked recompressed");
    // Nothing left to estimate.
    assert_eq!(
        cleanup::estimate(&app.state, Tool::Recompress)
            .await
            .unwrap(),
        0
    );
}

/// A made-up ICC profile: the bytes only have to survive the round trip.
fn icc_bytes() -> Vec<u8> {
    (0..600u32).map(|i| (i * 7 % 251) as u8).collect()
}

/// The ICC profile a `format` file carries.
fn icc_of(bytes: &[u8], format: image::ImageFormat) -> Option<Vec<u8>> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::with_format(std::io::Cursor::new(bytes), format)
        .into_decoder()
        .unwrap();
    decoder.icc_profile().unwrap()
}

#[tokio::test]
async fn a_jpeg_keeps_its_colour_profile() {
    let app = app_with(&[]).await;
    let img = picture(4000, 3000, 24, 7);
    let mut original = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut original, 92);
    encoder.set_icc_profile(icc_bytes()).unwrap();
    encoder
        .write_image(img.as_raw(), 4000, 3000, image::ExtendedColorType::Rgb8)
        .unwrap();
    assert_eq!(
        icc_of(&original, image::ImageFormat::Jpeg),
        Some(icc_bytes())
    );
    let (id, path) = store(&app, &original, "jpg", "image/jpeg", (4000, 3000)).await;

    let (status, done, _, _, error) = run(&app, &[id]).await;
    assert_eq!((status.as_str(), done), ("done", 1), "{error:?}");
    let stored = std::fs::read(media_dir(&app).join(&path)).unwrap();
    assert!(stored.len() < original.len());
    assert_eq!(
        icc_of(&stored, image::ImageFormat::Jpeg),
        Some(icc_bytes()),
        "the same profile bytes"
    );
}

#[tokio::test]
async fn a_png_keeps_its_colour_profile() {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let app = app_with(&[]).await;
    let img = picture(1200, 1000, 4, 2);
    let mut original = Vec::new();
    let mut encoder =
        PngEncoder::new_with_quality(&mut original, CompressionType::Fast, FilterType::NoFilter);
    encoder.set_icc_profile(icc_bytes()).unwrap();
    encoder
        .write_image(img.as_raw(), 1200, 1000, image::ExtendedColorType::Rgb8)
        .unwrap();
    assert!(original.len() as u64 > 2 * MIB);
    let (id, path) = store(&app, &original, "png", "image/png", (1200, 1000)).await;

    let (status, done, _, _, error) = run(&app, &[id]).await;
    assert_eq!((status.as_str(), done), ("done", 1), "{error:?}");
    let stored = std::fs::read(media_dir(&app).join(&path)).unwrap();
    assert!(stored.len() < original.len());
    assert_eq!(icc_of(&stored, image::ImageFormat::Png), Some(icc_bytes()));
}

#[tokio::test]
async fn a_webp_with_a_colour_profile_cannot_be_ticked_and_is_skipped() {
    let app = app_with(&[]).await;
    // Lossless and wider than 2560 px, with an ICC profile.
    let img = image::RgbImage::from_fn(2700, 60, |x, y| {
        image::Rgb([(x % 251) as u8, (y * 3) as u8, ((x + y) % 7) as u8])
    });
    let mut original = Vec::new();
    let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut original);
    encoder.set_icc_profile(icc_bytes()).unwrap();
    encoder
        .write_image(img.as_raw(), 2700, 60, image::ExtendedColorType::Rgb8)
        .unwrap();
    assert_eq!(
        icc_of(&original, image::ImageFormat::WebP),
        Some(icc_bytes())
    );
    let (id, path) = store(&app, &original, "webp", "image/webp", (2700, 60)).await;

    let preview = cleanup::preview(&app.state, &admin_reader(), Tool::Recompress)
        .await
        .unwrap();
    assert_eq!(preview.items.len(), 1);
    let item = &preview.items[0];
    assert!(!item.tickable && !item.ticked);
    assert_eq!(item.note.as_deref(), Some("storage.recompress_note_icc"));
    let (_, _, body) = get_signed_in(&app, HOST, "/admin/storage/recompress", VI).await;
    assert!(
        !body.contains("storage.recompress_note_icc"),
        "translated: {body}"
    );

    // Posted anyway: skipped, the file untouched.
    let (status, done, skipped, _, error) = run(&app, &[id]).await;
    assert_eq!(
        (status.as_str(), done, skipped),
        ("done", 0, 1),
        "{error:?}"
    );
    assert_eq!(
        std::fs::read(media_dir(&app).join(&path)).unwrap(),
        original
    );
}
