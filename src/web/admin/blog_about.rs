//! Blog › About: start the About page, publish or unpublish it, preview it,
//! delete it, and its PDF (upload, replace, remove, say it is still right). Uploading
//! the page's content is the import's (`import.rs`, `target=about`). The
//! section is drawn by `blog.rs` with what [`about_context`] gives it.

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use super::blog::{self, Section};
use super::import_pages::{ABOUT_URL, drop_context};
use super::posts::{preview_link, public_base, status_key};
use super::settings::size_label;
use super::themes::message;
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::services::about::{self, Content, Overview, PDF_MAX, Pdf, PdfShown};
use crate::services::{ServiceError, posts};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};
use crate::web::temp_upload::save_upload;
use crate::web::upload::{CvUpload, UploadKind};
use crate::web::upload_file::CsrfUploadToFile;

/// Request body limit of a PDF upload: past [`PDF_MAX`] the file is
/// refused, but the rest of the body is read and dropped up to this limit
/// so the browser shows the message rather than a reset connection.
const UPLOAD_LIMIT: usize = CvUpload::MAX_BYTES + 1024 * 1024;

/// The PDF card in the section: where its forms come back to, so the answer
/// is in view on a phone.
const PDF_CARD: &str = "#cv-pdf";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/blog/about/write", post(write))
        .route("/admin/blog/about/publish", get(to_section).post(publish))
        .route("/admin/blog/about/unpublish", post(unpublish))
        .route("/admin/blog/about/preview", post(preview))
        .route("/admin/blog/about/delete", get(to_section).post(delete))
        .route(
            "/admin/blog/about/pdf",
            get(to_section)
                .post(upload_pdf)
                .layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/admin/blog/about/pdf/remove", post(remove_pdf))
        .route("/admin/blog/about/pdf/confirm", post(confirm_pdf))
        .route(
            "/admin/blog/about/pdf/label",
            get(to_section).post(set_label),
        )
}

#[derive(Deserialize)]
struct Empty {}

/// The hidden fields of the PDF forms: what their tab showed. A form from
/// before they existed lacks them and is refused like an old tab's.
#[derive(Deserialize)]
struct ShownForm {
    #[serde(default)]
    pdf: String,
    #[serde(default)]
    changed_at: String,
}

/// The field of the button text form.
#[derive(Deserialize)]
struct LabelForm {
    #[serde(default)]
    label: String,
}

/// The hidden field of the delete form: the post the tab showed as the
/// page. A form without it is refused like an old tab's.
#[derive(Deserialize)]
struct DeleteForm {
    #[serde(default)]
    page: i64,
}

impl From<ShownForm> for PdfShown {
    fn from(form: ShownForm) -> Self {
        Self {
            sha256: form.pdf,
            content_changed_at: form.changed_at,
        }
    }
}

/// Notices and errors of the section.
#[derive(Default)]
pub(super) struct Messages {
    /// Catalog key of the notice about the page.
    saved: Option<&'static str>,
    /// Catalog key of the notice about the PDF, shown in its card.
    pdf_saved: Option<&'static str>,
    /// Why the page was not published, ready to show.
    page_error: Option<String>,
    /// A refused PDF, ready to show.
    pdf_error: Option<String>,
    /// `pdf_error` is the disk-full refusal (shown with a link).
    pdf_disk_full: bool,
    /// The button text typed in a refused form, shown again.
    label_typed: Option<String>,
    /// Ask before deleting the page (`?delete`): the dialog is drawn over
    /// the section.
    ask_delete: bool,
}

