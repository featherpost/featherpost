//! The files of HTML posts, served from the pages origin (docs/security.md §1):
//! the pages host in `split` mode, `/p/` on the one host in `single` and
//! `local` mode.
//!
//! - `GET {base}/{post_id}/v{n}/{*path}`: the current version of a
//!   published post that is not in the trash, cached for a year
//!   (versions never change); anything else is a plain `404`.
//! - `GET {base}/t/{token}/{*path}`: any version of a post that is not in
//!   the trash, behind a signed page preview token (`no-store`).
//! - `GET {base}/_featherpost/resize.js`: the script added to every served
//!   `.html` / `.htm` page; it reports the page height to the embedding page.
//!
//! An empty path is the version's entry file, a path ending in `/` that
//! folder's `index.html`. Every response, `404`s and `405`s included,
//! carries the isolation headers: in `split` mode a policy that lets only
//! the public host frame the page, otherwise the CSP sandbox, which gives
//! the page an opaque origin; plus `Referrer-Policy: no-referrer` and
//! `nosniff`. In `split` mode the pages host serves nothing else
//! (`/healthz` answers on every host).

use std::io;
use std::path::{Component, Path as FsPath, PathBuf};

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::config::{Config, DeployMode};
use crate::error::AppError;
use crate::security::preview;
use crate::services::{self, ServiceError, html_posts};
use crate::web::files::FileBody;

/// The resize script, embedded in the binary.
const RESIZE_JS: &str = include_str!("../../assets/pages/resize.js");

/// The path of the resize script below the pages base.
const RESIZE_PATH: &str = "/_featherpost/resize.js";

/// The sandbox every pages response gets, in every mode.
const SANDBOX: &str = "sandbox allow-scripts allow-popups allow-forms";

/// The policy of every pages response in `single` and `local` mode (from
/// the theme library).
pub(crate) use fp_theme::csp::SANDBOX_CSP;

/// A version's files never change (a new upload is a new `v{n}`), but the
/// post can be unpublished, trashed or purged, or roll back to another
/// version: browsers and CDNs keep a file at most 5 minutes after that.
const PUBLISHED: &str = "public, max-age=300";

/// The path prefix of the pages routes: none on the pages host (`split`),
/// `/p` on the one host otherwise.
pub const fn base_path(mode: DeployMode) -> &'static str {
    match mode {
        DeployMode::Split => "",
        DeployMode::Single | DeployMode::Local => "/p",
    }
}

/// Where page URLs start: `https://{PAGES_HOST}` in `split` mode, `/p`
/// otherwise.
fn origin(cfg: &Config) -> String {
    match (cfg.mode, cfg.pages_host.as_deref()) {
        (DeployMode::Split, Some(host)) => format!("https://{host}"),
        (mode, _) => base_path(mode).to_string(),
    }
}

/// The public URL of file `entry` of version `version` of post `post_id`:
/// `https://{PAGES_HOST}/{post_id}/v{version}/{entry}` in `split` mode,
/// `/p/{post_id}/v{version}/{entry}` otherwise. It answers only while the
/// post is published and this version is its current one.
pub fn page_url(cfg: &Config, post_id: i64, version: i64, entry: &str) -> String {
    format!(
        "{}/{post_id}/v{version}/{}",
        origin(cfg),
        encode_path(entry)
    )
}

/// A preview URL of file `entry` of version `version` of post `post_id`,
/// valid for 30 minutes whatever the post's status (not in the trash):
/// `https://{PAGES_HOST}/t/{token}/{entry}` in `split` mode,
/// `/p/t/{token}/{entry}` otherwise.
pub fn preview_page_url(state: &AppState, post_id: i64, version: i64, entry: &str) -> String {
    let expires_at = jiff::Timestamp::now().as_second() + preview::PREVIEW_TTL_SECS;
    let token = preview::sign_page(&state.preview_key, post_id, version, expires_at);
    format!("{}/t/{token}/{}", origin(&state.cfg), encode_path(entry))
}

/// Percent-encode a stored file path for a URL: unreserved characters and
/// `/` stay, every other byte is `%XX`.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The `Content-Security-Policy` of every pages response. Every mode
/// sandboxes the page (opaque origin, no storage or cookies), so a page
/// opened on its own on the pages host shares nothing with other pages.
fn isolation_csp(cfg: &Config) -> HeaderValue {
    match (cfg.mode, cfg.public_host.as_deref()) {
        (DeployMode::Split, Some(public)) => {
            HeaderValue::from_str(&format!("{SANDBOX}; frame-ancestors https://{public}"))
                // A host from the configuration is plain ASCII.
                .unwrap_or_else(|_| {
                    HeaderValue::from_static(
                        "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'none'",
                    )
                })
        }
        _ => HeaderValue::from_static(SANDBOX_CSP),
    }
}

