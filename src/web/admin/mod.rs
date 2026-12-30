//! Admin routes. All admin paths live under `/admin`.

use axum::Router;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::{from_fn, from_fn_with_state};
use axum::response::Html;
use minijinja::{Value, context};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::{self, Locale};
use crate::security::passwords::PasswordProblem;
use crate::security::permissions::Perm;
use crate::services::{ServiceError, access};
use crate::web::extract::CurrentUser;
use crate::web::middleware::{
    clear_page_cache, no_store, require_perm, require_same_origin, require_session,
};

mod about_text;
mod assets;
mod audit;
mod audit_text;
mod auth;
mod backup;
mod backup_history;
mod backup_status;
mod blog;
mod blog_about;
mod blog_fonts;
mod blog_info;
mod blog_logo;
mod csp;
pub(crate) mod dashboard;
mod errors;
mod export;
mod google;
mod google_callback;
mod import;
mod import_confirm;
mod import_pages;
mod invite;
mod invite_setup;
mod media;
mod media_library;
mod more;
mod notifications;
mod portfolio;
mod post_editor;
mod post_editor_page;
mod post_form;
mod post_html;
mod post_revisions;
mod post_trash;
mod posts;
mod settings;
mod settings_account;
mod settings_admin;
mod setup;
mod site_reset;
mod stats;
mod storage;
mod storage_tools;
mod theme_store;
mod themes;
mod themes_section;
mod user_links;
mod users;
mod views_chart;

pub(crate) use posts::public_base;

/// Every admin route. Pages need a session, except sign-in, setup and assets.
/// A signed-in write clears the public page cache.
/// The whole admin answers with `X-Robots-Tag` and the admin CSP (unless a
/// handler set its own), in every mode.
/// `root_redirect` adds `/` → `/admin` (split mode, where the admin owns its host).
pub fn routes(state: &AppState, root_redirect: bool) -> Router<AppState> {
    // The routers only some roles reach, each behind its permission and
    // refused with the admin 404 page. Mount a new one here.
    let gated = Router::new()
        .merge(gate(settings::admin_routes(), Perm::SettingsManage))
        .merge(gate(settings::backup_routes(), Perm::BackupManage))
        .merge(gate(backup::routes(), Perm::BackupManage))
        .merge(
            gate(backup::callback_routes(), Perm::BackupManage)
                // Outside the gate: a refused callback drops the OAuth state too.
                .route_layer(SetResponseHeaderLayer::appending(
                    header::SET_COOKIE,
                    crate::web::cookies::clear_drive_oauth_cookie(state.cfg.mode),
                )),
        )
        .merge(gate(export::routes(), Perm::ExportDownload))
        .merge(gate(blog::routes(), Perm::BlogManage))
        .merge(gate(blog_about::routes(), Perm::BlogManage))
        .merge(gate(portfolio::routes(), Perm::BlogManage))
        .merge(gate(themes::routes(), Perm::BlogManage))
        .merge(if state.cfg.theme_store {
            gate(theme_store::routes(), Perm::BlogManage)
        } else {
            Router::new()
        })
        .merge(gate(storage::routes(), Perm::StorageManage))
        .merge(gate(users::routes(), Perm::UserManage))
        .merge(gate(audit::routes(), Perm::AuditView));
    let protected = Router::new()
        .merge(gated)
        .merge(dashboard::routes())
        .merge(more::routes())
        .merge(notifications::routes())
        .merge(posts::routes())
        .merge(import::routes())
        .merge(media::routes())
        .merge(settings::routes())
        .merge(stats::routes())
        .merge(auth::protected_routes())
        .merge(errors::routes())
        // Inside the session check: only signed-in writes clear the cache.
        .route_layer(from_fn_with_state(state.clone(), clear_page_cache))
        .route_layer(from_fn_with_state(state.clone(), require_session));
    let mut public = Router::new()
        .merge(assets::routes())
        .merge(setup::routes())
        .merge(auth::public_routes())
        .merge(google::routes(state))
        .merge(invite::routes())
        // The wildcard in `errors` needs a non-empty rest, so the bare
        // trailing slash is handled here, with or without a session.
        .route(
            "/admin/",
            axum::routing::get(|| async { axum::response::Redirect::permanent("/admin") }),
        );
    if root_redirect {
        public = public.route("/", axum::routing::get(dashboard::redirect_to_admin));
    }

    Router::new()
        .merge(public)
        .merge(protected)
        .layer(from_fn_with_state(state.cfg.mode, require_same_origin))
        // Outside the origin check, so its plain-text 403 becomes a page too;
        // inside `no_store`, so the page is not stored.
        .layer(from_fn_with_state(state.clone(), errors::admin_error_pages))
        .layer(from_fn(no_store))
        .layer(SetResponseHeaderLayer::overriding(
            header::HeaderName::from_static("x-robots-tag"),
            HeaderValue::from_static("noindex, nofollow"),
        ))
        // The admin policy (a handler's own, like the editor's, or the
        // default) with scripts limited to the admin assets path.
        .layer(from_fn_with_state(state.clone(), csp::apply))
}

/// `router` behind the permission check.
fn gate(router: Router<AppState>, perm: Perm) -> Router<AppState> {
    router.route_layer(from_fn(move |req, next| require_perm(perm, req, next)))
}

/// What one admin page needs to render.
pub(crate) struct Page<'a> {
    pub template: &'a str,
    /// Navigation item to highlight.
    pub active: &'a str,
    pub user: Option<&'a CurrentUser>,
    /// CSRF token for the page's forms.
    pub csrf: Option<&'a str>,
    /// Page-specific template values.
    pub extra: Value,
}

