//! `/admin/stats`: page views of the last 30 days, with the 30 days before,
//! the most read posts and where readers came from. Every signed-in role
//! opens it; an author sees their own posts only and no referrers.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Html;
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::{Value, context};

use super::views_chart::{self, change, count, fill};
use super::{Page, locale_for, render_page, text};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::views::{self, Period};
use crate::web::extract::CurrentUser;

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin/stats", get(show))
}

/// The "↑ 22% so với 7 ngày trước" line under a number, if there is one.
fn change_text(locale: Locale, now: i64, before: Option<i64>, period_key: &str) -> Option<String> {
    let (direction, percent) = change(now, before)?;
    Some(fill(
        locale,
        &format!("stats.change_{direction}"),
        &[
            ("n", percent.to_string()),
            ("period", text(locale, period_key)),
        ],
    ))
}

/// The number cards shared by both statistics pages: today, 7 and 30 days.
pub(super) fn kpis(locale: Locale, period: &Period) -> Vec<Value> {
    vec![
        context! {
            label => text(locale, "stats.today"),
            value => count(locale, period.today),
            note => text(locale, "stats.today_note"),
        },
        context! {
            label => text(locale, "stats.days_7"),
            value => count(locale, period.last_7_days),
            note => change_text(locale, period.last_7_days, period.previous_7_days, "stats.before_7"),
        },
        context! {
            label => text(locale, "stats.days_30"),
            value => count(locale, period.last_30_days),
            note => change_text(locale, period.last_30_days, period.previous_30_days, "stats.before_30"),
        },
    ]
}

async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    let locale = locale_for(&headers, Some(&current));
    let stats = views::stats(&state.db, &current.user, jiff::Timestamp::now()).await?;
    let all = access::can(&current.user, Perm::PostEditAny);
    let top_posts: Vec<Value> = stats
        .top_posts
        .iter()
        .map(|post| {
            context! {
                // Built from a number: nothing to escape.
                href => Value::from_safe_string(format!("/admin/posts/{}/stats", post.id)),
                title => &post.title,
                views => count(locale, post.views),
            }
        })
        .collect();
    let referrers: Vec<Value> = stats
        .top_referrers
        .iter()
        .map(|(host, views)| {
            context! {
                host => host,
                other => host.is_empty(),
                views => count(locale, *views),
            }
        })
        .collect();
    let page = Page {
        template: "stats.html",
        active: "stats",
        user: Some(&current),
        csrf: None,
        extra: context! {
            tab_active => "more",
            all => all,
            kpis => kpis(locale, &stats.period),
            chart => views_chart::chart(locale, &stats.period),
            empty => stats.period.last_30_days == 0,
            top_posts => top_posts,
            referrers => referrers,
        },
    };
    render_page(&state, &headers, page).await
}
