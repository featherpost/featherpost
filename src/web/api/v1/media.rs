//! `/api/v1/media`: the picker's list, upload and alt text.

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::ApiError;
use crate::app::AppState;
use crate::services::library::{self, Filter, Kind, LibraryError, MediaRow, UploadFile};
use crate::services::media::ImageProblem;
use crate::services::staging;
use crate::web::extract::{CsrfHeader, CurrentUser};
use crate::web::upload::MediaUpload;
use crate::web::upload_file::ApiUploadToFile;

/// Request body limit of an upload: the largest image plus its envelope.
const UPLOAD_LIMIT: usize = 20 * 1024 * 1024 + 1024 * 1024;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/media",
            get(list)
                .post(upload)
                .layer(axum::extract::DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/media/{id}", axum::routing::patch(set_alt))
}

/// An image as the editor sees it.
#[derive(Serialize)]
struct MediaItem {
    id: i64,
    url: String,
    thumb_url: String,
    width: i64,
    height: i64,
    alt: String,
    name: String,
    bytes: u64,
    used: bool,
}

impl From<MediaRow> for MediaItem {
    fn from(row: MediaRow) -> Self {
        Self {
            id: row.id,
            url: row.url,
            thumb_url: row.thumb_url,
            width: row.width,
            height: row.height,
            alt: row.alt,
            name: row.name,
            bytes: row.size_bytes,
            used: row.used,
        }
    }
}

impl From<LibraryError> for ApiError {
    fn from(err: LibraryError) -> Self {
        match err {
            LibraryError::NotFound => Self::not_found(),
            LibraryError::AltTooLong => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "alt_too_long",
                "The alt text is too long (at most 300 characters).",
            ),
            LibraryError::Image(ImageProblem::TooLarge) => Self::too_large(),
            LibraryError::Image(ImageProblem::UnsupportedType) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                ImageProblem::UnsupportedType.as_str(),
                "Only PNG, JPEG, GIF and WebP images are accepted.",
            ),
            LibraryError::Image(ImageProblem::Invalid) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                ImageProblem::Invalid.as_str(),
                "The file is not a valid image.",
            ),
            // The picker never deletes.
            LibraryError::InUse => Self::new(
                StatusCode::CONFLICT,
                "conflict",
                "This changed in the meantime. Reload and try again.",
            ),
            // Logged at warn where the wait ended (`staging`).
            LibraryError::Busy(_) => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "image_busy",
                "The server is still making sizes of a large image. Try again in a moment.",
            ),
            LibraryError::Internal(err) => {
                tracing::error!(error = ?err, "api request failed");
                Self::internal()
            }
        }
    }
}

#[derive(Deserialize)]
struct ListQuery {
    q: Option<String>,
    page: Option<u32>,
}

async fn list(
    State(state): State<AppState>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Query(query) = query.map_err(|_| ApiError::bad_request())?;
    let filter = Filter {
        kind: Kind::All,
        q: query.q,
        page: query.page.unwrap_or(1),
    };
    let page = library::list(&state.db, &filter)
        .await
        .map_err(LibraryError::from)?;
    let has_more = page.page < page.pages();
    let items: Vec<MediaItem> = page.items.into_iter().map(MediaItem::from).collect();
    Ok(Json(serde_json::json!({
        "items": items,
        "page": page.page,
        "has_more": has_more,
    })))
}

async fn upload(
    State(state): State<AppState>,
    user: axum::Extension<CurrentUser>,
    ApiUploadToFile(mut upload): ApiUploadToFile<MediaUpload>,
) -> Result<(StatusCode, Json<MediaItem>), ApiError> {
    let permit = std::sync::Arc::new(upload.take_permit().await);
    let dir = staging::temp_dir_in(&state.cfg.tmp_dir());
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|err| LibraryError::Internal(err.into()))?;
    let result = store_one(&state, &user.user, &permit, &mut upload, &dir).await;
    let cleanup = dir.clone();
    // Cleanup only: a folder left behind goes with the next temporary-folder sweep.
    let _ = tokio::task::spawn_blocking(move || staging::remove_dir(&cleanup)).await;
    let row = result?;
    Ok((StatusCode::CREATED, Json(row.into())))
}

/// Write the one `file` of the request into `dir` and store it.
async fn store_one(
    state: &AppState,
    user: &crate::services::users::User,
    permit: &std::sync::Arc<tokio::sync::SemaphorePermit<'static>>,
    upload: &mut crate::web::upload_file::CsrfUploadToFile<MediaUpload>,
    dir: &std::path::Path,
) -> Result<MediaRow, ApiError> {
    use crate::web::upload::UploadKind;
    let mut files = upload
        .save_all(dir)
        .await
        .map_err(|err| LibraryError::Internal(err.into()))?;
    // A file over the limit also ends the body over the route limit: two
    // refusals for one file, so this comes before the count.
    let too_large = |each: &crate::web::upload_file::EachFile| {
        matches!(each, Err((_, key))
            if *key == MediaUpload::TOO_LARGE || *key == MediaUpload::TOO_LARGE_UNNAMED)
    };
    if files.iter().any(too_large) {
        return Err(ApiError::too_large());
    }
    if files.len() != 1 {
        return Err(ApiError::bad_request());
    }
    let Ok(file) = files.remove(0) else {
        return Err(ApiError::bad_request());
    };
    let file = UploadFile {
        name: file.name,
        path: file.path,
        size: file.size,
    };
    Ok(library::upload(&state.library_parts(), user, permit, file).await?)
}

#[derive(Deserialize)]
struct AltBody {
    alt: String,
}

async fn set_alt(
    State(state): State<AppState>,
    _csrf: CsrfHeader,
    user: axum::Extension<CurrentUser>,
    id: Result<Path<i64>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<MediaItem>, ApiError> {
    let Path(id) = id.map_err(|_| ApiError::not_found())?;
    let bytes = body.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::too_large()
        } else {
            ApiError::bad_request()
        }
    })?;
    let parsed: AltBody = serde_json::from_slice(&bytes).map_err(|_| ApiError::bad_request())?;
    library::set_alt(&state.db, &user.user, id, &parsed.alt).await?;
    let row = library::get(&state.db, id)
        .await
        .map_err(LibraryError::from)?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(row.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_image_slot_is_503_image_busy() {
        let api = ApiError::from(LibraryError::Busy(crate::services::staging::ImageWorkBusy));
        assert_eq!(
            (api.status, api.code),
            (StatusCode::SERVICE_UNAVAILABLE, "image_busy")
        );
    }
}
