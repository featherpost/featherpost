//! Import of Markdown and HTML uploads, under Posts: step 1 uploads a file
//! (the browser zips folders and several files first), step 2 shows the
//! report (entry file, image references, added images), step 3 creates the
//! draft and opens it, or makes the upload the content of the About page
//! (`target=about`) and returns there. The work is done by
//! `services::import`; uploads are streamed to the session folder, never
//! held in memory.
//!
//! This file holds the routes and the handlers; the pages they answer with
//! are drawn by `import_pages.rs`.

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use serde::Deserialize;

use super::import_pages::{
    ABOUT_URL, Ctx, not_found, parts, post_url, render_upload, report_url, show_report,
};
use crate::app::AppState;
use crate::error::AppError;
use crate::services::import::{self, Kind, SessionDir, Target, UploadFile};
use crate::services::{ServiceError, staging};
use crate::web::admin::disk_full_text;
use crate::web::admin::themes::message;
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};
use crate::web::upload::ImportUpload;
use crate::web::upload_file::{CsrfUploadToFile, Saved};

/// Request body limit of an import upload: past
/// [`import::IMPORT_UPLOAD_MAX`] the file is refused, but the rest of the
/// body is read and dropped up to this limit so the browser shows the
/// message rather than a reset connection.
#[allow(clippy::cast_possible_truncation)] // 101 MiB fits every usize we build for.
const UPLOAD_LIMIT: usize = import::IMPORT_UPLOAD_MAX as usize + 1024 * 1024;

/// Largest count shown in the import notice; anything else in the query
/// is ignored.
const NOTICE_COUNT_MAX: u32 = 1_000_000;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/admin/import",
            get(upload_page)
                .post(upload)
                .layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/admin/import/{id}", get(report_page))
        .route("/admin/import/{id}/entry", post(set_entry))
        .route(
            "/admin/import/{id}/files",
            post(add_files).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/admin/import/{id}/confirm", post(confirm))
        .route("/admin/import/{id}/cancel", post(cancel))
}

