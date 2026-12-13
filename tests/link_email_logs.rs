//! Emailing an invite or a reset link (Thành viên › "Gửi qua email"):
//! neither the link's token nor the address reaches the logs or the audit
//! log. Alone in its test binary: tracing caches per call site whether
//! anyone listens, for the whole process, so a capturing subscriber in a
//! test that runs beside others can miss events.

mod common;

use axum::http::StatusCode;
use common::*;
use featherpost::repo;
use featherpost::security::permissions::Role;
use featherpost::services::accounts;

const HOST: &str = "localhost";

/// POST a form as `cookie`; `_csrf` is added.
async fn post_as(app: &TestApp, path: &str, cookie: &str, body: &str) -> Reply {
    let body = format!("_csrf={CSRF}&{body}");
    post_form_from(
        app,
        HOST,
        path,
        cookie,
        &body,
        &[("accept-language", b"vi")],
        None,
    )
    .await
}

async fn user_named(app: &TestApp, username: &str) -> repo::users::User {
    repo::users::find_by_username(&app.db.read, username)
        .await
        .unwrap()
        .unwrap()
}

/// Senders with email "configured" that record each email, or fail with a
/// message repeating the address and the body (so the link).
#[derive(Default)]
struct FakeMail {
    fail: bool,
    sent: std::sync::Mutex<Vec<(Vec<String>, String)>>,
}

impl featherpost::services::senders::Senders for FakeMail {
    fn email_configured(&self) -> bool {
        true
    }
    fn telegram_configured(&self) -> bool {
        false
    }
    fn send_email<'a>(
        &'a self,
        to: &'a [String],
        _subject: &'a str,
        body: &'a str,
    ) -> featherpost::services::senders::BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if self.fail {
                return Err(format!("550 mailbox {} refused: {body}", to.join(",")));
            }
            self.sent
                .lock()
                .unwrap()
                .push((to.to_vec(), body.to_string()));
            Ok(())
        })
    }
    fn send_telegram<'a>(
        &'a self,
        _chat: &'a str,
        _thread: Option<&'a str>,
        _text: &'a str,
    ) -> featherpost::services::senders::BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("not in this test".to_string()) })
    }
    fn latest_release(
        &self,
    ) -> featherpost::services::senders::BoxFuture<
        '_,
        Result<featherpost::services::updates::Release, String>,
    > {
        Box::pin(async { Err("not in this test".to_string()) })
    }
}

/// Everything logged while a test runs, at every level.
#[derive(Clone, Default)]
struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Email an invite and a reset link through the routes, with a sender
/// that works or fails; returns the links' tokens.
async fn email_both_links(app: &TestApp, admin: &str, to: &str) -> (StatusCode, Vec<String>) {
    let actor = user_named(app, USERNAME).await;
    let target = user_named(app, "editor@example.com").await;
    let now = jiff::Timestamp::now();
    // An invite goes to the address it is bound to.
    let invite = accounts::invite(&app.db, &actor, to, Role::Author, now)
        .await
        .unwrap();
    let reset = accounts::create_reset_link(&app.db, &actor, target.id, now)
        .await
        .unwrap();
    let to = to.replace('@', "%40");
    let mut last = StatusCode::OK;
    for (path, token) in [
        (
            format!("/admin/users/invites/{}/email", invite.id),
            &invite.token,
        ),
        (
            format!("/admin/users/{}/reset-link/email", target.id),
            &reset.token,
        ),
    ] {
        let (status, _, page) = post_as(app, &path, admin, &format!("token={token}&to={to}")).await;
        assert!(
            page.contains(&format!("/{token}")),
            "the dialog shows the link: {page}"
        );
        last = status;
    }
    (last, vec![invite.token, reset.token])
}

#[tokio::test]
async fn emailed_links_never_reach_logs_or_audit() {
    use tracing_subscriber::layer::SubscriberExt;
    let out = Captured::default();
    let writer = out.clone();
    // Span closes too, so each request span (with its path) is written.
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
            .with_writer(move || writer.clone()),
    );
    let _guard = tracing::subscriber::set_default(subscriber);
    // Call sites hit before this point cached "nobody listens": ask again.
    tracing::callsite::rebuild_interest_cache();
    const TO: &str = "lan.private@example.com";

    let mut tokens = Vec::new();
    for fail in [false, true] {
        let mut app = app_with(&[]).await;
        let mail = std::sync::Arc::new(FakeMail {
            fail,
            ..FakeMail::default()
        });
        app.state.senders = mail.clone();
        app.router = featherpost::app::router(app.state.clone());
        let _editor = signed_in_as(&app, "editor").await;
        let admin = signed_in(&app).await;
        let (status, made) = email_both_links(&app, &admin, TO).await;
        if fail {
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(mail.sent.lock().unwrap().is_empty());
        } else {
            assert_eq!(status, StatusCode::OK);
            let sent = mail.sent.lock().unwrap();
            assert_eq!(sent.len(), 2);
            assert!(sent.iter().all(|(to, _)| to == &[TO.to_string()]));
            assert!(sent[0].1.contains(&made[0]) && sent[1].1.contains(&made[1]));
        }
        // The audit rows name the link by id only.
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT action, COALESCE(target, '') || ' ' || COALESCE(detail, '') FROM audit_log \
             WHERE action LIKE 'user.%'",
        )
        .fetch_all(&app.db.read)
        .await
        .unwrap();
        let emailed = rows
            .iter()
            .filter(|(a, _)| a.ends_with("_email_sent"))
            .count();
        assert_eq!(emailed, if fail { 0 } else { 2 }, "{rows:?}");
        for (action, row) in &rows {
            assert!(!row.contains(TO), "{action}: {row}");
            for token in &made {
                assert!(!row.contains(token.as_str()), "{action}: {row}");
            }
        }
        tokens.extend(made);
    }

    let logs = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
    // Sanity: the capture works on both paths: the failures' warnings and
    // the request spans of the emailing routes (success runs included).
    assert!(logs.contains("sending a link by email failed"), "{logs}");
    let routes = logs.matches("/admin/users/invites/").count();
    assert!(
        routes >= 2,
        "both runs' invite email requests logged: {logs}"
    );
    assert!(logs.contains("/reset-link/email"), "{logs}");
    assert!(!logs.contains(TO), "{logs}");
    assert!(!logs.contains("lan.private"), "{logs}");
    for token in &tokens {
        assert!(!logs.contains(token.as_str()), "{logs}");
    }
}
