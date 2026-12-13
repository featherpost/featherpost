//! API version 1: the router, the error type and the session check.

use std::borrow::Cow;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::app::AppState;
use crate::render::i18n::{self, Locale};
use crate::services::ServiceError;
use crate::web::middleware::{clear_page_cache, session_user};

mod media;
mod posts;

/// Largest request body any v1 endpoint reads.
pub(crate) const MAX_BODY_BYTES: usize = 3 * 1024 * 1024;

pub(crate) fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .merge(posts::routes())
        .merge(media::routes())
        // Inside the session check: only signed-in writes clear the cache.
        .route_layer(from_fn_with_state(state.clone(), clear_page_cache))
        .route_layer(from_fn_with_state(state.clone(), require_api_session))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// An error answer: `{"error": {"code": "...", "message": "..."}}`.
#[derive(Debug)]
pub(crate) struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    message: Cow<'static, str>,
    /// The used percent of the data disk, sent with `disk_full`.
    percent: Option<u8>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message: Cow::Borrowed(message),
            percent: None,
        }
    }

    pub fn bad_request() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "The request body is not valid.",
        )
    }

    pub fn csrf() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "csrf",
            "The CSRF token is missing or wrong.",
        )
    }

    /// Another upload holds the app-wide upload slot (503).
    pub fn upload_busy() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "upload_busy",
            "Another upload is in progress. Try again in a moment.",
        )
    }

    pub fn too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "The request body is too large.",
        )
    }

    /// The data disk is at the blocked level (`percent` used): uploads are
    /// refused (507). The body carries `percent` next to `code`.
    pub fn disk_full(percent: u8) -> Self {
        Self {
            percent: Some(percent),
            ..Self::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "disk_full",
                "The disk is almost full. Free some space under Storage to upload again.",
            )
        }
    }

    fn unauthenticated() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Sign in to continue.",
        )
    }
}

impl From<ServiceError> for ApiError {
    fn from(err: ServiceError) -> Self {
        match err {
            ServiceError::NotFound => Self::not_found(),
            ServiceError::Conflict("in_trash") => Self::new(
                StatusCode::CONFLICT,
                "in_trash",
                "This post is in the trash.",
            ),
            ServiceError::BackupRunning => Self::new(
                StatusCode::CONFLICT,
                "backup_running",
                "A backup is running. Try again when it finishes.",
            ),
            ServiceError::Conflict(_) => Self::new(
                StatusCode::CONFLICT,
                "conflict",
                "This changed in the meantime. Reload and try again.",
            ),
            ServiceError::InvalidInput(key) => {
                let (status, code) = match key {
                    // A document over `render::doc::MAX_JSON_BYTES`.
                    "error.post_content_too_large" => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
                    "error.post_content" => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_content"),
                    _ => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_input"),
                };
                Self {
                    status,
                    code,
                    message: Cow::Borrowed(
                        i18n::translate(Locale::En, key).unwrap_or("The input is not valid."),
                    ),
                    percent: None,
                }
            }
            ServiceError::DiskFull { percent } => Self::disk_full(percent),
            ServiceError::Internal(err) => {
                tracing::error!(error = ?err, "api request failed");
                Self::internal()
            }
            // Setup, sign-in, password and upload errors: no v1 endpoint
            // calls a service that returns them, so one arriving here is a
            // bug on the server, not a bad request. Logged, answered
            // without detail.
            ServiceError::AlreadySetUp
            | ServiceError::Refused { .. }
            | ServiceError::InvalidCredentials
            | ServiceError::OtherAdminExists(_)
            | ServiceError::Password(_)
            | ServiceError::PasswordMismatch => {
                // No detail: `OtherAdminExists` carries an account name.
                tracing::error!("unexpected setup, sign-in or upload error in the api");
                Self::internal()
            }
        }
    }
}

/// This version's answer to a request the shared same-origin check refused
/// (`web::api` swaps the check's plain-text 403 for it).
pub(crate) fn same_origin_rejected() -> Response {
    ApiError::csrf().into_response()
}

/// Fallback for unknown `/api/v1/...` paths.
async fn not_found() -> ApiError {
    ApiError::not_found()
}

impl ApiError {
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Not found.")
    }

    fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Something went wrong. Please try again.",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut error = json!({"code": self.code, "message": self.message});
        if let Some(percent) = self.percent {
            error["percent"] = json!(percent);
        }
        let body = json!({ "error": error });
        (self.status, axum::Json(body)).into_response()
    }
}

/// Require a valid session. Unlike the admin pages, never redirect: answer 401 JSON.
async fn require_api_session(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    match session_user(&state, req.headers()).await {
        Ok(Some(current)) => {
            req.extensions_mut().insert(current);
            next.run(req).await
        }
        Ok(None) => ApiError::unauthenticated().into_response(),
        Err(err) => ApiError::from(err).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_no_v1_endpoint_returns_are_internal() {
        for err in [
            ServiceError::AlreadySetUp,
            ServiceError::InvalidCredentials,
            ServiceError::PasswordMismatch,
            ServiceError::OtherAdminExists("a@b.c".to_string()),
        ] {
            let api = ApiError::from(err);
            assert_eq!(
                (api.status, api.code),
                (StatusCode::INTERNAL_SERVER_ERROR, "internal")
            );
        }
        assert_eq!(ApiError::from(ServiceError::NotFound).code, "not_found");
    }

    #[test]
    fn backup_running_has_its_own_code() {
        let api = ApiError::from(ServiceError::BackupRunning);
        assert_eq!(
            (api.status, api.code),
            (StatusCode::CONFLICT, "backup_running")
        );
        assert!(api.message.contains("Try again"));
    }
}
