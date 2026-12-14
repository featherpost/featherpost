//! Names in an upload, the entry file and its kind, and the Markdown
//! bundle unpacked into the session. Blocking code.

use std::collections::HashSet;
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::Context;
use fp_theme::archive;
use unicode_normalization::UnicodeNormalization;

use crate::render::markdown::MD_FILE_MAX;
use crate::services::ServiceError;
use crate::services::html_posts::HTML_ZIP_LIMITS;
use crate::services::media::IMAGE_MAX;
use crate::services::posts::MAX_TITLE_CHARS;

use super::session::Unpacked;
use super::{Kind, MARKDOWN_BUNDLE_EXTENSIONS};

/// The file name of an upload, without any folder a browser may send.
pub(super) fn base_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name).trim()
}

/// The lower-case extension of a path (`""` when it has none).
pub(super) fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

pub(super) fn is_markdown(path: &str) -> bool {
    matches!(extension(path).as_str(), "md" | "markdown")
}

pub(super) fn is_html(path: &str) -> bool {
    matches!(extension(path).as_str(), "html" | "htm")
}

pub(super) fn is_image_name(path: &str) -> bool {
    matches!(
        extension(path).as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp"
    )
}

/// The kind an entry file gives.
pub(super) fn kind_of(entry: &str) -> Kind {
    if is_html(entry) {
        Kind::Html
    } else {
        Kind::Markdown
    }
}

/// The file name without its extension, at most 200 characters.
pub(super) fn stem(name: &str) -> String {
    let name = base_name(name);
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    };
    stem.trim().chars().take(MAX_TITLE_CHARS).collect()
}

/// The file name a single Markdown upload is kept under in `files/`.
pub(super) fn entry_name(upload_name: &str) -> String {
    let name: String = base_name(upload_name)
        .nfc()
        .map(|c| if c.is_control() || c == ':' { '_' } else { c })
        .collect();
    if name.starts_with('.') || name.is_empty() {
        "post.md".to_string()
    } else {
        name
    }
}

/// A listing without the paths equal to an earlier one but for case
/// (archive order kept).
pub(super) fn without_case_twins(paths: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|p| seen.insert(p.to_lowercase()))
        .collect()
}

/// Every Markdown and HTML file of a listing, sorted: the entry choices.
pub(super) fn candidates(paths: &[String]) -> Vec<String> {
    let mut out: Vec<String> = paths
        .iter()
        .filter(|p| is_markdown(p) || is_html(p))
        .cloned()
        .collect();
    out.sort();
    out
}

/// The kind and entry file of a zip from its file list, and whether the
/// rule had to pick among several files. `None` when it has neither
/// Markdown nor HTML files.
pub(super) fn choose_entry(paths: &[String]) -> Option<(Kind, String, bool)> {
    let mut sorted: Vec<&String> = paths.iter().collect();
    sorted.sort();
    let at_root = |p: &&&String| !p.contains('/');
    let stem_is = |p: &str, want: &str| {
        p.rsplit_once('.')
            .is_some_and(|(s, _)| s.eq_ignore_ascii_case(want))
    };
    // 2. index.html at the root: HTML.
    for index in ["index.html", "index.htm"] {
        if let Some(p) = sorted.iter().filter(at_root).find(|p| p.as_str() == index) {
            return Some((Kind::Html, p.to_string(), false));
        }
    }
    for index in ["index.html", "index.htm"] {
        if let Some(p) = sorted
            .iter()
            .filter(at_root)
            .find(|p| p.eq_ignore_ascii_case(index))
        {
            return Some((Kind::Html, p.to_string(), false));
        }
    }
    // 3. Markdown.
    let md: Vec<&String> = sorted.iter().copied().filter(|p| is_markdown(p)).collect();
    if !md.is_empty() {
        for want in ["index", "readme"] {
            if let Some(p) = md
                .iter()
                .filter(|p| !p.contains('/'))
                .find(|p| stem_is(p, want))
            {
                return Some((Kind::Markdown, p.to_string(), false));
            }
        }
        let root: Vec<&&String> = md.iter().filter(|p| !p.contains('/')).collect();
        return Some(match (root.len(), md.len()) {
            (1, _) => (Kind::Markdown, root[0].to_string(), false),
            (0, 1) => (Kind::Markdown, md[0].to_string(), false),
            (0, _) => (Kind::Markdown, md[0].to_string(), true),
            _ => (Kind::Markdown, root[0].to_string(), true),
        });
    }
    // 4. HTML without an index page.
    let html: Vec<&String> = sorted.iter().copied().filter(|p| is_html(p)).collect();
    let root: Vec<&&String> = html.iter().filter(|p| !p.contains('/')).collect();
    match (root.len(), html.len()) {
        (_, 0) => None,
        (1, _) => Some((Kind::Html, root[0].to_string(), false)),
        (0, n) => Some((Kind::Html, html[0].to_string(), n > 1)),
        _ => Some((Kind::Html, root[0].to_string(), true)),
    }
}

