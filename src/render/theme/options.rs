//! Theme options: settings a theme declares in `theme.toml` (`[[options]]`)
//! for the site owner to change from the admin, such as an accent colour.
//! Declarations are checked when the theme loads (a bad one refuses the
//! theme); saved values are checked again whenever they are used, and every
//! render gets the resolved map as `options` (docs/themes.md, Options).

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Map, Value as Json};

use super::load::ThemeLoadError;

/// Most options a theme may declare.
pub const MAX_OPTIONS: usize = 30;
/// Longest option key, in characters.
const MAX_KEY_CHARS: usize = 40;
/// Fewest and most choices of a `select` option.
const MIN_CHOICES: usize = 2;
const MAX_CHOICES: usize = 20;
/// Longest `text` value (and `select` choice value), in characters.
pub const MAX_TEXT_CHARS: usize = 200;

/// An option's label in both site languages.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionLabel {
    pub en: String,
    pub vi: String,
}

/// One value of a `select` option.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionChoice {
    pub value: String,
    pub label: OptionLabel,
}

/// The type of an option, with what it needs to check a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptionKind {
    /// `#rrggbb`, stored lowercase.
    Color,
    /// One of the choices' values.
    Select(Vec<OptionChoice>),
    /// `true` or `false`.
    Boolean,
    /// One line of at most [`MAX_TEXT_CHARS`] characters.
    Text,
}

/// An option declared by a theme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionDecl {
    /// `[a-z][a-z0-9_]{0,39}`: the name templates read, `options.<key>`.
    pub key: String,
    pub label: OptionLabel,
    pub kind: OptionKind,
    /// A valid value of `kind` (a JSON string or boolean).
    pub default: Json,
}

/// An `[[options]]` table as written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOption {
    key: String,
    #[serde(rename = "type")]
    kind: String,
    default: toml::Value,
    label: OptionLabel,
    choices: Option<Vec<OptionChoice>>,
}

/// Check the `options` array of `theme.toml`.
pub(super) fn parse(raw: Vec<toml::Value>) -> Result<Vec<OptionDecl>, ThemeLoadError> {
    let err = |message: String| ThemeLoadError::at("theme.toml", message);
    if raw.len() > MAX_OPTIONS {
        return Err(err(format!(
            "a theme may declare at most {MAX_OPTIONS} options, not {}",
            raw.len()
        )));
    }
    let mut keys = HashSet::new();
    let mut decls = Vec::with_capacity(raw.len());
    for (i, value) in raw.into_iter().enumerate() {
        let n = i + 1;
        // Before the key is known to be good, the option is named by number.
        let raw: RawOption = value
            .try_into()
            .map_err(|e: toml::de::Error| err(format!("option {n}: {}", e.message())))?;
        if !valid_key(&raw.key) {
            return Err(err(format!(
                "option {n}: key {:?} must be a lowercase letter then up to {} lowercase letters, digits or '_'",
                raw.key,
                MAX_KEY_CHARS - 1
            )));
        }
        let key = raw.key.clone();
        let decl = check_decl(raw).map_err(|m| err(format!("option {key:?}: {m}")))?;
        if !keys.insert(key.clone()) {
            return Err(err(format!("option {key:?}: the key is declared twice")));
        }
        decls.push(decl);
    }
    Ok(decls)
}

/// `[a-z][a-z0-9_]{0,39}`.
fn valid_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && key.len() <= MAX_KEY_CHARS
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn check_label(label: &OptionLabel) -> Result<(), String> {
    if label.en.trim().is_empty() || label.vi.trim().is_empty() {
        return Err("label needs non-empty en and vi".into());
    }
    Ok(())
}

