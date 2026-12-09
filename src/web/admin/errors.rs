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
use crate::web::middleware::peek_session_user;

use super::{Page, render_page};

/// A section that has a nav item but no page yet.
struct ComingSoon {
    path: &'static str,
    /// Catalog name: `nav.<section>` and `coming.hint.<section>`.
    section: &'static str,
    version: &'static str,
    /// Item to highlight in the sidebar ("" for none).
    sidebar: &'static str,
    /// Item to highlight in the mobile tab bar.
    tab: &'static str,
}

const COMING_SOON: [ComingSoon; 5] = [
    ComingSoon {
        path: "/admin/media",
        section: "media",
        version: "v0.3",
        sidebar: "media",
        tab: "media",
    },
    // Themes and Storage are under "More" on mobile.
    ComingSoon {
        path: "/admin/themes",
        section: "themes",
        version: "v0.2",
        sidebar: "themes",
        tab: "more",
    },
    ComingSoon {
        path: "/admin/storage",
        section: "storage",
        version: "v0.3",
        sidebar: "storage",
        tab: "more",
    },
    // Import lives inside Posts.
    ComingSoon {
        path: "/admin/import",
        section: "import",
        version: "v0.2",
        sidebar: "posts",
        tab: "posts",
    },
    // Notifications open from the bell, not from the sidebar.
    ComingSoon {
        path: "/admin/notifications",
        section: "notifications",
        version: "v0.3",
        sidebar: "",
        tab: "more",
    },
];

/// Routes for the coming-later sections and the unknown-path 404.
/// Needs a session: merged into the protected router.
pub(crate) fn routes() -> Router<AppState> {
    let mut router = Router::new();
    for section in &COMING_SOON {
        router = router.route(section.path, get(coming_soon));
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
    let soon = COMING_SOON
        .iter()
        .find(|soon| soon.path == uri.path())
        .ok_or(AppError::NotFound)?;
    let page = Page {
        template: "coming_soon.html",
        active: soon.sidebar,
        user: Some(&current),
        csrf: None,
        extra: context! {
            section => soon.section,
            version => soon.version,
            tab_active => soon.tab,
        },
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
    let user = peek_session_user(state, headers).await.ok().flatten();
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
        (dir, AppState::new(cfg, database).unwrap())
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
                let page = error_page(&state, &headers, status).await.expect("renders");
                assert_eq!(page.status(), status);
                let body = text(page).await;
                assert!(body.contains(expected), "{status} {lang}");
            }
        }
    }
}
