//! Serving one stored file of an HTML post version for `pages.rs`: the
//! path checks (no `..`, no link out of the version folder), the content
//! type by extension, and the resize script streamed in before the last
//! `</body>` of an `.html` / `.htm` page (the print script too in the
//! About page's print version).

use std::io;
use std::path::{Component, Path as FsPath, PathBuf};

use axum::body::Bytes;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::pages::{PRINT_PATH, RESIZE_PATH, base_path, not_found, print_attributes, print_csp};
use crate::app::AppState;
use crate::config::DeployMode;
use crate::error::AppError;
use crate::services::html_posts;
use crate::web::files::FileBody;
use fp_theme::SiteLanguage;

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

/// Whether a decoded request path names the entry file.
pub(super) fn is_entry(path: &str, entry: &str) -> bool {
    let entry_file = relative_file("", entry);
    entry_file.is_some() && relative_file(path, entry) == entry_file
}

/// Serve the entry page of `version` as the About page's print version:
/// with the print script and the policy that lets it open the dialog.
///
/// `no-store`, so no cache can hand this policy out for another address
/// (some ignore the query) or after the page is taken down.
pub(super) async fn serve_print(
    state: &AppState,
    version: &html_posts::HtmlVersion,
    language: SiteLanguage,
) -> Response {
    let mode = state.cfg.mode;
    let scripts = script_tag(mode) + &print_tag(mode, language);
    let mut res = send(state, version, "", scripts, "no-store").await;
    if res.status() == StatusCode::OK {
        res.headers_mut()
            .insert(header::CONTENT_SECURITY_POLICY, print_csp(&state.cfg));
    }
    res
}

/// Serve `path` of `version` with `cache_control`, or a plain `404`. Files
/// are always sent whole (`Accept-Ranges: none`).
pub(super) async fn serve(
    state: &AppState,
    version: &html_posts::HtmlVersion,
    path: &str,
    cache_control: &'static str,
) -> Response {
    let scripts = script_tag(state.cfg.mode);
    send(state, version, path, scripts, cache_control).await
}

/// Send `path` of `version`, with `scripts` added when it is a page.
async fn send(
    state: &AppState,
    version: &html_posts::HtmlVersion,
    path: &str,
    scripts: String,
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
    // Streamed like the others, with the scripts before the last
    // `</body>`: an HTML file is never held in memory whole.
    let body = match FileBody::open(&file).await {
        Ok(body) => body,
        Err(err) => return read_failed(&file, err),
    };
    let at = match last_body_end(&file, body.len()).await {
        Ok(at) => at.unwrap_or(body.len()),
        Err(err) => return read_failed(&file, err),
    };
    body.insert(at, Bytes::from(scripts))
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

/// The tag that loads the print script, with its texts.
fn print_tag(mode: DeployMode, language: SiteLanguage) -> String {
    format!(
        "<script src=\"{}{PRINT_PATH}\" {}></script>",
        base_path(mode),
        print_attributes(language)
    )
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

    #[test]
    fn only_the_entry_file_is_the_entry() {
        for path in ["", "cv/index.html", "cv/"] {
            assert!(is_entry(path, "cv/index.html"), "{path:?}");
        }
        for path in [
            "index.html",
            "cv",
            "cv/INDEX.html",
            "cv/./index.html",
            "/cv/index.html",
            "cv//",
        ] {
            assert!(!is_entry(path, "cv/index.html"), "{path:?}");
        }
        assert!(!is_entry("", "../x.html"), "an entry that names no file");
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
}
