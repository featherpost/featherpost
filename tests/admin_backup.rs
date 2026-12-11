//! Settings › Backup: the section, saving it, connecting Google Drive
//! (connect, callback, disconnect) and "Back up now".
mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::*;
use featherpost::config::Secret;
use featherpost::services::backup::remote::drive::{self, DriveEndpoints, DriveToken};
use featherpost::services::backup::remote::stub::{Recorded, Reply as StubReply, stub_replies};

const GOOGLE: &[(&str, &str)] = &[
    ("GOOGLE_CLIENT_ID", "cid.apps.googleusercontent.com"),
    ("GOOGLE_CLIENT_SECRET", "client-secret-value"),
];
const S3: &[(&str, &str)] = &[
    ("BACKUP_S3_ENDPOINT", "https://s3.example.com"),
    ("BACKUP_S3_BUCKET", "b"),
    ("BACKUP_S3_ACCESS_KEY", "AKIAEXAMPLE"),
    ("BACKUP_S3_SECRET_KEY", "s3-secret-key"),
];
const PASSPHRASE: (&str, &str) = ("BACKUP_PASSPHRASE", "a long enough passphrase");
const ADMIN: &str = "admin.example.com";
const REFRESH: &str = "1//refresh-token-value";

fn split_vars(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
    let mut vars = vec![
        ("DEPLOY_MODE", "split"),
        ("PUBLIC_HOST", "blog.example.com"),
        ("ADMIN_HOST", ADMIN),
        ("PAGES_HOST", "pages.example.com"),
    ];
    vars.extend_from_slice(extra);
    vars
}

