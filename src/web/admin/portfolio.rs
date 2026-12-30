//! `/admin/portfolio`: the portfolio, its PDF (upload, replace, remove, say
//! it is still right), its own domain and its two links with the blog. Uploading the page's
//! content is the import's (`import.rs`, `target=portfolio`).

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use super::blog_about::{DeleteForm, Empty, address, date_of, page_status};
use super::import_pages::{PORTFOLIO_URL, drop_context};
use super::posts::{preview_link, public_base, status_key};
use super::settings::size_label;
use super::themes::message;
use super::{Page, render_page};
use crate::app::AppState;
use crate::config::DeployMode;
use crate::error::AppError;
use crate::services::import::Target;
use crate::services::portfolio::{self, Content, Links, PDF_MAX, Pdf, PdfShown};
use crate::services::{self, ServiceError, posts};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};
use crate::web::temp_upload::save_upload;
use crate::web::upload::{CvUpload, UploadKind};
use crate::web::upload_file::CsrfUploadToFile;
use fp_theme::BUILTIN_NAME;

/// Request body limit of a PDF upload: past [`PDF_MAX`] the file is
/// refused, but the rest of the body is read and dropped up to this limit
/// so the browser shows the message rather than a reset connection.
const UPLOAD_LIMIT: usize = CvUpload::MAX_BYTES + 1024 * 1024;

/// The PDF card: where its forms come back to, so the answer is in view on
/// a phone.
const PDF_CARD: &str = "#cv-pdf";
/// The same for the links card.
const LINKS_CARD: &str = "#links";
/// The same for the address card.
const HOST_CARD: &str = "#address";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/portfolio", get(show))
        .route("/admin/portfolio/publish", get(to_screen).post(publish))
        .route("/admin/portfolio/unpublish", post(unpublish))
        .route("/admin/portfolio/preview", post(preview))
        .route("/admin/portfolio/delete", get(to_screen).post(delete))
        .route("/admin/portfolio/links", get(to_screen).post(set_links))
        .route("/admin/portfolio/host", get(to_screen).post(set_host))
        .route(
            "/admin/portfolio/pdf",
            get(to_screen)
                .post(upload_pdf)
                .layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/admin/portfolio/pdf/remove", post(remove_pdf))
        .route("/admin/portfolio/pdf/confirm", post(confirm_pdf))
        .route("/admin/portfolio/pdf/label", get(to_screen).post(set_label))
}

#[derive(Deserialize)]
struct ShowQuery {
    saved: Option<String>,
    /// Ask before deleting the page.
    delete: Option<String>,
}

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

/// The links form: a switch that is off sends nothing. `page` is the post
/// the tab showed as the page; a form without it is refused like an old
/// tab's.
#[derive(Deserialize)]
struct LinksForm {
    #[serde(default)]
    page: i64,
    to_blog: Option<String>,
    in_menu: Option<String>,
}

impl From<ShownForm> for PdfShown {
    fn from(form: ShownForm) -> Self {
        Self {
            sha256: form.pdf,
            content_changed_at: form.changed_at,
        }
    }
}

/// The address form.
#[derive(Deserialize)]
struct HostForm {
    #[serde(default)]
    host: String,
}

/// Where readers find the portfolio: its own domain, or `/portfolio` of the
/// blog.
pub(super) async fn public_address(state: &AppState) -> Result<String, AppError> {
    Ok(portfolio::own_host(&state.cfg, &state.db)
        .await?
        .map_or_else(
            || format!("{}/portfolio", public_base(state)),
            |host| format!("https://{host}/"),
        ))
}

/// Notices and errors of the screen.
#[derive(Default)]
struct Messages {
    /// Catalog key of the notice about the page.
    saved: Option<&'static str>,
    /// Catalog key of the notice about the PDF, shown in its card.
    pdf_saved: Option<&'static str>,
    /// Catalog key of the notice about the links, shown in their card.
    links_saved: Option<&'static str>,
    /// Catalog key of the notice about the address, shown in its card.
    host_saved: Option<&'static str>,
    /// A refused domain, ready to show, and what was typed.
    host_error: Option<(String, String)>,
    /// Why the page was not published, ready to show.
    page_error: Option<String>,
    /// A refused PDF, ready to show.
    pdf_error: Option<String>,
    /// `pdf_error` is the disk-full refusal (shown with a link).
    pdf_disk_full: bool,
    /// The button text typed in a refused form, shown again.
    label_typed: Option<String>,
    /// Ask before deleting the page (`?delete`): the dialog is drawn over
    /// the screen.
    ask_delete: bool,
}

