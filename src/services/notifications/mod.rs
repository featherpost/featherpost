//! The admin notification centre: events stored in the database, shown at
//! `/admin/notifications`, and queued for email / Telegram when external.
//!
//! The text is not stored: it is rendered at view time from `kind` and
//! `params` ([`text_key`]) in the reader's language.

mod delivery;
mod listing;
mod raise;
mod settings;
mod text;

use crate::db::Db;
use crate::services::senders::Senders;

pub(crate) use delivery::timed;
pub use delivery::{MAX_ATTEMPTS, RETRY_AFTER, deliver_next};
pub use listing::{
    KEEP, NotificationView, PER_PAGE, Tab, list, mark_all_read, mark_read, purge_older_than,
    unread_count,
};
pub use raise::{raise, raise_system};
pub use settings::{
    ALERT_EMAIL_ENABLED_KEY, ALERT_EMAIL_TO_KEY, ALERT_TELEGRAM_CHAT_KEY,
    ALERT_TELEGRAM_ENABLED_KEY, ALERT_TELEGRAM_THREAD_KEY, AlertSettings, alert_settings, channels,
};
pub use text::{Message, TEXT_KEYS, link, message, text, text_key};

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