/// The pages routes, rooted at `/`, with the isolation headers on every
/// response and a plain `404` for any other path. In `split` mode they are
/// the whole pages host; otherwise the caller nests them below `/p` with
/// [`Router::nest_service`], so every path below `/p` is theirs and no
/// public page answers there.
pub fn routes(state: &AppState) -> Router<AppState> {
    let router = Router::new()
        .route(RESIZE_PATH, get(resize_js))
        .route("/{post_id}/{version}/", get(public_entry))
        .route("/{post_id}/{version}/{*path}", get(public_file))
        .route("/t/{token}/", get(preview_entry))
        .route("/t/{token}/{*path}", get(preview_file))
        .fallback(not_found_handler);
    router
        // A handler's own `Cache-Control` wins; everything else, `404`s and
        // `405`s included, must not be stored.
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            isolation_csp(&state.cfg),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
}

/// `GET {base}/_featherpost/resize.js`.
async fn resize_js() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/javascript"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        RESIZE_JS,
    )
        .into_response()
}

async fn not_found_handler() -> Response {
    not_found()
}

/// The plain `404` of the pages routes (the layer adds the isolation headers).
fn not_found() -> Response {
    let mut res = AppError::NotFound.into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn public_entry(
    State(state): State<AppState>,
    params: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let Ok(Path((post_id, version))) = params else {
        return not_found();
    };
    public(&state, &post_id, &version, "").await
}

async fn public_file(
    State(state): State<AppState>,
    params: Result<Path<(String, String, String)>, PathRejection>,
) -> Response {
    // A path that does not decode to UTF-8 names no stored file.
    let Ok(Path((post_id, version, path))) = params else {
        return not_found();
    };
    public(&state, &post_id, &version, &path).await
}

/// Serve `path` of a published post's current version, cached for a year.
async fn public(state: &AppState, post_id: &str, version: &str, path: &str) -> Response {
    let (Some(post_id), Some(version)) = (
        parse_number(post_id),
        version.strip_prefix('v').and_then(parse_number),
    ) else {
        return not_found();
    };
    match html_posts::public_version(&state.db, post_id, version).await {
        Ok(Some(found)) => serve(state, &found, path, PUBLISHED).await,
        Ok(None) => not_found(),
        Err(err) => AppError::from(err).into_response(),
    }
}

async fn preview_entry(
    State(state): State<AppState>,
    params: Result<Path<String>, PathRejection>,
) -> Response {
    let Ok(Path(token)) = params else {
        return not_found();
    };
    preview(&state, &token, "").await
}

async fn preview_file(
    State(state): State<AppState>,
    params: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let Ok(Path((token, path))) = params else {
        return not_found();
    };
    preview(&state, &token, &path).await
}

/// Serve `path` of the version a valid page token names, unless the post
/// is in the trash. Never stored: the token is in the URL.
async fn preview(state: &AppState, token: &str, path: &str) -> Response {
    let mut res = match previewed(state, token, path).await {
        Ok(res) => res,
        Err(ServiceError::NotFound) => not_found(),
        Err(err) => AppError::from(err).into_response(),
    };
    res.headers_mut().insert(
        HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex, nofollow"),
    );
    res
}

async fn previewed(state: &AppState, token: &str, path: &str) -> Result<Response, ServiceError> {
    let now = jiff::Timestamp::now().as_second();
    let token =
        preview::verify_page(&state.preview_key, token, now).ok_or(ServiceError::NotFound)?;
    services::posts::check_preview_link(&state.db, token.post_id).await?;
    let found = html_posts::find_version(&state.db, token.post_id, token.version)
        .await?
        .ok_or(ServiceError::NotFound)?;
    Ok(serve(state, &found, path, "no-store").await)
}

/// A positive number written without sign or leading zero.
fn parse_number(text: &str) -> Option<i64> {
    let value: i64 = text.parse().ok()?;
    (value > 0 && value.to_string() == text).then_some(value)
}

/// The stored file a decoded request path names, relative to the version
/// folder: the entry file for an empty path, a folder's `index.html` for a
/// path ending in `/`. `None` for an empty, `.` or `..` segment, a
/// backslash or a NUL anywhere.
fn relative_file(path: &str, entry: &str) -> Option<PathBuf> {
    let path = if path.is_empty() {
        entry.to_string()
    } else if path.ends_with('/') {
        format!("{path}index.html")
    } else {
        path.to_string()
    };
    let mut out = PathBuf::new();
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." || segment.contains(['\\', '\0'])
        {
            return None;
        }
        out.push(segment);
    }
    // Defence in depth: nothing but plain names (no root, no prefix).
    out.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then_some(out)
}

