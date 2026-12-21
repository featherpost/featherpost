//! Google sign-in through the routes: the three start routes (sign-in
//! page, invite, Settings link), the one callback with its flow cookie and
//! rate limit, the first-time setup of an invite, and unlinking.
mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::*;
use featherpost::repo::{user_identities as identities, users};
use featherpost::security::permissions::Role;
use featherpost::services::accounts;
use featherpost::services::google::GoogleEndpoints;
use featherpost::services::remote::stub::{Recorded, Reply as StubReply, stub_replies};
use featherpost::services::users::User;
use serde_json::json;

const ADMIN: &str = "admin.example.com";
const ORIGIN: &str = "https://admin.example.com";
const CLIENT_ID: &str = "cid.apps.googleusercontent.com";
const AUTH_URL: &str = "https://accounts.example.test/o/oauth2/v2/auth";
const GENERIC: &str = "Đăng nhập Google không thành công, hãy thử lại";
/// The limiter's free failures (4) and the one that locks the IP.
const LOCKING_FAILURES: usize = 5;

fn vars() -> Vec<(&'static str, &'static str)> {
    vec![
        ("DEPLOY_MODE", "split"),
        ("PUBLIC_HOST", "blog.example.com"),
        ("ADMIN_HOST", ADMIN),
        ("PAGES_HOST", "pages.example.com"),
        ("GOOGLE_CLIENT_ID", CLIENT_ID),
        ("GOOGLE_CLIENT_SECRET", "client-secret-value"),
    ]
}

async fn google_app() -> TestApp {
    let mut app = app_with(&vars()).await;
    // Nothing answers until a test queues Google's reply.
    point_at(&mut app, "http://127.0.0.1:1/token".into());
    app
}

fn point_at(app: &mut TestApp, token: String) {
    app.state.google_endpoints = Arc::new(GoogleEndpoints {
        auth: AUTH_URL.into(),
        token,
    });
    app.router = featherpost::app::router(app.state.clone());
}

/// An unsigned ID token as Google's token endpoint returns one.
fn fake_id_token(claims: serde_json::Value) -> String {
    format!(
        "{}.{}.sig",
        URL_SAFE_NO_PAD.encode("{}"),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    )
}

/// Google's token endpoint answers once with an ID token for `sub` and
/// `email`, carrying the flow's nonce.
fn google_answers(
    app: &mut TestApp,
    flow: &Flow,
    sub: &str,
    email: &str,
) -> Arc<Mutex<Vec<Recorded>>> {
    let claims = json!({
        "iss": "https://accounts.google.com",
        "aud": CLIENT_ID,
        "exp": jiff::Timestamp::now().as_second() + 3600,
        "nonce": flow.nonce,
        "sub": sub,
        "email": email,
        "email_verified": true,
        "name": "Nguyễn Lan",
    });
    let body = json!({"id_token": fake_id_token(claims), "token_type": "Bearer"}).to_string();
    let (root, seen) = stub_replies(vec![
        StubReply::new(200, body).header("content-type", "application/json"),
    ]);
    point_at(app, format!("{root}token"));
    seen
}

/// A started flow: Google's address, the flow cookie (`name=value`), and
/// the state and nonce sent to Google.
struct Flow {
    location: String,
    cookie: String,
    set_cookie: String,
    state: String,
    nonce: String,
}

