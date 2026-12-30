//! Admin error pages and the unknown-path 404.

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use minijinja::context;

use crate::app::AppState;
use crate::error::{AppError, SpecialPageConflict};
use crate::services::posts::Special;
use crate::web::middleware::peek_session_user;

use super::{Page, render_page};

/// The unknown-path 404. Needs a session: merged into the protected
/// router.
pub(crate) fn routes() -> Router<AppState> {
    // Static routes win over this wildcard, so it only sees unknown paths.
    Router::new().route("/admin/{*rest}", any(unknown))
}

async fn unknown() -> AppError {
    AppError::NotFound
}

/// Turn the plain-text error bodies of the admin into a localised page with
/// the same status. HTML, JSON, redirects and assets are left alone, and so
/// is the response when the page cannot be rendered.
pub(crate) async fn admin_error_pages(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let headers = req.headers().clone();
    let path = req.uri().path().to_string();
    let res = next.run(req).await;
    if !should_rewrite(&res, &path) {
        return res;
    }
    let special = res.extensions().get::<SpecialPageConflict>().map(|c| c.0);
    match error_page(&state, &headers, res.status(), special).await {
        Some(mut page) => {
            // Keep what the handler added (cookies), but not the old body's headers.
            for (name, value) in res.headers() {
                if name != header::CONTENT_TYPE && name != header::CONTENT_LENGTH {
                    page.headers_mut().append(name.clone(), value.clone());
                }
            }
            page
        }
        None => res,
    }
}

fn should_rewrite(res: &Response, path: &str) -> bool {
    matches!(res.status().as_u16(), 400 | 403 | 404 | 409 | 500)
        && !path.starts_with("/admin/assets/")
        && res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/plain"))
}

/// The error page for `status`, with its own copy when a `special` page
/// refused the change; `None` if it cannot be rendered.
async fn error_page(
    state: &AppState,
    headers: &HeaderMap,
    status: StatusCode,
    special: Option<Special>,
) -> Option<Response> {
    // A failed lookup shows the signed-out page rather than hiding the error.
    let user = peek_session_user(state, headers).await.ok().flatten();
    let base = context! { status => status.as_u16(), signed_in => user.is_some() };
    let extra = match special {
        Some(page) => {
            let (title_key, body_key, back_key) = match page {
                Special::About => (
                    "errors.about_page.title",
                    "errors.about_page.body",
                    "errors.about_page.back",
                ),
                Special::Portfolio => (
                    "errors.portfolio_page.title",
                    "errors.portfolio_page.body",
                    "errors.portfolio_page.back",
                ),
            };
            context! {
                title_key => title_key,
                body_key => body_key,
                back_href => super::import_pages::special_url(page),
                back_key => back_key,
                ..base
            }
        }
        None => base,
    };
    let page = Page {
        template: "error.html",
        active: "",
        user: user.as_ref(),
        csrf: None,
        extra,
    };
    let html = render_page(state, headers, page).await.ok()?;
    Some((status, html).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::routing::get;

    fn plain(status: StatusCode, text: &'static str) -> Response {
        (
            status,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            text,
        )
            .into_response()
    }

    #[test]
    fn rewrites_only_plain_text_errors_outside_assets() {
        let err = plain(StatusCode::NOT_FOUND, "Not found");
        assert!(should_rewrite(&err, "/admin/nope"));
        assert!(!should_rewrite(&err, "/admin/assets/x.css"));
        assert!(!should_rewrite(
            &plain(StatusCode::UNPROCESSABLE_ENTITY, "x"),
            "/admin"
        ));
        assert!(!should_rewrite(&plain(StatusCode::OK, "x"), "/admin"));
        let html = (StatusCode::NOT_FOUND, axum::response::Html("x")).into_response();
        assert!(!should_rewrite(&html, "/admin"));
        let bare = Response::builder().status(404).body(Body::empty()).unwrap();
        assert!(!should_rewrite(&bare, "/admin"));
    }

    async fn state() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_string_lossy().into_owned();
        let cfg = crate::config::Config::from_lookup(|key| match key {
            "DATA_DIR" => Some(data.clone()),
            "SESSION_SECRET" => Some("0123456789abcdef".repeat(4)),
            _ => None,
        })
        .unwrap();
        let database = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
            .await
            .unwrap();
        (
            dir,
            AppState::new(cfg, database).unwrap().with_healthy_disk(),
        )
    }

    async fn text(res: Response) -> String {
        use http_body_util::BodyExt;
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn internal_error_page_hides_details() {
        let (_dir, state) = state().await;
        let app = Router::new()
            .route(
                "/admin/boom",
                get(|| async { plain(StatusCode::INTERNAL_SERVER_ERROR, "secret sqlx detail") }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                admin_error_pages,
            ))
            .with_state(state);
        let req = Request::builder()
            .uri("/admin/boom")
            .body(Body::empty())
            .unwrap();
        let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(
            res.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        let body = text(res).await;
        assert!(body.contains("<html"));
        assert!(body.contains("Something went wrong"));
        assert!(!body.contains("secret sqlx detail"));
    }

    #[tokio::test]
    async fn bad_request_and_conflict_pages_have_their_own_copy() {
        let (_dir, state) = state().await;
        let cases = [
            (
                StatusCode::BAD_REQUEST,
                "Bad request",
                "Yêu cầu không hợp lệ",
            ),
            (
                StatusCode::CONFLICT,
                "Changed in the meantime",
                "Nội dung đã thay đổi",
            ),
        ];
        for (status, en, vi) in cases {
            for (lang, expected) in [("en", en), ("vi", vi)] {
                let mut headers = HeaderMap::new();
                headers.insert(header::ACCEPT_LANGUAGE, lang.parse().unwrap());
                let page = error_page(&state, &headers, status, None)
                    .await
                    .expect("renders");
                assert_eq!(page.status(), status);
                let body = text(page).await;
                assert!(body.contains(expected), "{status} {lang}");
            }
        }
    }
}
