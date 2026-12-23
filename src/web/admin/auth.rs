//! Sign-in and sign-out.

use std::time::Instant;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use minijinja::context;
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::rate_limit::login_keys;
use crate::services::{self, ServiceError};
use crate::web::client_ip::client_ip;
use crate::web::cookies;
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PeerAddr};

/// Routes open to everyone.
pub(crate) fn public_routes() -> Router<AppState> {
    Router::new().route("/admin/login", get(show_login).post(sign_in))
}

/// Routes that need a session.
pub(crate) fn protected_routes() -> Router<AppState> {
    Router::new().route("/admin/logout", post(logout))
}

/// `next` when it is a plain admin path on this host, else `/admin`.
///
/// Accepted: `/admin`, `/admin/…` or `/admin?…`, printable ASCII only, no
/// backslash and no `.` / `..` path segment (also percent-encoded).
pub(crate) fn safe_next(next: Option<&str>) -> &str {
    let Some(next) = next else { return "/admin" };
    let admin_path = next == "/admin" || next.starts_with("/admin/") || next.starts_with("/admin?");
    let printable = next
        .bytes()
        .all(|b| (0x21..0x7f).contains(&b) && b != b'\\');
    let path = next.split(['?', '#']).next().unwrap_or_default();
    let dot_segment = path.split('/').any(|seg| {
        let seg = seg.to_ascii_lowercase().replace("%2e", ".");
        seg == "." || seg == ".."
    });
    if admin_path && printable && !dot_segment && !next.contains("//") {
        next
    } else {
        "/admin"
    }
}

#[derive(Deserialize)]
struct NextQuery {
    next: Option<String>,
}

#[derive(Deserialize)]
struct LoginForm {
    username: String,
    password: String,
    #[serde(default)]
    next: String,
}

/// What the login form shows besides its fields.
struct LoginView<'a> {
    next: &'a str,
    username: Option<&'a str>,
    error: Option<&'static str>,
    locked_minutes: Option<u64>,
    /// The Google address an error names (an unlinked Google account).
    error_email: Option<&'a str>,
}

async fn show_login(
    State(state): State<AppState>,
    Query(query): Query<NextQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let next = safe_next(query.next.as_deref());
    if let Some(token) = cookies::read(&headers, cookies::names(state.cfg.mode).session)
        && services::auth::current_user(&state.db, &token)
            .await?
            .is_some()
    {
        return Ok(Redirect::to(next).into_response());
    }
    // A refused Google sign-in redirected here: say why, once.
    if let Some(notice) = super::google::read_notice(&state, &headers)
        && notice.link_id.is_none()
    {
        let error = match notice.code.as_deref() {
            Some("google_unlinked") => Some("login.google_unlinked"),
            Some("disabled") => Some("login.google_disabled"),
            _ => None,
        };
        if let Some(error) = error {
            let html = login_page(
                &state,
                &headers,
                &csrf,
                next,
                error,
                notice.email.as_deref(),
            )
            .await?;
            let mut res = (StatusCode::FORBIDDEN, html).into_response();
            res.headers_mut().append(
                header::SET_COOKIE,
                cookies::clear_google_notice_cookie(state.cfg.mode),
            );
            return Ok(csrf.attach(res));
        }
    }
    let view = LoginView {
        next,
        username: None,
        error: None,
        locked_minutes: None,
        error_email: None,
    };
    let html = render(&state, &headers, &csrf, view).await?;
    Ok(csrf.attach(html.into_response()))
}

/// The sign-in page after a refused Google sign-in: `error` (a catalog
/// key) names `email` when given.
pub(super) async fn login_page(
    state: &AppState,
    headers: &HeaderMap,
    csrf: &CsrfToken,
    next: &str,
    error: &'static str,
    email: Option<&str>,
) -> Result<Html<String>, AppError> {
    let view = LoginView {
        next: safe_next(Some(next)),
        username: None,
        error: Some(error),
        locked_minutes: None,
        error_email: email,
    };
    render(state, headers, csrf, view).await
}

