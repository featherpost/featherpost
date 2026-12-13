//! Import of Markdown and HTML uploads, under Posts: step 1 uploads a file
//! (the browser zips folders and several files first), step 2 shows the
//! report (entry file, image references, added images), step 3 creates the
//! draft and opens it. The work is done by `services::import`; uploads are
//! streamed to the session folder, never held in memory.

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use minijinja::value::Serde;
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::services::import::{
    self, ImportParts, Kind, Report, ReportState, SessionDir, UploadFile,
};
use crate::services::{ServiceError, html_posts, media, settings, staging};
use crate::web::admin::settings::size_label;
use crate::web::admin::themes::message;
use crate::web::admin::{Page, disk_full_text, locale_for, render_page};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};
use crate::web::upload::ImportUpload;
use crate::web::upload_file::{CsrfUploadToFile, Saved};

/// Request body limit of an import upload: past
/// [`import::IMPORT_UPLOAD_MAX`] the file is refused, but the rest of the
/// body is read and dropped up to this limit so the browser shows the
/// message rather than a reset connection.
#[allow(clippy::cast_possible_truncation)] // 101 MiB fits every usize we build for.
const UPLOAD_LIMIT: usize = import::IMPORT_UPLOAD_MAX as usize + 1024 * 1024;

/// What the plain file input of step 1 accepts.
const ACCEPT: &str = ".md,.markdown,.html,.htm,.zip";
/// What the "Choose files" input accepts (several files, zipped by the
/// browser): posts, zips and images.
const ACCEPT_FILES: &str = ".md,.markdown,.html,.htm,.zip,.png,.jpg,.jpeg,.gif,.webp";
/// What the add-missing-images input accepts.
const ACCEPT_IMAGES: &str = ".png,.jpg,.jpeg,.gif,.webp,.zip";
/// Image types checked against the image size limit in the browser.
const IMAGE_EXTENSIONS: &str = "png jpg jpeg gif webp";
/// Most files the browser puts in one zip (the zip limit).
const MAX_FILES: usize = 2000;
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
}

#[derive(Deserialize)]
pub(crate) struct EntryForm {
    entry: String,
}

#[derive(Deserialize)]
pub(crate) struct Empty {}

/// What every handler passes along to render a page.
struct Ctx<'a> {
    state: &'a AppState,
    headers: &'a HeaderMap,
    current: &'a CurrentUser,
    csrf: &'a CsrfToken,
}

impl Ctx<'_> {
    fn locale(&self) -> Locale {
        locale_for(self.headers, Some(self.current))
    }
}

/// The import service's parts, with the site's time zone for dates in
/// front matter.
async fn parts(state: &AppState) -> Result<ImportParts<'_>, AppError> {
    let site = settings::site(&state.db).await?;
    Ok(state.import_parts(site.timezone))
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
    render_upload(&ctx, StatusCode::OK, None, notice, false).await
}

