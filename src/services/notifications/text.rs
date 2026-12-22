//! What a notification says and links to, in the reader's language, and
//! the message sent outside the admin.

use serde_json::Value;

use super::{DELIVERY_FAILED_KIND, INTEGRITY_KIND, TEST_KIND, THEME_FAILED_KIND};
use crate::render::i18n::{self, Locale};

/// The admin page a notification links to.
pub fn link(kind: &str, params: &Value) -> Option<String> {
    match kind {
        "disk.level" | "cleanup.finished" => Some("/admin/storage".to_string()),
        "post.scheduled_published" => params
            .get("id")
            .and_then(Value::as_i64)
            .map(|id| format!("/admin/posts/{id}/edit")),
        "theme.installed" => Some("/admin/blog/theme".to_string()),
        "update.available" => Some("/admin/settings/system".to_string()),
        TEST_KIND | DELIVERY_FAILED_KIND => Some("/admin/settings/alerts".to_string()),
        THEME_FAILED_KIND => Some("/admin/blog/theme".to_string()),
        "backup.failed"
            if params
                .get("code")
                .and_then(Value::as_str)
                .is_some_and(|code| {
                    crate::services::backup::alerts::AUTH_CODES.contains(&code)
                }) =>
        {
            Some("/admin/settings/backup".to_string())
        }
        "backup.failed" | "backup.check_failed" | "backup.check_ok" => {
            Some("/admin/storage/backups".to_string())
        }
        "backup.stale" => Some("/admin/storage".to_string()),
        "backup.unconfigured" => Some("/admin/settings/backup".to_string()),
        // No link: administrators act in Members, the account itself in
        // Settings › Account, and one link cannot fit both readers.
        _ => None,
    }
}

/// The admin catalog key of a notification's text. Its `{name}`
/// placeholders are filled from `params`.
pub fn text_key(kind: &str, params: &Value) -> &'static str {
    let param = |name: &str| params.get(name).and_then(Value::as_str);
    // "1 item" against "2 items".
    let one = params.get("done").and_then(Value::as_u64) == Some(1);
    match kind {
        "disk.level" if param("level") == Some("ok") => "notif.disk.ok",
        "disk.level" => "notif.disk.warning",
        "post.scheduled_published" => "notif.post_published",
        "theme.installed" => "notif.theme_installed",
        "cleanup.finished" if param("status") == Some("failed") && param("error").is_some() => {
            if one {
                "notif.cleanup_failed_reason_one"
            } else {
                "notif.cleanup_failed_reason"
            }
        }
        "cleanup.finished" if param("status") == Some("failed") => {
            if one {
                "notif.cleanup_failed_one"
            } else {
                "notif.cleanup_failed"
            }
        }
        "cleanup.finished" if one => "notif.cleanup_done_one",
        "cleanup.finished" => "notif.cleanup_done",
        "update.available" => "notif.update",
        TEST_KIND => "notif.test",
        "backup.failed" => "notif.backup.failed",
        "backup.check_failed" => "notif.backup.check_failed",
        "backup.check_ok" => "notif.backup.check_ok",
        "backup.stale" => "notif.backup.stale",
        "backup.unconfigured" => "notif.backup.unconfigured",
        crate::services::user_identities::LINKED_KIND => "notif.google_linked",
        INTEGRITY_KIND => "notif.integrity_failed",
        THEME_FAILED_KIND => "notif.theme_render_failed",
        DELIVERY_FAILED_KIND => "notif.delivery_failed",
        _ => "notif.unknown",
    }
}

/// A param as text: sizes (`free`, `freed`) in the locale's units, a
/// cleanup failure code (`error`) as its reason in the locale, other
/// numbers and strings as they are.
fn param_text(locale: Locale, name: &str, value: &Value) -> String {
    match value {
        Value::String(s) if name == "error" => crate::services::cleanup::failure_key(s)
            .and_then(|key| i18n::translate(locale, key))
            .map_or_else(|| s.clone(), str::to_string),
        Value::String(s) => s.clone(),
        Value::Number(n) if matches!(name, "free" | "freed") => n
            .as_u64()
            .map_or_else(|| n.to_string(), |b| i18n::format_bytes(locale, b)),
        other => other.to_string(),
    }
}

