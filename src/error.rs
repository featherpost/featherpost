//! Application errors and how they become HTTP responses.

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::services::ServiceError;
use crate::services::posts::Special;

/// Error returned by handlers. Internal details are logged, never shown.
#[derive(Debug)]
pub enum AppError {
    NotFound,
    BadRequest,
    /// The change conflicts with the current state (HTTP 409).
    Conflict,
    /// The post is a special page, which refuses the change (scheduling,
    /// the trash, tags, a cover, full screen): HTTP 409 with its own page.
    SpecialPage(Special),
    /// The request was understood but refused (HTTP 422), e.g. a theme
    /// that fails its checks; pages show the reason themselves.
    Unprocessable,
    /// The server is busy for a moment (HTTP 503), e.g. while the media
    /// job holds the image slot; the request can be sent again.
    Busy,
    Internal(anyhow::Error),
}

impl From<ServiceError> for AppError {
    fn from(err: ServiceError) -> Self {
        match err {
            ServiceError::NotFound | ServiceError::AlreadySetUp => Self::NotFound,
            ServiceError::Internal(err) => Self::Internal(err),
            ServiceError::Conflict("about_page") => Self::SpecialPage(Special::About),
            ServiceError::Conflict("portfolio_page") => Self::SpecialPage(Special::Portfolio),
            ServiceError::Conflict(_) | ServiceError::BackupRunning => Self::Conflict,
            ServiceError::Refused { .. } | ServiceError::DiskFull { .. } => Self::Unprocessable,
            // Handlers show these on their forms; reaching here means a form
            // forgot to, so answer without detail.
            ServiceError::InvalidCredentials
            | ServiceError::OtherAdminExists(_)
            | ServiceError::Password(_)
            | ServiceError::PasswordMismatch
            | ServiceError::InvalidInput(_) => Self::BadRequest,
        }
    }
}

impl From<crate::services::library::LibraryError> for AppError {
    /// Pages that show a refusal on their form match it first; here only
    /// what reaches the generic answer.
    fn from(err: crate::services::library::LibraryError) -> Self {
        use crate::services::library::LibraryError;
        match err {
            LibraryError::NotFound => Self::NotFound,
            LibraryError::InUse => Self::Conflict,
            LibraryError::AltTooLong | LibraryError::Image(_) => Self::Unprocessable,
            LibraryError::Busy(_) => Self::Busy,
            LibraryError::Internal(err) => Self::Internal(err),
        }
    }
}

impl From<fp_theme::ThemeError> for AppError {
    fn from(err: fp_theme::ThemeError) -> Self {
        Self::Internal(err.into())
    }
}

impl From<minijinja::Error> for AppError {
    fn from(err: minijinja::Error) -> Self {
        Self::Internal(err.into())
    }
}

/// Marks the 409 of [`AppError::SpecialPage`], so the admin's error page
/// can say what happened and lead to the page.
#[derive(Clone, Copy, Debug)]
pub struct SpecialPageConflict(pub Special);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let special = match self {
            Self::SpecialPage(page) => Some(page),
            _ => None,
        };
        let (status, text) = match self {
            Self::NotFound => (StatusCode::NOT_FOUND, "Not found"),
            Self::BadRequest => (StatusCode::BAD_REQUEST, "Bad request"),
            Self::Conflict => (
                StatusCode::CONFLICT,
                "This changed in the meantime. Reload and try again.",
            ),
            Self::SpecialPage(Special::About) => (
                StatusCode::CONFLICT,
                "This is now the About page, which cannot do this. Open Blog > About.",
            ),
            Self::SpecialPage(Special::Portfolio) => (
                StatusCode::CONFLICT,
                "This is now the portfolio, which cannot do this. Open Portfolio.",
            ),
            Self::Unprocessable => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "This was refused. Go back and check the form.",
            ),
            Self::Busy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "The server is busy for a moment. Try again shortly.",
            ),
            Self::Internal(err) => {
                tracing::error!(error = ?err, "request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Something went wrong. Please try again.",
                )
            }
        };
        let mut res = (
            status,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            text,
        )
            .into_response();
        if let Some(page) = special {
            res.extensions_mut().insert(SpecialPageConflict(page));
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use http_body_util::BodyExt;

    async fn body(err: AppError) -> (StatusCode, String) {
        let res = err.into_response();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn internal_error_hides_details() {
        let (status, text) = body(AppError::Internal(anyhow::anyhow!("secret sqlx detail"))).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!text.contains("secret"));
        assert_eq!(text, "Something went wrong. Please try again.");
    }

    #[tokio::test]
    async fn busy_is_503() {
        let (status, text) = body(AppError::Busy).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(text, "The server is busy for a moment. Try again shortly.");
    }

    #[tokio::test]
    async fn not_found_is_404() {
        let (status, text) = body(AppError::NotFound).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(text, "Not found");
    }

    #[tokio::test]
    async fn refused_theme_is_422() {
        let err = AppError::from(ServiceError::Refused {
            key: "error.theme_invalid",
            detail: Some("templates/post.html: secret".into()),
        });
        let (status, text) = body(err).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!text.contains("secret"));
    }

    #[tokio::test]
    async fn conflict_is_409() {
        let err = AppError::from(ServiceError::Conflict("slug_taken"));
        let (status, text) = body(err).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(!text.contains("slug_taken"));
    }
}
