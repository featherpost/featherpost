//! Settings › Alerts: where disk alerts and new-version notices go outside
//! the admin (email, Telegram), and "Send test alert".

use crate::security::permissions::Perm;
use crate::services::access;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::db::Db;
use crate::render::i18n::Locale;
use crate::repo;
use crate::security::rate_limit::RateLimiter;
use crate::services::ServiceError;
use crate::services::notifications::{
    ALERT_EMAIL_ENABLED_KEY, ALERT_EMAIL_TO_KEY, ALERT_TELEGRAM_CHAT_KEY,
    ALERT_TELEGRAM_ENABLED_KEY, ALERT_TELEGRAM_THREAD_KEY, AlertSettings, Channel, NotifyParts,
    TEST_KIND, alert_settings, message, timed,
};
use crate::services::users::User;

/// The most email recipients.
pub const MAX_EMAILS: usize = 10;
/// How often "Send test alert" may run.
pub const TEST_EVERY: Duration = Duration::from_secs(30);
/// The rate-limit key of "Send test alert" (one for the whole app).
const TEST_KEY: &str = "alerts:test";

/// Values submitted by the Alerts form.
pub struct AlertsInput<'a> {
    pub email_enabled: bool,
    pub email_to: &'a str,
    pub telegram_enabled: bool,
    pub telegram_chat: &'a str,
    pub telegram_thread: &'a str,
    /// Whether the server can send email (SMTP) and Telegram messages (a
    /// bot): a channel without its sender cannot be switched on.
    pub email_configured: bool,
    pub telegram_configured: bool,
}

/// `local@domain`: one `@`, both sides non-empty, no spaces or characters
/// that would make it more than one address.
pub(crate) fn valid_email(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && address.len() <= 254
        && !address
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "<>()[]\\,;:\"".contains(c))
}

/// `-?\d{1,20}` (a chat ID) or `@[A-Za-z0-9_]{5,32}` (a public username).
fn valid_chat(chat: &str) -> bool {
    if let Some(name) = chat.strip_prefix('@') {
        return (5..=32).contains(&name.len())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    }
    let digits = chat.strip_prefix('-').unwrap_or(chat);
    (1..=20).contains(&digits.len()) && digits.chars().all(|c| c.is_ascii_digit())
}

/// Empty or `\d{1,10}`.
fn valid_thread(thread: &str) -> bool {
    thread.is_empty() || (thread.len() <= 10 && thread.chars().all(|c| c.is_ascii_digit()))
}

/// The recipients typed in the form, comma-separated; empty parts are
/// dropped. Each one is checked whole, so `a b@c.d` is refused.
fn parse_emails(text: &str) -> Result<Vec<String>, ServiceError> {
    let addresses: Vec<String> = text
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_string)
        .collect();
    if addresses.len() > MAX_EMAILS {
        return Err(ServiceError::InvalidInput("error.alert_email_count"));
    }
    if !addresses.iter().all(|a| valid_email(a)) {
        return Err(ServiceError::InvalidInput("error.alert_email"));
    }
    Ok(addresses)
}

