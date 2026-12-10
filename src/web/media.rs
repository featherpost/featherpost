//! `GET /media/{aa}/{sha256}.{ext}` and `GET /media/{aa}/{sha256}-{w}.webp`
//! (variants): stored images, on the public host,
//! the admin host (`split`; the editor shows images by the same relative
//! URL) and the one host (`single`, `local`); never on the pages host.
//!
//! Only names of the exact stored form are looked up, and only the file is
//! read (no database). A hit is cached for a year (the name is the hash of
//! the content) and carries `nosniff` and a sandbox CSP, so a file is only
//! ever an image. Anything else, other methods included, is a plain `404`
//! with `no-store`. No `Range`.
//!
//! The router is nested at `/media` outside the public and admin layers
//! (page cache, theme preview, session, CSRF).

use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::error::AppError;
use crate::services::media::valid_served_path;
use crate::web::files::FileBody;

/// Where the media routes are nested.
pub const BASE_PATH: &str = "/media";

/// The policy of every media response: an image needs nothing, and a file
/// opened on its own gets an opaque origin.
const CSP: &str = "default-src 'none'; sandbox";

/// The name is the hash of the content: it never changes.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// The media routes, rooted at `/` (nest them at [`BASE_PATH`]).
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/{aa}/{file}", get(show).fallback(not_found_handler))
        .fallback(not_found_handler)
        // `show` sets its own `Cache-Control`; everything else is `no-store`.
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
}

async fn show(
    State(state): State<AppState>,
    params: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let Ok(Path((aa, file))) = params else {
        return not_found();
    };
    let path = format!("{aa}/{file}");
    if !valid_served_path(&path) {
        return not_found();
    }
    let content_type = match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("png") => "image/png",
        Some("jpg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => return not_found(),
    };
    let file = state.cfg.media_dir().join(&path);
    match FileBody::open(&file).await {
        Ok(body) => body.into_response(content_type, IMMUTABLE),
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(file = %file.display(), error = %err, "cannot read a media file");
            }
            not_found()
        }
    }
}

async fn not_found_handler() -> Response {
    not_found()
}

/// The plain `404` (the layers add `no-store`, `nosniff` and the CSP).
fn not_found() -> Response {
    AppError::NotFound.into_response()
}
