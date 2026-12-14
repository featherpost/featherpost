//! Tests of the renderer, through [`render`](super::render).

use serde_json::Value;

use super::*;

fn doc(content: &str) -> String {
    format!(r#"{{"type":"doc","content":[{content}]}}"#)
}
fn para(inner: &str) -> String {
    format!(r#"{{"type":"paragraph","content":[{inner}]}}"#)
}
fn text(t: &str) -> String {
    format!(
        r#"{{"type":"text","text":{}}}"#,
        serde_json::to_string(t).unwrap()
    )
}
fn marked(t: &str, marks: &str) -> String {
    format!(
        r#"{{"type":"text","text":{},"marks":[{marks}]}}"#,
        serde_json::to_string(t).unwrap()
    )
}
fn link(href: &str) -> String {
    let href = serde_json::to_string(href).unwrap();
    render(&doc(&para(&marked(
        "x",
        &format!(r#"{{"type":"link","attrs":{{"href":{href}}}}}"#),
    ))))
    .unwrap()
    .html
}
fn node(json: &str) -> String {
    render(&doc(json)).unwrap().html
}

fn heading(level: u8, t: &str) -> String {
    format!(
        r#"{{"type":"heading","attrs":{{"level":{level}}},"content":[{}]}}"#,
        text(t)
    )
}

fn headings(items: &[(u8, &str)]) -> Rendered {
    let nodes: Vec<String> = items.iter().map(|(l, t)| heading(*l, t)).collect();
    render(&doc(&nodes.join(","))).unwrap()
}

#[test]
fn headings_get_ids_and_outline() {
    let r = headings(&[
        (2, "Giới thiệu"),
        (3, "WAL"),
        (2, "Giới thiệu"),
        (4, "Deep"),
    ]);
    assert!(r.html.contains(r#"<h2 id="h-gioi-thieu">"#), "{}", r.html);
    assert!(r.html.contains(r#"<h3 id="h-wal">"#));
    assert!(r.html.contains(r#"<h2 id="h-gioi-thieu-2">"#));
    assert!(r.html.contains("<h4>Deep</h4>"));
    assert_eq!(
        r.outline.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        ["h-gioi-thieu", "h-wal", "h-gioi-thieu-2"]
    );
    assert_eq!((r.outline[1].level, r.outline[1].text.as_str()), (3, "WAL"));
}

#[test]
fn heading_without_slug_text_gets_numbered_id() {
    let r = headings(&[(2, "!!!"), (2, "???")]);
    assert_eq!(
        r.outline.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        ["h-section-1", "h-section-2"]
    );
    assert!(r.html.contains(r#"<h2 id="h-section-1">"#));
}

#[test]
fn long_heading_ids_stay_valid() {
    let long = "a".repeat(200);
    let r = headings(&[(2, &long), (2, &long)]);
    for h in &r.outline {
        assert!(h.id.len() <= 82, "{}", h.id);
    }
    assert_ne!(r.outline[0].id, r.outline[1].id);
    assert!(r.html.contains(&format!(r#"id="{}""#, r.outline[1].id)));
}

#[test]
fn editor_font_list_matches_the_catalog() {
    // The editor page builds `data-fonts` from the catalog, and the
    // editor stylesheet carries a rule for every family in it.
    let renderer: Vec<&str> = FONTS.iter().map(|(name, _)| *name).collect();
    let catalog: Vec<&str> = crate::render::fonts::CATALOG
        .iter()
        .map(|f| f.name)
        .collect();
    assert_eq!(renderer, catalog);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let css = std::fs::read_to_string(root.join("web/src/editor.css")).unwrap();
    for name in catalog {
        assert!(
            css.contains(&format!("[style*=\"font-family: {name}\"]")),
            "{name}"
        );
    }
    let template = std::fs::read_to_string(root.join("templates/admin/editor.html")).unwrap();
    assert!(template.contains("data-fonts=\"{{ fonts_data }}\""));
}

#[test]
fn nested_heading_ids_match_the_outline() {
    let nested = format!(
        r#"{{"type":"heading","attrs":{{"level":2}},"content":[{},{}]}}"#,
        text("outer "),
        heading(3, "inner")
    );
    let r = render(&doc(&format!("{nested},{}", heading(2, "inner")))).unwrap();
    let ids: Vec<&str> = r.outline.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids.len(), 2, "{ids:?} {}", r.html);
    for part in r.html.split(r#" id=""#).skip(1) {
        let id = part.split('"').next().unwrap();
        assert!(ids.contains(&id), "{id} not in outline {ids:?}: {}", r.html);
    }
    assert_eq!(r.html.matches(" id=\"").count(), ids.len(), "{}", r.html);
}

#[test]
fn heading_ids_stay_bounded_with_many_duplicates() {
    let long = "a".repeat(200);
    let items: Vec<(u8, &str)> = (0..1_100).map(|_| (2, long.as_str())).collect();
    let r = headings(&items);
    let mut seen = std::collections::HashSet::new();
    for h in &r.outline {
        assert!(h.id.len() <= 82, "{} ({})", h.id, h.id.len());
        assert!(seen.insert(h.id.clone()), "duplicate {}", h.id);
    }
    assert_eq!(seen.len(), 1_100);
}

#[test]
fn word_count_counts_whitespace_tokens() {
    let r = render(&doc(&para(&text("Một hai  ba\nbốn")))).unwrap();
    assert_eq!(r.word_count, 4);
    assert_eq!(render(&doc("")).unwrap().word_count, 0);
}

#[test]
fn paragraph_and_marks() {
    let r = render(&doc(&para(&marked(
        "a<b",
        r#"{"type":"bold"},{"type":"italic"}"#,
    ))))
    .unwrap();
    assert_eq!(r.html, "<p><strong><em>a&lt;b</em></strong></p>");
    assert_eq!(r.text, "a<b");
}

#[test]
fn heading_levels_are_clamped() {
    assert_eq!(
        node(&format!(
            r#"{{"type":"heading","attrs":{{"level":1}},"content":[{}]}}"#,
            text("t")
        )),
        r#"<h2 id="h-t">t</h2>"#
    );
    assert_eq!(
        node(&format!(
            r#"{{"type":"heading","attrs":{{"level":6}},"content":[{}]}}"#,
            text("t")
        )),
        "<h4>t</h4>"
    );
}

#[test]
fn link_schemes() {
    for bad in [
        "javascript:alert(1)",
        " JaVaScRiPt:x",
        "data:text/html,x",
        "//evil.example",
        "vbscript:x",
        "java\tscript:x",
    ] {
        let html = link(bad);
        assert!(!html.contains("<a"), "{bad}: {html}");
        assert!(html.contains('x'));
    }
    assert_eq!(
        link("https://x.y/"),
        r#"<p><a href="https://x.y/" rel="noopener noreferrer">x</a></p>"#
    );
    assert_eq!(link("/posts/a"), r#"<p><a href="/posts/a">x</a></p>"#);
    assert!(link("mailto:a@b.c").contains(r#"href="mailto:a@b.c""#));
    assert!(link("#top").contains(r##"href="#top""##));
}

#[test]
fn image_requires_http() {
    for bad in ["javascript:x", "data:image/png;base64,AA", ""] {
        let html = node(&format!(
            r#"{{"type":"image","attrs":{{"src":"{bad}","alt":"a"}}}}"#
        ));
        assert!(!html.contains("<img"), "{bad}: {html}");
    }
    let html = node(r#"{"type":"image","attrs":{"src":"https://x.y/a.png","alt":"a\"b"}}"#);
    assert_eq!(
        html,
        r#"<img src="https://x.y/a.png" alt="a&quot;b" loading="lazy">"#
    );
}

#[test]
fn image_accepts_stored_media_urls() {
    let img = |src: &str| {
        node(&format!(
            r#"{{"type":"image","attrs":{{"src":"{src}","alt":"a"}}}}"#
        ))
    };
    let sha = format!("ab{}", "0123456789abcdef".repeat(4).get(2..).unwrap());
    assert_eq!(sha.len(), 64);
    for ext in ["png", "jpg", "gif", "webp"] {
        let src = format!("/media/ab/{sha}.{ext}");
        assert_eq!(
            img(&src),
            format!(r#"<img src="{src}" alt="a" loading="lazy">"#)
        );
    }
    for bad in [
        "/media/../x.png".to_string(),
        format!("/media/zz/{sha}.png"),
        format!("/media/cd/{sha}.png"),
        format!("/media/ab/{}.png", sha.to_uppercase()),
        format!("/media/ab/{sha}.svg"),
        // A variant is served, but content names originals only.
        format!("/media/ab/{sha}-640.webp"),
        format!("/media/ab/{sha}.png?x=1"),
        format!("/media/ab/{sha}.png#x"),
        format!(" /media/ab/{sha}.png/"),
        format!("/media/ab/ab/{sha}.png"),
        format!("//media/ab/{sha}.png"),
        format!("media/ab/{sha}.png"),
        "/other.png".to_string(),
        "/posts/a".to_string(),
        "x.png".to_string(),
    ] {
        assert!(!img(&bad).contains("<img"), "{bad}");
    }
}

/// The id rules shared with `web/src/nodes/embed.js` (its tests read
/// the same file).
#[test]
fn embeds_follow_the_shared_fixture() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/editor/embeds.json")).unwrap();
    for case in fixture["ids"].as_array().unwrap() {
        let attrs = serde_json::json!({"provider": case["provider"], "id": case["id"]});
        let html = node(&serde_json::json!({"type": "embed", "attrs": attrs}).to_string());
        match case["src"].as_str() {
            Some(src) => assert!(html.contains(&format!(r#"src="{src}""#)), "{case}: {html}"),
            None => assert!(!html.contains("<iframe"), "{case}: {html}"),
        }
    }
}

#[test]
fn embeds() {
    let yt = node(r#"{"type":"embed","attrs":{"provider":"youtube","id":"dQw4w9WgXcQ"}}"#);
    assert!(
        yt.contains(r#"src="https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ""#),
        "{yt}"
    );
    let vimeo = node(r#"{"type":"embed","attrs":{"provider":"vimeo","id":"76979871"}}"#);
    assert!(
        vimeo.contains(r#"src="https://player.vimeo.com/video/76979871""#),
        "{vimeo}"
    );
    assert!(
        !node(r#"{"type":"embed","attrs":{"provider":"youtube","id":"x\" onload=\"y"}}"#)
            .contains("<iframe")
    );
    assert!(
        !node(r#"{"type":"embed","attrs":{"provider":"evil","id":"dQw4w9WgXcQ"}}"#)
            .contains("<iframe")
    );
}

#[test]
fn colors_and_fonts() {
    let style = |attrs: &str| {
        render(&doc(&para(&marked(
            "x",
            &format!(r#"{{"type":"textStyle","attrs":{attrs}}}"#),
        ))))
        .unwrap()
    };
    assert_eq!(
        style(r##"{"color":"#ff0000"}"##).html,
        r#"<p><span style="color:#ff0000">x</span></p>"#
    );
    assert!(
        !style(r#"{"color":"red;background:url(x)"}"#)
            .html
            .contains("style=")
    );
    let lora = style(r#"{"fontFamily":"Lora"}"#);
    assert_eq!(lora.html, r#"<p><span class="font-lora">x</span></p>"#);
    assert_eq!(lora.fonts, ["Lora"]);
    let merri = style(r#"{"fontFamily":"Merriweather"}"#);
    assert_eq!(
        merri.html,
        r#"<p><span class="font-merriweather">x</span></p>"#
    );
    let comic = style(r#"{"fontFamily":"Comic Sans"}"#);
    assert!(!comic.html.contains("class="));
    assert!(comic.fonts.is_empty());
    let hl = render(&doc(&para(&marked(
        "x",
        r##"{"type":"highlight","attrs":{"color":"#fdf0c4"}}"##,
    ))))
    .unwrap();
    assert_eq!(
        hl.html,
        r#"<p><mark style="background-color:#fdf0c4">x</mark></p>"#
    );
}

#[test]
fn inter_and_source_serif_are_post_fonts() {
    let font = |name: &str| {
        let m = marked(
            "x",
            &format!(r#"{{"type":"textStyle","attrs":{{"fontFamily":"{name}"}}}}"#),
        );
        render(&doc(&para(&m))).unwrap()
    };
    let inter = font("Inter");
    assert_eq!(inter.html, r#"<p><span class="font-inter">x</span></p>"#);
    assert_eq!(inter.fonts, ["Inter"]);
    let serif = font("Source Serif 4");
    assert_eq!(
        serif.html,
        r#"<p><span class="font-source-serif-4">x</span></p>"#
    );
    assert_eq!(serif.fonts, ["Source Serif 4"]);
}

#[test]
fn fonts_are_listed_once_in_order() {
    let a = marked("a", r#"{"type":"textStyle","attrs":{"fontFamily":"Lora"}}"#);
    let b = marked(
        "b",
        r#"{"type":"textStyle","attrs":{"fontFamily":"Noto Serif"}}"#,
    );
    let r = render(&doc(&para(&format!("{a},{b},{a}")))).unwrap();
    assert_eq!(r.fonts, ["Lora", "Noto Serif"]);
}

#[test]
fn unknown_nodes_keep_their_text() {
    let r = render(&doc(&format!(
        r#"{{"type":"script","content":[{}]}}"#,
        text("hi")
    )))
    .unwrap();
    assert_eq!(r.html, "hi");
    let r = render(&doc(&para(&marked("hi", r#"{"type":"evil"}"#)))).unwrap();
    assert_eq!(r.html, "<p>hi</p>");
}

#[test]
fn link_with_control_characters_is_dropped() {
    for bad in [
        "/\t/evil.example",
        "/\n/evil.example",
        "/\r/evil.example",
        "https://a\u{0}b/",
    ] {
        let html = link(bad);
        assert!(!html.contains("<a"), "{bad:?}: {html}");
    }
    assert!(link("/posts/a b").contains("<a"));
}

#[test]
fn control_characters_are_removed_from_text() {
    let r = render(&doc(&para(&text("a\u{0}b\u{7}c\td")))).unwrap();
    assert_eq!(r.text, "abc\td");
    assert_eq!(r.html, "<p>abc\td</p>");
}

#[test]
fn rejects_deep_nesting() {
    let n = 10_000;
    let json = format!(
        "{}{}{}",
        r#"{"type":"doc","content":["#.to_string()
            + &r#"{"type":"blockquote","content":["#.repeat(n),
        text("x"),
        "]}".repeat(n) + "]}"
    );
    assert!(matches!(render(&json), Err(DocError::TooDeep)));
}

#[test]
fn rejects_oversized_input() {
    assert!(matches!(
        render(&"a".repeat(MAX_JSON_BYTES + 1)),
        Err(DocError::TooLarge)
    ));
}

#[test]
fn rejects_invalid_json() {
    for bad in ["{", "[]", r#"{"type":"paragraph"}"#, "null"] {
        assert!(matches!(render(bad), Err(DocError::Invalid)), "{bad}");
    }
    assert_eq!(render(empty_doc()).unwrap().html, "");
}

#[test]
fn plain_text_blocks() {
    let r = render(&doc(&format!(
        "{},{}",
        para(&text("a")),
        para(&format!(
            r#"{},{{"type":"hardBreak"}},{}"#,
            text("b"),
            text("c")
        ))
    )))
    .unwrap();
    assert_eq!(r.text, "a\nb\nc");
    assert_eq!(r.html, "<p>a</p><p>b<br>c</p>");
}

#[test]
fn tables_and_code() {
    let cell = format!(r#"{{"type":"tableCell","content":[{}]}}"#, text("x"));
    let table =
        format!(r#"{{"type":"table","content":[{{"type":"tableRow","content":[{cell}]}}]}}"#);
    assert_eq!(
        node(&table),
        "<table><tbody><tr><td>x</td></tr></tbody></table>"
    );
    let th = r#"{"type":"tableHeader","attrs":{"colspan":2,"rowspan":99},"content":[]}"#;
    let table = format!(r#"{{"type":"table","content":[{{"type":"tableRow","content":[{th}]}}]}}"#);
    assert_eq!(
        node(&table),
        r#"<table><tbody><tr><th colspan="2"></th></tr></tbody></table>"#
    );
    let code = format!(
        r#"{{"type":"codeBlock","attrs":{{"language":"rust"}},"content":[{}]}}"#,
        text("fn a() {}")
    );
    assert_eq!(
        node(&code),
        r#"<pre><code class="language-rust">fn a() {}</code></pre>"#
    );
    let bad = format!(
        r#"{{"type":"codeBlock","attrs":{{"language":"a\" b"}},"content":[{}]}}"#,
        text("x")
    );
    assert_eq!(node(&bad), "<pre><code>x</code></pre>");
}

#[test]
fn lists_quotes_callouts_alignment() {
    let li = format!(r#"{{"type":"listItem","content":[{}]}}"#, para(&text("i")));
    assert_eq!(
        node(&format!(
            r#"{{"type":"orderedList","attrs":{{"start":3}},"content":[{li}]}}"#
        )),
        r#"<ol start="3"><li><p>i</p></li></ol>"#
    );
    assert_eq!(
        node(&format!(
            r#"{{"type":"orderedList","attrs":{{"start":1}},"content":[{li}]}}"#
        )),
        "<ol><li><p>i</p></li></ol>"
    );
    assert_eq!(
        node(&format!(r#"{{"type":"bulletList","content":[{li}]}}"#)),
        "<ul><li><p>i</p></li></ul>"
    );
    assert_eq!(
        node(&format!(
            r#"{{"type":"blockquote","content":[{}]}}"#,
            para(&text("q"))
        )),
        "<blockquote><p>q</p></blockquote>"
    );
    assert_eq!(
        node(&format!(
            r#"{{"type":"callout","attrs":{{"kind":"tip"}},"content":[{}]}}"#,
            para(&text("c"))
        )),
        r#"<aside class="callout callout-tip"><p>c</p></aside>"#
    );
    assert_eq!(
        node(r#"{"type":"callout","attrs":{"kind":"x"},"content":[]}"#),
        r#"<aside class="callout callout-note"></aside>"#
    );
    assert_eq!(
        node(&format!(
            r#"{{"type":"paragraph","attrs":{{"textAlign":"center"}},"content":[{}]}}"#,
            text("c")
        )),
        r#"<p class="align-center">c</p>"#
    );
    assert_eq!(
        node(&format!(
            r#"{{"type":"paragraph","attrs":{{"textAlign":"left"}},"content":[{}]}}"#,
            text("c")
        )),
        "<p>c</p>"
    );
    assert_eq!(node(r#"{"type":"horizontalRule"}"#), "<hr>");
}

const EDITOR_SCHEMA: &str = include_str!("../../../web/schema.json");
const EDITOR_FIXTURE: &str = include_str!("../../../tests/fixtures/editor/all-nodes.json");

#[test]
fn editor_schema_is_supported() {
    let schema: Value = serde_json::from_str(EDITOR_SCHEMA).unwrap();
    for (key, supported) in [("nodes", NODES), ("marks", MARKS)] {
        let names = schema[key].as_array().unwrap();
        assert!(!names.is_empty());
        for name in names {
            let name = name.as_str().unwrap();
            assert!(supported.contains(&name), "{key}: {name} is not rendered");
        }
    }
}

#[test]
fn editor_fixture_renders_every_node() {
    fn collect(v: &Value, nodes: &mut Vec<String>, marks: &mut Vec<String>) {
        if let Some(t) = v.get("type").and_then(Value::as_str) {
            nodes.push(t.to_string());
        }
        for m in v
            .get("marks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            marks.push(m["type"].as_str().unwrap().to_string());
        }
        for c in v
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            collect(c, nodes, marks);
        }
    }
    let fixture: Value = serde_json::from_str(EDITOR_FIXTURE).unwrap();
    let schema: Value = serde_json::from_str(EDITOR_SCHEMA).unwrap();
    let (mut used_nodes, mut used_marks) = (Vec::new(), Vec::new());
    collect(&fixture, &mut used_nodes, &mut used_marks);
    for (key, used) in [("nodes", &used_nodes), ("marks", &used_marks)] {
        for name in schema[key].as_array().unwrap() {
            let name = name.as_str().unwrap();
            assert!(
                used.iter().any(|u| u == name),
                "fixture does not use {key} {name}"
            );
        }
    }
    let html = render(EDITOR_FIXTURE).unwrap().html;
    for needle in [
        r#"<h2 id="h-heading-two""#,
        r#"<h3 id="h-heading-three">"#,
        "<ul>",
        "<ol",
        "<blockquote>",
        "<pre><code",
        "<table>",
        "<img",
        r#"class="callout"#,
        "youtube-nocookie.com/embed/",
        "<strong>",
        "<em>",
        "<u>",
        "<s>",
        "<code>",
        "<a href",
        r##"style="color:#"##,
        r#"class="font-"#,
        "<mark",
        r#"class="align-center""#,
        "<hr>",
        "<br>",
        "<li>",
        "<tr>",
        "<th",
        "<td",
    ] {
        assert!(html.contains(needle), "missing {needle} in {html}");
    }
}
