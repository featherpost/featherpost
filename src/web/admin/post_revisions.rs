//! The revision history of a post: a list, a preview of one revision and the
//! restore action.

use axum::Extension;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::doc;
use crate::render::i18n;
use crate::services::{ServiceError, posts};
use crate::web::admin::{Page, locale_for, render_page};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

#[derive(Deserialize)]
pub(crate) struct RevisionQuery {
    /// Parsed by hand: a stray `rev=abc` shows the current revision.
    rev: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Empty {}

/// `GET /admin/posts/{id}/revisions?rev={revision_id}`.
pub(crate) async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    Query(query): Query<RevisionQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let editable = posts::get_for_edit(&state.db, &current.user, id).await?;
    let summaries = posts::revisions(&state.db, &current.user, id).await?;
    let current_id = editable.revision.id;
    // Without a (numeric) `rev`: the current revision, not a newer autosave.
    let selected_id = match query.rev.as_deref().map(str::parse::<i64>) {
        Some(Ok(rev)) => rev,
        _ => current_id,
    };
    let selected = posts::revision(&state.db, &current.user, id, selected_id).await?;
    // Re-rendered from the stored document, not from the stored HTML.
    let body_html = match doc::render(&selected.content_json) {
        Ok(rendered) => Some(rendered.html),
        Err(err) => {
            tracing::warn!(post_id = id, revision_id = selected.id, error = ?err, "revision could not be rendered");
            None
        }
    };
    let locale = locale_for(&headers, Some(&current));
    let kind_label = |is_autosave: bool| {
        i18n::translate(
            locale,
            if is_autosave {
                "revisions.autosave"
            } else {
                "revisions.manual"
            },
        )
        .unwrap_or_default()
    };
    let current_marker = i18n::translate(locale, "revisions.current_marker").unwrap_or_default();
    let untitled = i18n::translate(locale, "posts.untitled").unwrap_or_default();

    let items: Vec<Value> = summaries
        .iter()
        .map(|r| {
            let fallback: String = r.created_at.chars().take(16).collect();
            // The phone <select>: an <option> holds text only, so admin.js
            // puts the local time in front of `rest`.
            let title = if r.title.is_empty() {
                untitled
            } else {
                r.title.as_str()
            };
            let mut rest = format!(" · {} · {title}", kind_label(r.is_autosave));
            if r.id == current_id {
                rest.push_str(&format!(" {current_marker}"));
            }
            context! {
                id => r.id,
                option_rest => rest,
                title => &r.title,
                is_autosave => r.is_autosave,
                created_at => &r.created_at,
                fallback => fallback.replace('T', " "),
                selected => r.id == selected_id,
                current => r.id == current_id,
            }
        })
        .collect();
    let fallback: String = selected.created_at.chars().take(16).collect();

    let about = editable.post.is_about();
    let page = Page {
        template: "revisions.html",
        active: if about { "blog" } else { "posts" },
        user: Some(&current),
        csrf: Some(csrf.value.as_str()),
        extra: context! {
            tab_active => if about { "more" } else { "posts" },
            id => id,
            post_title => &editable.revision.title,
            trashed => editable.post.deleted_at.is_some(),
            revisions => items,
            selected => context! {
                id => selected.id,
                title => &selected.title,
                is_autosave => selected.is_autosave,
                created_at => &selected.created_at,
                fallback => fallback.replace('T', " "),
                current => selected.id == current_id,
                body_html => body_html,
            },
        },
    };
    // The preview shows images, embeds and inline styles like the editor.
    let mut res = render_page(&state, &headers, page).await?.into_response();
    res.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        super::post_editor_page::editor_csp(&state),
    );
    Ok(res)
}

/// `POST /admin/posts/{id}/revisions/{revision_id}/restore`.
pub(crate) async fn restore(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams((id, revision_id)): PathParams<(i64, i64)>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Redirect, AppError> {
    match posts::restore_revision(&state.db, &current.user, id, revision_id).await {
        Ok(()) => Ok(Redirect::to(&format!(
            "/admin/posts/{id}/edit?saved=restored"
        ))),
        // Nothing to do; say so instead of adding a copy.
        Err(ServiceError::Conflict("already_current")) => Ok(Redirect::to(&format!(
            "/admin/posts/{id}/edit?notice=already_current"
        ))),
        Err(err) => Err(err.into()),
    }
}
