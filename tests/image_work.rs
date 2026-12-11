//! The image work slot: an image upload is not stored while the media job
//! works on an image, and the media job waits for a store in progress.
//! One test only: the slot is app-wide (a static), so a second test in
//! this binary holding it would stall the first.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::*;
use featherpost::jobs::media_variants::run_once;
use featherpost::services::staging;
use featherpost::services::variants::DecodeBudget;
use image::ImageEncoder;
use tower::ServiceExt;

const HOST: &str = "localhost";
const BOUNDARY: &str = "XfpImageWorkBoundary0123";

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 40])
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
}

/// POST one JPEG to `/api/v1/media`; the status.
async fn upload(router: axum::Router, cookie: String, bytes: Vec<u8>) -> StatusCode {
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"pic.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(&bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/media")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, format!("http://{HOST}"))
        .header(header::COOKIE, cookie)
        .header("x-csrf-token", CSRF)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    router.oneshot(req).await.unwrap().status()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uploads_and_the_media_job_take_turns_on_the_image_work_slot() {
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;

    // The media job is working on an image: an upload waits, then is stored.
    let held = staging::image_work_permit().await;
    let sent = tokio::spawn(upload(app.router.clone(), cookie, jpeg(1000, 700)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !sent.is_finished(),
        "the upload was stored during image work"
    );
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    assert_eq!(pending, 0);
    drop(held);
    let status = tokio::time::timeout(Duration::from_secs(10), sent)
        .await
        .expect("the upload waits no longer than the image work")
        .unwrap();
    assert_eq!(status, StatusCode::CREATED);

    // An image is being stored: the media job waits for it.
    let held = staging::image_work_permit().await;
    let (db, media, pages) = (
        app.db.clone(),
        data_dir(&app).join("media"),
        app.state.pages.clone(),
    );
    let job = tokio::spawn(async move {
        run_once(&db, &media, DecodeBudget::default(), pages.as_ref()).await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!job.is_finished(), "the media job ran during a store");
    drop(held);
    let worked = tokio::time::timeout(Duration::from_secs(30), job)
        .await
        .expect("the media job waits no longer than the store")
        .unwrap();
    assert!(worked);
    let variants: Option<String> = sqlx::query_scalar("SELECT variants FROM media")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    let variants = variants.expect("variants made");
    assert!(variants.contains("\"w\":640"), "{variants}");

    // Free again: both go straight through.
    assert!(staging::image_work_permit_blocking().is_ok());
}
