//! `/admin/storage`: the disk, what the blog's files take, the cleanup
//! tools with their previews, and the progress of a run.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n;
use crate::services::ServiceError;
use crate::services::cleanup::{self, Item, Preview, RunView, Tool};
use crate::services::notifications;
use crate::services::storage::{self, Level, Snapshot};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

use super::{Page, locale_for, render_page};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/storage", get(show))
        .route("/admin/storage/run", get(run_json))
        .route("/admin/storage/backups", get(backups))
        .route("/admin/storage/{tool}", get(tool_page).post(confirm))
}

/// The body limit of a confirm: room for [`cleanup::PREVIEW_MAX`] keys
/// (`item=<key>` each, paths included) and one more, so 5,001 keys are
/// refused by count rather than by size.
const CONFIRM_LIMIT: usize = 1024 * 1024;

/// The width of the parts bar's SVG coordinates.
const BAR_WIDTH: u64 = 1000;

/// The parts in the bar's order: field, catalog key suffix.
fn parts_of(snap: &Snapshot) -> Vec<(&'static str, u64)> {
    let Some(p) = &snap.parts else {
        return Vec::new();
    };
    vec![
        ("images", p.images),
        ("html", p.html),
        ("other", p.other),
        ("trash", p.trash),
        ("revisions", p.revisions),
        ("database", p.database),
    ]
}

/// The disk card's values; `None` before the first measurement.
fn disk_context(snap: Option<&Snapshot>) -> Value {
    let Some(snap) = snap else {
        return Value::from(());
    };
    let total = snap.disk.total.max(1);
    let mut x = 0u64;
    let mut segments = Vec::new();
    let mut legend = Vec::new();
    for (key, bytes) in parts_of(snap) {
        legend.push(context! { key => key, bytes => bytes });
        // Whole units of the bar, at least one for a part that has bytes.
        let w = (u128::from(bytes) * u128::from(BAR_WIDTH) / u128::from(total)) as u64;
        let w = if bytes > 0 { w.max(1) } else { 0 };
        let w = w.min(BAR_WIDTH.saturating_sub(x));
        if w > 0 {
            segments.push(context! { key => key, x => x, w => w });
            x += w;
        }
    }
    context! {
        percent => snap.disk.percent(),
        used => snap.disk.used,
        total => snap.disk.total,
        free => snap.disk.free,
        level => snap.level.code(),
        warn => snap.level >= Level::Warning,
        measured_at => &snap.measured_at,
        segments => segments,
        legend => legend,
        bar_width => BAR_WIDTH,
    }
}

/// A run for the templates.
fn run_context(run: &RunView) -> Value {
    let pct = ((run.done + run.skipped) * 100)
        .checked_div(run.total)
        .unwrap_or(0);
    context! {
        id => run.id,
        tool => &run.tool,
        status => &run.status,
        active => run.status == "running",
        total => run.total,
        done => run.done,
        skipped => run.skipped,
        handled => run.done + run.skipped,
        freed => run.freed_bytes,
        pct => pct,
        // Why it failed: a catalog key for a known code, else the text.
        error_key => run.error.as_deref().and_then(cleanup::failure_key),
        error => &run.error,
    }
}

/// `?notice=` after "Back up now" came back here.
#[derive(Deserialize)]
struct NoticeQuery {
    notice: Option<String>,
}

/// History's `?notice=` and `?page=` (a stray page shows page 1).
#[derive(Deserialize)]
struct HistoryQuery {
    notice: Option<String>,
    page: Option<String>,
}

/// The "Back up now" answer for the template.
fn notice_context(locale: i18n::Locale, notice: Option<&str>) -> Value {
    super::backup_status::message(locale, None, notice).map_or(
        Value::from(()),
        |(is_error, text)| {
            context! { is_error => is_error, text => text }
        },
    )
}

