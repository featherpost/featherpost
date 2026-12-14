//! Blog: what readers see of the blog, one section at a time. Blog info
//! (name, description, language, time zone), Logo, icon and cover, Theme (see
//! `themes.rs`) and Fonts. The info and image forms keep posting to their
//! `/admin/settings/…` addresses.
//!
//! This file holds the routes, the sections and the page; the forms of
//! Logo, icon and cover are in `blog_logo.rs`, those of Fonts in `blog_fonts.rs`,
//! and the Theme section in `themes.rs` and `themes_section.rs`.

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use super::blog_fonts::{fonts_context, save_fonts};
use super::blog_logo::{
    ImageError, image_ctx, remove_cover, remove_icon, remove_logo, save_cover_position,
    upload_cover, upload_icon, upload_logo,
};
use super::themes;
use super::themes_section;
use crate::app::AppState;
use crate::error::AppError;
use crate::services;
use crate::services::site_images::{self, Branding};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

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
        .route(
            "/admin/settings/cover",
            get(to_logo)
                .post(upload_cover)
                .layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route(
            "/admin/settings/cover/remove",
            get(to_logo).post(remove_cover),
        )
        .route(
            "/admin/settings/cover/position",
            get(to_logo).post(save_cover_position),
        )
}

/// Request body limit of an image upload. Files over
/// [`ImageKind::max_bytes`](site_images::ImageKind::max_bytes) are refused, but the rest of the body is read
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

    pub(super) fn id(self) -> &'static str {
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

/// Notices and errors of the page; each section reads its own.
#[derive(Default)]
pub(super) struct Messages {
    /// Catalog key of the notice of the info or logo section.
    pub(super) saved: Option<&'static str>,
    pub(super) site_error: Option<&'static str>,
    /// The values typed in the info form; the stored ones when `None`.
    pub(super) site_values: Option<SiteValues>,
    pub(super) image_error: Option<ImageError>,
    pub(super) fonts_error: Option<&'static str>,
    /// The (heading, body, scale) typed in the fonts form.
    pub(super) fonts_values: Option<(String, String, String)>,
    pub(super) theme: themes::Messages,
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

pub(super) struct SiteValues {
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
        Some("cover") => Some("settings.saved_cover"),
        Some("cover_removed") => Some("settings.saved_cover_removed"),
        Some("cover_position") => Some("settings.saved_cover_position"),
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
    let Branding {
        logo,
        icon,
        cover,
        cover_position,
    } = site_images::branding(&state.db).await?;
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
        format!(
            "{} · {}",
            super::text(locale, logo_summary),
            super::text(
                locale,
                if cover.is_some() {
                    "blog.cover_summary_set"
                } else {
                    "blog.cover_summary_none"
                }
            )
        ),
        themes_section::summary(locale, &installed),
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
                site_cover => cover.as_ref().map(image_ctx),
                cover_position => cover_position.as_str(),
                cover_positions => site_images::CoverPosition::ALL.map(|p| p.as_str()),
                image_error => image_error,
            }
        }
        Section::Theme => {
            themes_section::section(state, locale, &installed, messages.theme).await?
        }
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
}
