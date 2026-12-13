//! An upload that cannot get the app-wide upload slot in time is answered
//! "busy, try again" instead of waiting without end. Its own test binary:
//! it shortens the wait for the whole process.

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::*;
use featherpost::services::staging;
use http_body_util::BodyExt;
use std::time::Duration;
use tower::ServiceExt;

const WAIT: Duration = Duration::from_millis(200);
const IDLE: Duration = Duration::from_millis(300);

/// A body that sends its first piece, then nothing ever again.
struct Stalls(Option<axum::body::Bytes>);

impl http_body::Body for Stalls {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        match self.0.take() {
            Some(piece) => std::task::Poll::Ready(Some(Ok(http_body::Frame::data(piece)))),
            None => std::task::Poll::Pending,
        }
    }
}

#[tokio::test]
async fn uploads_give_up_on_a_busy_slot() {
    staging::set_upload_wait(WAIT);
    staging::set_upload_idle(IDLE);
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let held = staging::upload_permit().await;

    // Admin form uploads: the 503 page, well before the slot is free.
    for path in [
        "/admin/posts/html/new",
        "/admin/themes/upload",
        "/admin/import",
    ] {
        let reply = tokio::time::timeout(
            Duration::from_secs(10),
            post_multipart(
                &app,
                "localhost",
                path,
                &cookie,
                Some(CSRF),
                "a.html",
                b"<p>x</p>",
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("{path}: waited for the slot"));
        assert_eq!(
            reply.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "{path}: {}",
            reply.2
        );
    }

    // The editor's API: JSON with its own code.
    const BOUNDARY: &str = "XfpBoundaryBusy";
    let body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\nxx\r\n--{BOUNDARY}--\r\n"
    );
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/media")
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", CSRF)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = tokio::time::timeout(Duration::from_secs(10), app.router.clone().oneshot(req))
        .await
        .expect("the API waited for the slot")
        .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    let text = res.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&text);
    assert!(text.contains(r#""code":"upload_busy""#), "{text}");

    // Once the slot is free, uploads go through again.
    drop(held);
    let reply = post_multipart(
        &app,
        "localhost",
        "/admin/posts/html/new",
        &cookie,
        Some(CSRF),
        "a.html",
        b"<title>A</title><p>x</p>",
    )
    .await;
    assert_eq!(reply.0, StatusCode::SEE_OTHER, "{}", reply.2);

    a_stalled_upload_lets_the_slot_go(&app, &cookie).await;
}

/// The slot is app-wide, so the cases share one test and run in turn.
async fn a_stalled_upload_lets_the_slot_go(app: &TestApp, cookie: &str) {
    // The token and the start of a file, then the client goes quiet.
    const BOUNDARY: &str = "XfpBoundaryStall";
    let start = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{CSRF}\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.html\"\r\n\r\n<p>first bytes"
    );
    let req = Request::builder()
        .method(Method::POST)
        .uri("/admin/posts/html/new")
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::COOKIE, cookie)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::new(Stalls(Some(start.into()))))
        .unwrap();
    let res = tokio::time::timeout(Duration::from_secs(10), app.router.clone().oneshot(req))
        .await
        .expect("the stalled upload was never ended")
        .unwrap();
    assert!(res.status().is_client_error(), "{}", res.status());
    // The slot is free again.
    let permit = tokio::time::timeout(Duration::from_secs(5), staging::upload_permit()).await;
    assert!(permit.is_ok(), "the stalled upload kept the slot");
}