/// Write at most `cap` bytes of `reader` to `target` (folders created).
fn write_capped(target: &Path, reader: &mut dyn Read, cap: u64) -> anyhow::Result<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let mut file = std::fs::File::create(target)
        .with_context(|| format!("cannot write {}", target.display()))?;
    std::io::copy(&mut reader.take(cap), &mut file)
        .with_context(|| format!("cannot write {}", target.display()))?;
    Ok(())
}

/// Unpack the Markdown files and images of the zip at `upload` into
/// `files_dir`; other files are skipped and listed. A Markdown file keeps
/// at most one byte past [`MD_FILE_MAX`] and an image one byte past
/// [`IMAGE_MAX`], enough for the checks to refuse them. A path equal to an
/// earlier one but for case is skipped, so the result does not depend on
/// the file system.
pub(super) fn unpack_markdown(upload: &Path, files_dir: &Path) -> Result<Unpacked, ServiceError> {
    std::fs::create_dir_all(files_dir)
        .with_context(|| format!("cannot create {}", files_dir.display()))?;
    let file =
        std::fs::File::open(upload).with_context(|| format!("cannot open {}", upload.display()))?;
    let (mut files, mut skipped) = (Vec::new(), Vec::new());
    let mut seen = HashSet::new();
    archive::visit_zip(BufReader::new(file), &HTML_ZIP_LIMITS, |path, reader| {
        if !MARKDOWN_BUNDLE_EXTENSIONS.contains(&extension(path).as_str())
            || !seen.insert(path.to_lowercase())
        {
            skipped.push(path.to_string());
            return Ok::<(), ServiceError>(());
        }
        let cap = if is_markdown(path) {
            MD_FILE_MAX as u64 + 1
        } else {
            IMAGE_MAX + 1
        };
        write_capped(&files_dir.join(path), reader, cap)?;
        files.push(path.to_string());
        Ok(())
    })?;
    skipped.sort();
    Ok(Unpacked { files, skipped })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn entry_rules() {
        let pick = |list: &[&str]| choose_entry(&paths(list));
        assert_eq!(
            pick(&["index.html", "README.md"]),
            Some((Kind::Html, "index.html".into(), false))
        );
        assert_eq!(
            pick(&["Index.HTM", "a.md"]),
            Some((Kind::Html, "Index.HTM".into(), false))
        );
        assert_eq!(
            pick(&["a.md", "index.md", "README.md"]),
            Some((Kind::Markdown, "index.md".into(), false))
        );
        assert_eq!(
            pick(&["a.md", "readme.MD"]),
            Some((Kind::Markdown, "readme.MD".into(), false))
        );
        assert_eq!(
            pick(&["sub/only.markdown", "x.png"]),
            Some((Kind::Markdown, "sub/only.markdown".into(), false))
        );
        assert_eq!(
            pick(&["b/x.md", "a/y.md"]),
            Some((Kind::Markdown, "a/y.md".into(), true))
        );
        assert_eq!(
            pick(&["b.html", "a.html"]),
            Some((Kind::Html, "a.html".into(), true))
        );
        assert_eq!(
            pick(&["pages/a.html"]),
            Some((Kind::Html, "pages/a.html".into(), false))
        );
        assert_eq!(pick(&["a.txt", "b.png"]), None);
    }
}
