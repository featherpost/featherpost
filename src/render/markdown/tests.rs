//! Tests of the converter as a whole, through [`convert`](super::convert).

use std::collections::HashSet;

use pulldown_cmark::Parser;
use serde_json::{Value, json};

use super::builder::Builder;
use super::convert::parse_options;
use super::*;
use crate::render::doc;

const SHA: &str = "ab00000000000000000000000000000000000000000000000000000000000000";

fn stored() -> String {
    format!("/media/ab/{SHA}.png")
}

/// Remote URLs stay; names containing "missing" are missing; anything
/// else is stored.
fn test_resolve(img: &ImageRef) -> Resolved {
    if img.src.starts_with("http") || img.src.starts_with("bad:") {
        Resolved::Src(img.src.to_string())
    } else if img.src.contains("missing") {
        Resolved::Missing {
            reference: img.src.to_string(),
        }
    } else {
        Resolved::Src(stored())
    }
}

fn label(path: &str) -> String {
    format!("Missing image: {path}")
}

fn conv_bytes(md: &[u8]) -> Result<Converted, MarkdownError> {
    convert(
        md,
        &mut test_resolve,
        &Options {
            missing_label: &label,
            leading_h1_is_title: false,
        },
    )
}

/// Convert with `leading_h1_is_title`.
fn conv_leading(md: &str) -> Converted {
    let opts = Options {
        missing_label: &label,
        leading_h1_is_title: true,
    };
    convert(md.as_bytes(), &mut test_resolve, &opts).unwrap()
}

fn conv(md: &str) -> Converted {
    conv_bytes(md.as_bytes()).unwrap()
}

/// The top-level blocks.
fn blocks(md: &str) -> Value {
    conv(md).doc["content"].clone()
}

fn t(s: &str) -> Value {
    json!({"type": "text", "text": s})
}
fn tm(s: &str, marks: Value) -> Value {
    json!({"type": "text", "text": s, "marks": marks})
}
fn p(content: Value) -> Value {
    json!({"type": "paragraph", "content": content})
}
fn empty_p() -> Value {
    json!({"type": "paragraph"})
}
fn h(level: u8, s: &str) -> Value {
    json!({"type": "heading", "attrs": {"level": level}, "content": [t(s)]})
}
fn link(href: &str) -> Value {
    json!({"type": "link", "attrs": {"href": href}})
}
fn img(src: &str, alt: &str) -> Value {
    json!({"type": "image", "attrs": {"src": src, "alt": alt}})
}
fn missing(path: &str) -> Value {
    json!({"type": "callout", "attrs": {"kind": "warning"}, "content": [p(json!([t(&label(path))]))]})
}
fn li(content: Value) -> Value {
    json!({"type": "listItem", "content": content})
}

#[test]
fn paragraphs() {
    assert_eq!(
        blocks("one\n\ntwo"),
        json!([p(json!([t("one")])), p(json!([t("two")]))])
    );
    assert_eq!(blocks(""), json!([empty_p()]));
}

#[test]
fn single_leading_h1_becomes_the_title() {
    let c = conv("# The *title*\n\n## A\n\n### B\n\n#### C\n\n##### D\n\n###### E");
    assert_eq!(c.title.as_deref(), Some("The title"));
    assert_eq!(
        c.doc["content"],
        json!([h(2, "A"), h(3, "B"), h(4, "C"), h(4, "D"), h(4, "E")])
    );
    let c = conv("Title\n=====\n\ntext");
    assert_eq!(c.title.as_deref(), Some("Title"));
    assert_eq!(c.doc["content"], json!([p(json!([t("text")]))]));
}

#[test]
fn h1_not_first_or_no_h1_keeps_levels() {
    let c = conv("intro\n\n# One\n\n## Two");
    assert_eq!(c.title, None);
    assert_eq!(
        c.doc["content"],
        json!([p(json!([t("intro")])), h(2, "One"), h(2, "Two")])
    );
    let c = conv("## Two\n\n### Three");
    assert_eq!(c.title, None);
    assert_eq!(c.doc["content"], json!([h(2, "Two"), h(3, "Three")]));
}

#[test]
fn several_h1_shift_every_level() {
    let c = conv("# A\n\n## B\n\n# C\n\n### D\n\n#### E");
    assert_eq!(c.title, None);
    assert_eq!(
        c.doc["content"],
        json!([h(2, "A"), h(3, "B"), h(2, "C"), h(4, "D"), h(4, "E")])
    );
}