impl Messages {
    /// The notice of a `?saved=` value; none for an unknown one.
    pub(super) fn from_query(saved: Option<&str>) -> Self {
        let (saved, pdf_saved) = match saved {
            Some("replaced") => (Some("about.saved_replaced"), None),
            Some("cancelled") => (Some("about.saved_cancelled"), None),
            Some("published") => (Some("about.saved_published"), None),
            Some("unpublished") => (Some("about.saved_unpublished"), None),
            Some("deleted") => (Some("about.saved_deleted"), None),
            Some("delete_changed") => (Some("about.delete_changed"), None),
            Some("pdf") => (None, Some("about.saved_pdf")),
            Some("pdf_removed") => (None, Some("about.saved_pdf_removed")),
            Some("pdf_confirmed") => (None, Some("about.saved_pdf_confirmed")),
            Some("pdf_changed") => (None, Some("about.pdf_changed")),
            Some("pdf_label") => (None, Some("about.saved_pdf_label")),
            _ => (None, None),
        };
        Self {
            saved,
            pdf_saved,
            ..Self::default()
        }
    }

    /// With the confirmation of "Delete page" drawn when `ask`.
    pub(super) fn asking_delete(self, ask: bool) -> Self {
        Self {
            ask_delete: ask,
            ..self
        }
    }
}

/// 303 to the section with `rest` (empty, a query or an anchor).
fn back(rest: &str) -> Response {
    Redirect::to(&format!("{ABOUT_URL}{rest}")).into_response()
}

/// A refusal is a page at the form's own address: reloading that address
/// leads back here.
async fn to_section() -> Response {
    back("")
}

/// The post that is the page; `NotFound` while there is none.
async fn page_id(state: &AppState, current: &CurrentUser) -> Result<i64, AppError> {
    let overview = about::overview(&state.about_parts(), &current.user).await?;
    Ok(overview.content.ok_or(AppError::NotFound)?.post_id)
}

/// Start the page with an empty draft and open the editor; the page that
/// exists already, if any.
async fn write(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let id = about::start_blank(&state.about_parts(), &current.user).await?;
    Ok(Redirect::to(&format!("/admin/posts/{id}/edit")).into_response())
}

async fn publish(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let id = page_id(&state, &current).await?;
    match posts::publish(&state.db, &current.user, id).await {
        Ok(()) => Ok(back("?saved=published")),
        // Published or replaced in the meantime: the section shows the
        // page as it is now.
        Err(ServiceError::Conflict(_)) => Ok(back("")),
        Err(ServiceError::InvalidInput(key)) => {
            let locale = super::locale_for(&headers, Some(&current));
            let messages = Messages {
                page_error: Some(super::text(locale, key)),
                ..Messages::default()
            };
            refused(&state, &headers, &current, &csrf, messages).await
        }
        Err(err) => Err(err.into()),
    }
}

async fn unpublish(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let id = page_id(&state, &current).await?;
    match posts::unpublish(&state.db, &current.user, id).await {
        Ok(()) => Ok(back("?saved=unpublished")),
        Err(ServiceError::Conflict(_)) => Ok(back("")),
        Err(err) => Err(err.into()),
    }
}

