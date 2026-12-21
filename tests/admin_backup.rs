//! Settings › Backup: the section, saving it, connecting Google Drive
//! (connect, callback, disconnect) and "Back up now".
mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::*;
use featherpost::config::Secret;
use featherpost::services::remote::drive_connect::{self, DriveEndpoints, DriveToken};
use featherpost::services::remote::stub::{Recorded, Reply as StubReply, stub_replies};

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
    drive_connect::save_token(&app.state.cfg.secrets_dir(), &token).unwrap();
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
        html.contains("Chưa cài Google (mã client và khóa bí mật). Xem hướng dẫn cài đặt."),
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
    assert!(html.contains("Thông tin kho S3 đặt khi cài"));
    // The phone's shorter lines.
    assert!(
        html.contains(">Đã kết nối: owner@gmail.com</span>"),
        "{html}"
    );
    assert!(html.contains("Chưa cấu hình (đặt khi cài)"));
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
    assert!(html.contains("Đặt passphrase sao lưu khi cài để bật."));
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

#[tokio::test]
async fn refused_callback_still_clears_the_oauth_cookie() {
    let mut app = app_with(&split_vars(GOOGLE)).await;
    let (root, seen) = stub_replies(Vec::new());
    use_endpoints(&mut app, &root);
    let editor = signed_in_as(&app, "editor").await;
    let admin = signed_in(&app).await;
    let (url, set) = start_connect(&app, &admin).await;
    let oauth = set.split(';').next().unwrap();
    let state = query(&url, "state");
    // Someone without the backup permission lands on the callback with it.
    let with = format!("{editor}; {oauth}");
    let reply = get_with(
        &app,
        ADMIN,
        &format!("/admin/settings/backup/drive/callback?code=4%2Fcode&state={state}"),
        &[("cookie", with.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 404, "{}", reply.2);
    let cleared = reply.1["set-cookie"]
        .lines()
        .find(|c| c.starts_with("fp_drive_oauth="))
        .expect("the OAuth cookie is cleared");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    assert!(seen.lock().unwrap().is_empty(), "Google was not called");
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

    let token = drive_connect::load_token(&app.state.cfg.secrets_dir())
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
    assert_eq!(body["kind"], "scheduled");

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
        serde_json::json!({"running": false, "bytes_sent": 0, "started_at": null, "kind": null})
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
        html.contains("Cần địa chỉ admin chạy https để kết nối Google Drive"),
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
            "/admin/storage",
            "/admin/storage?notice=busy",
            "/admin/storage/backups",
            "/admin",
        ] {
            pages.push(page(&app, "localhost", path).await);
        }
        connect_drive(&app);
        pages.push(page(&app, "localhost", "/admin/settings/backup").await);
        add_run(
            &app,
            "scheduled",
            "failed",
            "2026-12-11T15:00:00Z",
            3,
            counts(0, 0, 0, 0, 0),
            None,
            Some("network"),
            None,
        )
        .await;
        featherpost::repo::backups::insert_run(&app.db.write, "manual", "s3", None)
            .await
            .unwrap();
        for path in ["/admin/storage", "/admin/storage/backups", "/admin"] {
            pages.push(page(&app, "localhost", path).await);
        }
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

/// Set the site time zone to a fixed offset where it is now about noon,
/// so "today", the last success and the next run (every 6 hours from
/// 03:00: 15:00) never cross midnight or a slot while a test runs.
async fn pin_midday(app: &TestApp) {
    let hour = i64::from(
        jiff::tz::TimeZone::UTC
            .to_datetime(jiff::Timestamp::now())
            .hour(),
    );
    let offset = 12 - hour;
    let zone = match offset {
        0 => "Etc/GMT".to_string(),
        o if o > 0 => format!("Etc/GMT-{o}"),
        o => format!("Etc/GMT+{}", -o),
    };
    featherpost::repo::settings::set(&app.db.write, "site_timezone", &zone)
        .await
        .unwrap();
    let site = featherpost::services::settings::site(&app.db)
        .await
        .unwrap();
    assert_eq!(site.timezone_name, zone, "a known zone");
}

/// `HH:MM` of `at` in the site time zone.
async fn local_hhmm(app: &TestApp, at: jiff::Timestamp) -> String {
    let tz = featherpost::services::settings::site(&app.db)
        .await
        .unwrap()
        .timezone;
    tz.to_datetime(at).strftime("%H:%M").to_string()
}

async fn admin_id(app: &TestApp) -> i64 {
    featherpost::repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
        .id
}

/// A finished run started at `started` (RFC 3339) that took `secs`.
#[allow(clippy::too_many_arguments)]
async fn add_run(
    app: &TestApp,
    kind: &str,
    status: &str,
    started: &str,
    secs: i64,
    counts: featherpost::repo::backups::RunCounts,
    stamp: Option<&str>,
    error: Option<&str>,
    by: Option<i64>,
) -> i64 {
    let id = featherpost::repo::backups::insert_run(&app.db.write, kind, "s3", by)
        .await
        .unwrap()
        .unwrap();
    featherpost::repo::backups::finish_run(&app.db.write, id, status, &counts, stamp, error)
        .await
        .unwrap();
    let start: jiff::Timestamp = started.parse().unwrap();
    let end = start + jiff::SignedDuration::from_secs(secs);
    sqlx::query("UPDATE backup_runs SET started_at = ?, finished_at = ? WHERE id = ?")
        .bind(featherpost::db::timestamp(start))
        .bind(featherpost::db::timestamp(end))
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    id
}

fn counts(
    db_bytes: i64,
    files_new: i64,
    bytes_sent: i64,
    removed: i64,
    freed_bytes: i64,
) -> featherpost::repo::backups::RunCounts {
    featherpost::repo::backups::RunCounts {
        db_bytes,
        files_new,
        files_dropped: 0,
        bytes_sent,
        removed,
        freed_bytes,
    }
}

#[tokio::test]
async fn storage_card_with_destination() {
    let app = app_with(S3).await;
    let _ = signed_in(&app).await;
    pin_midday(&app).await;
    let now = jiff::Timestamp::now();
    let started = featherpost::db::timestamp(now - jiff::SignedDuration::from_secs(20));
    add_run(
        &app,
        "scheduled",
        "success",
        &started,
        18,
        counts(1, 1, 3_200_000, 0, 0),
        Some("s"),
        None,
        None,
    )
    .await;
    let check_at = jiff::Timestamp::from_second(now.as_second() - 86_400 * 3).unwrap();
    featherpost::repo::settings::set(
        &app.db.write,
        featherpost::services::backup::LAST_CHECK_AT_KEY,
        &featherpost::db::timestamp(check_at),
    )
    .await
    .unwrap();
    featherpost::repo::settings::set(
        &app.db.write,
        featherpost::services::backup::LAST_CHECK_OK_KEY,
        &true,
    )
    .await
    .unwrap();
    let html = page(&app, "localhost", "/admin/storage").await;
    // Destination · schedule · encryption.
    assert!(html.contains("Kho S3 · mỗi 6 giờ từ 03:00 · "), "{html}");
    assert!(html.contains(">chưa mã hóa</span>"), "{html}");
    // The phone's shorter line.
    assert!(html.contains("Kho S3 · mỗi 6 giờ · "), "{html}");
    // Last success, its size, the next run.
    let last = local_hhmm(&app, now - jiff::SignedDuration::from_secs(2)).await;
    let next = "15:00";
    assert!(
        html.contains(&format!(
            "Lần cuối thành công: <strong class=\"text-ok\">{last}</strong> (gửi 3 MB) · lần tới {next}"
        )),
        "{html}"
    );
    // The restore check date and result.
    let tz = featherpost::services::settings::site(&app.db)
        .await
        .unwrap()
        .timezone;
    let date = tz.to_datetime(check_at).strftime("%d/%m").to_string();
    assert!(
        html.contains(&format!(
            "Kiểm tra khôi phục: {date} (<strong class=\"text-ok\">đạt</strong>)"
        )),
        "{html}"
    );
    // "Back up now" comes back here; History; Backup settings.
    let form = tag_with(&html, "action=\"/admin/backup/run\"");
    assert!(form.contains("method=\"post\""), "{form}");
    assert!(
        html.contains("name=\"return_to\" value=\"/admin/storage\""),
        "{html}"
    );
    assert!(html.contains(">Sao lưu ngay</button>"), "{html}");
    assert!(!tag_with(&html, "data-run-now").contains(" disabled"));
    assert!(
        html.contains("href=\"/admin/storage/backups\">Lịch sử</a>"),
        "{html}"
    );
    assert!(
        html.contains("href=\"/admin/settings/backup\">Cài đặt backup</a>"),
        "{html}"
    );
    assert!(!html.contains("Chưa có nơi sao lưu ngoài máy"));
    assert!(!html.contains("data-backup-running"));
    assert!(!html.contains("Sao lưu tự động sẽ có ở bản sau"));

    // Encrypted, by the same line.
    let mut vars = S3.to_vec();
    vars.push(PASSPHRASE);
    let app = app_with(&vars).await;
    let html = page(&app, "localhost", "/admin/storage").await;
    assert!(html.contains(">đã mã hóa</span>"), "{html}");
    assert!(html.contains("Chưa có bản sao nào · lần tới"), "{html}");
    assert!(html.contains("Kiểm tra khôi phục: chưa kiểm tra"), "{html}");
}

#[tokio::test]
async fn storage_card_without_destination() {
    let app = app_with(&[]).await;
    let html = page(&app, "localhost", "/admin/storage").await;
    let alert = tag_with(&html, "data-backup-none");
    assert!(alert.contains("role=\"alert\""), "{alert}");
    assert!(alert.contains("tone-danger"), "{alert}");
    assert!(
        html.contains("<strong>Chưa có nơi sao lưu ngoài máy.</strong> Blog chưa được sao lưu"),
        "{html}"
    );
    assert!(
        html.contains("href=\"/admin/settings/backup\">Cài đặt backup</a>"),
        "{html}"
    );
    assert!(html.contains(">Hướng dẫn</a>"), "{html}");
    assert!(
        html.contains("Database vẫn được chụp tự động trên máy trước mỗi lần nâng cấp phiên bản.")
    );
    assert!(!html.contains(">Sao lưu ngay</button>"), "{html}");
    assert!(!html.contains(">Lịch sử</a>"), "{html}");
}

#[tokio::test]
async fn storage_card_running() {
    let app = app_with(S3).await;
    featherpost::repo::backups::insert_run(&app.db.write, "manual", "s3", None)
        .await
        .unwrap()
        .unwrap();
    app.state
        .backup_progress
        .store(4_000_000, Ordering::Relaxed);
    let html = page(&app, "localhost", "/admin/storage").await;
    let card = tag_with(&html, "data-backup-running");
    assert!(
        card.contains("data-backup-url=\"/admin/backup/run\""),
        "{card}"
    );
    assert!(html.contains("Đang sao lưu… (4 MB đã gửi)"), "{html}");
    assert!(
        tag_with(&html, "data-backup-sent")
            .contains("data-template=\"Đang sao lưu… ({size} đã gửi)\"")
    );
    // A run is going: "Back up now" waits.
    assert!(tag_with(&html, "data-run-now").contains(" disabled"));
}

#[tokio::test]
async fn history_lists_runs_newest_first_paged_50() {
    let app = app_with(S3).await;
    let _ = signed_in(&app).await;
    let admin = admin_id(&app).await;
    // 50 older skipped runs fill page 1 after the 5 newer ones.
    for i in 0..50 {
        let started = format!("2026-11-{:02}T{:02}:00:00Z", 1 + i / 4, (i % 4) * 6);
        add_run(
            &app,
            "scheduled",
            "skipped",
            &started,
            0,
            counts(0, 0, 0, 0, 0),
            None,
            None,
            None,
        )
        .await;
    }
    add_run(
        &app,
        "restore_check",
        "success",
        "2026-12-08T04:00:00Z",
        60,
        counts(0, 0, 0, 0, 0),
        Some("20261208T030000Z"),
        None,
        None,
    )
    .await;
    add_run(
        &app,
        "manual",
        "success",
        "2026-12-11T14:12:00Z",
        15,
        counts(2_900_000, 0, 2_900_000, 0, 0),
        Some("a"),
        None,
        Some(admin),
    )
    .await;
    add_run(
        &app,
        "scheduled",
        "failed",
        "2026-12-11T15:00:00Z",
        3,
        counts(0, 0, 0, 0, 0),
        None,
        Some("drive_unauthorized"),
        None,
    )
    .await;
    add_run(
        &app,
        "restore_check",
        "failed",
        "2026-12-11T16:00:00Z",
        30,
        counts(0, 0, 0, 0, 0),
        Some("20261211T150000Z"),
        Some("integrity"),
        None,
    )
    .await;
    add_run(
        &app,
        "scheduled",
        "success",
        "2026-12-12T09:00:00Z",
        18,
        featherpost::repo::backups::RunCounts {
            files_dropped: 2,
            ..counts(1_000_000, 1, 3_200_000, 1, 140_000_000)
        },
        Some("b"),
        None,
        None,
    )
    .await;

    let html = page(&app, "localhost", "/admin/storage/backups").await;
    assert!(html.contains("<h1>Lịch sử sao lưu</h1>"), "{html}");
    assert_eq!(html.matches("class=\"history-row\"").count(), 50, "{html}");
    // Newest first.
    let first = html.find("12/12 09:00").unwrap();
    let second = html.find("11/12 16:00").unwrap();
    let third = html.find("11/12 15:00").unwrap();
    assert!(first < second && second < third);
    // The result chips.
    for chip in ["Thành công", "Bỏ qua", "Lỗi", "Đạt", "Không đạt"] {
        assert!(html.contains(&format!("{chip}</span>")), "{chip}: {html}");
    }
    // Details built from the counts and codes; the kind; the duration.
    assert!(
        html.contains(
            "3 MB · database, 1 tệp mới. Đã xóa 1 bản cũ, giải phóng 140 MB trên kho. \
             2 tệp thay đổi khi đang đọc, để lần sau."
        ),
        "{html}"
    );
    assert!(html.contains("3 MB · database</td>"), "{html}");
    assert!(html.contains("Không có thay đổi kể từ bản trước"), "{html}");
    assert!(
        html.contains("Google Drive từ chối quyền truy cập. Kết nối lại trong Cài đặt › Backup."),
        "{html}"
    );
    assert!(
        html.contains("Bản 08/12 03:00 · đã tải về, giải mã, database toàn vẹn"),
        "{html}"
    );
    assert!(
        html.contains("Bản 11/12 15:00 · Bản sao bị hỏng hoặc không đọc được."),
        "{html}"
    );
    assert!(html.contains(&format!("Bấm tay · {USERNAME}")), "{html}");
    assert!(html.contains("Định kỳ"));
    assert!(html.contains("Kiểm tra khôi phục"));
    assert!(html.contains("18 giây"));
    assert!(html.contains("1 phút"));
    // The footer.
    assert!(html.contains("Giữ lịch sử 90 ngày."), "{html}");
    assert!(html.contains("<code>fpost restore</code>"), "{html}");
    assert!(!html.contains("featherpost restore"));
    // Page 2 holds the last 5 runs, oldest last.
    assert!(
        html.contains("href=\"/admin/storage/backups?page=2\""),
        "{html}"
    );
    let html = page(&app, "localhost", "/admin/storage/backups?page=2").await;
    assert_eq!(html.matches("class=\"history-row\"").count(), 5, "{html}");
    assert!(html.contains("01/11 00:00"), "{html}");
    assert!(
        html.contains("href=\"/admin/storage/backups?page=1\""),
        "{html}"
    );
}

#[tokio::test]
async fn history_summary() {
    let app = app_with(S3).await;
    pin_midday(&app).await;
    add_manifests(&app, "s3", 3).await;
    sqlx::query(
        "INSERT INTO backup_objects (destination, chain, kind, name, stamp, size, sha256) \
         VALUES ('s3', 'c', 'pack', 'packs/p.tar', '20261201T000000Z', 2000000000, 'x'), \
                ('drive', 'c', 'pack', 'packs/q.tar', '20261201T000000Z', 9000000000, 'x')",
    )
    .execute(&app.db.write)
    .await
    .unwrap();
    let html = page(&app, "localhost", "/admin/storage/backups").await;
    // Destination; space used at the destination (sum of the objects);
    // backups kept (manifests); next run; "Back up now" back to History.
    assert!(html.contains("<dd>Kho S3</dd>"), "{html}");
    assert!(html.contains("<dd>2,0 GB</dd>"), "{html}");
    assert!(html.contains("<dd>3</dd>"), "{html}");
    assert!(html.contains("<dd>15:00</dd>"), "{html}");
    assert!(html.contains("Đang chiếm trên kho"));
    assert!(html.contains("Bản database đang giữ"));
    assert!(
        html.contains("name=\"return_to\" value=\"/admin/storage/backups\""),
        "{html}"
    );
    assert!(html.contains("Chưa có lần sao lưu nào."), "{html}");
}

#[tokio::test]
async fn dashboard_tile_states() {
    // Connected Drive, a success, the next run.
    let app = app_with(GOOGLE).await;
    pin_midday(&app).await;
    connect_drive(&app);
    let now = jiff::Timestamp::now();
    let started = featherpost::db::timestamp(now - jiff::SignedDuration::from_secs(20));
    add_run(
        &app,
        "scheduled",
        "success",
        &started,
        18,
        counts(1, 0, 1, 0, 0),
        Some("s"),
        None,
        None,
    )
    .await;
    let html = page(&app, "localhost", "/admin").await;
    let last = local_hhmm(&app, now - jiff::SignedDuration::from_secs(2)).await;
    let next = "15:00";
    assert!(html.contains("Backup gần nhất"), "{html}");
    assert!(
        html.contains(&format!("<span class=\"stat-value\">{last}</span>")),
        "{html}"
    );
    assert!(
        html.contains(&format!("Google Drive · lần tới {next}")),
        "{html}"
    );
    assert!(tag_with(&html, "stat-backup").contains("href=\"/admin/storage/backups\""));

    // The newest run failed: red, with its time, linking to History.
    let failed = now - jiff::SignedDuration::from_secs(5);
    add_run(
        &app,
        "manual",
        "failed",
        &featherpost::db::timestamp(failed),
        1,
        counts(0, 0, 0, 0, 0),
        None,
        Some("network"),
        None,
    )
    .await;
    let html = page(&app, "localhost", "/admin").await;
    let at = local_hhmm(&app, failed).await;
    assert!(
        html.contains(&format!(
            "<span class=\"stat-value tone-danger\">Lỗi lúc {at}</span>"
        )),
        "{html}"
    );
    assert!(tag_with(&html, "stat-backup").contains("href=\"/admin/storage/backups\""));

    // No destination: red "Chưa sao lưu", linking to Settings › Backup.
    let app = app_with(&[]).await;
    let html = page(&app, "localhost", "/admin").await;
    assert!(
        html.contains("<span class=\"stat-value tone-danger\">Chưa sao lưu</span>"),
        "{html}"
    );
    assert!(tag_with(&html, "stat-backup").contains("href=\"/admin/settings/backup\""));
}

#[tokio::test]
async fn export_link_only_on_storage() {
    let app = app_with(S3).await;
    let html = page(&app, "localhost", "/admin/storage").await;
    assert!(html.contains("Tải bản export (.zip)"), "{html}");
    for path in ["/admin/storage/backups", "/admin", "/admin/settings/backup"] {
        let html = page(&app, "localhost", path).await;
        assert!(!html.contains("Tải bản export"), "{path}: {html}");
    }
}

#[tokio::test]
async fn run_now_returns_to_the_page_it_came_from() {
    let app = app_with(S3).await;
    let cookie = signed_in(&app).await;
    for (to, expected) in [
        ("%2Fadmin%2Fstorage", "/admin/storage?notice=started"),
        (
            "%2Fadmin%2Fstorage%2Fbackups",
            "/admin/storage/backups?notice=too_soon",
        ),
        ("%2Fadmin", "/admin?notice=too_soon"),
        (
            "https%3A%2F%2Fevil.example%2F",
            "/admin/settings/backup?notice=too_soon",
        ),
        (
            "%2F%2Fevil.example",
            "/admin/settings/backup?notice=too_soon",
        ),
        ("%2Fadmin%2Fposts", "/admin/settings/backup?notice=too_soon"),
    ] {
        let reply = post(
            &app,
            "localhost",
            "/admin/backup/run",
            &cookie,
            &format!("_csrf={CSRF}&return_to={to}"),
        )
        .await;
        assert_eq!(reply.0, 303, "{}", reply.2);
        assert_eq!(reply.1["location"], expected);
    }
    // The notice shows on the page it returns to.
    let html = page(&app, "localhost", "/admin/storage?notice=started").await;
    assert!(html.contains("Đã bắt đầu sao lưu"), "{html}");
    let html = page(&app, "localhost", "/admin/storage/backups?notice=too_soon").await;
    assert!(html.contains("Vừa bấm sao lưu"), "{html}");
    let html = page(&app, "localhost", "/admin?notice=too_soon").await;
    assert!(html.contains("Vừa bấm sao lưu"), "{html}");
}

#[tokio::test]
async fn history_page_numbers_are_lenient() {
    let app = app_with(S3).await;
    for i in 0..55 {
        let started = format!("2026-11-{:02}T{:02}:00:00Z", 1 + i / 4, (i % 4) * 6);
        add_run(
            &app,
            "scheduled",
            "skipped",
            &started,
            0,
            counts(0, 0, 0, 0, 0),
            None,
            None,
            None,
        )
        .await;
    }
    // A stray page shows page 1.
    for page_param in ["abc", "-1", "0", ""] {
        let html = page(
            &app,
            "localhost",
            &format!("/admin/storage/backups?page={page_param}"),
        )
        .await;
        assert_eq!(
            html.matches("class=\"history-row\"").count(),
            50,
            "{page_param}"
        );
    }
    // Past the end: the last page, with its rows.
    let html = page(&app, "localhost", "/admin/storage/backups?page=9").await;
    assert_eq!(html.matches("class=\"history-row\"").count(), 5, "{html}");
    assert!(!html.contains("Chưa có lần sao lưu nào."));
    assert!(
        html.contains("href=\"/admin/storage/backups?page=1\""),
        "{html}"
    );
    // The Storage page ignores a page number.
    let html = page(&app, "localhost", "/admin/storage?page=x").await;
    assert!(html.contains("Lịch sử"), "{html}");
}

#[tokio::test]
async fn history_shows_export_rows() {
    let app = app_with(S3).await;
    let _ = signed_in(&app).await;
    add_run(
        &app,
        "export",
        "success",
        "2026-12-10T09:00:00Z",
        30,
        counts(0, 12, 3_200_000, 0, 0),
        None,
        None,
        None,
    )
    .await;
    // A copy that missed files says so, and large counts are grouped.
    add_run(
        &app,
        "export",
        "success",
        "2026-12-10T10:00:00Z",
        30,
        featherpost::repo::backups::RunCounts {
            files_dropped: 2,
            ..counts(0, 3204, 1_200_000_000, 0, 0)
        },
        None,
        None,
        None,
    )
    .await;
    add_run(
        &app,
        "scheduled",
        "success",
        "2026-12-10T11:00:00Z",
        30,
        featherpost::repo::backups::RunCounts {
            files_dropped: 1_500,
            ..counts(1, 3204, 3_200_000, 0, 0)
        },
        Some("s"),
        None,
        None,
    )
    .await;
    add_run(
        &app,
        "export",
        "failed",
        "2026-12-11T09:00:00Z",
        5,
        counts(0, 0, 0, 0, 0),
        None,
        Some("cancelled"),
        None,
    )
    .await;
    let html = page(&app, "localhost", "/admin/storage/backups").await;
    assert!(html.contains("Tải về máy"), "{html}");
    assert!(html.contains("3 MB · 12 tệp</td>"), "{html}");
    assert!(
        html.contains(
            "1,2 GB · 3.204 tệp. 2 tệp thay đổi khi đang đọc, không có trong bản này.</td>"
        ),
        "{html}"
    );
    assert!(
        html.contains(
            "3 MB · database, 3.204 tệp mới. 1.500 tệp thay đổi khi đang đọc, để lần sau."
        ),
        "{html}"
    );
    assert!(html.contains("Đã hủy"), "{html}");
    assert!(!html.contains("Bấm tay"), "{html}");
}

#[tokio::test]
async fn running_export_shows_its_own_label_and_template() {
    let app = app_with(S3).await;
    featherpost::repo::backups::insert_run(&app.db.write, "export", "download", None)
        .await
        .unwrap()
        .unwrap();
    app.state
        .backup_progress
        .store(4_000_000, Ordering::Relaxed);
    let reply = get_signed_in(&app, "localhost", "/admin/backup/run", &[]).await;
    let body: serde_json::Value = serde_json::from_str(&reply.2).unwrap();
    assert_eq!(body["kind"], "export");
    let html = page(&app, "localhost", "/admin/storage/backups").await;
    assert!(html.contains("Đang tải bản export… (4 MB)"), "{html}");
    assert!(
        tag_with(&html, "data-backup-sent")
            .contains("data-template-export=\"Đang tải bản export… ({mb} MB)\""),
    );
}
