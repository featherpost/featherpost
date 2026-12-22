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
use crate::web::extract::{CurrentUser, PathParams};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/stats", get(show))
        .route("/admin/posts/{id}/stats", get(show_post))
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

/// A day with its year: `01/03/2025` or `2025-03-01`, as elsewhere in the admin.
fn full_date(locale: Locale, day: jiff::civil::Date) -> String {
    match locale {
        Locale::Vi => day.strftime("%d/%m/%Y").to_string(),
        Locale::En => day.to_string(),
    }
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
    let tz = crate::services::settings::site(&state.db).await?.timezone;
    let top_posts: Vec<Value> = stats
        .top_posts
        .iter()
        .map(|post| {
            let published = post
                .published_at
                .as_deref()
                .and_then(|at| at.parse::<jiff::Timestamp>().ok())
                .map(|at| {
                    let day = views_chart::short_date(locale, tz.to_datetime(at).date());
                    fill(locale, "stats.published_on", &[("date", day)])
                });
            context! {
                // Built from a number: nothing to escape.
                href => Value::from_safe_string(format!("/admin/posts/{}/stats", post.id)),
                title => &post.title,
                published => published,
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
            top_posts => top_posts,
            referrers => referrers,
        },
    };
    render_page(&state, &headers, page).await
}

/// `/admin/posts/{id}/stats`: the numbers of one post. Not found for the
/// About page, a post never published and a post the account may not see.
async fn show_post(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    let locale = locale_for(&headers, Some(&current));
    let stats = views::post_stats(&state.db, &current.user, id, jiff::Timestamp::now()).await?;
    let post = &stats.post;
    let published = stats.published.map(|day| full_date(locale, day));
    let meta = match (&stats.author_name, &published) {
        (Some(author), Some(date)) => fill(
            locale,
            "stats.post_meta",
            &[("author", author.clone()), ("date", date.clone())],
        ),
        (None, Some(date)) => fill(
            locale,
            "stats.post_meta_no_author",
            &[("date", date.clone())],
        ),
        (Some(author), None) => author.clone(),
        (None, None) => String::new(),
    };
    // All views since the first day counted: the publish day, or the day
    // counting began when the post is older than that. Today counts.
    let total_note = stats.period.start.map(|start| {
        let today = stats.period.days.last().map_or(start, |(day, _)| *day);
        let days = i64::from((today - start).get_days().max(0)) + 1;
        let counted = stats.published.is_none_or(|day| start > day);
        let key = match (counted, days) {
            (true, 1) => "stats.post_total_counted_one",
            (true, _) => "stats.post_total_counted",
            (false, 1) => "stats.post_total_note_one",
            (false, _) => "stats.post_total_note",
        };
        fill(
            locale,
            key,
            &[
                ("days", count(locale, days)),
                ("date", full_date(locale, start)),
            ],
        )
    });
    let mut cards = vec![context! {
        label => text(locale, "stats.post_total"),
        value => count(locale, stats.total),
        note => total_note,
    }];
    let mut rest = kpis(locale, &stats.period);
    // The post page reads "since published, 30 days, 7 days, today".
    rest.reverse();
    cards.extend(rest);
    // Only a post readers can open has a public address to show.
    let public_path = post
        .slug
        .as_ref()
        .filter(|_| post.status == "published" && post.deleted_at.is_none())
        .map(|slug| format!("/posts/{slug}"));
    let view_url = public_path
        .as_ref()
        .map(|path| format!("{}{path}", super::posts::public_base(&state)));
    // A trashed post is restored before it is edited. An HTML post is
    // edited on its own page.
    let edit_url = post.deleted_at.is_none().then(|| {
        if post.kind == "html" {
            format!("/admin/posts/{id}/html")
        } else {
            format!("/admin/posts/{id}/edit")
        }
    });
    let page = Page {
        template: "post_stats.html",
        active: "stats",
        user: Some(&current),
        csrf: None,
        extra: context! {
            tab_active => "posts",
            title => &post.title,
            status => &post.status,
            status_key => super::posts::status_key(&post.status),
            meta => meta,
            public_path => public_path,
            view_url => view_url,
            edit_url => edit_url,
            kpis => cards,
            chart => views_chart::chart(locale, &stats.period),
            referrers => access::can(&current.user, Perm::PostEditAny),
        },
    };
    render_page(&state, &headers, page).await
}