#[test]
fn the_first_of_several_h1_is_the_title_when_asked() {
    let c = conv_leading("# A\n\n## B\n\n# C\n\n### D\n\n#### E");
    assert_eq!(c.title.as_deref(), Some("A"));
    assert_eq!(
        c.doc["content"],
        json!([h(3, "B"), h(2, "C"), h(4, "D"), h(4, "E")])
    );
    // Another front matter title still wins, and the h1 stays.
    let c = conv_leading("---\ntitle: Front\n---\n# A\n\n# C");
    assert_eq!(c.title.as_deref(), Some("Front"));
    assert_eq!(c.doc["content"], json!([h(2, "A"), h(2, "C")]));
    // The same title is said once.
    let c = conv_leading("---\ntitle: A\n---\n# A\n\n# C");
    assert_eq!(c.title.as_deref(), Some("A"));
    assert_eq!(c.doc["content"], json!([h(2, "C")]));
}

#[test]
fn asking_for_the_first_h1_changes_no_other_file() {
    for md in [
        "# A\n\n## B",
        "intro\n\n# A\n\n# B",
        "## A\n\n# B\n\n# C",
        "text",
    ] {
        assert_eq!(conv_leading(md), conv(md), "{md}");
    }
}

#[test]
fn front_matter_title_wins_and_a_different_h1_stays() {
    let c = conv("---\ntitle: Front\n---\n# Other\n\ntext");
    assert_eq!(c.title.as_deref(), Some("Front"));
    assert_eq!(c.front.title.as_deref(), Some("Front"));
    assert_eq!(c.doc["content"][0], h(2, "Other"));
    let c = conv("---\ntitle: Same  Title\n---\n# Same Title\n\ntext");
    // Front matter titles are on one line.
    assert_eq!(c.title.as_deref(), Some("Same Title"));
    assert_eq!(c.doc["content"], json!([p(json!([t("text")]))]));
}

#[test]
fn emphasis_strong_strike_in_fixed_order() {
    assert_eq!(
        blocks("*i* **b** ~~s~~ ***[x](https://a.b/)***"),
        json!([p(json!([
            tm("i", json!([{"type": "italic"}])),
            t(" "),
            tm("b", json!([{"type": "bold"}])),
            t(" "),
            tm("s", json!([{"type": "strike"}])),
            t(" "),
            tm(
                "x",
                json!([link("https://a.b/"), {"type": "bold"}, {"type": "italic"}])
            ),
        ]))])
    );
}

#[test]
fn a_code_span_drops_its_link() {
    let c = conv("[`c`](https://x.y/c) [d](https://x.y/d)");
    assert_eq!(
        c.doc["content"][0]["content"][0],
        tm("c", json!([{"type": "code"}]))
    );
    assert_eq!(c.links_dropped, ["https://x.y/c"]);
    assert_eq!(c.links_external, ["https://x.y/d"]);
    // A link that keeps its mark on other text is external, not dropped.
    let c = conv(
        "[`foo` bar](https://x.example/) [`e`](https://x.y/e) [`c`](https://x.y/c) [c](https://x.y/c)",
    );
    assert_eq!(c.links_external, ["https://x.example/", "https://x.y/c"]);
    assert_eq!(c.links_dropped, ["https://x.y/e"]);
}

#[test]
fn inline_code_is_alone() {
    assert_eq!(
        blocks("**a `c` b**"),
        json!([p(json!([
            tm("a ", json!([{"type": "bold"}])),
            tm("c", json!([{"type": "code"}])),
            tm(" b", json!([{"type": "bold"}])),
        ]))])
    );
}

