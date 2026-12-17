//! `/admin/audit`: the audit log, for administrators. Rows newest first,
//! grouped by day in the site's time zone, filtered by group of actions
//! and by who did them, 50 a page. Each row says what happened in the
//! admin's language and links to what it was done to, as it is now.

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

use super::{Page, locale_for, render_page, text};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::{self, Locale};
use crate::repo::audit::{AuditRow, Group, Who};
use crate::services::{self, audit};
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
    let page = super::notifications::page_number(query.page.as_deref());
    let (rows, more) = audit::page(&state.db, &current.user, group, who, page).await?;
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
        active: "settings",
        user: Some(&current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "more",
            days => days,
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

/// A string field of the detail, or "".
fn field<'a>(detail: &'a Json, key: &str) -> &'a str {
    detail.get(key).and_then(Json::as_str).unwrap_or_default()
}

/// A role's name.
fn role(locale: Locale, code: &str) -> String {
    match code {
        "admin" | "editor" | "author" => text(locale, &format!("role.{code}")),
        _ => code.to_string(),
    }
}

/// `{name} {version}` of a theme key (`default` is the built-in theme).
fn theme_label(locale: Locale, key: &str) -> String {
    match key.split_once('@') {
        Some((name, version)) => format!("{name} {version}"),
        None if key == fp_theme::BUILTIN_NAME => text(locale, "themes.builtin_name"),
        None => key.to_string(),
    }
}

/// What happened, as a sentence in the admin's language. An action this
/// build does not know shows its code.
fn sentence(locale: Locale, action: &str, detail: &Json, row: &AuditRow) -> String {
    let t = |key: &str| text(locale, &format!("audit.do.{key}"));
    let bytes = |key: &str| {
        detail
            .get(key)
            .and_then(Json::as_u64)
            .map(|n| i18n::format_bytes(locale, n))
            .unwrap_or_default()
    };
    match action {
        "auth.login_succeeded" if field(detail, "method") == "google" => t("login_google"),
        "auth.login_failed" => {
            let reason = field(detail, "reason");
            let key = match (field(detail, "method"), field(detail, "purpose"), reason) {
                ("google", "invite", _) => "login_failed_invite",
                ("google", "link", _) => "login_failed_link",
                ("google", _, "unlinked") => "login_failed_unlinked",
                (_, _, "wrong_password") => "login_failed_password",
                (_, _, "unknown_user") => "login_failed_unknown",
                (_, _, "disabled") => "login_failed_disabled",
                _ => "login_failed",
            };
            t(key)
        }
        "account.sessions_revoked" | "user.sessions_revoked" => {
            let count = detail.get("count").and_then(Json::as_u64).unwrap_or(0);
            let key = if action == "user.sessions_revoked" {
                "user_sessions_revoked"
            } else {
                "sessions_revoked"
            };
            t(key).replace("{count}", &count.to_string())
        }
        "post.created" => match (detail.get("import"), field(detail, "kind")) {
            (Some(import), _) => t("post_imported").replace("{name}", field(import, "name")),
            (None, "html") => t("post_created_html"),
            _ => t("post_created"),
        },
        "post.revision_added" => match detail.get("import") {
            Some(import) => t("post_reimported").replace("{name}", field(import, "name")),
            None => t("post_revision_added"),
        },
        "post.html_version_added" | "post.html_rolled_back" => {
            let version = detail
                .get("version")
                .map(Json::to_string)
                .unwrap_or_default();
            t(&action.replace('.', "_")).replace("{version}", &version)
        }
        "post.meta_saved" if detail.get("cover_media_id").is_some() => t("post_cover"),
        "post.purged" => {
            let title = field(detail, "title");
            if title.is_empty() {
                t("post_purged_untitled")
            } else {
                t("post_purged").replace("{title}", title)
            }
        }
        "about.deleted" if detail.get("pdf_removed") == Some(&Json::Bool(true)) => {
            t("about_deleted_pdf")
        }
        "about.pdf_uploaded" => t("about_pdf_uploaded").replace("{name}", field(detail, "name")),
        "about.pdf_label" => match detail.get("label").and_then(Json::as_str) {
            Some(label) => t("about_pdf_label").replace("{label}", label),
            None => t("about_pdf_label_reset"),
        },
        "media.upload" if detail.get("existing") == Some(&Json::Bool(true)) => {
            t("media_upload_existing")
        }
        "media.upload" => t("media_upload").replace("{size}", &bytes("bytes")),
        "media.recompress" => t("media_recompress")
            .replace("{before}", &bytes("bytes_before"))
            .replace("{after}", &bytes("bytes_after")),
        "theme.install" | "theme.delete" | "theme.activate" | "theme.options" => {
            let key = row
                .target
                .as_deref()
                .and_then(|t| t.strip_prefix("theme:"))
                .unwrap_or_default();
            t(&action.replace('.', "_")).replace("{theme}", &theme_label(locale, key))
        }
        "settings.logo" | "settings.icon" | "settings.cover" => {
            let what = &action["settings.".len()..];
            let how = match field(detail, "action") {
                "remove" => "remove",
                "position" => "position",
                _ => "set",
            };
            t(&format!("{what}_{how}"))
        }
        "user.invited" | "user.joined" => {
            t(&action.replace('.', "_")).replace("{role}", &role(locale, field(detail, "role")))
        }
        "user.role_changed" => t("user_role_changed")
            .replace("{from}", &role(locale, field(detail, "from")))
            .replace("{to}", &role(locale, field(detail, "to"))),
        "user.google_unlinked" if detail.get("by_admin") == Some(&Json::Bool(true)) => {
            t("user_google_unlinked_admin")
        }
        _ if action.starts_with("storage.") => {
            let tool = &action["storage.".len()..];
            let name = i18n::translate(locale, &format!("storage.tool.{tool}"))
                .unwrap_or(tool)
                .to_string();
            let key = if field(detail, "status") == "done" {
                "storage_run"
            } else {
                "storage_run_stopped"
            };
            t(key).replace("{tool}", &name)
        }
        _ => i18n::translate(locale, &format!("audit.do.{}", action.replace('.', "_")))
            .map_or_else(|| action.to_string(), str::to_string),
    }
}

