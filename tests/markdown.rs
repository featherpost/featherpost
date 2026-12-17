//! Golden fixtures for the Markdown importer: `tests/fixtures/markdown/*.md`
//! converted to `*.json` (the editor document). Each golden must also go
//! through `render::doc::render` without losing a block, and load in the
//! editor schema (`web/test/import_fixtures.test.mjs`).
//!
//! `UPDATE_GOLDEN=1 cargo test --test markdown` rewrites the goldens; read
//! every changed line against the mapping table before keeping it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use featherpost::render::doc;
use featherpost::render::front_matter::{Format, Warning};
use featherpost::render::markdown::{self, Converted, ImageRef, Options, Resolved};
use serde_json::Value;
use sha2::Digest;

const FIXTURES: &[&str] = &[
    "basic",
    "gfm",
    "obsidian",
    "front-matter-yaml",
    "front-matter-toml",
    "raw-html",
    "vietnamese",
];

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/markdown")
}

/// Remote images stay remote; names with "missing" are missing; other
/// png/jpg/gif/webp names are "stored" under a URL made from the name.
fn resolve(img: &ImageRef) -> Resolved {
    let missing = || Resolved::Missing {
        reference: img.src.to_string(),
    };
    if img.src.starts_with("https://") || img.src.starts_with("http://") {
        return Resolved::Src(img.src.to_string());
    }
    let ext = match img
        .src
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
    {
        Some(e) if e == "jpeg" || e == "jpg" => "jpg".to_string(),
        Some(e) if ["png", "gif", "webp"].contains(&e.as_str()) => e,
        _ => return missing(),
    };
    if img.src.contains("missing") {
        return missing();
    }
    let sha: String = sha2::Sha256::digest(img.src.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Resolved::Src(format!("/media/{}/{sha}.{ext}", &sha[..2]))
}

fn convert(name: &str) -> Converted {
    let md = std::fs::read(dir().join(format!("{name}.md"))).unwrap();
    let label = |path: &str| format!("Missing image: {path}");
    markdown::convert(
        &md,
        &mut resolve,
        &Options {
            missing_label: &label,
            leading_h1_is_title: false,
        },
    )
    .unwrap()
}

/// Node counts by type, and the HTML tag each type renders as.
fn count_nodes(v: &Value, counts: &mut BTreeMap<String, usize>) {
    if let Some(t) = v["type"].as_str() {
        *counts.entry(t.to_string()).or_default() += 1;
    }
    for child in v["content"].as_array().into_iter().flatten() {
        count_nodes(child, counts);
    }
}

fn count_tags(html: &str, tag: &str) -> usize {
    html.match_indices(&format!("<{tag}"))
        .filter(|(i, _)| {
            let next = html[i + tag.len() + 1..].chars().next();
            matches!(next, Some('>' | ' '))
        })
        .count()
}

fn html_tags(node: &str) -> &'static [&'static str] {
    match node {
        "paragraph" => &["p"],
        "heading" => &["h2", "h3", "h4"],
        "blockquote" => &["blockquote"],
        "bulletList" => &["ul"],
        "orderedList" => &["ol"],
        "listItem" => &["li"],
        "codeBlock" => &["pre"],
        "table" => &["table"],
        "tableRow" => &["tr"],
        "tableHeader" => &["th"],
        "tableCell" => &["td"],
        "image" => &["img"],
        "callout" => &["aside"],
        "horizontalRule" => &["hr"],
        "hardBreak" => &["br"],
        _ => &[],
    }
}

