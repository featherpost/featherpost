//! The admin notification centre: events stored in the database, shown at
//! `/admin/notifications`, and queued for email / Telegram when external.
//!
//! The text is not stored: it is rendered at view time from `kind` and
//! `params` ([`text_key`]) in the reader's language.

use std::collections::HashMap;

use serde_json::Value;
use sqlx::SqliteConnection;

use crate::db::{self, Db};
use crate::render::i18n::{self, Locale};
use crate::repo;
use crate::repo::notifications::{DueDelivery, Filter, Reader};
use crate::repo::users::User;
use crate::security::permissions::Perm;
use crate::services::access;
use crate::services::posts::Page;
use crate::services::senders::{SEND_TIMEOUT, Senders};

/// Notifications per page.
pub const PER_PAGE: u32 = 30;
/// How long notifications are kept.
pub const KEEP: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 90);

/// How serious a notification is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

impl Severity {
    /// The stored value.
    pub fn code(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
    }

    /// The severity of a stored value (unknown values read as info).
    pub fn from_code(code: &str) -> Self {
        match code {
            "warning" => Severity::Warning,
            "critical" => Severity::Critical,
            _ => Severity::Info,
        }
    }
}

/// The outside channels an external notification goes to: enabled in the
/// settings and configured in the environment.
#[derive(Clone, Copy, Debug, Default)]
pub struct Channels {
    pub email: bool,
    pub telegram: bool,
}

/// The kind of the message "Send test alert" sends (never stored).
pub const TEST_KIND: &str = "alerts.test";

/// The weekly database check found damage (critical, sent by email and
/// Telegram too).
pub const INTEGRITY_KIND: &str = "db.integrity_failed";

/// An uploaded theme failed on a real page, which got the built-in theme
/// (once per theme and template while the process runs).
pub const THEME_FAILED_KIND: &str = "theme.render_failed";

/// An email or Telegram alert could not be sent after every attempt
/// (shown in the admin only, at most once a day per channel).
pub const DELIVERY_FAILED_KIND: &str = "alerts.delivery_failed";

/// One outside channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Email,
    Telegram,
}

impl Channel {
    /// The stored and audited name.
    pub fn code(self) -> &'static str {
        match self {
            Channel::Email => "email",
            Channel::Telegram => "telegram",
        }
    }
}

/// Settings › Alerts, as stored: booleans as JSON `true`/`false`, the
/// rest as JSON strings (`alert_email_to` comma-separated).
pub const ALERT_EMAIL_ENABLED_KEY: &str = "alert_email_enabled";
pub const ALERT_EMAIL_TO_KEY: &str = "alert_email_to";
pub const ALERT_TELEGRAM_ENABLED_KEY: &str = "alert_telegram_enabled";
pub const ALERT_TELEGRAM_CHAT_KEY: &str = "alert_telegram_chat";
pub const ALERT_TELEGRAM_THREAD_KEY: &str = "alert_telegram_thread";

/// Where external notifications go (Settings › Alerts).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlertSettings {
    pub email_enabled: bool,
    pub email_to: Vec<String>,
    pub telegram_enabled: bool,
    pub telegram_chat: String,
    pub telegram_thread: String,
}

/// The stored alert settings; a missing or unreadable value reads as off
/// or empty. A database failure is an error.
pub async fn alert_settings(db: &Db) -> Result<AlertSettings, crate::services::ServiceError> {
    let found: HashMap<String, Value> = repo::settings::get_many(
        &db.read,
        &[
            ALERT_EMAIL_ENABLED_KEY,
            ALERT_EMAIL_TO_KEY,
            ALERT_TELEGRAM_ENABLED_KEY,
            ALERT_TELEGRAM_CHAT_KEY,
            ALERT_TELEGRAM_THREAD_KEY,
        ],
    )
    .await?;
    let on = |key: &str| found.get(key).and_then(Value::as_bool).unwrap_or(false);
    let text = |key: &str| {
        found
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    Ok(AlertSettings {
        email_enabled: on(ALERT_EMAIL_ENABLED_KEY),
        email_to: text(ALERT_EMAIL_TO_KEY)
            .split(',')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_string)
            .collect(),
        telegram_enabled: on(ALERT_TELEGRAM_ENABLED_KEY),
        telegram_chat: text(ALERT_TELEGRAM_CHAT_KEY),
        telegram_thread: text(ALERT_TELEGRAM_THREAD_KEY),
    })
}

