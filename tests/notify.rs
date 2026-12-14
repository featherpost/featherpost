//! Email and Telegram delivery through the outbox: retries, failure,
//! redaction, configuration and the sender's own task. A fake replaces the
//! real senders: no test opens a network connection.

mod common;

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use common::*;
use featherpost::config::Config;
use featherpost::jobs::notify::deliver_due;
use featherpost::repo;
use featherpost::services::notifications::{self, Severity};
use featherpost::services::senders::{BoxFuture, Senders, redact};
use featherpost::services::storage::DiskUsage;
use jiff::{SignedDuration, Timestamp};
use serde_json::json;

const HOST: &str = "localhost";
const GB: u64 = 1_000_000_000;

/// What the fake was asked to send: (channel, target, text).
type Sent = Vec<(String, String, String)>;

#[derive(Default)]
struct Fake {
    email: bool,
    telegram: bool,
    /// Every send fails with this text.
    fail: Option<String>,
    /// Every send waits this long first.
    sleep: Option<Duration>,
    calls: AtomicU32,
    sent: Mutex<Sent>,
}

impl Fake {
    async fn answer(&self, record: (String, String, String)) -> Result<(), String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(wait) = self.sleep {
            tokio::time::sleep(wait).await;
        }
        self.sent.lock().unwrap().push(record);
        self.fail.clone().map_or(Ok(()), Err)
    }
}

impl Senders for Fake {
    fn email_configured(&self) -> bool {
        self.email
    }

    fn telegram_configured(&self) -> bool {
        self.telegram
    }

    fn send_email<'a>(
        &'a self,
        to: &'a [String],
        subject: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        let record = ("email".into(), to.join(","), format!("{subject}\n{body}"));
        Box::pin(self.answer(record))
    }

    fn send_telegram<'a>(
        &'a self,
        chat: &'a str,
        thread: Option<&'a str>,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        let target = format!("{chat}/{}", thread.unwrap_or("-"));
        Box::pin(self.answer(("telegram".into(), target, text.into())))
    }
    fn latest_release(
        &self,
    ) -> BoxFuture<'_, Result<featherpost::services::updates::Release, String>> {
        Box::pin(async { Err("not in this test".to_string()) })
    }
}

async fn set(app: &TestApp, key: &str, value: serde_json::Value) {
    repo::settings::set(&app.db.write, key, &value)
        .await
        .unwrap();
}

/// Email to two addresses and Telegram to a chat topic, switched on.
async fn alerts_on(app: &TestApp) {
    set(app, "alert_email_enabled", json!(true)).await;
    set(app, "alert_email_to", json!("a@example.com, b@example.com")).await;
    set(app, "alert_telegram_enabled", json!(true)).await;
    set(app, "alert_telegram_chat", json!("-1001234567890")).await;
    set(app, "alert_telegram_thread", json!("7")).await;
}

