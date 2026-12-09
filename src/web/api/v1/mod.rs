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
use crate::services::{self, ServiceError};
use crate::web::cookies;
use crate::web::extract::CurrentUser;

mod posts;

/// Largest request body any v1 endpoint reads.
pub(crate) const MAX_BODY_BYTES: usize = 3 * 1024 * 1024;

pub(crate) fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .merge(posts::routes())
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
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message: Cow::Borrowed(message),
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

    pub fn too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "The request body is too large.",
        )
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
            ServiceError::NotFound | ServiceError::AlreadySetUp => {
                Self::new(StatusCode::NOT_FOUND, "not_found", "Not found.")
            }
            ServiceError::Conflict("in_trash") => Self::new(
                StatusCode::CONFLICT,
                "in_trash",
                "This post is in the trash.",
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
                }
            }
            ServiceError::Internal(err) => {
                tracing::error!(error = ?err, "api request failed");
                Self::internal()
            }
            // Not reachable from v1 endpoints; answer without detail.
            ServiceError::InvalidCredentials
            | ServiceError::OtherAdminExists(_)
            | ServiceError::Password(_)
            | ServiceError::PasswordMismatch => Self::bad_request(),
        }
    }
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
        let body = json!({"error": {"code": self.code, "message": self.message}});
        (self.status, axum::Json(body)).into_response()
    }
}

/// Require a valid session. Unlike the admin pages, never redirect: answer 401 JSON.
async fn require_api_session(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let token = cookies::read(req.headers(), cookies::names(state.cfg.mode).session);
    if let Some(token) = token {
        match services::auth::current_user(&state.db, &token).await {
            Ok(Some(user)) => {
                req.extensions_mut().insert(CurrentUser { user, token });
                return next.run(req).await;
            }
            Ok(None) => {}
            Err(err) => return ApiError::from(err).into_response(),
        }
    }
    ApiError::unauthenticated().into_response()
}
