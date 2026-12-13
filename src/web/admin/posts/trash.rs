//! Trash, restore and delete-forever.

use axum::Extension;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{Html, Redirect};
use minijinja::context;
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::permissions::Perm;
use crate::services::{ServiceError, access, posts};
use crate::web::admin::{Page, render_page};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};
use crate::web::middleware::referer_path;

#[derive(Deserialize)]
pub(crate) struct Empty {}

/// The catalog key for a `?notice=` value on the list page.
pub(super) fn notice_key(value: &str) -> Option<&'static str> {
    match value {
        "trashed" => Some("posts.notice_trashed"),
        "restored" => Some("posts.notice_restored"),
        "purged" => Some("posts.notice_purged"),
        "in_trash" => Some("posts.notice_in_trash"),
        "not_in_trash" => Some("posts.notice_not_in_trash"),
        _ => None,
    }
}

/// The page a trash action returns to: the same-origin `Referer` when it is
/// the list (`/admin/posts`, so the notice and Undo show), else the list. Only
/// path and query are used, so a foreign host is never echoed; an old `notice`/`post` pair is dropped.
fn return_path(headers: &HeaderMap) -> String {
    let Some(path) = referer_path(headers) else {
        return "/admin/posts".to_string();
    };
    let (route, query) = path.split_once('?').unwrap_or((path.as_str(), ""));
    if route != "/admin/posts" {
        return "/admin/posts".to_string();
    }
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let name = pair.split('=').next().unwrap_or_default();
            name != "notice" && name != "post"
        })
        .collect();
    if kept.is_empty() {
        route.to_string()
    } else {
        format!("{route}?{}", kept.join("&"))
    }
}

/// `path` plus `query`, joined with `?` or `&`.
fn with_query(path: &str, query: &str) -> String {
    let joiner = if path.contains('?') { '&' } else { '?' };
    format!("{path}{joiner}{query}")
}

/// A conflict becomes a notice on the list; anything else is an error page.
fn conflict_redirect(err: ServiceError) -> Result<Redirect, AppError> {
    match err {
        ServiceError::Conflict(code @ ("in_trash" | "not_in_trash")) => {
            Ok(Redirect::to(&format!("/admin/posts?notice={code}")))
        }
        other => Err(other.into()),
    }
}

/// `POST /admin/posts/{id}/trash`.
pub(crate) async fn trash(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Redirect, AppError> {
    match posts::trash(&state.db, &current.user, id).await {
        Ok(()) => {
            let query = format!("notice=trashed&post={id}");
            Ok(Redirect::to(&with_query(&return_path(&headers), &query)))
        }
        Err(err) => conflict_redirect(err),
    }
}

/// `POST /admin/posts/{id}/restore`: back to the list it was sent from
/// (Undo on the list the post was trashed from, or the trash tab), else
/// the trash tab.
pub(crate) async fn restore(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Redirect, AppError> {
    match posts::restore(&state.db, &current.user, id).await {
        Ok(()) => {
            let from_list =
                referer_path(&headers).is_some_and(|p| p.split('?').next() == Some("/admin/posts"));
            let back = if from_list {
                return_path(&headers)
            } else {
                "/admin/posts?status=trash".to_string()
            };
            Ok(Redirect::to(&with_query(&back, "notice=restored")))
        }
        Err(err) => conflict_redirect(err),
    }
}

/// `GET /admin/posts/{id}/purge`: the confirmation page.
pub(crate) async fn confirm_purge(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    // Any kind of post: an HTML post has no revision to read the title from.
    let post = posts::get(&state.db, &current.user, id).await?;
    // Who may not purge does not see the page either.
    access::require(&current.user, Perm::PostPurge)?;
    if post.deleted_at.is_none() {
        return Err(AppError::NotFound);
    }
    let page = Page {
        template: "purge.html",
        active: "posts",
        user: Some(&current),
        csrf: Some(csrf.value.as_str()),
        extra: context! {
            id => id,
            post_title => &post.title,
        },
    };
    render_page(&state, &headers, page).await
}

/// `POST /admin/posts/{id}/purge`.
pub(crate) async fn purge(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Redirect, AppError> {
    match posts::purge(
        &state.db,
        &state.cfg.pages_dir(),
        &state.cfg.media_dir(),
        &current.user,
        id,
    )
    .await
    {
        Ok(()) => Ok(Redirect::to("/admin/posts?status=trash&notice=purged")),
        Err(err) => conflict_redirect(err),
    }
}