/// Serve `path` of `version` with `cache_control`, or a plain `404`. Files
/// are always sent whole (`Accept-Ranges: none`).
async fn serve(
    state: &AppState,
    version: &html_posts::HtmlVersion,
    path: &str,
    cache_control: &'static str,
) -> Response {
    let Some(relative) = relative_file(path, &version.entry) else {
        return not_found();
    };
    let dir = html_posts::version_dir(&state.cfg.pages_dir(), version.post_id, version.version);
    let Some(file) = resolve(&dir, &relative).await else {
        return not_found();
    };
    let extension = relative
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let content_type = content_type(&extension);
    if !matches!(extension.as_str(), "html" | "htm") {
        return match FileBody::open(&file).await {
            Ok(body) => body.into_response(content_type, cache_control),
            Err(err) => read_failed(&file, err),
        };
    }
    // Streamed like the others, with the resize script before the last
    // `</body>`: an HTML file is never held in memory whole.
    let body = match FileBody::open(&file).await {
        Ok(body) => body,
        Err(err) => return read_failed(&file, err),
    };
    let at = match last_body_end(&file, body.len()).await {
        Ok(at) => at.unwrap_or(body.len()),
        Err(err) => return read_failed(&file, err),
    };
    body.insert(at, Bytes::from(script_tag(state.cfg.mode)))
        .into_response(content_type, cache_control)
}

/// The canonical path of `relative` inside `dir`, when it is a regular file
/// that really lies inside `dir` (a link pointing outside does not).
async fn resolve(dir: &FsPath, relative: &FsPath) -> Option<PathBuf> {
    let root = tokio::fs::canonicalize(dir).await.ok()?;
    let file = tokio::fs::canonicalize(root.join(relative)).await.ok()?;
    if !file.starts_with(&root) {
        return None;
    }
    let meta = tokio::fs::metadata(&file).await.ok()?;
    meta.is_file().then_some(file)
}

fn read_failed(file: &FsPath, err: io::Error) -> Response {
    AppError::Internal(anyhow::anyhow!("cannot read {}: {err}", file.display())).into_response()
}

/// The tag that loads the resize script, relative to the pages origin.
fn script_tag(mode: DeployMode) -> String {
    format!("<script src=\"{}{RESIZE_PATH}\"></script>", base_path(mode))
}

/// Where the last `</body>` (any case) of the file at `path`, `len` bytes
/// long, starts; `None` when it has none. Read backwards a window at a
/// time, so only the end of a page is usually read.
async fn last_body_end(path: &FsPath, len: u64) -> std::io::Result<Option<u64>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    const END: &[u8] = b"</body>";
    const STEP: u64 = 64 * 1024;
    let mut file = tokio::fs::File::open(path).await?;
    let mut buf = vec![0; STEP as usize + END.len()];
    // Windows from the end backwards; each also takes the first bytes of
    // the one after it, so a match across two windows is found.
    let mut end = len;
    while end > 0 {
        let start = end.saturating_sub(STEP);
        let upto = (end + END.len() as u64 - 1).min(len);
        let window = &mut buf[..usize::try_from(upto - start).unwrap_or(0)];
        file.seek(std::io::SeekFrom::Start(start)).await?;
        file.read_exact(window).await?;
        if let Some(i) = window
            .windows(END.len())
            .rposition(|w| w.eq_ignore_ascii_case(END))
        {
            return Ok(Some(start + i as u64));
        }
        end = start;
    }
    Ok(None)
}

