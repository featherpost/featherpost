//! Admin dashboard.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{Html, Redirect};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::context;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n;
use crate::services::storage::{self, Level};
use crate::services::{dashboard, settings};
use crate::web::extract::CurrentUser;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin", get(show_dashboard))
}

/// On the dedicated admin host, `/` sends people to the dashboard.
pub async fn redirect_to_admin() -> Redirect {
    Redirect::to("/admin")
}

async fn show_dashboard(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    let site = settings::site(&state.db).await?;
    // The only place the dashboard reads the clock.
    let snapshot = storage::cached(&state.storage_parts()).await;
    let overview = dashboard::overview(
        &state.db,
        &site.timezone,
        jiff::Timestamp::now(),
        snapshot.as_ref(),
    )
    .await?;
    let locale = super::locale_for(&headers, Some(&current));
    let storage = overview.storage.map(|tile| {
        context! {
            percent => tile.percent,
            level => tile.level.code(),
            used_total => i18n::format_bytes_pair(locale, tile.used, tile.total),
            free => i18n::format_bytes(locale, tile.free),
            banner => match tile.level {
                Level::Ok => None,
                Level::Blocked => Some("dashboard.storage_blocked"),
                Level::Warning | Level::Critical => Some("dashboard.storage_warning"),
            },
        }
    });
    let recent: Vec<_> = overview
        .recent
        .iter()
        .map(|post| {
            context! {
                id => post.id,
                title => &post.title,
                status => &post.status,
                status_key => super::posts::status_key(&post.status),
                // Always `updated_at`: it is what the list is sorted by.
                when => &post.updated_at,
                when_date => post.updated_at.chars().take(10).collect::<String>(),
            }
        })
        .collect();
    let page = super::Page {
        template: "dashboard.html",
        active: "dashboard",
        user: Some(&current),
        csrf: None,
        extra: context! {
            published => overview.published,
            published_this_month => overview.published_this_month,
            drafts => overview.drafts,
            scheduled => overview.scheduled,
            next_scheduled_at => overview.next_scheduled_at,
            trash => overview.trash,
            recent => recent,
            storage => storage,
        },
    };
    super::render_page(&state, &headers, page).await
}
