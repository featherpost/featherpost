//! Tests of the front matter reader, through [`split`](super::split).

use super::yaml::parse_yaml;
use super::*;

fn yaml(body: &str) -> FrontMatter {
    let text = format!("---\n{body}\n---\nBody\n");
    let (fm, rest) = split(&text);
    assert_eq!(rest, "Body\n", "{fm:?}");
    assert_eq!(fm.format, Some(Format::Yaml));
    fm
}

#[test]
fn yaml_plain_and_quoted_scalars() {
    let fm = yaml(
        "title: Hello world # a comment\n\
         slug: 'it''s: #1'\n\
         summary: \"A: B # not a comment \\\"q\\\" \\u00e9\"\n\
         date: 2024-03-01 10:00",
    );
    assert_eq!(fm.title.as_deref(), Some("Hello world"));
    assert_eq!(fm.slug.as_deref(), Some("it's: #1"));
    assert_eq!(fm.summary.as_deref(), Some("A: B # not a comment \"q\" é"));
    assert_eq!(fm.date.as_deref(), Some("2024-03-01 10:00"));
    assert_eq!(fm.used, ["title", "slug", "summary", "date"]);
    assert!(fm.ignored.is_empty() && fm.warnings.is_empty(), "{fm:?}");
}

#[test]
fn yaml_flow_and_block_lists() {
    let fm = yaml("tags: [rust, \"a, b\", 'c']\ncategories:\n  - web\n  - Rust\nstray line");
    assert_eq!(fm.tags, ["rust", "a, b", "c", "web"]);
    assert_eq!(fm.used, ["tags", "categories"]);
    assert_eq!(fm.warnings, [Warning::Malformed]);
    let fm = yaml("tags:\n- one\n- two\ntitle: T");
    assert_eq!(fm.tags, ["one", "two"]);
    assert_eq!(fm.title.as_deref(), Some("T"));
    let fm = yaml("tags: one, two ,three");
    assert_eq!(fm.tags, ["one", "two", "three"]);
}

fn entries(body: &str) -> Vec<(String, Entry)> {
    let mut malformed = false;
    let out = parse_yaml(body, &mut malformed);
    assert!(!malformed, "{body}");
    out
}

#[test]
fn yaml_block_scalars() {
    let got = entries(
        "a: |\n  line one\n  line two\n\n  after blank\n\
         b: >-\n  folded\n  text\n\n  para\n\
         c: |\n    keep\n      indented\n\
         d: |+2\n   x\n\
         e: |\n\
         f: plain\n  continued",
    );
    let s = |v: &str| Entry::Str(v.to_string());
    assert_eq!(
        got,
        [
            ("a".to_string(), s("line one\nline two\n\nafter blank")),
            ("b".to_string(), s("folded text\npara")),
            ("c".to_string(), s("keep\n  indented")),
            ("d".to_string(), s(" x")),
            ("e".to_string(), s("")),
            ("f".to_string(), s("plain continued")),
        ]
    );
    let fm = yaml("summary: |\n  line one\n  line two\ntitle: >\n  a\n\n  b");
    assert_eq!(fm.summary.as_deref(), Some("line one line two"));
    assert_eq!(fm.title.as_deref(), Some("a b"));
}

#[test]
fn yaml_nulls_and_empty_lists() {
    let got = entries("a:\nb: ~\nc: null\nd: []\ne:\n  - x\n  -\n  - 'y'");
    assert_eq!(
        got,
        [
            ("a".to_string(), Entry::Null),
            ("b".to_string(), Entry::Null),
            ("c".to_string(), Entry::Null),
            ("d".to_string(), Entry::List(vec![])),
            (
                "e".to_string(),
                Entry::List(vec!["x".to_string(), "y".to_string()])
            ),
        ]
    );
}

#[test]
fn yaml_anchors_aliases_tags_and_maps_are_skipped() {
    let fm = yaml(
        "base: &b\n  x: 1\n\
         title: *b\n\
         slug: !!str abc\n\
         author:\n  name: Kei\n  email: k@x\n\
         extra: {a: 1}\n\
         tags: [a, [b]]\n\
         summary: ok",
    );
    assert_eq!(fm.title, None);
    assert_eq!(fm.slug, None);
    assert!(fm.tags.is_empty());
    assert_eq!(fm.summary.as_deref(), Some("ok"));
    assert_eq!(
        fm.ignored,
        ["base", "title", "slug", "author", "extra", "tags"]
    );
}

#[test]
fn yaml_alias_bomb_is_not_expanded() {
    let mut body = String::from("a: &a [x, x, x, x, x, x, x, x, x]\n");
    for i in 1..9 {
        body.push_str(&format!("b{i}: &b{i} [*a, *a, *a, *a, *a, *a, *a, *a]\n"));
    }
    body.push_str("title: T");
    let fm = yaml(&body);
    assert_eq!(fm.title.as_deref(), Some("T"));
    assert_eq!(fm.ignored.len(), 9);
}