#[derive(Deserialize)]
pub(crate) struct UploadQuery {
    notice: Option<String>,
    /// `about`: the upload is for the About page.
    target: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct EntryForm {
    entry: String,
}

#[derive(Deserialize)]
pub(crate) struct Empty {}

/// What an upload is for, from the `target` of the address or the form.
fn target_of(value: Option<&str>) -> Target {
    match value {
        Some("about") => Target::About,
        _ => Target::Post,
    }
}

/// `GET /admin/import`: step 1.
async fn upload_page(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<UploadQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    let notice =
        (query.notice.as_deref() == Some("cancelled")).then_some("import.notice_cancelled");
    let target = target_of(query.target.as_deref());
    render_upload(&ctx, StatusCode::OK, target, None, notice, false).await
}

/// `POST /admin/import`: write the upload into a new session, analyse it,
/// then show the report. A refusal shows step 1 again with the reason. The
/// target comes from the form's field, and also from the address the form
/// posts to: a body refused before its fields are read has no other sign.
/// From here on the session keeps it.
async fn upload(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<UploadQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
    mut upload: CsrfUploadToFile<ImportUpload>,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    let mut target = target_of(query.target.as_deref());
    if let Some(percent) = upload.disk_full {
        let error = disk_full_text(ctx.locale(), percent);
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        return render_upload(&ctx, status, target, Some(error), None, true).await;
    }
    let parts = parts(&state).await?;
    let permit = upload.take_permit().await;
    let user = &current.user;
    let saved = upload
        .save(async |name: &str| -> Result<_, ServiceError> {
            let (session, permit): (SessionDir, _) =
                import::new_session(&parts, user, permit).await?;
            match session.upload_path(name) {
                Ok(path) => Ok((path, (session, permit))),
                Err(err) => {
                    session.discard().await;
                    Err(err)
                }
            }
        })
        .await;
    let error = match saved {
        Saved::Done {
            file,
            fields,
            extra: (session, permit),
        } => {
            let field = fields.iter().find(|(name, _)| name == "target");
            if let Some((_, value)) = field {
                target = target_of(Some(value.as_str()));
            }
            let skipped: Vec<String> = fields
                .iter()
                .filter(|(name, _)| name == "skipped")
                .flat_map(|(_, value)| value.lines().map(str::to_string))
                .collect();
            let file = UploadFile {
                name: file.name,
                path: file.path,
                size: file.size,
                sha256: file.sha256,
            };
            match import::start(&parts, user, permit, session, file, skipped, target).await {
                Ok(id) => return Ok(Redirect::to(&report_url(&id)).into_response()),
                Err(err) => refusal(&ctx, err)?,
            }
        }
        Saved::Refused { key, .. } => message(ctx.locale(), key, None),
        Saved::Rejected(err) => refusal(&ctx, err)?,
        Saved::Failed {
            key,
            extra: (session, permit),
        } => {
            drop(permit);
            session.discard().await;
            message(ctx.locale(), key, None)
        }
        Saved::Broken {
            error,
            extra: (session, permit),
        } => {
            drop(permit);
            session.discard().await;
            return Err(AppError::Internal(anyhow::Error::from(error)));
        }
    };
    render_upload(
        &ctx,
        StatusCode::UNPROCESSABLE_ENTITY,
        target,
        Some(error),
        None,
        false,
    )
    .await
}

/// The message of a refused upload, or the error to answer with.
fn refusal(ctx: &Ctx<'_>, err: ServiceError) -> Result<String, AppError> {
    match err {
        ServiceError::Refused { key, detail } => Ok(message(ctx.locale(), key, detail.as_deref())),
        err => Err(err.into()),
    }
}

/// `GET /admin/import/{id}`: step 2, or the post once confirmed.
async fn report_page(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    show_report(&ctx, &id, StatusCode::OK, None, false).await
}

/// `POST /admin/import/{id}/entry`: analyse again with another entry file.
async fn set_entry(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<EntryForm>,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    let parts = parts(&state).await?;
    let permit = staging::upload_permit().await;
    match import::set_entry(&parts, &current.user, permit, &id, &form.entry).await {
        Ok(()) | Err(ServiceError::Conflict("confirmed")) => {
            Ok(Redirect::to(&report_url(&id)).into_response())
        }
        Err(ServiceError::NotFound) => not_found(&ctx).await,
        Err(ServiceError::Refused { key, detail }) => {
            let error = message(ctx.locale(), key, detail.as_deref());
            show_report(
                &ctx,
                &id,
                StatusCode::UNPROCESSABLE_ENTITY,
                Some(error),
                false,
            )
            .await
        }
        Err(err) => Err(err.into()),
    }
}

/// `POST /admin/import/{id}/files`: add missing images (one image or a
/// zip), then show the report again.
async fn add_files(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    mut upload: CsrfUploadToFile<ImportUpload>,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    if let Some(percent) = upload.disk_full {
        let error = disk_full_text(ctx.locale(), percent);
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        return show_report(&ctx, &id, status, Some(error), true).await;
    }
    let parts = parts(&state).await?;
    let permit = upload.take_permit().await;
    let user = &current.user;
    let saved = upload
        .save(async |name: &str| {
            import::added_upload_path(&parts, user, &id, name)
                .await
                .map(|path| (path, ()))
        })
        .await;
    let err = match saved {
        Saved::Done { file, .. } => {
            let file = UploadFile {
                name: file.name,
                path: file.path,
                size: file.size,
                sha256: file.sha256,
            };
            match import::add_files(&parts, user, permit, &id, file).await {
                Ok(()) => return Ok(Redirect::to(&report_url(&id)).into_response()),
                Err(err) => err,
            }
        }
        Saved::Refused { key, .. } | Saved::Failed { key, .. } => {
            drop(permit);
            ServiceError::Refused { key, detail: None }
        }
        Saved::Rejected(err) => {
            drop(permit);
            err
        }
        Saved::Broken { error, .. } => {
            return Err(AppError::Internal(anyhow::Error::from(error)));
        }
    };
    match err {
        ServiceError::Refused { key, detail } => {
            let error = message(ctx.locale(), key, detail.as_deref());
            show_report(
                &ctx,
                &id,
                StatusCode::UNPROCESSABLE_ENTITY,
                Some(error),
                false,
            )
            .await
        }
        // Confirmed meanwhile, or an HTML import: the report page says
        // where things stand.
        ServiceError::Conflict(_) => Ok(Redirect::to(&report_url(&id)).into_response()),
        ServiceError::NotFound => not_found(&ctx).await,
        err => Err(err.into()),
    }
}

/// `POST /admin/import/{id}/confirm`: create the draft and open it, or
/// return to the About page's section.
async fn confirm(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    let parts = parts(&state).await?;
    let permit = staging::upload_permit().await;
    match import::confirm(&parts, &current.user, permit, &id, ctx.locale()).await {
        Ok(created) => {
            // A Markdown confirm may have stored images.
            state.media_jobs.notify_one();
            if created.target == Target::About {
                let url = format!("{ABOUT_URL}?saved=replaced");
                return Ok(Redirect::to(&url).into_response());
            }
            let query = match created.kind {
                Kind::Markdown => format!(
                    "?saved=imported&stored={}&missing={}",
                    created.images_stored, created.images_missing
                ),
                Kind::Html => "?saved=imported".to_string(),
            };
            Ok(Redirect::to(&format!("{}{query}", post_url(&created))).into_response())
        }
        Err(ServiceError::NotFound) => not_found(&ctx).await,
        Err(err) => match on_report(err) {
            Ok((key, detail)) => {
                let error = message(ctx.locale(), key, detail.as_deref());
                show_report(
                    &ctx,
                    &id,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Some(error),
                    false,
                )
                .await
            }
            Err(err) => Err(err.into()),
        },
    }
}

/// A confirm error shown on step 2 as its message: a refusal, or details
/// the draft cannot take (`posts::create_imported`'s checks). Anything else
/// is given back.
fn on_report(err: ServiceError) -> Result<(&'static str, Option<String>), ServiceError> {
    match err {
        ServiceError::Refused { key, detail } => Ok((key, detail)),
        ServiceError::InvalidInput(key) => Ok((key, None)),
        err => Err(err),
    }
}

/// `POST /admin/import/{id}/cancel`: delete the session. The service waits
/// for the upload slot itself, so this form takes no slot.
async fn cancel(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    let parts = parts(&state).await?;
    match import::cancel(&parts, &current.user, &id).await {
        Ok(Target::Post) => Ok(Redirect::to("/admin/import?notice=cancelled").into_response()),
        Ok(Target::About) => Ok(Redirect::to(ABOUT_URL).into_response()),
        Err(ServiceError::NotFound) => not_found(&ctx).await,
        Err(err) => Err(err.into()),
    }
}

/// The counts of the import notice on the editor (`?stored=&missing=`):
/// both small whole numbers, else none.
pub(crate) fn notice_counts(stored: Option<&str>, missing: Option<&str>) -> Option<(u32, u32)> {
    let count = |value: Option<&str>| {
        let value = value?;
        if value.is_empty() || value.len() > 7 || !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        value.parse::<u32>().ok().filter(|n| *n <= NOTICE_COUNT_MAX)
    };
    Some((count(stored)?, count(missing)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::i18n::Locale;

    #[test]
    fn notice_counts_are_small_whole_numbers() {
        assert_eq!(notice_counts(Some("2"), Some("0")), Some((2, 0)));
        assert_eq!(
            notice_counts(Some("1000000"), Some("1")),
            Some((1_000_000, 1))
        );
        for bad in ["", "-1", "+1", "1.5", "99999999", "1e3", " 1", "x"] {
            assert_eq!(notice_counts(Some(bad), Some("1")), None, "{bad:?}");
            assert_eq!(notice_counts(Some("1"), Some(bad)), None, "{bad:?}");
        }
        assert_eq!(notice_counts(None, Some("1")), None);
        assert_eq!(notice_counts(Some("1"), None), None);
    }

    #[test]
    fn confirm_errors_the_draft_cannot_take_are_shown_on_step_two() {
        for key in [
            "error.post_content_too_large",
            "error.post_content",
            "error.post_tags",
            "error.post_title",
            "error.post_summary",
        ] {
            let (shown, detail) = on_report(ServiceError::InvalidInput(key)).unwrap();
            assert_eq!((shown, detail), (key, None));
            for locale in [Locale::En, Locale::Vi] {
                assert_ne!(message(locale, key, None), key, "{key} in {locale:?}");
            }
        }
        let refused = ServiceError::Refused {
            key: "error.import_too_long",
            detail: None,
        };
        assert_eq!(on_report(refused).unwrap(), ("error.import_too_long", None));
        assert!(matches!(
            on_report(ServiceError::Conflict("x")),
            Err(ServiceError::Conflict("x"))
        ));
    }
}
