//! A theme's static files: hashed, with stylesheet `url(...)` references
//! pointed at the hashed URLs.

use bytes::Bytes;

use super::error::ThemeLoadError;
use super::load::utf8;
use super::render::ThemeAsset;

/// Hash every asset and point stylesheet `url("...")` references at the
/// hashed URLs (other files first, so a stylesheet's own hash covers the
/// URLs it contains). Bytes are shared, not copied, except stylesheets.
pub(super) fn load_assets(
    theme: &str,
    files: Vec<(String, &'static str, Bytes)>,
) -> Result<Vec<ThemeAsset>, ThemeLoadError> {
    let mut assets = Vec::new();
    let mut stylesheets = Vec::new();
    for (path, content_type, bytes) in files {
        if path.ends_with(".css") {
            stylesheets.push((path, content_type, bytes));
        } else {
            assets.push(ThemeAsset::new(path, content_type, bytes));
        }
    }
    for (path, content_type, bytes) in stylesheets {
        let css = utf8(&format!("assets/{path}"), &bytes)?;
        let css = rewrite_css_urls(&css, theme, &assets);
        assets.push(ThemeAsset::new(
            path,
            content_type,
            Bytes::from(css.into_bytes()),
        ));
    }
    Ok(assets)
}

/// Point every `url(...)` in `css` that names a theme asset at the asset's
/// hashed URL. Quoted with `"` or `'`, or not quoted at all; `data:`,
/// `http(s):`, `//` and `#` references and unknown paths stay as written.
fn rewrite_css_urls(css: &str, theme: &str, assets: &[ThemeAsset]) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("url(") {
        let (before, after) = rest.split_at(start + "url(".len());
        out.push_str(before);
        let Some(close) = after.find(')') else {
            rest = after;
            break;
        };
        let inner = after[..close].trim();
        let target = inner
            .strip_prefix('"')
            .and_then(|i| i.strip_suffix('"'))
            .or_else(|| inner.strip_prefix('\'').and_then(|i| i.strip_suffix('\'')))
            .unwrap_or(inner);
        let external = ["data:", "http:", "https:", "//", "#"]
            .iter()
            .any(|prefix| target.to_ascii_lowercase().starts_with(prefix));
        match assets.iter().find(|a| !external && a.path == target) {
            Some(asset) => out.push_str(&format!(
                "\"/assets/{theme}/{}/{}\"",
                asset.hash8, asset.path
            )),
            None => out.push_str(&after[..close]),
        }
        rest = &after[close..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(path: &str, hash8: &str) -> ThemeAsset {
        ThemeAsset {
            path: path.to_string(),
            content_type: "font/woff2",
            bytes: Bytes::new(),
            hash8: hash8.to_string(),
        }
    }

    #[test]
    fn css_urls_are_rewritten_in_every_quoting_form() {
        let assets = [asset("fonts/a.woff2", "11111111")];
        let hashed = r#"url("/assets/t/11111111/fonts/a.woff2")"#;
        for src in [
            r#"url("fonts/a.woff2")"#,
            "url('fonts/a.woff2')",
            "url(fonts/a.woff2)",
            "url( fonts/a.woff2 )",
        ] {
            let css = format!("a {{ src: {src} format(\"woff2\"); }}");
            assert_eq!(
                rewrite_css_urls(&css, "t", &assets),
                format!("a {{ src: {hashed} format(\"woff2\"); }}"),
                "{src}"
            );
        }
    }

    #[test]
    fn css_urls_that_are_not_theme_assets_stay() {
        let assets = [asset("fonts/a.woff2", "11111111")];
        let css = r##"a { b: url(data:image/png;base64,AAAA) url("https://x.example/a.woff2")
            url('//x.example/a') url(#frag) url(HTTP://x.example/a) url(fonts/missing.woff2) url(unclosed"##;
        assert_eq!(rewrite_css_urls(css, "t", &assets), css);
    }
}