#[test]
fn unknown_keys_and_precedence() {
    let fm = yaml("draft: true\nlayout: post\nexcerpt: e\ndescription: d\nTitle: Big");
    assert_eq!(fm.summary.as_deref(), Some("d"));
    assert_eq!(fm.title.as_deref(), Some("Big"));
    assert_eq!(fm.ignored, ["draft", "layout", "excerpt"]);
    assert_eq!(fm.used, ["description", "Title"]);
    let fm = yaml("title: first\ntitle: second\ntitle:");
    assert_eq!(fm.title.as_deref(), Some("first"));
}

#[test]
fn summary_and_tags_are_cut() {
    let long = "word ".repeat(100);
    let fm = yaml(&format!("summary: {long}"));
    let summary = fm.summary.unwrap();
    assert!(summary.chars().count() <= 300 && summary.ends_with("word"));
    assert!(fm.warnings.contains(&Warning::SummaryCut));
    let tags: Vec<String> = (0..25).map(|i| format!("t{i}")).collect();
    let fm = yaml(&format!("tags: [{}]\ncategories: [T1, x]", tags.join(", ")));
    assert_eq!(fm.tags.len(), 20);
    assert_eq!(fm.tags[19], "t19");
    assert!(fm.warnings.contains(&Warning::TagsCut));
    let fm = yaml("tags: [Rust, rust, ' ']\ncategories: RUST");
    assert_eq!(fm.tags, ["Rust"]);
}

#[test]
fn toml_front_matter() {
    let text = "+++\ntitle = \"T: x\"\ntags = [\"a\", \"b\"]\ndate = 2024-01-02\ndraft = true\n[extra]\nx = 1\n+++\n# Body\n";
    let (fm, rest) = split(text);
    assert_eq!(rest, "# Body\n");
    assert_eq!(fm.format, Some(Format::Toml));
    assert_eq!(fm.title.as_deref(), Some("T: x"));
    assert_eq!(fm.tags, ["a", "b"]);
    assert_eq!(fm.date.as_deref(), Some("2024-01-02"));
    assert!(fm.ignored.contains(&"draft".to_string()));
    assert!(fm.ignored.contains(&"extra".to_string()));
    let (fm, rest) = split("+++\ntitle = \n+++\nx");
    assert_eq!(rest, "x");
    assert_eq!(fm.warnings, [Warning::Malformed]);
    assert_eq!(fm.title, None);
    let deep = format!("+++\na = {}{}\n+++\nx", "[".repeat(5000), "]".repeat(5000));
    let (fm, rest) = split(&deep);
    assert_eq!(rest, "x");
    assert_eq!(fm.warnings, [Warning::Malformed]);
}

#[test]
fn delimiters_bom_and_crlf() {
    let (fm, rest) = split("\u{feff}---\r\ntitle: A\r\n---\r\nBody");
    assert_eq!(fm.title.as_deref(), Some("A"));
    assert_eq!(rest, "Body");
    let (fm, rest) = split("---\ntitle: A\n...\nBody");
    assert_eq!(fm.title.as_deref(), Some("A"));
    assert_eq!(rest, "Body");
    // Not at the start, or a thematic break followed by a blank line.
    for text in [
        "\n---\ntitle: A\n---\n",
        "---\n\ntext\n\n---\nmore",
        "--- x\ntitle: A\n---\n",
    ] {
        let (fm, rest) = split(text);
        assert_eq!(fm, FrontMatter::default(), "{text:?}");
        assert_eq!(rest, text);
    }
}

#[test]
fn unterminated_block_is_kept_as_markdown() {
    let text = "---\ntitle: A\nno end";
    let (fm, rest) = split(text);
    assert_eq!(rest, text);
    assert_eq!(fm.title, None);
    assert_eq!(fm.warnings, [Warning::Unterminated]);
}

#[test]
fn oversized_block_is_removed_unread() {
    let text = format!(
        "---\ntitle: A\nx: {}\n---\nBody",
        "y".repeat(FRONT_MATTER_MAX)
    );
    let (fm, rest) = split(&text);
    assert_eq!(rest, "Body");
    assert_eq!(fm.title, None);
    assert_eq!(fm.format, Some(Format::Yaml));
    assert_eq!(fm.warnings, [Warning::TooLarge]);
}

#[test]
fn malformed_yaml_lines_are_reported_once() {
    let fm = yaml("title: A\n  more words\njust text\nslug: \"open\nauthor: a\n  b: c");
    assert_eq!(fm.title.as_deref(), Some("A more words"));
    assert_eq!(fm.warnings, [Warning::Malformed]);
    assert_eq!(fm.ignored, ["slug", "author"]);
}
