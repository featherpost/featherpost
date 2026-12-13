//! Blog: what readers see of the blog, one section at a time. Blog info
//! (name, description, language, time zone), Logo and icon, Theme (see
//! `themes.rs`) and Fonts. The info and image forms keep posting to their
//! `/admin/settings/…` addresses.

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use super::themes;
use crate::app::AppState;
use crate::error::AppError;
use crate::render::fonts;
use crate::render::i18n::Locale;
use crate::services;
use crate::services::ServiceError;
use crate::services::site_images::{self, Branding, ImageKind, SiteImage};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};
use crate::web::upload::CsrfUpload;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/blog", get(show_index))
        .route("/admin/blog/fonts", get(show_fonts).post(save_fonts))
        .route("/admin/blog/{section}", get(show_section))
        .route(
            "/admin/settings/site",
            get(|| async { Redirect::to("/admin/blog/info") }).post(save_site),
        )
        .route(
            "/admin/settings/logo",
            get(to_logo)
                .post(upload_logo)
                .layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route(
            "/admin/settings/icon",
            get(to_logo)
                .post(upload_icon)
                .layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route(
            "/admin/settings/logo/remove",
            get(to_logo).post(remove_logo),
        )
        .route(
            "/admin/settings/icon/remove",
            get(to_logo).post(remove_icon),
        )
}

/// Request body limit of an image upload. Files over
/// [`site_images::MAX_BYTES`] are refused, but the rest of the body is read
/// and dropped up to this limit before the answer, so the browser shows the
/// size message rather than a reset connection.
const UPLOAD_LIMIT: usize = 16 * 1024 * 1024;

/// The sections, in menu order; the first one is shown on the index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Section {
    Info,
    Logo,
    Theme,
    Fonts,
}

impl Section {
    const ALL: [Section; 4] = [Section::Info, Section::Logo, Section::Theme, Section::Fonts];

    fn id(self) -> &'static str {
        match self {
            Section::Info => "info",
            Section::Logo => "logo",
            Section::Theme => "theme",
            Section::Fonts => "fonts",
        }
    }

    fn from_id(id: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|s| s.id() == id)
    }
}

#[derive(Deserialize)]
struct PageQuery {
    saved: Option<String>,
    theme: Option<String>,
    warn: Option<String>,
}

#[derive(Deserialize)]
struct SiteForm {
    title: String,
    description: String,
    language: String,
    timezone: String,
}

#[derive(Deserialize)]
struct FontsForm {
    heading: String,
    body: String,
    scale: String,
}

#[derive(Deserialize)]
struct Empty {}

/// Notices and errors of the page; each section reads its own.
#[derive(Default)]
pub(super) struct Messages {
    /// Catalog key of the notice of the info or logo section.
    saved: Option<&'static str>,
    site_error: Option<&'static str>,
    /// The values typed in the info form; the stored ones when `None`.
    site_values: Option<SiteValues>,
    image_error: Option<ImageError>,
    fonts_error: Option<&'static str>,
    /// The (heading, body, scale) typed in the fonts form.
    fonts_values: Option<(String, String, String)>,
    theme: themes::Messages,
}

impl Messages {
    /// The Theme section's notices and errors.
    pub(super) fn theme(theme: themes::Messages) -> Self {
        Messages {
            theme,
            ..Messages::default()
        }
    }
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

async fn show_index(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<PageQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    show(
        &state,
        &headers,
        &current,
        &csrf,
        Section::Info,
        true,
        query,
    )
    .await
}

async fn show_section(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<String>,
    Query(query): Query<PageQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let section = Section::from_id(&id).ok_or(AppError::NotFound)?;
    show(&state, &headers, &current, &csrf, section, false, query).await
}

async fn show_fonts(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<PageQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    show(
        &state,
        &headers,
        &current,
        &csrf,
        Section::Fonts,
        false,
        query,
    )
    .await
}

async fn show(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    section: Section,
    index: bool,
    query: PageQuery,
) -> Result<Response, AppError> {
    let locale = super::locale_for(headers, Some(current));
    let saved = match query.saved.as_deref() {
        Some("site") => Some("settings.saved_site"),
        Some("logo") => Some("settings.saved_logo"),
        Some("icon") => Some("settings.saved_icon"),
        Some("logo_removed") => Some("settings.saved_logo_removed"),
        Some("icon_removed") => Some("settings.saved_icon_removed"),
        Some("fonts") => Some("fonts.saved"),
        _ => None,
    };
    let messages = Messages {
        saved,
        theme: themes::Messages::from_query(
            locale,
            query.saved.as_deref(),
            query.theme.as_deref(),
            query.warn.as_deref(),
        ),
        ..Messages::default()
    };
    render(
        state,
        headers,
        current,
        csrf,
        StatusCode::OK,
        section,
        index,
        messages,
    )
    .await
}

async fn to_logo() -> Redirect {
    Redirect::to("/admin/blog/logo")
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
        Ok(()) => Ok(Redirect::to("/admin/blog/info?saved=site").into_response()),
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
            let status = StatusCode::UNPROCESSABLE_ENTITY;
            render(
                &state,
                &headers,
                &current,
                &csrf,
                status,
                Section::Info,
                false,
                messages,
            )
            .await
        }
    }
}

