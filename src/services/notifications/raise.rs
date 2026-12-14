//! Recording a notification, inside the caller's transaction or in its
//! own.

use serde_json::Value;
use sqlx::SqliteConnection;

use super::{Channels, NotifyParts, Severity, channels};
use crate::repo;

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
