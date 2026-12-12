//! `/api/v1/posts`: create a draft, autosave it.

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use serde::Deserialize;
use serde_json::json;
use serde_json::value::RawValue;

use super::ApiError;
use crate::app::AppState;
use crate::services::posts;
use crate::web::extract::{CsrfHeader, CurrentUser};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/posts", post(create))
        .route("/posts/{id}/autosave", post(autosave))
}

async fn create(
    State(state): State<AppState>,
    _csrf: CsrfHeader,
    user: axum::Extension<CurrentUser>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let id = posts::create(&state.db, &user.user).await?;
    // The editor compares it with the page's after a form save.
    let revision_id = posts::get_for_edit(&state.db, &user.user, id)
        .await?
        .revision
        .id;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "edit_url": format!("/admin/posts/{id}/edit"),
            "revision_id": revision_id,
        })),
    ))
}

#[derive(Deserialize)]
struct AutosaveBody {
    title: String,
    content_json: Box<RawValue>,
}

async fn autosave(
    State(state): State<AppState>,
    _csrf: CsrfHeader,
    user: axum::Extension<CurrentUser>,
    id: Result<Path<i64>, PathRejection>,
    body: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Path(id) = id.map_err(|_| ApiError::not_found())?;
    // A body over the limit fails here; anything else unreadable is a bad request.
    let bytes = body.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::too_large()
        } else {
            ApiError::bad_request()
        }
    })?;
    let parsed: AutosaveBody =
        serde_json::from_slice(&bytes).map_err(|_| ApiError::bad_request())?;
    let saved_at = posts::autosave(
        &state.db,
        &user.user,
        id,
        &parsed.title,
        parsed.content_json.get(),
    )
    .await?;
    Ok(Json(json!({"saved_at": saved_at})))
}
