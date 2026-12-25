//! The reader's choice between a light and a dark page: what the form of a
//! theme's button sends and how a page learns the choice (the
//! `color_scheme` variable of docs/themes.md §5). The server and the theme
//! kit's dev server share it.

use minijinja::{Value, context};

/// Where the form of a theme's light/dark button posts to.
pub const COLOR_SCHEME_PATH: &str = "/color-scheme";

/// Longest `back` path followed.
const MAX_BACK: usize = 2048;

/// The ground a reader chose. A reader who never chose has none: the page
/// follows the device, or whatever the theme starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorScheme {
    Light,
    Dark,
}

impl ColorScheme {
    pub fn code(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// The `color_scheme` variable: `{ current, action, back }`. `back` is the
/// page to return to, written as the caller writes URLs. A page whose policy
/// sends no form (a preview) has no `action`.
pub fn color_scheme_value(current: Option<ColorScheme>, back: Value, can_choose: bool) -> Value {
    context! {
        current => current.map(ColorScheme::code),
        action => can_choose.then(|| Value::from_safe_string(COLOR_SCHEME_PATH.to_string())),
        back => back,
    }
}

/// What the button's form sent: the choice, if it is one, and the page to
/// return to.
pub fn read_choice(fields: &[(String, String)]) -> (Option<ColorScheme>, &str) {
    let first = |name: &str| {
        fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    (
        first("scheme").and_then(ColorScheme::from_code),
        back_path(first("back").unwrap_or_default()),
    )
}

/// `back` when it is a path on this site, else the home page. `//host` and
/// `/\host` lead to another site, and a browser drops tabs and line breaks
/// before it reads a URL, so only visible ASCII without `\` passes.
fn back_path(back: &str) -> &str {
    let own = back.starts_with('/')
        && !back.starts_with("//")
        && back.len() <= MAX_BACK
        && back.bytes().all(|b| b.is_ascii_graphic() && b != b'\\')
        && back.split('?').next() != Some(COLOR_SCHEME_PATH);
    if own { back } else { "/" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_of_this_site_are_followed() {
        for own in [
            "/",
            "/posts/a-b",
            "/search?q=ha+noi&page=2",
            "/tags/x/page/2",
        ] {
            assert_eq!(back_path(own), own);
        }
        let long = format!("/{}", "a".repeat(MAX_BACK));
        for other in [
            "",
            "posts",
            "//evil.example",
            "/\\evil.example",
            "/\t/evil.example",
            "/a\r\nSet-Cookie: x=y",
            "/é",
            "https://evil.example/",
            "javascript:alert(1)",
            "/color-scheme",
            "/color-scheme?x",
            &long,
        ] {
            assert_eq!(back_path(other), "/", "{other:?}");
        }
    }

    #[test]
    fn the_form_is_read() {
        let form = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(
            read_choice(&form(&[("back", "/tags"), ("scheme", "dark")])),
            (Some(ColorScheme::Dark), "/tags")
        );
        assert_eq!(read_choice(&form(&[("scheme", "DARK")])), (None, "/"));
        assert_eq!(read_choice(&[]), (None, "/"));
    }
}
