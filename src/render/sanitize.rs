//! Second pass over rendered HTML with ammonia, so a bug in the renderer
//! cannot by itself let markup through (docs/security.md §4.5).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use ammonia::Builder;

use crate::render::media_url::parse_media_url;

static CLEANER: LazyLock<Builder<'static>> = LazyLock::new(|| {
    let tag_attributes: HashMap<&str, HashSet<&str>> = [
        ("a", &["href", "rel"][..]),
        ("img", &["src", "alt", "title", "loading"]),
        ("ol", &["start"]),
        ("td", &["colspan", "rowspan"]),
        ("th", &["colspan", "rowspan"]),
        (
            "iframe",
            &[
                "src",
                "title",
                "allowfullscreen",
                "loading",
                "referrerpolicy",
            ],
        ),
        ("span", &["class", "style"]),
        ("mark", &["style"]),
        ("p", &["class"]),
        ("h2", &["class", "id"]),
        ("h3", &["class", "id"]),
        ("h4", &["class"]),
        ("code", &["class"]),
        ("aside", &["class"]),
        ("div", &["class"]),
    ]
    .into_iter()
    .map(|(tag, attrs)| (tag, attrs.iter().copied().collect()))
    .collect();
    let tags = [
        "p",
        "h2",
        "h3",
        "h4",
        "br",
        "hr",
        "blockquote",
        "ul",
        "ol",
        "li",
        "pre",
        "code",
        "table",
        "tbody",
        "tr",
        "th",
        "td",
        "img",
        "aside",
        "div",
        "iframe",
        "strong",
        "em",
        "u",
        "s",
        "a",
        "span",
        "mark",
    ];
    let mut builder = Builder::default();
    builder
        .tags(tags.into_iter().collect())
        .generic_attributes(HashSet::new())
        .tag_attributes(tag_attributes)
        .url_schemes(["http", "https", "mailto"].into_iter().collect())
        .link_rel(None)
        .filter_style_properties(["color", "background-color"].into_iter().collect())
        .attribute_filter(filter_attribute);
    builder
});

/// Remove everything the renderer would never produce.
pub fn clean(html: &str) -> String {
    CLEANER.clean(html).to_string()
}

/// Keep only the class values, image and iframe sources the renderer
/// produces.
fn filter_attribute<'u>(element: &str, attribute: &str, value: &'u str) -> Option<Cow<'u, str>> {
    match attribute {
        "class"
            if !value
                .split_ascii_whitespace()
                .all(|class| allowed_class(element, class)) =>
        {
            None
        }
        "id" if !valid_heading_id(value) => None,
        // Remote images, or the exact URL of a stored one: nothing else
        // relative (the scheme allow-list does not cover relative URLs).
        "src" if element == "img" => {
            let lower = value.get(..8).unwrap_or(value).to_ascii_lowercase();
            let remote = lower.starts_with("http://") || lower.starts_with("https://");
            (remote || parse_media_url(value).is_some()).then_some(Cow::Borrowed(value))
        }
        "src" if element == "iframe" => {
            let embed = value.starts_with("https://www.youtube-nocookie.com/embed/")
                || value.starts_with("https://player.vimeo.com/video/");
            embed.then_some(Cow::Borrowed(value))
        }
        _ => Some(Cow::Borrowed(value)),
    }
}

