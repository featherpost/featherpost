//! The theme's string catalogs and `t()`: both languages with the same
//! keys, `{name}` placeholders filled in one pass, and missing keys
//! remembered (and logged) once each, up to a cap.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;

use minijinja::value::Kwargs;
use minijinja::{Error, ErrorKind, State, Value};

use super::error::ThemeLoadError;
use super::filters::site_language;
use crate::dates::SiteLanguage;

/// The most missing `t()` keys one theme remembers (and logs).
pub const MAX_MISSING: usize = 1000;

/// Longer missing keys are neither kept nor logged.
pub(super) const MAX_MISSING_KEY: usize = 200;

/// The theme's strings in both site languages.
pub(super) struct Catalogs {
    pub(super) en: HashMap<String, String>,
    pub(super) vi: HashMap<String, String>,
    /// Missing keys already logged, so each is logged once.
    pub(super) missing: Mutex<HashSet<(&'static str, String)>>,
}

impl Catalogs {
    pub(super) fn parse(en: &str, vi: &str) -> Result<Self, ThemeLoadError> {
        let catalog = |path: &str, src: &str| {
            toml::from_str::<HashMap<String, String>>(src)
                .map_err(|e| ThemeLoadError::toml(path, src, &e))
        };
        let en = catalog("locales/en.toml", en)?;
        let vi = catalog("locales/vi.toml", vi)?;
        let en_keys: BTreeSet<&String> = en.keys().collect();
        let vi_keys: BTreeSet<&String> = vi.keys().collect();
        if en_keys != vi_keys {
            let diff: Vec<&&String> = en_keys.symmetric_difference(&vi_keys).collect();
            return Err(ThemeLoadError::at(
                "locales/vi.toml",
                format!("keys differ from locales/en.toml: {diff:?}"),
            ));
        }
        Ok(Self {
            en,
            vi,
            missing: Mutex::new(HashSet::new()),
        })
    }

    /// `true` the first time this `(language, key)` is reported missing.
    /// At most [`MAX_MISSING`] keys are kept: a template that passes a
    /// visitor's text to `t()` must not grow memory for ever. Past the cap
    /// nothing more is logged.
    pub(super) fn first_missing(&self, language: &'static str, key: &str) -> bool {
        let mut missing = self.missing.lock().unwrap_or_else(|p| p.into_inner());
        if missing.len() >= MAX_MISSING || key.len() > MAX_MISSING_KEY {
            return false;
        }
        missing.insert((language, key.to_string()))
    }

    /// `t(key, name=value, ...)`: the string for `key` in the site language
    /// with `{name}` replaced; a missing key renders as the key itself.
    pub(super) fn t(&self, state: &State, key: &str, args: Kwargs) -> Result<String, Error> {
        let lang = site_language(state)?;
        let catalog = match lang {
            SiteLanguage::En => &self.en,
            SiteLanguage::Vi => &self.vi,
        };
        let Some(text) = catalog.get(key) else {
            if self.first_missing(lang.code(), key) {
                tracing::warn!(key, language = lang.code(), "missing theme string");
            }
            return Ok(key.to_string());
        };
        let text = fill(text, |name| {
            if args.has(name) {
                Ok(Some(args.get::<Value>(name)?.to_string()))
            } else {
                Ok(None)
            }
        })
        .map_err(|err| err.with_source(KeyContext(key.to_string())))?;
        // A value no placeholder asked for is a typo in the template.
        args.assert_all_used()
            .map_err(|err| err.with_source(KeyContext(key.to_string())))?;
        Ok(text)
    }
}

/// Names the catalog key in a `t()` error.
#[derive(Debug)]
struct KeyContext(String);

impl std::fmt::Display for KeyContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "in theme string {:?}", self.0)
    }
}

impl std::error::Error for KeyContext {}

/// Replace every `{name}` (lowercase letters, digits, `_`) in `text` with
/// `value(name)`, in one pass: a value is never searched for placeholders
/// itself. A placeholder without a value is an error. Braces around
/// anything else are kept as written.
pub(super) fn fill(
    text: &str,
    value: impl Fn(&str) -> Result<Option<String>, Error>,
) -> Result<String, Error> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name = after.find('}').map(|close| &after[..close]).filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        });
        match name {
            Some(name) => {
                let filled = value(name)?.ok_or_else(|| {
                    Error::new(
                        ErrorKind::MissingArgument,
                        format!("no value for placeholder {{{name}}}"),
                    )
                })?;
                out.push_str(&filled);
                rest = &after[name.len() + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}