/// Raise an external disk notice on the channels configured now.
async fn raise_external(app: &TestApp) -> i64 {
    let channels = notifications::channels(&app.db, app.state.senders.as_ref())
        .await
        .unwrap();
    let mut tx = app.db.write.begin().await.unwrap();
    let id = notifications::raise(
        &mut tx,
        "disk.level",
        Severity::Critical,
        &json!({"level": "critical", "percent": 91, "free": 9 * GB}),
        None,
        true,
        &channels,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

async fn deliveries(app: &TestApp, id: i64) -> Vec<repo::notifications::Delivery> {
    repo::notifications::deliveries(&app.db.read, id)
        .await
        .unwrap()
}

fn fake(app: &mut TestApp, fake: Fake) -> Arc<Fake> {
    let fake = Arc::new(fake);
    app.state.senders = fake.clone();
    fake
}

#[tokio::test]
async fn sends_in_the_site_language_with_the_admin_link() {
    let mut app = app_with(&[
        ("DEPLOY_MODE", "split"),
        ("PUBLIC_HOST", "blog.example.com"),
        ("ADMIN_HOST", "admin.example.com"),
        ("PAGES_HOST", "pages.example.com"),
    ])
    .await;
    let fake = fake(
        &mut app,
        Fake {
            email: true,
            telegram: true,
            ..Fake::default()
        },
    );
    alerts_on(&app).await;
    set(&app, "site_language", json!("vi")).await;
    set(&app, "site_title", json!("Sổ tay")).await;
    let id = raise_external(&app).await;

    assert_eq!(deliver_due(&app.state, Timestamp::now()).await.unwrap(), 2);
    let rows = deliveries(&app, id).await;
    assert!(
        rows.iter()
            .all(|d| d.status == "sent" && d.sent_at.is_some())
    );
    let sent = fake.sent.lock().unwrap().clone();
    assert_eq!(sent[0].0, "email");
    assert_eq!(sent[0].1, "a@example.com,b@example.com");
    assert!(
        sent[0].2.starts_with("[Sổ tay] Ổ đĩa đã dùng 91%"),
        "{}",
        sent[0].2
    );
    assert!(
        sent[0].2.contains("9 GB") || sent[0].2.contains("9,0 GB"),
        "{}",
        sent[0].2
    );
    assert!(
        sent[0]
            .2
            .contains("https://admin.example.com/admin/storage"),
        "{}",
        sent[0].2
    );
    assert_eq!(sent[1].0, "telegram");
    assert_eq!(sent[1].1, "-1001234567890/7");
    assert_eq!(
        sent[1].2,
        "[Sổ tay] Ổ đĩa đã dùng 91%. Còn 9,0 GB.\n\n\
         Mở trong trang quản trị: https://admin.example.com/admin/storage"
    );
    // Nothing more is due.
    assert_eq!(deliver_due(&app.state, Timestamp::now()).await.unwrap(), 0);
}

#[tokio::test]
async fn retries_then_fails_after_six_attempts() {
    let mut app = app_with(&[]).await;
    let fake = fake(
        &mut app,
        Fake {
            email: true,
            fail: Some("connection refused".into()),
            ..Fake::default()
        },
    );
    alerts_on(&app).await;
    let id = raise_external(&app).await;
    let rows = deliveries(&app, id).await;
    assert_eq!(rows.len(), 1, "telegram is not configured");

    // Stored times keep milliseconds.
    let mut now = Timestamp::from_millisecond(Timestamp::now().as_millisecond()).unwrap();
    let steps = [
        SignedDuration::from_mins(1),
        SignedDuration::from_mins(5),
        SignedDuration::from_mins(30),
        SignedDuration::from_hours(2),
        SignedDuration::from_hours(6),
    ];
    for (attempt, step) in steps.iter().enumerate() {
        assert_eq!(deliver_due(&app.state, now).await.unwrap(), 1);
        let d = &deliveries(&app, id).await[0];
        assert_eq!(d.status, "pending");
        assert_eq!(d.attempts, attempt as i64 + 1);
        assert_eq!(d.last_error.as_deref(), Some("connection refused"));
        let next: Timestamp = d.next_try_at.parse().unwrap();
        assert_eq!(
            next.duration_since(now).as_secs(),
            step.as_secs(),
            "attempt {}",
            attempt + 1
        );
        // Not due a second before the next try.
        let early = next - SignedDuration::from_secs(1);
        assert_eq!(deliver_due(&app.state, early).await.unwrap(), 0);
        now = next;
    }
    assert_eq!(deliver_due(&app.state, now).await.unwrap(), 1);
    let d = &deliveries(&app, id).await[0];
    assert_eq!(d.status, "failed");
    assert_eq!(d.attempts, 6);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 6);
    // A failed delivery is never tried again; the notification stays.
    let later = now + SignedDuration::from_hours(48);
    assert_eq!(deliver_due(&app.state, later).await.unwrap(), 0);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 6);
    let (_, _, body) = get_signed_in(&app, HOST, "/admin/notifications", &[]).await;
    assert!(body.contains("91%"), "the in-admin notice is still there");
    // The give-up is told in the admin, never sent out itself.
    assert!(
        body.contains("An alert could not be sent by email: connection refused"),
        "{body}"
    );
    assert_eq!(given_up(&app).await, 1);

    // Another alert failing the same day adds no second notice.
    let again = raise_external(&app).await;
    for _ in 0..6 {
        now += SignedDuration::from_hours(7);
        deliver_due(&app.state, now).await.unwrap();
    }
    assert_eq!(deliveries(&app, again).await[0].status, "failed");
    assert_eq!(given_up(&app).await, 1);
}

/// The `alerts.delivery_failed` notices recorded, none of them sent out.
async fn given_up(app: &TestApp) -> i64 {
    let (count, queued): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), (SELECT COUNT(*) FROM notification_deliveries d \
         JOIN notifications n ON n.id = d.notification_id \
         WHERE n.kind = 'alerts.delivery_failed') \
         FROM notifications WHERE kind = 'alerts.delivery_failed'",
    )
    .fetch_one(&app.db.read)
    .await
    .unwrap();
    assert_eq!(queued, 0);
    count
}

#[tokio::test]
async fn a_channel_switched_off_or_without_recipient_fails_at_once() {
    let mut app = app_with(&[]).await;
    let fake = fake(
        &mut app,
        Fake {
            email: true,
            telegram: true,
            ..Fake::default()
        },
    );
    alerts_on(&app).await;
    let id = raise_external(&app).await;
    assert_eq!(deliveries(&app, id).await.len(), 2);
    // Queued, then email is switched off and the Telegram chat removed.
    set(&app, "alert_email_enabled", json!(false)).await;
    set(&app, "alert_telegram_chat", json!("")).await;

    let now = Timestamp::now();
    assert_eq!(deliver_due(&app.state, now).await.unwrap(), 2);
    let mut rows = deliveries(&app, id).await;
    rows.sort_by(|a, b| a.channel.cmp(&b.channel));
    for (d, reason) in rows
        .iter()
        .zip(["email alerts are off", "no Telegram chat"])
    {
        assert_eq!(d.status, "failed", "{}: no retry", d.channel);
        assert_eq!(d.attempts, 1);
        assert_eq!(d.last_error.as_deref(), Some(reason));
    }
    // Nothing was sent, and nothing is tried again.
    let later = now + SignedDuration::from_hours(1);
    assert_eq!(deliver_due(&app.state, later).await.unwrap(), 0);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    // Switched off on purpose: not reported as a failure.
    assert_eq!(given_up(&app).await, 0);
}

