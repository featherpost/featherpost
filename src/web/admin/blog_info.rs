//! Blog › Blog info: the form with the blog's name, description, language
//! and time zone. The section is drawn by `blog.rs`.

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::{Value, context};
use serde::Deserialize;

use super::blog::{Messages, Section, render};
use crate::app::AppState;
use crate::error::AppError;
use crate::services;
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};

#[derive(Deserialize)]
pub(super) struct SiteForm {
    title: String,
    description: String,
    language: String,
    timezone: String,
}

/// The values typed in a refused form.
pub(super) struct SiteValues {
    title: String,
    description: String,
    language: String,
    timezone: String,
}

pub(super) async fn save_site(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<SiteForm>,
) -> Result<Response, AppError> {
    let input = services::settings::SiteInput {
        title: &form.title,
        description: &form.description,
        language: &form.language,
        timezone: &form.timezone,
    };
    match services::settings::save_site(&state.db, &current.user, &input).await {
        Ok(()) => Ok(Redirect::to("/admin/blog/info?saved=site").into_response()),
        Err(err) => {
            let key = super::form_error_key(&err).ok_or(err)?;
            let messages = Messages {
                site_error: Some(key),
                site_values: Some(SiteValues {
                    title: form.title,
                    description: form.description,
                    language: form.language,
                    timezone: form.timezone,
                }),
                ..Messages::default()
            };
            let status = StatusCode::UNPROCESSABLE_ENTITY;
            render(
                &state,
                &headers,
                &current,
                &csrf,
                status,
                Section::Info,
                false,
                messages,
            )
            .await
        }
    }
}

/// The form's values: what was typed, else the stored ones.
pub(super) fn site_context(site: &services::settings::Site, typed: Option<SiteValues>) -> Value {
    let values = typed.unwrap_or_else(|| SiteValues {
        title: site.title.clone(),
        description: site.description.clone(),
        language: site.language.code().to_string(),
        timezone: site.timezone_name.clone(),
    });
    context! {
        title => values.title,
        description => values.description,
        language => values.language,
        timezone => values.timezone,
    }
}