/// The admin language: the account's choice, else the browser's.
pub(crate) fn locale_for(headers: &HeaderMap, user: Option<&CurrentUser>) -> Locale {
    if let Some(locale) = user
        .and_then(|u| u.user.locale.as_deref())
        .and_then(Locale::from_code)
    {
        return locale;
    }
    // Lossy decoding: one stray non-ASCII byte must not discard the whole header.
    let accept = headers
        .get(header::ACCEPT_LANGUAGE)
        .map(|v| String::from_utf8_lossy(v.as_bytes()));
    i18n::negotiate(accept.as_deref())
}

/// The admin language for a page without a session (sign-in, invite and
/// reset links, setup): the browser's when the admin speaks it, else the
/// blog's.
pub(crate) async fn locale_for_visitor(state: &AppState, headers: &HeaderMap) -> Locale {
    let accept = headers
        .get(header::ACCEPT_LANGUAGE)
        .map(|v| String::from_utf8_lossy(v.as_bytes()));
    if let Some(locale) = i18n::negotiate_supported(accept.as_deref()) {
        return locale;
    }
    match crate::services::settings::site(&state.db).await {
        Ok(site) => Locale::from_code(site.language.code()).unwrap_or(Locale::En),
        Err(_) => Locale::En,
    }
}

/// Render an admin page in the right language and colour mode. A signed-in
/// page also reads the unread notification count for the bell (one query).
pub(crate) async fn render_page(
    state: &AppState,
    headers: &HeaderMap,
    page: Page<'_>,
) -> Result<Html<String>, AppError> {
    let locale = match page.user {
        Some(_) => locale_for(headers, page.user),
        None => locale_for_visitor(state, headers).await,
    };
    let can = |perm: Perm| page.user.is_some_and(|u| access::can(&u.user, perm));
    let unread = match page.user {
        // The bell is not worth failing the page for.
        Some(u) => crate::services::notifications::unread_count(&state.db, &u.user)
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(%err, "cannot count unread notifications");
                0
            }),
        None => 0,
    };
    // The disk share next to "Lưu trữ", from the cached reading (no disk
    // access); shown from the warning level up, to those who see Storage.
    let storage_nav = match page.user {
        Some(_) if can(Perm::StorageManage) => {
            crate::services::storage::cached(&state.storage_parts())
                .await
                .filter(|snap| snap.level >= crate::services::storage::Level::Warning)
                .map(|snap| {
                    context! {
                        percent => snap.disk.percent(),
                        level => snap.level.code(),
                    }
                })
        }
        _ => None,
    };
    // What the navigation and the pages offer (every route checks again).
    let can = context! {
        blog => can(Perm::BlogManage),
        storage => can(Perm::StorageManage),
        users => can(Perm::UserManage),
        audit => can(Perm::AuditView),
        settings_admin => can(Perm::SettingsManage),
        html => can(Perm::HtmlPostUpload),
        purge => can(Perm::PostPurge),
        all_posts => can(Perm::PostEditAny),
    };
    let color_mode = page.user.map_or("system", |u| u.user.color_mode.as_str());
    let user = page.user.map(|u| {
        let initial: String = u
            .user
            .display_name
            .chars()
            .take(1)
            .flat_map(char::to_uppercase)
            .collect();
        context! {
            display_name => &u.user.display_name,
            username => &u.user.username,
            initial => initial,
            role => access::role(&u.user).code(),
        }
    });
    let html = state.admin.render(
        page.template,
        context! {
            locale => locale.code(),
            color_mode => color_mode,
            active => page.active,
            user => user,
            can => can,
            csrf => page.csrf,
            unread => unread,
            storage_nav => storage_nav,
            ..page.extra
        },
    )?;
    Ok(Html(html))
}

/// The catalog key of the message to show on a form for a service error,
/// or `None` when the error is not about the form's input.
pub(crate) fn form_error_key(err: &ServiceError) -> Option<&'static str> {
    Some(match err {
        ServiceError::Password(PasswordProblem::TooShort) => "error.password_short",
        ServiceError::Password(PasswordProblem::TooLong) => "error.password_long",
        ServiceError::Password(PasswordProblem::TooCommon) => "error.password_common",
        ServiceError::PasswordMismatch => "error.password_mismatch",
        ServiceError::InvalidInput(key) => key,
        _ => return None,
    })
}

/// One section of a page shown a section at a time (Blog, Settings): its
/// id in the address, its title, and the one-line summary of the phone list.
pub(crate) fn section_entry(id: &str, title: &str, summary: String) -> Value {
    context! { id => id, title => title, summary => summary }
}

/// The message of an upload refused because the disk is full, with the
/// used percent. Pages show it with a link to the Storage page (a
/// `disk_full` flag in their context).
pub(crate) fn disk_full_text(locale: Locale, percent: u8) -> String {
    text(locale, crate::services::DISK_FULL_KEY).replace("{percent}", &percent.to_string())
}

/// The text of `key` in `locale`, or the key itself when it is missing.
pub(crate) fn text(locale: Locale, key: &str) -> String {
    i18n::translate(locale, key).unwrap_or(key).to_string()
}

/// A language's own name, as the language menus show it.
pub(crate) fn language_name(code: &str) -> &str {
    match code {
        "vi" => "Tiếng Việt",
        "en" => "English",
        other => other,
    }
}
