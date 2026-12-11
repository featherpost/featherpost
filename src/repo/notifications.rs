//! The `notifications` table and its email / Telegram deliveries.

use anyhow::Context;
use sqlx::SqliteExecutor;

/// One stored notification.
#[derive(Debug, sqlx::FromRow)]
pub struct Row {
    pub id: i64,
    pub kind: String,
    pub severity: String,
    /// JSON object.
    pub params: String,
    pub read_at: Option<String>,
    pub created_at: String,
}

/// Which rows a list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Unread,
    /// Severity `warning` or `critical`.
    Warnings,
}

impl Filter {
    /// A fixed SQL condition; never built from input.
    fn clause(self) -> &'static str {
        match self {
            Filter::All => "1",
            Filter::Unread => "read_at IS NULL",
            Filter::Warnings => "severity IN ('warning', 'critical')",
        }
    }
}

/// Insert a notification; returns its id.
pub async fn insert(
    db: impl SqliteExecutor<'_>,
    kind: &str,
    severity: &str,
    params: &serde_json::Value,
) -> anyhow::Result<i64> {
    let id = sqlx::query_scalar(
        "INSERT INTO notifications (kind, severity, params) VALUES (?, ?, ?) RETURNING id",
    )
    .bind(kind)
    .bind(severity)
    .bind(params.to_string())
    .fetch_one(db)
    .await
    .context("cannot insert a notification")?;
    Ok(id)
}

/// Queue one delivery of a notification on `channel` (`email`, `telegram`).
pub async fn insert_delivery(
    db: impl SqliteExecutor<'_>,
    notification_id: i64,
    channel: &str,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO notification_deliveries (notification_id, channel) VALUES (?, ?)")
        .bind(notification_id)
        .bind(channel)
        .execute(db)
        .await
        .context("cannot queue a notification delivery")?;
    Ok(())
}

/// Rows matching `filter`, newest first.
pub async fn list(
    db: impl SqliteExecutor<'_>,
    filter: Filter,
    limit: i64,
    offset: i64,
) -> anyhow::Result<Vec<Row>> {
    let sql = format!(
        "SELECT id, kind, severity, params, read_at, created_at FROM notifications \
         WHERE {} ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?",
        filter.clause()
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(limit)
        .bind(offset)
        .fetch_all(db)
        .await
        .context("cannot list notifications")
}

/// How many rows match `filter`.
pub async fn count(db: impl SqliteExecutor<'_>, filter: Filter) -> anyhow::Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) FROM notifications WHERE {}",
        filter.clause()
    );
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(db)
        .await
        .context("cannot count notifications")
}

/// Mark one notification read (it keeps its first read time); returns the
/// row, or `None` when it does not exist.
pub async fn mark_read(db: impl SqliteExecutor<'_>, id: i64) -> anyhow::Result<Option<Row>> {
    sqlx::query_as(
        "UPDATE notifications \
         SET read_at = coalesce(read_at, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) \
         WHERE id = ? RETURNING id, kind, severity, params, read_at, created_at",
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .context("cannot mark a notification read")
}

/// Mark every unread notification read; returns how many changed.
pub async fn mark_all_read(db: impl SqliteExecutor<'_>) -> anyhow::Result<u64> {
    let done = sqlx::query(
        "UPDATE notifications SET read_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') \
         WHERE read_at IS NULL",
    )
    .execute(db)
    .await
    .context("cannot mark notifications read")?;
    Ok(done.rows_affected())
}

/// Delete notifications created before `cutoff` (RFC 3339 UTC, the
/// format of `created_at`); their deliveries go with them (cascade).
pub async fn delete_older_than(db: impl SqliteExecutor<'_>, cutoff: &str) -> anyhow::Result<u64> {
    let done = sqlx::query("DELETE FROM notifications WHERE created_at < ?")
        .bind(cutoff)
        .execute(db)
        .await
        .context("cannot delete old notifications")?;
    Ok(done.rows_affected())
}

/// A pending delivery that is due, with its notification.
#[derive(Debug, sqlx::FromRow)]
pub struct DueDelivery {
    pub id: i64,
    pub channel: String,
    pub attempts: i64,
    pub kind: String,
    /// JSON object.
    pub params: String,
}

/// The oldest pending delivery due at `now` (RFC 3339 UTC, the format of
/// `next_try_at`), if any.
pub async fn next_due(
    db: impl SqliteExecutor<'_>,
    now: &str,
) -> anyhow::Result<Option<DueDelivery>> {
    sqlx::query_as(
        "SELECT d.id, d.channel, d.attempts, n.kind, n.params \
         FROM notification_deliveries d JOIN notifications n ON n.id = d.notification_id \
         WHERE d.status = 'pending' AND d.next_try_at <= ? \
         ORDER BY d.next_try_at, d.id LIMIT 1",
    )
    .bind(now)
    .fetch_optional(db)
    .await
    .context("cannot read the due notification deliveries")
}

/// Record a delivery as sent at `at`.
pub async fn delivery_sent(db: impl SqliteExecutor<'_>, id: i64, at: &str) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE notification_deliveries \
         SET status = 'sent', attempts = attempts + 1, sent_at = ?, last_error = NULL \
         WHERE id = ?",
    )
    .bind(at)
    .bind(id)
    .execute(db)
    .await
    .context("cannot record a sent notification")?;
    Ok(())
}

/// Record a failed attempt: the new attempt count, `status` (`pending` or
/// `failed`), the error and the next try.
pub async fn delivery_failed(
    db: impl SqliteExecutor<'_>,
    id: i64,
    attempts: i64,
    status: &str,
    error: &str,
    next_try_at: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE notification_deliveries \
         SET attempts = ?, status = ?, last_error = ?, next_try_at = ? WHERE id = ?",
    )
    .bind(attempts)
    .bind(status)
    .bind(error)
    .bind(next_try_at)
    .bind(id)
    .execute(db)
    .await
    .context("cannot record a failed notification delivery")?;
    Ok(())
}

/// One delivery as stored.
#[derive(Debug, sqlx::FromRow)]
pub struct Delivery {
    pub id: i64,
    pub notification_id: i64,
    pub channel: String,
    pub status: String,
    pub attempts: i64,
    pub next_try_at: String,
    pub last_error: Option<String>,
    pub sent_at: Option<String>,
}

/// The deliveries of a notification, in queue order.
pub async fn deliveries(
    db: impl SqliteExecutor<'_>,
    notification_id: i64,
) -> anyhow::Result<Vec<Delivery>> {
    sqlx::query_as(
        "SELECT id, notification_id, channel, status, attempts, next_try_at, last_error, sent_at \
         FROM notification_deliveries WHERE notification_id = ? ORDER BY id",
    )
    .bind(notification_id)
    .fetch_all(db)
    .await
    .context("cannot read notification deliveries")
}