/// Check one declaration whose key is already known to be good.
fn check_decl(raw: RawOption) -> Result<OptionDecl, String> {
    check_label(&raw.label)?;
    let has_choices = raw.choices.is_some();
    let kind = match raw.kind.as_str() {
        "color" => OptionKind::Color,
        "boolean" => OptionKind::Boolean,
        "text" => OptionKind::Text,
        "select" => {
            let choices = raw
                .choices
                .ok_or("a select option needs choices = [{ value, label }, ...]")?;
            if !(MIN_CHOICES..=MAX_CHOICES).contains(&choices.len()) {
                return Err(format!(
                    "choices: a select option needs {MIN_CHOICES} to {MAX_CHOICES} choices, not {}",
                    choices.len()
                ));
            }
            let mut values = HashSet::new();
            for choice in &choices {
                if choice.value.is_empty() || !valid_text(&choice.value) {
                    return Err(format!(
                        "choice {:?}: the value must be one line of 1 to {MAX_TEXT_CHARS} characters",
                        choice.value
                    ));
                }
                check_label(&choice.label)
                    .map_err(|m| format!("choice {:?}: {m}", choice.value))?;
                if !values.insert(choice.value.as_str()) {
                    return Err(format!(
                        "choice {:?}: the value appears twice",
                        choice.value
                    ));
                }
            }
            OptionKind::Select(choices)
        }
        other => {
            return Err(format!(
                "type {other:?} must be color, select, boolean or text"
            ));
        }
    };
    if has_choices && !matches!(kind, OptionKind::Select(_)) {
        return Err("only a select option has choices".into());
    }
    let default = toml_to_json(raw.default);
    let default = check_value(&kind, &default).ok_or_else(|| match &kind {
        OptionKind::Color => "default must be a colour written #rrggbb".to_string(),
        OptionKind::Select(_) => "default must be one of the choices' values".to_string(),
        OptionKind::Boolean => "default must be true or false".to_string(),
        OptionKind::Text => {
            format!("default must be text of one line, at most {MAX_TEXT_CHARS} characters")
        }
    })?;
    Ok(OptionDecl {
        key: raw.key,
        label: raw.label,
        kind,
        default,
    })
}

/// A TOML scalar as JSON; anything else (a table, a list, a date) becomes
/// `null`, which no option accepts.
fn toml_to_json(value: toml::Value) -> Json {
    match value {
        toml::Value::String(s) => Json::String(s),
        toml::Value::Boolean(b) => Json::Bool(b),
        toml::Value::Integer(i) => Json::from(i),
        _ => Json::Null,
    }
}

/// One line (no control characters) of at most [`MAX_TEXT_CHARS`].
fn valid_text(text: &str) -> bool {
    text.chars().count() <= MAX_TEXT_CHARS && !text.chars().any(char::is_control)
}

/// `#rrggbb` (any case) as lowercase.
fn color(text: &str) -> Option<String> {
    let hex = text.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("#{}", hex.to_ascii_lowercase()))
}

/// `value` as a valid value of `kind` (colours lowercased), else `None`.
fn check_value(kind: &OptionKind, value: &Json) -> Option<Json> {
    match (kind, value) {
        (OptionKind::Color, Json::String(s)) => color(s).map(Json::String),
        (OptionKind::Select(choices), Json::String(s)) => {
            choices.iter().any(|c| c.value == *s).then(|| value.clone())
        }
        (OptionKind::Boolean, Json::Bool(_)) => Some(value.clone()),
        (OptionKind::Text, Json::String(s)) => valid_text(s).then(|| value.clone()),
        _ => None,
    }
}

/// The value of every declared option: `saved[key]` when it is still a
/// valid value, else the default. Keys no longer declared are dropped.
pub(super) fn resolve(decls: &[OptionDecl], saved: &Json) -> Json {
    let map = decls
        .iter()
        .map(|decl| {
            let value = saved
                .get(&decl.key)
                .and_then(|v| check_value(&decl.kind, v))
                .unwrap_or_else(|| decl.default.clone());
            (decl.key.clone(), value)
        })
        .collect::<Map<_, _>>();
    Json::Object(map)
}

