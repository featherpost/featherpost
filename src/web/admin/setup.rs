//! First-run setup: create the administrator with the one-time token from the log.

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use minijinja::context;
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::services::{self, ServiceError};
use crate::web::cookies;
use crate::web::extract::{CsrfForm, CsrfToken};

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin/setup", get(show_setup).post(create_admin))
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
struct SetupForm {
    token: String,
    username: String,
    display_name: String,
    password: String,
    password_confirm: String,
    site_title: String,
}

/// Setup exists only while no account does, and only with the right token.
async fn setup_allowed(state: &AppState, token: &str) -> Result<bool, AppError> {
    Ok(services::auth::needs_setup(&state.db).await? && state.setup_token_matches(token))
}

async fn show_setup(
    State(state): State<AppState>,
    Query(query): Query<TokenQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let token = query.token.unwrap_or_default();
    if !setup_allowed(&state, &token).await? {
        return Err(AppError::NotFound);
    }
    let html = render(&state, &headers, &csrf.value, &token, None, None).await?;
    Ok(csrf.attach(html.into_response()))
}

async fn create_admin(
    State(state): State<AppState>,
    headers: HeaderMap,
    csrf: CsrfToken,
    CsrfForm(form): CsrfForm<SetupForm>,
) -> Result<Response, AppError> {
    if !setup_allowed(&state, &form.token).await? {
        return Err(AppError::NotFound);
    }
    let result = if form.password == form.password_confirm {
        services::auth::setup_admin(
            &state.db,
            &form.username,
            &form.display_name,
            &form.password,
            &form.site_title,
        )
        .await
    } else {
        Err(ServiceError::PasswordMismatch)
    };
    match result {
        Ok(session) => {
            state.clear_setup_token();
            // Setup writes the site title, shown on every public page.
            state.pages.clear();
            tracing::info!(user_id = session.user_id, "first-run setup completed");
            Ok((
                [(
                    header::SET_COOKIE,
                    cookies::session_cookie(state.cfg.mode, &session.token),
                )],
                Redirect::to("/admin"),
            )
                .into_response())
        }
        Err(ServiceError::AlreadySetUp) => Err(AppError::NotFound),
        Err(err) => match super::form_error_key(&err) {
            Some(key) => {
                let html = render(
                    &state,
                    &headers,
                    &csrf.value,
                    &form.token,
                    Some(key),
                    Some(&form),
                )
                .await?;
                Ok(csrf.attach((StatusCode::UNPROCESSABLE_ENTITY, html).into_response()))
            }
            None => Err(err.into()),
        },
    }
}

async fn render(
    state: &AppState,
    headers: &HeaderMap,
    csrf: &str,
    token: &str,
    error: Option<&str>,
    form: Option<&SetupForm>,
) -> Result<axum::response::Html<String>, AppError> {
    let page = super::Page {
        template: "setup.html",
        active: "",
        user: None,
        csrf: Some(csrf),
        extra: context! {
            token => token,
            error => error,
            username => form.map(|f| f.username.as_str()),
            display_name => form.map(|f| f.display_name.as_str()),
            site_title => form.map(|f| f.site_title.as_str()),
        },
    };
    super::render_page(state, headers, page).await
}