/// Send the browser to a signed, short-lived link to the page.
async fn preview(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Redirect, AppError> {
    let id = page_id(&state, &current).await?;
    Ok(Redirect::to(&preview_link(&state, &current, id).await?))
}

/// Delete the page the tab showed: to the trash, and its PDF for good.
/// Back to the empty section; when another page took its place meanwhile,
/// nothing changes and the section says so.
async fn delete(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<DeleteForm>,
) -> Result<Response, AppError> {
    match about::delete_page(&state.about_parts(), &current.user, form.page).await {
        Ok(()) => Ok(back("?saved=deleted")),
        Err(ServiceError::Conflict("about_changed")) => Ok(back("?saved=delete_changed")),
        Err(err) => Err(err.into()),
    }
}

/// Store or replace the PDF. A refused file shows the section again with
/// the reason in the PDF card; the stored PDF stays.
async fn upload_pdf(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    mut upload: CsrfUploadToFile<CvUpload>,
) -> Result<Response, AppError> {
    let locale = super::locale_for(&headers, Some(&current));
    let error = if let Some(percent) = upload.disk_full {
        super::disk_full_text(locale, percent)
    } else {
        match save_upload(&state, "cv", &mut upload).await? {
            Err(key) => message(locale, key, None),
            // `file` lives until the service, which reads it, has answered.
            Ok(file) => {
                let parts = state.about_parts();
                match about::set_pdf(&parts, &current.user, &file.name, &file.path).await {
                    Ok(()) => return Ok(back(&format!("?saved=pdf{PDF_CARD}"))),
                    Err(ServiceError::Refused { key, detail }) => {
                        message(locale, key, detail.as_deref())
                    }
                    Err(err) => return Err(err.into()),
                }
            }
        }
    };
    let messages = Messages {
        pdf_error: Some(error),
        pdf_disk_full: upload.disk_full.is_some(),
        ..Messages::default()
    };
    refused(&state, &headers, &current, &csrf, messages).await
}

async fn remove_pdf(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<ShownForm>,
) -> Result<Response, AppError> {
    let shown = PdfShown::from(form);
    let done = about::remove_pdf(&state.about_parts(), &current.user, &shown).await;
    pdf_answer(done, "pdf_removed")
}

/// Set the download button's text (empty: the theme's own). A refused
/// text shows the section again with the reason in the PDF card.
async fn set_label(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<LabelForm>,
) -> Result<Response, AppError> {
    match about::set_pdf_label(&state.about_parts(), &current.user, &form.label).await {
        Ok(()) => Ok(back(&format!("?saved=pdf_label{PDF_CARD}"))),
        Err(ServiceError::Refused { key, .. }) => {
            let locale = super::locale_for(&headers, Some(&current));
            let messages = Messages {
                pdf_error: Some(super::text(locale, key)),
                label_typed: Some(form.label),
                ..Messages::default()
            };
            refused(&state, &headers, &current, &csrf, messages).await
        }
        Err(err) => Err(err.into()),
    }
}

async fn confirm_pdf(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<ShownForm>,
) -> Result<Response, AppError> {
    let shown = PdfShown::from(form);
    let done = about::confirm_pdf(&state.about_parts(), &current.user, &shown).await;
    pdf_answer(done, "pdf_confirmed")
}

/// Back to the PDF card with the notice `saved`, or with the one saying
/// the PDF or the page changed in another tab (nothing was done).
fn pdf_answer(done: Result<(), ServiceError>, saved: &str) -> Result<Response, AppError> {
    match done {
        Ok(()) => Ok(back(&format!("?saved={saved}{PDF_CARD}"))),
        Err(ServiceError::Conflict("pdf_changed")) => {
            Ok(back(&format!("?saved=pdf_changed{PDF_CARD}")))
        }
        Err(err) => Err(err.into()),
    }
}

/// The section with status 422 and the reason.
async fn refused(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    about: Messages,
) -> Result<Response, AppError> {
    let messages = blog::Messages {
        about,
        ..blog::Messages::default()
    };
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    blog::render(
        state,
        headers,
        current,
        csrf,
        status,
        Section::About,
        false,
        messages,
    )
    .await
}

/// The line under "About" in the phone list of sections.
pub(super) fn summary(locale: Locale, overview: &Overview) -> String {
    let Some(content) = &overview.content else {
        return super::text(locale, "about.summary_none");
    };
    let pdf = if overview.pdf.is_some() {
        "about.summary_pdf"
    } else {
        "about.summary_no_pdf"
    };
    format!(
        "{} · {}",
        super::text(locale, status_key(page_status(content))),
        super::text(locale, pdf)
    )
}

/// The page's status: it is never scheduled.
fn page_status(content: &Content) -> &'static str {
    if content.published {
        "published"
    } else {
        "draft"
    }
}

