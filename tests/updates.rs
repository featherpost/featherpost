//! The optional update check: version comparison, the daily job, the one
//! notice per version and a failing check. A fake replaces the real
//! senders: no test opens a network connection.

mod common;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use common::*;
use featherpost::jobs::update_check;
use featherpost::repo;
use featherpost::services::senders::{BoxFuture, Senders};
use featherpost::services::updates::{self, Release, Version};
use jiff::{SignedDuration, Timestamp};
use serde_json::json;

const HOST: &str = "localhost";
const VI: &[(&str, &[u8])] = &[("accept-language", b"vi")];

/// Answers the release check with `answer` and counts the calls.
struct Fake {
    answer: Mutex<Result<Release, String>>,
    calls: AtomicU32,
}

impl Fake {
    fn new(answer: Result<Release, String>) -> Arc<Fake> {
        Arc::new(Fake {
            answer: Mutex::new(answer),
            calls: AtomicU32::new(0),
        })
    }

    fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Senders for Fake {
    fn email_configured(&self) -> bool {
        false
    }
    fn telegram_configured(&self) -> bool {
        false
    }
    fn send_email<'a>(
        &'a self,
        _to: &'a [String],
        _subject: &'a str,
        _body: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn send_telegram<'a>(
        &'a self,
        _chat: &'a str,
        _thread: Option<&'a str>,
        _text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn latest_release(&self) -> BoxFuture<'_, Result<Release, String>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = self.answer.lock().unwrap().clone();
        Box::pin(async move { answer })
    }
}

fn release(tag: &str, prerelease: bool) -> Release {
    Release {
        tag: tag.to_string(),
        url: format!("https://github.com/featherpost/featherpost/releases/tag/{tag}"),
        prerelease,
    }
}

fn with_fake(app: &mut TestApp, fake: Arc<Fake>) {
    app.state.senders = fake;
    app.router = featherpost::app::router(app.state.clone());
}

async fn switch(app: &TestApp, on: bool) {
    repo::settings::set(&app.db.write, updates::UPDATE_CHECK_KEY, &json!(on))
        .await
        .unwrap();
}

async fn update_notices(app: &TestApp) -> Vec<String> {
    sqlx::query_scalar("SELECT params FROM notifications WHERE kind = 'update.available'")
        .fetch_all(&app.db.read)
        .await
        .unwrap()
}

fn v(s: &str) -> Version {
    Version::parse(s).unwrap_or_else(|| panic!("{s} does not parse"))
}