#[tokio::test]
async fn a_delivery_not_yet_due_is_not_attempted() {
    let mut app = app_with(&[]).await;
    let fake = fake(
        &mut app,
        Fake {
            telegram: true,
            ..Fake::default()
        },
    );
    alerts_on(&app).await;
    let id = raise_external(&app).await;
    let past = Timestamp::now() - SignedDuration::from_mins(5);
    assert_eq!(deliver_due(&app.state, past).await.unwrap(), 0);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    assert_eq!(deliveries(&app, id).await[0].status, "pending");
}

#[tokio::test]
async fn errors_are_stored_without_secrets_from_the_real_senders() {
    assert_eq!(
        redact("auth failed for bot123:ABC", &["123:ABC"]),
        "auth failed for bot***"
    );
    assert!(!redact("auth failed for bot123:ABC", &["123:ABC"]).contains("123:ABC"));
}

#[tokio::test]
async fn email_without_smtp_url_queues_nothing() {
    let app = app_with(&[]).await;
    assert!(!app.state.senders.email_configured());
    alerts_on(&app).await;
    // The storage job, at a critical level.
    *app.state.disk_probe.write().unwrap() = Some(DiskUsage::new(100 * GB, 9 * GB));
    featherpost::jobs::storage::tick(&app.state).await.unwrap();
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM notifications WHERE kind = 'disk.level'")
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    assert_eq!(ids.len(), 1, "the in-admin notice is raised");
    assert!(deliveries(&app, ids[0]).await.is_empty());
}

#[tokio::test]
async fn the_storage_job_queues_on_configured_channels() {
    let mut app = app_with(&[]).await;
    fake(
        &mut app,
        Fake {
            email: true,
            telegram: true,
            ..Fake::default()
        },
    );
    alerts_on(&app).await;
    *app.state.disk_probe.write().unwrap() = Some(DiskUsage::new(100 * GB, 9 * GB));
    featherpost::jobs::storage::tick(&app.state).await.unwrap();
    let id: i64 = sqlx::query_scalar("SELECT id FROM notifications WHERE kind = 'disk.level'")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    let channels: Vec<String> = deliveries(&app, id)
        .await
        .into_iter()
        .map(|d| d.channel)
        .collect();
    assert_eq!(channels, ["email", "telegram"]);
}

#[test]
fn bad_smtp_settings_stop_startup_without_their_value() {
    let err =
        Config::from_lookup(|k| (k == "SMTP_URL").then(|| "ftp://x".to_string())).unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("SMTP_URL"), "{text}");
    assert!(!text.contains("ftp://x"), "{text}");

    let cfg = Config::from_lookup(|k| match k {
        "SMTP_URL" => Some("smtps://me:hunter2@mail.example.com".into()),
        "SMTP_FROM" => Some("alerts@example.com".into()),
        "TELEGRAM_BOT_TOKEN" => Some("123456:ABCDEF".into()),
        _ => None,
    })
    .unwrap();
    let debug = format!("{cfg:?}");
    assert!(!debug.contains("123456:ABCDEF"), "{debug}");
    assert!(!debug.contains("hunter2"), "{debug}");
}

#[tokio::test]
async fn a_slow_sender_does_not_hold_up_requests() {
    let mut app = app_with(&[]).await;
    let fake = fake(
        &mut app,
        Fake {
            email: true,
            sleep: Some(Duration::from_secs(30)),
            ..Fake::default()
        },
    );
    alerts_on(&app).await;
    raise_external(&app).await;
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let job = featherpost::jobs::notify::spawn(app.state.clone(), stop_rx);
    app.state.notify_wake.notify_one();
    // The send has started and is waiting.
    let started = tokio::time::timeout(Duration::from_secs(5), async {
        while fake.calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(started.is_ok(), "the sender did not start");
    let page = tokio::time::timeout(
        Duration::from_secs(5),
        get_signed_in(&app, HOST, "/admin/notifications", &[]),
    )
    .await
    .expect("an admin request waited on the sender");
    assert_eq!(page.0, 200);
    // The job stops on shutdown even mid-send, after its grace.
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), job)
        .await
        .expect("the sender did not stop")
        .unwrap();
}