/// What the section shows.
pub(super) fn about_context(
    state: &AppState,
    headers: &HeaderMap,
    overview: &Overview,
    messages: Messages,
) -> Value {
    let html = overview.content.as_ref().is_some_and(|c| c.kind == "html");
    // A PDF gone from the disk is not offered to readers.
    let has_pdf = overview.pdf.as_ref().is_some_and(|pdf| !pdf.missing);
    let label = overview.pdf.as_ref().and_then(|pdf| pdf.label.as_deref());
    context! {
        page => overview.content.as_ref().map(|c| content_context(state, headers, c)),
        pdf => overview.pdf.as_ref().map(pdf_context),
        // Sent back by the PDF forms (see `ShownForm`).
        changed_at => overview.content_changed_at.as_deref().unwrap_or_default(),
        pdf_max => PDF_MAX,
        label_max => about::LABEL_MAX,
        has_pdf => has_pdf,
        // What the field shows: a refused text as typed, else the stored one.
        label_value => messages.label_typed.as_deref().or(label),
        prints_own_css => html && !has_pdf,
        saved => messages.saved,
        pdf_saved => messages.pdf_saved,
        page_error => messages.page_error,
        pdf_error => messages.pdf_error,
        pdf_disk_full => messages.pdf_disk_full,
        // Only with a page to delete.
        ask_delete => messages.ask_delete && overview.content.is_some(),
        // The drop zone (import_drop.html), shared with step 1 of the import.
        about => true,
        in_section => true,
        error => Value::from(()),
        disk_full => false,
        ..drop_context()
    }
}

fn content_context(state: &AppState, headers: &HeaderMap, content: &Content) -> Value {
    let html = content.kind == "html";
    let place = if html { "html" } else { "edit" };
    let size = content.size_bytes.and_then(|n| u64::try_from(n).ok());
    context! {
        id => content.post_id,
        html => html,
        name => content.source_name.as_ref().unwrap_or(&content.title),
        published => content.published,
        status_key => status_key(page_status(content)),
        address => address(state, headers),
        // Built from the configuration and a number: nothing to escape.
        public_url => Value::from_safe_string(format!("{}/about", public_base(state))),
        edit_url => Value::from_safe_string(format!("/admin/posts/{}/{place}", content.post_id)),
        changed_at => &content.changed_at,
        changed_date => date_of(&content.changed_at),
        version => content.version,
        file_count => content.file_count,
        size => size.map(size_label),
    }
}

fn pdf_context(pdf: &Pdf) -> Value {
    context! {
        sha256 => &pdf.sha256,
        name => &pdf.name,
        size => size_label(u64::try_from(pdf.size).unwrap_or(0)),
        uploaded_at => &pdf.uploaded_at,
        uploaded_date => date_of(&pdf.uploaded_at),
        stale => pdf.stale,
        missing => pdf.missing,
    }
}

/// The page's address as people say it: the host and the path.
fn address(state: &AppState, headers: &HeaderMap) -> String {
    let origin = state
        .cfg
        .public_origin()
        .or_else(|| super::csp::admin_origin(state, headers))
        .unwrap_or_default();
    let host = origin.split_once("://").map_or("", |(_, host)| host);
    format!("{host}/about")
}

/// The date of a stored time, shown until the browser formats it.
fn date_of(rfc3339: &str) -> String {
    rfc3339.chars().take(10).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::i18n::translate;

    #[test]
    fn every_saved_value_has_its_text() {
        for value in [
            "replaced",
            "cancelled",
            "published",
            "unpublished",
            "deleted",
            "delete_changed",
            "pdf",
            "pdf_removed",
            "pdf_confirmed",
            "pdf_changed",
            "pdf_label",
        ] {
            let messages = Messages::from_query(Some(value));
            let key = messages.saved.or(messages.pdf_saved).unwrap();
            for locale in [Locale::En, Locale::Vi] {
                assert!(translate(locale, key).is_some(), "{key}");
            }
        }
        let unknown = Messages::from_query(Some("logo"));
        assert!(unknown.saved.is_none() && unknown.pdf_saved.is_none());
    }
}