/// What the row was done to, and a link to it when there is one.
fn target(locale: Locale, row: &AuditRow) -> Option<(String, Option<String>)> {
    let target = row.target.as_deref()?;
    if let Some(id) = target.strip_prefix("post:") {
        if row.action == "post.purged" {
            return None;
        }
        let Some(title) = &row.post_title else {
            return Some((text(locale, "audit.gone_post").replace("{id}", id), None));
        };
        let title = if title.is_empty() {
            text(locale, "posts.untitled")
        } else {
            format!("“{title}”")
        };
        return Some(if row.post_trashed == Some(true) {
            (
                text(locale, "audit.in_trash").replace("{title}", &title),
                Some("/admin/trash".to_string()),
            )
        } else {
            (title, Some(format!("/admin/posts/{id}/edit")))
        });
    }
    if let Some(id) = target.strip_prefix("media:") {
        return Some(match &row.media_name {
            Some(name) => (name.clone(), Some(format!("/admin/media?id={id}"))),
            None => (text(locale, "audit.gone_media").replace("{id}", id), None),
        });
    }
    if let Some(key) = target.strip_prefix("theme:") {
        return Some((
            theme_label(locale, key),
            Some("/admin/blog/theme".to_string()),
        ));
    }
    let section = |key: &str, href: &str| Some((text(locale, key), Some(href.to_string())));
    match target {
        "about_page" => return section("blog.section_about", "/admin/blog/about"),
        "settings:site" => return section("blog.section_info", "/admin/blog/info"),
        "settings:fonts" => return section("blog.section_fonts", "/admin/blog/fonts"),
        "settings:alerts" => return section("settings.alerts", "/admin/settings/alerts"),
        "settings:backup" => return section("settings.backup", "/admin/settings/backup"),
        "settings:system" => return section("settings.system", "/admin/settings/system"),
        _ if target.starts_with("site_image:") => {
            return section("blog.section_logo", "/admin/blog/logo");
        }
        _ => {}
    }
    if row.action.starts_with("storage.") {
        return Some((
            text(locale, "audit.cleanup_run").replace("{id}", target),
            Some("/admin/storage".to_string()),
        ));
    }
    if row.action.starts_with("user.") || row.action.starts_with("cli.") {
        if let Some(name) = &row.account_name {
            return Some((name.clone(), Some(format!("/admin/users/{target}"))));
        }
        if row.action.contains("invite") || row.action == "user.invited" {
            return Some((
                text(locale, "audit.invite_link").replace("{id}", target),
                Some("/admin/users".to_string()),
            ));
        }
        if row.action == "user.reset_email_sent" {
            return Some((
                text(locale, "audit.reset_link").replace("{id}", target),
                Some("/admin/users".to_string()),
            ));
        }
    }
    None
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

    fn say(action: &str, target: Option<&str>, detail: &str) -> String {
        let row = row(action, target, detail);
        sentence(
            Locale::Vi,
            action,
            &serde_json::from_str(detail).unwrap(),
            &row,
        )
    }

    #[test]
    fn sentences_use_the_detail() {
        assert_eq!(
            say("auth.login_failed", None, r#"{"reason":"wrong_password"}"#),
            "Đăng nhập không được: sai mật khẩu"
        );
        assert_eq!(
            say(
                "about.pdf_label",
                Some("about_page"),
                r#"{"label":"Tải portfolio"}"#
            ),
            "Đổi chữ trên nút tải PDF thành “Tải portfolio”"
        );
        assert_eq!(
            say("theme.install", Some("theme:mono@0.4.1"), "{}"),
            "Cài theme mono 0.4.1"
        );
        assert_eq!(
            say("user.invited", Some("12"), r#"{"role":"author"}"#),
            "Tạo link mời với vai trò Tác giả"
        );
        assert_eq!(
            say("storage.trash", Some("3"), r#"{"status":"done"}"#),
            "Chạy công cụ “Làm trống thùng rác”"
        );
        // Unknown actions show their code.
        assert_eq!(say("future.thing", None, "{}"), "future.thing");
    }

    #[test]
    fn every_known_action_has_a_sentence() {
        for action in [
            "auth.login_succeeded",
            "auth.logout",
            "account.password_changed",
            "account.password_change_failed",
            "account.username_changed",
            "account.username_change_failed",
            "account.export_password_failed",
            "account.preferences_changed",
            "account.password_reset",
            "cli.admin_created",
            "cli.password_reset",
            "setup.completed",
            "post.created",
            "post.revision_added",
            "post.display_mode_changed",
            "post.meta_saved",
            "post.published",
            "post.unpublished",
            "post.scheduled",
            "post.unscheduled",
            "post.trashed",
            "post.restored",
            "post.revision_restored",
            "about.created",
            "about.replaced",
            "about.deleted",
            "about.pdf_removed",
            "about.pdf_confirmed",
            "media.alt",
            "media.delete",
            "theme.activate",
            "theme.delete",
            "theme.options",
            "settings.fonts",
            "settings.site_changed",
            "settings.alerts",
            "settings.backup",
            "settings.system",
            "alerts.test",
            "backup.run",
            "backup.export",
            "backup.drive_connected",
            "backup.drive_disconnected",
            "user.invite_renewed",
            "user.invite_revoked",
            "user.invite_email_sent",
            "user.reset_email_sent",
            "user.reset_link_created",
            "user.google_linked",
            "user.google_unlinked",
            "user.google_link_password_failed",
            "user.google_unlink_password_failed",
            "user.disabled",
            "user.enabled",
        ] {
            for locale in [Locale::Vi, Locale::En] {
                let row = row(action, None, "{}");
                let said = sentence(locale, action, &Json::Null, &row);
                assert_ne!(said, action, "{action} has no sentence in {locale:?}");
            }
        }
    }

    #[test]
    fn targets_link_to_what_still_exists() {
        let mut post = row("post.published", Some("post:9"), "{}");
        post.post_title = Some("Đà Lạt".into());
        post.post_trashed = Some(false);
        assert_eq!(
            target(Locale::Vi, &post),
            Some(("“Đà Lạt”".into(), Some("/admin/posts/9/edit".into())))
        );
        post.post_trashed = Some(true);
        assert_eq!(
            target(Locale::Vi, &post).unwrap().1.as_deref(),
            Some("/admin/trash")
        );
        post.post_title = None;
        assert_eq!(target(Locale::Vi, &post).unwrap().1, None);

        let invite = row("user.invited", Some("12"), "{}");
        assert_eq!(
            target(Locale::Vi, &invite),
            Some(("Link mời #12".into(), Some("/admin/users".into())))
        );
        let mut locked = row("user.disabled", Some("2"), "{}");
        locked.account_name = Some("Lan".into());
        assert_eq!(
            target(Locale::Vi, &locked),
            Some(("Lan".into(), Some("/admin/users/2".into())))
        );
        assert_eq!(target(Locale::Vi, &row("auth.logout", None, "{}")), None);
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
