//! The revision history of a post: a list, a preview of one revision and the
//! restore action.

use axum::Extension;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::doc;
use crate::services::posts;
use crate::web::admin::{Page, render_page};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};

#[derive(Deserialize)]
pub(crate) struct RevisionQuery {
    /// Parsed by hand: a stray `rev=abc` shows the newest revision.
    rev: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Empty {}

/// `GET /admin/posts/{id}/revisions?rev={revision_id}`.
pub(crate) async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Path(id): Path<i64>,
    Query(query): Query<RevisionQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let editable = posts::get_for_edit(&state.db, id).await?;
    let summaries = posts::revisions(&state.db, id).await?;
    let current_id = editable.revision.id;
    let selected_id = match query.rev.as_deref().map(str::parse::<i64>) {
        Some(Ok(rev)) => rev,
        _ => summaries.first().map_or(current_id, |r| r.id),
    };
    let selected = posts::revision(&state.db, id, selected_id).await?;
    // Re-rendered from the stored document, not from the stored HTML.
    let body_html = doc::render(&selected.content_json)
        .map(|rendered| rendered.html)
        .unwrap_or_default();

    let items: Vec<Value> = summaries
        .iter()
        .map(|r| {
            let fallback: String = r.created_at.chars().take(16).collect();
            context! {
                id => r.id,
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

    let page = Page {
        template: "revisions.html",
        active: "posts",
        user: Some(&current),
        csrf: Some(csrf.value.as_str()),
        extra: context! {
            id => id,
            post_title => &editable.revision.title,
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
    let mut res = render_page(&state, &headers, page)?.into_response();
    res.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        super::editor::editor_csp(&state),
    );
    Ok(res)
}

/// `POST /admin/posts/{id}/revisions/{revision_id}/restore`.
pub(crate) async fn restore(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Path((id, revision_id)): Path<(i64, i64)>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Redirect, AppError> {
    posts::restore_revision(&state.db, &current.user, id, revision_id).await?;
    Ok(Redirect::to(&format!(
        "/admin/posts/{id}/edit?saved=restored"
    )))
}
