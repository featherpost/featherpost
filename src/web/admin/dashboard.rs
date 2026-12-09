//! Admin dashboard.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{Html, Redirect};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::context;

use crate::app::AppState;
use crate::error::AppError;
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
    let overview = dashboard::overview(&state.db, &site.timezone, jiff::Timestamp::now()).await?;
    let recent: Vec<_> = overview
        .recent
        .iter()
        .map(|post| {
            // A scheduled post shows when it goes out, the rest when they changed.
            let when = match (post.status.as_str(), &post.published_at) {
                ("scheduled", Some(at)) => at,
                _ => &post.updated_at,
            };
            context! {
                id => post.id,
                title => &post.title,
                status => &post.status,
                status_key => super::posts::status_key(&post.status),
                when => when,
                when_date => when.chars().take(10).collect::<String>(),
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
        },
    };
    super::render_page(&state, &headers, page)
}