/// The text of a notification in `locale`: its catalog string with each
/// `{name}` filled from the params, in one pass. `{reason}` is the
/// `backup.error.<code>` text of the `code` param (the code itself when
/// the catalog has none).
pub fn text(locale: Locale, kind: &str, params: &Value) -> String {
    let key = text_key(kind, params);
    let template = i18n::translate(locale, key).unwrap_or(key);
    i18n::fill(template, |name| match params.get(name) {
        Some(value) => Some(param_text(locale, name, value)),
        None if name == "reason" => params.get("code").and_then(Value::as_str).map(|code| {
            i18n::translate(locale, &format!("backup.error.{code}"))
                .map_or_else(|| code.to_string(), str::to_string)
        }),
        None => None,
    })
}

/// A notification as sent outside the admin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Email subject: `[site] text`.
    pub subject: String,
    /// Email body: the text, then the admin link when there is one.
    pub body: String,
    /// Telegram text: the subject, then the admin link when there is one
    /// (the text appears once).
    pub chat: String,
}

/// The outgoing message of a notification in `locale`; the link is
/// absolute only when the admin's address is known (`admin_base`).
pub fn message(
    locale: Locale,
    site: &str,
    kind: &str,
    params: &Value,
    admin_base: Option<&str>,
) -> Message {
    let catalog = |key: &'static str| i18n::translate(locale, key).unwrap_or(key);
    let text = text(locale, kind, params);
    let subject = i18n::fill(catalog("notif.out_subject"), |name| match name {
        "site" => Some(site.to_string()),
        "text" => Some(text.clone()),
        _ => None,
    });
    let open = match (admin_base, link(kind, params)) {
        (Some(base), Some(path)) => {
            let url = format!("{base}{path}");
            let line = i18n::fill(catalog("notif.out_open"), |name| {
                (name == "url").then(|| url.clone())
            });
            format!("\n\n{line}")
        }
        _ => String::new(),
    };
    Message {
        body: format!("{text}{open}"),
        chat: format!("{subject}{open}"),
        subject,
    }
}

