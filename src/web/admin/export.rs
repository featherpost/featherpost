//! `/admin/export`: download a full copy of the blog as one `.zip`. The
//! page shows what the copy holds; its form asks for the password again
//! and answers with the zip, streamed while it is made.

use std::time::Instant;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::{self, Locale};
use crate::services;
use crate::services::ServiceError;
use crate::services::backup::{BackupError, connect, export, manifest};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};

use super::{Page, locale_for, render_page};

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin/export", get(show).post(download))
}

#[derive(Deserialize)]
struct NoticeQuery {
    notice: Option<String>,
}

#[derive(Deserialize)]
struct ExportForm {
    current_password: String,
}

/// What the page shows besides the copy itself: an error on the password
/// card, the busy notice, and the status to answer with.
#[derive(Default)]
struct Messages {
    /// Catalog key of the password error.
    password_error: Option<&'static str>,
    locked_minutes: Option<u64>,
    /// Catalog key of an error that stopped the copy before it began.
    error: Option<String>,
    busy_notice: bool,
}

/// `GET /admin/export`.
async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<NoticeQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let messages = Messages {
        busy_notice: query.notice.as_deref() == Some("busy"),
        ..Messages::default()
    };
    render(&state, &headers, &current, &csrf, StatusCode::OK, messages).await
}

/// `POST /admin/export`: check the password, take the backup turn and
/// stream the zip. A busy turn goes back to the page with `?notice=busy`.
async fn download(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<ExportForm>,
) -> Result<Response, AppError> {
    // Limited like the account forms: both check the current password.
    let keys = [format!("user:{}", current.user.id)];
    if let Err(remaining) = state.limiter.attempt(&keys, Instant::now()) {
        let messages = Messages {
            password_error: Some("login.locked"),
            locked_minutes: Some(remaining.as_secs().div_ceil(60).max(1)),
            ..Messages::default()
        };
        return render(
            &state,
            &headers,
            &current,
            &csrf,
            StatusCode::TOO_MANY_REQUESTS,
            messages,
        )
        .await;
    }
    let checked =
        services::users::verify_password(&state.db, current.user.id, &form.current_password).await;
    if !matches!(checked, Err(ServiceError::InvalidCredentials)) {
        state.limiter.succeed(&keys);
    }
    match checked {
        Ok(()) => {}
        Err(ServiceError::InvalidCredentials) => {
            let messages = Messages {
                password_error: Some("error.current_password"),
                ..Messages::default()
            };
            return render(&state, &headers, &current, &csrf, StatusCode::OK, messages).await;
        }
        Err(err) => return Err(err.into()),
    }

    let job = match export::begin(&state.backup_parts(), &current.user).await {
        Ok(job) => job,
        Err(BackupError::Busy) => {
            return Ok(Redirect::to("/admin/export?notice=busy").into_response());
        }
        Err(err) => {
            tracing::warn!(code = err.code(), "the export did not start");
            let messages = Messages {
                error: Some(format!("backup.error.{}", err.code())),
                ..Messages::default()
            };
            return render(&state, &headers, &current, &csrf, StatusCode::OK, messages).await;
        }
    };

    let disposition = format!("attachment; filename=\"{}\"", job.file_name);
    let (sender, body) = export::channel();
    tokio::spawn(export::run(
        state.owned_backup_parts(),
        job,
        sender,
        export::STALL_LIMIT,
    ));
    let mut res = Body::new(body).into_response();
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(|err| AppError::Internal(err.into()))?,
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}

/// The page, with the copy's estimate and the form.
async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    status: StatusCode,
    messages: Messages,
) -> Result<Response, AppError> {
    let locale = locale_for(headers, Some(current));
    let estimate = export::estimate(&state.cfg)
        .await
        .map_err(|err| AppError::Internal(err.into()))?;
    let progress = connect::progress(&state.backup_parts())
        .await
        .map_err(AppError::Internal)?;
    let page = Page {
        template: "export.html",
        active: "storage",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "more",
            size => i18n::format_bytes(locale, estimate.bytes),
            files => group_digits(locale, estimate.files),
            // The name a copy made now would have.
            file_name => export::file_name(&manifest::stamp(jiff::Timestamp::now())),
            encrypted => state.cfg.backup.passphrase.is_some(),
            busy => progress.running,
            busy_notice => messages.busy_notice || progress.running,
            password_error => messages.password_error,
            locked_minutes => messages.locked_minutes,
            error => messages.error.map(Value::from),
        },
    };
    let html = render_page(state, headers, page).await?;
    let mut res = csrf.attach(html.into_response());
    *res.status_mut() = status;
    Ok(res)
}

/// `3.204` (Vietnamese) or `3,204`.
fn group_digits(locale: Locale, n: u64) -> String {
    let sep = match locale {
        Locale::Vi => '.',
        Locale::En => ',',
    };
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(d);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_are_grouped_by_locale() {
        assert_eq!(group_digits(Locale::Vi, 0), "0");
        assert_eq!(group_digits(Locale::Vi, 999), "999");
        assert_eq!(group_digits(Locale::Vi, 3204), "3.204");
        assert_eq!(group_digits(Locale::En, 1_234_567), "1,234,567");
    }
}
