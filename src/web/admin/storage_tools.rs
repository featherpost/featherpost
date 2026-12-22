//! Storage › a cleanup tool: the preview of what it would remove, and the
//! confirm that starts a run on the ticked items. The Storage page and the
//! routes are in `storage.rs`.

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::{Value, context};

use crate::app::AppState;
use crate::error::AppError;
use crate::services::ServiceError;
use crate::services::cleanup::{self, Item, Preview, Tool};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

use super::{Page, render_page};

/// The body limit of a confirm: room for [`cleanup::PREVIEW_MAX`] keys
/// (`item=<key>` each, paths included) and one more, so 5,001 keys are
/// refused by count rather than by size.
const CONFIRM_LIMIT: usize = 1024 * 1024;

/// `GET /admin/storage/{tool}`: the preview of a built tool.
pub(super) async fn tool_page(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(slug): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let tool = built_tool(&slug)?;
    render_tool(
        &state,
        &headers,
        &current,
        &csrf,
        tool,
        None,
        StatusCode::OK,
    )
    .await
}

/// The built tool named `slug`, else 404.
fn built_tool(slug: &str) -> Result<Tool, AppError> {
    Tool::from_slug(slug)
        .filter(|t| t.is_built())
        .ok_or(AppError::NotFound)
}

/// `POST /admin/storage/{tool}`: start a run on the ticked items (repeated
/// `item` fields), then back to the Storage page, which shows its progress.
pub(super) async fn confirm(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(slug): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(fields): CsrfForm<Vec<(String, String)>, CONFIRM_LIMIT>,
) -> Result<Response, AppError> {
    let tool = built_tool(&slug)?;
    if tool.view_only() {
        return Err(AppError::NotFound);
    }
    let keys: Vec<String> = fields
        .into_iter()
        .filter(|(name, _)| name == "item")
        .map(|(_, value)| value)
        .collect();
    let message = match cleanup::start(&state, &current.user, tool, keys).await {
        Ok(_) => return Ok(Redirect::to("/admin/storage").into_response()),
        Err(ServiceError::Conflict(_)) => ("storage.busy", StatusCode::CONFLICT),
        Err(ServiceError::BackupRunning) => ("storage.backup_running", StatusCode::CONFLICT),
        Err(ServiceError::InvalidInput(key)) => (key, StatusCode::UNPROCESSABLE_ENTITY),
        Err(ServiceError::Refused { key, .. }) => (key, StatusCode::UNPROCESSABLE_ENTITY),
        Err(err) => return Err(err.into()),
    };
    render_tool(
        &state,
        &headers,
        &current,
        &csrf,
        tool,
        Some(message.0),
        message.1,
    )
    .await
}

/// An item for the template.
fn item_context(item: &Item) -> Value {
    let used_by: Vec<Value> = item
        .used_by
        .iter()
        .map(|post| {
            let edit_url = if post.kind == "html" {
                format!("/admin/posts/{}/html", post.id)
            } else {
                format!("/admin/posts/{}/edit", post.id)
            };
            // Built from a number: nothing to escape (minijinja would
            // escape its `/`).
            context! { title => &post.title, edit_url => Value::from_safe_string(edit_url) }
        })
        .collect();
    context! {
        key => &item.key,
        label => &item.label,
        bytes => item.bytes,
        ticked => item.ticked,
        tickable => item.tickable,
        note => &item.note,
        count => item.count,
        used_by => used_by,
        // A media URL of a stored path, as the images library shows it.
        thumb => item.thumb.clone().map(Value::from_safe_string),
        when => &item.when,
        resize => item.resize.map(|r| context! {
            w => r.w,
            h => r.h,
            to_w => r.to_w,
            size => r.size,
            after => r.after,
        }),
    }
}

/// The preview page of `tool`, with `message` (a catalog key) when a
/// confirm was refused.
async fn render_tool(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    tool: Tool,
    message: Option<&str>,
    status: StatusCode,
) -> Result<Response, AppError> {
    let preview: Preview = cleanup::preview(state, &current.user, tool).await?;
    let run = cleanup::current(&state.db).await.map_err(AppError::from)?;
    let running = run.as_ref().is_some_and(|r| r.status == "running");
    let items: Vec<Value> = preview.items.iter().map(item_context).collect();
    // What the confirm acts on as the page opens: the ticked items, and a
    // tool's whole (Compact the database).
    let whole = tool.acts_on_whole();
    let count = preview
        .items
        .iter()
        .filter(|i| i.ticked || (whole && !i.tickable))
        .count();
    // Recompress: what the listed images take now and about after.
    let (size_now, size_after) = preview
        .items
        .iter()
        .filter_map(|i| i.resize)
        .fold((0u64, 0u64), |(now, after), r| {
            (now + r.size, after + r.after.unwrap_or(r.size))
        });
    // The list is worked out as the page opens: "listed at 15:42", in the
    // blog's time zone until the script shows it in the reader's.
    let now = jiff::Timestamp::now();
    let site = crate::services::settings::site(&state.db).await?;
    let listed_at = site.timezone.to_datetime(now).strftime("%H:%M").to_string();
    let listed_iso = now.strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
    let page = Page {
        template: "storage_tool.html",
        active: "storage",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "more",
            slug => tool.slug(),
            code => tool.code(),
            view_only => tool.view_only(),
            whole => whole,
            items => items,
            count => count,
            more => preview.more,
            total_bytes => preview.total_bytes,
            size_now => size_now,
            size_after => size_after,
            listed_at => listed_at,
            listed_iso => listed_iso,
            current_bytes => preview.current_bytes,
            refused => preview.refused,
            running => running,
            message => message,
        },
    };
    let html = render_page(state, headers, page).await?;
    Ok(csrf.attach((status, html).into_response()))
}
