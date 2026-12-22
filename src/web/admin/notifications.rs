//! `/admin/notifications`: the notification centre the bell opens.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::services::ServiceError;
use crate::services::notifications::{self, NotificationView, Severity, Tab};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

use super::{Page, locale_for, render_page, text};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/notifications", get(list))
        .route("/admin/notifications/read-all", post(read_all))
        .route("/admin/notifications/{id}/read", post(read_one))
}

/// The tabs, in display order: query value, catalog key, tab.
const TABS: [(&str, &str, Tab); 3] = [
    ("all", "notif.tab_all", Tab::All),
    ("unread", "notif.tab_unread", Tab::Unread),
    ("warnings", "notif.tab_warnings", Tab::Warnings),
];

/// The tab named in a query (`all` when missing or unknown).
fn tab_named(name: Option<&str>) -> (&'static str, Tab) {
    TABS.iter()
        .find(|(n, _, _)| Some(*n) == name)
        .map_or(("all", Tab::All), |(n, _, tab)| (*n, *tab))
}

/// The list URL of a tab and page.
fn list_url(tab: &str, page: u32) -> String {
    let mut pairs: Vec<(&str, String)> = Vec::new();
    if tab != "all" {
        pairs.push(("tab", tab.to_string()));
    }
    if page > 1 {
        pairs.push(("page", page.to_string()));
    }
    let query = serde_urlencoded::to_string(&pairs).unwrap_or_default();
    if query.is_empty() {
        "/admin/notifications".to_string()
    } else {
        format!("/admin/notifications?{query}")
    }
}

/// The page number in a query: a stray value shows page 1.
pub(super) fn page_number(value: Option<&str>) -> u32 {
    value
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1)
}

#[derive(Deserialize)]
struct ListQuery {
    tab: Option<String>,
    page: Option<String>,
}

/// "5 minutes ago" style text for `created_at` (RFC 3339) seen at `now`.
pub(super) fn relative_time(locale: Locale, created_at: &str, now: jiff::Timestamp) -> String {
    let Ok(at) = created_at.parse::<jiff::Timestamp>() else {
        return created_at.to_string();
    };
    let secs = now.duration_since(at).as_secs().max(0);
    let (key, n) = match secs {
        0..60 => return text(locale, "notif.just_now"),
        60..3_600 => ("notif.minutes_ago", secs / 60),
        3_600..86_400 => ("notif.hours_ago", secs / 3_600),
        _ => ("notif.days_ago", secs / 86_400),
    };
    text(locale, key).replace("{n}", &n.to_string())
}

/// Where a notification comes from, and what its link opens.
fn source_and_action(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "disk.level" | "cleanup.finished" => ("notif.source_storage", "notif.action_storage"),
        "post.scheduled_published" => ("notif.source_schedule", "notif.action_post"),
        "theme.installed" | notifications::THEME_FAILED_KIND => {
            ("notif.source_theme", "notif.action_theme")
        }
        notifications::DELIVERY_FAILED_KIND => ("notif.source_system", "notif.action_alerts"),
        kind if kind.starts_with("backup.") => ("notif.source_backup", "notif.action_backup"),
        _ => ("notif.source_system", "notif.action_update"),
    }
}

/// "Đã gửi email, Telegram", "Gửi Telegram lỗi", or "Chỉ trong admin" when
/// it went nowhere else.
fn delivery_text(locale: Locale, deliveries: &[(String, String)]) -> String {
    if deliveries.is_empty() {
        return text(locale, "notif.delivery_admin_only");
    }
    let channel = |c: &str| match c {
        "telegram" => text(locale, "notif.channel_telegram"),
        _ => text(locale, "notif.channel_email"),
    };
    let mut parts = Vec::new();
    for (status, key) in [
        ("sent", "notif.delivery_sent"),
        ("pending", "notif.delivery_pending"),
        ("failed", "notif.delivery_channel_failed"),
    ] {
        let channels: Vec<String> = deliveries
            .iter()
            .filter(|(_, s)| s == status)
            .map(|(c, _)| channel(c))
            .collect();
        if !channels.is_empty() {
            parts.push(text(locale, key).replace("{channels}", &channels.join(", ")));
        }
    }
    parts.join(" · ")
}

pub(super) fn item(locale: Locale, n: &NotificationView, now: jiff::Timestamp) -> Value {
    let (source, action) = source_and_action(&n.kind);
    context! {
        id => n.id,
        text => notifications::text(locale, &n.kind, &n.params),
        severity => n.severity.code(),
        severity_key => match n.severity {
            Severity::Info => None,
            Severity::Warning => Some("notif.severity_warning"),
            Severity::Critical => Some("notif.severity_critical"),
        },
        read => n.read,
        created_at => &n.created_at,
        when => relative_time(locale, &n.created_at, now),
        source_key => source,
        delivery => delivery_text(locale, &n.deliveries),
        action_key => n.link.is_some().then_some(action),
    }
}

