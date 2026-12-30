//! Helpers shared by the integration tests.
#![allow(dead_code)] // each test binary uses a different subset

pub mod routes;

use std::collections::HashMap;
use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use featherpost::app::{self, AppState};
use featherpost::config::{Config, DeployMode};
use featherpost::db;
use featherpost::services;

pub const PASSWORD: &str = "correct horse battery staple";
pub const USERNAME: &str = "admin@example.com";
/// A 64-hex `SESSION_SECRET` for split and single mode.
pub const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// CSRF value used by the helpers (cookie and form field).
pub const CSRF: &str = "test-csrf-token-0123456789";

pub struct TestApp {
    pub router: Router,
    pub db: db::Db,
    pub state: AppState,
    pub mode: DeployMode,
    vars: HashMap<String, String>,
    _dir: tempfile::TempDir,
}

pub type Reply = (StatusCode, HashMap<String, String>, String);

pub async fn app_with(vars: &[(&str, &str)]) -> TestApp {
    let dir = tempfile::tempdir().unwrap();
    let mut map: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    map.insert("DATA_DIR".into(), dir.path().to_string_lossy().into_owned());
    map.entry("SESSION_SECRET".into())
        .or_insert_with(|| SECRET.into());
    app_in(dir, map).await
}

/// Start the app (local mode) on an existing data directory, such as a
/// restored one.
pub async fn app_on(dir: tempfile::TempDir) -> TestApp {
    let data = dir.path().to_string_lossy().into_owned();
    let vars = [("DATA_DIR", data), ("SESSION_SECRET", SECRET.into())];
    app_in(dir, vars.map(|(k, v)| (k.to_string(), v)).into()).await
}

/// [`portfolio_app`] on an existing data directory.
pub async fn portfolio_app_on(dir: tempfile::TempDir) -> TestApp {
    let data = dir.path().to_string_lossy().into_owned();
    let vars = [
        ("DATA_DIR", data),
        ("SESSION_SECRET", SECRET.into()),
        ("DEPLOY_MODE", "single".into()),
        ("PUBLIC_HOST", "localhost".into()),
        ("PORTFOLIO_HOST", PORTFOLIO_HOST.into()),
    ];
    app_in(dir, vars.map(|(k, v)| (k.to_string(), v)).into()).await
}

/// Start the app on an existing data directory, as the binary does.
async fn app_in(dir: tempfile::TempDir, map: HashMap<String, String>) -> TestApp {
    let cfg = Config::from_lookup(|k| map.get(k).cloned()).unwrap();
    let mode = cfg.mode;
    let database = db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
        .await
        .unwrap();
    let mut state = AppState::start(cfg, database.clone()).await.unwrap();
    // No test reaches the real theme store; tests/theme_store.rs serves one.
    state.theme_store = std::sync::Arc::new(services::theme_store::ThemeStore::at(
        "http://127.0.0.1:9/",
        Vec::new(),
    ));
    // A healthy disk (10 % used), so the upload gate and the disk alerts
    // never depend on the machine running the tests; tests that need
    // another level set their own reading.
    *state.disk_probe.write().unwrap() = Some(services::storage::DiskUsage::new(
        1_000_000_000_000,
        900_000_000_000,
    ));
    let router = app::router(state.clone());
    TestApp {
        router,
        db: database,
        state,
        mode,
        vars: map,
        _dir: dir,
    }
}

/// Stop the app and start a new one on the same data directory and
/// configuration: a server restart.
pub async fn restart(app: TestApp) -> TestApp {
    let TestApp { db, vars, _dir, .. } = app;
    db.close().await;
    app_in(_dir, vars).await
}

/// The data directory of the app.
pub fn data_dir(app: &TestApp) -> &std::path::Path {
    app._dir.path()
}

pub async fn split_app() -> TestApp {
    split_app_with(&[]).await
}

/// The portfolio's own domain in [`portfolio_app`] and
/// [`split_portfolio_app`].
pub const PORTFOLIO_HOST: &str = "me.example.com";

/// Single mode on `localhost`, with a domain for the portfolio.
pub async fn portfolio_app() -> TestApp {
    app_with(&[
        ("DEPLOY_MODE", "single"),
        ("PUBLIC_HOST", "localhost"),
        ("PORTFOLIO_HOST", PORTFOLIO_HOST),
    ])
    .await
}

