//! `GET /site-image/{kind}-{hash16}.{ext}`: the blog's logo and page icon,
//! on the public host and the admin host (the admin previews them under its
//! same-origin policy). The name carries the content hash, so a hit is
//! cached forever and an old name is a 404.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::app::AppState;
use crate::error::AppError;
use crate::services::site_images::{self, ImageKind};
use crate::web::public::headers::plain_not_found;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/site-image/{file}", get(show))
}

async fn show(
    State(state): State<AppState>,
    Path(file): Path<String>,
) -> Result<Response, AppError> {
    let Some((kind, hash16, ext)) = parse(&file) else {
        return Ok(plain_not_found());
    };
    let Some((format, bytes)) = site_images::bytes(&state.db, kind, hash16).await? else {
        return Ok(plain_not_found());
    };
    if format.ext() != ext {
        return Ok(plain_not_found());
    }
    Ok((
        [
            (header::CONTENT_TYPE, format.content_type()),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

/// `logo-0123456789abcdef.png` → (kind, hash16, ext); the hash is exactly 16
/// lowercase hex characters.
fn parse(file: &str) -> Option<(ImageKind, &str, &str)> {
    let (stem, ext) = file.split_once('.')?;
    let (kind, hash16) = stem.split_once('-')?;
    let kind = ImageKind::parse(kind)?;
    let hex = hash16.len() == 16
        && hash16
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    hex.then_some((kind, hash16, ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_is_strict() {
        let (kind, hash, ext) = parse("icon-0123456789abcdef.ico").unwrap();
        assert_eq!(
            (kind, hash, ext),
            (ImageKind::Icon, "0123456789abcdef", "ico")
        );
        for bad in [
            "logo-0123456789ABCDEF.png",
            "logo-0123456789abcde.png",
            "logo-0123456789abcdef0.png",
            "logo-0123456789abcdef",
            "favicon-0123456789abcdef.png",
            "logo0123456789abcdef.png",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }
}
