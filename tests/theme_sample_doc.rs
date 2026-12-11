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

fn read_theme(path: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(root.join(path)).unwrap()
}

/// The app's generated stylesheet declares every face and every `.font-*`
/// class, so the built-in theme ships none of them.
#[test]
fn the_default_theme_ships_no_fonts_and_reads_the_variables() {
    let css = read_theme("themes/default/assets/style.css");
    assert!(!css.contains("@font-face"));
    assert!(!css.contains(".font-literata"));
    for (_, class) in doc::FONTS.iter() {
        assert!(
            !css.contains(&format!(".{class} {{")),
            "the app provides .{class}"
        );
    }
    assert!(css.contains("var(--font-heading,"));
    assert!(css.contains("var(--font-body,"));
    assert!(css.contains("var(--font-scale, 1)"));
    assert!(css.contains("--ui: \"Be Vietnam Pro\""));
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("themes/default/assets");
    assert!(!root.join("fonts").exists());
    let toml = read_theme("themes/default/theme.toml");
    assert!(!toml.contains("version = \"1.0.0\""));
}

#[test]
fn the_starter_theme_reads_the_variables() {
    let css = read_theme("crates/fp-theme-kit/starter/assets/style.css");
    for var in ["--font-heading", "--font-body", "--font-scale"] {
        assert!(css.contains(&format!("var({var},")), "{var}");
    }
    assert!(!css.contains("@font-face"));
}