async fn save_fonts(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<FontsForm>,
) -> Result<Response, AppError> {
    let input = services::fonts::FontsInput {
        heading: &form.heading,
        body: &form.body,
        scale: &form.scale,
    };
    match services::fonts::save(&state.db, &current.user, &input).await {
        Ok(()) => Ok(Redirect::to("/admin/blog/fonts?saved=fonts").into_response()),
        Err(err) => {
            let key = super::form_error_key(&err).ok_or(err)?;
            let messages = Messages {
                fonts_error: Some(key),
                fonts_values: Some((form.heading, form.body, form.scale)),
                ..Messages::default()
            };
            let status = StatusCode::UNPROCESSABLE_ENTITY;
            render(
                &state,
                &headers,
                &current,
                &csrf,
                status,
                Section::Fonts,
                false,
                messages,
            )
            .await
        }
    }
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
        let to = format!("/admin/blog/logo?saved={}", kind.as_str());
        return Ok(Redirect::to(&to).into_response());
    };
    let bytes = upload.bytes.as_deref().unwrap_or_default();
    let messages = Messages {
        image_error: Some(image_error(kind, key, &upload.name, bytes)),
        ..Messages::default()
    };
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    render(
        state,
        headers,
        current,
        csrf,
        status,
        Section::Logo,
        false,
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
    Ok(Redirect::to("/admin/blog/logo?saved=logo_removed").into_response())
}

async fn remove_icon(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    site_images::remove(&state.db, &current.user, ImageKind::Icon).await?;
    Ok(Redirect::to("/admin/blog/logo?saved=icon_removed").into_response())
}

/// The Blog page with `section` shown. `index` is the bare `/admin/blog`,
/// where phones show the list of sections instead.
#[allow(clippy::too_many_arguments)]
pub(super) async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    status: StatusCode,
    section: Section,
    index: bool,
    messages: Messages,
) -> Result<Response, AppError> {
    let locale = super::locale_for(headers, Some(current));
    let site = services::settings::site(&state.db).await?;
    let Branding { logo, icon } = site_images::branding(&state.db).await?;
    let installed = services::themes::list(&state.theme_parts()).await?;
    let fonts = services::fonts::choice(&state.db).await?;

    let logo_summary = match (&logo, &icon) {
        (Some(_), Some(_)) => "blog.logo_summary_both",
        (Some(_), None) => "blog.logo_summary_logo",
        (None, Some(_)) => "blog.logo_summary_icon",
        (None, None) => "blog.logo_summary_none",
    };
    let family_name = |family: Option<&crate::render::fonts::Family>| match family {
        Some(family) => family.name.to_string(),
        None => super::text(locale, "fonts.theme_default"),
    };
    let heading = if fonts.heading.is_none() && fonts.body.is_none() {
        family_name(None)
    } else {
        format!(
            "{} / {}",
            family_name(fonts.heading),
            family_name(fonts.body)
        )
    };
    let scale = super::text(locale, &format!("fonts.scale_{}", fonts.scale.code()));
    let summaries = [
        format!(
            "{} · {} · {}",
            site.title,
            super::language_name(site.language.code()),
            site.timezone_name
        ),
        super::text(locale, logo_summary),
        themes::summary(locale, &installed),
        format!("{heading} · {scale}"),
    ];
    let sections: Vec<Value> = Section::ALL
        .iter()
        .zip(summaries)
        .map(|(s, summary)| {
            let title = super::text(locale, &format!("blog.section_{}", s.id()));
            super::section_entry(s.id(), &title, summary)
        })
        .collect();

    let body = match section {
        Section::Info | Section::Logo => {
            let values = messages.site_values.unwrap_or_else(|| SiteValues {
                title: site.title.clone(),
                description: site.description.clone(),
                language: site.language.code().to_string(),
                timezone: site.timezone_name.clone(),
            });
            let image_error = messages.image_error.map(|e| {
                context! {
                    kind => e.kind.as_str(),
                    key => e.key,
                    name => e.name,
                    width => e.size.map(|s| s.0),
                    height => e.size.map(|s| s.1),
                }
            });
            context! {
                saved => messages.saved,
                site_error => messages.site_error,
                site => context! {
                    title => values.title,
                    description => values.description,
                    language => values.language,
                    timezone => values.timezone,
                },
                site_logo => logo.as_ref().map(image_ctx),
                site_icon => icon.as_ref().map(image_ctx),
                image_error => image_error,
            }
        }
        Section::Theme => themes::section(state, locale, &installed, messages.theme).await?,
        Section::Fonts => fonts_context(&fonts, locale, &messages),
    };

    let current_title = super::text(locale, &format!("blog.section_{}", section.id()));
    let page = super::Page {
        template: "blog.html",
        active: "blog",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "more",
            base => Value::from_safe_string("/admin/blog".to_string()),
            sections => sections,
            current => section.id(),
            current_title => current_title,
            index => index,
            ..body
        },
    };
    let html = super::render_page(state, headers, page).await?;
    Ok(csrf.attach((status, html).into_response()))
}