#[test]
fn link_targets_follow_the_renderer() {
    let c = conv(
        "[a](https://x.y/a) [b](mailto:m@x.y) [c](/posts/c) [d](#top) [e][ref] <https://x.y/f> <m@x.y> \
         [g](other.md) [h](javascript:alert(1)) [i](https://x.y/a)\n\n[ref]: http://x.y/e",
    );
    let content = &c.doc["content"][0]["content"];
    let linked: Vec<(&str, &str)> = content
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| {
            Some((
                n["text"].as_str()?,
                n["marks"][0]["attrs"]["href"].as_str()?,
            ))
        })
        .collect();
    assert_eq!(
        linked,
        [
            ("a", "https://x.y/a"),
            ("b", "mailto:m@x.y"),
            ("c", "/posts/c"),
            ("d", "#top"),
            ("e", "http://x.y/e"),
            ("https://x.y/f", "https://x.y/f"),
            ("m@x.y", "mailto:m@x.y"),
            ("i", "https://x.y/a"),
        ]
    );
    assert!(
        content.to_string().contains(r#""text":" g h ""#),
        "{content}"
    );
    assert_eq!(
        c.links_external,
        ["https://x.y/a", "http://x.y/e", "https://x.y/f"]
    );
    assert_eq!(c.links_dropped, ["other.md", "javascript:alert(1)"]);
}

#[test]
fn bare_urls_are_linked() {
    let c = conv(
        "See https://x.y/a, (https://x.y/b) https://en.x.y/F_(b). \
         `https://x.y/code` [l](https://x.y/l) xhttps://x.y/no http://",
    );
    let content = c.doc["content"][0]["content"].as_array().unwrap().clone();
    let hrefs: Vec<&str> = content
        .iter()
        .filter_map(|n| n["marks"][0]["attrs"]["href"].as_str())
        .collect();
    assert_eq!(
        hrefs,
        [
            "https://x.y/a",
            "https://x.y/b",
            "https://en.x.y/F_(b)",
            "https://x.y/l"
        ]
    );
    assert_eq!(content[0], t("See "));
    assert_eq!(content[2], t(", ("));
    assert_eq!(
        c.links_external,
        [
            "https://x.y/a",
            "https://x.y/b",
            "https://en.x.y/F_(b)",
            "https://x.y/l"
        ]
    );
    // In a heading too.
    let c = conv("## Go https://x.y/h");
    assert_eq!(
        c.doc["content"][0]["content"][1]["marks"][0],
        link("https://x.y/h")
    );
}

#[test]
fn soft_and_hard_breaks() {
    assert_eq!(
        blocks("a\nb  \nc\\\nd"),
        json!([p(
            json!([t("a b"), {"type": "hardBreak"}, t("c"), {"type": "hardBreak"}, t("d")])
        )])
    );
}

#[test]
fn block_quotes() {
    assert_eq!(
        blocks("> a\n>\n> b"),
        json!([{"type": "blockquote", "content": [p(json!([t("a")])), p(json!([t("b")]))]}])
    );
    assert_eq!(
        blocks(">"),
        json!([{"type": "blockquote", "content": [empty_p()]}])
    );
}

#[test]
fn alerts_become_callouts() {
    for (tag, kind) in [
        ("NOTE", "note"),
        ("tip", "tip"),
        ("IMPORTANT", "note"),
        ("WARNING", "warning"),
        ("CAUTION", "warning"),
    ] {
        assert_eq!(
            blocks(&format!("> [!{tag}]\n> body")),
            json!([{"type": "callout", "attrs": {"kind": kind}, "content": [p(json!([t("body")]))]}]),
            "{tag}"
        );
    }
    assert_eq!(
        blocks("> [!NOTE]"),
        json!([{"type": "callout", "attrs": {"kind": "note"}, "content": [empty_p()]}])
    );
}

#[test]
fn lists() {
    assert_eq!(
        blocks("- a\n- b\n  - c\n\n3. x\n4. y"),
        json!([
            {"type": "bulletList", "content": [
                li(json!([p(json!([t("a")]))])),
                li(json!([p(json!([t("b")])), {"type": "bulletList", "content": [li(json!([p(json!([t("c")]))]))]}])),
            ]},
            {"type": "orderedList", "attrs": {"start": 3}, "content": [
                li(json!([p(json!([t("x")]))])),
                li(json!([p(json!([t("y")]))])),
            ]},
        ])
    );
    assert_eq!(
        blocks("1. a\n\n   b"),
        json!([{"type": "orderedList", "attrs": {"start": 1}, "content": [
            li(json!([p(json!([t("a")])), p(json!([t("b")]))]))
        ]}])
    );
}

