mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use common::{get, split_app};

async fn scrape(app: &common::TestApp) -> String {
    let res = featherpost::web::metrics::router(app.state.clone())
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        res.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain; version=0.0.4")
    );
    String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

fn value(text: &str, series: &str) -> u64 {
    text.lines()
        .find_map(|l| l.strip_prefix(series)?.strip_prefix(' '))
        .unwrap_or_else(|| panic!("no {series} in\n{text}"))
        .parse()
        .unwrap()
}

#[tokio::test]
async fn metrics_report_the_server_and_count_answers() {
    let app = split_app().await;
    let before = scrape(&app).await;
    assert!(before.contains(&format!(
        "featherpost_info{{version=\"{}\"}} 1",
        env!("CARGO_PKG_VERSION")
    )));
    assert_eq!(
        value(&before, "featherpost_notification_deliveries_pending"),
        0
    );
    assert_eq!(value(&before, "featherpost_media_pending"), 0);
    assert!(!before.contains("featherpost_last_backup_success"));

    let ok = value(&before, "featherpost_http_responses_total{class=\"2xx\"}");
    let missing = value(&before, "featherpost_http_responses_total{class=\"4xx\"}");
    assert_eq!(
        get(&app, "blog.example.com", "/healthz").await.0,
        StatusCode::OK
    );
    get(&app, "blog.example.com", "/no-such-page").await;
    let after = scrape(&app).await;
    // Other tests in this binary may answer too: at least these two.
    assert!(value(&after, "featherpost_http_responses_total{class=\"2xx\"}") > ok);
    assert!(value(&after, "featherpost_http_responses_total{class=\"4xx\"}") > missing);
}