/// [`split_app`] with a domain for the portfolio.
pub async fn split_portfolio_app() -> TestApp {
    split_app_with(&[("PORTFOLIO_HOST", PORTFOLIO_HOST)]).await
}

async fn split_app_with(more: &[(&str, &str)]) -> TestApp {
    let mut vars = vec![
        ("DEPLOY_MODE", "split"),
        ("PUBLIC_HOST", "blog.example.com"),
        ("ADMIN_HOST", "admin.example.com"),
        ("PAGES_HOST", "pages.example.com"),
    ];
    vars.extend_from_slice(more);
    app_with(&vars).await
}

pub fn session_name(app: &TestApp) -> &'static str {
    if app.mode == DeployMode::Local {
        "fp_session"
    } else {
        "__Host-session"
    }
}

pub fn csrf_name(app: &TestApp) -> &'static str {
    if app.mode == DeployMode::Local {
        "fp_csrf"
    } else {
        "__Host-csrf"
    }
}

/// Create the administrator (if needed) and return a `Cookie` header value
/// with a fresh session and the helper CSRF cookie.
pub async fn signed_in(app: &TestApp) -> String {
    services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    let session = services::auth::sign_in(&app.db, USERNAME, PASSWORD, None)
        .await
        .unwrap();
    format!(
        "{}={}; {}={CSRF}",
        session_name(app),
        session.token,
        csrf_name(app)
    )
}

/// Create a second account with `role` (`admin`, `editor` or `author`) and
/// return a `Cookie` header value with its session and the helper CSRF cookie.
pub async fn signed_in_as(app: &TestApp, role: &str) -> String {
    services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    let name = format!("{role}@example.com");
    let hash = featherpost::security::passwords::hash(PASSWORD.to_string())
        .await
        .unwrap();
    featherpost::repo::users::insert_with_role(&app.db.write, &name, role, &hash, role)
        .await
        .unwrap();
    let session = services::auth::sign_in(&app.db, &name, PASSWORD, None)
        .await
        .unwrap();
    format!(
        "{}={}; {}={CSRF}",
        session_name(app),
        session.token,
        csrf_name(app)
    )
}

pub async fn send(
    app: &TestApp,
    method: Method,
    host: &str,
    path: &str,
    headers: &[(&str, &[u8])],
    body: &str,
    peer: Option<SocketAddr>,
) -> Reply {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host);
    for (name, value) in headers {
        builder = builder.header(*name, HeaderValue::from_bytes(value).unwrap());
    }
    let mut req = builder.body(Body::from(body.to_string())).unwrap();
    if let Some(peer) = peer {
        req.extensions_mut().insert(ConnectInfo(peer));
    }
    let res = app.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let mut map: HashMap<String, String> = HashMap::new();
    for (k, v) in res.headers() {
        let v = v.to_str().unwrap_or_default().to_string();
        map.entry(k.as_str().to_string())
            .and_modify(|e| {
                e.push('\n');
                e.push_str(&v);
            })
            .or_insert(v);
    }
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, map, String::from_utf8_lossy(&bytes).into_owned())
}

pub async fn get(app: &TestApp, host: &str, path: &str) -> Reply {
    get_with(app, host, path, &[]).await
}

pub async fn get_with(app: &TestApp, host: &str, path: &str, extra: &[(&str, &[u8])]) -> Reply {
    send(app, Method::GET, host, path, extra, "", None).await
}

/// POST a urlencoded form. `origin` = `None` sends no Origin header.
pub async fn post_form(
    app: &TestApp,
    host: &str,
    path: &str,
    cookie: &str,
    body: &str,
    origin: Option<&str>,
) -> Reply {
    let mut headers: Vec<(&str, &[u8])> = vec![
        ("content-type", b"application/x-www-form-urlencoded"),
        ("cookie", cookie.as_bytes()),
    ];
    if let Some(origin) = origin {
        headers.push(("origin", origin.as_bytes()));
    }
    send(app, Method::POST, host, path, &headers, body, None).await
}

/// GET as the signed-in administrator.
pub async fn get_signed_in(
    app: &TestApp,
    host: &str,
    path: &str,
    extra: &[(&str, &[u8])],
) -> Reply {
    let cookie = signed_in(app).await;
    let mut headers: Vec<(&str, &[u8])> = extra.to_vec();
    headers.push(("cookie", cookie.as_bytes()));
    get_with(app, host, path, &headers).await
}