#[test]
fn versions_compare_as_semver() {
    assert!(v("v0.3.0") > v("0.3.0-rc.1"));
    assert!(v("0.3.0-rc.1") > v("0.2.9"));
    assert!(v("0.10.0") > v("0.9.9"));
    assert!(v("1.0.0") > v("0.99.99"));
    assert_eq!(v("v1.2.3"), v("1.2.3"));
    assert_eq!(v("1.2.3").to_string(), "1.2.3");
    for bad in ["", "v", "1.2", "1.2.x", "a.b.c", "1.2.3.4"] {
        assert!(Version::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn newer_ignores_prereleases_and_the_same_version() {
    assert_eq!(
        updates::newer("0.2.0-rc.1", &release("v0.2.0", false)),
        Some(v("0.2.0"))
    );
    assert_eq!(updates::newer("0.2.0", &release("v0.3.0", true)), None);
    assert_eq!(
        updates::newer("0.2.0", &release("v0.3.0-rc.1", false)),
        None
    );
    assert_eq!(updates::newer("0.2.0", &release("v0.2.0", false)), None);
    assert_eq!(updates::newer("0.3.0", &release("v0.2.0", false)), None);
    assert_eq!(updates::newer("0.2.0", &release("garbage", false)), None);
}

#[tokio::test]
async fn switched_off_nothing_goes_out() {
    let mut app = app_with(&[]).await;
    let fake = Fake::new(Ok(release("v99.0.1", false)));
    with_fake(&mut app, fake.clone());
    let now = Timestamp::now();
    for hours in [0, 25, 50] {
        let at = now + SignedDuration::from_hours(hours);
        update_check::tick(&app.state, at).await.unwrap();
    }
    assert_eq!(fake.calls(), 0);
    switch(&app, false).await;
    update_check::tick(&app.state, now).await.unwrap();
    assert_eq!(fake.calls(), 0);
}

#[tokio::test]
async fn switched_on_checks_once_a_day() {
    let mut app = app_with(&[]).await;
    let fake = Fake::new(Ok(release("v99.0.1", false)));
    with_fake(&mut app, fake.clone());
    switch(&app, true).await;
    let now = Timestamp::now();
    update_check::tick(&app.state, now).await.unwrap();
    assert_eq!(fake.calls(), 1);
    for hours in [1, 12, 23] {
        let at = now + SignedDuration::from_hours(hours);
        update_check::tick(&app.state, at).await.unwrap();
    }
    assert_eq!(fake.calls(), 1);
    update_check::tick(&app.state, now + SignedDuration::from_hours(24))
        .await
        .unwrap();
    assert_eq!(fake.calls(), 2);
}

#[tokio::test]
async fn one_notice_per_version() {
    let mut app = app_with(&[]).await;
    let fake = Fake::new(Ok(release("v99.0.1", false)));
    with_fake(&mut app, fake.clone());
    switch(&app, true).await;
    let now = Timestamp::now();
    update_check::tick(&app.state, now).await.unwrap();
    update_check::tick(&app.state, now + SignedDuration::from_hours(24))
        .await
        .unwrap();
    assert_eq!(fake.calls(), 2);
    let notices = update_notices(&app).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    let params: serde_json::Value = serde_json::from_str(&notices[0]).unwrap();
    assert_eq!(params["version"], "99.0.1");
    assert_eq!(
        params["url"],
        "https://github.com/featherpost/featherpost/releases/tag/v99.0.1"
    );
    let latest = updates::latest(&app.db).await.unwrap().unwrap();
    assert_eq!(latest.version.as_deref(), Some("99.0.1"));
    assert!(latest.error.is_none());

    // A later version raises its own notice.
    *fake.answer.lock().unwrap() = Ok(release("v99.0.2", false));
    update_check::tick(&app.state, now + SignedDuration::from_hours(48))
        .await
        .unwrap();
    assert_eq!(update_notices(&app).await.len(), 2);

    let page = get_signed_in(&app, HOST, "/admin/settings/system", VI).await;
    assert_eq!(page.0, 200);
    assert!(page.2.contains("99.0.2"), "{}", page.2);
    // The page escapes `/` as `&#x2f;`.
    let link = "https://github.com/featherpost/featherpost/releases/tag/v99.0.2";
    let href = format!(r#"href="{}""#, link.replace('/', "&#x2f;"));
    assert!(page.2.contains(&href), "{}", page.2);
    assert!(page.2.contains("Có bản 99.0.2"), "{}", page.2);
}

#[tokio::test]
async fn a_failing_check_is_stored_and_shown() {
    let mut app = app_with(&[]).await;
    let fake = Fake::new(Err("HTTP 503".to_string()));
    with_fake(&mut app, fake.clone());
    switch(&app, true).await;
    let now = Timestamp::now();
    update_check::tick(&app.state, now).await.unwrap();
    assert_eq!(fake.calls(), 1);
    let latest = updates::latest(&app.db).await.unwrap().unwrap();
    assert_eq!(latest.error.as_deref(), Some("HTTP 503"));
    assert!(update_notices(&app).await.is_empty());
    // Not again within the day.
    update_check::tick(&app.state, now + SignedDuration::from_hours(1))
        .await
        .unwrap();
    assert_eq!(fake.calls(), 1);

    let page = get_signed_in(&app, HOST, "/admin/settings/system", VI).await;
    assert_eq!(page.0, 200);
    assert!(page.2.contains("Lần kiểm tra trước bị lỗi"), "{}", page.2);
}

#[tokio::test]
async fn an_up_to_date_check_is_shown_with_its_time() {
    let mut app = app_with(&[]).await;
    let current = env!("CARGO_PKG_VERSION");
    let fake = Fake::new(Ok(release(&format!("v{current}"), false)));
    with_fake(&mut app, fake.clone());
    switch(&app, true).await;
    update_check::tick(&app.state, Timestamp::now())
        .await
        .unwrap();
    assert!(update_notices(&app).await.is_empty());
    let page = get_signed_in(&app, HOST, "/admin/settings/system", VI).await;
    assert!(
        page.2.contains("Đã là bản mới nhất · kiểm tra lúc"),
        "{}",
        page.2
    );
}

#[tokio::test]
async fn switching_on_again_checks_at_the_next_tick() {
    let mut app = app_with(&[]).await;
    let fake = Fake::new(Ok(release("v99.0.1", false)));
    with_fake(&mut app, fake.clone());
    let cookie = signed_in(&app).await;
    let post = |body: String| {
        let app = &app;
        let cookie = cookie.clone();
        async move {
            let reply = post_form(
                app,
                HOST,
                "/admin/settings/system",
                &cookie,
                &body,
                Some("http://localhost"),
            )
            .await;
            assert_eq!(reply.0, 303, "{}", reply.2);
        }
    };
    post(format!("_csrf={CSRF}&update_check=on")).await;
    let now = Timestamp::now();
    update_check::tick(&app.state, now).await.unwrap();
    assert_eq!(fake.calls(), 1);
    post(format!("_csrf={CSRF}")).await;
    post(format!("_csrf={CSRF}&update_check=on")).await;
    update_check::tick(&app.state, now + SignedDuration::from_mins(10))
        .await
        .unwrap();
    assert_eq!(fake.calls(), 2);
    // Still one notice for 99.0.1.
    assert_eq!(update_notices(&app).await.len(), 1);
}
