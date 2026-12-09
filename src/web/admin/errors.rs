//! Admin error pages and the sections that arrive in a later version.

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Extension, extract::OriginalUri};
use minijinja::context;

use crate::app::AppState;
use crate::error::AppError;
use crate::web::extract::CurrentUser;
use crate::web::middleware::session_user;

use super::{Page, render_page};

/// Sections that have a nav item but no page yet: path, nav key, version.
const COMING_SOON: [(&str, &str, &str); 5] = [
    ("/admin/media", "media", "v0.3"),
    ("/admin/themes", "themes", "v0.2"),
    ("/admin/storage", "storage", "v0.3"),
    ("/admin/import", "import", "v0.2"),
    ("/admin/notifications", "notifications", "v0.3"),
];

/// Routes for the coming-later sections and the unknown-path 404.
/// Needs a session: merged into the protected router.
pub(crate) fn routes() -> Router<AppState> {
    let mut router = Router::new();
    for (path, _, _) in COMING_SOON {
        router = router.route(path, get(coming_soon));
    }
    // Static routes win over this wildcard, so it only sees unknown paths.
    router.route("/admin/{*rest}", any(unknown))
}

async fn unknown() -> AppError {
    AppError::NotFound
}

async fn coming_soon(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let (_, section, version) = COMING_SOON
        .iter()
        .find(|(path, _, _)| *path == uri.path())
        .ok_or(AppError::NotFound)?;
    let page = Page {
        template: "coming_soon.html",
        active: section,
        user: Some(&current),
        csrf: None,
        extra: context! { section => *section, version => *version },
    };
    Ok(render_page(&state, &headers, page)?.into_response())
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
    match error_page(&state, &headers, res.status()).await {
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

/// The error page for `status`; `None` if it cannot be rendered.
async fn error_page(state: &AppState, headers: &HeaderMap, status: StatusCode) -> Option<Response> {
    // A failed lookup shows the signed-out page rather than hiding the error.
    let user = session_user(state, headers).await.ok().flatten();
    let page = Page {
        template: "error.html",
        active: "",
        user: user.as_ref(),
        csrf: None,
        extra: context! { status => status.as_u16(), signed_in => user.is_some() },
    };
    let html = render_page(state, headers, page).ok()?;
    Some((status, html).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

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

    #[tokio::test]
    async fn internal_error_page_hides_details() {
        use http_body_util::BodyExt;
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
        let state = AppState::new(cfg, database).unwrap();
        let page = error_page(&state, &HeaderMap::new(), StatusCode::INTERNAL_SERVER_ERROR)
            .await
            .expect("renders");
        assert_eq!(page.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = page.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&bytes);
        assert!(body.contains("<html"));
        assert!(body.contains("Something went wrong"));
        assert!(!body.contains("secret sqlx detail"));
    }
}