#[test]
fn list_items_start_with_a_paragraph() {
    assert_eq!(
        blocks("- ```\n  code\n  ```\n-\n- > q"),
        json!([{"type": "bulletList", "content": [
            li(json!([empty_p(), {"type": "codeBlock", "content": [t("code")]}])),
            li(json!([empty_p()])),
            li(json!([empty_p(), {"type": "blockquote", "content": [p(json!([t("q")]))]}])),
        ]}])
    );
}

#[test]
fn task_items_get_box_markers() {
    assert_eq!(
        blocks("- [ ] todo\n- [x] done\n\n1. [X] loose\n\n2. [ ] two"),
        json!([
            {"type": "bulletList", "content": [
                li(json!([p(json!([t("☐ todo")]))])),
                li(json!([p(json!([t("☑ done")]))])),
            ]},
            {"type": "orderedList", "attrs": {"start": 1}, "content": [
                li(json!([p(json!([t("☑ loose")]))])),
                li(json!([p(json!([t("☐ two")]))])),
            ]},
        ])
    );
}

#[test]
fn task_marker_stays_in_its_item() {
    assert_eq!(
        blocks("- [ ] \n  - sub"),
        json!([{"type": "bulletList", "content": [
            li(json!([p(json!([t("☐")])), {"type": "bulletList", "content": [li(json!([p(json!([t("sub")]))]))]}])),
        ]}])
    );
}

#[test]
fn code_blocks() {
    assert_eq!(
        blocks(
            "```Rust ignore\nfn a() {}\n\n```\n\n```{weird}\nx\n```\n\n    indented\n\n```\n```"
        ),
        json!([
            {"type": "codeBlock", "attrs": {"language": "rust"}, "content": [t("fn a() {}\n")]},
            {"type": "codeBlock", "content": [t("x")]},
            {"type": "codeBlock", "content": [t("indented")]},
            {"type": "codeBlock"},
        ])
    );
}

#[test]
fn thematic_break() {
    assert_eq!(
        blocks("a\n\n---\n\nb"),
        json!([p(json!([t("a")])), {"type": "horizontalRule"}, p(json!([t("b")]))])
    );
}

#[test]
fn tables() {
    let cell = |ty: &str, para: Value| json!({"type": ty, "content": [para]});
    let aligned = |a: &str, content: Value| {
        let mut v = json!({"type": "paragraph", "attrs": {"textAlign": a}});
        if content != json!([]) {
            v["content"] = content;
        }
        v
    };
    assert_eq!(
        blocks("| a | b | c |\n|:--|:-:|--:|\n| 1 | **2** |   |"),
        json!([{"type": "table", "content": [
            {"type": "tableRow", "content": [
                cell("tableHeader", p(json!([t("a")]))),
                cell("tableHeader", aligned("center", json!([t("b")]))),
                cell("tableHeader", aligned("right", json!([t("c")]))),
            ]},
            {"type": "tableRow", "content": [
                cell("tableCell", p(json!([t("1")]))),
                cell("tableCell", aligned("center", json!([tm("2", json!([{"type": "bold"}]))]))),
                cell("tableCell", aligned("right", json!([]))),
            ]},
        ]}])
    );
}

#[test]
fn images_split_paragraphs() {
    let s = stored();
    assert_eq!(blocks("![a](x.png)"), json!([img(&s, "a")]));
    assert_eq!(
        blocks("before ![a](x.png) after"),
        json!([
            p(json!([t("before")])),
            img(&s, "a"),
            p(json!([t("after")]))
        ])
    );
    assert_eq!(
        blocks("![a](x.png) after"),
        json!([img(&s, "a"), p(json!([t("after")]))])
    );
    assert_eq!(
        blocks("*before ![a *b*](x.png \"T\")*"),
        json!([
            p(json!([tm("before", json!([{"type": "italic"}]))])),
            {"type": "image", "attrs": {"src": s, "alt": "a b", "title": "T"}},
        ])
    );
    assert_eq!(
        blocks("![r](https://cdn.x.y/r.png)![m](missing.png)"),
        json!([img("https://cdn.x.y/r.png", "r"), missing("missing.png")])
    );
}

