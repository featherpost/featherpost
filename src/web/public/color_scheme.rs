//! `POST /color-scheme`: a reader's choice between the light and the dark
//! page (docs/themes.md §5), sent by the theme's button and kept in a cookie
//! of that browser. Nothing is stored on the server.
//!
//! The form carries no CSRF token: it is on cached pages, and all another
//! site could do with it is change how the blog looks in that browser.

use axum::Router;
use axum::extract::{DefaultBodyLimit, Form, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::post;

use crate::app::AppState;
use crate::web::cookies;
use fp_theme::color_scheme::{COLOR_SCHEME_PATH, ColorScheme, read_choice};

/// Largest form read: two short fields.
const MAX_FORM: usize = 8 * 1024;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route(
        COLOR_SCHEME_PATH,
        post(choose).layer(DefaultBodyLimit::max(MAX_FORM)),
    )
}

/// The reader's choice, if this browser made one.
pub(super) fn chosen(headers: &HeaderMap) -> Option<ColorScheme> {
    cookies::read(headers, cookies::COLOR_SCHEME)
        .as_deref()
        .and_then(ColorScheme::from_code)
}

/// Keep the choice and go back to the page the button was on. Anything but
/// `light` or `dark` changes nothing.
async fn choose(
    State(state): State<AppState>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    let (scheme, back) = read_choice(&fields);
    let mut res = Redirect::to(back).into_response();
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(scheme) = scheme {
        headers.append(
            header::SET_COOKIE,
            cookies::color_scheme_cookie(state.cfg.mode, scheme),
        );
    }
    res
}
