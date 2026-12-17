//! The Images library: the stored images in a grid with filters and
//! search, the details of one image (alt text, posts using it, its link),
//! upload of one or more images and deletion of unused ones.
//!
//! This file holds the routes and the handlers; the page itself (its place
//! in the library, the grid and the details) is drawn by `media_library.rs`.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::context;
use serde::Deserialize;

use super::media_library::{Extras, Place, render, safe, used_by};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::{self, Locale};
use crate::services::library::{self, LibraryError, UploadFile};
use crate::services::media::ImageProblem;
use crate::services::staging;
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};
use crate::web::upload::MediaUpload;
use crate::web::upload_file::CsrfUploadToFile;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/admin/media",
            get(show)
                .post(upload)
                .layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/admin/media/{id}", axum::routing::post(save_alt))
        .route("/admin/media/{id}/delete", get(confirm_delete).post(delete))
}

/// Request body limit of an upload of several images: past it the file
/// being read is refused (and the ones before it kept).
const UPLOAD_LIMIT: usize = 100 * 1024 * 1024 + 1024 * 1024;

#[derive(Deserialize)]
struct ShowQuery {
    #[serde(flatten)]
    place: Place,
    id: Option<String>,
    /// `alt` after the alt text was saved.
    saved: Option<String>,
    /// Set after an image was deleted.
    deleted: Option<String>,
}

#[derive(Deserialize)]
struct AltForm {
    #[serde(default)]
    alt: String,
    #[serde(flatten)]
    place: Place,
}

#[derive(Deserialize)]
struct Empty {}

async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<ShowQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let extras = Extras {
        id: query.id.as_deref().and_then(|id| id.parse().ok()),
        notice: match (query.saved.as_deref(), query.deleted.is_some()) {
            (Some("alt"), _) => Some("media.saved_alt"),
            (_, true) => Some("media.deleted"),
            _ => None,
        },
        ..Extras::default()
    };
    let spot = query.place.spot();
    render(
        &state,
        &headers,
        &current,
        &csrf,
        &spot,
        StatusCode::OK,
        extras,
    )
    .await
}

/// `POST /admin/media`: store each file in turn under the one upload slot.
/// All stored: back to the page with the last one open (while choosing a
/// cover, `?pick=` in the action: back to that choice). Otherwise the page
/// lists what was refused (the stored ones are kept).
async fn upload(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(place): Query<Place>,
    csrf: CsrfToken,
    headers: HeaderMap,
    mut upload: CsrfUploadToFile<MediaUpload>,
) -> Result<Response, AppError> {
    let locale = super::locale_for(&headers, Some(&current));
    if let Some(percent) = upload.disk_full {
        let spot = Place {
            pick: place.pick,
            ..Place::default()
        }
        .spot();
        let extras = Extras {
            errors: vec![super::disk_full_text(locale, percent)],
            disk_full: true,
            ..Extras::default()
        };
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        return render(&state, &headers, &current, &csrf, &spot, status, extras).await;
    }
    let permit = Arc::new(upload.take_permit().await);
    let dir = staging::temp_dir_in(&state.cfg.tmp_dir());
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|err| AppError::Internal(err.into()))?;
    let result = store_all(&state, &current, &permit, &mut upload, &dir, locale).await;
    let cleanup = dir.clone();
    // Cleanup only: a folder left behind goes with the next temporary-folder sweep.
    let _ = tokio::task::spawn_blocking(move || staging::remove_dir(&cleanup)).await;
    let (last, errors) = result?;
    drop(permit);
    let spot = Place {
        pick: place.pick,
        ..Place::default()
    }
    .spot();
    if errors.is_empty()
        && let Some(id) = last
    {
        let url = match spot.pick {
            Some(_) => spot.url(1, &[]),
            None => format!("/admin/media?id={id}"),
        };
        return Ok(Redirect::to(&url).into_response());
    }
    let status = if last.is_some() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    let extras = Extras {
        id: last,
        errors,
        ..Extras::default()
    };
    render(&state, &headers, &current, &csrf, &spot, status, extras).await
}