#[test]
fn images_in_headings_and_links() {
    let s = stored();
    let c = conv("## Head ![a](x.png) end\n\n[go ![b](y.png) on](https://x.y/)");
    assert_eq!(
        c.doc["content"],
        json!([
            h(2, "Head end"),
            img(&s, "a"),
            p(json!([tm("go", json!([link("https://x.y/")]))])),
            img(&s, "b"),
            p(json!([tm("on", json!([link("https://x.y/")]))])),
        ])
    );
    let c = conv("# ![logo](x.png) Name\n\ntext");
    assert_eq!(c.title.as_deref(), Some("Name"));
    assert_eq!(
        c.doc["content"],
        json!([img(&s, "logo"), p(json!([t("text")]))])
    );
}

#[test]
fn wikilink_images_and_links() {
    let mut seen = Vec::new();
    let mut resolve = |r: &ImageRef| {
        seen.push((r.src.to_string(), r.alt.to_string(), r.wikilink));
        test_resolve(r)
    };
    let c = convert(
        b"![[a b.png]] ![[c.png|Alt text]] ![[d.png|300]] [[Some note]] [[Note|shown]]",
        &mut resolve,
        &Options {
            missing_label: &label,
            leading_h1_is_title: false,
        },
    )
    .unwrap();
    assert_eq!(
        seen,
        [
            ("a b.png".to_string(), String::new(), true),
            ("c.png".to_string(), "Alt text".to_string(), true),
            ("d.png".to_string(), String::new(), true),
        ]
    );
    let s = stored();
    assert_eq!(
        c.doc["content"],
        json!([
            img(&s, ""),
            img(&s, "Alt text"),
            img(&s, ""),
            p(json!([t("Some note shown")]))
        ])
    );
    assert_eq!(c.links_dropped, ["Some note", "Note"]);
}

#[test]
fn resolved_sources_are_checked() {
    assert_eq!(
        blocks("![x](bad:thing.png)"),
        json!([missing("bad:thing.png")])
    );
}

#[test]
fn footnotes_are_numbered_and_listed_at_the_end() {
    let c = conv(
        "First[^b] then[^a] again[^b] and [^none].\n\n[^a]: Note *A*.\n[^b]: Note B.\n\n    more B\n[^c]: Unused.",
    );
    assert_eq!(
        c.doc["content"],
        json!([
            p(json!([t("First[1] then[2] again[1] and [^none].")])),
            {"type": "horizontalRule"},
            {"type": "orderedList", "attrs": {"start": 1}, "content": [
                li(json!([p(json!([t("Note B.")])), p(json!([t("more B")]))])),
                li(json!([p(json!([t("Note "), tm("A", json!([{"type": "italic"}])), t(".")]))])),
                li(json!([p(json!([t("Unused.")]))])),
            ]},
        ])
    );
}

#[test]
fn raw_html() {
    let s = stored();
    let c = conv(
        "a<br>b<br/>c<BR />d <span>e</span> <!-- c --> <img src=\"x.png\" alt='A &amp; B'> f\n\n\
         <img src=\"y.png\">\n\n<div>\n<b>gone</b>\n</div>\n\n<!-- block comment -->",
    );
    assert_eq!(
        c.doc["content"],
        json!([
            p(json!([
                t("a"), {"type": "hardBreak"}, t("b"), {"type": "hardBreak"}, t("c"),
                {"type": "hardBreak"}, t("d e"),
            ])),
            img(&s, "A & B"),
            p(json!([t("f")])),
            img(&s, ""),
        ])
    );
    assert_eq!(c.raw_html_removed, 5);
}

#[test]
fn adjacent_texts_merge() {
    assert_eq!(blocks("a&amp;b [c]"), json!([p(json!([t("a&b [c]")]))]));
}

fn depth_of(v: &Value, kind: &str) -> usize {
    let own = usize::from(v["type"] == kind);
    own + v["content"]
        .as_array()
        .map(|c| c.iter().map(|n| depth_of(n, kind)).max().unwrap_or(0))
        .unwrap_or(0)
}