#[test]
fn goldens() {
    let update = std::env::var_os("UPDATE_GOLDEN").is_some();
    for name in FIXTURES {
        let converted = convert(name);
        let path = dir().join(format!("{name}.json"));
        let pretty = serde_json::to_string_pretty(&converted.doc).unwrap() + "\n";
        if update {
            std::fs::write(&path, &pretty).unwrap();
        }
        let golden: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|e| panic!("{name}.json: {e}"));
        assert_eq!(
            converted.doc, golden,
            "{name}: output differs from the golden"
        );

        // Rendered without loss: every block of the JSON is in the HTML.
        let rendered = doc::render(&golden.to_string()).unwrap();
        let mut counts = BTreeMap::new();
        count_nodes(&golden, &mut counts);
        for (node, n) in &counts {
            let tags = html_tags(node);
            if tags.is_empty() {
                continue;
            }
            let found: usize = tags.iter().map(|t| count_tags(&rendered.html, t)).sum();
            assert_eq!(
                found, *n,
                "{name}: {node} ×{n} rendered as {found}\n{}",
                rendered.html
            );
        }
    }
}

#[test]
fn basic_fixture_details() {
    let c = convert("basic");
    assert_eq!(c.title.as_deref(), Some("A first post"));
    assert_eq!(c.front.format, None);
    assert_eq!(
        c.links_external,
        ["https://example.com/", "https://example.org/ref"]
    );
    assert_eq!(c.links_dropped, ["notes/other.md"]);
    assert_eq!(c.raw_html_removed, 0);
    assert!(!c.invalid_utf8);
}

#[test]
fn gfm_fixture_details() {
    let c = convert("gfm");
    assert_eq!(c.title, None);
    assert_eq!(
        c.links_external,
        ["https://example.com/path", "https://example.net"]
    );
}

#[test]
fn obsidian_fixture_details() {
    let c = convert("obsidian");
    assert_eq!(c.title.as_deref(), Some("Trip notes"));
    assert_eq!(c.links_dropped, ["Linked note", "Other note"]);
}

#[test]
fn front_matter_fixtures() {
    let c = convert("front-matter-yaml");
    let fm = &c.front;
    assert_eq!(fm.format, Some(Format::Yaml));
    assert_eq!(c.title.as_deref(), Some("Notes: a YAML front matter"));
    assert_eq!(fm.slug.as_deref(), Some("yaml-notes"));
    assert_eq!(fm.tags, ["rust", "web dev", "Blog"]);
    assert_eq!(
        fm.summary.as_deref(),
        Some("A summary written as a folded block scalar.")
    );
    assert_eq!(fm.date.as_deref(), Some("2024-05-06 08:30"));
    assert_eq!(fm.ignored, ["draft", "author"]);
    assert!(fm.warnings.is_empty());

    let c = convert("front-matter-toml");
    let fm = &c.front;
    assert_eq!(fm.format, Some(Format::Toml));
    assert_eq!(c.title.as_deref(), Some("TOML front matter"));
    assert_eq!(fm.tags, ["toml", "hugo"]);
    assert_eq!(fm.summary.as_deref(), Some("From Hugo."));
    assert_eq!(fm.date.as_deref(), Some("2023-12-31T10:00:00+07:00"));
    assert_eq!(fm.ignored, ["layout", "params"]);
    assert!(!fm.warnings.contains(&Warning::Malformed));
}

#[test]
fn raw_html_fixture_details() {
    let c = convert("raw-html");
    // span ×2, kbd ×2, div block, comment, script block.
    assert_eq!(c.raw_html_removed, 7);
    assert_eq!(c.links_dropped, ["javascript:alert(1)"]);
    let html = doc::render(&c.doc.to_string()).unwrap().html;
    assert!(!html.contains("script") && !html.contains("<span") && !html.contains("<div"));
}

#[test]
fn vietnamese_fixture_details() {
    let c = convert("vietnamese");
    assert_eq!(c.title.as_deref(), Some("Bài viết tiếng Việt"));
    let json = c.doc.to_string();
    use unicode_normalization::is_nfc;
    assert!(is_nfc(&json));
    assert!(json.contains("Giới thiệu") && json.contains("ộ."));
    let rendered = doc::render(&json).unwrap();
    let ids: Vec<&str> = rendered.outline.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, ["h-gioi-thieu", "h-tieng-viet-co-dau"]);
}