/// `POST /admin/import`: write the upload into a new session, analyse it,
/// then show the report. A refusal shows step 1 again with the reason.
async fn upload(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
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
        return render_upload(&ctx, status, Some(error), None, true).await;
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
            match import::start(&parts, user, permit, session, file, skipped).await {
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

fn report_url(id: &str) -> String {
    format!("/admin/import/{id}")
}

async fn render_upload(
    ctx: &Ctx<'_>,
    status: StatusCode,
    error: Option<String>,
    notice: Option<&'static str>,
    disk_full: bool,
) -> Result<Response, AppError> {
    let parts = parts(ctx.state).await?;
    let sessions: Vec<Value> = import::open_sessions(&parts, &ctx.current.user)
        .await?
        .into_iter()
        .map(|s| {
            context! {
                url => report_url(&s.id),
                cancel_url => format!("{}/cancel", report_url(&s.id)),
                name => s.name,
                fallback => fallback_time(&s.created_at),
                created_at => s.created_at,
            }
        })
        .collect();
    let mut keep: Vec<&str> = import::MARKDOWN_BUNDLE_EXTENSIONS.to_vec();
    keep.extend(
        html_posts::ALLOWED_EXTENSIONS
            .iter()
            .filter(|e| !import::MARKDOWN_BUNDLE_EXTENSIONS.contains(e)),
    );
    let page = Page {
        template: "import_upload.html",
        active: "posts",
        user: Some(ctx.current),
        csrf: Some(&ctx.csrf.value),
        extra: context! {
            error => error,
            disk_full => disk_full,
            notice => notice,
            sessions => sessions,
            accept => ACCEPT,
            accept_files => ACCEPT_FILES,
            keep => keep.join(" "),
            accepted => import::ACCEPTED_EXTENSIONS.join(" "),
            images => IMAGE_EXTENSIONS,
            max_bytes => import::IMPORT_UPLOAD_MAX,
            max_image => media::IMAGE_MAX,
            max_files => MAX_FILES,
            max_session => import::MAX_OPEN_SESSIONS,
        },
    };
    let html = render_page(ctx.state, ctx.headers, page).await?;
    Ok(ctx.csrf.attach((status, html).into_response()))
}

/// `YYYY-MM-DD HH:MM` (UTC), shown until the browser formats the time.
fn fallback_time(rfc3339: &str) -> String {
    rfc3339
        .chars()
        .take(16)
        .collect::<String>()
        .replace('T', " ")
}

/// The import's 404 page: unknown, expired, cancelled or another user's
/// session, with a way back to step 1.
async fn not_found(ctx: &Ctx<'_>) -> Result<Response, AppError> {
    let page = Page {
        template: "error.html",
        active: "posts",
        user: Some(ctx.current),
        csrf: None,
        extra: context! {
            status => 404,
            signed_in => true,
            title_key => "import.gone_title",
            body_key => "import.gone_body",
            back_href => "/admin/import",
            back_key => "import.start_new",
        },
    };
    let html = render_page(ctx.state, ctx.headers, page).await?;
    Ok((StatusCode::NOT_FOUND, html).into_response())
}

/// The draft an import made: the editor, or the HTML post's page.
fn post_url(created: &import::Created) -> String {
    match created.kind {
        Kind::Markdown => format!("/admin/posts/{}/edit", created.post_id),
        Kind::Html => format!("/admin/posts/{}/html", created.post_id),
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

/// Step 2 for session `id` with `status` and an optional message about
/// added images; the post when confirmed; the import 404 page when gone.
async fn show_report(
    ctx: &Ctx<'_>,
    id: &str,
    status: StatusCode,
    error: Option<String>,
    disk_full: bool,
) -> Result<Response, AppError> {
    let parts = parts(ctx.state).await?;
    match import::report(&parts, &ctx.current.user, id).await {
        Ok(ReportState::Open(report)) => {
            render_report(ctx, id, &report, status, error, disk_full).await
        }
        Ok(ReportState::Confirmed(created)) => {
            Ok(Redirect::to(&post_url(&created)).into_response())
        }
        Err(ServiceError::NotFound) => not_found(ctx).await,
        Err(err) => Err(err.into()),
    }
}

async fn render_report(
    ctx: &Ctx<'_>,
    id: &str,
    report: &Report,
    status: StatusCode,
    error: Option<String>,
    disk_full: bool,
) -> Result<Response, AppError> {
    let rows: Vec<Value> = report
        .images
        .iter()
        .map(|row| {
            context! {
                reference => &row.reference,
                found => &row.found,
                result_key => row.outcome.key(),
                tone => if row.outcome.found() {
                    "found"
                } else if row.outcome.boxed() {
                    "missing"
                } else {
                    "other"
                },
            }
        })
        .collect();
    // Where each missing image was looked for, once each.
    // Images that can be added: missing ones, and files whose check
    // failed (an added file of the same name replaces them).
    let (mut missing, mut unusable): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    for row in &report.images {
        let (list, path) = match row.outcome {
            import::Outcome::Missing => (
                &mut missing,
                row.resolved.as_deref().unwrap_or(&row.reference),
            ),
            import::Outcome::Invalid | import::Outcome::TooLarge => match &row.found {
                Some(found) => (&mut unusable, found.as_str()),
                None => continue,
            },
            _ => continue,
        };
        if !list.iter().any(|m| m == path) {
            list.push(path.to_string());
        }
    }
    let base = report_url(id);
    let page = Page {
        template: "import_report.html",
        active: "posts",
        user: Some(ctx.current),
        csrf: Some(&ctx.csrf.value),
        extra: context! {
            report => Value::from(Serde(report)),
            kind_key => match report.kind {
                Kind::Markdown => "import.kind_markdown",
                Kind::Html => "import.kind_html",
            },
            size => size_label(report.size_bytes),
            rows => rows,
            missing => missing,
            unusable => unusable,
            error => error,
            disk_full => disk_full,
            entry_url => format!("{base}/entry"),
            files_url => format!("{base}/files"),
            confirm_url => format!("{base}/confirm"),
            cancel_url => format!("{base}/cancel"),
            accept_images => ACCEPT_IMAGES,
            keep => import::ADD_EXTENSIONS.join(" "),
            images => IMAGE_EXTENSIONS,
            max_bytes => import::IMPORT_UPLOAD_MAX,
            max_image => media::IMAGE_MAX,
            max_files => MAX_FILES,
        },
    };
    let html = render_page(ctx.state, ctx.headers, page).await?;
    Ok(ctx.csrf.attach((status, html).into_response()))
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

/// `POST /admin/import/{id}/confirm`: create the draft and open it.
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
        Ok(()) => Ok(Redirect::to("/admin/import?notice=cancelled").into_response()),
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
