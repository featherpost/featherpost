//! Custom extractors: the signed-in user, path parameters, CSRF-checked
//! forms and headers, and the peer address. File uploads are in
//! `upload.rs` (in memory) and `upload_file.rs` (streamed to disk).

use axum::body::to_bytes;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::app::AppState;
use crate::security::tokens;
use crate::services::users::User;
use crate::web::cookies;

/// The signed-in user, put into the request extensions by the session layer.
#[derive(Clone)]
pub(crate) struct CurrentUser {
    pub user: User,
    /// The session cookie value.
    pub token: String,
}

/// Path parameters of an admin page. Unlike axum's `Path`, a value that does
/// not parse (`/admin/posts/abc/edit`) is a 404, not a 400: no such page.
pub(crate) struct PathParams<T>(pub T);

impl<T, S> FromRequestParts<S> for PathParams<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = crate::error::AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        axum::extract::Path::<T>::from_request_parts(parts, state)
            .await
            .map(|axum::extract::Path(value)| Self(value))
            .map_err(|rejection| {
                use axum::extract::path::ErrorKind;
                use axum::extract::rejection::PathRejection;
                // The route does not have the parameters the handler wants:
                // a wiring bug, not a missing page.
                let wiring = match &rejection {
                    PathRejection::MissingPathParams(_) => true,
                    PathRejection::FailedToDeserializePathParams(err) => {
                        matches!(err.kind(), ErrorKind::WrongNumberOfParameters { .. })
                    }
                    _ => false,
                };
                if wiring {
                    crate::error::AppError::Internal(anyhow::anyhow!(rejection.body_text()))
                } else {
                    crate::error::AppError::NotFound
                }
            })
    }
}

/// The CSRF token for forms on this page. When the visitor has none yet a
/// new one is made; the handler must then send [`CsrfToken::set_cookie`].
pub(crate) struct CsrfToken {
    pub value: String,
    pub is_new: bool,
    mode: crate::config::DeployMode,
}

impl CsrfToken {
    /// Add the `Set-Cookie` header to `res` when the token is new.
    pub fn attach(&self, mut res: Response) -> Response {
        if self.is_new {
            res.headers_mut().append(
                header::SET_COOKIE,
                cookies::csrf_cookie(self.mode, &self.value),
            );
        }
        res
    }
}

impl FromRequestParts<AppState> for CsrfToken {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let mode = state.cfg.mode;
        Ok(
            match cookies::read(&parts.headers, cookies::names(mode).csrf) {
                Some(value) => Self {
                    value,
                    is_new: false,
                    mode,
                },
                None => Self {
                    value: tokens::random_hex(),
                    is_new: true,
                    mode,
                },
            },
        )
    }
}

/// The body limit of admin forms.
pub(crate) const MAX_FORM_BYTES: usize = 64 * 1024;

/// A urlencoded form whose `_csrf` field matches the CSRF cookie, of at most
/// `LIMIT` bytes.
pub(crate) struct CsrfForm<T, const LIMIT: usize = MAX_FORM_BYTES>(pub T);

#[derive(Deserialize)]
struct CsrfField {
    #[serde(rename = "_csrf")]
    csrf: Option<String>,
}

pub(super) fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, "Forbidden").into_response()
}

impl<T: DeserializeOwned, const LIMIT: usize> FromRequest<AppState> for CsrfForm<T, LIMIT> {
    type Rejection = Response;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        let cookie = cookies::read(req.headers(), cookies::names(state.cfg.mode).csrf);
        let bytes = to_bytes(req.into_body(), LIMIT)
            .await
            .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Form too large").into_response())?;
        let field: CsrfField = serde_urlencoded::from_bytes(&bytes).map_err(|_| forbidden())?;
        let valid = match (cookie, field.csrf) {
            (Some(cookie), Some(sent)) => tokens::constant_time_eq(&cookie, &sent),
            _ => false,
        };
        if !valid {
            return Err(forbidden());
        }
        let form = serde_urlencoded::from_bytes(&bytes)
            .map_err(|_| (StatusCode::UNPROCESSABLE_ENTITY, "Invalid form").into_response())?;
        Ok(Self(form))
    }
}

/// Marker that the `X-CSRF-Token` header equals the CSRF cookie (JSON API).
pub(crate) struct CsrfHeader;

impl FromRequestParts<AppState> for CsrfHeader {
    type Rejection = crate::web::api::v1::ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let cookie = cookies::read(&parts.headers, cookies::names(state.cfg.mode).csrf);
        let sent = parts
            .headers
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok());
        match (cookie, sent) {
            (Some(cookie), Some(sent)) if tokens::constant_time_eq(&cookie, sent) => Ok(Self),
            _ => Err(crate::web::api::v1::ApiError::csrf()),
        }
    }
}

/// The TCP peer address, when the server was started with connect info.
pub(crate) struct PeerAddr(pub Option<std::net::SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for PeerAddr {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0);
        Ok(Self(peer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::routing::get;
    use tower::ServiceExt;

    async fn status(app: Router, uri: &str) -> StatusCode {
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        app.oneshot(req).await.unwrap().status()
    }

    #[tokio::test]
    async fn unparseable_value_is_not_found() {
        let app = Router::new().route("/p/{id}", get(|PathParams(_): PathParams<i64>| async {}));
        assert_eq!(status(app, "/p/abc").await, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn route_without_the_parameter_is_a_server_error() {
        // A handler wired to a route that has no such parameter is a bug in
        // the router, not a missing page.
        let app = Router::new().route("/p", get(|PathParams(_): PathParams<i64>| async {}));
        assert_eq!(status(app, "/p").await, StatusCode::INTERNAL_SERVER_ERROR);
    }
}
