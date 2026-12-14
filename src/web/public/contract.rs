//! The values of the theme contract built from server data
//! (docs/themes.md): URLs, covers, post items and tag references.

use minijinja::{Value, context};

use crate::config::Config;
use crate::services::media_html::Cover;
use crate::services::posts::PostListItem;

/// A URL for an `href`. Callers must pass server-built paths and URLs only
/// (a path they assembled, or the base URL from the configuration), never a
/// URL a visitor or author supplied: a `javascript:` or other absolute URL
/// would pass through unchanged. Escaping would turn every `/` into
/// `&#x2f;`, so a URL with none of `< > " '`, whitespace or control
/// characters is passed as is, with only `&` written as `&amp;` (a query
/// string); anything else is escaped like other text.
pub(super) fn url(text: String) -> Value {
    if text
        .chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '\'') || c.is_whitespace() || c.is_control())
    {
        Value::from(text)
    } else {
        Value::from_safe_string(text.replace('&', "&amp;"))
    }
}

/// `Cover` of the contract: `{ url, width, height, alt, srcset,
/// share_url }`. `srcset` is empty when the image has no variants;
/// `share_url` is absolute (on `base`), for `og:image`.
pub(super) fn cover_value(cover: &Cover, base: &str) -> Value {
    context! {
        url => url(cover.url()),
        width => cover.img.width,
        height => cover.img.height,
        alt => cover.alt.as_str(),
        // Built from a checked media path: digits, letters, `/ - . , ` only.
        srcset => Value::from_safe_string(cover.srcset()),
        share_url => url(format!("{base}{}", cover.share_url())),
    }
}

/// A post in a list (`PostItem` of the contract). An HTML post without a
/// summary shows the excerpt of its current version instead. `base` is
/// the blog's absolute URL (for the cover's `share_url`).
pub(super) fn post_item(cfg: &Config, base: &str, item: &PostListItem) -> Value {
    let slug = item.slug.as_deref().unwrap_or_default();
    let html = match (&item.html_version, &item.html_entry) {
        (Some(version), Some(entry)) if item.kind == "html" => {
            html_ref(cfg, item.id, *version, entry, &item.display_mode)
        }
        _ => Value::from(()),
    };
    context! {
        title => item.title.as_str(),
        summary => item.summary_or_excerpt(),
        url => url(format!("/posts/{slug}")),
        published_at => item.published_at.as_deref().unwrap_or_default(),
        reading_minutes => item.reading_minutes,
        tags => item.tags.iter().map(|t| tag_ref(&t.name, &t.slug)).collect::<Vec<_>>(),
        kind => item.kind.as_str(),
        html => html,
        cover => item
            .cover_json
            .as_deref()
            .and_then(Cover::from_json)
            .map(|cover| cover_value(&cover, base)),
    }
}

/// `post.html` / `PostItem.html` of the contract: `{ url, mode }`, the
/// public URL of the current version's entry page and the display mode.
fn html_ref(cfg: &Config, post_id: i64, version: i64, entry: &str, mode: &str) -> Value {
    context! {
        url => url(crate::web::pages::page_url(cfg, post_id, version, entry)),
        mode => mode,
    }
}

/// `TagRef` of the contract.
pub(super) fn tag_ref(name: &str, slug: &str) -> Value {
    context! { name => name, slug => slug, url => tag_url(slug) }
}

/// `TagCount` of the contract.
pub(super) fn tag_count(name: &str, slug: &str, count: i64) -> Value {
    context! { name => name, slug => slug, url => tag_url(slug), count => count }
}

fn tag_url(slug: &str) -> Value {
    url(format!("/tags/{slug}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_urls_are_not_escaped() {
        assert!(url("/posts/a-b".into()).is_safe());
        assert!(url("http://localhost:8080/".into()).is_safe());
        assert!(!url("/x\"><b>".into()).is_safe());
        assert!(!url("/a b".into()).is_safe());
        assert_eq!(url("/s?q=a&page=2".into()).to_string(), "/s?q=a&amp;page=2");
    }
}
