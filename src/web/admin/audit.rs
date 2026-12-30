//! `/admin/audit`: the audit log, for administrators. Rows newest first,
//! grouped by day in the site's time zone, filtered by group of actions
//! and by who did them, 50 a page. Each row says what happened in the
//! admin's language and links to what it was done to, as it is now; those
//! words are in `audit_text.rs`.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use minijinja::{Value, context};
use serde::Deserialize;
use serde_json::Value as Json;

use super::audit_text::{sentence, target};
use super::{Page, locale_for, render_page, text};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::services;
use crate::services::audit::{self, AuditRow, Group, Who};
use crate::web::extract::{CsrfToken, CurrentUser};

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin/audit", get(show))
}

#[derive(Deserialize)]
struct AuditQuery {
    kind: Option<String>,
    who: Option<String>,
    page: Option<String>,
}

/// The groups of the "what" filter: query value and catalog key.
const GROUPS: &[(&str, Group)] = &[
    ("", Group::All),
    ("failed", Group::Failed),
    ("login", Group::Login),
    ("posts", Group::Posts),
    ("media", Group::Media),
    ("blog", Group::Blog),
    ("about", Group::About),
    ("portfolio", Group::Portfolio),
    ("users", Group::Users),
    ("settings", Group::Settings),
];

fn group_of(value: Option<&str>) -> (&'static str, Group) {
    let value = value.unwrap_or_default();
    GROUPS
        .iter()
        .find(|(code, _)| *code == value)
        .copied()
        .unwrap_or(("", Group::All))
}

fn who_of(value: Option<&str>) -> Who {
    match value.unwrap_or_default() {
        "cli" => Who::Cli,
        v => v.parse::<i64>().map_or(Who::Anyone, Who::User),
    }
}

fn who_code(who: Who) -> String {
    match who {
        Who::Anyone => String::new(),
        Who::Cli => "cli".into(),
        Who::User(id) => id.to_string(),
    }
}

async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<AuditQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let locale = locale_for(&headers, Some(&current));
    let (kind, group) = group_of(query.kind.as_deref());
    let who = who_of(query.who.as_deref());
    let asked = super::notifications::page_number(query.page.as_deref());
    // Past the end: the last page.
    let (rows, page, more) = audit::page(&state.db, &current.user, group, who, asked).await?;
    let actors = audit::actors(&state.db, &current.user).await?;
    let site = services::settings::site(&state.db).await?;
    let days = days(locale, &site.timezone, Timestamp::now(), &rows);

    let link = |page: u32| {
        let mut parts = Vec::new();
        if !kind.is_empty() {
            parts.push(format!("kind={kind}"));
        }
        let who = who_code(who);
        if !who.is_empty() {
            parts.push(format!("who={who}"));
        }
        if page > 1 {
            parts.push(format!("page={page}"));
        }
        if parts.is_empty() {
            "/admin/audit".to_string()
        } else {
            format!("/admin/audit?{}", parts.join("&"))
        }
    };
    let kinds: Vec<Value> = GROUPS
        .iter()
        .map(|(code, _)| {
            let key = if code.is_empty() { "all" } else { code };
            context! {
                value => *code,
                label => text(locale, &format!("audit.kind_{key}")),
                selected => *code == kind,
            }
        })
        .collect();
    let selected = who_code(who);
    let mut people = vec![
        context! { value => "", label => text(locale, "audit.who_all"), selected => selected.is_empty() },
    ];
    people.extend(actors.iter().map(|(id, name)| {
        context! { value => id.to_string(), label => name, selected => selected == id.to_string() }
    }));
    people.push(context! {
        value => "cli",
        label => text(locale, "audit.who_cli"),
        selected => selected == "cli",
    });

    let page_view = Page {
        template: "audit.html",
        active: "audit",
        user: Some(&current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "more",
            days => days,
            // Times here are in the blog's time zone (rows are grouped by
            // its days), unlike the rest of the admin: say which.
            timezone => site.timezone_name,
            kinds => kinds,
            people => people,
            filtered => !kind.is_empty() || who != Who::Anyone,
            newer_url => (page > 1).then(|| link(page - 1)),
            older_url => more.then(|| link(page + 1)),
        },
    };
    let html = render_page(&state, &headers, page_view).await?;
    Ok(csrf.attach(html.into_response()))
}

