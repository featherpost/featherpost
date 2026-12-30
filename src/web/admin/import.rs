//! Import of Markdown and HTML uploads, under Posts: step 1 uploads a file
//! (the browser zips folders and several files first), step 2 shows the
//! report (entry file, image references, added images), step 3 creates the
//! draft and opens it, or makes the upload the content of the About page
//! (`target=about`) and returns there. The work is done by
//! `services::import`; uploads are streamed to the session folder, never
//! held in memory.
//!
//! This file holds the routes and the handlers, except step 3's confirm
//! (`import_confirm.rs`); the pages they answer with are drawn by
//! `import_pages.rs`.

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use serde::Deserialize;

use super::import_confirm::confirm;
use super::import_pages::{
    Ctx, not_found, parts, render_upload, report_url, show_report, special_url,
};
use crate::app::AppState;
use crate::error::AppError;
use crate::services::import::{self, SessionDir, Target, UploadFile};
use crate::services::posts::Special;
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
    /// `about`, `portfolio`: the upload is for that page.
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
        Some("portfolio") => Target::Portfolio,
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
            // A PDF is the CV, which has its own card in Portfolio.
            if let Some(page) = target.page().filter(|_| is_pdf(name)) {
                return Err(ServiceError::Refused {
                    key: match page {
                        Special::About => "error.import_about_pdf",
                        Special::Portfolio => "error.import_portfolio_pdf",
                    },
                    detail: Some(base_name(name).to_string()),
                });
            }
            let (session, permit): (SessionDir, _) =
                import::new_session(&parts, user, permit).await?;
            match session.upload_path(name) {
                Ok(path) => Ok((path, (session, permit))),
                Err(err) => {
                    session.discard().await;
                    Err(match err {
                        // The portfolio takes HTML only.
                        ServiceError::Refused {
                            key: "error.import_type",
                            detail,
                        } if target == Target::Portfolio => ServiceError::Refused {
                            key: "error.import_type_html",
                            detail,
                        },
                        err => err,
                    })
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

/// The last part of an upload's path, as the browser sent it.
fn base_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}

/// `name` ends in `.pdf`, in any case.
fn is_pdf(name: &str) -> bool {
    base_name(name)
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("pdf"))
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
        Ok(target) => {
            let url = match target.page() {
                None => "/admin/import?notice=cancelled".to_string(),
                Some(page) => format!("{}?saved=cancelled", special_url(page)),
            };
            Ok(Redirect::to(&url).into_response())
        }
        Err(ServiceError::NotFound) => not_found(&ctx).await,
        Err(err) => Err(err.into()),
    }
}
