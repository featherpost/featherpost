//! Blog › Theme: the installed themes (built-in first), upload of a theme
//! zip, preview, activate or roll back, delete, and the options of the
//! theme being served. The section is drawn by `blog.rs`.

use axum::extract::{DefaultBodyLimit, Query, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use super::blog::{self, Section};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::{self, Locale};
use crate::services::ServiceError;
use crate::services::themes::{self, InstalledTheme, THEME_ZIP_MAX};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};
use crate::web::upload::{CsrfUpload, ThemeUpload};
use fp_theme::{BUILTIN_NAME, OptionDecl, OptionKind};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/themes", get(show))
        .route(
            "/admin/themes/upload",
            get(to_section)
                .post(upload)
                .layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/admin/themes/options", get(to_section).post(save_options))
        .route("/admin/themes/{key}/activate", post(activate))
        .route("/admin/themes/{key}/preview", post(preview))
        .route("/admin/themes/{key}/delete", post(delete))
        .route("/admin/themes/{key}/screenshot.png", get(screenshot))
}

/// A reload of a form address after a refused post: back to the section.
async fn to_section() -> Redirect {
    Redirect::to("/admin/blog/theme")
}

/// Request body limit of a theme upload: past [`THEME_ZIP_MAX`] the file is
/// refused, but the rest of the body is read and dropped up to this limit
/// so the browser shows the size message rather than a reset connection.
const UPLOAD_LIMIT: usize = THEME_ZIP_MAX + 1024 * 1024;

#[derive(Deserialize)]
struct ScreenshotQuery {
    v: Option<String>,
}

#[derive(Deserialize)]
struct Empty {}

/// Notices and errors shown in the section.
#[derive(Default)]
pub(super) struct Messages {
    /// Catalog key of the success notice, and the theme it names.
    saved: Option<(&'static str, String)>,
    /// After an install: catalog keys of the theme's upload warnings.
    warnings: Vec<&'static str>,
    /// A refused upload, activation or deletion, ready to show.
    error: Option<String>,
    /// `error` is the disk-full refusal: it links to the Storage page.
    disk_full: bool,
    /// A refused option: its key and the message.
    option_error: Option<(String, String)>,
    /// The options form as sent, shown again after an error.
    option_values: Option<Vec<(String, String)>>,
}

impl Messages {
    /// The notice named by `?saved=…&theme=…` after a redirect.
    /// `warn` (after an install) lists upload warning codes, comma
    /// separated; unknown ones are dropped.
    pub(super) fn from_query(
        locale: Locale,
        saved: Option<&str>,
        theme: Option<&str>,
        warn: Option<&str>,
    ) -> Self {
        let key = match saved {
            Some("installed") => Some("themes.saved_installed"),
            Some("activated") => Some("themes.saved_activated"),
            Some("deleted") => Some("themes.saved_deleted"),
            Some("options") => Some("themes.saved_options"),
            _ => None,
        };
        let theme = theme.filter(|key| themes::is_key(key));
        let saved = match (key, theme) {
            (Some("themes.saved_options"), _) => Some(("themes.saved_options", String::new())),
            (Some(key), Some(theme)) => Some((key, label(locale, theme))),
            _ => None,
        };
        let warnings = match (&saved, warn) {
            (Some(("themes.saved_installed", _)), Some(warn)) => {
                warn.split(',').filter_map(warning_key).collect()
            }
            _ => Vec::new(),
        };
        Messages {
            saved,
            warnings,
            ..Messages::default()
        }
    }
}

/// The catalog key of an upload warning code
/// ([`fp_theme::report::upload_warnings`]).
fn warning_key(code: &str) -> Option<&'static str> {
    Some(match code {
        "no_screenshot" => "themes.warn_no_screenshot",
        "no_license" => "themes.warn_no_license",
        "no_readme" => "themes.warn_no_readme",
        "missing_string" => "themes.warn_missing_string",
        "no_head_end" => "themes.warn_no_head_end",
        _ => return None,
    })
}

/// `GET /admin/themes`, the old address of the page: the Theme section of
/// Blog, with the same notice.
async fn show(RawQuery(query): RawQuery) -> Redirect {
    match query.filter(|q| !q.is_empty()) {
        Some(query) => Redirect::to(&format!("/admin/blog/theme?{query}")),
        None => Redirect::to("/admin/blog/theme"),
    }
}