impl Messages {
    /// The notice of a `?saved=` value; none for an unknown one.
    fn from_query(saved: Option<&str>) -> Self {
        let mut messages = Self::default();
        let (place, key) = match saved {
            Some("replaced") => (&mut messages.saved, "about.saved_replaced"),
            Some("cancelled") => (&mut messages.saved, "about.saved_cancelled"),
            Some("published") => (&mut messages.saved, "about.saved_published"),
            Some("unpublished") => (&mut messages.saved, "about.saved_unpublished"),
            Some("deleted") => (&mut messages.saved, "portfolio.saved_deleted"),
            Some("changed") => (&mut messages.saved, "portfolio.changed"),
            Some("links") => (&mut messages.links_saved, "portfolio.saved_links"),
            Some("host") => (&mut messages.host_saved, "portfolio.saved_host"),
            Some("pdf") => (&mut messages.pdf_saved, "portfolio.saved_pdf"),
            Some("pdf_removed") => (&mut messages.pdf_saved, "portfolio.saved_pdf_removed"),
            Some("pdf_confirmed") => (&mut messages.pdf_saved, "portfolio.saved_pdf_confirmed"),
            Some("pdf_changed") => (&mut messages.pdf_saved, "portfolio.pdf_changed"),
            Some("pdf_label") => (&mut messages.pdf_saved, "portfolio.saved_pdf_label"),
            _ => return messages,
        };
        *place = Some(key);
        messages
    }
}

/// 303 to the screen with `rest` (empty, a query or an anchor).
fn back(rest: &str) -> Response {
    Redirect::to(&format!("{PORTFOLIO_URL}{rest}")).into_response()
}

/// A refusal is a page at the form's own address: reloading that address
/// leads back here.
async fn to_screen() -> Response {
    back("")
}

/// The post that is the page; `NotFound` while there is none.
async fn page_id(state: &AppState, current: &CurrentUser) -> Result<i64, AppError> {
    let overview = portfolio::overview(&state.portfolio_parts(), &current.user).await?;
    Ok(overview.content.ok_or(AppError::NotFound)?.post_id)
}

async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<ShowQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let messages = Messages {
        ask_delete: query.delete.is_some(),
        ..Messages::from_query(query.saved.as_deref())
    };
    render(&state, &headers, &current, &csrf, StatusCode::OK, messages).await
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
        // Published or replaced in the meantime: the screen shows the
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
/// When another page took its place meanwhile, nothing changes and the
/// screen says so.
async fn delete(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<DeleteForm>,
) -> Result<Response, AppError> {
    match portfolio::delete_page(&state.portfolio_parts(), &current.user, form.page).await {
        Ok(()) => Ok(back("?saved=deleted")),
        Err(ServiceError::Conflict("portfolio_changed")) => Ok(back("?saved=changed")),
        Err(err) => Err(err.into()),
    }
}

/// Save both links. When the page the tab showed is gone or another took
/// its place, nothing changes and the screen says so.
async fn set_links(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(form): CsrfForm<LinksForm>,
) -> Result<Response, AppError> {
    let links = Links {
        to_blog: form.to_blog.is_some(),
        in_menu: form.in_menu.is_some(),
    };
    let parts = state.portfolio_parts();
    match portfolio::set_links(&parts, &current.user, form.page, links).await {
        Ok(()) => Ok(back(&format!("?saved=links{LINKS_CARD}"))),
        Err(ServiceError::Conflict("portfolio_changed")) => Ok(back("?saved=changed")),
        Err(err) => Err(err.into()),
    }
}

/// Save the page's own domain; a refused one stays in the field.
async fn set_host(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<HostForm>,
) -> Result<Response, AppError> {
    let parts = state.portfolio_parts();
    match portfolio::set_host(&parts, &state.cfg, &current.user, &form.host).await {
        Ok(()) => Ok(back(&format!("?saved=host{HOST_CARD}"))),
        Err(ServiceError::Refused { key, .. }) => {
            let locale = super::locale_for(&headers, Some(&current));
            let messages = Messages {
                host_error: Some((super::text(locale, key), form.host)),
                ..Messages::default()
            };
            refused(&state, &headers, &current, &csrf, messages).await
        }
        Err(err) => Err(err.into()),
    }
}

/// Store or replace the PDF. A refused file shows the screen again with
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
                let parts = state.portfolio_parts();
                match portfolio::set_pdf(&parts, &current.user, &file.name, &file.path).await {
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
    let done = portfolio::remove_pdf(&state.portfolio_parts(), &current.user, &shown).await;
    pdf_answer(done, "pdf_removed")
}