async fn sign_in(
    State(state): State<AppState>,
    PeerAddr(peer): PeerAddr,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<LoginForm>,
) -> Result<Response, AppError> {
    let next = safe_next(Some(&form.next));
    let keys = login_keys(
        client_ip(state.cfg.mode, &state.cfg.trusted_proxies, peer, &headers),
        &form.username,
    );

    // Counted as a failure up front: parallel requests cannot all get through.
    if let Err(remaining) = state.limiter.attempt(&keys, Instant::now()) {
        let view = LoginView {
            next,
            username: Some(&form.username),
            error: Some("login.locked"),
            locked_minutes: Some(remaining.as_secs().div_ceil(60).max(1)),
            error_email: None,
        };
        let html = render(&state, &headers, &csrf, view).await?;
        return Ok(csrf.attach((StatusCode::TOO_MANY_REQUESTS, html).into_response()));
    }

    let old = cookies::read(&headers, cookies::names(state.cfg.mode).session);
    match services::auth::sign_in(&state.db, &form.username, &form.password, old.as_deref()).await {
        Ok(session) => {
            state.limiter.succeed(&keys);
            Ok((
                [(
                    header::SET_COOKIE,
                    cookies::session_cookie(state.cfg.mode, &session.token),
                )],
                Redirect::to(next),
            )
                .into_response())
        }
        Err(ServiceError::InvalidCredentials) => {
            let view = LoginView {
                next,
                username: Some(&form.username),
                error: Some("login.invalid"),
                locked_minutes: None,
                error_email: None,
            };
            let html = render(&state, &headers, &csrf, view).await?;
            Ok(csrf.attach(html.into_response()))
        }
        Err(err) => Err(err.into()),
    }
}

async fn render(
    state: &AppState,
    headers: &HeaderMap,
    csrf: &CsrfToken,
    view: LoginView<'_>,
) -> Result<Html<String>, AppError> {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let setup_hint = services::auth::needs_setup(&state.db).await?;
    let page = super::Page {
        template: "login.html",
        active: "",
        user: None,
        csrf: Some(&csrf.value),
        extra: context! {
            host => host,
            next => view.next,
            username => view.username,
            error => view.error,
            locked_minutes => view.locked_minutes,
            error_email => view.error_email,
            setup_hint => setup_hint,
            google => super::google::available(state, headers),
        },
    };
    super::render_page(state, headers, page).await
}

#[derive(Deserialize)]
struct Empty {}

async fn logout(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    services::auth::sign_out(&state.db, &current.token, current.user.id).await?;
    Ok((
        [(
            header::SET_COOKIE,
            cookies::clear_session_cookie(state.cfg.mode),
        )],
        Redirect::to("/admin/login"),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::safe_next;

    #[test]
    fn safe_next_accepts_admin_paths_only() {
        assert_eq!(safe_next(Some("/admin/more?x=1")), "/admin/more?x=1");
        for bad in [
            "//evil.test",
            "https://evil.test",
            "/blog",
            "/admin\\@evil",
            "/admin\nx",
            "",
        ] {
            assert_eq!(safe_next(Some(bad)), "/admin", "{bad:?}");
        }
        assert_eq!(safe_next(None), "/admin");
    }

    #[test]
    fn safe_next_rejects_odd_paths() {
        for ok in ["/admin", "/admin/", "/admin/posts?page=2", "/admin?x=1"] {
            assert_eq!(safe_next(Some(ok)), ok);
        }
        for bad in [
            "/admin\u{1}",
            "/admin/\u{7f}",
            "/admin/a b",
            "/admin\tx",
            "/adminx",
            "/admin/../x",
            "/admin/..//evil",
            "/admin/%2e%2e/x",
        ] {
            assert_eq!(safe_next(Some(bad)), "/admin", "{bad:?}");
        }
    }
}
