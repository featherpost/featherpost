//! `/admin/storage`: the disk, what the blog's files take, the cleanup
//! tools with their previews, and the progress of a run.
//!
//! This file holds the routes, the Storage page and its JSON; the preview
//! and confirm of a cleanup tool are in `storage_tools.rs`.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n;
use crate::services::cleanup::{self, RunView, Tool};
use crate::services::notifications;
use crate::services::storage::{self, Level, Snapshot};
use crate::web::extract::{CsrfToken, CurrentUser};

use super::storage_tools::{confirm, tool_page};
use super::{Page, locale_for, render_page};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/storage", get(show))
        .route("/admin/storage/run", get(run_json))
        .route("/admin/storage/backups", get(backups))
        .route("/admin/storage/{tool}", get(tool_page).post(confirm))
}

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
    let run = cleanup::current(&state.db).await.map_err(AppError::from)?;
    let mut tools = Vec::new();
    for tool in Tool::BUILT {
        let frees = if tool.view_only() {
            None
        } else {
            Some(
                cleanup::estimate(&state, tool)
                    .await
                    .map_err(AppError::from)?,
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
        .map_err(AppError::from)?;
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
    let run = cleanup::current(&state.db).await.map_err(AppError::from)?;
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