/// Check an admin form (field name = option key). An unchecked checkbox
/// sends nothing, so a missing `boolean` field is `false` (and `false`,
/// `off` or `0` are `false` too); any other value is `true`. Text is
/// trimmed. The error names the option and an admin catalog key; fields
/// that are not options (such as the CSRF token) are ignored.
pub(super) fn validate(
    decls: &[OptionDecl],
    form: &[(String, String)],
) -> Result<Json, (String, &'static str)> {
    let mut map = Map::new();
    for decl in decls {
        let field = form
            .iter()
            .find(|(k, _)| *k == decl.key)
            .map(|(_, v)| v.trim());
        let value = match &decl.kind {
            OptionKind::Boolean => Some(Json::Bool(
                field.is_some_and(|v| !matches!(v, "false" | "off" | "0")),
            )),
            kind => field.and_then(|v| check_value(kind, &Json::String(v.to_string()))),
        };
        let value = value.ok_or_else(|| (decl.key.clone(), error_key(&decl.kind)))?;
        map.insert(decl.key.clone(), value);
    }
    Ok(Json::Object(map))
}

/// The admin catalog key explaining a bad value of `kind`.
fn error_key(kind: &OptionKind) -> &'static str {
    match kind {
        OptionKind::Color => "error.theme_option_color",
        OptionKind::Select(_) => "error.theme_option_choice",
        // Booleans always have a value.
        OptionKind::Boolean | OptionKind::Text => "error.theme_option_text",
    }
}