/// Set the download button's text (empty: the default one). A refused
/// text shows the screen again with the reason in the PDF card.
async fn set_label(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<LabelForm>,
) -> Result<Response, AppError> {
    match portfolio::set_pdf_label(&state.portfolio_parts(), &current.user, &form.label).await {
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
    let done = portfolio::confirm_pdf(&state.portfolio_parts(), &current.user, &shown).await;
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

/// The screen with status 422 and the reason.
async fn refused(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    messages: Messages,
) -> Result<Response, AppError> {
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    render(state, headers, current, csrf, status, messages).await
}

async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    status: StatusCode,
    messages: Messages,
) -> Result<Response, AppError> {
    let overview = portfolio::overview(&state.portfolio_parts(), &current.user).await?;
    let site = services::settings::site(&state.db).await?;
    let own = portfolio::own_host(&state.cfg, &state.db).await?;
    let content = match &overview.content {
        Some(content) => {
            let url = public_address(state).await?;
            let shown = match &own {
                Some(host) => host.clone(),
                None => address(state, headers, "/portfolio"),
            };
            Some(content_context(content, overview.links, shown, url))
        }
        None => None,
    };
    let (host_error, host_typed) = messages.host_error.unzip();
    let label = overview.pdf.as_ref().and_then(|pdf| pdf.label.as_deref());
    let page = Page {
        template: "portfolio.html",
        active: "portfolio",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "more",
            page => content,
            pdf => overview.pdf.as_ref().map(pdf_context),
            // Sent back by the PDF forms (see `ShownForm`).
            changed_at => overview.content_changed_at.as_deref().unwrap_or_default(),
            pdf_max => PDF_MAX,
            label_max => portfolio::LABEL_MAX,
            // A PDF gone from the disk is not offered to readers.
            has_pdf => overview.pdf.as_ref().is_some_and(|pdf| !pdf.missing),
            // What the page's button says in the blog's language.
            button_text => label.unwrap_or(portfolio::default_label(site.language)),
            // What the field shows: a refused text as typed, else the stored one.
            label_value => messages.label_typed.as_deref().or(label),
            default_label => portfolio::default_label(site.language),
            to_blog => overview.links.to_blog,
            in_menu => overview.links.in_menu,
            blog_name => site.title,
            own_theme => state.theme().name() != BUILTIN_NAME,
            saved => messages.saved,
            pdf_saved => messages.pdf_saved,
            links_saved => messages.links_saved,
            // One address answers for every host in local mode: no domains.
            can_have_host => state.cfg.mode != DeployMode::Local,
            blog_address => address(state, headers, "/portfolio"),
            own_host => own,
            host_value => host_typed.or(overview.host),
            host_saved => messages.host_saved,
            host_error => host_error,
            page_error => messages.page_error,
            pdf_error => messages.pdf_error,
            pdf_disk_full => messages.pdf_disk_full,
            // Only with a page to delete.
            ask_delete => messages.ask_delete && overview.content.is_some(),
            // The drop zone (import_drop.html), shared with step 1 of the import.
            dest => "portfolio",
            in_section => true,
            error => Value::from(()),
            disk_full => false,
            ..drop_context(Target::Portfolio)
        },
    };
    let html = render_page(state, headers, page).await?;
    Ok(csrf.attach((status, html).into_response()))
}

fn content_context(content: &Content, links: Links, address: String, url: String) -> Value {
    context! {
        id => content.post_id,
        title => &content.title,
        name => content.source_name.as_ref().unwrap_or(&content.title),
        published => content.published,
        status_key => status_key(page_status(content.published)),
        address => address,
        where_key => match (content.published, links.in_menu) {
            (false, _) => "portfolio.where_draft",
            (true, true) => "portfolio.where_menu",
            (true, false) => "portfolio.where_no_menu",
        },
        // Built from host names and a fixed path: nothing to escape.
        public_url => Value::from_safe_string(url),
        edit_url => Value::from_safe_string(format!("/admin/posts/{}/html", content.post_id)),
        changed_at => &content.changed_at,
        changed_date => date_of(&content.changed_at),
        version => content.version,
        file_count => content.file_count,
        size => size_label(u64::try_from(content.size_bytes).unwrap_or(0)),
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
        from_about => pdf.from_about,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::i18n::{Locale, translate};

    #[test]
    fn every_saved_value_has_its_text() {
        for value in [
            "replaced",
            "cancelled",
            "published",
            "unpublished",
            "deleted",
            "changed",
            "links",
            "host",
            "pdf",
            "pdf_removed",
            "pdf_confirmed",
            "pdf_changed",
            "pdf_label",
        ] {
            let messages = Messages::from_query(Some(value));
            let key = messages
                .saved
                .or(messages.pdf_saved)
                .or(messages.links_saved)
                .or(messages.host_saved)
                .unwrap();
            for locale in [Locale::En, Locale::Vi] {
                assert!(translate(locale, key).is_some(), "{key}");
            }
        }
        let unknown = Messages::from_query(Some("logo"));
        assert!(unknown.saved.is_none() && unknown.pdf_saved.is_none());
    }
}
