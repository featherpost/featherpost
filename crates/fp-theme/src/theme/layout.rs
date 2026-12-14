//! The files a theme may hold, sorted by path (manifest, catalogs,
//! templates, assets, an ignored README or LICENSE), and the rule that
//! keeps scripts out of its templates.

use super::error::line_of;

/// What a theme file is, by its path.
pub(super) enum Kind {
    Manifest,
    Locale(&'static str),
    /// A template, by its name below `templates/`.
    Template(String),
    /// A static file: path below `assets/` and content type.
    Asset(String, &'static str),
    /// Top-level `README*` and `LICENSE*`: accepted, not loaded.
    Ignored,
}

/// Sort a theme file by its path, or say why it is not allowed.
pub(super) fn classify(path: &str) -> Result<Kind, String> {
    if path.to_ascii_lowercase().ends_with(".js") {
        return Err("JavaScript files are not allowed in a theme".into());
    }
    let valid = !path.is_empty()
        && !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."));
    if !valid {
        return Err("not a valid path".into());
    }
    if path == "theme.toml" {
        return Ok(Kind::Manifest);
    }
    if let Some(lang) = path.strip_prefix("locales/") {
        return match lang {
            "en.toml" => Ok(Kind::Locale("en")),
            "vi.toml" => Ok(Kind::Locale("vi")),
            _ => Err("only locales/en.toml and locales/vi.toml are allowed".into()),
        };
    }
    if let Some(name) = path.strip_prefix("templates/") {
        let stem = name
            .rsplit('/')
            .next()
            .and_then(|f| f.strip_suffix(".html"));
        return match stem {
            Some(stem) if !stem.is_empty() => Ok(Kind::Template(name.to_string())),
            _ => Err("only .html files are allowed under templates/".into()),
        };
    }
    if let Some(asset) = path.strip_prefix("assets/") {
        // `asset_url()` returns the path unescaped, so keep it URL-safe.
        if !asset
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
        {
            return Err("asset paths may only use letters, digits, `.`, `_`, `-` and `/`".into());
        }
        return match content_type(asset) {
            Some(ty) => Ok(Kind::Asset(asset.to_string(), ty)),
            None => Err(
                "file type not allowed under assets/ (css, woff2, svg, png, jpg, webp, txt)".into(),
            ),
        };
    }
    if !path.contains('/') && (path.starts_with("README") || path.starts_with("LICENSE")) {
        return Ok(Kind::Ignored);
    }
    Err("file not allowed in a theme".into())
}

/// Content type of a theme asset by extension; `None` for anything else.
fn content_type(path: &str) -> Option<&'static str> {
    let (stem, ext) = path.rsplit_once('.')?;
    if stem.is_empty() || stem.ends_with('/') {
        return None;
    }
    Some(match ext {
        "css" => "text/css; charset=utf-8",
        "woff2" => "font/woff2",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "webp" => "image/webp",
        "txt" => "text/plain; charset=utf-8",
        _ => return None,
    })
}

/// Find an event-handler attribute such as `onclick=` in template source;
/// returns its line and name.
///
/// The rule, deliberately simple and free of regexes: inside a tag (after a
/// `<` and before the next `>`), a whitespace, `/`, `"` or `'` byte followed
/// by `on` (any ASCII case), one or more ASCII letters, optional ASCII
/// whitespace and `=`. It does not parse HTML or the template language, so
/// odd templates can trip it (a `<` in text opens a "tag" until the next
/// `>`); a normal `onclick="…"`, `ONLOAD = x` or `"x"onerror=y` is always
/// caught.
fn event_handler(src: &str) -> Option<(u32, &str)> {
    let b = src.as_bytes();
    let mut in_tag = false;
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'<' => in_tag = true,
            b'>' => in_tag = false,
            c if in_tag && (c.is_ascii_whitespace() || matches!(c, b'/' | b'"' | b'\'')) => {
                let start = i + 1;
                let Some(head) = b.get(start..start + 2) else {
                    continue;
                };
                if !head.eq_ignore_ascii_case(b"on") {
                    continue;
                }
                let mut end = start + 2;
                while b.get(end).is_some_and(u8::is_ascii_alphabetic) {
                    end += 1;
                }
                if end == start + 2 {
                    continue;
                }
                let mut eq = end;
                while b.get(eq).is_some_and(u8::is_ascii_whitespace) {
                    eq += 1;
                }
                if b.get(eq) == Some(&b'=') {
                    return Some((line_of(src, start), &src[start..end]));
                }
            }
            _ => {}
        }
    }
    None
}

/// Refuse template source that could run a script: a `<script` element
/// (ASCII case ignored) or an event-handler attribute ([`event_handler`]).
/// The error carries the line and the reason.
pub(super) fn check_template_source(src: &str) -> Result<(), (u32, String)> {
    if let Some(at) = src.to_ascii_lowercase().find("<script") {
        return Err((
            line_of(src, at),
            "<script> is not allowed; themes may not run scripts".into(),
        ));
    }
    if let Some((line, name)) = event_handler(src) {
        return Err((
            line,
            format!(
                "the event-handler attribute {name}= is not allowed; themes may not run scripts"
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_handler_rule() {
        for bad in [
            "<a onclick=x>",
            "<a ONCLICK = x>",
            "<a\tonload\n=x>",
            "<a b=\"c\" onfocus='x'>",
        ] {
            assert!(event_handler(bad).is_some(), "{bad}");
        }
        for good in [
            "<p>Click on= here, online=yes</p>",
            "<a data-on=\"x\" aria-label=\"turn on\">",
            "<a href=\"/on\">on</a>",
            "<a class=\"button\">",
            "<a on=x>",
            "<a once>",
            "on click = x",
        ] {
            assert!(event_handler(good).is_none(), "{good}");
        }
    }
}