#[test]
fn deep_nesting_is_flattened() {
    let md = format!("{} deep\n\n{}", ">".repeat(30), "> ".repeat(3));
    let c = conv(&md);
    assert_eq!(depth_of(&c.doc, "blockquote"), MAX_BLOCK_DEPTH);
    assert!(c.doc.to_string().contains("deep"));
    let mut md = String::new();
    for i in 0..30 {
        md.push_str(&format!("{}- item {i}\n", "  ".repeat(i)));
    }
    let c = conv(&md);
    assert_eq!(depth_of(&c.doc, "bulletList") * 2, MAX_BLOCK_DEPTH);
    let text = c.doc.to_string();
    for i in 0..30 {
        assert!(text.contains(&format!("item {i}\"")), "{i}");
    }
    let html = crate::render::doc::render(&text).unwrap();
    assert!(html.html.contains("item 29"));
    // A table that does not fit becomes paragraphs.
    let md = format!(
        "{}| a | b |\n{}|---|---|\n{}| c | d |",
        "> ".repeat(18),
        "> ".repeat(18),
        "> ".repeat(18)
    );
    let c = conv(&md);
    assert!(!c.doc.to_string().contains("table"));
    assert!(c.doc.to_string().contains(r#""text":"d""#));
}

#[test]
fn size_limits() {
    assert_eq!(
        conv_bytes(&vec![b'a'; MD_FILE_MAX + 1]),
        Err(MarkdownError::TooLarge)
    );
    assert!(conv_bytes(&vec![b'a'; MD_FILE_MAX]).is_ok());
    let mut table = String::from("|a|\n|-|\n");
    while table.len() < MD_FILE_MAX - 4 {
        table.push_str("|b|\n");
    }
    assert_eq!(conv_bytes(table.as_bytes()), Err(MarkdownError::TooLong));
    // Many runs inside one link with a long URL: each run repeats the
    // href in the JSON, so this is too long, and found out quickly
    // (the href is shared, not compared or copied per run).
    let md = format!(
        "[{}](https://x.y/{})",
        "*a* ".repeat(40_000),
        "b".repeat(300_000)
    );
    let started = std::time::Instant::now();
    assert_eq!(conv_bytes(md.as_bytes()), Err(MarkdownError::TooLong));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    // Many footnote definitions: duplicates and ordering are looked up,
    // not scanned.
    let mut md = String::new();
    let mut n = 0;
    while md.len() < MD_FILE_MAX - 20 {
        md.push_str(&format!("[^{n}]:x\n"));
        n += 1;
    }
    let started = std::time::Instant::now();
    assert_eq!(conv_bytes(md.as_bytes()), Err(MarkdownError::TooLong));
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    // One paragraph of short formatted runs: refused while the runs are
    // buffered, long before the end of the paragraph.
    let md = "*a* ".repeat(MD_FILE_MAX / 4);
    let mut resolve = test_resolve;
    let opts = Options {
        missing_label: &label,
        leading_h1_is_title: false,
    };
    let mut b = Builder::new(&mut resolve, &opts, HashSet::new(), false, false);
    let mut events = 0;
    for event in Parser::new_ext(&md, parse_options()) {
        b.event(event);
        events += 1;
        if b.size + b.pending > doc::MAX_JSON_BYTES {
            break;
        }
    }
    assert!(b.size + b.pending > doc::MAX_JSON_BYTES);
    assert!(events < 400_000, "{events} events");
    assert_eq!(conv_bytes(md.as_bytes()), Err(MarkdownError::TooLong));
    let md: String = (0..5_000).map(|i| format!("[^{i}]:x\n")).collect();
    let c = conv(&md);
    let list = c.doc["content"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(list["content"].as_array().unwrap().len(), 5_000);
    assert_eq!(list["content"][4_999]["content"][0], p(json!([t("x")])));
}

#[test]
fn invalid_utf8_bom_and_nfc() {
    let c = conv_bytes(b"\xef\xbb\xbfa\xffb").unwrap();
    assert!(c.invalid_utf8);
    assert_eq!(c.doc["content"], json!([p(json!([t("a\u{fffd}b")]))]));
    let c = conv("Vie\u{0302}\u{0323}t");
    assert!(!c.invalid_utf8);
    assert_eq!(c.doc["content"], json!([p(json!([t("Việt")]))]));
}

#[test]
fn output_renders() {
    let c = conv("# T\n\n## A\n\ntext [l](https://x.y) ![i](x.png)\n\n> [!TIP]\n> t");
    let html = crate::render::doc::render(&c.doc.to_string()).unwrap().html;
    assert!(html.contains(r#"<h2 id="h-a">A</h2>"#), "{html}");
    assert!(
        html.contains(&format!(r#"<img src="{}""#, stored())),
        "{html}"
    );
    assert!(html.contains("callout-tip"), "{html}");
}
