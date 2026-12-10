//! Custom extractors: the signed-in user and CSRF-checked forms.

use std::marker::PhantomData;

use axum::body::to_bytes;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::SemaphorePermit;

use crate::app::AppState;
use crate::security::tokens;
use crate::services::staging;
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

fn forbidden() -> Response {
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

/// What a [`CsrfUpload`] accepts: the largest file and the catalog keys of
/// its refusals.
pub(crate) trait UploadKind {
    /// Largest file read, in bytes.
    const MAX_BYTES: usize;
    /// No file, or an empty one.
    const MISSING: &'static str;
    /// The file is over [`Self::MAX_BYTES`] (`{name}` is the file name).
    const TOO_LARGE: &'static str;
    /// The body went over the route limit before the file was reached.
    const TOO_LARGE_UNNAMED: &'static str;
    /// A heavy upload (unpacked on disk): it takes the app-wide upload
    /// slot ([`staging::upload_permit`]) before the body is read.
    const HEAVY: bool;
}

/// A logo or page icon: at most
/// [`site_images::MAX_BYTES`](crate::services::site_images::MAX_BYTES).
pub(crate) struct ImageUpload;

impl UploadKind for ImageUpload {
    const MAX_BYTES: usize = crate::services::site_images::MAX_BYTES;
    const MISSING: &'static str = "error.image_missing";
    const TOO_LARGE: &'static str = "error.image_too_large";
    const TOO_LARGE_UNNAMED: &'static str = "error.upload_too_large";
    const HEAVY: bool = false;
}

/// A theme zip: at most
/// [`THEME_ZIP_MAX`](crate::services::themes::THEME_ZIP_MAX).
pub(crate) struct ThemeUpload;

impl UploadKind for ThemeUpload {
    const MAX_BYTES: usize = crate::services::themes::THEME_ZIP_MAX;
    const MISSING: &'static str = "error.theme_missing";
    const TOO_LARGE: &'static str = "error.theme_too_large";
    const TOO_LARGE_UNNAMED: &'static str = "error.theme_too_large";
    const HEAVY: bool = true;
}

/// An HTML post: a `.html` / `.htm` page or a `.zip` bundle, at most
/// [`HTML_ZIP_MAX`](crate::services::html_posts::HTML_ZIP_MAX) (a single
/// page has a lower limit, checked by the service).
pub(crate) struct HtmlUpload;

impl UploadKind for HtmlUpload {
    const MAX_BYTES: usize = crate::services::html_posts::HTML_ZIP_MAX;
    const MISSING: &'static str = "error.html_missing";
    const TOO_LARGE: &'static str = "error.html_upload_too_large";
    const TOO_LARGE_UNNAMED: &'static str = "error.html_upload_too_large";
    const HEAVY: bool = true;
}

/// A `multipart/form-data` upload of one file: a `_csrf` field matching the
/// CSRF cookie, then a `file` field. A missing or wrong token is a 403; a
/// file problem is in `bytes` (`Err` holds a catalog key of `K`) so the
/// handler can show it on the page. The file is read up to `K::MAX_BYTES`
/// and no further: past that, the rest of the body is read and dropped (up
/// to the route's body limit) so the answer reaches the browser.
///
/// A heavy kind (`K::HEAVY`) first waits for the app-wide upload slot, so
/// at most one heavy body is read and unpacked at a time; the slot is in
/// `permit`, for the handler to pass to the service.
pub(crate) struct CsrfUpload<K: UploadKind = ImageUpload> {
    /// The file name the browser sent (may be empty).
    pub name: String,
    pub bytes: Result<Vec<u8>, &'static str>,
    /// The upload slot, taken before the body was read: `Some` for heavy
    /// kinds, `None` otherwise.
    pub permit: Option<SemaphorePermit<'static>>,
    kind: PhantomData<K>,
}

impl<K: UploadKind> FromRequest<AppState> for CsrfUpload<K> {
    type Rejection = Response;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        let permit = if K::HEAVY {
            Some(staging::upload_permit().await)
        } else {
            None
        };
        let mut upload = Self::read(req, state).await?;
        upload.permit = permit;
        Ok(upload)
    }
}

impl<K: UploadKind> CsrfUpload<K> {
    /// The upload slot for the service: the one taken before the body was
    /// read, else (a kind that is not heavy) one taken now.
    pub async fn take_permit(&mut self) -> SemaphorePermit<'static> {
        match self.permit.take() {
            Some(permit) => permit,
            None => staging::upload_permit().await,
        }
    }

    async fn read(req: Request, state: &AppState) -> Result<Self, Response> {
        let cookie = cookies::read(req.headers(), cookies::names(state.cfg.mode).csrf);
        let mut form = axum::extract::Multipart::from_request(req, state)
            .await
            .map_err(|_| forbidden())?;
        // A body far over the limit can fail before the token is read: say
        // the file is too large (no state changes without a valid token).
        let too_big = |err: &axum::extract::multipart::MultipartError| {
            err.status() == StatusCode::PAYLOAD_TOO_LARGE
        };
        // The token comes first, so nothing of the file is read without it.
        let sent = match form.next_field().await {
            Ok(Some(field)) if field.name() == Some("_csrf") => match field.text().await {
                Ok(text) => text,
                Err(err) if too_big(&err) => {
                    return Ok(Self::refused(String::new(), K::TOO_LARGE_UNNAMED));
                }
                Err(_) => return Err(forbidden()),
            },
            Err(err) if too_big(&err) => {
                return Ok(Self::refused(String::new(), K::TOO_LARGE_UNNAMED));
            }
            _ => return Err(forbidden()),
        };
        let valid = cookie.is_some_and(|cookie| tokens::constant_time_eq(&cookie, &sent));
        if !valid {
            return Err(forbidden());
        }
        let mut field = match form.next_field().await {
            Ok(Some(field)) if field.name() == Some("file") => field,
            _ => return Ok(Self::refused(String::new(), K::MISSING)),
        };
        let name = field.file_name().unwrap_or_default().to_string();
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if bytes.len() + chunk.len() > K::MAX_BYTES {
                        drop(bytes);
                        // Drain: answering mid-upload makes the server close
                        // the connection, which browsers show as a reset.
                        while let Ok(Some(_)) = field.chunk().await {}
                        while let Ok(Some(mut rest)) = form.next_field().await {
                            while let Ok(Some(_)) = rest.chunk().await {}
                        }
                        return Ok(Self::refused(name, K::TOO_LARGE));
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(err) if err.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                    return Ok(Self::refused(name, K::TOO_LARGE));
                }
                Err(_) => return Ok(Self::refused(name, K::MISSING)),
            }
        }
        if bytes.is_empty() {
            return Ok(Self::refused(name, K::MISSING));
        }
        Ok(Self {
            name,
            bytes: Ok(bytes),
            permit: None,
            kind: PhantomData,
        })
    }

    fn refused(name: String, key: &'static str) -> Self {
        Self {
            name,
            bytes: Err(key),
            permit: None,
            kind: PhantomData,
        }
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
