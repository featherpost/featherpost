//! Sending queued deliveries by email and Telegram, with retries.

use serde_json::Value;

use super::{DELIVERY_FAILED_KIND, NotifyParts, Severity, alert_settings, message, raise_system};
use crate::db;
use crate::render::i18n::Locale;
use crate::repo;
use crate::repo::notifications::DueDelivery;
use crate::services::senders::SEND_TIMEOUT;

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
    use super::*;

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
}