/// The rows grouped by local day, each group headed "Today · 17/12/2026".
fn days(locale: Locale, tz: &TimeZone, now: Timestamp, rows: &[AuditRow]) -> Vec<Value> {
    let today = tz.to_datetime(now).date();
    let mut groups: Vec<(jiff::civil::Date, Vec<Value>)> = Vec::new();
    for row in rows {
        let Ok(at) = row.created_at.parse::<Timestamp>() else {
            continue;
        };
        let local = tz.to_datetime(at);
        let entry = row_context(locale, row, &local.strftime("%H:%M").to_string());
        match groups.last_mut() {
            Some((date, entries)) if *date == local.date() => entries.push(entry),
            _ => groups.push((local.date(), vec![entry])),
        }
    }
    groups
        .into_iter()
        .map(|(date, entries)| {
            let shown = match locale {
                Locale::Vi => date.strftime("%d/%m/%Y").to_string(),
                _ => date.strftime("%b %-d, %Y").to_string(),
            };
            let label = if date == today {
                text(locale, "audit.today").replace("{date}", &shown)
            } else if today.yesterday().is_ok_and(|y| y == date) {
                text(locale, "audit.yesterday").replace("{date}", &shown)
            } else {
                shown
            };
            context! { label => label, date => date.to_string(), rows => entries }
        })
        .collect()
}

/// One row for the template.
fn row_context(locale: Locale, row: &AuditRow, time: &str) -> Value {
    let detail: Json = serde_json::from_str(&row.detail).unwrap_or(Json::Null);
    let (who, initial) = match (&row.user_name, row.action.starts_with("cli.")) {
        (Some(name), _) => (name.clone(), name.chars().next().map(String::from)),
        (None, true) => (text(locale, "audit.who_cli"), Some("›_".to_string())),
        (None, false) => (text(locale, "audit.who_unknown"), Some("?".to_string())),
    };
    let (target, href) = target(locale, row).unzip();
    context! {
        time => time,
        at => &row.created_at,
        who => who,
        initial => initial.map(|s| s.to_uppercase()),
        what => sentence(locale, &row.action, &detail, row),
        failed => row.action.ends_with("_failed"),
        target => target,
        href => href.flatten(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(action: &str, target: Option<&str>, detail: &str) -> AuditRow {
        AuditRow {
            id: 1,
            user_id: Some(1),
            user_name: Some("admin".into()),
            action: action.into(),
            target: target.map(str::to_string),
            detail: detail.into(),
            created_at: "2026-12-17T08:47:00.000Z".into(),
            post_title: None,
            post_trashed: None,
            media_name: None,
            account_name: None,
        }
    }

    #[test]
    fn rows_group_by_local_day() {
        let tz = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        let now: Timestamp = "2026-12-17T10:00:00Z".parse().unwrap();
        let mut late = row("auth.logout", None, "{}");
        late.created_at = "2026-12-16T17:30:00.000Z".into(); // 00:30 on the 17th
        let mut early = row("auth.logout", None, "{}");
        early.created_at = "2026-12-16T16:30:00.000Z".into(); // 23:30 on the 16th
        let mut old = row("auth.logout", None, "{}");
        old.created_at = "2026-12-01T01:00:00.000Z".into();
        let days = days(Locale::Vi, &tz, now, &[late, early, old]);
        let labels: Vec<String> = days
            .iter()
            .map(|d| d.get_attr("label").unwrap().to_string())
            .collect();
        assert_eq!(
            labels,
            ["Hôm nay · 17/12/2026", "Hôm qua · 16/12/2026", "01/12/2026"]
        );
    }
}