/// The channels an external notification goes to now: enabled in the
/// settings, configured in the environment, and with recipients.
pub async fn channels(db: &Db, senders: &dyn Senders) -> anyhow::Result<Channels> {
    let settings = alert_settings(db).await?;
    Ok(Channels {
        email: settings.email_enabled
            && senders.email_configured()
            && !settings.email_to.is_empty(),
        telegram: settings.telegram_enabled
            && senders.telegram_configured()
            && !settings.telegram_chat.is_empty(),
    })
}

/// Record a notification inside the caller's transaction, so an event that
/// is rolled back leaves none. `for_user` addresses it to one account
/// (administrators still see post notices); `None` is a system notice,
/// shown to administrators only. When `external`, one delivery is queued
/// per channel in `channels`; the caller wakes the sender after its commit.
pub async fn raise(
    tx: &mut SqliteConnection,
    kind: &str,
    severity: Severity,
    params: &Value,
    for_user: Option<i64>,
    external: bool,
    channels: &Channels,
) -> anyhow::Result<i64> {
    let id = repo::notifications::insert(&mut *tx, kind, severity.code(), params, for_user).await?;
    if external {
        for (on, channel) in [(channels.email, "email"), (channels.telegram, "telegram")] {
            if on {
                repo::notifications::insert_delivery(&mut *tx, id, channel).await?;
            }
        }
    }
    Ok(id)
}

/// Record a system notice in its own transaction and wake the sender when
/// deliveries were queued (`external`).
pub async fn raise_system(
    parts: &NotifyParts<'_>,
    kind: &str,
    severity: Severity,
    params: &Value,
    external: bool,
) -> anyhow::Result<()> {
    let channels = channels(parts.db, parts.senders).await?;
    let mut tx = parts.db.write.begin().await?;
    raise(&mut tx, kind, severity, params, None, external, &channels).await?;
    tx.commit().await?;
    if external {
        parts.wake.notify_one();
    }
    Ok(())
}

/// The tabs of the notification page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    All,
    Unread,
    /// Severity warning or critical.
    Warnings,
}

impl Tab {
    fn filter(self) -> Filter {
        match self {
            Tab::All => Filter::All,
            Tab::Unread => Filter::Unread,
            Tab::Warnings => Filter::Warnings,
        }
    }
}

/// One notification, ready for the page.
#[derive(Clone, Debug)]
pub struct NotificationView {
    pub id: i64,
    pub kind: String,
    pub severity: Severity,
    pub params: Value,
    pub read: bool,
    pub created_at: String,
    /// The admin page the notification is about.
    pub link: Option<String>,
}

impl From<repo::notifications::Row> for NotificationView {
    fn from(row: repo::notifications::Row) -> Self {
        let params = serde_json::from_str(&row.params).unwrap_or(Value::Null);
        let link = link(&row.kind, &params);
        Self {
            id: row.id,
            severity: Severity::from_code(&row.severity),
            read: row.read_at.is_some(),
            created_at: row.created_at,
            kind: row.kind,
            params,
            link,
        }
    }
}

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
    match kind {
        "disk.level" if param("level") == Some("ok") => "notif.disk.ok",
        "disk.level" => "notif.disk.warning",
        "post.scheduled_published" => "notif.post_published",
        "theme.installed" => "notif.theme_installed",
        "cleanup.finished" if param("status") == Some("failed") && param("error").is_some() => {
            "notif.cleanup_failed_reason"
        }
        "cleanup.finished" if param("status") == Some("failed") => "notif.cleanup_failed",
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
pub const TEXT_KEYS: [&str; 19] = [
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
    "notif.update",
    "notif.test",
    "notif.backup.failed",
    "notif.backup.check_failed",
    "notif.backup.check_ok",
    "notif.backup.stale",
    "notif.backup.unconfigured",
    "notif.unknown",
];

/// Whose notifications `actor` sees: their own, and for administrators
/// also system notices and every post notice.
fn reader(actor: &User) -> Reader {
    Reader {
        user_id: actor.id,
        admin: access::can(actor, Perm::SystemNotices),
    }
}

/// One page of a tab of what `actor` sees, newest first. `page` starts at 1.
pub async fn list(
    db: &Db,
    actor: &User,
    tab: Tab,
    page: u32,
) -> anyhow::Result<Page<NotificationView>> {
    let page = page.max(1);
    let filter = tab.filter();
    let reader = reader(actor);
    let total = repo::notifications::count(&db.read, reader, filter).await?;
    let offset = i64::from(page - 1) * i64::from(PER_PAGE);
    let rows =
        repo::notifications::list(&db.read, reader, filter, i64::from(PER_PAGE), offset).await?;
    Ok(Page {
        items: rows.into_iter().map(NotificationView::from).collect(),
        total,
        page,
        per_page: PER_PAGE,
    })
}

/// How many notifications `actor` sees are unread.
pub async fn unread_count(db: &Db, actor: &User) -> Result<i64, crate::services::ServiceError> {
    Ok(repo::notifications::count(&db.read, reader(actor), Filter::Unread).await?)
}

/// Mark one notification read; returns its link (`None` when it has none,
/// does not exist or is not one `actor` sees, which is left unchanged).
/// The read state is on the notification, shared by everyone who sees it.
pub async fn mark_read(
    db: &Db,
    actor: &User,
    id: i64,
) -> Result<Option<String>, crate::services::ServiceError> {
    let row = repo::notifications::mark_read(&db.write, reader(actor), id).await?;
    Ok(row.and_then(|row| NotificationView::from(row).link))
}

/// Mark every notification `actor` sees read; returns how many changed.
pub async fn mark_all_read(db: &Db, actor: &User) -> Result<u64, crate::services::ServiceError> {
    Ok(repo::notifications::mark_all_read(&db.write, reader(actor)).await?)
}

/// Delete notifications created before `cutoff`, with their deliveries.
pub async fn purge_older_than(db: &Db, cutoff: jiff::Timestamp) -> anyhow::Result<u64> {
    repo::notifications::delete_older_than(&db.write, &db::timestamp(cutoff)).await
}

/// Waits before the next try after attempt 1, 2, … 5 failed.
pub const RETRY_AFTER: [jiff::SignedDuration; 5] = [
    jiff::SignedDuration::from_mins(1),
    jiff::SignedDuration::from_mins(5),
    jiff::SignedDuration::from_mins(30),
    jiff::SignedDuration::from_hours(2),
    jiff::SignedDuration::from_hours(6),
];
/// A delivery is `failed` after this many attempts.
pub const MAX_ATTEMPTS: i64 = 6;
/// The longest error text kept in `last_error`.
const MAX_ERROR_CHARS: usize = 500;

/// The parts of the state the notification sender works on.
pub struct NotifyParts<'a> {
    pub db: &'a Db,
    pub senders: &'a dyn Senders,
    /// Wakes the sender after a commit that queued deliveries.
    pub wake: &'a tokio::sync::Notify,
    /// `https://admin-host` for links in outgoing messages, when known.
    pub admin_base: Option<String>,
}

