//! The kit page at `/_kit`: the preview's settings (site language,
//! branding, the reader's light/dark choice, theme options), kept in memory
//! only, and the form that changes them.

use axum::extract::{Form, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use fp_theme::color_scheme::read_choice;
use fp_theme::{ColorScheme, MAX_TEXT_CHARS, OptionKind, SiteLanguage, Theme};

use super::pages;
use super::reload::{Loading, report_problem};
use super::serve::page_response;
use super::server::Shared;

/// The policy of the kit page (it has a form).
const KIT_CSP: &str =
    "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'";

/// The settings of the preview, kept in memory only.
#[derive(Debug, Clone)]
pub struct Settings {
    pub language: SiteLanguage,
    /// Whether the sample site has a logo, an icon and a cover.
    pub branding: bool,
    /// The page a reader chose with the theme's button; none before that.
    pub scheme: Option<ColorScheme>,
    /// Option values; resolved against the theme before each render.
    pub options: serde_json::Value,
}

impl Settings {
    /// `en, branding on, dark, options: flag=true`.
    pub(super) fn describe(&self, theme: Option<&Theme>) -> String {
        let mut text = format!(
            "{}, branding {}",
            self.language.code(),
            if self.branding { "on" } else { "off" }
        );
        if let Some(scheme) = self.scheme {
            text.push_str(", ");
            text.push_str(scheme.code());
        }
        if let Some(theme) = theme
            && !theme.options().is_empty()
        {
            let values = theme.resolve_options(&self.options);
            let list: Vec<String> = theme
                .options()
                .iter()
                .map(|d| format!("{}={}", d.key, value_text(&values[&d.key])))
                .collect();
            text.push_str(", options: ");
            text.push_str(&list.join(", "));
        }
        text
    }
}

pub(super) async fn kit(State(shared): State<Shared>) -> Response {
    let (loaded, settings) = shared.current().await;
    kit_response(StatusCode::OK, &loaded, &settings, None)
}

fn kit_response(
    status: StatusCode,
    loaded: &Loading,
    settings: &Settings,
    notice: Option<&str>,
) -> Response {
    let problem;
    let theme = match loaded {
        Ok(loaded) => Ok(&loaded.theme),
        Err(report) => {
            problem = report_problem(report);
            Err(&problem)
        }
    };
    page_response(status, KIT_CSP, pages::kit_page(theme, settings, notice))
}

/// `/_kit/set`: change the language, the branding and option values (all
/// or nothing), then `303` to `/_kit`; a bad value gets a `400` kit page
/// naming the field.
pub(super) async fn kit_set(
    State(shared): State<Shared>,
    Query(fields): Query<Vec<(String, String)>>,
) -> Response {
    let (loaded, settings) = shared.current().await;
    let theme = loaded.as_ref().ok().map(|l| &l.theme);
    match apply(theme, &settings, &fields) {
        Ok(next) => {
            shared.dev.lock().await.settings = next;
            (StatusCode::SEE_OTHER, [(header::LOCATION, "/_kit")]).into_response()
        }
        Err(notice) => kit_response(StatusCode::BAD_REQUEST, &loaded, &settings, Some(&notice)),
    }
}

/// `POST /color-scheme`: the theme's light/dark button. The blog keeps the
/// choice in a cookie; here it is a setting like the others.
pub(super) async fn choose_scheme(
    State(shared): State<Shared>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    let (scheme, back) = read_choice(&fields);
    if scheme.is_some() {
        shared.dev.lock().await.settings.scheme = scheme;
    }
    (
        StatusCode::SEE_OTHER,
        [(header::LOCATION, back.to_string())],
    )
        .into_response()
}

/// `true`/`on`/`1` or `false`/`off`/`0`.
fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "true" | "on" | "1" => Some(true),
        "false" | "off" | "0" => Some(false),
        _ => None,
    }
}

fn value_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The settings after the form `fields`: `lang`, `branding`, `scheme` and
/// `opt.<key>`. Options not in the form keep their value. Option values
/// are checked by [`Theme::validate_options`], the admin's own check.
fn apply(
    theme: Option<&Theme>,
    current: &Settings,
    fields: &[(String, String)],
) -> Result<Settings, String> {
    let mut next = current.clone();
    let mut changed: Vec<(&str, &str)> = Vec::new();
    for (name, value) in fields {
        match name.as_str() {
            "lang" => {
                next.language = SiteLanguage::from_code(value)
                    .ok_or_else(|| format!("lang: {value:?} is not a site language (en or vi)"))?;
            }
            "branding" => {
                next.branding = parse_bool(value)
                    .ok_or_else(|| format!("branding: expects on or off, not {value:?}"))?;
            }
            "scheme" => {
                next.scheme = match value.as_str() {
                    "auto" => None,
                    code => Some(ColorScheme::from_code(code).ok_or_else(|| {
                        format!("scheme: expects auto, light or dark, not {value:?}")
                    })?),
                };
            }
            _ => {
                if let Some(key) = name.strip_prefix("opt.") {
                    changed.push((key, value));
                }
                // Other fields are not settings and are ignored.
            }
        }
    }
    if changed.is_empty() {
        return Ok(next);
    }
    let Some(theme) = theme else {
        return Err("the theme did not load, so its options cannot be set".to_string());
    };
    let values = theme.resolve_options(&current.options);
    let mut form: Vec<(String, String)> = theme
        .options()
        .iter()
        .map(|d| (d.key.clone(), value_text(&values[&d.key])))
        .collect();
    for (key, value) in changed {
        let Some(decl) = theme.options().iter().find(|d| d.key == key) else {
            return Err(format!("option {key:?}: the theme declares no such option"));
        };
        let value = if decl.kind == OptionKind::Boolean {
            // The admin's form is a checkbox (any value is on); here a
            // typo must not silently mean `true`.
            match parse_bool(value) {
                Some(on) => on.to_string(),
                None => {
                    return Err(format!(
                        "option {key:?}: expects true or false, not {value:?}"
                    ));
                }
            }
        } else {
            value.to_string()
        };
        if let Some(slot) = form.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value;
        }
    }
    next.options = theme.validate_options(&form).map_err(|(key, code)| {
        let why = match code {
            "theme_option_color" => "expects a colour like #15171c".to_string(),
            "theme_option_choice" => "is not one of its choices".to_string(),
            _ => format!("expects one line of at most {MAX_TEXT_CHARS} characters"),
        };
        format!("option {key:?}: {why}")
    })?;
    Ok(next)
}
