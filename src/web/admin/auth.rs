//! Sign-in and sign-out.

use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::post;
use axum::{Extension, Router};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::services;
use crate::web::cookies;
use crate::web::extract::{CsrfForm, CurrentUser};

/// Routes that need a session.
pub(crate) fn protected_routes() -> Router<AppState> {
    Router::new().route("/admin/logout", post(logout))
}

#[derive(Deserialize)]
struct Empty {}

async fn logout(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    services::auth::sign_out(&state.db, &current.token, current.user.id).await?;
    Ok((
        [(
            header::SET_COOKIE,
            cookies::clear_session_cookie(state.cfg.mode),
        )],
        Redirect::to("/admin/login"),
    )
        .into_response())
}