/// `^h-[a-z0-9-]{1,80}$`: the ids the renderer gives headings, which cannot
/// collide with ids the theme uses.
fn valid_heading_id(id: &str) -> bool {
    id.strip_prefix("h-").is_some_and(|rest| {
        (1..=80).contains(&rest.len())
            && rest
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

fn allowed_class(element: &str, class: &str) -> bool {
    match element {
        "p" | "h2" | "h3" | "h4" => {
            matches!(class, "align-center" | "align-right" | "align-justify")
        }
        "code" => class.strip_prefix("language-").is_some_and(|lang| {
            (1..=20).contains(&lang.len())
                && lang.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'#' | b'-')
                })
        }),
        "aside" => matches!(
            class,
            "callout" | "callout-note" | "callout-tip" | "callout-warning"
        ),
        "div" => class == "embed",
        "span" => crate::render::doc::FONTS
            .iter()
            .any(|(_, font_class)| *font_class == class),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::doc::render;

    #[test]
    fn strips_script_and_handlers() {
        assert_eq!(
            clean(r#"<p onclick="x">a<script>b</script></p>"#),
            "<p>a</p>"
        );
        assert_eq!(clean(r#"<a href="javascript:x">a</a>"#), "<a>a</a>");
        assert_eq!(clean(r#"<style>p{}</style><p>a</p>"#), "<p>a</p>");
    }

    #[test]
    fn keeps_renderer_output() {
        for html in [
            r#"<p class="align-center">a</p>"#,
            r#"<h3 class="align-justify">a</h3>"#,
            r#"<p><a href="https://x.y/" rel="noopener noreferrer">x</a></p>"#,
            r##"<p><a href="/posts/a">x</a> <a href="mailto:a@b.c">m</a> <a href="#top">t</a></p>"##,
            r##"<p><span class="font-lora" style="color:#ff0000">x</span></p>"##,
            r##"<p><mark style="background-color:#fdf0c4">x</mark></p>"##,
            r#"<ol start="3"><li><p>i</p></li></ol>"#,
            r#"<table><tbody><tr><th colspan="2"></th><td rowspan="3">x</td></tr></tbody></table>"#,
            r#"<pre><code class="language-rust">fn a() {}</code></pre>"#,
            r#"<aside class="callout callout-warning"><p>c</p></aside>"#,
            r#"<img src="https://x.y/a.png" alt="a" title="t" loading="lazy">"#,
            r#"<blockquote><p>q<br>r</p></blockquote><hr><ul><li>u</li></ul>"#,
            r#"<p><strong>b</strong><em>i</em><u>u</u><s>s</s><code>c</code></p>"#,
        ] {
            assert_eq!(clean(html), html);
        }
        let embed = render(r#"{"type":"doc","content":[{"type":"embed","attrs":{"provider":"youtube","id":"dQw4w9WgXcQ"}}]}"#)
            .unwrap()
            .html;
        assert!(
            embed.contains(r#"src="https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ""#),
            "{embed}"
        );
        assert_eq!(clean(&embed), embed);
    }

    #[test]
    fn image_sources_are_remote_or_stored_media() {
        let sha = "ab".to_string() + &"0".repeat(62);
        let media = format!(r#"<img src="/media/ab/{sha}.png" alt="a" loading="lazy">"#);
        assert_eq!(clean(&media), media);
        for bad in [
            "/other.png",
            "x.png",
            "/media/../x.png",
            "//evil.example/x.png",
        ] {
            let html = clean(&format!(r#"<img src="{bad}">"#));
            assert!(!html.contains("src="), "{bad}: {html}");
        }
        // Links keep their relative paths.
        assert_eq!(
            clean(r#"<a href="/posts/a">x</a>"#),
            r#"<a href="/posts/a">x</a>"#
        );
    }

    #[test]
    fn drops_foreign_iframe() {
        let html = clean(r#"<iframe src="https://evil.example/"></iframe>"#);
        assert!(!html.contains("evil"), "{html}");
    }

    #[test]
    fn drops_unknown_style_and_classes() {
        assert_eq!(
            clean(r##"<span style="position:fixed;color:#000000">a</span>"##),
            r##"<span style="color:#000000">a</span>"##
        );
        assert_eq!(clean(r#"<p class="evil align-center">a</p>"#), "<p>a</p>");
        assert_eq!(
            clean(r#"<code class="language-a&quot;b">a</code>"#),
            "<code>a</code>"
        );
        assert_eq!(clean(r#"<p style="color:red">a</p>"#), "<p>a</p>");
    }

    #[test]
    fn renderer_runs_the_second_pass() {
        // doc escapes ' as &#39;; the ammonia serialiser writes it plainly,
        // so this output only appears when render() calls clean().
        let html = render(r#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"it's"}]}]}"#)
            .unwrap()
            .html;
        assert_eq!(html, "<p>it's</p>");
    }

    #[test]
    fn sanitizer_drops_foreign_heading_ids() {
        assert_eq!(clean(r#"<h2 id="search">a</h2>"#), "<h2>a</h2>");
        assert_eq!(clean(r#"<h4 id="h-a">a</h4>"#), "<h4>a</h4>");
        assert_eq!(clean(r#"<h2 id="h-A">a</h2>"#), "<h2>a</h2>");
        assert_eq!(clean(r#"<h3 id="h-">a</h3>"#), "<h3>a</h3>");
        assert_eq!(
            clean(r#"<h2 id="h-ok-1">a</h2><h3 id="h-b">b</h3>"#),
            r#"<h2 id="h-ok-1">a</h2><h3 id="h-b">b</h3>"#
        );
    }
}
