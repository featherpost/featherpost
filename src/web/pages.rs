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
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::io::{AsyncRead, ReadBuf};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::config::{Config, DeployMode};
use crate::error::AppError;
use crate::security::preview;
use crate::services::{self, ServiceError, html_posts};

/// The resize script, embedded in the binary.
const RESIZE_JS: &str = include_str!("../../assets/pages/resize.js");

/// The path of the resize script below the pages base.
const RESIZE_PATH: &str = "/_featherpost/resize.js";

/// The sandbox every pages response gets, in every mode.
const SANDBOX: &str = "sandbox allow-scripts allow-popups allow-forms";

/// The policy of every pages response in `single` and `local` mode.
const SANDBOX_CSP: &str = "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'self'";

/// A published current version never changes: a new upload is a new `v{n}`.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// How much of a file is read per body chunk when streaming.
const CHUNK: usize = 64 * 1024;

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
        Ok(Some(found)) => serve(state, &found, path, IMMUTABLE).await,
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
    services::posts::check_previewable(&state.db, token.post_id).await?;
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

/// Most HTML pages read whole into memory (to inject the resize script) at
/// once; other files are streamed.
static HTML_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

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
    let body = if matches!(extension.as_str(), "html" | "htm") {
        // Up to 10 MiB each, read whole: a few at a time.
        let _read = HTML_READS
            .acquire()
            .await
            .expect("HTML read semaphore is never closed");
        match tokio::fs::read(&file).await {
            Ok(html) => Body::from(inject(html, &script_tag(state.cfg.mode))),
            Err(err) => return read_failed(&file, err),
        }
    } else {
        match FileBody::open(&file).await {
            Ok(body) => {
                let len = body.remaining;
                let mut res = Body::new(body).into_response();
                let headers = res.headers_mut();
                headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
                headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
                headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
                headers.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static(cache_control),
                );
                return res;
            }
            Err(err) => return read_failed(&file, err),
        }
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, cache_control),
            (header::ACCEPT_RANGES, "none"),
        ],
        body,
    )
        .into_response()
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

/// `html` with `tag` right before its last `</body>` (any case), or at the
/// end when there is none.
fn inject(mut html: Vec<u8>, tag: &str) -> Vec<u8> {
    const END: &[u8] = b"</body>";
    let at = html
        .windows(END.len())
        .rposition(|w| w.eq_ignore_ascii_case(END))
        .unwrap_or(html.len());
    html.splice(at..at, tag.bytes());
    html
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

/// A response body that streams a file from disk in [`CHUNK`]-sized
/// pieces, so a large media file is never held in memory whole.
struct FileBody {
    file: tokio::fs::File,
    /// Bytes still to send; the file's length when opened.
    remaining: u64,
    buf: Box<[u8]>,
}

impl FileBody {
    async fn open(path: &FsPath) -> io::Result<Self> {
        let file = tokio::fs::File::open(path).await?;
        let remaining = file.metadata().await?.len();
        Ok(Self {
            file,
            remaining,
            buf: vec![0; CHUNK].into_boxed_slice(),
        })
    }
}

impl http_body::Body for FileBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(None);
        }
        let want = usize::try_from(this.remaining).map_or(CHUNK, |r| r.min(CHUNK));
        let mut buf = ReadBuf::new(&mut this.buf[..want]);
        match Pin::new(&mut this.file).poll_read(cx, &mut buf) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(err)) => Poll::Ready(Some(Err(err))),
            Poll::Ready(Ok(())) => {
                let read = buf.filled();
                if read.is_empty() {
                    // Shorter than when opened: versions never change, so
                    // this is a broken disk, not a new file.
                    return Poll::Ready(Some(Err(io::ErrorKind::UnexpectedEof.into())));
                }
                this.remaining -= read.len() as u64;
                Poll::Ready(Some(Ok(http_body::Frame::data(Bytes::copy_from_slice(
                    read,
                )))))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.remaining == 0
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.remaining)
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

    #[test]
    fn injects_before_the_last_body_end() {
        let tag = "<s>";
        let html = |s: &str| String::from_utf8(inject(s.as_bytes().to_vec(), tag)).unwrap();
        assert_eq!(html("<p>x</p></body>"), "<p>x</p><s></body>");
        assert_eq!(html("a</body>b</BoDy>c"), "a</body>b<s></BoDy>c");
        assert_eq!(html("<p>no end"), "<p>no end<s>");
        assert_eq!(html(""), "<s>");
        assert_eq!(html("</body"), "</body<s>");
        // Bytes that are not UTF-8 are kept as they are.
        let raw = inject(vec![0xff, b'<', b'/', b'b', b'o', b'd', b'y', b'>'], tag);
        assert_eq!(raw, b"\xff<s></body>");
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
