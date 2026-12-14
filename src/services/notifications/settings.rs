//! Settings › Alerts: where external notifications go, and the channels
//! they go to now.

use std::collections::HashMap;

use serde_json::Value;

use super::Channels;
use crate::db::Db;
use crate::repo;
use crate::services::senders::Senders;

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
