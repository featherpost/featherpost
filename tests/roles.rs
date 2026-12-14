//! Every admin and API route, walked as each role: the expected status of
//! each route for an administrator, an editor, an author and a visitor
//! without a session. Objects in the paths (posts, images, imports, people)
//! belong to the administrator, so the ownership checks run too.
//!
//! The table must name every route the admin and API routers register: the
//! routes are read from the router sources, so a new route without a row
//! fails `the_table_covers_every_route`.

mod common;

use std::collections::BTreeSet;
use std::path::Path;

use axum::body::Body;
use axum::http::{Method, Request, header};
use common::*;
use featherpost::repo;
use featherpost::security::permissions::Role;
use featherpost::services::accounts;
use featherpost::services::notifications::{self, Channels, Severity};
use featherpost::services::posts::{self, Draft};
use featherpost::services::senders::{BoxFuture, Senders};
use featherpost::services::users::User;
use http_body_util::BodyExt;
use image::ImageEncoder;
use std::sync::Arc;
use tower::ServiceExt;

const HOST: &str = "localhost";
const BOUNDARY: &str = "XfpRolesBoundary0123456789";

/// Who walks the routes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Who {
    Admin,
    Editor,
    Author,
    Anonymous,
}

/// A file sent in a multipart body.
#[derive(Clone, Copy)]
enum File {
    Png,
    Markdown,
    HtmlZip,
    ThemeZip,
}

