//! Blog › Theme › Store: the themes the project publishes, installed with
//! one button. Opening the page is what asks the store for its index;
//! `THEME_STORE=off` leaves the routes out of the admin.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use super::themes::{cache_version, message};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::services::ServiceError;
use crate::services::theme_store::{Listing, StoreError, StoreTheme};
use crate::services::themes::{self, InstalledTheme};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};
use crate::web::upload::{self, ThemeUpload};

const PAGE: &str = "/admin/themes/store";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(PAGE, get(show))
        .route("/admin/themes/store/refresh", get(to_page).post(refresh))
        .route(
            "/admin/themes/store/{name}/install",
            get(to_page).post(install),
        )
        .route("/admin/themes/store/{name}/screenshot.png", get(screenshot))
}

#[derive(Deserialize)]
struct Empty {}

#[derive(Deserialize)]
struct ScreenshotQuery {
    v: Option<String>,
}

/// A reload of a form address: back to the page.
async fn to_page() -> Redirect {
    Redirect::to(PAGE)
}

async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    render(&state, &headers, &current, &csrf, None).await
}

/// Ask for the index now. The page is drawn here when that failed, so its
/// message is not lost in a redirect.
async fn refresh(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let (listing, error) = listing(&state, &headers, &current, true).await?;
    if error.is_none() && listing.as_ref().is_some_and(|l| l.stale.is_none()) {
        return Ok(Redirect::to(PAGE).into_response());
    }
    draw(&state, &headers, &current, &csrf, listing, error).await
}

async fn install(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(name): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let locale = super::locale_for(&headers, Some(&current));
    if let Some(percent) = upload::disk_full::<ThemeUpload>(&state).await {
        let error = super::disk_full_text(locale, percent);
        return render(&state, &headers, &current, &csrf, Some(error)).await;
    }
    let result = state
        .theme_store
        .install(&state.theme_parts(), &current.user, &name)
        .await;
    match result {
        Ok(theme) => Ok(Redirect::to(&format!(
            "/admin/blog/theme?saved=installed&theme={}",
            theme.key
        ))
        .into_response()),
        Err(ServiceError::Refused { key, detail }) => {
            let error = message(locale, key, detail.as_deref());
            render(&state, &headers, &current, &csrf, Some(error)).await
        }
        Err(err) => Err(err.into()),
    }
}

/// The picture on a card. It passes through the server, so the browser asks
/// only the blog; `?v=` names its hash and lets the browser keep it.
async fn screenshot(
    State(state): State<AppState>,
    PathParams(name): PathParams<String>,
    Query(query): Query<ScreenshotQuery>,
) -> Result<Response, AppError> {
    let (bytes, hash) = match state.theme_store.screenshot(&state.db, &name).await {
        // The card already says what is wrong with the store.
        Err(ServiceError::Refused { .. }) => return Err(AppError::NotFound),
        other => other?,
    };
    let cache = if query.v.as_deref() == Some(cache_version(&hash)) {
        "private, max-age=31536000, immutable"
    } else {
        "private, no-cache"
    };
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        bytes,
    )
        .into_response())
}

/// The index, or the message why there is none.
async fn listing(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    refresh: bool,
) -> Result<(Option<Listing>, Option<String>), AppError> {
    match state.theme_store.listing(&state.db, refresh).await {
        Ok(listing) => Ok((Some(listing), None)),
        Err(ServiceError::Refused { key, detail }) => {
            let locale = super::locale_for(headers, Some(current));
            Ok((None, Some(message(locale, key, detail.as_deref()))))
        }
        Err(err) => Err(err.into()),
    }
}

/// The page, with `error` of a refused install at the top (status 422).
async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    error: Option<String>,
) -> Result<Response, AppError> {
    let refused = error.is_some();
    let (listing, missing) = listing(state, headers, current, false).await?;
    let page = draw(state, headers, current, csrf, listing, error.or(missing)).await?;
    Ok(if refused {
        (StatusCode::UNPROCESSABLE_ENTITY, page).into_response()
    } else {
        page
    })
}

async fn draw(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    listing: Option<Listing>,
    error: Option<String>,
) -> Result<Response, AppError> {
    let locale = super::locale_for(headers, Some(current));
    let installed = themes::list(&state.theme_parts()).await?;
    let cards: Vec<Value> = listing
        .iter()
        .flat_map(|l| &l.index.themes)
        .filter_map(|theme| card(locale, theme, &installed))
        .collect();
    let page = super::Page {
        template: "theme_store.html",
        active: "blog",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "more",
            themes => cards,
            listed => listing.is_some(),
            stale => listing.as_ref().and_then(|l| l.stale.as_ref()).map(StoreError::key),
            error => error,
        },
    };
    let html = super::render_page(state, headers, page).await?;
    Ok(csrf.attach(html.into_response()))
}

/// What a card offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardState {
    Install,
    Update,
    Installed,
    Active,
    /// Every version needs a newer Featherpost.
    TooNew,
}

fn card_state(theme: &StoreTheme, installed: &[InstalledTheme]) -> CardState {
    let mine = || {
        installed
            .iter()
            .filter(|t| !t.builtin && t.name == theme.name)
    };
    let Some(newest) = theme.newest() else {
        return CardState::TooNew;
    };
    let current = mine().max_by(|a, b| themes::compare_versions(&a.version, &b.version));
    match current {
        None => CardState::Install,
        Some(t) if themes::compare_versions(&t.version, &newest.version).is_lt() => {
            CardState::Update
        }
        Some(t) if t.active => CardState::Active,
        Some(_) => CardState::Installed,
    }
}

/// One card; `None` for a theme with nothing to offer and nothing to warn
/// about (every version withdrawn, none installed).
fn card(locale: Locale, theme: &StoreTheme, installed: &[InstalledTheme]) -> Option<Value> {
    let yanked: Vec<&str> = installed
        .iter()
        .filter(|t| !t.builtin && t.name == theme.name && theme.yanked.contains(&t.version))
        .map(|t| t.version.as_str())
        .collect();
    let shown = theme.newest().or(theme.versions.first());
    if shown.is_none() && yanked.is_empty() {
        return None;
    }
    let text = |t: &crate::services::theme_store::Text| match locale {
        Locale::Vi => t.vi.clone(),
        Locale::En => t.en.clone(),
    };
    let state = match card_state(theme, installed) {
        CardState::Install => "install",
        CardState::Update => "update",
        CardState::Installed => "installed",
        CardState::Active => "active",
        CardState::TooNew if shown.is_none() => "withdrawn",
        CardState::TooNew => "too_new",
    };
    Some(context! {
        name => &theme.name,
        title => text(&theme.title),
        description => text(&theme.description),
        state => state,
        version => shown.map(|v| &v.version),
        license => shown.map(|v| &v.license),
        // Validated names and hex only: nothing to escape.
        screenshot => theme.newest().map(|v| Value::from_safe_string(format!(
            "{PAGE}/{}/screenshot.png?v={}",
            theme.name,
            cache_version(&v.screenshot_sha256)
        ))),
        install => Value::from_safe_string(format!("{PAGE}/{}/install", theme.name)),
        yanked => yanked.join(", "),
    })
}