/// What owns the sender's state (the application state).
pub trait NotifySource {
    /// The parts the sender works on.
    fn notify_parts(&self) -> NotifyParts<'_>;
}

/// Send the oldest due delivery, if any; `false` when none is due. A
/// failed send is recorded (attempt count, redacted error, next try or
/// `failed`); a delivery that cannot be sent as the settings are now (its
/// channel switched off or without a recipient) is `failed` at once, with
/// the reason. Only a database failure is an error.
pub async fn deliver_next(parts: &NotifyParts<'_>, now: jiff::Timestamp) -> anyhow::Result<bool> {
    let Some(due) = repo::notifications::next_due(&parts.db.read, &db::timestamp(now)).await?
    else {
        return Ok(false);
    };
    match send(parts, &due).await? {
        Ok(()) => {
            // The message is out: losing this write would send it again, so
            // a busy database gets a few more tries.
            let at = db::timestamp(now);
            let mut tries = 0;
            loop {
                match repo::notifications::delivery_sent(&parts.db.write, due.id, &at).await {
                    Ok(()) => break,
                    Err(err) if tries < 3 => {
                        tries += 1;
                        tracing::warn!(error = %format!("{err:#}"), tries, "notifications: cannot record a sent message yet");
                        tokio::time::sleep(std::time::Duration::from_millis(500 * tries)).await;
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        Err(not_sent) => {
            let (err, retry) = match not_sent {
                NotSent::Failed(err) => (err, true),
                NotSent::Unsendable(err) => (err, false),
            };
            let error: String = err.chars().take(MAX_ERROR_CHARS).collect();
            let attempts = due.attempts + 1;
            let (status, next) = if !retry || attempts >= MAX_ATTEMPTS {
                ("failed", now)
            } else {
                let wait = RETRY_AFTER[usize::try_from(attempts - 1).unwrap_or(0)];
                ("pending", now + wait)
            };
            tracing::warn!(
                delivery = due.id,
                channel = %due.channel,
                attempts,
                status,
                error = %error,
                "notification: sending failed"
            );
            repo::notifications::delivery_failed(
                &parts.db.write,
                due.id,
                attempts,
                status,
                &error,
                &db::timestamp(next),
            )
            .await?;
            // A channel switched off or without a recipient was the
            // reader's own choice: only real send failures are reported.
            if status == "failed" && retry {
                given_up(parts, &due.channel, &error).await?;
            }
        }
    }
    Ok(true)
}

/// A delivery was given up: say so in the admin, since nobody reads the
/// log, at most once a day per channel. Never sent out itself, so a broken
/// channel cannot feed on its own failures.
async fn given_up(parts: &NotifyParts<'_>, channel: &str, error: &str) -> anyhow::Result<()> {
    // The clock `created_at` is stamped with.
    let since = db::timestamp(jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24));
    if repo::notifications::raised_since(
        &parts.db.read,
        DELIVERY_FAILED_KIND,
        "channel",
        channel,
        &since,
    )
    .await?
    {
        return Ok(());
    }
    let params = serde_json::json!({ "channel": channel, "error": error });
    raise_system(
        parts,
        DELIVERY_FAILED_KIND,
        Severity::Warning,
        &params,
        false,
    )
    .await
}

/// Why a delivery was not sent.
enum NotSent {
    /// The send failed (or the sender is not configured): tried again.
    Failed(String),
    /// Its channel is switched off or has no recipient (or is unknown):
    /// trying again cannot help.
    Unsendable(String),
}

/// Render and send one delivery, in the site language, within
/// [`SEND_TIMEOUT`]. The inner result is the send's.
async fn send(parts: &NotifyParts<'_>, due: &DueDelivery) -> anyhow::Result<Result<(), NotSent>> {
    let site = crate::services::settings::site(parts.db).await?;
    let settings = alert_settings(parts.db).await?;
    let locale = Locale::from_code(site.language.code()).unwrap_or(Locale::En);
    let params: Value = serde_json::from_str(&due.params).unwrap_or(Value::Null);
    let msg = message(
        locale,
        &site.title,
        &due.kind,
        &params,
        parts.admin_base.as_deref(),
    );
    let senders = parts.senders;
    let message_id = message_id(due.id, parts.admin_base.as_deref());
    let thread = Some(settings.telegram_thread.as_str()).filter(|t| !t.is_empty());
    let unsendable = |why: &str| Ok(Err(NotSent::Unsendable(why.to_string())));
    let failed = |why: &str| Ok(Err(NotSent::Failed(why.to_string())));
    let sending = match due.channel.as_str() {
        "email" if !settings.email_enabled => return unsendable("email alerts are off"),
        "email" if !senders.email_configured() => {
            return failed("email is not configured (SMTP_URL, SMTP_FROM)");
        }
        "email" if settings.email_to.is_empty() => return unsendable("no email recipients"),
        "email" => {
            senders.send_email_with_id(&settings.email_to, &msg.subject, &msg.body, &message_id)
        }
        "telegram" if !settings.telegram_enabled => {
            return unsendable("Telegram alerts are off");
        }
        "telegram" if !senders.telegram_configured() => {
            return failed("Telegram is not configured (TELEGRAM_BOT_TOKEN)");
        }
        "telegram" if settings.telegram_chat.is_empty() => return unsendable("no Telegram chat"),
        "telegram" => senders.send_telegram(&settings.telegram_chat, thread, &msg.chat),
        other => return unsendable(&format!("unknown channel {other:?}")),
    };
    Ok(timed(sending).await.map_err(NotSent::Failed))
}

/// The `Message-ID` of delivery `id`, the same on every attempt: a retry
/// after a send whose result was lost is then the same message.
fn message_id(id: i64, admin_base: Option<&str>) -> String {
    let host = admin_base
        .and_then(|base| base.split_once("://").map(|(_, rest)| rest))
        .map(|host| host.trim_end_matches('/'))
        .filter(|host| !host.is_empty() && !host.contains(['/', '@', '<', '>', ' ']))
        .unwrap_or("featherpost.invalid");
    format!("featherpost-delivery-{id}@{host}")
}

/// A send that gives up after [`SEND_TIMEOUT`].
pub(crate) async fn timed(
    sending: impl std::future::Future<Output = Result<(), String>>,
) -> Result<(), String> {
    tokio::time::timeout(SEND_TIMEOUT, sending)
        .await
        .unwrap_or_else(|_| Err("timed out after 20 s".to_string()))
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_delivery_keeps_one_message_id() {
        assert_eq!(
            message_id(7, Some("https://admin.example.com")),
            "featherpost-delivery-7@admin.example.com"
        );
        assert_eq!(
            message_id(7, Some("https://admin.example.com/")),
            message_id(7, Some("https://admin.example.com"))
        );
        assert_eq!(
            message_id(8, None),
            "featherpost-delivery-8@featherpost.invalid"
        );
        assert_eq!(
            message_id(9, Some("https://a b")),
            "featherpost-delivery-9@featherpost.invalid"
        );
    }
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