/// `GET /admin/storage`.
async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<NoticeQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let locale = locale_for(&headers, Some(&current));
    // The rest of the page still shows when the backup status cannot be read.
    let backup = match super::backup_status::card_context(&state, locale).await {
        Ok(card) => card,
        Err(err) => {
            tracing::warn!(?err, "cannot read the backup status");
            Value::from(())
        }
    };
    let parts = state.storage_parts();
    let snap = storage::cached(&parts).await;
    let run = cleanup::current(&state.db)
        .await
        .map_err(AppError::Internal)?;
    let mut tools = Vec::new();
    for tool in Tool::BUILT {
        let frees = if tool.view_only() {
            None
        } else {
            Some(
                cleanup::estimate(&state, tool)
                    .await
                    .map_err(AppError::Internal)?,
            )
        };
        tools.push(context! {
            slug => tool.slug(),
            code => tool.code(),
            frees => frees,
            view_only => tool.view_only(),
        });
    }
    let alerts = notifications::alert_settings(&state.db)
        .await
        .map_err(AppError::Internal)?;
    let page = Page {
        template: "storage.html",
        active: "storage",
        user: Some(&current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "more",
            backup => backup,
            backup_message => notice_context(locale, query.notice.as_deref()),
            disk => disk_context(snap.as_ref()),
            run => run.as_ref().map(run_context),
            tools => tools,
            alerts => context! {
                email => alerts.email_enabled,
                email_to => alerts.email_to.join(", "),
                telegram => alerts.telegram_enabled,
                telegram_chat => alerts.telegram_chat,
            },
        },
    };
    let html = render_page(&state, &headers, page).await?;
    Ok(csrf.attach(html.into_response()))
}

/// `GET /admin/storage/backups`: Storage › Backup history.
async fn backups(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<HistoryQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let locale = locale_for(&headers, Some(&current));
    let history = super::backup_history::history_context(
        &state,
        &current,
        locale,
        super::notifications::page_number(query.page.as_deref()),
    )
    .await?;
    let page = Page {
        template: "backups.html",
        active: "storage",
        user: Some(&current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "more",
            history => history,
            backup_message => notice_context(locale, query.notice.as_deref()),
        },
    };
    let html = render_page(&state, &headers, page).await?;
    Ok(csrf.attach(html.into_response()))
}

/// `GET /admin/storage/run`: the run the page shows, as JSON (`null` when
/// none), with its freed bytes as text in the admin's language.
async fn run_json(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let run = cleanup::current(&state.db)
        .await
        .map_err(AppError::Internal)?;
    let locale = locale_for(&headers, Some(&current));
    let body = match run {
        None => serde_json::Value::Null,
        Some(run) => {
            let freed_text = i18n::format_bytes(locale, run.freed_bytes);
            let mut value = serde_json::to_value(&run).map_err(|e| AppError::Internal(e.into()))?;
            value["freed_text"] = serde_json::Value::String(freed_text);
            value
        }
    };
    Ok(Json(body).into_response())
}

/// `GET /admin/storage/{tool}`: the preview of a built tool.
async fn tool_page(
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
async fn confirm(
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
    let run = cleanup::current(&state.db)
        .await
        .map_err(AppError::Internal)?;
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
            current_bytes => preview.current_bytes,
            refused => preview.refused,
            running => running,
            message => message,
        },
    };
    let html = render_page(state, headers, page).await?;
    Ok(csrf.attach((status, html).into_response()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::storage::{DiskUsage, Parts};

    #[test]
    fn the_bar_never_runs_past_its_width() {
        let snap = Snapshot {
            disk: DiskUsage::new(100, 0),
            level: Level::Blocked,
            parts: Some(Parts {
                images: 60,
                html: 30,
                trash: 1,
                revisions: 0,
                database: 30,
                other: 0,
            }),
            orphans: None,
            measured_at: "2026-12-11T00:00:00Z".into(),
        };
        let ctx = disk_context(Some(&snap));
        let segments = ctx.get_attr("segments").unwrap();
        let mut end = 0;
        for seg in segments.try_iter().unwrap() {
            let x: u64 = seg.get_attr("x").unwrap().try_into().unwrap();
            let w: u64 = seg.get_attr("w").unwrap().try_into().unwrap();
            assert_eq!(x, end);
            end = x + w;
        }
        assert!(end <= BAR_WIDTH);
    }

    #[test]
    fn no_snapshot_is_none() {
        assert!(disk_context(None).is_none());
    }
}