/// What a request sends. Forms always carry the CSRF field, JSON the CSRF
/// header, so the answer is about authorization, not CSRF.
#[derive(Clone, Copy)]
enum Payload {
    Nothing,
    Form(&'static str),
    Upload(File),
    Json(&'static str),
}

/// One request: the route as registered (`method`, `route`), the address
/// it is called at (placeholders filled from the fixtures), what it sends
/// and the expected status for admin, editor, author and a visitor.
struct Row {
    method: &'static str,
    route: &'static str,
    url: &'static str,
    send: Payload,
    expect: [u16; 4],
}

const fn row(
    method: &'static str,
    route: &'static str,
    url: &'static str,
    send: Payload,
    expect: [u16; 4],
) -> Row {
    Row {
        method,
        route,
        url,
        send,
        expect,
    }
}

use Payload::{Form, Json, Nothing, Upload};

// Statuses, by name.
const OK: u16 = 200;
const BAD: u16 = 400;
const CREATED: u16 = 201;
const SEE: u16 = 303;
const PERM: u16 = 308;
const NO: u16 = 401;
const GONE: u16 = 404;
const INVALID: u16 = 422;

/// Every route, in the order walked (logout last: it ends the session).
/// Columns: admin, editor, author, visitor. A refusal is always 404.
/// A visitor gets the sign-in redirect on pages and 401 on the API.
#[rustfmt::skip]
const TABLE: &[Row] = &[
    // Public: sign-in, setup, assets, the link pages, the bare slash.
    // `/` is the admin root redirect of split mode; the walk runs in local
    // mode, where `/` is the public home page. The redirect itself is
    // walked by `admin_root_redirects_for_every_role`.
    row("GET", "/", "/", Nothing, [OK, OK, OK, OK]),
    row("GET", "/admin/", "/admin/", Nothing, [PERM, PERM, PERM, PERM]),
    row("GET", "/admin/login", "/admin/login", Nothing, [SEE, SEE, SEE, OK]),
    row("POST", "/admin/login", "/admin/login", Form("username=nobody&password=wrong+password"), [OK, OK, OK, OK]),
    row("GET", "/admin/setup", "/admin/setup", Nothing, [GONE, GONE, GONE, GONE]),
    row("POST", "/admin/setup", "/admin/setup", Form("token=&username=second&display_name=Second&password=a+long+enough+password&password_confirm=a+long+enough+password&site_title=Blog"), [GONE, GONE, GONE, GONE]),
    row("GET", "/admin/assets/{*path}", "/admin/assets/admin.css", Nothing, [OK, OK, OK, OK]),
    row("GET", "/admin/invite/{token}", "/admin/invite/{token}", Nothing, [GONE, GONE, GONE, GONE]),
    row("GET", "/admin/reset/{token}", "/admin/reset/{token}", Nothing, [GONE, GONE, GONE, GONE]),
    row("POST", "/admin/reset/{token}", "/admin/reset/{token}", Form(""), [GONE, GONE, GONE, GONE]),
    // Google sign-in, without a Google client here. The link pages and the
    // callback count failures per IP: the callback's is the fifth, the last
    // one before the lock (no row after them checks it).
    row("GET", "/admin/auth/google", "/admin/auth/google", Nothing, [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/auth/google", "/admin/auth/google", Form("next=%2Fadmin"), [SEE, SEE, SEE, SEE]),
    row("GET", "/admin/auth/google/invite", "/admin/auth/google/invite", Nothing, [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/auth/google/invite", "/admin/auth/google/invite", Form("retry=x"), [BAD, BAD, BAD, BAD]),
    row("POST", "/admin/invite/{token}/google", "/admin/invite/{token}/google", Form(""), [GONE, GONE, GONE, GONE]),
    row("GET", "/admin/invite/resume", "/admin/invite/resume", Nothing, [GONE, GONE, GONE, GONE]),
    row("POST", "/admin/invite/resume", "/admin/invite/resume", Form(""), [GONE, GONE, GONE, GONE]),
    row("GET", "/admin/auth/google/callback", "/admin/auth/google/callback?code=c&state=s", Nothing, [BAD, BAD, BAD, BAD]),
    // Every signed-in user.
    row("GET", "/admin", "/admin", Nothing, [OK, OK, OK, SEE]),
    row("GET", "/admin/more", "/admin/more", Nothing, [OK, OK, OK, SEE]),
    row("ANY", "/admin/{*rest}", "/admin/no-such-page", Nothing, [GONE, GONE, GONE, SEE]),
    row("GET", "/admin/notifications", "/admin/notifications", Nothing, [OK, OK, OK, SEE]),
    row("POST", "/admin/notifications/{id}/read", "/admin/notifications/{notice}/read", Form(""), [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/notifications/read-all", "/admin/notifications/read-all", Form(""), [SEE, SEE, SEE, SEE]),
    row("GET", "/admin/settings", "/admin/settings", Nothing, [OK, OK, OK, SEE]),
    row("GET", "/admin/settings/{section}", "/admin/settings/account", Nothing, [OK, OK, OK, SEE]),
    row("GET", "/admin/settings/username", "/admin/settings/username", Nothing, [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/settings/username", "/admin/settings/username", Form("username="), [INVALID, INVALID, INVALID, SEE]),
    row("GET", "/admin/settings/password", "/admin/settings/password", Nothing, [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/settings/password", "/admin/settings/password", Form("current=wrong"), [INVALID, INVALID, INVALID, SEE]),
    row("GET", "/admin/settings/sessions", "/admin/settings/sessions", Nothing, [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/settings/sessions", "/admin/settings/sessions", Form(""), [SEE, SEE, SEE, SEE]),
    row("GET", "/admin/settings/preferences", "/admin/settings/preferences", Nothing, [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/settings/preferences", "/admin/settings/preferences", Form("locale=en&color_mode=system"), [SEE, SEE, SEE, SEE]),
    row("GET", "/admin/settings/account/google/link", "/admin/settings/account/google/link", Nothing, [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/settings/account/google/link", "/admin/settings/account/google/link", Form("current_password=wrong"), [INVALID, INVALID, INVALID, SEE]),
    row("GET", "/admin/settings/account/google/unlink", "/admin/settings/account/google/unlink", Nothing, [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/settings/account/google/unlink", "/admin/settings/account/google/unlink", Form("current_password=wrong"), [INVALID, INVALID, INVALID, SEE]),
    // Posts: the administrator's, so an author meets the ownership check.
    row("GET", "/admin/posts", "/admin/posts", Nothing, [OK, OK, OK, SEE]),
    row("POST", "/admin/posts", "/admin/posts", Form("title=New&content_json=&action=save"), [SEE, SEE, SEE, SEE]),
    row("GET", "/admin/posts/new", "/admin/posts/new", Nothing, [OK, OK, OK, SEE]),
    row("GET", "/admin/posts/{id}/edit", "/admin/posts/{post}/edit", Nothing, [OK, OK, GONE, SEE]),
    row("POST", "/admin/posts/{id}", "/admin/posts/{post}", Form("title=Edited&content_json=%7B%22type%22%3A%22doc%22%2C%22content%22%3A%5B%5D%7D&action=save"), [SEE, SEE, GONE, SEE]),
    row("POST", "/admin/posts/{id}/cover", "/admin/posts/{post}/cover", Form("media_id="), [SEE, SEE, GONE, SEE]),
    row("GET", "/admin/posts/{id}/revisions", "/admin/posts/{post}/revisions", Nothing, [OK, OK, GONE, SEE]),
    row("POST", "/admin/posts/{id}/revisions/{revision_id}/restore", "/admin/posts/{post}/revisions/{revision}/restore", Form(""), [SEE, SEE, GONE, SEE]),
    row("POST", "/admin/posts/{id}/preview", "/admin/posts/{post}/preview", Form(""), [SEE, SEE, GONE, SEE]),
    row("POST", "/admin/posts/{id}/trash", "/admin/posts/{trash_me}/trash", Form(""), [SEE, SEE, GONE, SEE]),
    row("POST", "/admin/posts/{id}/restore", "/admin/posts/{trashed}/restore", Form(""), [SEE, SEE, GONE, SEE]),
    row("GET", "/admin/posts/{id}/purge", "/admin/posts/{purge_me}/purge", Nothing, [OK, OK, GONE, SEE]),
    row("POST", "/admin/posts/{id}/purge", "/admin/posts/{purge_me}/purge", Form(""), [SEE, SEE, GONE, SEE]),
    // HTML posts: administrators and editors.
    row("GET", "/admin/posts/html/new", "/admin/posts/html/new", Nothing, [OK, OK, GONE, SEE]),
    row("POST", "/admin/posts/html/new", "/admin/posts/html/new", Upload(File::HtmlZip), [SEE, SEE, GONE, SEE]),
    row("GET", "/admin/posts/{id}/html", "/admin/posts/{html}/html", Nothing, [OK, OK, GONE, SEE]),
    row("POST", "/admin/posts/{id}/html", "/admin/posts/{html}/html", Form("title=Map&slug=map&summary=&tags=&display_mode=embedded&action=save"), [SEE, SEE, GONE, SEE]),
    row("POST", "/admin/posts/{id}/html/versions", "/admin/posts/{html}/html/versions", Upload(File::HtmlZip), [SEE, SEE, GONE, SEE]),
    row("POST", "/admin/posts/{id}/html/versions/{version}/current", "/admin/posts/{html}/html/versions/1/current", Form(""), [SEE, SEE, GONE, SEE]),
    // Import: Markdown for everybody; the administrator's import is theirs.
    row("GET", "/admin/import", "/admin/import", Nothing, [OK, OK, OK, SEE]),
    row("GET", "/admin/import/{id}", "/admin/import/{import}", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/import/{id}/entry", "/admin/import/{import}/entry", Form("entry=post.md"), [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/import/{id}/files", "/admin/import/{import}/files", Upload(File::Png), [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/import/{id}/confirm", "/admin/import/{import}/confirm", Form(""), [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/import/{id}/cancel", "/admin/import/{import_cancel}/cancel", Form(""), [SEE, GONE, GONE, SEE]),
    // After the rows above: a new import can retire the oldest open one.
    row("POST", "/admin/import", "/admin/import", Upload(File::Markdown), [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/import", "/admin/import", Upload(File::HtmlZip), [SEE, SEE, INVALID, SEE]),
    // Images: everybody uploads and sees all; only own ones change for an author.
    row("GET", "/admin/media", "/admin/media", Nothing, [OK, OK, OK, SEE]),
    row("POST", "/admin/media", "/admin/media", Upload(File::Png), [SEE, SEE, SEE, SEE]),
    row("POST", "/admin/media/{id}", "/admin/media/{media}", Form("alt=A+cup"), [SEE, SEE, GONE, SEE]),
    row("GET", "/admin/media/{id}/delete", "/admin/media/{media_del}/delete", Nothing, [OK, OK, GONE, SEE]),
    row("POST", "/admin/media/{id}/delete", "/admin/media/{media_del}/delete", Form(""), [SEE, SEE, GONE, SEE]),
    // The JSON API.
    row("POST", "/api/v1/posts", "/api/v1/posts", Json("{}"), [CREATED, CREATED, CREATED, NO]),
    row("POST", "/api/v1/posts/{id}/autosave", "/api/v1/posts/{post}/autosave", Json(r#"{"title":"Auto","content_json":{"type":"doc","content":[]}}"#), [OK, OK, GONE, NO]),
    row("GET", "/api/v1/media", "/api/v1/media", Nothing, [OK, OK, OK, NO]),
    row("POST", "/api/v1/media", "/api/v1/media", Upload(File::Png), [CREATED, CREATED, CREATED, NO]),
    row("PATCH", "/api/v1/media/{id}", "/api/v1/media/{media}", Json(r#"{"alt":"A cup"}"#), [OK, OK, GONE, NO]),
    // Blog and themes: administrators only.
    row("GET", "/admin/blog", "/admin/blog", Nothing, [OK, GONE, GONE, SEE]),
    row("GET", "/admin/blog/{section}", "/admin/blog/info", Nothing, [OK, GONE, GONE, SEE]),
    row("GET", "/admin/blog/fonts", "/admin/blog/fonts", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/blog/fonts", "/admin/blog/fonts", Form(""), [INVALID, GONE, GONE, SEE]),
    row("GET", "/admin/settings/site", "/admin/settings/site", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/site", "/admin/settings/site", Form("title=Blog&description=&locale=vi"), [INVALID, GONE, GONE, SEE]),
    row("GET", "/admin/settings/logo", "/admin/settings/logo", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/logo", "/admin/settings/logo", Upload(File::Png), [INVALID, GONE, GONE, SEE]),
    row("GET", "/admin/settings/logo/remove", "/admin/settings/logo/remove", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/logo/remove", "/admin/settings/logo/remove", Form(""), [SEE, GONE, GONE, SEE]),
    row("GET", "/admin/settings/icon", "/admin/settings/icon", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/icon", "/admin/settings/icon", Upload(File::Png), [INVALID, GONE, GONE, SEE]),
    row("GET", "/admin/settings/icon/remove", "/admin/settings/icon/remove", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/icon/remove", "/admin/settings/icon/remove", Form(""), [SEE, GONE, GONE, SEE]),
    row("GET", "/admin/settings/cover", "/admin/settings/cover", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/cover", "/admin/settings/cover", Upload(File::Png), [INVALID, GONE, GONE, SEE]),
    row("GET", "/admin/settings/cover/remove", "/admin/settings/cover/remove", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/cover/remove", "/admin/settings/cover/remove", Form(""), [SEE, GONE, GONE, SEE]),
    row("GET", "/admin/settings/cover/position", "/admin/settings/cover/position", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/cover/position", "/admin/settings/cover/position", Form("position=top"), [SEE, GONE, GONE, SEE]),
    row("GET", "/admin/themes", "/admin/themes", Nothing, [SEE, GONE, GONE, SEE]),
    row("GET", "/admin/themes/upload", "/admin/themes/upload", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/themes/upload", "/admin/themes/upload", Upload(File::ThemeZip), [INVALID, GONE, GONE, SEE]),
    row("GET", "/admin/themes/options", "/admin/themes/options", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/themes/options", "/admin/themes/options", Form(""), [INVALID, GONE, GONE, SEE]),
    row("GET", "/admin/themes/{key}/screenshot.png", "/admin/themes/paper@1.0.0/screenshot.png", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/themes/{key}/preview", "/admin/themes/paper@1.0.0/preview", Form(""), [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/themes/{key}/activate", "/admin/themes/paper@1.0.0/activate", Form(""), [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/themes/{key}/delete", "/admin/themes/default/delete", Form(""), [INVALID, GONE, GONE, SEE]),
    // Storage, backups, export and the admin settings sections.
    row("GET", "/admin/storage", "/admin/storage", Nothing, [OK, GONE, GONE, SEE]),
    row("GET", "/admin/storage/run", "/admin/storage/run", Nothing, [OK, GONE, GONE, SEE]),
    row("GET", "/admin/storage/backups", "/admin/storage/backups", Nothing, [OK, GONE, GONE, SEE]),
    row("GET", "/admin/storage/{tool}", "/admin/storage/orphans", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/storage/{tool}", "/admin/storage/orphans", Form(""), [INVALID, GONE, GONE, SEE]),
    row("GET", "/admin/export", "/admin/export", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/export", "/admin/export", Form(""), [INVALID, GONE, GONE, SEE]),
    row("GET", "/admin/backup/run", "/admin/backup/run", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/backup/run", "/admin/backup/run", Form(""), [SEE, GONE, GONE, SEE]),
    row("GET", "/admin/settings/backup", "/admin/settings/backup", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/settings/backup", "/admin/settings/backup", Form(""), [INVALID, GONE, GONE, SEE]),
    row("GET", "/admin/settings/backup/drive/connect", "/admin/settings/backup/drive/connect", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/backup/drive/connect", "/admin/settings/backup/drive/connect", Form(""), [SEE, GONE, GONE, SEE]),
    row("GET", "/admin/settings/backup/drive/callback", "/admin/settings/backup/drive/callback", Nothing, [SEE, GONE, GONE, SEE]),
    row("GET", "/admin/settings/backup/drive/disconnect", "/admin/settings/backup/drive/disconnect", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/backup/drive/disconnect", "/admin/settings/backup/drive/disconnect", Form(""), [SEE, GONE, GONE, SEE]),
    row("GET", "/admin/settings/alerts", "/admin/settings/alerts", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/settings/alerts", "/admin/settings/alerts", Form(""), [SEE, GONE, GONE, SEE]),
    row("GET", "/admin/settings/alerts/test", "/admin/settings/alerts/test", Nothing, [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/settings/alerts/test", "/admin/settings/alerts/test", Form("channel=email"), [OK, GONE, GONE, SEE]),
    row("GET", "/admin/settings/system", "/admin/settings/system", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/settings/system", "/admin/settings/system", Form(""), [SEE, GONE, GONE, SEE]),
    // Thành viên: administrators only.
    row("GET", "/admin/users", "/admin/users", Nothing, [OK, GONE, GONE, SEE]),
    row("GET", "/admin/users/invite", "/admin/users/invite", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/users/invite", "/admin/users/invite", Form("email=new%40gmail.com&role=author"), [OK, GONE, GONE, SEE]),
    row("POST", "/admin/users/invites/{id}/renew", "/admin/users/invites/{invite}/renew", Form(""), [OK, GONE, GONE, SEE]),
    row("POST", "/admin/users/invites/{id}/revoke", "/admin/users/invites/{invite2}/revoke", Form(""), [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/users/invites/{id}/email", "/admin/users/invites/{invite3}/email", Form("token={invite3_token}&to=a%40example.com"), [OK, GONE, GONE, SEE]),
    row("GET", "/admin/users/{id}", "/admin/users/{user}", Nothing, [OK, GONE, GONE, SEE]),
    row("POST", "/admin/users/{id}/role", "/admin/users/{user}/role", Form("role=editor&confirm=1"), [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/users/{id}/sessions", "/admin/users/{user}/sessions", Form(""), [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/users/{id}/reset-link/email", "/admin/users/{user}/reset-link/email", Form("token={reset_token}&to=a%40example.com"), [OK, GONE, GONE, SEE]),
    row("POST", "/admin/users/{id}/reset-link", "/admin/users/{user}/reset-link", Form(""), [OK, GONE, GONE, SEE]),
    row("POST", "/admin/users/{id}/lock", "/admin/users/{user}/lock", Form(""), [SEE, GONE, GONE, SEE]),
    row("POST", "/admin/users/{id}/unlock", "/admin/users/{user}/unlock", Form(""), [SEE, GONE, GONE, SEE]),
    // The person has no Google link: nothing to remove.
    row("POST", "/admin/users/{id}/google/unlink", "/admin/users/{user}/google/unlink", Form(""), [GONE, GONE, GONE, SEE]),
    // Last: it ends the session.
    row("POST", "/admin/logout", "/admin/logout", Form(""), [SEE, SEE, SEE, SEE]),
];

// ---------------------------------------------------------------------------
// The registered routes, read from the router sources.

/// Files that only put other routers together (`merge`, `nest`): they
/// build a router but register no route themselves.
const COMPOSE_ONLY: [&str; 2] = ["web/api/mod.rs", "web/api/v1/mod.rs"];

/// Every `(METHOD, path)` the admin and API routers register, read from
/// their sources (test modules left out). `ANY` for `any(...)`.
fn registered_routes() -> BTreeSet<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let all: Vec<String> = files
        .iter()
        .map(|f| std::fs::read_to_string(f).unwrap())
        .collect();
    let mut routes = BTreeSet::new();
    for (dir, prefix) in [("web/admin", ""), ("web/api", "/api/v1")] {
        let mut mine = Vec::new();
        rust_files(&src.join(dir), &mut mine);
        for file in mine {
            let text = std::fs::read_to_string(&file).unwrap();
            let text = without_tests_and_comments(&text);
            let calls = route_calls(&text);
            let name = file
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            // A route the reader cannot see would have no row and no check.
            assert!(
                !text.contains(".route_service("),
                "{name}: `.route_service(` is not read by this test"
            );
            if COMPOSE_ONLY.contains(&name.as_str()) {
                assert!(
                    calls.is_empty(),
                    "{name} registers routes now: add it back to the scan"
                );
            } else if text.contains("Router::new") {
                assert!(
                    !calls.is_empty(),
                    "{name} builds a router but no route was read"
                );
            }
            for (path, methods) in calls {
                let path = resolve(&path, &all);
                // `api/mod.rs` only nests `v1`; its paths are relative.
                let full = if prefix.is_empty() || path.starts_with("/api/") {
                    path
                } else {
                    format!("{prefix}{path}")
                };
                assert!(!methods.is_empty(), "no method found for {full}");
                for m in methods {
                    routes.insert((m, full.clone()));
                }
            }
        }
    }
    routes
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The source before its `#[cfg(test)] mod` (a lone `#[cfg(test)]` on an
/// item is kept), without comment lines.
fn without_tests_and_comments(text: &str) -> String {
    let text = text.split("#[cfg(test)]\nmod ").next().unwrap();
    text.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The arguments of every `.route(` call: the path expression and the
/// methods of the method router (`get(..).post(..)`).
fn route_calls(text: &str) -> Vec<(String, Vec<String>)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(".route(") {
        let start = from + at + ".route(".len();
        let args = top_level_args(bytes, start);
        from = start;
        let [path, method_router] = args.as_slice() else {
            panic!("unexpected .route( call near {}", &text[start..start + 60]);
        };
        out.push((path.trim().to_string(), methods(method_router)));
    }
    out
}

/// The comma-separated arguments of the call whose `(` ends before `start`.
fn top_level_args(bytes: &[u8], start: usize) -> Vec<String> {
    let mut depth = 0i32;
    let mut args = Vec::new();
    let mut current = String::new();
    let mut i = start;
    while i < bytes.len() {
        let c = bytes[i] as char;
        match c {
            '"' => {
                let end = string_end(bytes, i);
                current.push_str(std::str::from_utf8(&bytes[i..=end]).unwrap());
                i = end + 1;
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => {
                if !current.trim().is_empty() {
                    args.push(current);
                }
                return args;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                args.push(std::mem::take(&mut current));
                i += 1;
                continue;
            }
            _ => {}
        }
        current.push(c);
        i += 1;
    }
    panic!("unterminated call");
}

/// The index of the `"` closing the string literal opened at `open`.
fn string_end(bytes: &[u8], open: usize) -> usize {
    let mut i = open + 1;
    while bytes[i] != b'"' {
        if bytes[i] == b'\\' {
            i += 1;
        }
        i += 1;
    }
    i
}

/// The HTTP methods named at the top level of a method router expression.
fn methods(expr: &str) -> Vec<String> {
    const NAMES: [&str; 8] = [
        "get", "post", "put", "patch", "delete", "head", "options", "any",
    ];
    let bytes = expr.as_bytes();
    let mut depth = 0;
    let mut ident = String::new();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '"' {
            i = string_end(bytes, i) + 1;
            ident.clear();
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            ident.push(c);
        } else {
            if c == '(' {
                if depth == 0 && NAMES.contains(&ident.as_str()) {
                    found.push(ident.to_uppercase());
                }
                depth += 1;
            } else if c == ')' {
                depth -= 1;
            } else if c == '{' || c == '[' {
                depth += 1;
            } else if c == '}' || c == ']' {
                depth -= 1;
            }
            ident.clear();
        }
        i += 1;
    }
    found
}

/// A path literal's value, or the value of the `&str` constant it names.
fn resolve(expr: &str, sources: &[String]) -> String {
    if let Some(lit) = expr.strip_prefix('"') {
        return lit.strip_suffix('"').unwrap().to_string();
    }
    let name = expr.rsplit("::").next().unwrap();
    let marker = format!("const {name}: &str = \"");
    for text in sources {
        if let Some(at) = text.find(&marker) {
            let rest = &text[at + marker.len()..];
            return rest[..rest.find('"').unwrap()].to_string();
        }
    }
    panic!("cannot resolve the route path {expr}");
}

#[test]
fn the_table_covers_every_route() {
    let registered = registered_routes();
    // Sanity: the reader found the routers.
    assert!(registered.len() > 80, "{registered:?}");
    assert!(registered.contains(&("PATCH".into(), "/api/v1/media/{id}".into())));
    assert!(registered.contains(&("GET".into(), "/admin/settings/backup/drive/callback".into())));
    let table: BTreeSet<(String, String)> = TABLE
        .iter()
        .map(|r| (r.method.to_string(), r.route.to_string()))
        .collect();
    let missing: Vec<_> = registered.difference(&table).collect();
    assert!(
        missing.is_empty(),
        "routes without a row in tests/roles.rs: {missing:?}"
    );
    let stale: Vec<_> = table.difference(&registered).collect();
    assert!(
        stale.is_empty(),
        "rows for routes that do not exist: {stale:?}"
    );
}

// ---------------------------------------------------------------------------
// The walk.

/// The administrator's objects the paths point at.
struct Fixtures {
    values: Vec<(&'static str, String)>,
}

impl Fixtures {
    fn fill(&self, url: &str) -> String {
        let mut url = url.to_string();
        for (name, value) in &self.values {
            url = url.replace(&format!("{{{name}}}"), value);
        }
        assert!(!url.contains('{'), "unfilled placeholder in {url}");
        url
    }
}

async fn admin_user(app: &TestApp) -> User {
    repo::users::find_by_username(&app.db.read, USERNAME)
        .await
        .unwrap()
        .unwrap()
}

/// A real PNG whose pixels depend on `seed` (each upload a new image).
fn png(seed: u16) -> Vec<u8> {
    let [high, low] = seed.to_be_bytes();
    let img = image::RgbImage::from_fn(8, 8, |x, y| image::Rgb([(x * 8 + y) as u8, high, low]));
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(img.as_raw(), 8, 8, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
}

fn html_zip() -> Vec<u8> {
    zip_of(&[(
        "index.html".to_string(),
        b"<html><head><title>Map</title></head><body><p>Map</p></body></html>".to_vec(),
    )])
}

/// The file name and bytes of an upload; `seed` keeps images distinct.
fn file(kind: File, seed: u16) -> (&'static str, Vec<u8>) {
    match kind {
        File::Png => ("cup.png", png(seed)),
        File::Markdown => ("post.md", b"# Imported\n\nBody.\n".to_vec()),
        File::HtmlZip => ("map.zip", html_zip()),
        File::ThemeZip => {
            let mut files = theme_files("paper", "1.0.0");
            files.push(("assets/screenshot.png".to_string(), png(seed)));
            ("paper.zip", zip_of(&files))
        }
    }
}

fn multipart(name: &str, bytes: &[u8], csrf: bool) -> Vec<u8> {
    let mut body = Vec::new();
    if csrf {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n{CSRF}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

/// Send one request as `cookie`; returns the status and the `Location`.
async fn call(
    app: &TestApp,
    method: &str,
    url: &str,
    cookie: &str,
    send: Payload,
    seed: u16,
    fill: &dyn Fn(&str) -> String,
) -> (u16, String) {
    let method = match method {
        "ANY" => Method::GET,
        m => Method::from_bytes(m.as_bytes()).unwrap(),
    };
    let api = url.starts_with("/api/");
    let mut req = Request::builder()
        .method(method)
        .uri(url)
        .header(header::HOST, HOST)
        .header(header::ORIGIN, format!("https://{HOST}"))
        .header(header::COOKIE, cookie);
    let body = match send {
        Nothing => Vec::new(),
        Form(fields) => {
            req = req.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            let fields = fill(fields);
            if fields.is_empty() {
                format!("_csrf={CSRF}").into_bytes()
            } else {
                format!("_csrf={CSRF}&{fields}").into_bytes()
            }
        }
        Upload(kind) => {
            req = req.header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={BOUNDARY}"),
            );
            let (name, bytes) = file(kind, seed);
            multipart(name, &bytes, !api)
        }
        Json(json) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            json.as_bytes().to_vec()
        }
    };
    if api {
        req = req.header("x-csrf-token", CSRF);
    }
    let res = app
        .router
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let location = res
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let _ = res.into_body().collect().await.unwrap();
    (status, location)
}

/// A `fill` that changes nothing.
fn as_is(text: &str) -> String {
    text.to_string()
}

/// Senders that report both channels configured and send nothing.
struct QuietSenders;

impl Senders for QuietSenders {
    fn email_configured(&self) -> bool {
        true
    }
    fn telegram_configured(&self) -> bool {
        true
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
    fn latest_release(
        &self,
    ) -> BoxFuture<'_, Result<featherpost::services::updates::Release, String>> {
        Box::pin(async { Err("not in this test".to_string()) })
    }
}

/// A draft of `user` with a title and a paragraph.
async fn draft(app: &TestApp, user: &User, title: &str) -> i64 {
    let content = serde_json::json!({"type": "doc", "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": "body"}]}
    ]})
    .to_string();
    posts::create_with(
        &app.db,
        user,
        &Draft {
            title,
            summary: "",
            slug: None,
            content_json: &content,
            tags: &[],
            cover_media_id: None,
        },
    )
    .await
    .unwrap()
}

/// The id at the end of a redirect such as `/admin/media?id=7` or
/// `/admin/posts/7/html?saved=created`, or the 32-hex import id.
fn id_in(location: &str, prefix: &str) -> String {
    let rest = location
        .strip_prefix(prefix)
        .unwrap_or_else(|| panic!("unexpected location {location}"));
    rest.chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect()
}

/// The administrator's objects, made through the services and the admin
/// routes as the administrator (`admin_cookie`).
async fn fixtures(app: &TestApp, admin_cookie: &str) -> Fixtures {
    let admin = admin_user(app).await;
    let post = draft(app, &admin, "Admin post").await;
    // A second revision, so the first can be restored.
    let content = r#"{"type":"doc","content":[{"type":"paragraph"}]}"#;
    let d = Draft {
        title: "Admin post v2",
        summary: "",
        slug: None,
        content_json: content,
        tags: &[],
        cover_media_id: None,
    };
    posts::save(&app.db, &admin, post, &d).await.unwrap();
    let revisions = posts::revisions(&app.db, &admin, post).await.unwrap();
    let revision = revisions.last().unwrap().id;
    let trash_me = draft(app, &admin, "Trash me").await;
    let trashed = draft(app, &admin, "Trashed").await;
    posts::trash(&app.db, &admin, trashed).await.unwrap();
    let purge_me = draft(app, &admin, "Purge me").await;
    posts::trash(&app.db, &admin, purge_me).await.unwrap();

    let (status, loc) = call(
        app,
        "POST",
        "/admin/posts/html/new",
        admin_cookie,
        Upload(File::HtmlZip),
        0,
        &as_is,
    )
    .await;
    assert_eq!(status, 303, "html post: {loc}");
    let html = id_in(&loc, "/admin/posts/");

    let mut media = Vec::new();
    // Above any row index, so no row uploads the same image.
    for seed in [60_000, 60_001] {
        let (status, loc) = call(
            app,
            "POST",
            "/admin/media",
            admin_cookie,
            Upload(File::Png),
            seed,
            &as_is,
        )
        .await;
        assert_eq!(status, 303, "media: {loc}");
        media.push(id_in(&loc, "/admin/media?id="));
    }

    let mut imports = Vec::new();
    for _ in 0..2 {
        let (status, loc) = call(
            app,
            "POST",
            "/admin/import",
            admin_cookie,
            Upload(File::Markdown),
            0,
            &as_is,
        )
        .await;
        assert_eq!(status, 303, "import: {loc}");
        imports.push(id_in(&loc, "/admin/import/"));
    }

    // Someone else: the members routes act on them.
    let hash = featherpost::security::passwords::hash(PASSWORD.to_string())
        .await
        .unwrap();
    repo::users::insert_with_role(&app.db.write, "target", "Target", &hash, "author")
        .await
        .unwrap();
    let target = repo::users::find_by_username(&app.db.read, "target")
        .await
        .unwrap()
        .unwrap();
    let now = jiff::Timestamp::now();
    let mut invites = Vec::new();
    for email in ["lan@gmail.com", "minh@gmail.com", "hoa@gmail.com"] {
        invites.push(
            accounts::invite(&app.db, &admin, email, Role::Author, now)
                .await
                .unwrap(),
        );
    }
    let reset = accounts::create_reset_link(&app.db, &admin, target.id, now)
        .await
        .unwrap();

    let mut tx = app.db.write.begin().await.unwrap();
    let notice = notifications::raise(
        &mut tx,
        "disk.level",
        Severity::Warning,
        &serde_json::json!({"level": "warning", "percent": 85}),
        None,
        false,
        &Channels::default(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    Fixtures {
        values: vec![
            ("post", post.to_string()),
            ("revision", revision.to_string()),
            ("trash_me", trash_me.to_string()),
            ("trashed", trashed.to_string()),
            ("purge_me", purge_me.to_string()),
            ("html", html),
            ("media", media[0].clone()),
            ("media_del", media[1].clone()),
            ("import", imports[0].clone()),
            ("import_cancel", imports[1].clone()),
            ("user", target.id.to_string()),
            ("invite", invites[0].id.to_string()),
            ("invite2", invites[1].id.to_string()),
            ("invite3_token", invites[2].token.clone()),
            ("invite3", invites[2].id.to_string()),
            ("reset_token", reset.token.clone()),
            ("notice", notice.to_string()),
            ("token", "ab".repeat(32)),
        ],
    }
}

/// Walk every row as `who`; every mismatch is listed in the failure.
async fn walk(who: Who) {
    // A Google client, so the invite rows can make invites (they are
    // accepted only with Google).
    let mut app = app_with(&[
        ("GOOGLE_CLIENT_ID", "cid.apps.googleusercontent.com"),
        ("GOOGLE_CLIENT_SECRET", "client-secret-value"),
    ])
    .await;
    // Email and Telegram "configured", without the network.
    app.state.senders = Arc::new(QuietSenders);
    app.router = featherpost::app::router(app.state.clone());
    let admin_cookie = signed_in(&app).await;
    // The theme the theme rows act on.
    let (status, loc) = call(
        &app,
        "POST",
        "/admin/themes/upload",
        &admin_cookie,
        Upload(File::ThemeZip),
        0,
        &as_is,
    )
    .await;
    assert_eq!(status, 303, "theme upload: {loc}");
    let fx = fixtures(&app, &admin_cookie).await;
    let (cookie, column) = match who {
        Who::Admin => (admin_cookie.clone(), 0),
        Who::Editor => (signed_in_as(&app, "editor").await, 1),
        Who::Author => (signed_in_as(&app, "author").await, 2),
        Who::Anonymous => (format!("{}={CSRF}", csrf_name(&app)), 3),
    };
    let mut wrong = Vec::new();
    for (i, row) in TABLE.iter().enumerate() {
        let url = fx.fill(row.url);
        let fill = |text: &str| fx.fill(text);
        let (status, location) = call(
            &app,
            row.method,
            &url,
            &cookie,
            row.send,
            u16::try_from(i).unwrap(),
            &fill,
        )
        .await;
        let expected = row.expect[column];
        if status != expected {
            wrong.push(format!(
                "{} {url}: expected {expected}, got {status} {location}",
                row.method
            ));
        }
    }
    // The system notice the walk tried to mark read is not theirs to read.
    let read: Option<String> = sqlx::query_scalar("SELECT read_at FROM notifications WHERE id = ?")
        .bind(fx.fill("{notice}").parse::<i64>().unwrap())
        .fetch_one(&app.db.read)
        .await
        .unwrap();
    if matches!(who, Who::Editor | Who::Author | Who::Anonymous) {
        assert_eq!(read, None, "{who:?} marked a system notice read");
    } else {
        assert!(read.is_some());
    }
    assert!(
        wrong.is_empty(),
        "{who:?}, {} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[tokio::test]
async fn admin_walks_every_route() {
    walk(Who::Admin).await;
}

#[tokio::test]
async fn editor_walks_every_route() {
    walk(Who::Editor).await;
}

#[tokio::test]
async fn author_walks_every_route() {
    walk(Who::Author).await;
}

#[tokio::test]
async fn visitor_walks_every_route() {
    walk(Who::Anonymous).await;
}

/// In split mode `/` on the admin host sends everyone to the dashboard
/// (which then asks a visitor to sign in): the route the `GET /` row names.
#[tokio::test]
async fn admin_root_redirects_for_every_role() {
    let app = split_app().await;
    let admin = signed_in(&app).await;
    let editor = signed_in_as(&app, "editor").await;
    let author = signed_in_as(&app, "author").await;
    for cookie in [admin, editor, author, String::new()] {
        let headers: Vec<(&str, &[u8])> = if cookie.is_empty() {
            Vec::new()
        } else {
            vec![("cookie", cookie.as_bytes())]
        };
        let (status, headers, _) = get_with(&app, "admin.example.com", "/", &headers).await;
        assert_eq!(status.as_u16(), SEE, "{cookie}");
        assert_eq!(headers["location"], "/admin", "{cookie}");
    }
}