fn query(url: &str, key: &str) -> Option<String> {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn csrf_cookie(app: &TestApp) -> String {
    format!("{}={CSRF}", csrf_name(app))
}

async fn post(app: &TestApp, path: &str, cookie: &str, body: &str) -> Reply {
    post_form(app, ADMIN, path, cookie, body, Some(ORIGIN)).await
}

/// POST a start route and read the flow it started.
async fn start(app: &TestApp, path: &str, cookie: &str, body: &str) -> Flow {
    let reply = post(app, path, cookie, body).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let location = reply.1["location"].clone();
    let set_cookie = set_cookie(&reply.1, "fp_google_flow")
        .expect("the flow cookie")
        .to_string();
    Flow {
        cookie: set_cookie.split(';').next().unwrap().to_string(),
        state: query(&location, "state").unwrap(),
        nonce: query(&location, "nonce").unwrap(),
        location,
        set_cookie,
    }
}

async fn start_sign_in(app: &TestApp, next: &str) -> Flow {
    let body = format!("_csrf={CSRF}&next={}", urlencoding(next));
    start(app, "/admin/auth/google", &csrf_cookie(app), &body).await
}

fn urlencoding(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// Google's redirect back with `code` and `state`, sending `cookie`.
async fn callback(app: &TestApp, state: &str, cookie: &str) -> Reply {
    get_with(
        app,
        ADMIN,
        &format!("/admin/auth/google/callback?code=4%2Fthe-code&state={state}"),
        &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
    )
    .await
}

/// A refusal the limiter counts: a fresh sign-in flow whose callback has a
/// good cookie and `state` but an error from Google other than Cancel.
async fn counted_refusal(app: &TestApp) {
    let flow = start_sign_in(app, "/admin").await;
    let reply = get_with(
        app,
        ADMIN,
        &format!(
            "/admin/auth/google/callback?error=server_error&state={}",
            flow.state
        ),
        &[("cookie", flow.cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 400, "{}", reply.2);
}

/// The `auth.login_failed` details written so far.
async fn failed_details(app: &TestApp) -> Vec<(Option<i64>, serde_json::Value)> {
    let rows: Vec<(Option<i64>, String)> = sqlx::query_as(
        "SELECT user_id, detail FROM audit_log WHERE action = 'auth.login_failed' ORDER BY id",
    )
    .fetch_all(&app.db.read)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(user, detail)| {
            assert!(!detail.contains('@'), "{detail}");
            (user, serde_json::from_str(&detail).unwrap())
        })
        .collect()
}

async fn account(app: &TestApp, name: &str, role: &str) -> User {
    let hash = featherpost::security::passwords::hash(PASSWORD.to_string())
        .await
        .unwrap();
    let id = users::insert_with_role(&app.db.write, name, name, &hash, role)
        .await
        .unwrap();
    users::find_by_id(&app.db.read, id).await.unwrap().unwrap()
}

async fn link_google(app: &TestApp, user: &User, sub: &str, email: &str) {
    identities::insert(&app.db.write, user.id, "google", sub, email)
        .await
        .unwrap();
}

async fn session_count(app: &TestApp, user_id: i64) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(&app.db.read)
        .await
        .unwrap()
}

/// A `Cookie` header with a session of `user` and the helper CSRF cookie.
async fn session_of(app: &TestApp, user: &User) -> String {
    let session = featherpost::services::auth::sign_in(&app.db, &user.username, PASSWORD, None)
        .await
        .unwrap();
    format!(
        "{}={}; {}",
        session_name(app),
        session.token,
        csrf_cookie(app)
    )
}

fn cleared(headers: &HashMap<String, String>, name: &str) -> bool {
    set_cookie(headers, name).is_some_and(|c| c.contains("Max-Age=0"))
}

/// The callback answered with a redirect and the Google notice cookie, so
/// nothing shows at its address: follow it with that cookie (in
/// Vietnamese). The page the notice is shown on clears it.
async fn follow(app: &TestApp, reply: &Reply) -> Reply {
    assert_eq!(reply.0, 303, "{}", reply.2);
    let notice = set_cookie(&reply.1, "fp_google_notice")
        .expect("the notice cookie")
        .to_string();
    assert!(notice.contains("HttpOnly"), "{notice}");
    assert!(notice.contains("SameSite=Lax"), "{notice}");
    assert!(notice.contains("Path=/admin/"), "{notice}");
    let cookie = notice.split(';').next().unwrap().to_string();
    let page = get_with(
        app,
        ADMIN,
        &reply.1["location"],
        &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
    )
    .await;
    assert!(cleared(&page.1, "fp_google_notice"), "{:?}", page.1);
    page
}

#[tokio::test]
async fn sign_in_start_sets_the_flow_cookie_and_goes_to_google() {
    let app = google_app().await;
    let flow = start_sign_in(&app, "/admin/posts").await;
    assert!(flow.location.starts_with(AUTH_URL), "{}", flow.location);
    assert_eq!(
        query(&flow.location, "redirect_uri").as_deref(),
        Some("https://admin.example.com/admin/auth/google/callback")
    );
    assert_eq!(
        query(&flow.location, "client_id").as_deref(),
        Some(CLIENT_ID)
    );
    assert!(query(&flow.location, "code_challenge").is_some());
    assert_eq!(
        query(&flow.location, "code_challenge_method").as_deref(),
        Some("S256")
    );
    assert_eq!(query(&flow.location, "prompt"), None);
    assert_eq!(flow.state.len(), 43);
    assert_ne!(flow.state, flow.nonce);
    for attr in [
        "Path=/admin/auth/google;",
        "HttpOnly",
        "Secure",
        "SameSite=Lax",
        "Max-Age=600",
    ] {
        assert!(flow.set_cookie.contains(attr), "{}", flow.set_cookie);
    }
    // The cookie carries neither the state nor the verifier in clear.
    assert!(!flow.cookie.contains(&flow.state));
}

#[tokio::test]
async fn start_without_a_google_client_shows_the_generic_error() {
    let app = app_with(&[
        ("DEPLOY_MODE", "split"),
        ("PUBLIC_HOST", "blog.example.com"),
        ("ADMIN_HOST", ADMIN),
        ("PAGES_HOST", "pages.example.com"),
    ])
    .await;
    let body = format!("_csrf={CSRF}&next=%2Fadmin");
    let reply = post_form_from(
        &app,
        ADMIN,
        "/admin/auth/google",
        &csrf_cookie(&app),
        &body,
        &[("origin", ORIGIN.as_bytes()), ("accept-language", b"vi")],
        None,
    )
    .await;
    assert_eq!(reply.0, 400, "{}", reply.2);
    assert!(reply.2.contains(GENERIC), "{}", reply.2);
    assert!(set_cookie(&reply.1, "fp_google_flow").is_none());
}

#[tokio::test]
async fn callback_signs_in_a_linked_account() {
    let mut app = google_app().await;
    let lan = account(&app, "lan", "author").await;
    link_google(&app, &lan, "sub-lan", "old@gmail.com").await;
    let flow = start_sign_in(&app, "/admin/posts").await;
    let seen = google_answers(&mut app, &flow, "sub-lan", "lan@gmail.com");

    let reply = callback(&app, &flow.state, &flow.cookie).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(reply.1["location"], "/admin/posts");
    let session = set_cookie(&reply.1, session_name(&app)).expect("a session cookie");
    let token = session
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1;
    let user = featherpost::services::auth::current_user(&app.db, token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.id, lan.id);
    assert!(cleared(&reply.1, "fp_google_flow"), "{:?}", reply.1);
    // The identity's address follows Google's.
    let identity = identities::find_for_user(&app.db.read, lan.id, "google")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(identity.email, "lan@gmail.com");

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let exchange = String::from_utf8_lossy(&seen[0].body).into_owned();
    assert!(exchange.contains("code=4%2Fthe-code"), "{exchange}");
    assert!(exchange.contains("code_verifier="), "{exchange}");
    assert!(
        exchange.contains(
            "redirect_uri=https%3A%2F%2Fadmin.example.com%2Fadmin%2Fauth%2Fgoogle%2Fcallback"
        ),
        "{exchange}"
    );
}

#[tokio::test]
async fn bad_callbacks_fail_and_counted_refusals_lock_the_ip() {
    let mut app = google_app().await;
    let lan = account(&app, "lan", "author").await;
    link_google(&app, &lan, "sub-lan", "lan@gmail.com").await;
    let flow = start_sign_in(&app, "/admin").await;
    google_answers(&mut app, &flow, "sub-lan", "lan@gmail.com");
    let ok = callback(&app, &flow.state, &flow.cookie).await;
    assert_eq!(ok.0, 303, "{}", ok.2);
    assert_eq!(session_count(&app, lan.id).await, 1);

    let other = start_sign_in(&app, "/admin").await;
    let refusals = [
        // No flow cookie.
        callback(&app, &flow.state, "").await,
        // A state that is not the cookie's.
        callback(&app, &other.state, &flow.cookie).await,
        // The same answer again: Google does not trade a code twice.
        callback(&app, &flow.state, &flow.cookie).await,
    ];
    for reply in &refusals {
        assert_eq!(reply.0, 400, "{}", reply.2);
        assert_eq!(reply.1["cache-control"], "no-store");
        assert!(reply.2.contains(GENERIC), "{}", reply.2);
        assert!(set_cookie(&reply.1, session_name(&app)).is_none());
        assert!(cleared(&reply.1, "fp_google_flow"));
    }
    assert_eq!(session_count(&app, lan.id).await, 1);
    // Only the replay counted (its cookie and state were good): four more
    // refusals after a verified flow lock the IP.
    let fresh = start_sign_in(&app, "/admin").await;
    for _ in 1..LOCKING_FAILURES {
        counted_refusal(&app).await;
    }
    // Locked: refused before Google is asked, even with a flow started
    // before the lock.
    let seen = google_answers(&mut app, &fresh, "sub-lan", "lan@gmail.com");
    let locked = callback(&app, &fresh.state, &fresh.cookie).await;
    assert_eq!(locked.0, 429, "{}", locked.2);
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(session_count(&app, lan.id).await, 1);
}

#[tokio::test]
async fn callbacks_without_a_verified_flow_never_lock_the_ip() {
    let app = google_app().await;
    let lan = account(&app, "lan", "author").await;
    let flow = start_sign_in(&app, "/admin").await;
    // What any site can send a visitor's browser to: no flow cookie, or a
    // state that is not the cookie's.
    for _ in 0..LOCKING_FAILURES * 3 {
        let none = callback(&app, &flow.state, "").await;
        assert_eq!(none.0, 400, "{}", none.2);
        let forged = callback(&app, "forged-state", &flow.cookie).await;
        assert_eq!(forged.0, 400, "{}", forged.2);
    }
    // Google sign-in and the password form still work.
    let start = post(
        &app,
        "/admin/auth/google",
        &csrf_cookie(&app),
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(start.0, 303, "{}", start.2);
    let body = format!(
        "_csrf={CSRF}&username=lan&password={}",
        urlencoding(PASSWORD)
    );
    let login = post(&app, "/admin/login", &csrf_cookie(&app), &body).await;
    assert_eq!(login.0, 303, "{}", login.2);
    assert_eq!(session_count(&app, lan.id).await, 1);
}

#[tokio::test]
async fn a_locked_ip_cannot_start_any_google_flow() {
    let app = google_app().await;
    let (_, token) = invite(&app).await;
    let lan = account(&app, "lan", "author").await;
    let session = session_of(&app, &lan).await;
    // The retry value of a refused invite attempt, made while not locked.
    let link_id: i64 = sqlx::query_scalar("SELECT id FROM account_links WHERE kind = 'invite'")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    let retry = featherpost::security::oauth_state::sign_invite_retry(
        &app.state.preview_key,
        link_id,
        jiff::Timestamp::now().as_second() + 600,
    );
    for _ in 0..LOCKING_FAILURES {
        counted_refusal(&app).await;
    }
    let body = format!("_csrf={CSRF}");
    for (path, cookie, body) in [
        (
            "/admin/auth/google".to_string(),
            csrf_cookie(&app),
            body.clone(),
        ),
        (
            "/admin/auth/google/invite".to_string(),
            csrf_cookie(&app),
            format!("{body}&retry={}", urlencoding(&retry)),
        ),
        (
            format!("/admin/invite/{token}/google"),
            csrf_cookie(&app),
            body.clone(),
        ),
        (
            "/admin/settings/account/google/link".to_string(),
            session.clone(),
            format!("{body}&current_password={}", urlencoding(PASSWORD)),
        ),
    ] {
        let reply = post(&app, &path, &cookie, &body).await;
        assert_eq!(reply.0, 429, "{path}: {}", reply.2);
        assert!(set_cookie(&reply.1, "fp_google_flow").is_none(), "{path}");
    }
}

#[tokio::test]
async fn cancel_on_google_goes_back_without_a_banner() {
    let app = google_app().await;
    let flow = start_sign_in(&app, "/admin/posts").await;
    let reply = get_with(
        &app,
        ADMIN,
        &format!(
            "/admin/auth/google/callback?error=access_denied&state={}",
            flow.state
        ),
        &[("cookie", flow.cookie.as_bytes())],
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(reply.1["location"], "/admin/login?next=%2Fadmin%2Fposts");
    assert!(cleared(&reply.1, "fp_google_flow"));

    // From an invite: its page again, the button starting over.
    let (_, token) = invite(&app).await;
    let flow = start_invite(&app, &token).await;
    let reply = get_with(
        &app,
        ADMIN,
        &format!(
            "/admin/auth/google/callback?error=access_denied&state={}",
            flow.state
        ),
        &[
            ("cookie", flow.cookie.as_bytes()),
            ("accept-language", b"vi"),
        ],
    )
    .await;
    assert_eq!(reply.1["location"], "/admin/invite/resume");
    let reply = follow(&app, &reply).await;
    assert_eq!(reply.0, 200, "{}", reply.2);
    assert!(reply.2.contains("Tiếp tục với Google"), "{}", reply.2);
    assert!(reply.2.contains("name=\"retry\""), "{}", reply.2);
    assert!(!reply.2.contains("role=\"alert\""), "{}", reply.2);
    assert!(!reply.2.contains(&token));
}

#[tokio::test]
async fn an_unlinked_google_account_is_told_so() {
    let mut app = google_app().await;
    let flow = start_sign_in(&app, "/admin").await;
    google_answers(&mut app, &flow, "sub-ban", "ban@gmail.com");
    let reply = callback(&app, &flow.state, &flow.cookie).await;
    // Nothing is shown at the callback's address, which holds the code.
    assert_eq!(reply.1["location"], "/admin/login");
    assert!(set_cookie(&reply.1, session_name(&app)).is_none());
    let reply = follow(&app, &reply).await;
    assert_eq!(reply.0, 403, "{}", reply.2);
    assert!(reply.2.contains("chưa được liên kết"), "{}", reply.2);
    assert_eq!(reply.1["cache-control"], "no-store");
    assert!(reply.2.contains("ban@gmail.com"), "{}", reply.2);
    assert!(set_cookie(&reply.1, session_name(&app)).is_none());
    // The login form is there to try again.
    assert!(reply.2.contains("action=\"/admin/login\""), "{}", reply.2);
}

#[tokio::test]
async fn a_locked_linked_account_is_refused() {
    let mut app = google_app().await;
    let lan = account(&app, "lan", "author").await;
    link_google(&app, &lan, "sub-lan", "lan@gmail.com").await;
    users::set_disabled(&app.db.write, lan.id, true)
        .await
        .unwrap();
    let flow = start_sign_in(&app, "/admin").await;
    google_answers(&mut app, &flow, "sub-lan", "lan@gmail.com");
    let reply = callback(&app, &flow.state, &flow.cookie).await;
    assert!(set_cookie(&reply.1, session_name(&app)).is_none());
    let reply = follow(&app, &reply).await;
    assert!(reply.2.contains("Tài khoản này đã bị khoá"), "{}", reply.2);
    assert_eq!(session_count(&app, lan.id).await, 0);
}

#[tokio::test]
async fn a_google_notice_is_shown_once_and_only_when_signed() {
    let mut app = google_app().await;
    let flow = start_sign_in(&app, "/admin/posts").await;
    google_answers(&mut app, &flow, "sub-ban", "ban@gmail.com");
    let reply = callback(&app, &flow.state, &flow.cookie).await;
    assert_eq!(reply.1["location"], "/admin/login?next=%2Fadmin%2Fposts");
    let page = follow(&app, &reply).await;
    assert!(page.2.contains("ban@gmail.com"), "{}", page.2);
    assert!(
        page.2.contains("value=\"&#x2f;admin&#x2f;posts\""),
        "{}",
        page.2
    );
    // Without the cookie (it was cleared) the sign-in page is plain.
    let plain = get_with(&app, ADMIN, "/admin/login", &[("accept-language", b"vi")]).await;
    assert_eq!(plain.0, 200);
    assert!(!plain.2.contains("role=\"alert\""), "{}", plain.2);
    // A notice this blog did not sign shows nothing.
    let forged = get_with(
        &app,
        ADMIN,
        "/admin/login",
        &[
            ("cookie", b"fp_google_notice=e30.AAAA"),
            ("accept-language", b"vi"),
        ],
    )
    .await;
    assert_eq!(forged.0, 200);
    assert!(!forged.2.contains("role=\"alert\""), "{}", forged.2);
}

/// An invite for lan@gmail.com and its token.
async fn invite(app: &TestApp) -> (User, String) {
    let admin = account(app, "root", "admin").await;
    let link = accounts::invite(
        &app.db,
        &admin,
        "lan@gmail.com",
        Role::Editor,
        jiff::Timestamp::now(),
    )
    .await
    .unwrap();
    (admin, link.token)
}

async fn start_invite(app: &TestApp, token: &str) -> Flow {
    let body = format!("_csrf={CSRF}");
    start(
        app,
        &format!("/admin/invite/{token}/google"),
        &csrf_cookie(app),
        &body,
    )
    .await
}

#[tokio::test]
async fn an_invite_is_accepted_through_google_and_the_setup_form() {
    let mut app = google_app().await;
    let (_, token) = invite(&app).await;
    // The invite page offers Google.
    let page = get_with(
        &app,
        ADMIN,
        &format!("/admin/invite/{token}"),
        &[("accept-language", b"vi")],
    )
    .await;
    assert_eq!(page.0, 200);
    assert!(
        page.2.contains("Tiếp tục với Google</button>"),
        "{}",
        page.2
    );
    assert!(
        page.2
            .contains("Lời mời này dành cho <strong>lan@gmail.com</strong>"),
        "{}",
        page.2
    );
    assert!(page.2.contains("class=\"google-mark\""), "{}", page.2);
    assert!(!page.2.contains("type=\"password\""), "{}", page.2);

    let flow = start_invite(&app, &token).await;
    assert!(!flow.location.contains(&token));
    assert!(!flow.cookie.contains(&token));
    google_answers(&mut app, &flow, "sub-lan", "Lan@Gmail.com");
    let reply = callback(&app, &flow.state, &flow.cookie).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(reply.1["location"], "/admin/invite/resume");
    let setup = set_cookie(&reply.1, "fp_invite_setup").expect("the setup cookie");
    for attr in ["Path=/admin/invite/;", "HttpOnly", "Secure", "SameSite=Lax"] {
        assert!(setup.contains(attr), "{setup}");
    }
    let setup = setup.split(';').next().unwrap().to_string();
    // Nothing is written yet.
    assert_eq!(users::count(&app.db.read).await.unwrap(), 1);

    let form = get_with(
        &app,
        ADMIN,
        "/admin/invite/resume",
        &[("cookie", setup.as_bytes()), ("accept-language", b"vi")],
    )
    .await;
    assert_eq!(form.0, 200, "{}", form.2);
    assert!(form.2.contains("Chào Nguyễn Lan"), "{}", form.2);
    assert!(form.2.contains("Đã xác nhận"), "{}", form.2);
    for name in ["display_name", "username", "password", "password_confirm"] {
        assert!(
            form.2.contains(&format!("name=\"{name}\"")),
            "{name}: {}",
            form.2
        );
    }
    assert!(form.2.contains(">Tạo tài khoản</button>"), "{}", form.2);
    assert!(
        form.2
            .contains("Dùng khi không đăng nhập được bằng Google."),
        "{}",
        form.2
    );
    assert!(form.2.contains("value=\"lan\""), "{}", form.2);
    assert!(form.2.contains("value=\"Nguyễn Lan\""), "{}", form.2);

    let cookie = format!("{setup}; {}", csrf_cookie(&app));
    let body = |password: &str| {
        format!(
            "_csrf={CSRF}&display_name=Nguy%E1%BB%85n+Lan&username=lan&password={}&password_confirm={}",
            urlencoding(password),
            urlencoding(PASSWORD)
        )
    };
    // A form problem keeps the cookie and creates nothing.
    let bad = post(&app, "/admin/invite/resume", &cookie, &body("short")).await;
    assert_eq!(bad.0, 422, "{}", bad.2);
    assert!(set_cookie(&bad.1, "fp_invite_setup").is_none());
    assert_eq!(users::count(&app.db.read).await.unwrap(), 1);

    let done = post(&app, "/admin/invite/resume", &cookie, &body(PASSWORD)).await;
    assert_eq!(done.0, 303, "{}", done.2);
    assert_eq!(done.1["location"], "/admin");
    assert!(set_cookie(&done.1, session_name(&app)).is_some());
    assert!(cleared(&done.1, "fp_invite_setup"));
    let lan = users::find_by_username(&app.db.read, "lan")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lan.role, "editor");
    let identity = identities::find_for_user(&app.db.read, lan.id, "google")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(identity.subject, "sub-lan");

    // The setup cannot be used twice: the invite is gone.
    let again = get_with(
        &app,
        ADMIN,
        "/admin/invite/resume",
        &[("cookie", setup.as_bytes())],
    )
    .await;
    assert_eq!(again.0, 404, "{}", again.2);
}

#[tokio::test]
async fn a_different_google_account_is_refused_with_a_way_to_switch() {
    let mut app = google_app().await;
    let (_, token) = invite(&app).await;
    let flow = start_invite(&app, &token).await;
    google_answers(&mut app, &flow, "sub-khac", "khac@gmail.com");
    let reply = callback(&app, &flow.state, &flow.cookie).await;
    assert!(set_cookie(&reply.1, "fp_invite_setup").is_none());
    let reply = follow(&app, &reply).await;
    assert_eq!(reply.0, 403, "{}", reply.2);
    assert!(
        reply.2.contains(
            "Bạn đang đăng nhập Google bằng <strong>khac@gmail.com</strong>. \
             Lời mời này dành cho <strong>lan@gmail.com</strong>."
        ),
        "{}",
        reply.2
    );
    assert!(
        reply
            .2
            .contains("Google sẽ hỏi bạn muốn dùng tài khoản nào")
    );
    assert!(
        reply.2.contains("Chọn tài khoản Google khác"),
        "{}",
        reply.2
    );
    assert!(set_cookie(&reply.1, "fp_invite_setup").is_none());
    assert!(!reply.2.contains(&token));
    assert_eq!(
        failed_details(&app).await,
        [(
            None,
            json!({"method": "google", "purpose": "invite", "reason": "google_wrong_account"})
        )]
    );

    // The switch button starts a new flow with Google's account chooser.
    let retry = reply
        .2
        .split("name=\"retry\" value=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("the retry value")
        .to_string();
    let body = format!("_csrf={CSRF}&retry={}", urlencoding(&retry));
    let again = start(&app, "/admin/auth/google/invite", &csrf_cookie(&app), &body).await;
    assert_eq!(
        query(&again.location, "prompt").as_deref(),
        Some("select_account")
    );
    // A forged value starts nothing.
    let body = format!("_csrf={CSRF}&retry=1.99999999999.AAAA");
    let forged = post(&app, "/admin/auth/google/invite", &csrf_cookie(&app), &body).await;
    assert_eq!(forged.0, 400, "{}", forged.2);
}

#[tokio::test]
async fn resume_without_a_setup_shows_the_dead_link_page() {
    let app = google_app().await;
    let reply = get_with(
        &app,
        ADMIN,
        "/admin/invite/resume",
        &[("accept-language", b"vi")],
    )
    .await;
    assert_eq!(reply.0, 404, "{}", reply.2);
    assert!(
        reply.2.contains("Lời mời không còn hiệu lực"),
        "{}",
        reply.2
    );
    let body = format!("_csrf={CSRF}&display_name=A&username=abc&password=x&password_confirm=x");
    let post_reply = post(&app, "/admin/invite/resume", &csrf_cookie(&app), &body).await;
    assert_eq!(post_reply.0, 404, "{}", post_reply.2);
}

#[tokio::test]
async fn settings_links_and_unlinks_google() {
    let mut app = google_app().await;
    let lan = account(&app, "lan", "author").await;
    let cookie = session_of(&app, &lan).await;
    let body = format!("_csrf={CSRF}&current_password={}", urlencoding(PASSWORD));
    let flow = start(&app, "/admin/settings/account/google/link", &cookie, &body).await;
    google_answers(&mut app, &flow, "sub-lan", "lan@gmail.com");
    let with = format!("{cookie}; {}", flow.cookie);
    let reply = callback(&app, &flow.state, &with).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        "/admin/settings/account?saved=google_linked"
    );
    let identity = identities::find_for_user(&app.db.read, lan.id, "google")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(identity.email, "lan@gmail.com");
    let page = get_with(
        &app,
        ADMIN,
        "/admin/settings/account?saved=google_linked",
        &[("cookie", cookie.as_bytes())],
    )
    .await;
    assert!(page.2.contains("lan@gmail.com"), "{}", page.2);

    // A second link (another Google account) is refused.
    let flow = start(&app, "/admin/settings/account/google/link", &cookie, &body).await;
    google_answers(&mut app, &flow, "sub-lan-2", "lan2@gmail.com");
    let with = format!("{cookie}; {}", flow.cookie);
    let reply = callback(&app, &flow.state, &with).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        "/admin/settings/account?error=google_already_linked"
    );
    assert_eq!(
        failed_details(&app).await,
        [(
            Some(lan.id),
            json!({"method": "google", "purpose": "link", "reason": "google_already_linked"})
        )]
    );

    let reply = post(
        &app,
        "/admin/settings/account/google/unlink",
        &cookie,
        &body,
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        "/admin/settings/account?saved=google_unlinked"
    );
    assert!(
        identities::find_for_user(&app.db.read, lan.id, "google")
            .await
            .unwrap()
            .is_none()
    );
    // The own session stays.
    assert_eq!(session_count(&app, lan.id).await, 1);
}

#[tokio::test]
async fn linking_or_unlinking_google_needs_the_current_password() {
    let mut app = google_app().await;
    let lan = account(&app, "lan", "author").await;
    let cookie = session_of(&app, &lan).await;
    for path in [
        "/admin/settings/account/google/link",
        "/admin/settings/account/google/unlink",
    ] {
        let body = format!("_csrf={CSRF}&current_password=wrong");
        let reply = post(&app, path, &cookie, &body).await;
        assert_eq!(reply.0, 422, "{path}: {}", reply.2);
        assert!(set_cookie(&reply.1, "fp_google_flow").is_none(), "{path}");
        assert!(reply.2.contains("google-error"), "{path}: {}", reply.2);
    }
    let failed: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_log WHERE action LIKE 'user.google_%password_failed' ORDER BY id",
    )
    .fetch_all(&app.db.read)
    .await
    .unwrap();
    assert_eq!(
        failed,
        [
            "user.google_link_password_failed",
            "user.google_unlink_password_failed"
        ]
    );

    // With the password the link goes through, and administrators and the
    // account itself are told.
    let body = format!("_csrf={CSRF}&current_password={}", urlencoding(PASSWORD));
    let flow = start(&app, "/admin/settings/account/google/link", &cookie, &body).await;
    google_answers(&mut app, &flow, "sub-lan", "lan@gmail.com");
    let reply = callback(&app, &flow.state, &format!("{cookie}; {}", flow.cookie)).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let notices: Vec<(Option<i64>, String)> = sqlx::query_as(
        "SELECT user_id, params FROM notifications WHERE kind = 'account.google_linked' \
         ORDER BY id",
    )
    .fetch_all(&app.db.read)
    .await
    .unwrap();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(notices[0].0, None);
    assert_eq!(notices[1].0, Some(lan.id));
    let params: serde_json::Value = serde_json::from_str(&notices[0].1).unwrap();
    assert_eq!(params, json!({"email": "lan@gmail.com", "username": "lan"}));
}

#[tokio::test]
async fn linking_a_google_account_of_someone_else_is_refused_and_audited() {
    let mut app = google_app().await;
    let lan = account(&app, "lan", "author").await;
    let minh = account(&app, "minh", "author").await;
    link_google(&app, &minh, "sub-minh", "minh@gmail.com").await;
    let cookie = session_of(&app, &lan).await;
    let flow = start(
        &app,
        "/admin/settings/account/google/link",
        &cookie,
        &format!("_csrf={CSRF}&current_password={}", urlencoding(PASSWORD)),
    )
    .await;
    google_answers(&mut app, &flow, "sub-minh", "minh@gmail.com");
    let reply = callback(&app, &flow.state, &format!("{cookie}; {}", flow.cookie)).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(
        reply.1["location"],
        "/admin/settings/account?error=google_taken"
    );
    assert!(
        identities::find_for_user(&app.db.read, lan.id, "google")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        failed_details(&app).await,
        [(
            Some(lan.id),
            json!({"method": "google", "purpose": "link", "reason": "google_taken"})
        )]
    );
}

#[tokio::test]
async fn a_link_flow_finishes_only_for_the_account_that_started_it() {
    let mut app = google_app().await;
    let lan = account(&app, "lan", "author").await;
    let minh = account(&app, "minh", "author").await;
    let cookie = session_of(&app, &lan).await;
    let flow = start(
        &app,
        "/admin/settings/account/google/link",
        &cookie,
        &format!("_csrf={CSRF}&current_password={}", urlencoding(PASSWORD)),
    )
    .await;
    google_answers(&mut app, &flow, "sub-x", "x@gmail.com");
    // Minh's browser with Lan's flow cookie, then no session at all.
    let other = format!("{}; {}", session_of(&app, &minh).await, flow.cookie);
    let reply = callback(&app, &flow.state, &other).await;
    assert_eq!(reply.0, 400, "{}", reply.2);
    assert!(reply.2.contains(GENERIC));
    for user in [&lan, &minh] {
        assert!(
            identities::find_for_user(&app.db.read, user.id, "google")
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn an_administrator_unlinks_someone_and_signs_them_out() {
    let app = google_app().await;
    let admin = account(&app, "root", "admin").await;
    let lan = account(&app, "lan", "author").await;
    link_google(&app, &lan, "sub-lan", "lan@gmail.com").await;
    session_of(&app, &lan).await;
    let cookie = session_of(&app, &admin).await;
    let reply = post(
        &app,
        &format!("/admin/users/{}/google/unlink", lan.id),
        &cookie,
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    assert_eq!(reply.1["location"], "/admin/users?done=google_unlinked");
    assert!(
        identities::find_for_user(&app.db.read, lan.id, "google")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(session_count(&app, lan.id).await, 0);

    // Not your own account.
    link_google(&app, &admin, "sub-root", "root@gmail.com").await;
    let own = post(
        &app,
        &format!("/admin/users/{}/google/unlink", admin.id),
        &cookie,
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(own.1["location"], "/admin/users?error=google_self");
}

#[tokio::test]
async fn every_post_route_needs_the_csrf_token() {
    let app = google_app().await;
    let (admin, token) = invite(&app).await;
    let lan = account(&app, "lan", "author").await;
    let cookie = session_of(&app, &admin).await;
    for path in [
        "/admin/auth/google".to_string(),
        "/admin/auth/google/invite".to_string(),
        format!("/admin/invite/{token}/google"),
        "/admin/invite/resume".to_string(),
        "/admin/settings/account/google/link".to_string(),
        "/admin/settings/account/google/unlink".to_string(),
        format!("/admin/users/{}/google/unlink", lan.id),
    ] {
        let reply = post(&app, &path, &cookie, "next=%2Fadmin").await;
        assert_eq!(reply.0, 403, "{path}: {}", reply.2);
        assert!(set_cookie(&reply.1, "fp_google_flow").is_none(), "{path}");
    }
}

#[tokio::test]
async fn an_old_invite_without_an_address_starts_nothing() {
    let mut app = google_app().await;
    let admin = account(&app, "root", "admin").await;
    let token = "ab".repeat(32);
    let expires = featherpost::db::timestamp(jiff::Timestamp::now() + accounts::INVITE_TTL);
    featherpost::repo::account_links::insert(
        &app.db.write,
        "invite",
        &featherpost::security::tokens::sha256_hex(&token),
        None,
        Some("Old"),
        Some("author"),
        Some(admin.id),
        &expires,
        None,
    )
    .await
    .unwrap();
    let page = get_with(
        &app,
        ADMIN,
        &format!("/admin/invite/{token}"),
        &[("accept-language", b"vi")],
    )
    .await;
    assert_eq!(page.0, 200, "{}", page.2);
    assert!(page.2.contains("Lời mời này đã cũ"), "{}", page.2);
    assert!(!page.2.contains("Tiếp tục với Google"), "{}", page.2);
    let reply = post_form_from(
        &app,
        ADMIN,
        &format!("/admin/invite/{token}/google"),
        &csrf_cookie(&app),
        &format!("_csrf={CSRF}"),
        &[("origin", ORIGIN.as_bytes()), ("accept-language", b"vi")],
        None,
    )
    .await;
    assert_eq!(reply.0, 422, "{}", reply.2);
    assert!(reply.2.contains("Lời mời này đã cũ"), "{}", reply.2);
    assert!(set_cookie(&reply.1, "fp_google_flow").is_none());

    // A flow that reaches Google anyway (a retry value) is refused after.
    let link_id: i64 = sqlx::query_scalar("SELECT id FROM account_links WHERE kind = 'invite'")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    let retry = featherpost::security::oauth_state::sign_invite_retry(
        &app.state.preview_key,
        link_id,
        jiff::Timestamp::now().as_second() + 600,
    );
    let body = format!("_csrf={CSRF}&retry={}", urlencoding(&retry));
    let flow = start(&app, "/admin/auth/google/invite", &csrf_cookie(&app), &body).await;
    google_answers(&mut app, &flow, "sub-lan", "lan@gmail.com");
    let reply = callback(&app, &flow.state, &flow.cookie).await;
    let reply = follow(&app, &reply).await;
    assert_eq!(reply.0, 403, "{}", reply.2);
    assert!(reply.2.contains("Lời mời này đã cũ"), "{}", reply.2);
    assert_eq!(
        failed_details(&app).await,
        [(
            None,
            json!({"method": "google", "purpose": "invite", "reason": "invite_old"})
        )]
    );
}

/// Google confirmed lan@gmail.com for a fresh invite: the setup cookie
/// (`name=value`) and the invite token.
async fn confirmed_setup(app: &mut TestApp) -> (String, String) {
    let (_, token) = invite(app).await;
    let flow = start_invite(app, &token).await;
    google_answers(app, &flow, "sub-lan", "lan@gmail.com");
    let reply = callback(app, &flow.state, &flow.cookie).await;
    assert_eq!(reply.0, 303, "{}", reply.2);
    let setup = set_cookie(&reply.1, "fp_invite_setup")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    (setup, token)
}

#[tokio::test]
async fn setup_form_mistakes_do_not_lock_the_ip() {
    let mut app = google_app().await;
    let (setup, _) = confirmed_setup(&mut app).await;
    let cookie = format!("{setup}; {}", csrf_cookie(&app));
    let body =
        format!("_csrf={CSRF}&display_name=Lan&username=lan&password=short&password_confirm=short");
    for _ in 0..LOCKING_FAILURES + 2 {
        let reply = post(&app, "/admin/invite/resume", &cookie, &body).await;
        assert_eq!(reply.0, 422, "{}", reply.2);
    }
    let form = get_with(
        &app,
        ADMIN,
        "/admin/invite/resume",
        &[("cookie", setup.as_bytes())],
    )
    .await;
    assert_eq!(form.0, 200, "{}", form.2);
}

#[tokio::test]
async fn an_invite_for_a_google_account_linked_elsewhere_is_refused() {
    let mut app = google_app().await;
    let (_, token) = invite(&app).await;
    let minh = account(&app, "minh", "author").await;
    link_google(&app, &minh, "sub-lan", "lan@gmail.com").await;
    let flow = start_invite(&app, &token).await;
    google_answers(&mut app, &flow, "sub-lan", "lan@gmail.com");
    let reply = callback(&app, &flow.state, &flow.cookie).await;
    assert!(set_cookie(&reply.1, "fp_invite_setup").is_none());
    let reply = follow(&app, &reply).await;
    assert_eq!(reply.0, 403, "{}", reply.2);
    assert!(
        reply
            .2
            .contains("Tài khoản Google này đã dùng cho một tài khoản khác trên blog"),
        "{}",
        reply.2
    );
    assert!(set_cookie(&reply.1, "fp_invite_setup").is_none());
    // Nothing created: the admin and Minh only; the invite is still live.
    assert_eq!(users::count(&app.db.read).await.unwrap(), 2);
    assert_eq!(
        failed_details(&app).await,
        [(
            None,
            json!({"method": "google", "purpose": "invite", "reason": "google_taken"})
        )]
    );
    let page = get(&app, ADMIN, &format!("/admin/invite/{token}")).await;
    assert_eq!(page.0, 200);
}

#[tokio::test]
async fn a_tampered_or_expired_setup_cookie_is_a_dead_link() {
    use featherpost::security::oauth_state::{self, InviteSetup};
    let mut app = google_app().await;
    let (setup, _) = confirmed_setup(&mut app).await;
    let (name, value) = setup.split_once('=').unwrap();
    let (payload, tag) = value.split_once('.').unwrap();
    // A character in the middle of the MAC: the last base64 character may
    // carry only padding bits.
    let mut flipped = tag.to_string();
    let mid = flipped.len() / 2;
    let other = if &flipped[mid..=mid] == "A" { "B" } else { "A" };
    flipped.replace_range(mid..=mid, other);
    let tampered = format!("{name}={payload}.{flipped}");
    let link_id: i64 = sqlx::query_scalar("SELECT id FROM account_links WHERE kind = 'invite'")
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    let expired = InviteSetup {
        link_id,
        subject: "sub-lan".into(),
        email: "lan@gmail.com".into(),
        name: None,
        expires_at: jiff::Timestamp::now().as_second() - 1,
    };
    let expired = format!(
        "fp_invite_setup={}",
        oauth_state::sign_invite_setup(&app.state.preview_key, &expired)
    );
    for cookie in [tampered, expired] {
        let reply = get_with(
            &app,
            ADMIN,
            "/admin/invite/resume",
            &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
        )
        .await;
        assert_eq!(reply.0, 404, "{}", reply.2);
        assert!(
            reply.2.contains("Lời mời không còn hiệu lực"),
            "{}",
            reply.2
        );
    }
}

#[tokio::test]
async fn a_locked_ip_cannot_start_an_invite_or_open_the_setup() {
    let mut app = google_app().await;
    for _ in 1..LOCKING_FAILURES {
        counted_refusal(&app).await;
    }
    // Google confirming an invite wipes none of the IP's failures: one
    // more locks it.
    let (setup, token) = confirmed_setup(&mut app).await;
    counted_refusal(&app).await;
    let start = post(
        &app,
        &format!("/admin/invite/{token}/google"),
        &csrf_cookie(&app),
        &format!("_csrf={CSRF}"),
    )
    .await;
    assert_eq!(start.0, 429, "{}", start.2);
    assert!(set_cookie(&start.1, "fp_google_flow").is_none());
    let resume = get_with(
        &app,
        ADMIN,
        "/admin/invite/resume",
        &[("cookie", setup.as_bytes())],
    )
    .await;
    assert_eq!(resume.0, 429, "{}", resume.2);
}

/// The sign-in page as a browser opens it, in Vietnamese.
async fn login_page(app: &TestApp, host: &str) -> Reply {
    get_with(app, host, "/admin/login", &[("accept-language", b"vi")]).await
}

#[tokio::test]
async fn the_sign_in_page_offers_google_only_when_it_works() {
    let app = google_app().await;
    let page = login_page(&app, ADMIN).await;
    assert_eq!(page.0, 200, "{}", page.2);
    assert!(
        page.2
            .contains("<form method=\"post\" action=\"/admin/auth/google\">"),
        "{}",
        page.2
    );
    assert!(
        page.2.contains("Đăng nhập với Google</button>"),
        "{}",
        page.2
    );
    assert!(page.2.contains("hoặc dùng mật khẩu"), "{}", page.2);
    let google_form = page
        .2
        .split("action=\"/admin/auth/google\"")
        .nth(1)
        .unwrap();
    let google_form = google_form.split("</form>").next().unwrap();
    assert!(google_form.contains("name=\"_csrf\""), "{google_form}");

    // No client: neither the button nor the divider.
    let plain = split_app().await;
    let page = login_page(&plain, ADMIN).await;
    assert!(page.2.contains("action=\"/admin/login\""), "{}", page.2);
    assert!(!page.2.contains("Đăng nhập với Google"), "{}", page.2);
    assert!(!page.2.contains("hoặc dùng mật khẩu"), "{}", page.2);
}

/// The app in `local` mode with a Google client.
async fn local_google_app() -> TestApp {
    app_with(&[
        ("GOOGLE_CLIENT_ID", CLIENT_ID),
        ("GOOGLE_CLIENT_SECRET", "client-secret-value"),
    ])
    .await
}

#[tokio::test]
async fn the_invite_page_explains_when_google_is_not_available() {
    // No client at all.
    let plain = split_app().await;
    let (_, token) = invite(&plain).await;
    let page = get_with(
        &plain,
        ADMIN,
        &format!("/admin/invite/{token}"),
        &[("accept-language", b"vi")],
    )
    .await;
    assert_eq!(page.0, 200, "{}", page.2);
    assert!(
        page.2.contains("Blog này chưa dùng được đăng nhập Google"),
        "{}",
        page.2
    );
    assert!(!page.2.contains("Tiếp tục với Google"), "{}", page.2);

    // Local mode opened on a host that is not loopback: Google needs https.
    let local = local_google_app().await;
    let (_, token) = invite(&local).await;
    let path = format!("/admin/invite/{token}");
    let page = get_with(
        &local,
        "blog.lan:3000",
        &path,
        &[("accept-language", b"vi")],
    )
    .await;
    assert!(page.2.contains("Đăng nhập Google cần https"), "{}", page.2);
    assert!(!page.2.contains("Tiếp tục với Google"), "{}", page.2);
    let page = get_with(
        &local,
        "localhost:3000",
        &path,
        &[("accept-language", b"vi")],
    )
    .await;
    assert!(page.2.contains("Tiếp tục với Google"), "{}", page.2);
}

#[tokio::test]
async fn the_members_hint_names_the_missing_piece() {
    // Local mode opened on a host that is not loopback: the client is set,
    // only https is missing, so the hint must not ask for GOOGLE_CLIENT_ID.
    let local = local_google_app().await;
    let admin = account(&local, "boss", "admin").await;
    let cookie = session_of(&local, &admin).await;
    let page = get_with(
        &local,
        "blog.lan:3000",
        "/admin/users",
        &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
    )
    .await;
    assert_eq!(page.0, 200, "{}", page.2);
    assert!(page.2.contains("Google cần https"), "{}", page.2);
    assert!(!page.2.contains("GOOGLE_CLIENT_ID"), "{}", page.2);

    // No client at all: the hint says Google sign-in is not set up, in plain words.
    let plain = split_app().await;
    let admin = account(&plain, "boss", "admin").await;
    let cookie = session_of(&plain, &admin).await;
    let page = get_with(
        &plain,
        ADMIN,
        "/admin/users",
        &[("cookie", cookie.as_bytes()), ("accept-language", b"vi")],
    )
    .await;
    assert_eq!(page.0, 200, "{}", page.2);
    assert!(
        page.2
            .contains("Cần cấu hình đăng nhập Google để mời thành viên"),
        "{}",
        page.2
    );
    assert!(!page.2.contains("GOOGLE_CLIENT_ID"), "{}", page.2);
}