/// POST a urlencoded form with extra headers and an optional TCP peer.
pub async fn post_form_from(
    app: &TestApp,
    host: &str,
    path: &str,
    cookie: &str,
    body: &str,
    extra: &[(&str, &[u8])],
    peer: Option<SocketAddr>,
) -> Reply {
    let origin = format!("https://{host}");
    let mut headers: Vec<(&str, &[u8])> = vec![
        ("content-type", b"application/x-www-form-urlencoded"),
        ("cookie", cookie.as_bytes()),
        ("origin", origin.as_bytes()),
    ];
    headers.extend_from_slice(extra);
    send(app, Method::POST, host, path, &headers, body, peer).await
}

/// The `name=value` part of the first `Set-Cookie` header for `name`.
pub fn set_cookie<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .get("set-cookie")?
        .lines()
        .find(|c| c.starts_with(&format!("{name}=")))
}

/// A second device: a new session for the existing administrator.
pub async fn another_session(app: &TestApp) -> String {
    let session = services::auth::sign_in(&app.db, USERNAME, PASSWORD, None)
        .await
        .unwrap();
    format!(
        "{}={}; {}={CSRF}",
        session_name(app),
        session.token,
        csrf_name(app)
    )
}

/// POST to the JSON API with a session cookie, the CSRF header and a same-origin `Origin`.
pub async fn api_post(app: &TestApp, host: &str, path: &str, cookie: &str, body: &str) -> Reply {
    let origin = format!("https://{host}");
    send(
        app,
        Method::POST,
        host,
        path,
        &[
            ("content-type", b"application/json"),
            ("cookie", cookie.as_bytes()),
            ("origin", origin.as_bytes()),
            ("x-csrf-token", CSRF.as_bytes()),
        ],
        body,
        None,
    )
    .await
}

/// The header of a PNG image of `w` × `h`: enough for the format checks.
pub fn png(w: u32, h: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    b
}

/// Store `bytes` as the site's `kind` image through the service, as the admin.
pub async fn save_site_image(app: &TestApp, kind: &str, bytes: &[u8]) -> String {
    use featherpost::services::site_images::{ImageKind, save};
    services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    let user = featherpost::repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let kind = ImageKind::parse(kind).unwrap();
    let url = save(&app.db, &user, kind, "upload.png", bytes)
        .await
        .unwrap()
        .url();
    // The admin route clears the page cache (middleware); do the same here.
    app.state.pages.clear();
    url
}

/// GET `path` and return the raw body bytes.
pub async fn get_raw(
    app: &TestApp,
    host: &str,
    path: &str,
) -> (StatusCode, HashMap<String, String>, Vec<u8>) {
    get_raw_with(app, host, path, &[]).await
}