/// What the Fonts section shows: the selects, the size and the preview.
/// A refused form keeps what was typed; the preview follows the selection.
fn fonts_context(saved: &fonts::FontChoice, locale: Locale, messages: &Messages) -> Value {
    let (heading, body, scale) = match &messages.fonts_values {
        Some((h, b, s)) => (h.clone(), b.clone(), s.clone()),
        None => (
            saved.heading.map_or(String::new(), |f| f.name.to_string()),
            saved.body.map_or(String::new(), |f| f.name.to_string()),
            saved.scale.code().to_string(),
        ),
    };
    let groups: Vec<Value> = [
        (fonts::Category::Serif, "fonts.serif"),
        (fonts::Category::Sans, "fonts.sans"),
    ]
    .into_iter()
    .map(|(category, label)| {
        let families: Vec<Value> = fonts::CATALOG
            .iter()
            .filter(|f| f.category == category)
            .map(|f| context! { name => f.name })
            .collect();
        context! { label => super::text(locale, label), families => families }
    })
    .collect();
    let catalog: Vec<serde_json::Value> = fonts::CATALOG
        .iter()
        .map(|f| {
            serde_json::json!({
                "name": f.name,
                "class": f.class,
                "italic": f.faces.iter().any(|face| face.italic),
            })
        })
        .collect();
    let role = |name: &str| {
        let family = fonts::family(name);
        // The theme's own font is previewed as Literata.
        let shown = family.or_else(|| fonts::family("Literata"));
        context! {
            name => shown.map_or("", |f| f.name),
            class => shown.map_or("", |f| f.class),
            italic => shown.is_some_and(|f| f.faces.iter().any(|face| face.italic)),
            default => family.is_none(),
        }
    };
    let scale = fonts::Scale::from_code(&scale).unwrap_or_default();
    context! {
        // Built from a fixed path and a hex hash: nothing to escape.
        fonts_css_url => Value::from_safe_string(saved.stylesheet_url()),
        fonts_error => messages.fonts_error,
        saved => messages.saved,
        fonts_groups => groups,
        fonts_data => serde_json::Value::Array(catalog).to_string(),
        fonts_heading => heading.clone(),
        fonts_body => body.clone(),
        fonts_scale => scale.code(),
        fonts_scales => ["small", "normal", "large"],
        preview_heading => role(&heading),
        preview_body => role(&body),
    }
}

/// A stored image for the logo section.
fn image_ctx(image: &SiteImage) -> Value {
    context! {
        // Built by the server from the kind and a hex hash: nothing to escape.
        url => Value::from_safe_string(image.url()),
        name => image.original_name.as_str(),
        width => image.width,
        height => image.height,
        size => super::settings::size_label(image.size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_round_trip_their_ids() {
        for section in Section::ALL {
            assert_eq!(Section::from_id(section.id()), Some(section));
        }
        assert_eq!(Section::from_id("nope"), None);
        assert_eq!(Section::from_id("Info"), None);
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