async fn upload(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    mut upload: CsrfUpload<ThemeUpload>,
) -> Result<Response, AppError> {
    let locale = super::locale_for(&headers, Some(&current));
    if let Some(percent) = upload.disk_full {
        let messages = Messages {
            error: Some(super::disk_full_text(locale, percent)),
            disk_full: true,
            ..Messages::default()
        };
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        return render(&state, &headers, &current, &csrf, status, messages).await;
    }
    let permit = upload.take_permit().await;
    let error = match &upload.bytes {
        Err(key) => message(locale, key, None),
        Ok(zip) => match themes::install(&state.theme_parts(), &current.user, zip, permit).await {
            Ok(installed) => {
                let mut to = format!("/admin/blog/theme?saved=installed&theme={}", installed.key);
                if !installed.warnings.is_empty() {
                    to.push_str("&warn=");
                    to.push_str(&installed.warnings.join(","));
                }
                return Ok(Redirect::to(&to).into_response());
            }
            Err(ServiceError::Refused { key, detail }) => message(locale, key, detail.as_deref()),
            Err(err) => return Err(err.into()),
        },
    };
    refused(&state, &headers, &current, &csrf, error).await
}

async fn activate(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(key): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    match themes::activate(&state.theme_parts(), &current.user, &key).await {
        Ok(()) => Ok(saved("activated", &key)),
        Err(ServiceError::Refused { key, detail }) => {
            let locale = super::locale_for(&headers, Some(&current));
            let error = message(locale, key, detail.as_deref());
            refused(&state, &headers, &current, &csrf, error).await
        }
        Err(err) => Err(err.into()),
    }
}

async fn delete(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(key): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    match themes::delete(&state.theme_parts(), &current.user, &key).await {
        Ok(()) => Ok(saved("deleted", &key)),
        Err(ServiceError::Refused { key, detail }) => {
            let locale = super::locale_for(&headers, Some(&current));
            let error = message(locale, key, detail.as_deref());
            refused(&state, &headers, &current, &csrf, error).await
        }
        Err(err) => Err(err.into()),
    }
}

/// Open the public site in the theme `key`, through a short-lived signed
/// link (the page posts this form into a new tab).
async fn preview(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(key): PathParams<String>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    themes::check_previewable(&state.theme_parts(), &current.user, &key).await?;
    let url = crate::web::preview::theme_preview_url(&state, &key);
    Ok(Redirect::to(&url).into_response())
}

async fn save_options(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    match themes::save_options(&state.theme_parts(), &current.user, &form).await {
        Ok(()) => Ok(Redirect::to("/admin/blog/theme?saved=options#options").into_response()),
        Err(ServiceError::Refused { key, detail }) => {
            let locale = super::locale_for(&headers, Some(&current));
            let messages = Messages {
                option_error: Some((detail.unwrap_or_default(), message(locale, key, None))),
                option_values: Some(form),
                ..Messages::default()
            };
            render(
                &state,
                &headers,
                &current,
                &csrf,
                StatusCode::UNPROCESSABLE_ENTITY,
                messages,
            )
            .await
        }
        Err(err) => Err(err.into()),
    }
}

/// `GET /admin/themes/{key}/screenshot.png`: the theme's
/// `assets/screenshot.png`. Kept forever by the browser when `?v=` names
/// the upload it came from (a version can be deleted and uploaded again).
async fn screenshot(
    State(state): State<AppState>,
    PathParams(key): PathParams<String>,
    Query(query): Query<ScreenshotQuery>,
) -> Result<Response, AppError> {
    let (bytes, hash) = themes::screenshot(&state.theme_parts(), &key)
        .await?
        .ok_or(AppError::NotFound)?;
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

/// The `?v=` of a screenshot URL: the start of the upload's hash.
fn cache_version(hash: &str) -> &str {
    hash.get(..16).unwrap_or(hash)
}

/// Back to the page with a notice naming the theme.
fn saved(what: &str, key: &str) -> Response {
    Redirect::to(&format!("/admin/blog/theme?saved={what}&theme={key}")).into_response()
}

/// The page with `error` at the top, status 422.
async fn refused(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    error: String,
) -> Result<Response, AppError> {
    let messages = Messages {
        error: Some(error),
        ..Messages::default()
    };
    render(
        state,
        headers,
        current,
        csrf,
        StatusCode::UNPROCESSABLE_ENTITY,
        messages,
    )
    .await
}

/// The message of a refused upload or theme operation: the catalog text with
/// `{detail}` filled (a file path and reason, a theme name). A detail the
/// text needs but the error lacks reads as "no details, see the log".
pub(super) fn message(locale: Locale, key: &str, detail: Option<&str>) -> String {
    let text = i18n::translate(locale, key).unwrap_or(key);
    if !text.contains("{detail}") {
        return text.to_string();
    }
    let detail = match detail {
        Some(detail) => detail,
        None => i18n::translate(locale, "themes.no_detail").unwrap_or_default(),
    };
    text.replace("{detail}", detail)
}

/// How a theme key reads on the page: the built-in theme's name, or
/// `name version`.
fn label(locale: Locale, key: &str) -> String {
    match key.split_once('@') {
        Some((name, version)) => format!("{name} {version}"),
        None => i18n::translate(locale, "themes.builtin_name")
            .unwrap_or(BUILTIN_NAME)
            .to_string(),
    }
}

/// What a card says about the theme.
fn card_state(theme: &InstalledTheme, active: Option<&InstalledTheme>) -> &'static str {
    match active {
        _ if theme.active => "active",
        Some(active)
            if !theme.builtin
                && !active.builtin
                && theme.name == active.name
                && themes::compare_versions(&theme.version, &active.version).is_lt() =>
        {
            "older"
        }
        _ => "installed",
    }
}