/// Option sets the sample check renders with: the defaults first, then
/// variants that flip every boolean, empty every text and walk every
/// select through its choices, so a template branch that only one value
/// reaches is still rendered. Each comes with a short description of how
/// it differs from the defaults (empty for the defaults).
pub(super) fn sample_variants(decls: &[OptionDecl]) -> Vec<(String, Json)> {
    let defaults = resolve(decls, &Json::Null);
    let flips = decls
        .iter()
        .any(|d| matches!(d.kind, OptionKind::Boolean | OptionKind::Text));
    let widest = decls
        .iter()
        .filter_map(|d| match &d.kind {
            OptionKind::Select(choices) => Some(choices.len()),
            _ => None,
        })
        .max()
        .unwrap_or(1);
    let count = widest.max(if flips { 2 } else { 1 });
    let mut variants = vec![(String::new(), defaults.clone())];
    for step in 1..count {
        let mut values = Map::new();
        let mut changed = Vec::new();
        for decl in decls {
            let value = match &decl.kind {
                OptionKind::Boolean if step % 2 == 1 => {
                    Json::Bool(decl.default != Json::Bool(true))
                }
                OptionKind::Text if step % 2 == 1 => Json::String(String::new()),
                OptionKind::Select(choices) => {
                    let at = choices
                        .iter()
                        .position(|c| Json::String(c.value.clone()) == decl.default)
                        .unwrap_or(0);
                    Json::String(choices[(at + step) % choices.len()].value.clone())
                }
                _ => decl.default.clone(),
            };
            if value != decl.default {
                changed.push(format!("{}={value}", decl.key));
            }
            values.insert(decl.key.clone(), value);
        }
        variants.push((changed.join(", "), Json::Object(values)));
    }
    variants
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use serde_json::json;

    use super::*;
    use crate::render::theme::load::builtin_entries;
    use crate::render::theme::{Theme, ThemeSource};

    const HEAD: &str =
        "name = \"paper\"\nversion = \"1.0.0\"\nfeatherpost = \"1\"\nlicense = \"MIT\"\n";

    fn load(options: &str) -> Result<Theme, ThemeLoadError> {
        let mut files: Vec<(String, Bytes)> = builtin_entries()
            .into_iter()
            .filter(|(p, _)| p != "theme.toml")
            .collect();
        files.push(("theme.toml".into(), Bytes::from(format!("{HEAD}{options}"))));
        Theme::from_entries(files, ThemeSource::Uploaded)
    }

    fn refused(options: &str) -> String {
        let err = load(options).unwrap_err();
        assert_eq!(err.path.as_deref(), Some("theme.toml"), "{err}");
        err.message
    }

    const ALL_KINDS: &str = r##"
[[options]]
key = "accent"
type = "color"
default = "#AABBCC"
label = { en = "Accent colour", vi = "Màu nhấn" }

[[options]]
key = "layout"
type = "select"
default = "list"
label = { en = "Layout", vi = "Bố cục" }
choices = [
  { value = "list", label = { en = "List", vi = "Danh sách" } },
  { value = "grid", label = { en = "Grid", vi = "Lưới" } },
  { value = "cards", label = { en = "Cards", vi = "Thẻ" } },
]

[[options]]
key = "show_toc"
type = "boolean"
default = true
label = { en = "Table of contents", vi = "Mục lục" }

[[options]]
key = "tagline"
type = "text"
default = "Hello"
label = { en = "Tagline", vi = "Khẩu hiệu" }
"##;

    fn option(key: &str, kind: &str, default: &str) -> String {
        format!(
            "[[options]]\nkey = \"{key}\"\ntype = \"{kind}\"\ndefault = {default}\nlabel = {{ en = \"E\", vi = \"V\" }}\n"
        )
    }

    #[test]
    fn builtin_theme_declares_accent_and_show_toc() {
        let theme = Theme::load_builtin().unwrap();
        let options = theme.options();
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].key, "accent");
        assert_eq!(options[0].kind, OptionKind::Color);
        assert_eq!(options[0].default, json!("#15171c"));
        assert_eq!(options[0].label.vi, "Màu nhấn");
        assert_eq!(options[1].key, "show_toc");
        assert_eq!(options[1].kind, OptionKind::Boolean);
        assert_eq!(options[1].default, json!(true));
        assert_eq!(
            theme.resolve_options(&Json::Null),
            json!({ "accent": "#15171c", "show_toc": true })
        );
    }

    #[test]
    fn every_kind_parses() {
        let theme = load(ALL_KINDS).unwrap();
        let options = theme.options();
        let keys: Vec<&str> = options.iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, ["accent", "layout", "show_toc", "tagline"]);
        // Colours are stored lowercase.
        assert_eq!(options[0].default, json!("#aabbcc"));
        let OptionKind::Select(choices) = &options[1].kind else {
            panic!("{:?}", options[1].kind);
        };
        assert_eq!(choices.len(), 3);
        assert_eq!(choices[1].value, "grid");
        assert_eq!(choices[1].label.vi, "Lưới");
        assert_eq!(options[3].kind, OptionKind::Text);
        assert_eq!(options[3].default, json!("Hello"));
    }

    #[test]
    fn a_theme_without_options_has_none() {
        let theme = load("").unwrap();
        assert!(theme.options().is_empty());
        assert_eq!(theme.resolve_options(&Json::Null), json!({}));
    }

    #[test]
    fn bad_declarations_refuse_the_theme() {
        let long = "x".repeat(MAX_TEXT_CHARS + 1);
        let choices = |n: usize| {
            let list: Vec<String> = (0..n)
                .map(|i| format!("{{ value = \"c{i}\", label = {{ en = \"E\", vi = \"V\" }} }}"))
                .collect();
            format!("choices = [{}]\n", list.join(", "))
        };
        let cases: Vec<(String, &str)> = vec![
            (option("Accent", "color", "\"#000000\""), "key"),
            (option("1st", "color", "\"#000000\""), "key"),
            (option(&"a".repeat(41), "color", "\"#000000\""), "key"),
            (option("a-b", "color", "\"#000000\""), "key"),
            (
                format!(
                    "{}{}",
                    option("a", "color", "\"#000000\""),
                    option("a", "text", "\"\"")
                ),
                "twice",
            ),
            (option("a", "colour", "\"#000000\""), "type"),
            (option("a", "color", "\"#00000\""), "#rrggbb"),
            (option("a", "color", "\"red\""), "#rrggbb"),
            (option("a", "color", "\"#00000g\""), "#rrggbb"),
            (option("a", "boolean", "\"true\""), "true or false"),
            (option("a", "text", "1"), "text"),
            (option("a", "text", &format!("\"{long}\"")), "200"),
            (option("a", "text", "\"two\\nlines\""), "one line"),
            (option("a", "select", "\"c0\""), "choices"),
            (
                format!("{}{}", option("a", "select", "\"c0\""), choices(1)),
                "2 to 20",
            ),
            (
                format!("{}{}", option("a", "select", "\"c0\""), choices(21)),
                "2 to 20",
            ),
            (
                format!("{}{}", option("a", "select", "\"zz\""), choices(3)),
                "one of the choices",
            ),
            (
                format!(
                    "{}choices = [{{ value = \"x\", label = {{ en = \"E\", vi = \"V\" }} }}, {{ value = \"x\", label = {{ en = \"E\", vi = \"V\" }} }}]\n",
                    option("a", "select", "\"x\"")
                ),
                "twice",
            ),
            (
                format!(
                    "{}choices = [{{ value = \"\", label = {{ en = \"E\", vi = \"V\" }} }}, {{ value = \"y\", label = {{ en = \"E\", vi = \"V\" }} }}]\n",
                    option("a", "select", "\"y\"")
                ),
                "choice",
            ),
            (
                format!(
                    "{}choices = [{{ value = \"x\", label = {{ en = \"E\", vi = \" \" }} }}, {{ value = \"y\", label = {{ en = \"E\", vi = \"V\" }} }}]\n",
                    option("a", "select", "\"y\"")
                ),
                "label",
            ),
            (
                format!("{}{}", option("a", "boolean", "true"), choices(2)),
                "choices",
            ),
            (
                "[[options]]\nkey = \"a\"\ntype = \"boolean\"\ndefault = true\nlabel = { en = \"E\" }\n"
                    .to_string(),
                "vi",
            ),
            (
                "[[options]]\nkey = \"a\"\ntype = \"boolean\"\ndefault = true\nlabel = { en = \"\", vi = \"V\" }\n"
                    .to_string(),
                "label",
            ),
            (
                "[[options]]\nkey = \"a\"\ntype = \"boolean\"\ndefault = true\n".to_string(),
                "label",
            ),
            (
                "[[options]]\nkey = \"a\"\ntype = \"boolean\"\nlabel = { en = \"E\", vi = \"V\" }\n"
                    .to_string(),
                "default",
            ),
            (
                format!("{}help = \"typo\"\n", option("a", "boolean", "true")),
                "help",
            ),
            (
                (0..=MAX_OPTIONS)
                    .map(|i| option(&format!("o{i}"), "boolean", "true"))
                    .collect(),
                "30",
            ),
            ("options = \"accent\"\n".to_string(), "options"),
        ];
        for (toml, want) in cases {
            let message = refused(&toml);
            assert!(message.contains(want), "{toml}\n=> {message}");
        }
    }

    #[test]
    fn errors_name_the_option() {
        let message = refused(&option("accent", "color", "\"blue\""));
        assert!(message.starts_with("option \"accent\": "), "{message}");
        let message = refused(&option("Bad", "color", "\"#000000\""));
        assert!(message.starts_with("option 1: "), "{message}");
    }

    #[test]
    fn thirty_options_are_allowed() {
        let toml: String = (0..MAX_OPTIONS)
            .map(|i| option(&format!("o{i}"), "boolean", "true"))
            .collect();
        assert_eq!(load(&toml).unwrap().options().len(), MAX_OPTIONS);
    }

    #[test]
    fn resolve_fills_defaults_and_drops_stale_values() {
        let theme = load(ALL_KINDS).unwrap();
        let defaults = json!({
            "accent": "#aabbcc", "layout": "list", "show_toc": true, "tagline": "Hello"
        });
        assert_eq!(theme.resolve_options(&Json::Null), defaults);
        assert_eq!(theme.resolve_options(&json!("junk")), defaults);
        assert_eq!(theme.resolve_options(&json!({})), defaults);
        let saved = json!({
            "accent": "#ABCDEF",
            "layout": "grid",
            "show_toc": false,
            "tagline": "Bonjour",
            "removed": "x",
        });
        assert_eq!(
            theme.resolve_options(&saved),
            json!({ "accent": "#abcdef", "layout": "grid", "show_toc": false, "tagline": "Bonjour" })
        );
        // Values that are no longer valid fall back to the default.
        let stale = json!({
            "accent": "red",
            "layout": "masonry",
            "show_toc": "no",
            "tagline": "a\nb",
        });
        assert_eq!(theme.resolve_options(&stale), defaults);
        let long = "x".repeat(MAX_TEXT_CHARS + 1);
        assert_eq!(theme.resolve_options(&json!({ "tagline": long })), defaults);
        assert_eq!(theme.resolve_options(&json!({ "show_toc": 0 })), defaults);
    }

    fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn validate_accepts_a_good_form() {
        let theme = load(ALL_KINDS).unwrap();
        let values = theme
            .validate_options(&form(&[
                ("_csrf", "token"),
                ("accent", "#ABCDEF"),
                ("layout", "cards"),
                ("show_toc", "on"),
                ("tagline", "  Xin chào  "),
            ]))
            .unwrap();
        assert_eq!(
            values,
            json!({ "accent": "#abcdef", "layout": "cards", "show_toc": true, "tagline": "Xin chào" })
        );
        // An unchecked checkbox is not sent: false.
        let values = theme
            .validate_options(&form(&[
                ("accent", "#000000"),
                ("layout", "list"),
                ("tagline", ""),
            ]))
            .unwrap();
        assert_eq!(values["show_toc"], json!(false));
        assert_eq!(values["tagline"], json!(""));
        let values = theme
            .validate_options(&form(&[
                ("accent", "#000000"),
                ("layout", "list"),
                ("show_toc", "false"),
                ("tagline", ""),
            ]))
            .unwrap();
        assert_eq!(values["show_toc"], json!(false));
    }

    #[test]
    fn validate_names_the_bad_field() {
        let theme = load(ALL_KINDS).unwrap();
        let good = [
            ("accent", "#000000"),
            ("layout", "list"),
            ("show_toc", "on"),
            ("tagline", "ok"),
        ];
        let long = "x".repeat(MAX_TEXT_CHARS + 1);
        let cases: &[(&str, Option<&str>, &str)] = &[
            ("accent", Some("blue"), "error.theme_option_color"),
            ("accent", Some("#12345"), "error.theme_option_color"),
            ("accent", None, "error.theme_option_color"),
            ("layout", Some("masonry"), "error.theme_option_choice"),
            ("layout", None, "error.theme_option_choice"),
            ("tagline", Some("a\nb"), "error.theme_option_text"),
            ("tagline", Some(long.as_str()), "error.theme_option_text"),
            ("tagline", None, "error.theme_option_text"),
        ];
        for &(key, value, want) in cases {
            let mut pairs: Vec<(&str, &str)> =
                good.iter().copied().filter(|(k, _)| *k != key).collect();
            if let Some(value) = value {
                pairs.push((key, value));
            }
            let err = theme.validate_options(&form(&pairs)).unwrap_err();
            assert_eq!(err, (key.to_string(), want), "{key} = {value:?}");
            assert!(
                crate::render::i18n::translate(crate::render::i18n::Locale::En, want).is_some()
                    && crate::render::i18n::translate(crate::render::i18n::Locale::Vi, want)
                        .is_some(),
                "{want} missing from the admin catalogs"
            );
        }
    }

    #[test]
    fn sample_variants_reach_every_value() {
        let theme = load(ALL_KINDS).unwrap();
        let variants = sample_variants(theme.options());
        assert_eq!(variants[0].0, "");
        assert_eq!(variants[0].1, theme.resolve_options(&Json::Null));
        let seen =
            |key: &str| -> Vec<Json> { variants.iter().map(|(_, v)| v[key].clone()).collect() };
        for layout in ["list", "grid", "cards"] {
            assert!(seen("layout").contains(&json!(layout)), "{layout}");
        }
        assert!(seen("show_toc").contains(&json!(false)));
        assert!(seen("tagline").contains(&json!("")));
        // Every variant is itself a valid set of values.
        for (desc, values) in &variants[1..] {
            assert!(!desc.is_empty());
            assert_eq!(&theme.resolve_options(values), values, "{desc}");
        }
        assert!(
            variants[1].0.contains("show_toc=false"),
            "{}",
            variants[1].0
        );

        let builtin = Theme::load_builtin().unwrap();
        let variants = sample_variants(builtin.options());
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[1].1["show_toc"], json!(false));
        assert_eq!(sample_variants(&[]).len(), 1);
    }
}