/// Every key [`text_key`] can return.
pub const TEXT_KEYS: [&str; 22] = [
    "notif.google_linked",
    "notif.integrity_failed",
    "notif.theme_render_failed",
    "notif.delivery_failed",
    "notif.disk.warning",
    "notif.disk.ok",
    "notif.post_published",
    "notif.theme_installed",
    "notif.cleanup_done",
    "notif.cleanup_failed",
    "notif.cleanup_failed_reason",
    "notif.cleanup_done_one",
    "notif.cleanup_failed_one",
    "notif.cleanup_failed_reason_one",
    "notif.update",
    "notif.test",
    "notif.backup.failed",
    "notif.backup.check_failed",
    "notif.backup.check_ok",
    "notif.backup.stale",
    "notif.backup.unconfigured",
    "notif.unknown",
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_keys_by_kind() {
        assert_eq!(
            text_key("disk.level", &json!({"level": "ok"})),
            "notif.disk.ok"
        );
        assert_eq!(
            text_key("disk.level", &json!({"level": "critical"})),
            "notif.disk.warning"
        );
        assert_eq!(
            text_key("cleanup.finished", &json!({"status": "failed"})),
            "notif.cleanup_failed"
        );
        assert_eq!(
            text_key(
                "cleanup.finished",
                &json!({"status": "failed", "error": "vacuum_too_big"})
            ),
            "notif.cleanup_failed_reason"
        );
        assert_eq!(
            text_key("cleanup.finished", &json!({"status": "done"})),
            "notif.cleanup_done"
        );
        assert_eq!(
            text_key("cleanup.finished", &json!({"status": "done", "done": 1})),
            "notif.cleanup_done_one"
        );
        assert_eq!(
            text_key("cleanup.finished", &json!({"status": "failed", "done": 1})),
            "notif.cleanup_failed_one"
        );
        assert_eq!(text_key("nope", &json!({})), "notif.unknown");
    }

    #[test]
    fn text_fills_params_once_with_sizes_in_the_locale() {
        let params = json!({"level": "warning", "percent": 82, "free": 7_200_000_000_u64});
        let out = text(Locale::Vi, "disk.level", &params);
        assert!(out.contains("82%"), "{out}");
        assert!(out.contains("7,2 GB"), "{out}");
        assert!(!out.contains('{'), "{out}");
        let out = text(
            Locale::En,
            "post.scheduled_published",
            &json!({"title": "{id} x"}),
        );
        assert!(out.contains("{id} x"), "{out}");
    }

    #[test]
    fn messages_carry_the_site_and_the_admin_link() {
        let params = json!({"level": "critical", "percent": 91, "free": 900_000_000_u64});
        let msg = message(
            Locale::En,
            "My blog",
            "disk.level",
            &params,
            Some("https://admin.example.com"),
        );
        assert!(msg.subject.starts_with("[My blog] "), "{}", msg.subject);
        assert!(msg.subject.contains("91%"), "{}", msg.subject);
        assert!(
            msg.body.contains("https://admin.example.com/admin/storage"),
            "{}",
            msg.body
        );
        assert_eq!(
            msg.chat,
            format!(
                "{}\n\nOpen in the admin: https://admin.example.com/admin/storage",
                msg.subject
            )
        );
        let local = message(Locale::Vi, "B", "disk.level", &params, None);
        assert_eq!(local.chat, local.subject);
        assert!(!local.body.contains("http"), "{}", local.body);
    }

    #[test]
    fn backup_texts_fill_the_reason_from_the_code() {
        let failed = json!({"run_id": 3, "time": "15:00", "code": "drive_unauthorized"});
        assert_eq!(
            text(Locale::Vi, "backup.failed", &failed),
            "Sao lưu lúc 15:00 thất bại: Google Drive từ chối quyền truy cập. \
             Kết nối lại trong Cài đặt › Backup."
        );
        let out = text(Locale::En, "backup.failed", &failed);
        assert!(out.contains("15:00") && !out.contains('{'), "{out}");
        // An unknown code shows as it is.
        let odd = json!({"time": "15:00", "code": "odd"});
        assert!(text(Locale::En, "backup.failed", &odd).contains("odd"));
        let ok = json!({"run_id": 4, "stamp": "08/12 03:00"});
        assert_eq!(
            text(Locale::Vi, "backup.check_ok", &ok),
            "Kiểm tra khôi phục backup (bản 08/12 03:00): đạt."
        );
        let bad = json!({"run_id": 4, "stamp": "08/12 03:00", "code": "pack_missing"});
        let out = text(Locale::Vi, "backup.check_failed", &bad);
        assert!(out.contains("08/12 03:00") && !out.contains('{'), "{out}");
    }

    #[test]
    fn texts_exist_in_both_locales() {
        let kinds = [
            ("backup.failed", json!({"code": "network"})),
            ("backup.check_failed", json!({"code": "integrity"})),
            ("backup.check_ok", json!({})),
            ("backup.stale", json!({})),
            ("backup.unconfigured", json!({})),
            (INTEGRITY_KIND, json!({})),
            (
                THEME_FAILED_KIND,
                json!({"theme": "paper 1.0.0", "template": "post.html"}),
            ),
            (
                DELIVERY_FAILED_KIND,
                json!({"channel": "email", "error": "timed out"}),
            ),
            (
                crate::services::user_identities::LINKED_KIND,
                json!({"email": "a@b.c", "username": "kei"}),
            ),
        ];
        for locale in [Locale::En, Locale::Vi] {
            for (kind, params) in &kinds {
                let key = text_key(kind, params);
                assert_ne!(key, "notif.unknown", "{kind}");
                assert!(TEXT_KEYS.contains(&key), "{key} not in TEXT_KEYS");
                assert!(i18n::translate(locale, key).is_some(), "{key}");
            }
            for code in crate::services::backup::ERROR_CODES {
                let key = format!("backup.error.{code}");
                assert!(i18n::translate(locale, &key).is_some(), "{key}");
            }
        }
    }

    #[test]
    fn backup_links() {
        let failed = |code: &str| link("backup.failed", &json!({ "code": code }));
        for code in ["drive_unauthorized", "passphrase"] {
            assert_eq!(failed(code).as_deref(), Some("/admin/settings/backup"));
        }
        assert_eq!(failed("network").as_deref(), Some("/admin/storage/backups"));
        for kind in ["backup.check_failed", "backup.check_ok"] {
            assert_eq!(
                link(kind, &json!({})).as_deref(),
                Some("/admin/storage/backups")
            );
        }
        assert_eq!(
            link("backup.stale", &json!({})).as_deref(),
            Some("/admin/storage")
        );
        assert_eq!(
            link("backup.unconfigured", &json!({})).as_deref(),
            Some("/admin/settings/backup")
        );
    }

    #[test]
    fn links_by_kind() {
        assert_eq!(
            link("post.scheduled_published", &json!({"id": 7})).as_deref(),
            Some("/admin/posts/7/edit")
        );
        assert_eq!(link("post.scheduled_published", &json!({})), None);
        assert_eq!(
            link("update.available", &json!({})).as_deref(),
            Some("/admin/settings/system")
        );
    }
}
