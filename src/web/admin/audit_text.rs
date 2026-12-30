//! The audit log's words: the sentence that says what an action did, and
//! what it was done to with a link, in the admin's language.

use serde_json::Value as Json;

use super::text;
use crate::render::i18n::{self, Locale};
use crate::services::audit::AuditRow;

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
pub(super) fn sentence(locale: Locale, action: &str, detail: &Json, row: &AuditRow) -> String {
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
        "portfolio.deleted" if detail.get("pdf_removed") == Some(&Json::Bool(true)) => {
            t("portfolio_deleted_pdf")
        }
        // The PDF was the About page's before the portfolio had it.
        "about.pdf_uploaded" | "portfolio.pdf_uploaded" => {
            t("about_pdf_uploaded").replace("{name}", field(detail, "name"))
        }
        "about.pdf_label" | "portfolio.pdf_label" => {
            match detail.get("label").and_then(Json::as_str) {
                Some(label) => t("about_pdf_label").replace("{label}", label),
                None => t("about_pdf_label_reset"),
            }
        }
        "portfolio.host" => match detail.get("host").and_then(Json::as_str) {
            Some(host) => t("portfolio_host").replace("{host}", host),
            None => t("portfolio_host_removed"),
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
        "site.reset" => {
            let n = |key: &str| detail.get(key).and_then(Json::as_u64).unwrap_or(0);
            let themes = detail
                .get("themes")
                .and_then(Json::as_array)
                .map_or(0, Vec::len);
            // "1 theme", "2 themes": the count with its own word.
            let counted = |what: &str, count: u64| {
                let one = if count == 1 { "_one" } else { "" };
                text(locale, &format!("audit.count.{what}{one}")).replace("{n}", &count.to_string())
            };
            t("site_reset")
                .replace("{themes}", &counted("themes", themes as u64))
                .replace(
                    "{notifications}",
                    &counted("notifications", n("notifications")),
                )
                .replace("{audit}", &counted("audit", n("audit_rows")))
        }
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
pub(super) fn target(locale: Locale, row: &AuditRow) -> Option<(String, Option<String>)> {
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
                Some("/admin/posts?status=trash".to_string()),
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
        "portfolio_page" => return section("nav.portfolio", "/admin/portfolio"),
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
        assert_eq!(
            say(
                "site.reset",
                Some("settings:system"),
                r#"{"settings":4,"themes":[["mono","0.4.1"],["paper","1.0.0"]],"site_images":1,"view_days":9,"notifications":14,"audit_rows":326}"#
            ),
            "Khôi phục mặc định (2 theme, 14 thông báo, 326 dòng nhật ký)"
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
            "portfolio.created",
            "portfolio.deleted",
            "portfolio.links_changed",
            "portfolio.pdf_removed",
            "portfolio.pdf_confirmed",
            "portfolio.published",
            "portfolio.unpublished",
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
            "site.reset",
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
            Some("/admin/posts?status=trash")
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
}
