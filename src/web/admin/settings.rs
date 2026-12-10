//! Settings: the site (name, description, language, time zone, logo and
//! page icon), the account (name, password, other sessions) and the admin
//! language and colour mode.

use std::time::Instant;

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use minijinja::context;
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::services::site_images::{self, Branding, ImageKind, SiteImage};
use crate::services::{self, ServiceError};
use crate::web::extract::{CsrfForm, CsrfToken, CsrfUpload, CurrentUser};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/settings", get(show_settings))
        .route("/admin/settings/site", post(save_site))
        .route("/admin/settings/username", post(change_username))
        .route("/admin/settings/password", post(change_password))
        .route("/admin/settings/sessions", post(revoke_sessions))
        .route("/admin/settings/preferences", post(save_preferences))
        .route(
            "/admin/settings/logo",
            post(upload_logo).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route(
            "/admin/settings/icon",
            post(upload_icon).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/admin/settings/logo/remove", post(remove_logo))
        .route("/admin/settings/icon/remove", post(remove_icon))
}

/// Request body limit of an image upload. Files over
/// [`site_images::MAX_BYTES`] are refused, but the rest of the body is read
/// and dropped up to this limit before the answer, so the browser shows the
/// size message rather than a reset connection.
const UPLOAD_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
struct SavedQuery {
    saved: Option<String>,
}

#[derive(Deserialize)]
struct PasswordForm {
    current_password: String,
    new_password: String,
    password_confirm: String,
}

#[derive(Deserialize)]
struct UsernameForm {
    username: String,
    current_password: String,
}

#[derive(Deserialize)]
struct SiteForm {
    title: String,
    description: String,
    language: String,
    timezone: String,
}

#[derive(Deserialize)]
struct PreferencesForm {
    locale: String,
    color_mode: String,
}

#[derive(Deserialize)]
struct Empty {}

/// Errors and notices shown on the settings page.
#[derive(Default)]
struct Messages {
    saved: Option<&'static str>,
    password_error: Option<&'static str>,
    username_error: Option<&'static str>,
    /// The account name typed in the rename form, shown again on error.
    username_value: Option<String>,
    locked_minutes: Option<u64>,
    preferences_error: Option<&'static str>,
    site_error: Option<&'static str>,
    /// The values typed in the Site form; the stored ones when `None`.
    site_values: Option<SiteValues>,
    image_error: Option<ImageError>,
}

/// Why a logo or icon upload was refused, ready for the message.
struct ImageError {
    kind: ImageKind,
    /// Catalog key; `{name}`, and `{width}`/`{height}` when `size` is set.
    key: &'static str,
    name: String,
    size: Option<(u32, u32)>,
}

struct SiteValues {
    title: String,
    description: String,
    language: String,
    timezone: String,
}

async fn show_settings(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<SavedQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let saved = match query.saved.as_deref() {
        Some("site") => Some("settings.saved_site"),
        Some("username") => Some("settings.saved_username"),
        Some("password") => Some("settings.saved_password"),
        Some("sessions") => Some("settings.saved_sessions"),
        Some("preferences") => Some("settings.saved_preferences"),
        Some("logo") => Some("settings.saved_logo"),
        Some("icon") => Some("settings.saved_icon"),
        Some("logo_removed") => Some("settings.saved_logo_removed"),
        Some("icon_removed") => Some("settings.saved_icon_removed"),
        _ => None,
    };
    let messages = Messages {
        saved,
        ..Messages::default()
    };
    render(&state, &headers, &current, &csrf, StatusCode::OK, messages).await
}

async fn save_site(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<SiteForm>,
) -> Result<Response, AppError> {
    let input = services::settings::SiteInput {
        title: &form.title,
        description: &form.description,
        language: &form.language,
        timezone: &form.timezone,
    };
    match services::settings::save_site(&state.db, &current.user, &input).await {
        Ok(()) => Ok(Redirect::to("/admin/settings?saved=site").into_response()),
        Err(err) => {
            let key = super::form_error_key(&err).ok_or(err)?;
            let messages = Messages {
                site_error: Some(key),
                site_values: Some(SiteValues {
                    title: form.title,
                    description: form.description,
                    language: form.language,
                    timezone: form.timezone,
                }),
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
    }
}

async fn change_username(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<UsernameForm>,
) -> Result<Response, AppError> {
    // Same limit as the password form: both check the current password.
    let keys = [format!("user:{}", current.user.id)];
    if let Err(remaining) = state.limiter.attempt(&keys, Instant::now()) {
        let messages = Messages {
            username_error: Some("login.locked"),
            username_value: Some(form.username),
            locked_minutes: Some(remaining.as_secs().div_ceil(60).max(1)),
            ..Messages::default()
        };
        return render(
            &state,
            &headers,
            &current,
            &csrf,
            StatusCode::TOO_MANY_REQUESTS,
            messages,
        )
        .await;
    }
    let result = services::users::change_username(
        &state.db,
        current.user.id,
        &form.current_password,
        &form.username,
    )
    .await;
    if !matches!(result, Err(ServiceError::InvalidCredentials)) {
        state.limiter.succeed(&keys);
    }
    let key = match result {
        Ok(()) => return Ok(Redirect::to("/admin/settings?saved=username#account").into_response()),
        Err(ServiceError::InvalidCredentials) => "error.current_password",
        Err(err) => super::form_error_key(&err).ok_or(err)?,
    };
    let messages = Messages {
        username_error: Some(key),
        username_value: Some(form.username),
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

async fn change_password(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<PasswordForm>,
) -> Result<Response, AppError> {
    // Guessing the current password with a stolen session is limited like sign-in.
    let keys = [format!("user:{}", current.user.id)];
    if let Err(remaining) = state.limiter.attempt(&keys, Instant::now()) {
        let messages = Messages {
            password_error: Some("login.locked"),
            locked_minutes: Some(remaining.as_secs().div_ceil(60).max(1)),
            ..Messages::default()
        };
        return render(
            &state,
            &headers,
            &current,
            &csrf,
            StatusCode::TOO_MANY_REQUESTS,
            messages,
        )
        .await;
    }
    let result = services::users::change_password(
        &state.db,
        current.user.id,
        &form.current_password,
        &form.new_password,
        &form.password_confirm,
        &current.token,
    )
    .await;
    if !matches!(result, Err(ServiceError::InvalidCredentials)) {
        state.limiter.succeed(&keys);
    }
    let key = match result {
        Ok(()) => return Ok(Redirect::to("/admin/settings?saved=password#account").into_response()),
        Err(ServiceError::InvalidCredentials) => "error.current_password",
        Err(err) => super::form_error_key(&err).ok_or(err)?,
    };
    let messages = Messages {
        password_error: Some(key),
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

async fn upload_logo(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    upload: CsrfUpload,
) -> Result<Response, AppError> {
    upload_image(&state, &current, &csrf, &headers, ImageKind::Logo, upload).await
}

async fn upload_icon(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    upload: CsrfUpload,
) -> Result<Response, AppError> {
    upload_image(&state, &current, &csrf, &headers, ImageKind::Icon, upload).await
}

async fn upload_image(
    state: &AppState,
    current: &CurrentUser,
    csrf: &CsrfToken,
    headers: &HeaderMap,
    kind: ImageKind,
    upload: CsrfUpload,
) -> Result<Response, AppError> {
    let refused = match &upload.bytes {
        Err(key) => Some(*key),
        Ok(bytes) => {
            match site_images::save(&state.db, &current.user, kind, &upload.name, bytes).await {
                Ok(_) => None,
                Err(ServiceError::InvalidInput(key)) => Some(key),
                Err(err) => return Err(err.into()),
            }
        }
    };
    let Some(key) = refused else {
        let to = format!("/admin/settings?saved={}#site", kind.as_str());
        return Ok(Redirect::to(&to).into_response());
    };
    let bytes = upload.bytes.as_deref().unwrap_or_default();
    let messages = Messages {
        image_error: Some(image_error(kind, key, &upload.name, bytes)),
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

/// The message for a refused upload: the service key made specific to the
/// image kind, with the file's size when the reason is about its size.
fn image_error(kind: ImageKind, key: &'static str, name: &str, bytes: &[u8]) -> ImageError {
    let (key, with_size) = match (key, kind) {
        ("error.image_type", ImageKind::Logo) => ("error.logo_type", false),
        ("error.image_type", ImageKind::Icon) => ("error.icon_type", false),
        ("error.image_dimensions", ImageKind::Logo) => ("error.logo_dimensions", true),
        ("error.image_dimensions", ImageKind::Icon) => ("error.icon_dimensions", true),
        ("error.icon_not_square" | "error.icon_too_small", _) => (key, true),
        _ => (key, false),
    };
    let size = if with_size {
        site_images::dimensions(bytes)
    } else {
        None
    };
    // A size key without a readable size cannot fill its placeholders.
    let key = if with_size && size.is_none() {
        match kind {
            ImageKind::Logo => "error.logo_type",
            ImageKind::Icon => "error.icon_type",
        }
    } else {
        key
    };
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    ImageError {
        kind,
        key,
        name: name.chars().take(80).collect(),
        size,
    }
}

async fn remove_logo(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    site_images::remove(&state.db, &current.user, ImageKind::Logo).await?;
    Ok(Redirect::to("/admin/settings?saved=logo_removed#site").into_response())
}

async fn remove_icon(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    site_images::remove(&state.db, &current.user, ImageKind::Icon).await?;
    Ok(Redirect::to("/admin/settings?saved=icon_removed#site").into_response())
}

async fn revoke_sessions(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    services::auth::revoke_other_sessions(&state.db, current.user.id, &current.token).await?;
    Ok(Redirect::to("/admin/settings?saved=sessions#account").into_response())
}

async fn save_preferences(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<PreferencesForm>,
) -> Result<Response, AppError> {
    let locale = (form.locale != "auto").then_some(form.locale.as_str());
    match services::users::set_preferences(&state.db, current.user.id, locale, &form.color_mode)
        .await
    {
        Ok(()) => Ok(Redirect::to("/admin/settings?saved=preferences#appearance").into_response()),
        Err(err) => {
            let key = super::form_error_key(&err).ok_or(err)?;
            let messages = Messages {
                preferences_error: Some(key),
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
    }
}

async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    status: StatusCode,
    messages: Messages,
) -> Result<Response, AppError> {
    let site_values = match messages.site_values {
        Some(values) => values,
        None => {
            let site = services::settings::site(&state.db).await?;
            SiteValues {
                title: site.title,
                description: site.description,
                language: site.language.code().to_string(),
                timezone: site.timezone_name,
            }
        }
    };
    let Branding { logo, icon } = site_images::branding(&state.db).await?;
    let image_error = messages.image_error.map(|e| {
        context! {
            kind => e.kind.as_str(),
            key => e.key,
            name => e.name,
            width => e.size.map(|s| s.0),
            height => e.size.map(|s| s.1),
        }
    });
    let page = super::Page {
        template: "settings.html",
        active: "settings",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            saved => messages.saved,
            password_error => messages.password_error,
            username_error => messages.username_error,
            username_value => messages.username_value.as_deref().unwrap_or(&current.user.username),
            account_username => &current.user.username,
            locked_minutes => messages.locked_minutes,
            preferences_error => messages.preferences_error,
            site_error => messages.site_error,
            site => context! {
                title => site_values.title,
                description => site_values.description,
                language => site_values.language,
                timezone => site_values.timezone,
            },
            current_locale => current.user.locale.as_deref().unwrap_or("auto"),
            site_logo => logo.as_ref().map(image_ctx),
            site_icon => icon.as_ref().map(image_ctx),
            image_error => image_error,
        },
    };
    let html = super::render_page(state, headers, page)?;
    Ok(csrf.attach((status, html).into_response()))
}

/// A stored image for the settings page.
fn image_ctx(image: &SiteImage) -> minijinja::Value {
    context! {
        // Built by the server from the kind and a hex hash: nothing to escape.
        url => minijinja::Value::from_safe_string(image.url()),
        name => image.original_name.as_str(),
        width => image.width,
        height => image.height,
        size => size_label(image.size),
    }
}

/// `512 B`, `24 KB`, `1.4 MB`.
pub(crate) fn size_label(bytes: u64) -> String {
    const KB: u64 = 1024;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < KB * KB {
        format!("{} KB", (bytes + KB / 2) / KB)
    } else {
        format!("{:.1} MB", bytes as f64 / (KB * KB) as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_labels() {
        assert_eq!(size_label(512), "512 B");
        assert_eq!(size_label(24 * 1024 + 100), "24 KB");
        assert_eq!(size_label(1536 * 1024), "1.5 MB");
    }

    #[test]
    fn image_errors_name_the_kind_and_size() {
        let e = image_error(ImageKind::Icon, "error.image_type", "dir/a.svg", b"<svg/>");
        assert_eq!(
            (e.key, e.name.as_str(), e.size),
            ("error.icon_type", "a.svg", None)
        );
        let e = image_error(ImageKind::Logo, "error.image_too_large", "big.png", b"");
        assert_eq!((e.key, e.size), ("error.image_too_large", None));
        // A size reason whose size cannot be read falls back to the type one.
        let e = image_error(ImageKind::Icon, "error.icon_not_square", "x.png", b"junk");
        assert_eq!((e.key, e.size), ("error.icon_type", None));
    }
}
