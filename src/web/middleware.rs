//! Tower middleware for the admin: same-origin check, sessions, no-store,
//! page cache clearing.

use axum::extract::{OriginalUri, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};

use crate::app::AppState;
use crate::config::DeployMode;
use crate::security::permissions::Perm;
use crate::services;
use crate::web::cookies;
use crate::web::extract::CurrentUser;

/// Marks the 403 answered by [`require_same_origin`] (a response
/// extension), so the API can turn exactly that one into its JSON `csrf` error.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SameOriginRejected;

/// Reject state-changing requests whose `Origin` (or `Referer`) is not this
/// host, or (outside `local` mode, where the admin is only served over
/// https) not `https`.
pub(crate) async fn require_same_origin(
    State(mode): State<DeployMode>,
    req: Request,
    next: Next,
) -> Response {
    if matches!(*req.method(), Method::GET | Method::HEAD) || same_origin(&req, mode) {
        next.run(req).await
    } else {
        let mut res = (StatusCode::FORBIDDEN, "Forbidden").into_response();
        res.extensions_mut().insert(SameOriginRejected);
        res
    }
}

fn same_origin(req: &Request, mode: DeployMode) -> bool {
    let Some(host) = crate::app::request_host(req) else {
        return false;
    };
    let headers = req.headers();
    let source = headers
        .get(header::ORIGIN)
        .or_else(|| headers.get(header::REFERER))
        .and_then(|v| v.to_str().ok());
    let Some(source) = source else {
        return false;
    };
    let scheme_ok = mode == DeployMode::Local || source.starts_with("https://");
    scheme_ok && authority(source).is_some_and(|authority| authority.eq_ignore_ascii_case(&host))
}

/// `host[:port]` of an absolute `http(s)://` URL.
fn authority(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    (!authority.is_empty() && !authority.contains('@')).then_some(authority)
}

