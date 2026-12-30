//! Blog › About: start the About page, publish or unpublish it, preview it
//! and delete it. Uploading the page's content is the import's (`import.rs`,
//! `target=about`). The section is drawn by `blog.rs` with what
//! [`about_context`] gives it.

use axum::extract::State;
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
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::services::about::{self, Content, Overview};
use crate::services::import::Target;
use crate::services::{ServiceError, posts};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/blog/about/write", post(write))
        .route("/admin/blog/about/publish", get(to_section).post(publish))
        .route("/admin/blog/about/unpublish", post(unpublish))
        .route("/admin/blog/about/preview", post(preview))
        .route("/admin/blog/about/delete", get(to_section).post(delete))
}

#[derive(Deserialize)]
pub(super) struct Empty {}

/// The hidden field of the delete form: the post the tab showed as the
/// page. A form without it is refused like an old tab's.
#[derive(Deserialize)]
pub(super) struct DeleteForm {
    #[serde(default)]
    pub(super) page: i64,
}

/// Notices and errors of the section.
#[derive(Default)]
pub(super) struct Messages {
    /// Catalog key of the notice about the page.
    saved: Option<&'static str>,
    /// Why the page was not published, ready to show.
    page_error: Option<String>,
    /// Ask before deleting the page (`?delete`): the dialog is drawn over
    /// the section.
    ask_delete: bool,
}

impl Messages {
    /// The notice of a `?saved=` value; none for an unknown one.
    pub(super) fn from_query(saved: Option<&str>) -> Self {
        let saved = match saved {
            Some("replaced") => Some("about.saved_replaced"),
            Some("cancelled") => Some("about.saved_cancelled"),
            Some("published") => Some("about.saved_published"),
            Some("unpublished") => Some("about.saved_unpublished"),
            Some("deleted") => Some("about.saved_deleted"),
            Some("delete_changed") => Some("about.delete_changed"),
            _ => None,
        };
        Self {
            saved,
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

/// Delete the page the tab showed: to the trash.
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
    super::text(locale, status_key(page_status(content.published)))
}

/// The page's status: it is never scheduled.
pub(super) fn page_status(published: bool) -> &'static str {
    if published { "published" } else { "draft" }
}

/// What the section shows.
pub(super) fn about_context(
    state: &AppState,
    headers: &HeaderMap,
    overview: &Overview,
    messages: Messages,
) -> Value {
    context! {
        page => overview.content.as_ref().map(|c| content_context(state, headers, c)),
        saved => messages.saved,
        page_error => messages.page_error,
        // Only with a page to delete.
        ask_delete => messages.ask_delete && overview.content.is_some(),
        // The drop zone (import_drop.html), shared with step 1 of the import.
        dest => "about",
        in_section => true,
        error => Value::from(()),
        disk_full => false,
        ..drop_context(Target::About)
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
        status_key => status_key(page_status(content.published)),
        address => address(state, headers, "/about"),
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

/// The address of `path` as people say it: the host and the path.
pub(super) fn address(state: &AppState, headers: &HeaderMap, path: &str) -> String {
    let origin = state
        .cfg
        .public_origin()
        .or_else(|| super::csp::admin_origin(state, headers))
        .unwrap_or_default();
    let host = origin.split_once("://").map_or("", |(_, host)| host);
    format!("{host}{path}")
}

/// The date of a stored time, shown until the browser formats it.
pub(super) fn date_of(rfc3339: &str) -> String {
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
        ] {
            let messages = Messages::from_query(Some(value));
            let key = messages.saved.unwrap();
            for locale in [Locale::En, Locale::Vi] {
                assert!(translate(locale, key).is_some(), "{key}");
            }
        }
        let unknown = Messages::from_query(Some("logo"));
        assert!(unknown.saved.is_none());
    }
}