/// The Blog page on its Theme section, with `messages`.
async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    status: StatusCode,
    messages: Messages,
) -> Result<Response, AppError> {
    let messages = blog::Messages::theme(messages);
    blog::render(
        state,
        headers,
        current,
        csrf,
        status,
        Section::Theme,
        false,
        messages,
    )
    .await
}

/// The Theme section's summary in the phone list: the active theme and
/// its version.
pub(super) fn summary(locale: Locale, installed: &[InstalledTheme]) -> String {
    match installed.iter().find(|t| t.active) {
        Some(theme) if theme.builtin => format!("{} {}", label(locale, &theme.key), theme.version),
        Some(theme) => format!("{} {}", theme.name, theme.version),
        None => String::new(),
    }
}

/// What the Theme section shows: the cards, the notices and the options
/// of the theme being served.
pub(super) async fn section(
    state: &AppState,
    locale: Locale,
    installed: &[InstalledTheme],
    messages: Messages,
) -> Result<Value, AppError> {
    let parts = state.theme_parts();
    let active = installed.iter().find(|t| t.active);
    let served = state.theme();
    // The setting names a theme that failed to load at startup.
    let fallback = active
        .filter(|t| t.key != served.key())
        .map(|t| label(locale, &t.key));

    let mut cards = Vec::with_capacity(installed.len());
    for theme in installed {
        let card_state = card_state(theme, active);
        let screenshot = if themes::has_screenshot(&parts, &theme.key).await {
            let version = if theme.builtin {
                builtin_screenshot_version(state)
            } else {
                cache_version(&theme.sha256).to_string()
            };
            Some(safe_url(&format!(
                "/admin/themes/{}/screenshot.png?v={version}",
                theme.key
            )))
        } else {
            None
        };
        let name = if theme.builtin {
            label(locale, &theme.key)
        } else {
            theme.name.clone()
        };
        cards.push(context! {
            key => &theme.key,
            name => name,
            label => label(locale, &theme.key),
            version => &theme.version,
            builtin => theme.builtin,
            state => card_state,
            // Validated keys only: `[a-z0-9-]`, `@` and `.`.
            base => safe_url(&format!("/admin/themes/{}", theme.key)),
            screenshot => screenshot,
            deletable => !theme.builtin && card_state != "active" && theme.key != served.key(),
        });
    }

    let saved_options = themes::saved_options(&state.db.read, served.name()).await?;
    let resolved = served.resolve_options(&saved_options);
    let options: Vec<Value> = served
        .options()
        .iter()
        .map(|decl| {
            option_ctx(
                locale,
                decl,
                &resolved,
                messages.option_values.as_deref(),
                messages.option_error.as_ref(),
            )
        })
        .collect();

    Ok(context! {
        themes => cards,
        fallback => fallback,
        saved => messages.saved.map(|(key, theme)| context! { key => key, theme => theme }),
        warnings => messages.warnings,
        error => messages.error,
        disk_full => messages.disk_full,
        options => options,
        served_label => if served.key() == BUILTIN_NAME {
            label(locale, BUILTIN_NAME)
        } else {
            served.name().to_string()
        },
        served_base => safe_url(&format!("/admin/themes/{}", served.key())),
        max_bytes => THEME_ZIP_MAX,
    })
}