/// Write the files of `upload` into `dir` and store each; returns the last
/// stored ID and the messages of the refused files.
async fn store_all(
    state: &AppState,
    current: &CurrentUser,
    permit: &Arc<tokio::sync::SemaphorePermit<'static>>,
    upload: &mut CsrfUploadToFile<MediaUpload>,
    dir: &std::path::Path,
    locale: Locale,
) -> Result<(Option<i64>, Vec<String>), AppError> {
    let files = upload
        .save_all(dir)
        .await
        .map_err(|err| AppError::Internal(err.into()))?;
    let parts = state.library_parts();
    let mut last = None;
    let mut errors = Vec::new();
    for file in files {
        let file = match file {
            Ok(file) => file,
            Err((name, key)) => {
                errors.push(message(locale, key, &name));
                continue;
            }
        };
        let name = file.name.clone();
        let file = UploadFile {
            name: file.name,
            path: file.path,
            size: file.size,
        };
        match library::upload(&parts, &current.user, permit, file).await {
            Ok(row) => last = Some(row.id),
            Err(LibraryError::Image(problem)) => {
                errors.push(message(locale, problem_key(problem), &name));
            }
            Err(LibraryError::Busy(_)) => {
                // The next files would wait as long: they are left out.
                errors.push(message(locale, "media.upload_busy", &name));
                break;
            }
            Err(err) => return Err(library_error(err)),
        }
    }
    Ok((last, errors))
}

fn problem_key(problem: ImageProblem) -> &'static str {
    match problem {
        ImageProblem::UnsupportedType => "error.media_unsupported",
        ImageProblem::Invalid => "error.media_invalid",
        ImageProblem::TooLarge => "error.media_too_large",
    }
}

/// The catalog text of `key` with `{name}` filled.
fn message(locale: Locale, key: &str, name: &str) -> String {
    i18n::translate(locale, key)
        .unwrap_or(key)
        .replace("{name}", name)
}

fn library_error(err: LibraryError) -> AppError {
    match err {
        LibraryError::NotFound => AppError::NotFound,
        LibraryError::InUse => AppError::Conflict,
        LibraryError::AltTooLong | LibraryError::Image(_) => AppError::Unprocessable,
        LibraryError::Busy(_) => AppError::Busy,
        LibraryError::Internal(err) => AppError::Internal(err),
    }
}

/// `POST /admin/media/{id}`: save the alt text.
async fn save_alt(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<AltForm>,
) -> Result<Response, AppError> {
    let spot = form.place.spot();
    match library::set_alt(&state.db, &current.user, id, &form.alt).await {
        Ok(()) => {
            let url = spot.url(
                spot.page,
                &[("id", id.to_string()), ("saved", "alt".to_string())],
            );
            Ok(Redirect::to(&url).into_response())
        }
        Err(LibraryError::AltTooLong) => {
            let extras = Extras {
                id: Some(id),
                alt_error: Some((form.alt, "error.alt_too_long")),
                ..Extras::default()
            };
            render(
                &state,
                &headers,
                &current,
                &csrf,
                &spot,
                StatusCode::UNPROCESSABLE_ENTITY,
                extras,
            )
            .await
        }
        Err(err) => Err(library_error(err)),
    }
}

/// `GET /admin/media/{id}/delete`: confirm, or the posts that use it (only
/// that it is used, when the user may open none of them).
async fn confirm_delete(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    render_delete(&state, &headers, &current, &csrf, id, StatusCode::OK).await
}

/// `POST /admin/media/{id}/delete`.
async fn delete(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    match library::delete(&state.db, &state.cfg.media_dir(), &current.user, id).await {
        Ok(()) => Ok(Redirect::to("/admin/media?deleted=1").into_response()),
        // Used in the meantime: the page now lists the posts.
        Err(LibraryError::InUse) => {
            render_delete(&state, &headers, &current, &csrf, id, StatusCode::CONFLICT).await
        }
        Err(err) => Err(library_error(err)),
    }
}

async fn render_delete(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    id: i64,
    status: StatusCode,
) -> Result<Response, AppError> {
    // An image the user may not delete has no delete page either.
    let row = library::get(&state.db, id)
        .await
        .map_err(AppError::from)?
        .filter(|row| library::may_manage(&current.user, row.uploaded_by))
        .ok_or(AppError::NotFound)?;
    let (used_by, more, hidden) = used_by(state, current, id).await?;
    let page = super::Page {
        template: "media_delete.html",
        active: "media",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "media",
            image => context! {
                id => row.id,
                name => &row.name,
                alt => &row.alt,
                thumb_url => safe(&row.thumb_url),
                used => row.used,
            },
            used_by => used_by,
            used_more => more,
            used_hidden => hidden,
            back_url => format!("/admin/media?id={id}"),
        },
    };
    let html = super::render_page(state, headers, page).await?;
    Ok(csrf.attach((status, html).into_response()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_image_slot_is_a_503_not_a_refusal() {
        let err = library_error(LibraryError::Busy(crate::services::staging::ImageWorkBusy));
        assert!(matches!(err, AppError::Busy));
    }
}
