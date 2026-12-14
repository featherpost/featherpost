//! Blog › Logo, icon and cover: upload or remove the site's logo, icon and
//! cover, choose which part of the cover stays in view, and the message of
//! a refused upload. The section is drawn by `blog.rs`.

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::{Value, context};
use serde::Deserialize;

use super::blog::{Messages, Section, render};
use crate::app::AppState;
use crate::error::AppError;
use crate::services::ServiceError;
use crate::services::site_images::{self, CoverPosition, ImageKind, SiteImage};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};
use crate::web::upload::{CoverUpload, CsrfUpload, UploadKind};

#[derive(Deserialize)]
pub(super) struct Empty {}

/// The cover position form: `top`, `center` or `bottom`.
#[derive(Deserialize)]
pub(super) struct PositionForm {
    position: String,
}

/// Why a logo, icon or cover upload was refused, ready for the message.
pub(super) struct ImageError {
    pub(super) kind: ImageKind,
    /// Catalog key; `{name}`, and `{width}`/`{height}` when `size` is set.
    pub(super) key: &'static str,
    pub(super) name: String,
    pub(super) size: Option<(u32, u32)>,
}

pub(super) async fn upload_logo(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    upload: CsrfUpload,
) -> Result<Response, AppError> {
    upload_image(&state, &current, &csrf, &headers, ImageKind::Logo, upload).await
}

pub(super) async fn upload_icon(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    upload: CsrfUpload,
) -> Result<Response, AppError> {
    upload_image(&state, &current, &csrf, &headers, ImageKind::Icon, upload).await
}

pub(super) async fn upload_cover(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    upload: CsrfUpload<CoverUpload>,
) -> Result<Response, AppError> {
    upload_image(&state, &current, &csrf, &headers, ImageKind::Cover, upload).await
}

async fn upload_image<K: UploadKind>(
    state: &AppState,
    current: &CurrentUser,
    csrf: &CsrfToken,
    headers: &HeaderMap,
    kind: ImageKind,
    upload: CsrfUpload<K>,
) -> Result<Response, AppError> {
    let refused = match &upload.bytes {
        Err(key) => Some(*key),
        Ok(bytes) => {
            match site_images::save(&state.db, &current.user, kind, &upload.name, bytes).await {
                Ok(_) => None,
                Err(ServiceError::InvalidInput(key)) => Some(key),
                Err(err) => return Err(err.into()),
            }
        }
    };
    let Some(key) = refused else {
        let anchor = if kind == ImageKind::Cover {
            "#cover"
        } else {
            ""
        };
        let to = format!("/admin/blog/logo?saved={}{anchor}", kind.as_str());
        return Ok(Redirect::to(&to).into_response());
    };
    let bytes = upload.bytes.as_deref().unwrap_or_default();
    let messages = Messages {
        image_error: Some(image_error(kind, key, &upload.name, bytes)),
        ..Messages::default()
    };
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    render(
        state,
        headers,
        current,
        csrf,
        status,
        Section::Logo,
        false,
        messages,
    )
    .await
}

/// The message for a refused upload: the service key made specific to the
/// image kind, with the file's size when the reason is about its size.
fn image_error(kind: ImageKind, key: &'static str, name: &str, bytes: &[u8]) -> ImageError {
    let (key, with_size) = match (key, kind) {
        ("error.image_type", ImageKind::Logo) => ("error.logo_type", false),
        ("error.image_type", ImageKind::Icon) => ("error.icon_type", false),
        ("error.image_type", ImageKind::Cover) => ("error.cover_type", false),
        ("error.image_dimensions", ImageKind::Logo) => ("error.logo_dimensions", true),
        ("error.image_dimensions", ImageKind::Icon) => ("error.icon_dimensions", true),
        ("error.image_dimensions", ImageKind::Cover) => ("error.cover_dimensions", true),
        ("error.icon_not_square" | "error.icon_too_small" | "error.cover_not_landscape", _) => {
            (key, true)
        }
        _ => (key, false),
    };
    let size = if with_size {
        site_images::dimensions(bytes)
    } else {
        None
    };
    // A size key without a readable size cannot fill its placeholders.
    let key = if with_size && size.is_none() {
        match kind {
            ImageKind::Logo => "error.logo_type",
            ImageKind::Icon => "error.icon_type",
            ImageKind::Cover => "error.cover_type",
        }
    } else {
        key
    };
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    ImageError {
        kind,
        key,
        name: name.chars().take(80).collect(),
        size,
    }
}

pub(super) async fn remove_logo(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    site_images::remove(&state.db, &current.user, ImageKind::Logo).await?;
    Ok(Redirect::to("/admin/blog/logo?saved=logo_removed").into_response())
}

pub(super) async fn remove_icon(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    site_images::remove(&state.db, &current.user, ImageKind::Icon).await?;
    Ok(Redirect::to("/admin/blog/logo?saved=icon_removed").into_response())
}

pub(super) async fn remove_cover(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    site_images::remove(&state.db, &current.user, ImageKind::Cover).await?;
    Ok(Redirect::to("/admin/blog/logo?saved=cover_removed#cover").into_response())
}

/// Which part of the cover stays in view. An unknown value is a bad
/// request: the form only offers the three positions.
pub(super) async fn save_cover_position(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<PositionForm>,
) -> Result<Response, AppError> {
    let position = CoverPosition::parse(&form.position).ok_or(AppError::BadRequest)?;
    site_images::set_cover_position(&state.db, &current.user, position).await?;
    Ok(Redirect::to("/admin/blog/logo?saved=cover_position#cover").into_response())
}

/// A stored image for the logo section.
pub(super) fn image_ctx(image: &SiteImage) -> Value {
    context! {
        // Built by the server from the kind and a hex hash: nothing to escape.
        url => Value::from_safe_string(image.url()),
        name => image.original_name.as_str(),
        width => image.width,
        height => image.height,
        size => super::settings::size_label(image.size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_errors_name_the_kind_and_size() {
        let e = image_error(ImageKind::Icon, "error.image_type", "dir/a.svg", b"<svg/>");
        assert_eq!(
            (e.key, e.name.as_str(), e.size),
            ("error.icon_type", "a.svg", None)
        );
        let e = image_error(ImageKind::Logo, "error.image_too_large", "big.png", b"");
        assert_eq!((e.key, e.size), ("error.image_too_large", None));
        // A size reason whose size cannot be read falls back to the type one.
        let e = image_error(ImageKind::Icon, "error.icon_not_square", "x.png", b"junk");
        assert_eq!((e.key, e.size), ("error.icon_type", None));
    }
}