/// The Settings › Backup page in Vietnamese, as the signed-in admin.
async fn page(app: &TestApp, host: &str, path: &str) -> String {
    // A new session for the administrator, without signing out the others.
    let exists = featherpost::repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .is_some();
    let cookie = if exists {
        another_session(app).await
    } else {
        signed_in(app).await
    };
    let reply = get_with(
        app,
        host,
        path,
        &[("accept-language", b"vi"), ("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    // minijinja writes `/` as `&#x2f;`; the browser shows `/`.
    reply.2.replace("&#x2f;", "/")
}

/// The opening tag of the element whose attributes contain `marker`.
fn tag_with<'a>(html: &'a str, marker: &str) -> &'a str {
    let at = html
        .find(marker)
        .unwrap_or_else(|| panic!("{marker} not in:\n{html}"));
    let start = html[..at].rfind('<').unwrap();
    let end = at + html[at..].find('>').unwrap();
    &html[start..=end]
}

fn connect_drive(app: &TestApp) {
    let token = DriveToken {
        refresh_token: Secret::new(REFRESH),
        email: "owner@gmail.com".into(),
        folder_id: "folder-1".into(),
        connected_at: "2026-12-12T00:00:00Z".into(),
    };
    drive::save_token(&app.state.cfg.secrets_dir(), &token).unwrap();
}

fn drive_json_exists(app: &TestApp) -> bool {
    app.state.cfg.secrets_dir().join("drive.json").exists()
}

/// Point the Drive flow at the stub server at `root`.
fn use_endpoints(app: &mut TestApp, root: &url::Url) {
    app.state.drive_endpoints = Arc::new(DriveEndpoints {
        auth: "https://accounts.example.test/o/oauth2/v2/auth".into(),
        token: format!("{root}token"),
        api: format!("{root}drive/v3"),
        upload: format!("{root}upload/drive/v3"),
        revoke: format!("{root}revoke"),
    });
    app.router = featherpost::app::router(app.state.clone());
}

async fn audits(app: &TestApp, action: &str) -> Vec<serde_json::Value> {
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = ? ORDER BY id")
            .bind(action)
            .fetch_all(&app.db.read)
            .await
            .unwrap();
    rows.iter()
        .map(|r| serde_json::from_str(r).unwrap())
        .collect()
}

async fn post(app: &TestApp, host: &str, path: &str, cookie: &str, body: &str) -> Reply {
    post_form(
        app,
        host,
        path,
        cookie,
        body,
        Some(&format!("https://{host}")),
    )
    .await
}

#[tokio::test]
async fn backup_section_renders_states() {
    // Drive not configured: the hint, the connect button disabled.
    let app = app_with(&[]).await;
    let html = page(&app, "localhost", "/admin/settings/backup").await;
    assert!(
        html.contains("Chưa cài GOOGLE_CLIENT_ID và GOOGLE_CLIENT_SECRET"),
        "{html}"
    );
    assert!(tag_with(&html, "form=\"drive-connect\"").contains(" disabled"));
    assert!(tag_with(&html, "value=\"drive\"").contains(" disabled"));

    // Configured, not connected: the connect button and its explanation.
    let app = app_with(GOOGLE).await;
    let html = page(&app, "localhost", "/admin/settings/backup").await;
    let button = tag_with(&html, "form=\"drive-connect\"");
    assert!(!button.contains(" disabled"), "{button}");
    assert!(html.contains("Kết nối Google Drive"));
    assert!(html.contains("Chưa kết nối."));
    assert!(html.contains("In production"), "the Testing tip");
    assert!(!html.contains("Ngắt kết nối"));
    // No destination: "Back up now" is greyed out, and no backup yet.
    assert!(tag_with(&html, "form=\"backup-run\"").contains(" disabled"));
    assert!(html.contains("Chưa có bản sao nào"));

    // Connected: the email and "Ngắt kết nối".
    connect_drive(&app);
    let html = page(&app, "localhost", "/admin/settings/backup").await;
    assert!(html.contains("owner@gmail.com"), "{html}");
    assert!(html.contains("Ngắt kết nối"));
    assert!(!html.contains("form=\"drive-connect\""));
    assert!(tag_with(&html, "value=\"drive\"").contains(" checked"));
    assert!(!tag_with(&html, "form=\"backup-run\"").contains(" disabled"));

    // S3 not configured: the hint, the radio disabled.
    assert!(html.contains("BACKUP_S3_*"));
    // The phone's shorter lines.
    assert!(
        html.contains(">Đã kết nối: owner@gmail.com</span>"),
        "{html}"
    );
    assert!(html.contains("Chưa cấu hình (biến BACKUP_S3_* khi cài)"));
    assert!(html.contains("<code>fpost restore</code> trước khi khởi động blog (xem hướng dẫn)."));
    assert!(tag_with(&html, "value=\"s3\"").contains(" disabled"));

    // S3 configured: the radio can be chosen.
    let app = app_with(S3).await;
    let html = page(&app, "localhost", "/admin/settings/backup").await;
    let radio = tag_with(&html, "value=\"s3\"");
    assert!(!radio.contains(" disabled"), "{radio}");
    assert!(radio.contains(" checked"), "the only usable one is in use");
    assert!(html.contains("s3.example.com"));

    // Not encrypted: the amber box.
    assert!(html.contains("Chưa mã hóa."));
    assert!(tag_with(&html, "data-encryption").contains("tone-warn"));
    assert!(html.contains("Đặt <code>BACKUP_PASSPHRASE</code> khi cài để bật."));
    assert!(!html.contains("Đã mã hóa"));

    // Encrypted: the green box.
    let mut vars = S3.to_vec();
    vars.push(PASSPHRASE);
    let app = app_with(&vars).await;
    let html = page(&app, "localhost", "/admin/settings/backup").await;
    assert!(html.contains("Đã mã hóa"));
    assert!(tag_with(&html, "data-encryption").contains("tone-ok"));
    assert!(!html.contains("Chưa mã hóa."));
    assert!(!html.contains("a long enough passphrase"));

    // The section is listed among the others (and on the phone list).
    let html = page(&app, "localhost", "/admin/settings").await;
    assert!(html.contains("href=\"/admin/settings/backup\""), "{html}");
    assert!(html.contains("Kho S3 · mỗi 6 giờ từ 03:00"), "{html}");
}

#[tokio::test]
async fn run_times_line() {
    let app = app_with(S3).await;
    let cookie = signed_in(&app).await;
    let reply = post_form(
        &app,
        "localhost",
        "/admin/settings/site",
        &cookie,
        &format!("_csrf={CSRF}&title=Blog&description=&language=vi&timezone=Asia%2FHo_Chi_Minh"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let html = page(&app, "localhost", "/admin/settings/backup").await;
    assert!(
        html.contains("Chạy lúc 03:00 · 09:00 · 15:00 · 21:00 (giờ của blog, Asia/Ho_Chi_Minh)"),
        "{html}"
    );
    // The script rebuilds the line from the same template and zone.
    let line = tag_with(&html, "data-run-times");
    assert!(line.contains("data-zone=\"Asia/Ho_Chi_Minh\""), "{line}");
    assert!(line.contains("{times}"), "{line}");
}

async fn add_manifests(app: &TestApp, destination: &str, count: usize) {
    for i in 0..count {
        sqlx::query(
            "INSERT INTO backup_objects (destination, chain, kind, name, stamp, size, sha256) \
             VALUES (?, 'c', 'manifest', ?, ?, 10, 'x')",
        )
        .bind(destination)
        .bind(format!("manifests/{i:02}.json"))
        .bind(format!("2026120{}T000000Z", i % 10))
        .execute(&app.db.write)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn save_backup_settings_and_notice_will_remove() {
    let app = app_with(S3).await;
    let cookie = signed_in(&app).await;
    add_manifests(&app, "s3", 20).await;
    let reply = post_form(
        &app,
        "localhost",
        "/admin/settings/backup",
        &cookie,
        &format!("_csrf={CSRF}&destination=s3&every_hours=12&start=02%3A30&keep=14"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let location = &reply.1["location"];
    assert_eq!(location, "/admin/settings/backup?saved=backup&remove=6");
    let stored = featherpost::services::backup::settings(&app.db)
        .await
        .unwrap();
    assert_eq!(stored.every_hours, 12);
    assert_eq!(stored.keep, 14);
    assert_eq!(audits(&app, "settings.backup").await.len(), 1);

    let html = page(&app, "localhost", location).await;
    assert!(
        html.contains("Lần sao lưu thành công tới sẽ xóa 6 bản cũ nhất"),
        "{html}"
    );
    assert!(tag_with(&html, "value=\"12\"").contains(" selected"));
    assert!(html.contains("value=\"02:30\""));

    // Nothing to remove: the plain notice.
    let reply = post_form(
        &app,
        "localhost",
        "/admin/settings/backup",
        &cookie,
        &format!("_csrf={CSRF}&destination=s3&every_hours=12&start=02%3A30&keep=30"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.1["location"], "/admin/settings/backup?saved=backup");

    // A bad value comes back with the message and what was typed.
    let reply = post_form(
        &app,
        "localhost",
        "/admin/settings/backup",
        &cookie,
        &format!("_csrf={CSRF}&destination=s3&every_hours=5&start=02%3A30&keep=30"),
        Some("http://localhost"),
    )
    .await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert!(reply.2.contains("role=\"alert\""));
}

/// Connect from Settings: the Google redirect and the cookie.
async fn start_connect(app: &TestApp, cookie: &str) -> (url::Url, String) {
    let reply = post(
        app,
        ADMIN,
        "/admin/settings/backup/drive/connect",
        cookie,
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let url = url::Url::parse(&reply.1["location"]).unwrap();
    let set = reply.1["set-cookie"]
        .lines()
        .find(|c| c.starts_with("fp_drive_oauth="))
        .expect("the OAuth cookie")
        .to_string();
    (url, set)
}

fn query(url: &url::Url, name: &str) -> String {
    url.query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

#[tokio::test]
async fn connect_redirects_to_google_with_pkce_and_sets_cookie() {
    let mut app = app_with(&split_vars(GOOGLE)).await;
    let (root, _) = stub_replies(Vec::new());
    use_endpoints(&mut app, &root);
    let cookie = signed_in(&app).await;
    let (url, set) = start_connect(&app, &cookie).await;
    assert!(
        url.as_str()
            .starts_with("https://accounts.example.test/o/oauth2/v2/auth?")
    );
    assert_eq!(query(&url, "client_id"), "cid.apps.googleusercontent.com");
    assert_eq!(
        query(&url, "redirect_uri"),
        "https://admin.example.com/admin/settings/backup/drive/callback"
    );
    assert_eq!(query(&url, "code_challenge_method"), "S256");
    assert_eq!(query(&url, "code_challenge").len(), 43);
    assert_eq!(query(&url, "access_type"), "offline");
    assert_eq!(query(&url, "prompt"), "consent");
    let state = query(&url, "state");
    assert!(state.len() >= 32, "{state}");

    let value = set
        .split(';')
        .next()
        .unwrap()
        .trim_start_matches("fp_drive_oauth=");
    assert!(value.starts_with(&format!("{state}.")), "{set}");
    assert!(set.contains("HttpOnly"), "{set}");
    assert!(set.contains("Secure"), "{set}");
    assert!(set.contains("SameSite=Lax"), "{set}");
    assert!(set.contains("Max-Age=600"), "{set}");
    assert!(set.contains("Path=/admin/settings/backup/drive;"), "{set}");
    // The verifier is not the challenge.
    assert!(!value.contains(&query(&url, "code_challenge")));
}

#[tokio::test]
async fn callback_rejects_bad_state() {
    let mut app = app_with(&split_vars(GOOGLE)).await;
    let (root, seen) = stub_replies(Vec::new());
    use_endpoints(&mut app, &root);
    let cookie = signed_in(&app).await;
    let (url, set) = start_connect(&app, &cookie).await;
    let oauth = set.split(';').next().unwrap();
    let state = query(&url, "state");

    let cases = [
        // The cookie, another state.
        format!("{cookie}; {oauth}"),
        // The state, no cookie.
        cookie.clone(),
        // A forged cookie.
        format!("{cookie}; fp_drive_oauth={state}.verifier.99999999999.bad"),
    ];
    for (i, with) in cases.iter().enumerate() {
        let path = if i == 0 {
            "/admin/settings/backup/drive/callback?code=4%2Fcode&state=other".to_string()
        } else {
            format!("/admin/settings/backup/drive/callback?code=4%2Fcode&state={state}")
        };
        let reply = get_with(&app, ADMIN, &path, &[("cookie", with.as_bytes())]).await;
        assert_eq!(reply.0, 303, "case {i}: {}", reply.2);
        assert_eq!(
            reply.1["location"], "/admin/settings/backup?error=drive_state",
            "case {i}"
        );
    }
    assert!(seen.lock().unwrap().is_empty(), "Google was not called");
    assert!(!drive_json_exists(&app));
    assert!(audits(&app, "backup.drive_connected").await.is_empty());

    let html = page(&app, ADMIN, "/admin/settings/backup?error=drive_state").await;
    assert!(html.contains("role=\"alert\""), "{html}");
}

fn json_reply(body: serde_json::Value) -> StubReply {
    StubReply::new(200, body.to_string()).header("content-type", "application/json")
}

#[tokio::test]
async fn callback_saves_token_and_audits() {
    use base64::Engine;
    let mut app = app_with(&split_vars(GOOGLE)).await;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"iss":"https://accounts.google.com","sub":"1","email":"owner@gmail.com"}"#);
    let id_token = format!("eyJhbGciOiJSUzI1NiJ9.{payload}.c2ln");
    let (root, seen) = stub_replies(vec![
        // The code exchange.
        json_reply(
            serde_json::json!({"access_token": "ya29.a", "expires_in": 3599,
            "refresh_token": REFRESH, "id_token": id_token, "token_type": "Bearer"}),
        ),
        // A fresh access token, then the folder: not found, created.
        json_reply(serde_json::json!({"access_token": "ya29.b", "expires_in": 3599})),
        json_reply(serde_json::json!({"files": []})),
        json_reply(serde_json::json!({"id": "folder-9"})),
    ]);
    use_endpoints(&mut app, &root);
    let cookie = signed_in(&app).await;
    let (url, set) = start_connect(&app, &cookie).await;
    let oauth = set.split(';').next().unwrap();
    let state = query(&url, "state");
    let with = format!("{cookie}; {oauth}");
    let reply = get_with(
        &app,
        ADMIN,
        &format!("/admin/settings/backup/drive/callback?code=4%2Fthe-code&state={state}&scope=x"),
        &[("cookie", with.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        "/admin/settings/backup?saved=drive_connected"
    );
    let cleared = reply.1["set-cookie"]
        .lines()
        .find(|c| c.starts_with("fp_drive_oauth="))
        .unwrap();
    assert!(cleared.contains("Max-Age=0"), "{cleared}");

    let seen: Vec<Recorded> = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 4, "{seen:?}");
    let exchange = String::from_utf8_lossy(&seen[0].body).into_owned();
    assert!(exchange.contains("code=4%2Fthe-code"), "{exchange}");
    assert!(
        exchange.contains(
            "redirect_uri=https%3A%2F%2Fadmin.example.com%2Fadmin%2Fsettings%2Fbackup%2Fdrive%2Fcallback"
        ),
        "{exchange}"
    );
    assert!(exchange.contains("code_verifier="), "{exchange}");

    let token = drive::load_token(&app.state.cfg.secrets_dir())
        .unwrap()
        .unwrap();
    assert_eq!(token.email, "owner@gmail.com");
    assert_eq!(token.folder_id, "folder-9");
    assert_eq!(token.refresh_token.expose(), REFRESH.as_bytes());
    let stored = featherpost::services::backup::settings(&app.db)
        .await
        .unwrap();
    assert_eq!(
        stored.destination,
        Some(featherpost::services::backup::Destination::Drive)
    );
    let audit = audits(&app, "backup.drive_connected").await;
    assert_eq!(audit.len(), 1);
    let detail = audit[0].to_string();
    assert!(!detail.contains("owner@gmail.com"), "{detail}");
    assert!(!detail.contains(REFRESH), "{detail}");

    let html = page(&app, ADMIN, "/admin/settings/backup?saved=drive_connected").await;
    assert!(html.contains("Đã kết nối Google Drive"), "{html}");
    assert!(html.contains("owner@gmail.com"));
    assert!(!html.contains(REFRESH));
}

#[tokio::test]
async fn callback_failure_shows_the_reason_without_secrets() {
    let mut app = app_with(&split_vars(GOOGLE)).await;
    let (root, _) = stub_replies(vec![StubReply::new(
        400,
        r#"{"error":"invalid_grant","error_description":"Bad Request"}"#,
    )]);
    use_endpoints(&mut app, &root);
    let cookie = signed_in(&app).await;
    let (url, set) = start_connect(&app, &cookie).await;
    let with = format!("{cookie}; {}", set.split(';').next().unwrap());
    let reply = get_with(
        &app,
        ADMIN,
        &format!(
            "/admin/settings/backup/drive/callback?code=4%2Fsecret-code&state={}",
            query(&url, "state")
        ),
        &[("cookie", with.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let location = &reply.1["location"];
    assert!(
        location.starts_with("/admin/settings/backup?error="),
        "{location}"
    );
    assert!(!location.contains("secret-code"));
    assert!(!drive_json_exists(&app));
    let html = page(&app, ADMIN, location).await;
    assert!(html.contains("role=\"alert\""));
    assert!(!html.contains("secret-code"));
}

#[tokio::test]
async fn disconnect_revokes_and_deletes_file() {
    let mut app = app_with(&split_vars(GOOGLE)).await;
    let (root, seen) = stub_replies(vec![StubReply::new(200, "")]);
    use_endpoints(&mut app, &root);
    connect_drive(&app);
    let cookie = signed_in(&app).await;
    let reply = post(
        &app,
        ADMIN,
        "/admin/settings/backup/drive/disconnect",
        &cookie,
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        "/admin/settings/backup?saved=drive_disconnected"
    );
    assert!(!drive_json_exists(&app));
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].line.starts_with("POST /revoke"), "{:?}", seen[0]);
    assert!(String::from_utf8_lossy(&seen[0].body).contains("token=1%2F%2Frefresh-token-value"));
    assert_eq!(audits(&app, "backup.drive_disconnected").await.len(), 1);

    // A revoke Google refuses still forgets the connection.
    let (root, _) = stub_replies(vec![StubReply::new(400, "{}")]);
    use_endpoints(&mut app, &root);
    connect_drive(&app);
    let reply = post(
        &app,
        ADMIN,
        "/admin/settings/backup/drive/disconnect",
        &cookie,
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert!(!drive_json_exists(&app));
}

#[tokio::test]
async fn run_now_rate_limited_and_busy_message() {
    let app = app_with(S3).await;
    let cookie = signed_in(&app).await;
    let reply = post(
        &app,
        "localhost",
        "/admin/backup/run",
        &cookie,
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(reply.1["location"], "/admin/settings/backup?notice=started");
    assert!(app.state.backup_manual.load(Ordering::Acquire));
    assert_eq!(audits(&app, "backup.run").await.len(), 1);
    let html = page(&app, "localhost", "/admin/settings/backup?notice=started").await;
    assert!(html.contains("Đã bắt đầu sao lưu"), "{html}");

    // A second click within the minute.
    app.state.backup_manual.store(false, Ordering::Release);
    let reply = post(
        &app,
        "localhost",
        "/admin/backup/run",
        &cookie,
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(
        reply.1["location"],
        "/admin/settings/backup?notice=too_soon"
    );
    assert!(!app.state.backup_manual.load(Ordering::Acquire));
    assert_eq!(audits(&app, "backup.run").await.len(), 1);
    let html = page(&app, "localhost", "/admin/settings/backup?notice=too_soon").await;
    assert!(html.contains("Vừa bấm sao lưu"), "{html}");

    // Another run holds the turn: the busy message, nothing asked.
    let app = app_with(S3).await;
    let cookie = signed_in(&app).await;
    featherpost::repo::backups::insert_run(&app.db.write, "scheduled", "s3", None)
        .await
        .unwrap()
        .unwrap();
    let reply = post(
        &app,
        "localhost",
        "/admin/backup/run",
        &cookie,
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(reply.1["location"], "/admin/settings/backup?notice=busy");
    assert!(!app.state.backup_manual.load(Ordering::Acquire));
    let html = page(&app, "localhost", "/admin/settings/backup?notice=busy").await;
    assert!(
        html.contains("Một lần sao lưu hoặc dọn dẹp khác đang chạy"),
        "{html}"
    );

    // The progress the poller reads.
    app.state
        .backup_progress
        .store(2_500_000, Ordering::Relaxed);
    let reply = get_signed_in(&app, "localhost", "/admin/backup/run", &[]).await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    let body: serde_json::Value = serde_json::from_str(&reply.2).unwrap();
    assert_eq!(body["running"], true);
    assert_eq!(body["bytes_sent"], 2_500_000);
    assert!(body["started_at"].is_string(), "{body}");

    // No usable destination: refused.
    let app = app_with(&[]).await;
    let cookie = signed_in(&app).await;
    let reply = post(
        &app,
        "localhost",
        "/admin/backup/run",
        &cookie,
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(
        reply.1["location"],
        "/admin/settings/backup?notice=no_destination"
    );
    assert!(!app.state.backup_manual.load(Ordering::Acquire));
    let reply = get_signed_in(&app, "localhost", "/admin/backup/run", &[]).await;
    let body: serde_json::Value = serde_json::from_str(&reply.2).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"running": false, "bytes_sent": 0, "started_at": null})
    );
}

#[tokio::test]
async fn local_mode_non_loopback_host_disables_connect() {
    let mut vars = vec![("DEPLOY_MODE", "local")];
    vars.extend_from_slice(GOOGLE);
    let mut app = app_with(&vars).await;
    let (root, _) = stub_replies(Vec::new());
    use_endpoints(&mut app, &root);
    let html = page(&app, "192.168.1.20:8080", "/admin/settings/backup").await;
    assert!(
        html.contains("Cần ADMIN_HOST có https để kết nối Google Drive"),
        "{html}"
    );
    assert!(tag_with(&html, "form=\"drive-connect\"").contains(" disabled"));
    let cookie = signed_in(&app).await;
    let reply = post_form(
        &app,
        "192.168.1.20:8080",
        "/admin/settings/backup/drive/connect",
        &cookie,
        &format!("_csrf={CSRF}"),
        Some("http://192.168.1.20:8080"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        "/admin/settings/backup?error=drive_redirect"
    );

    // On a loopback host the redirect is built from the request.
    let html = page(&app, "localhost:8080", "/admin/settings/backup").await;
    assert!(!tag_with(&html, "form=\"drive-connect\"").contains(" disabled"));
    let reply = post_form(
        &app,
        "localhost:8080",
        "/admin/settings/backup/drive/connect",
        &cookie,
        &format!("_csrf={CSRF}"),
        Some("http://localhost:8080"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let url = url::Url::parse(&reply.1["location"]).unwrap();
    assert_eq!(
        query(&url, "redirect_uri"),
        "http://localhost:8080/admin/settings/backup/drive/callback"
    );
}

#[tokio::test]
async fn no_inline_styles() {
    let mut pages = Vec::new();
    let mut all = S3.to_vec();
    all.extend_from_slice(GOOGLE);
    all.push(PASSPHRASE);
    for vars in [Vec::new(), GOOGLE.to_vec(), all] {
        let app = app_with(&vars).await;
        for path in [
            "/admin/settings",
            "/admin/settings/backup",
            "/admin/settings/backup?saved=backup&remove=3",
            "/admin/settings/backup?error=drive_state",
            "/admin/settings/backup?notice=started",
        ] {
            pages.push(page(&app, "localhost", path).await);
        }
        connect_drive(&app);
        pages.push(page(&app, "localhost", "/admin/settings/backup").await);
    }
    for html in &pages {
        assert!(!html.contains("style="), "{html}");
    }
}

#[tokio::test]
async fn other_sections_survive_a_backup_status_error() {
    let app = app_with(S3).await;
    let cookie = signed_in(&app).await;
    sqlx::query("ALTER TABLE backup_runs RENAME TO backup_runs_gone")
        .execute(&app.db.write)
        .await
        .unwrap();
    for path in [
        "/admin/settings",
        "/admin/settings/account",
        "/admin/settings/system",
    ] {
        let reply = get_with(&app, "localhost", path, &[("cookie", cookie.as_bytes())]).await;
        assert_eq!(reply.0, 200, "{path}: {}", reply.2);
    }
    let reply = get_with(
        &app,
        "localhost",
        "/admin/settings/backup",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 500);
}

#[tokio::test]
async fn callback_reports_access_denied() {
    let mut app = app_with(&split_vars(GOOGLE)).await;
    let (root, seen) = stub_replies(Vec::new());
    use_endpoints(&mut app, &root);
    let cookie = signed_in(&app).await;
    let (url, set) = start_connect(&app, &cookie).await;
    let with = format!("{cookie}; {}", set.split(';').next().unwrap());
    let reply = get_with(
        &app,
        ADMIN,
        &format!(
            "/admin/settings/backup/drive/callback?error=access_denied&state={}",
            query(&url, "state")
        ),
        &[("cookie", with.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        "/admin/settings/backup?error=drive_denied"
    );
    assert!(reply.1["set-cookie"].contains("fp_drive_oauth=;"));
    assert!(seen.lock().unwrap().is_empty(), "Google was not called");
    assert!(!drive_json_exists(&app));
    let html = page(&app, ADMIN, "/admin/settings/backup?error=drive_denied").await;
    assert!(
        html.contains("Không kết nối được Google Drive: quyền truy cập bị từ chối"),
        "{html}"
    );
}