/// The `?v=` of the built-in theme's screenshot.
fn builtin_screenshot_version(state: &AppState) -> String {
    state
        .theme_parts()
        .builtin
        .screenshot()
        .map(|a| a.hash8.clone())
        .unwrap_or_default()
}

/// A URL built by this module from validated theme keys and hex: nothing
/// to escape (minijinja would escape its `/`).
fn safe_url(url: &str) -> Value {
    Value::from_safe_string(url.to_string())
}

/// One field of the options form.
fn option_ctx(
    locale: Locale,
    decl: &OptionDecl,
    resolved: &serde_json::Value,
    sent: Option<&[(String, String)]>,
    error: Option<&(String, String)>,
) -> Value {
    let label = |l: &fp_theme::OptionLabel| match locale {
        Locale::Vi => l.vi.clone(),
        Locale::En => l.en.clone(),
    };
    let sent_value = sent.map(|form| {
        form.iter()
            .find(|(k, _)| *k == decl.key)
            .map(|(_, v)| v.as_str())
    });
    let (kind, choices) = match &decl.kind {
        OptionKind::Color => ("color", Vec::new()),
        OptionKind::Boolean => ("boolean", Vec::new()),
        OptionKind::Text => ("text", Vec::new()),
        OptionKind::Select(choices) => (
            "select",
            choices
                .iter()
                .map(|c| context! { value => &c.value, label => label(&c.label) })
                .collect(),
        ),
    };
    let value = match (sent_value, &decl.kind) {
        // After an error the form shows what was sent.
        (Some(v), OptionKind::Boolean) => {
            Value::from(v.is_some_and(|v| !matches!(v.trim(), "false" | "off" | "0")))
        }
        (Some(v), _) => Value::from(v.unwrap_or_default()),
        (None, _) => Value::from(minijinja::value::Serde(resolved.get(&decl.key))),
    };
    let error = error
        .filter(|(key, _)| *key == decl.key)
        .map(|(_, text)| text.as_str());
    context! {
        key => &decl.key,
        label => label(&decl.label),
        kind => kind,
        choices => choices,
        value => value,
        error => error,
        max_chars => fp_theme::MAX_TEXT_CHARS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_fill_the_detail_or_say_there_is_none() {
        assert_eq!(
            message(
                Locale::En,
                "error.theme_invalid",
                Some("templates/post.html: bad")
            ),
            "The theme was refused: templates/post.html: bad"
        );
        let without = message(Locale::En, "error.theme_invalid", None);
        assert!(!without.contains("{detail}"), "{without}");
        assert!(without.starts_with("The theme was refused: "));
        let vi = message(Locale::Vi, "error.zip_duplicate", None);
        assert!(!vi.contains("{detail}"), "{vi}");
        // Keys without a placeholder ignore the detail.
        assert_eq!(
            message(Locale::En, "error.theme_option_color", Some("accent")),
            i18n::translate(Locale::En, "error.theme_option_color").unwrap()
        );
    }

    #[test]
    fn labels() {
        assert_eq!(label(Locale::En, "paper@1.2.0"), "paper 1.2.0");
        assert_eq!(label(Locale::En, "default"), "Default");
        assert_eq!(label(Locale::Vi, "default"), "Mặc định");
    }

    fn theme(key: &str, active: bool) -> InstalledTheme {
        let (name, version) = key.split_once('@').unwrap_or((key, "1.0.0"));
        InstalledTheme {
            key: key.into(),
            name: name.into(),
            version: version.into(),
            builtin: key == "default",
            active,
            size_bytes: 0,
            file_count: 0,
            installed_at: None,
            sha256: String::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn older_versions_of_the_active_theme_offer_a_roll_back() {
        let active = theme("paper@1.10.0", true);
        let state = |key| card_state(&theme(key, false), Some(&active));
        assert_eq!(card_state(&active, Some(&active)), "active");
        assert_eq!(state("paper@1.9.0"), "older");
        assert_eq!(state("paper@2.0.0"), "installed");
        assert_eq!(state("mono@0.1.0"), "installed");
        assert_eq!(state("default"), "installed");
        let builtin = theme("default", true);
        assert_eq!(
            card_state(&theme("default", false), Some(&builtin)),
            "installed"
        );
    }
}
