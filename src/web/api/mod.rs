//! The JSON API. Every endpoint lives under `/api/v1/` (docs/api.md §6),
//! except the status reads an admin page polls for itself.

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::Response;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::config::DeployMode;
use crate::web::middleware::{SameOriginRejected, no_store, require_same_origin};

pub(crate) mod v1;

/// The API routes, with the same cache and same-origin rules as the admin.
/// Each version is nested with its own layers, so a later `/api/v2` gets
/// its own `API-Version` and error shape without changing v1's.
pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new().nest(
        "/api/v1",
        versioned(
            v1::routes(state),
            "1",
            v1::same_origin_rejected,
            state.cfg.mode,
        ),
    )
}

/// A version's answer to a request the same-origin check refused, in that
/// version's error shape.
type Rejected = fn() -> Response;

/// The layers of one API version: no caching, same origin only (refused
/// with the version's own `rejected` answer) and `API-Version` on every
/// answer, errors and unknown paths under the version included.
fn versioned(
    router: Router<AppState>,
    version: &'static str,
    rejected: Rejected,
    mode: DeployMode,
) -> Router<AppState> {
    router
        .layer(from_fn(no_store))
        .layer(from_fn_with_state(mode, require_same_origin))
        .layer(from_fn(move |req, next| {
            json_forbidden(rejected, req, next)
        }))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("api-version"),
            HeaderValue::from_static(version),
        ))
}

/// The shared same-origin check answers 403 in plain text; the API answers
/// JSON, with the version's `rejected`. Only that rejection (marked by the
/// middleware) is rewritten.
async fn json_forbidden(rejected: Rejected, req: Request, next: Next) -> Response {
    let res = next.run(req).await;
    if res.extensions().get::<SameOriginRejected>().is_some() {
        return rejected();
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::StatusCode;
    use axum::routing::post;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn call(router: Router, origin: &str) -> (StatusCode, String) {
        let req = axum::http::Request::post("/x")
            .header("host", "a.test")
            .header("origin", origin)
            .body(Body::empty())
            .unwrap();
        let res = router.oneshot(req).await.unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn only_the_same_origin_rejection_becomes_csrf() {
        let rejected = Router::new()
            .route("/x", post(|| async { "ok" }))
            .layer(from_fn_with_state(DeployMode::Split, require_same_origin))
            .layer(from_fn(|req, next| {
                json_forbidden(v1::same_origin_rejected, req, next)
            }));
        let (status, body) = call(rejected, "https://evil.test").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.contains(r#""code":"csrf""#), "{body}");

        // Another plain-text 403 (e.g. from a future handler or layer) keeps
        // its own answer instead of being mislabelled as a CSRF failure.
        let other = Router::new()
            .route(
                "/x",
                post(|| async { (StatusCode::FORBIDDEN, "Not yours") }),
            )
            .layer(from_fn_with_state(DeployMode::Split, require_same_origin))
            .layer(from_fn(|req, next| {
                json_forbidden(v1::same_origin_rejected, req, next)
            }));
        let (status, body) = call(other, "https://a.test").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, "Not yours");
    }
}