/// GET `path` with extra headers and return the raw body bytes.
pub async fn get_raw_with(
    app: &TestApp,
    host: &str,
    path: &str,
    extra: &[(&str, &[u8])],
) -> (StatusCode, HashMap<String, String>, Vec<u8>) {
    let mut req = Request::builder().uri(path).header(header::HOST, host);
    for (name, value) in extra {
        req = req.header(*name, *value);
    }
    let req = req.body(Body::empty()).unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                v.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

/// POST `multipart/form-data` with a `_csrf` field (when `csrf` is set)
/// and one `file` part named `file_name`.
pub async fn post_multipart(
    app: &TestApp,
    host: &str,
    path: &str,
    cookie: &str,
    csrf: Option<&str>,
    file_name: &str,
    bytes: &[u8],
) -> Reply {
    const BOUNDARY: &str = "XfpBoundary7MA4YWxkTrZu0gW";
    let mut body: Vec<u8> = Vec::new();
    if let Some(csrf) = csrf {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{csrf}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, host)
        .header(header::ORIGIN, format!("https://{host}"))
        .header(header::COOKIE, cookie)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                v.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// The files of the built-in theme, read from the source tree.
pub fn builtin_files() -> Vec<(String, Vec<u8>)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/default");
    let mut files = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(&root).unwrap().to_string_lossy();
                files.push((rel.replace('\\', "/"), std::fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

/// The built-in theme renamed to `name` `version`, whose home page shows
/// `theme-marker {name} {version}`. Without its screenshot, README and
/// LICENSE: a bare theme, which tests add those to when they need them.
pub fn theme_files(name: &str, version: &str) -> Vec<(String, Vec<u8>)> {
    let mut files = builtin_files();
    files.retain(|(path, _)| {
        !matches!(
            path.as_str(),
            "assets/screenshot.png" | "README.md" | "LICENSE"
        )
    });
    for (path, bytes) in &mut files {
        let text = || String::from_utf8(bytes.clone()).unwrap();
        if path == "theme.toml" {
            *bytes = text()
                .replace(r#"name = "default""#, &format!(r#"name = "{name}""#))
                .replace(r#"version = "1.1.0""#, &format!(r#"version = "{version}""#))
                .into_bytes();
        } else if path == "templates/index.html" {
            *bytes = text()
                .replacen(
                    "{% block content %}",
                    &format!("{{% block content %}}<p>theme-marker {name} {version}</p>"),
                    1,
                )
                .into_bytes();
        }
    }
    files
}

/// `files` with `path` set to `content` (added when missing).
pub fn with_file(
    mut files: Vec<(String, Vec<u8>)>,
    path: &str,
    content: &str,
) -> Vec<(String, Vec<u8>)> {
    files.retain(|(p, _)| p != path);
    files.push((path.to_string(), content.as_bytes().to_vec()));
    files
}

pub fn zip_of(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        w.start_file(name.as_str(), opts).unwrap();
        std::io::Write::write_all(&mut w, data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

pub fn theme_zip(name: &str, version: &str) -> Vec<u8> {
    zip_of(&theme_files(name, version))
}

/// An administrator that exists only in memory, for reading anything back
/// through the services (never written as an author or audit user).
pub fn admin_reader() -> services::users::User {
    services::users::User {
        id: 0,
        username: "reader".to_string(),
        display_name: "Reader".to_string(),
        password_hash: None,
        role: "admin".to_string(),
        locale: None,
        color_mode: "system".to_string(),
        disabled_at: None,
        last_login_at: None,
    }
}

/// The title of the page [`about_post`] makes.
pub const ABOUT_TITLE: &str = "Aboutpage zebra";

/// Make the About page: a post with placement `about` (`kind` is `text` or
/// `html`), no slug, whose title and text hold the word `zebra`. With
/// `published` it is live. Returns its ID. Needs no session; the author is
/// the administrator, created when missing.
pub async fn about_post(app: &TestApp, kind: &str, published: bool) -> i64 {
    use featherpost::repo;
    use featherpost::services::posts::{self, Draft};

    services::users::create_or_reset_admin(&app.db, USERNAME, "Admin", PASSWORD)
        .await
        .unwrap();
    let author = repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap();
    let id = if kind == "html" {
        let id = repo::posts::insert_html(&app.db.write, author.id)
            .await
            .unwrap();
        let version = repo::html_posts::insert(
            &app.db.write,
            &repo::html_posts::NewVersion {
                post_id: id,
                version: 1,
                entry_file: "index.html",
                file_count: 1,
                size_bytes: 10,
                sha256: "a",
                skipped: "[]",
                word_count: 1,
                excerpt: "zebra",
                created_by: Some(author.id),
            },
        )
        .await
        .unwrap();
        repo::posts::set_current_html_version(&app.db.write, id, version)
            .await
            .unwrap();
        repo::posts::set_meta(&app.db.write, id, ABOUT_TITLE, "zebra summary", None)
            .await
            .unwrap();
        repo::posts::index(
            &app.db.write,
            id,
            "aboutpage zebra",
            "zebra summary",
            "zebra",
        )
        .await
        .unwrap();
        id
    } else {
        let content = serde_json::json!({"type": "doc", "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "zebra"}]}
        ]})
        .to_string();
        posts::create_with(
            &app.db,
            &author,
            &Draft {
                title: ABOUT_TITLE,
                summary: "zebra summary",
                slug: None,
                content_json: &content,
                tags: &[],
                cover_media_id: None,
            },
        )
        .await
        .unwrap()
    };
    sqlx::query("UPDATE posts SET placement = 'about', slug = NULL WHERE id = ?")
        .bind(id)
        .execute(&app.db.write)
        .await
        .unwrap();
    if published {
        repo::posts::set_status(
            &app.db.write,
            id,
            "published",
            Some("2026-02-01T00:00:00.000Z"),
        )
        .await
        .unwrap();
    }
    id
}

/// Make the portfolio: [`about_post`]'s HTML post, as the portfolio.
pub async fn portfolio_post(app: &TestApp, published: bool) -> i64 {
    let id = about_post(app, "html", published).await;
    featherpost::repo::posts::set_placement(&app.db.write, id, "portfolio")
        .await
        .unwrap();
    id
}
