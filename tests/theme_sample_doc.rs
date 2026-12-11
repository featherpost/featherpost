//! The "every block type" sample page of the theme library is pre-rendered:
//! the library ships `sample_doc.html` and `sample_doc_outline.json` next to
//! `sample_doc.json`, because the renderer (`render::doc`) stays in the
//! server. This test keeps the two files equal to what the renderer makes
//! of the JSON. `UPDATE_GOLDEN=1` rewrites them.

use std::collections::BTreeSet;
use std::path::Path;

use featherpost::render::doc;

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/crates/fp-theme/src/theme/");

fn read(name: &str) -> String {
    std::fs::read_to_string(Path::new(DIR).join(name)).unwrap()
}

/// Node and mark types and font families used anywhere in the document.
fn collect(value: &serde_json::Value, types: &mut BTreeSet<String>, fonts: &mut BTreeSet<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(t) = map.get("type").and_then(|t| t.as_str()) {
                types.insert(t.to_string());
            }
            if let Some(f) = map.get("fontFamily").and_then(|f| f.as_str()) {
                fonts.insert(f.to_string());
            }
            map.values().for_each(|v| collect(v, types, fonts));
        }
        serde_json::Value::Array(list) => list.iter().for_each(|v| collect(v, types, fonts)),
        _ => {}
    }
}

#[test]
fn the_pre_rendered_sample_document_is_up_to_date() {
    let rendered = doc::render(&read("sample_doc.json")).unwrap();
    let html = rendered.html.clone();
    let outline = serde_json::to_string_pretty(&rendered.outline).unwrap() + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(Path::new(DIR).join("sample_doc.html"), &html).unwrap();
        std::fs::write(Path::new(DIR).join("sample_doc_outline.json"), &outline).unwrap();
    }
    assert!(
        read("sample_doc.html") == html,
        "sample_doc.html is stale: run with UPDATE_GOLDEN=1"
    );
    assert!(
        read("sample_doc_outline.json") == outline,
        "sample_doc_outline.json is stale: run with UPDATE_GOLDEN=1"
    );
}

#[test]
fn the_sample_document_uses_every_node_mark_and_font() {
    let json: serde_json::Value = serde_json::from_str(&read("sample_doc.json")).unwrap();
    let (mut types, mut fonts) = (BTreeSet::new(), BTreeSet::new());
    collect(&json, &mut types, &mut fonts);
    for name in doc::NODES.iter().chain(doc::MARKS) {
        assert!(types.contains(*name), "{name} is not used");
    }
    for (font, _) in doc::FONTS.iter() {
        assert!(fonts.contains(*font), "{font} is not used");
    }
    let html = read("sample_doc.html");
    for (_, class) in doc::FONTS.iter() {
        assert!(html.contains(class), "{class}");
    }
    assert!(html.contains("<iframe"), "a video embed");
    assert!(html.contains("<th"), "a header cell");
    assert!(read("sample_doc_outline.json").contains("\"id\""));
}

/// Moved from the theme module's tests: the font list is the server's
/// (`render::doc::FONTS`), the stylesheet the built-in theme's.
#[test]
fn every_post_font_has_a_rule_in_the_stylesheet() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/default");
    let css = std::fs::read_to_string(root.join("assets/style.css")).unwrap();
    // Families with files in the theme; the rest are fallback stacks only.
    let shipped = ["Literata", "Be Vietnam Pro", "Inter", "Source Serif 4"];
    for (name, class) in doc::FONTS.iter() {
        // The generated font stylesheet, not the theme, covers the families
        // added with the font catalog.
        if !shipped.contains(name) && !["Lora", "Noto Serif"].contains(name) {
            continue;
        }
        assert!(
            css.contains(&format!(".{class} {{")),
            "no rule for .{class}"
        );
        if shipped.contains(name) {
            assert!(
                css.contains(&format!("font-family: \"{name}\";")),
                "no @font-face for {name}"
            );
        }
    }
}
