//! Admin dashboard.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, Redirect};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::context;
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n;
use crate::security::permissions::Perm;
use crate::services::access;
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

/// `?notice=` after "Back up now" came back here.
#[derive(Deserialize)]
struct NoticeQuery {
    notice: Option<String>,
}

async fn show_dashboard(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<NoticeQuery>,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    let site = settings::site(&state.db).await?;
    // The only place the dashboard reads the clock.
    let now = jiff::Timestamp::now();
    let snapshot = storage::cached(&state.storage_parts()).await;
    let overview = dashboard::overview(
        &state.db,
        &current.user,
        &site.timezone,
        now,
        snapshot.as_ref(),
    )
    .await?;
    let locale = super::locale_for(&headers, Some(&current));
    // The other tiles still show when the backup status cannot be read.
    // Only those who manage backups see the tile.
    let backup_tile = if access::can(&current.user, Perm::BackupManage) {
        Some(dashboard::backup_tile(&state.backup_parts(), now).await)
    } else {
        None
    };
    let backup = match backup_tile {
        None => None,
        Some(Ok(tile)) => Some(super::backup_status::tile_context(
            locale,
            &site.timezone,
            &tile,
            now,
        )),
        Some(Err(err)) => {
            tracing::warn!(?err, "cannot read the backup status");
            None
        }
    };
    let backup_message = super::backup_status::message(locale, None, query.notice.as_deref())
        .map(|(is_error, text)| context! { is_error => is_error, text => text });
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
    // Not worth failing the dashboard for.
    let views = match crate::services::views::week(&state.db, &current.user, now).await {
        Ok(period) => Some(views_card(locale, &period)),
        Err(err) => {
            tracing::warn!(?err, "cannot read the page views");
            None
        }
    };
    // The three newest notices; the dashboard still shows without them.
    let notices: Vec<_> = match crate::services::notifications::list(
        &state.db,
        &current.user,
        crate::services::notifications::Tab::All,
        1,
    )
    .await
    {
        Ok(page) => page
            .items
            .iter()
            .take(3)
            .map(|n| super::notifications::item(locale, n, now))
            .collect(),
        Err(err) => {
            tracing::warn!(?err, "cannot read the notifications");
            Vec::new()
        }
    };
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
            next_scheduled_text => overview
                .next_scheduled_at
                .as_deref()
                .map(|at| super::users::local_datetime(locale, &site.timezone, at)),
            next_scheduled_at => overview.next_scheduled_at,
            trash => overview.trash,
            recent => recent,
            storage => storage,
            backup => backup,
            backup_message => backup_message,
            views => views,
            notices => notices,
        },
    };
    super::render_page(&state, &headers, page).await
}

/// The "views of 7 days" card: the sum, today's views and one bar per day.
fn views_card(locale: i18n::Locale, period: &crate::services::views::Period) -> minijinja::Value {
    let week = &period.days[period.days.len().saturating_sub(7)..];
    let max = week.iter().map(|(_, v)| *v).max().unwrap_or(0).max(1);
    let bars: Vec<minijinja::Value> = week
        .iter()
        .enumerate()
        .map(|(i, (_, views))| {
            // At least 2 of 28 high, so a day without views still shows.
            let height = (views * 26 / max).max(0) + 2;
            context! { x => i * 10 + 1, y => 28 - height, height => height }
        })
        .collect();
    let count = |n: i64| super::views_chart::count(locale, n);
    context! {
        value => count(period.last_7_days),
        today => count(period.today),
        bars => bars,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::views::Period;
    use jiff::ToSpan;

    #[test]
    fn the_card_has_a_bar_per_day_of_the_week() {
        let today = jiff::civil::date(2026, 12, 21);
        let mut values = [0_i64; 30];
        values[23] = 52;
        values[29] = 13;
        let days = values
            .iter()
            .enumerate()
            .map(|(i, v)| (today.saturating_sub((29 - i as i64).days()), *v))
            .collect();
        let period = Period {
            today: 13,
            last_7_days: 65,
            last_30_days: 65,
            days,
            start: Some(today),
            previous_7_days: None,
            previous_30_days: None,
            previous: None,
        };
        let card = views_card(i18n::Locale::Vi, &period);
        let bars: Vec<(i64, i64)> = card
            .get_attr("bars")
            .unwrap()
            .try_iter()
            .unwrap()
            .map(|b| {
                let get = |k: &str| i64::try_from(b.get_attr(k).unwrap()).unwrap();
                (get("x"), get("height"))
            })
            .collect();
        // The highest day fills the 28 high box, an empty day is 2 high.
        assert_eq!(
            bars,
            [
                (1, 28),
                (11, 2),
                (21, 2),
                (31, 2),
                (41, 2),
                (51, 2),
                (61, 8)
            ]
        );
        assert_eq!(card.get_attr("value").unwrap().to_string(), "65");
    }
}
