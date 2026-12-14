//! Blog › Fonts: the heading and body fonts and the text size, with a
//! preview. The section is drawn by `blog.rs`.

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::{Value, context};
use serde::Deserialize;

use super::blog::{Messages, Section, render};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::fonts;
use crate::render::i18n::Locale;
use crate::services;
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser};

#[derive(Deserialize)]
pub(super) struct FontsForm {
    heading: String,
    body: String,
    scale: String,
}

pub(super) async fn save_fonts(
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

/// What the Fonts section shows: the selects, the size and the preview.
/// A refused form keeps what was typed; the preview follows the selection.
pub(super) fn fonts_context(
    saved: &fonts::FontChoice,
    locale: Locale,
    messages: &Messages,
) -> Value {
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
