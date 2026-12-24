//! Blog › Theme as the page shows it: the theme cards, the notices and
//! the options form of the theme being served, and the section's summary.
//! The routes and the forms are in `themes.rs`.

use minijinja::{Value, context};

use super::themes::{Messages, cache_version};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::{self, Locale};
use crate::services::themes::{self, InstalledTheme, THEME_ZIP_MAX};
use fp_theme::{BUILTIN_NAME, OptionDecl, OptionKind};

/// How a theme key reads on the page: the built-in theme's name, or
/// `name version`.
pub(super) fn label(locale: Locale, key: &str) -> String {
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
        store => state.cfg.theme_store,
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