async fn list(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<ListQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let locale = locale_for(&headers, Some(&current));
    let (tab_name, tab) = tab_named(query.tab.as_deref());
    let mut result = notifications::list(
        &state.db,
        &current.user,
        tab,
        page_number(query.page.as_deref()),
    )
    .await
    .map_err(ServiceError::from)?;
    let pages = result.pages();
    // Past the end (after marking read on the last page of Unread): the last page.
    if result.page > pages {
        result = notifications::list(&state.db, &current.user, tab, pages)
            .await
            .map_err(ServiceError::from)?;
    }
    let now = jiff::Timestamp::now();
    let items: Vec<Value> = result.items.iter().map(|n| item(locale, n, now)).collect();
    let tabs: Vec<Value> = TABS
        .iter()
        .map(|(name, key, _)| {
            context! { key => *key, href => list_url(name, 1), current => *name == tab_name }
        })
        .collect();
    let empty_key = match tab {
        Tab::All => "notif.empty",
        Tab::Unread => "notif.empty_unread",
        Tab::Warnings => "notif.empty_warnings",
    };
    let current_page = result.page;
    let page = Page {
        template: "notifications.html",
        active: "notifications",
        user: Some(&current),
        csrf: Some(&csrf.value),
        extra: context! {
            // Phones reach the bell from the overview.
            tab_active => "dashboard",
            items => items,
            notif_tabs => tabs,
            tab => tab_name,
            page_no => current_page,
            empty_key => empty_key,
            prev_url => (current_page > 1).then(|| list_url(tab_name, current_page - 1)),
            next_url => (current_page < pages).then(|| list_url(tab_name, current_page + 1)),
        },
    };
    let html = render_page(&state, &headers, page).await?;
    Ok(csrf.attach(html.into_response()))
}

/// The list a form came from.
#[derive(Deserialize)]
struct BackTo {
    tab: Option<String>,
    page: Option<String>,
}

impl BackTo {
    fn url(&self) -> String {
        let (tab, _) = tab_named(self.tab.as_deref());
        list_url(tab, page_number(self.page.as_deref()))
    }
}

/// `POST /admin/notifications/{id}/read`: mark it read, then open what it
/// is about, or go back to the list when it links nowhere.
async fn read_one(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    CsrfForm(back): CsrfForm<BackTo>,
) -> Result<Redirect, AppError> {
    let link = notifications::mark_read(&state.db, &current.user, id).await?;
    Ok(Redirect::to(&link.unwrap_or_else(|| back.url())))
}

/// `POST /admin/notifications/read-all`: back to the same tab.
async fn read_all(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(back): CsrfForm<BackTo>,
) -> Result<Redirect, AppError> {
    notifications::mark_all_read(&state.db, &current.user).await?;
    let (tab, _) = tab_named(back.tab.as_deref());
    Ok(Redirect::to(&list_url(tab, 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_times() {
        let now: jiff::Timestamp = "2026-12-11T12:00:00Z".parse().unwrap();
        let vi = Locale::Vi;
        assert_eq!(
            relative_time(vi, "2026-12-11T11:59:30.000Z", now),
            "Vừa xong"
        );
        assert_eq!(
            relative_time(vi, "2026-12-11T11:50:00.000Z", now),
            "10 phút trước"
        );
        assert_eq!(
            relative_time(vi, "2026-12-11T09:00:00.000Z", now),
            "3 giờ trước"
        );
        assert_eq!(
            relative_time(vi, "2026-12-08T12:00:00.000Z", now),
            "3 ngày trước"
        );
        assert_eq!(relative_time(vi, "garbage", now), "garbage");
    }

    #[test]
    fn delivery_texts() {
        let vi = Locale::Vi;
        let d = |c: &str, s: &str| (c.to_string(), s.to_string());
        assert_eq!(delivery_text(vi, &[]), "Chỉ trong admin");
        assert_eq!(
            delivery_text(vi, &[d("email", "sent"), d("telegram", "sent")]),
            "Đã gửi email, Telegram"
        );
        assert_eq!(
            delivery_text(vi, &[d("email", "sent"), d("telegram", "failed")]),
            "Đã gửi email · Gửi Telegram lỗi"
        );
        assert_eq!(
            delivery_text(Locale::En, &[d("email", "pending")]),
            "Sending by email"
        );
    }

    #[test]
    fn list_urls() {
        assert_eq!(list_url("all", 1), "/admin/notifications");
        assert_eq!(
            list_url("unread", 2),
            "/admin/notifications?tab=unread&page=2"
        );
        assert_eq!(tab_named(Some("nope")).0, "all");
    }
}