/// The `Content-Type` of a file by its lowercase extension.
fn content_type(extension: &str) -> &'static str {
    match extension {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript",
        "json" | "map" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "csv" => "text/csv; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "wasm" => "application/wasm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_files() {
        let ok = |p: &str| relative_file(p, "index.htm").map(|p| p.display().to_string());
        assert_eq!(ok("").as_deref(), Some("index.htm"));
        assert_eq!(ok("a/b.css").as_deref(), Some("a/b.css"));
        assert_eq!(ok("docs/").as_deref(), Some("docs/index.html"));
        assert_eq!(ok("my page.html").as_deref(), Some("my page.html"));
        assert_eq!(ok("..a/b..").as_deref(), Some("..a/b.."));
        for bad in [
            "/",
            "/etc/passwd",
            "..",
            "../x",
            "a/../x",
            ".",
            "./x",
            "a/./x",
            "a//b",
            "a\\b",
            "..\\x",
            "a\0",
            "\0",
            "a/..",
            "//",
        ] {
            assert_eq!(ok(bad), None, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn injects_before_the_last_body_end() {
        use http_body_util::BodyExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.html");
        let html = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            let path = path.clone();
            async move {
                let body = FileBody::open(&path).await.unwrap();
                let at = last_body_end(&path, body.len()).await.unwrap();
                let at = at.unwrap_or(body.len());
                let res = body
                    .insert(at, Bytes::from_static(b"<s>"))
                    .into_response("text/html", "no-store");
                res.into_body().collect().await.unwrap().to_bytes().to_vec()
            }
        };
        assert_eq!(html(b"<p>x</p></body>").await, b"<p>x</p><s></body>");
        assert_eq!(html(b"a</body>b</BoDy>c").await, b"a</body>b<s></BoDy>c");
        assert_eq!(html(b"<p>no end").await, b"<p>no end<s>");
        assert_eq!(html(b"").await, b"<s>");
        assert_eq!(html(b"</body").await, b"</body<s>");
        // Bytes that are not UTF-8 are kept as they are.
        assert_eq!(html(b"\xff</body>").await, b"\xff<s></body>");
        // A page longer than one window, with the end across two windows
        // and the last one far from the end.
        for pad in [64 * 1024 - 3, 64 * 1024, 3 * 64 * 1024 + 1] {
            let mut page = vec![b'a'; pad];
            page.extend_from_slice(b"</body>");
            page.extend(vec![b'z'; 70 * 1024]);
            let mut want = vec![b'a'; pad];
            want.extend_from_slice(b"<s></body>");
            want.extend(vec![b'z'; 70 * 1024]);
            assert!(html(&page).await == want, "pad {pad}");
        }
    }

    #[test]
    fn script_tag_follows_the_mode() {
        assert_eq!(
            script_tag(DeployMode::Split),
            "<script src=\"/_featherpost/resize.js\"></script>"
        );
        assert_eq!(
            script_tag(DeployMode::Single),
            "<script src=\"/p/_featherpost/resize.js\"></script>"
        );
        assert_eq!(
            script_tag(DeployMode::Local),
            script_tag(DeployMode::Single)
        );
    }

    #[test]
    fn content_types_by_extension() {
        assert_eq!(content_type("html"), "text/html; charset=utf-8");
        assert_eq!(content_type("mjs"), "text/javascript");
        assert_eq!(content_type("wasm"), "application/wasm");
        assert_eq!(content_type("svg"), "image/svg+xml");
        assert_eq!(content_type("exe"), "application/octet-stream");
        assert_eq!(content_type(""), "application/octet-stream");
        // Every extension a bundle may hold has its own type.
        for ext in html_posts::ALLOWED_EXTENSIONS {
            assert_ne!(content_type(ext), "application/octet-stream", "{ext}");
        }
    }

    #[test]
    fn numbers_are_canonical() {
        assert_eq!(parse_number("12"), Some(12));
        for bad in ["0", "012", "+1", "-1", "", "1a", "99999999999999999999"] {
            assert_eq!(parse_number(bad), None, "{bad}");
        }
    }

    #[test]
    fn paths_are_encoded() {
        assert_eq!(encode_path("index.html"), "index.html");
        assert_eq!(encode_path("my page.htm"), "my%20page.htm");
        assert_eq!(encode_path("a/b?#%.html"), "a/b%3F%23%25.html");
        assert_eq!(encode_path("é.html"), "%C3%A9.html");
    }

    #[test]
    fn the_resize_script_posts_its_height() {
        assert!(RESIZE_JS.contains("featherpost: \"height\""));
        assert!(RESIZE_JS.contains("\"*\""));
        // Behaviour is tested in web/test/page_resize.test.mjs.
        assert!(RESIZE_JS.contains("getBoundingClientRect().height"));
    }
}
