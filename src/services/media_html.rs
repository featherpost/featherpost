//! Responsive attributes for the images of a text post's HTML. Only the
//! exact form `render::doc` writes, `<img src="/media/<path>"`, is touched;
//! the attributes are added right after `src`. Feeds and HTML posts do
//! not go through here.

use std::collections::HashMap;

use crate::db::Db;
use crate::repo;
use crate::services::ServiceError;
use crate::services::media::{media_url, valid_media_path, variant_path};

const IMG: &str = "<img src=\"/media/";
const SIZES: &str = "(max-width: 760px) 100vw, 760px";

/// What the attributes of one image are made from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImgInfo {
    pub width: u32,
    pub height: u32,
    /// `(width, height)` of each variant, ascending.
    pub variants: Vec<(u32, u32)>,
}

/// The `<img src="/media/…"` tag at the start of `s` (after the prefix is
/// known to match): the media path and the length up to and including the
/// closing quote of `src`.
fn tag_at(s: &str) -> Option<(&str, usize)> {
    let rest = s.strip_prefix(IMG)?;
    let end = rest.find('"')?;
    Some((&rest[..end], IMG.len() + end + 1))
}

/// Paths of the `<img src="/media/…"` tags in `html`, in order, with
/// repeats removed.
pub(crate) fn media_srcs(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find(IMG) {
        rest = &rest[at..];
        match tag_at(rest) {
            Some((path, len)) => {
                if valid_media_path(path) && !out.iter().any(|p| p == path) {
                    out.push(path.to_string());
                }
                rest = &rest[len..];
            }
            None => break,
        }
    }
    out
}

/// `html` with `width`, `height` and, when there are variants, `srcset`,
/// `sizes` and `decoding` added to each known image.
pub(crate) fn enrich(html: &str, info: &HashMap<String, ImgInfo>) -> String {
    let mut out = String::with_capacity(html.len() + 256);
    let mut rest = html;
    while let Some(at) = rest.find(IMG) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some((path, len)) = tag_at(rest) else {
            break;
        };
        out.push_str(&rest[..len]);
        if let Some(img) = info.get(path) {
            out.push_str(&format!(
                " width=\"{}\" height=\"{}\"",
                img.width, img.height
            ));
            if !img.variants.is_empty() {
                let mut srcset: Vec<String> = img
                    .variants
                    .iter()
                    .map(|(w, _)| format!("{} {w}w", media_url(&variant_path(path, *w))))
                    .collect();
                srcset.push(format!("{} {}w", media_url(path), img.width));
                out.push_str(&format!(
                    " srcset=\"{}\" sizes=\"{SIZES}\" decoding=\"async\"",
                    srcset.join(", ")
                ));
            }
        }
        rest = &rest[len..];
    }
    out.push_str(rest);
    out
}

/// [`enrich`] with the sizes read from the media table; `html` as it is
/// when it has no media image.
pub(crate) async fn enrich_body(db: &Db, html: String) -> Result<String, ServiceError> {
    let paths = media_srcs(&html);
    if paths.is_empty() {
        return Ok(html);
    }
    let rows = repo::media::by_paths(&db.read, &paths).await?;
    let info: HashMap<String, ImgInfo> = rows
        .into_iter()
        .filter(|(_, r)| r.width > 0 && r.height > 0)
        .map(|(path, r)| {
            let variants = r
                .variants
                .as_deref()
                .and_then(|json| serde_json::from_str::<Vec<serde_json::Value>>(json).ok())
                .unwrap_or_default()
                .iter()
                .filter_map(|v| {
                    let w = u32::try_from(v.get("w")?.as_u64()?).ok()?;
                    let h = u32::try_from(v.get("h")?.as_u64()?).ok()?;
                    Some((w, h))
                })
                .collect();
            let img = ImgInfo {
                width: r.width as u32,
                height: r.height as u32,
                variants,
            };
            (path, img)
        })
        .collect();
    Ok(enrich(&html, &info))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stored original named by a hash of `c` repeated.
    fn path(c: char) -> String {
        format!("{c}{c}/{}.jpg", c.to_string().repeat(64))
    }

    fn info(variants: Vec<(u32, u32)>) -> HashMap<String, ImgInfo> {
        HashMap::from([(
            path('a'),
            ImgInfo {
                width: 3000,
                height: 2000,
                variants,
            },
        )])
    }

    #[test]
    fn adds_the_responsive_attributes() {
        let a = path('a');
        let stem = a.strip_suffix(".jpg").unwrap();
        let html = format!(r#"<p><img src="/media/{a}" alt="x" loading="lazy"></p>"#);
        let got = enrich(&html, &info(vec![(640, 427), (1280, 853), (1920, 1280)]));
        assert_eq!(
            got,
            format!(
                r#"<p><img src="/media/{a}" width="3000" height="2000" srcset="/media/{stem}-640.webp 640w, /media/{stem}-1280.webp 1280w, /media/{stem}-1920.webp 1920w, /media/{a} 3000w" sizes="(max-width: 760px) 100vw, 760px" decoding="async" alt="x" loading="lazy"></p>"#
            )
        );
    }

    #[test]
    fn no_variants_gives_only_the_size() {
        let a = path('a');
        let got = enrich(
            &format!(r#"<img src="/media/{a}" loading="lazy">"#),
            &info(vec![]),
        );
        assert_eq!(
            got,
            format!(r#"<img src="/media/{a}" width="3000" height="2000" loading="lazy">"#)
        );
    }

    #[test]
    fn other_images_are_left_alone() {
        let (a, b) = (path('a'), path('b'));
        let html = format!(
            r#"<img src="/media/{b}"><img src="https://x.test/a.jpg"><p>&lt;img src="/media/{a}"</p>"#
        );
        assert_eq!(enrich(&html, &info(vec![(640, 427)])), html);
        assert_eq!(media_srcs(&html), vec![b]);
    }

    #[test]
    fn collects_each_path_once() {
        let a = path('a');
        let html = format!(
            r#"<img src="/media/{a}"><img src="/media/{a}"><img src="/media/../x"><img src="/media/"#
        );
        assert_eq!(media_srcs(&html), vec![a]);
    }
}