/// The user of the session cookie in `headers`, if it names a valid
/// session. Shared by the admin pages and the JSON API, which answer a
/// missing session differently.
pub(crate) async fn session_user(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<CurrentUser>, services::ServiceError> {
    let Some(token) = cookies::read(headers, cookies::names(state.cfg.mode).session) else {
        return Ok(None);
    };
    Ok(services::auth::current_user(&state.db, &token)
        .await?
        .map(|user| CurrentUser { user, token }))
}

/// Like [`session_user`] without resetting the session's idle timer.
pub(crate) async fn peek_session_user(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<CurrentUser>, services::ServiceError> {
    let Some(token) = cookies::read(headers, cookies::names(state.cfg.mode).session) else {
        return Ok(None);
    };
    Ok(services::auth::peek_user(&state.db, &token)
        .await?
        .map(|user| CurrentUser { user, token }))
}

/// Require a valid session; puts [`CurrentUser`] into the request extensions.
pub(crate) async fn require_session(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    match session_user(&state, req.headers()).await {
        Ok(Some(current)) => {
            req.extensions_mut().insert(current);
            return next.run(req).await;
        }
        Ok(None) => {}
        Err(err) => return crate::error::AppError::from(err).into_response(),
    }
    // GET: come back to this page after signing in. Other methods (a form
    // posted after the session expired): come back to the page the form was on.
    // The form was not handled, so a `saved` or `notice` message left in
    // that page's address from an earlier action would be wrong.
    let target = if matches!(*req.method(), Method::GET | Method::HEAD) {
        req.uri().path_and_query().map(|p| p.as_str().to_string())
    } else {
        referer_path(req.headers()).map(|path| without_params(&path, &["saved", "notice"]))
    };
    let target = target.unwrap_or_else(|| "/admin".to_string());
    Redirect::to(&format!("/admin/login?next={}", percent_encode(&target))).into_response()
}

/// Answer the admin 404 page unless the signed-in account holds `perm`
/// (the same table as `services::access::can`). Runs after
/// [`require_session`], which puts the [`CurrentUser`] into the request;
/// without one it refuses. It runs before any extractor reads the body, so
/// a refused upload never takes the upload slot.
pub(crate) async fn require_perm(perm: Perm, req: Request, next: Next) -> Response {
    let allowed = req
        .extensions()
        .get::<CurrentUser>()
        .is_some_and(|c| services::access::can(&c.user, perm));
    if allowed {
        next.run(req).await
    } else {
        crate::error::AppError::NotFound.into_response()
    }
}

/// Path and query of a same-origin `Referer`.
pub(crate) fn referer_path(headers: &HeaderMap) -> Option<String> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let referer = headers.get(header::REFERER)?.to_str().ok()?;
    let authority = authority(referer)?;
    if !authority.eq_ignore_ascii_case(host) {
        return None;
    }
    let rest = referer.split_once(authority)?.1;
    let path = rest.split('#').next().unwrap_or_default();
    (!path.is_empty()).then(|| path.to_string())
}

/// `path` (with its query) minus the query parameters named in `drop`.
fn without_params(path: &str, drop: &[&str]) -> String {
    let Some((route, query)) = path.split_once('?') else {
        return path.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| !drop.contains(&pair.split('=').next().unwrap_or_default()))
        .collect();
    if kept.is_empty() {
        route.to_string()
    } else {
        format!("{route}?{}", kept.join("&"))
    }
}

/// Admin pages must not be stored by browsers or proxies.
pub(crate) async fn no_store(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    if !res.headers().contains_key(header::CACHE_CONTROL) {
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    res
}

/// Drop the public page cache after a write: any non-GET request that did
/// not fail with a 4xx (2xx, 3xx and 5xx all clear, because a write may have
/// committed before the answer went wrong). Routes that change no public
/// content keep it, see [`keeps_page_cache`].
pub(crate) async fn clear_page_cache(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    // Nested routers see a shortened path; the original one is the full path.
    let path = req
        .extensions()
        .get::<OriginalUri>()
        .map_or_else(|| req.uri().path().to_string(), |o| o.path().to_string());
    let res = next.run(req).await;
    if clears_page_cache(&method, &path, res.status()) {
        state.pages.clear();
    }
    res
}

/// Whether a request answered with `status` drops the page cache.
fn clears_page_cache(method: &Method, path: &str, status: StatusCode) -> bool {
    !matches!(*method, Method::GET | Method::HEAD)
        && !status.is_client_error()
        && !keeps_page_cache(method, path)
}

/// Writes that change nothing the public blog shows: creating an empty
/// draft, autosave, preview links (of a post, a theme and the About page),
/// logout, the password, session and preference forms, notices read, alert,
/// system and backup settings, backups and exports, an import before its
/// confirm, and storing a new image (no page uses it yet). A write that is
/// not listed clears the cache, which is always safe.
fn keeps_page_cache(method: &Method, path: &str) -> bool {
    if *method != Method::POST {
        return false;
    }
    if matches!(
        path,
        "/api/v1/posts"
            | "/admin/logout"
            | "/admin/settings/password"
            | "/admin/settings/sessions"
            | "/admin/settings/preferences"
            // An upload installs a theme but does not change the site.
            | "/admin/themes/upload"
            | "/admin/notifications/read-all"
            | "/admin/settings/alerts"
            | "/admin/settings/alerts/test"
            | "/admin/settings/system"
            | "/admin/settings/backup"
            | "/admin/settings/backup/drive/connect"
            | "/admin/settings/backup/drive/disconnect"
            | "/admin/backup/run"
            | "/admin/export"
            // A signed link to the page as it is; nothing is written.
            | "/admin/blog/about/preview"
            | "/admin/portfolio/preview"
            // Imports start, add files, set the entry and cancel without a
            // post; the confirm (a draft, or a special page, which may
            // be live) is not listed.
            | "/admin/import"
            // A new image is not on any page until a post uses it.
            | "/admin/media"
            | "/api/v1/media"
    ) {
        return true;
    }
    // Members and their links change nothing the public blog shows.
    if path == "/admin/users" || path.starts_with("/admin/users/") {
        return true;
    }
    let one_id = |rest: &str| !rest.is_empty() && !rest.contains('/');
    path.strip_prefix("/api/v1/posts/")
        .and_then(|rest| rest.strip_suffix("/autosave"))
        .or_else(|| {
            path.strip_prefix("/admin/posts/")
                .and_then(|rest| rest.strip_suffix("/preview"))
        })
        .or_else(|| {
            path.strip_prefix("/admin/themes/")
                .and_then(|rest| rest.strip_suffix("/preview"))
        })
        .or_else(|| {
            path.strip_prefix("/admin/notifications/")
                .and_then(|rest| rest.strip_suffix("/read"))
        })
        .or_else(|| {
            let rest = path.strip_prefix("/admin/import/")?;
            ["/files", "/entry", "/cancel"]
                .iter()
                .find_map(|step| rest.strip_suffix(step))
        })
        .is_some_and(one_id)
}

/// Percent-encode everything except RFC 3986 unreserved characters.
pub(crate) fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authority_parsing() {
        assert_eq!(authority("http://localhost"), Some("localhost"));
        assert_eq!(authority("https://a.test:8443/x?y"), Some("a.test:8443"));
        assert_eq!(authority("null"), None);
        assert_eq!(authority("https://user@evil.test"), None);
        assert_eq!(authority("ftp://a.test"), None);
    }

    #[test]
    fn origin_must_be_https_outside_local_mode() {
        let req = |origin: &str| {
            Request::post("/admin/x")
                .header(header::HOST, "a.test")
                .header(header::ORIGIN, origin)
                .body(axum::body::Body::empty())
                .unwrap()
        };
        assert!(same_origin(&req("https://a.test"), DeployMode::Split));
        assert!(!same_origin(&req("http://a.test"), DeployMode::Split));
        assert!(!same_origin(&req("http://a.test"), DeployMode::Single));
        assert!(same_origin(&req("http://a.test"), DeployMode::Local));
        assert!(same_origin(&req("https://a.test"), DeployMode::Local));
        assert!(!same_origin(&req("https://b.test"), DeployMode::Local));
    }

    #[test]
    fn draft_creation_and_autosave_keep_the_cache() {
        assert!(keeps_page_cache(&Method::POST, "/api/v1/posts"));
        assert!(keeps_page_cache(&Method::POST, "/api/v1/posts/7/autosave"));
        assert!(!keeps_page_cache(&Method::PUT, "/api/v1/posts/7/autosave"));
        assert!(!keeps_page_cache(&Method::POST, "/api/v1/posts/7"));
        assert!(!keeps_page_cache(&Method::POST, "/api/v1/posts//autosave"));
        assert!(!keeps_page_cache(
            &Method::POST,
            "/api/v1/posts/1/2/autosave"
        ));
        assert!(!keeps_page_cache(&Method::POST, "/admin/posts"));
    }

    #[test]
    fn account_writes_keep_the_cache_but_content_writes_do_not() {
        for path in [
            "/admin/logout",
            "/admin/settings/password",
            "/admin/settings/sessions",
            "/admin/settings/preferences",
            "/admin/posts/7/preview",
            "/admin/blog/about/preview",
            "/admin/portfolio/preview",
            "/admin/themes/upload",
            "/admin/themes/paper@1.0.0/preview",
            "/admin/users/invite",
            "/admin/users/3/lock",
            "/admin/notifications/read-all",
            "/admin/notifications/12/read",
            "/admin/settings/alerts",
            "/admin/settings/backup",
            "/admin/backup/run",
            "/admin/export",
            "/admin/import",
            "/admin/import/ab12/files",
            "/admin/import/ab12/entry",
            "/admin/import/ab12/cancel",
            "/admin/media",
            "/api/v1/media",
        ] {
            assert!(keeps_page_cache(&Method::POST, path), "{path}");
        }
        for path in [
            "/admin/settings/site",
            "/admin/posts/7",
            "/admin/posts/7/trash",
            "/admin/posts/7/restore",
            "/admin/posts/7/purge",
            "/admin/posts/7/revisions/3/restore",
            "/admin/posts/7/x/preview",
            "/admin/posts//preview",
            "/admin/blog/about",
            "/admin/blog/about/write",
            "/admin/blog/about/publish",
            "/admin/blog/about/unpublish",
            "/admin/portfolio/publish",
            "/admin/portfolio/unpublish",
            "/admin/portfolio/delete",
            "/admin/portfolio/links",
            "/admin/portfolio/host",
            "/admin/portfolio/pdf",
            "/admin/portfolio/pdf/remove",
            "/admin/portfolio/pdf/confirm",
            "/admin/portfolio/pdf/label",
            "/admin/blog/about/preview/x",
            "/admin/blog/logo/preview",
            "/admin/themes/paper@1.0.0/activate",
            "/admin/themes/paper@1.0.0/delete",
            "/admin/themes/options",
            // A draft is made; alt text and deletions show on pages.
            "/admin/import/ab12/confirm",
            "/admin/media/5",
            "/admin/media/5/delete",
            "/api/v1/media/5",
            "/admin/notifications/1/2/read",
        ] {
            assert!(!keeps_page_cache(&Method::POST, path), "{path}");
        }
    }

    #[test]
    fn a_write_clears_unless_it_failed_with_a_4xx() {
        let post = Method::POST;
        let site = "/admin/settings/site";
        for status in [200, 201, 204, 303, 304, 500, 502, 503] {
            let status = StatusCode::from_u16(status).unwrap();
            assert!(clears_page_cache(&post, site, status), "{status}");
        }
        for status in [400, 403, 404, 409, 422] {
            let status = StatusCode::from_u16(status).unwrap();
            assert!(!clears_page_cache(&post, site, status), "{status}");
        }
        assert!(!clears_page_cache(&Method::GET, site, StatusCode::OK));
        assert!(!clears_page_cache(&Method::HEAD, site, StatusCode::OK));
        assert!(clears_page_cache(&Method::DELETE, site, StatusCode::OK));
        // An exempt route stays exempt even when it answers 5xx.
        assert!(!clears_page_cache(
            &post,
            "/admin/logout",
            StatusCode::INTERNAL_SERVER_ERROR
        ));
    }

    #[test]
    fn encodes_next() {
        assert_eq!(percent_encode("/admin/more?x=1"), "%2Fadmin%2Fmore%3Fx%3D1");
    }
}
