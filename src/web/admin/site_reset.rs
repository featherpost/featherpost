//! Settings › System › Reset to defaults: the confirm page with what is
//! cleared and kept, the backup gate and the typed site title, and the
//! form that runs the reset. Admins only; others get the admin 404.

use axum::Extension;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use jiff::Timestamp;
use jiff::civil::Date;
use minijinja::{Value, context};
use serde::Deserialize;

use super::backup_history::reason;
use super::backup_status::{self, relative_time};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::services::backup::{self, connect};
use crate::services::site_reset::{self, Gate, Preview};
use crate::services::{ServiceError, settings};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};

/// The confirm page's address; "Back up now" may return to it.
pub(super) const RESET_PATH: &str = "/admin/settings/reset";

#[derive(Deserialize)]
pub(super) struct NoticeQuery {
    /// What "Back up now" did.
    notice: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct ResetForm {
    #[serde(default)]
    title: String,
}

/// `GET /admin/settings/reset`.
pub(super) async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<NoticeQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let form = Form {
        notice: query.notice.as_deref(),
        ..Form::default()
    };
    render(&state, &headers, &current, &csrf, StatusCode::OK, form).await
}

/// `POST /admin/settings/reset`: on success back to Settings › System with
/// the notice; a refusal shows the page again with its message.
pub(super) async fn reset(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<ResetForm>,
) -> Result<Response, AppError> {
    match site_reset::reset(&state.reset_parts(), &current.user, &form.title).await {
        Ok(_) => Ok(Redirect::to("/admin/settings/system?saved=reset").into_response()),
        Err(ServiceError::InvalidInput(key)) => {
            let form = Form {
                error: Some(key),
                typed: &form.title,
                notice: None,
            };
            let status = StatusCode::UNPROCESSABLE_ENTITY;
            render(&state, &headers, &current, &csrf, status, form).await
        }
        Err(err) => Err(err.into()),
    }
}

/// What the request adds to the page: a refusal, the title as typed, the
/// "Back up now" notice.
#[derive(Default)]
struct Form<'a> {
    error: Option<&'static str>,
    typed: &'a str,
    notice: Option<&'a str>,
}

async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    status: StatusCode,
    form: Form<'_>,
) -> Result<Response, AppError> {
    let preview = site_reset::preview(&state.reset_parts(), &current.user).await?;
    let locale = super::locale_for(headers, Some(current));
    let gate = gate_context(state, locale, &preview).await?;
    let backup_message = backup_status::message(locale, None, form.notice)
        .map(|(is_error, text)| context! { is_error => is_error, text => text });
    let counts = &preview.counts;
    let views_since = preview
        .views_since
        .as_deref()
        .and_then(|day| day.parse::<Date>().ok())
        .map(|day| match locale {
            Locale::Vi => day.strftime("%d/%m/%Y").to_string(),
            _ => day.strftime("%Y-%m-%d").to_string(),
        });
    let blocked = preview.busy || preview.gate == Gate::NeedsBackup;
    // A backup asked for or running: the page follows it and loads again
    // when it ends, with the gate read anew.
    let polling = blocked
        && connect::progress(&state.backup_parts())
            .await
            .map_err(AppError::Internal)?
            .running;
    let page = super::Page {
        template: "site_reset.html",
        active: "settings",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            confirm_word => &preview.confirm_word,
            themes => counts.themes.len(),
            notifications => counts.notifications,
            audit_rows => counts.audit_rows,
            views_since => views_since,
            posts => preview.kept.posts,
            media => preview.kept.media,
            members => preview.kept.members,
            gate => gate,
            busy => preview.busy,
            blocked => blocked,
            polling => polling,
            backup_message => backup_message,
            error => form.error,
            typed => form.typed,
        },
    };
    let html = super::render_page(state, headers, page).await?;
    Ok(csrf.attach((status, html).into_response()))
}

/// The backup gate for the template: its `kind` (`ready`, `need`, `none`)
/// and the times and reasons its note shows.
async fn gate_context(
    state: &AppState,
    locale: Locale,
    preview: &Preview,
) -> Result<Value, AppError> {
    let parts = state.backup_parts();
    let now = Timestamp::now();
    let tz = settings::site(&state.db).await?.timezone;
    let when = |at: Timestamp| relative_time(locale, &tz, at, now, true);
    Ok(match &preview.gate {
        Gate::Ready { backup_at } => context! {
            kind => "ready",
            time => backup_at.map(when),
        },
        Gate::NeedsBackup => {
            let status = backup::status(&parts, now, None)
                .await
                .map_err(AppError::Internal)?;
            context! {
                kind => "need",
                time => status.last_success_at.map(when),
            }
        }
        Gate::NoBackup { failing } => {
            let failed = if *failing {
                backup::status(&parts, now, None)
                    .await
                    .map_err(AppError::Internal)?
                    .last_failed
            } else {
                None
            };
            let failed = failed.map(|run| {
                let time = run.started_at.parse::<Timestamp>().ok().map(when);
                context! { time => time, reason => reason(locale, run.error.as_deref()) }
            });
            context! {
                kind => "none",
                failing => *failing,
                failed => failed,
            }
        }
    })
}
