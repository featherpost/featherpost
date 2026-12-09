//! Custom extractors: the signed-in user and CSRF-checked forms.

use axum::body::to_bytes;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::app::AppState;
use crate::repo::users::User;
use crate::security::tokens;
use crate::web::cookies;

/// The signed-in user, put into the request extensions by the session layer.
#[derive(Clone)]
pub(crate) struct CurrentUser {
    pub user: User,
    /// The session cookie value.
    pub token: String,
}

/// The CSRF token for forms on this page. When the visitor has none yet a
/// new one is made; the handler must then send [`CsrfToken::set_cookie`].
#[expect(dead_code, reason = "used by the setup and sign-in pages, added next")]
pub(crate) struct CsrfToken {
    pub value: String,
    pub is_new: bool,
    mode: crate::config::DeployMode,
}

#[expect(dead_code, reason = "used by the setup and sign-in pages, added next")]
impl CsrfToken {
    /// The `Set-Cookie` header to send when the token is new.
    pub fn set_cookie(&self) -> Option<(HeaderName, HeaderValue)> {
        self.is_new.then(|| {
            (
                header::SET_COOKIE,
                cookies::csrf_cookie(self.mode, &self.value),
            )
        })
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

const MAX_FORM_BYTES: usize = 64 * 1024;

/// A urlencoded form whose `_csrf` field matches the CSRF cookie.
pub(crate) struct CsrfForm<T>(pub T);

#[derive(Deserialize)]
struct CsrfField {
    #[serde(rename = "_csrf")]
    csrf: Option<String>,
}

fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, "Forbidden").into_response()
}

impl<T: DeserializeOwned> FromRequest<AppState> for CsrfForm<T> {
    type Rejection = Response;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        let cookie = cookies::read(req.headers(), cookies::names(state.cfg.mode).csrf);
        let bytes = to_bytes(req.into_body(), MAX_FORM_BYTES)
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