/// Validate and store the alert settings; recorded in the audit log with
/// the changed field names and the values, the addresses only counted.
/// A channel switched on needs its recipients (an address, a chat).
pub async fn save_alerts(
    db: &Db,
    actor: &User,
    input: &AlertsInput<'_>,
) -> Result<(), ServiceError> {
    access::require(actor, Perm::SettingsManage)?;
    let email_to = parse_emails(input.email_to)?;
    if input.email_enabled && email_to.is_empty() {
        return Err(ServiceError::InvalidInput("error.alert_email"));
    }
    let chat = input.telegram_chat.trim();
    if (input.telegram_enabled || !chat.is_empty()) && !valid_chat(chat) {
        return Err(ServiceError::InvalidInput("error.alert_chat"));
    }
    let thread = input.telegram_thread.trim();
    if !valid_thread(thread) {
        return Err(ServiceError::InvalidInput("error.alert_thread"));
    }
    let old = alert_settings(db).await?;
    // Switching on needs the sender; a channel already on stays on (its
    // sender may be missing for a while), so the page keeps it.
    let new = AlertSettings {
        email_enabled: input.email_enabled && (input.email_configured || old.email_enabled),
        email_to,
        telegram_enabled: input.telegram_enabled
            && (input.telegram_configured || old.telegram_enabled),
        telegram_chat: chat.to_string(),
        telegram_thread: thread.to_string(),
    };
    let changed: Vec<&str> = [
        ("email_enabled", old.email_enabled != new.email_enabled),
        ("email_to", old.email_to != new.email_to),
        (
            "telegram_enabled",
            old.telegram_enabled != new.telegram_enabled,
        ),
        ("telegram_chat", old.telegram_chat != new.telegram_chat),
        (
            "telegram_thread",
            old.telegram_thread != new.telegram_thread,
        ),
    ]
    .into_iter()
    .filter_map(|(name, differs)| differs.then_some(name))
    .collect();

    let mut tx = db.write.begin().await.map_err(anyhow::Error::from)?;
    repo::settings::set(&mut *tx, ALERT_EMAIL_ENABLED_KEY, &new.email_enabled).await?;
    repo::settings::set(&mut *tx, ALERT_EMAIL_TO_KEY, &new.email_to.join(", ")).await?;
    repo::settings::set(&mut *tx, ALERT_TELEGRAM_ENABLED_KEY, &new.telegram_enabled).await?;
    repo::settings::set(&mut *tx, ALERT_TELEGRAM_CHAT_KEY, &new.telegram_chat).await?;
    repo::settings::set(&mut *tx, ALERT_TELEGRAM_THREAD_KEY, &new.telegram_thread).await?;
    repo::audit::insert(
        &mut *tx,
        Some(actor.id),
        "settings.alerts",
        Some("settings:alerts"),
        &json!({
            "changed": changed,
            "email_enabled": new.email_enabled,
            "email_count": new.email_to.len(),
            "telegram_enabled": new.telegram_enabled,
            "telegram_chat": new.telegram_chat,
            "telegram_thread": new.telegram_thread,
        }),
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(())
}

/// Send a test message right away (not through the outbox) to each
/// channel that is switched on and configured, all at once, each within
/// the send timeout, in the site language. Allowed once per [`TEST_EVERY`]
/// (`Conflict("too_soon")`); audited as `alerts.test`. The error texts
/// come from the senders, which redact every secret.
pub async fn send_test(
    parts: &NotifyParts<'_>,
    limiter: &RateLimiter,
    actor: &User,
) -> Result<Vec<(Channel, Result<(), String>)>, ServiceError> {
    access::require(actor, Perm::SettingsManage)?;
    if limiter
        .once_per(TEST_KEY, TEST_EVERY, Instant::now())
        .is_err()
    {
        return Err(ServiceError::Conflict("too_soon"));
    }
    let settings = alert_settings(parts.db).await?;
    let site = crate::services::settings::site(parts.db).await?;
    let locale = Locale::from_code(site.language.code()).unwrap_or(Locale::En);
    let msg = message(
        locale,
        &site.title,
        TEST_KIND,
        &Value::Null,
        parts.admin_base.as_deref(),
    );
    let senders = parts.senders;
    // Both channels at the same time: the admin waits for the slower one
    // only (each is bounded by the send timeout).
    let email = async {
        if settings.email_enabled && senders.email_configured() && !settings.email_to.is_empty() {
            let sent = timed(senders.send_email(&settings.email_to, &msg.subject, &msg.body)).await;
            Some((Channel::Email, sent))
        } else {
            None
        }
    };
    let telegram = async {
        if settings.telegram_enabled
            && senders.telegram_configured()
            && !settings.telegram_chat.is_empty()
        {
            let thread = Some(settings.telegram_thread.as_str()).filter(|t| !t.is_empty());
            let sent =
                timed(senders.send_telegram(&settings.telegram_chat, thread, &msg.chat)).await;
            Some((Channel::Telegram, sent))
        } else {
            None
        }
    };
    let (email, telegram) = tokio::join!(email, telegram);
    let results: Vec<_> = [email, telegram].into_iter().flatten().collect();
    let detail: serde_json::Map<String, Value> = results
        .iter()
        .map(|(channel, sent)| {
            let value = match sent {
                Ok(()) => json!({ "ok": true }),
                Err(err) => json!({ "ok": false, "error": err }),
            };
            (channel.code().to_string(), value)
        })
        .collect();
    repo::audit::insert(
        &parts.db.write,
        Some(actor.id),
        "alerts.test",
        Some("settings:alerts"),
        &json!({ "results": detail }),
    )
    .await?;
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails() {
        assert!(valid_email("a@b.c"));
        assert!(valid_email("first.last+tag@example.com"));
        for bad in ["a b@c.d", "a@", "@b", "ab", "a@b@c", "a<x>@b.c", "a@b,c"] {
            assert!(!valid_email(bad), "{bad}");
        }
        assert_eq!(parse_emails(" a@b.c , d@e.f ,").unwrap().len(), 2);
        let eleven: Vec<String> = (0..11).map(|i| format!("u{i}@x.y")).collect();
        assert!(matches!(
            parse_emails(&eleven.join(",")),
            Err(ServiceError::InvalidInput("error.alert_email_count"))
        ));
    }

    #[test]
    fn chats_and_threads() {
        for good in ["-1001234567890", "12345", "@my_channel", "@abcde"] {
            assert!(valid_chat(good), "{good}");
        }
        for bad in [
            "@ab",
            "",
            "-",
            "@has space",
            "12a",
            "123456789012345678901",
            "@a-b-c-d",
        ] {
            assert!(!valid_chat(bad), "{bad}");
        }
        assert!(valid_thread(""));
        assert!(valid_thread("42"));
        assert!(!valid_thread("12a"));
        assert!(!valid_thread("12345678901"));
    }
}
