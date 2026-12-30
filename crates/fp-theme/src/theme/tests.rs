//! Tests of the theme module as a whole: loading, every template's render,
//! `t()`, the filters and the render limits.

use bytes::Bytes;
use minijinja::{Error, ErrorKind, Value, context};

use super::builtin::BUILTIN;
use super::render::render_capped;
use super::strings::{Catalogs, MAX_MISSING, MAX_MISSING_KEY, fill};
use super::*;

fn site(language: &str) -> Value {
    context! {
        title => "Blog",
        description => "",
        language => language,
        timezone_name => "Asia/Ho_Chi_Minh",
        base_url => "https://blog.example.com",
        logo => Value::from(()),
        icon => Value::from(()),
        cover => Value::from(()),
    }
}

fn render_str(src: &str, language: &str) -> Result<String, Error> {
    let theme = Theme::load_builtin().unwrap();
    // Named `.html` so auto-escaping applies as in real templates.
    theme
        .env
        .render_named_str("test.html", src, context! { site => site(language) })
}

fn base(language: &str) -> Value {
    context! {
        site => site(language),
        nav => context! { home => "/", posts => "/posts", tags => "/tags", about => "/about", portfolio => "https://me.example.com/", search => "/search", feed => "/feed.xml" },
        section => "home",
        canonical => "https://blog.example.com/",
        theme_name => "default",
        year => 2026,
        options => context! { accent => "#15171c", show_toc => true },
        color_scheme => context! { current => Value::from(()), action => "/color-scheme", back => "/" },
    }
}

fn item() -> Value {
    context! {
        title => "<b>Hi</b>",
        summary => "Sum",
        url => "/posts/hi",
        published_at => "2026-12-01T23:30:00Z",
        reading_minutes => 3,
        tags => vec![context! { name => "Hà Nội", slug => "ha-noi", url => "/tags/ha-noi" }],
        kind => "text",
        html => (),
        cover => (),
    }
}

fn page() -> Value {
    context! { number => 1, total_pages => 2, newer_url => (), older_url => "/page/2" }
}

#[test]
fn builtin_theme_loads_and_has_every_template() {
    let theme = Theme::load_builtin().unwrap();
    assert_eq!(theme.name(), "default");
    assert_eq!(theme.version, "1.1.0");
    for name in CONTRACT_TEMPLATES {
        assert!(theme.env.get_template(name).is_ok(), "{name}");
    }
    let css = theme.assets.iter().find(|a| a.path == "style.css").unwrap();
    assert_eq!(css.hash8.len(), 8);
    assert!(theme.asset(&css.hash8, "style.css").is_some());
    let wrong = if css.hash8 == "00000000" {
        "11111111"
    } else {
        "00000000"
    };
    assert!(theme.asset(wrong, "style.css").is_none());
    assert!(theme.asset(&css.hash8, "../theme.toml").is_none());
}

#[test]
fn every_contract_template_renders() {
    let theme = Theme::load_builtin().unwrap();
    let tag_count =
        context! { name => "Hà Nội", slug => "ha-noi", url => "/tags/ha-noi", count => 2 };
    let cases = [
        (
            "index.html",
            context! { posts => vec![item()], lead => item(), page => page(), tags => vec![tag_count.clone()], ..base("vi") },
        ),
        (
            "post.html",
            context! {
                post => context! {
                    title => "<b>Hi</b>", summary => "", slug => "hi", url => "/posts/hi",
                    published_at => "2026-12-01T23:30:00Z", body_html => "<p>Body</p>",
                    tags => vec![context! { name => "a<b", slug => "a-b", url => "/tags/a-b" }],
                    outline => vec![
                        context! { level => 2, id => "h-a", text => "A" },
                        context! { level => 2, id => "h-b", text => "B" },
                    ],
                    reading_minutes => 1, kind => "text", html => (), cover => (),
                },
                older => context! { title => "Old", slug => "old", url => "/posts/old" },
                newer => (),
                preview => false,
                ..base("en")
            },
        ),
        (
            "tag.html",
            context! { tag => context! { name => "Hà Nội", slug => "ha-noi" }, posts => vec![item()], page => page(), ..base("vi") },
        ),
        (
            "tags.html",
            context! { tags => vec![tag_count], ..base("en") },
        ),
        (
            "search.html",
            context! { query => "<q>", posts => vec![item()], page => page(), total => 1, ..base("en") },
        ),
        ("404.html", base("vi")),
    ];
    for (name, ctx) in cases {
        let out = theme
            .render(name, ctx)
            .unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert!(!out.contains("<script"), "{name}");
        assert!(!out.contains("<b>Hi</b>"), "{name} must escape");
    }
}

#[test]
fn date_and_iso_use_site_zone_and_language() {
    let src = r#"{{ "2026-12-01T23:30:00Z"|date }} {{ "2026-12-01T23:30:00+00:00"|iso }}"#;
    assert_eq!(
        render_str(src, "vi").unwrap(),
        "2 tháng 12, 2026 2026-12-01T23:30:00Z"
    );
    assert_eq!(
        render_str(src, "en").unwrap(),
        "December 2, 2026 2026-12-01T23:30:00Z"
    );
}

#[test]
fn t_uses_site_language() {
    assert_eq!(
        render_str(r#"{{ t("nav.posts") }}"#, "vi").unwrap(),
        "Bài viết"
    );
    assert_eq!(
        render_str(r#"{{ t("nav.posts") }}"#, "en").unwrap(),
        "Posts"
    );
}

#[test]
fn t_falls_back_to_key_for_missing_string() {
    assert_eq!(
        render_str(r#"{{ t("no.such.key") }}"#, "en").unwrap(),
        "no.such.key"
    );
    // Logged once, still rendered every time.
    assert_eq!(
        render_str(r#"{{ t("no.such.key") }}"#, "en").unwrap(),
        "no.such.key"
    );
}

#[test]
fn a_missing_string_is_logged_once_per_language() {
    let catalogs = Catalogs::parse("a = \"A\"", "a = \"A\"").unwrap();
    assert!(catalogs.first_missing("en", "x"));
    assert!(!catalogs.first_missing("en", "x"));
    assert!(catalogs.first_missing("vi", "x"));
    assert!(catalogs.first_missing("en", "y"));
}

#[test]
fn missing_keys_kept_are_capped() {
    let catalogs = Catalogs::parse("a = \"A\"", "a = \"A\"").unwrap();
    assert!(!catalogs.first_missing("en", &"k".repeat(MAX_MISSING_KEY + 1)));
    for i in 0..MAX_MISSING * 2 {
        catalogs.first_missing("en", &format!("visitor-{i}"));
    }
    let kept = catalogs.missing.lock().unwrap().len();
    assert_eq!(kept, MAX_MISSING);
    assert!(!catalogs.first_missing("vi", "new"));
}

#[test]
fn date_and_iso_pass_bad_input_through() {
    for src in [
        r#"{{ "yesterday"|iso }}"#,
        r#"{{ "yesterday"|date }}"#,
        r#"{{ ""|iso }}{{ ""|date }}"#,
    ] {
        let out = render_str(src, "en").unwrap();
        assert!(!out.contains("tháng"), "{src}");
    }
    assert_eq!(
        render_str(r#"{{ "yesterday"|iso }}|{{ "yesterday"|date }}"#, "en").unwrap(),
        "yesterday|yesterday"
    );
    assert_eq!(render_str(r#"{{ ""|iso }}"#, "en").unwrap(), "");
}

#[test]
fn t_fills_placeholders() {
    let out = render_str(r#"{{ t("post.minutes", n=4) }}"#, "vi").unwrap();
    assert_eq!(out, "4 phút đọc");
    let out = render_str(r#"{{ t("search.results", n=2, q="<x>") }}"#, "en").unwrap();
    assert_eq!(out, "Results for “&lt;x&gt;”: 2");
}

#[test]
fn t_fills_placeholders_in_one_pass() {
    // A value that looks like a placeholder is printed as is.
    let out = render_str(r#"{{ t("search.results", n=2, q="{n}") }}"#, "en").unwrap();
    assert_eq!(out, "Results for “{n}”: 2");
    let out = render_str(r#"{{ t("search.results", q="{n}", n="{q}") }}"#, "en").unwrap();
    assert_eq!(out, "Results for “{n}”: {q}");
}

#[test]
fn t_rejects_unused_values_and_unfilled_placeholders() {
    let err = render_str(r#"{{ t("post.minutes", n=1, m=2) }}"#, "en").unwrap_err();
    assert!(
        format!("{err:#}").contains("unknown keyword argument 'm'"),
        "{err:#}"
    );
    let err = render_str(r#"{{ t("post.minutes") }}"#, "en").unwrap_err();
    assert!(format!("{err:#}").contains("{n}"), "{err:#}");
    assert!(render_str(r#"{{ t("nav.posts", n=1) }}"#, "en").is_err());
}

#[test]
fn fill_keeps_braces_that_are_not_placeholders() {
    let lookup = |_: &str| -> Result<Option<String>, Error> { Ok(None) };
    assert_eq!(fill("a { b } {} {", lookup).unwrap(), "a { b } {} {");
}

#[test]
fn t_needs_site_in_context() {
    let theme = Theme::load_builtin().unwrap();
    assert!(
        theme
            .env
            .render_str(r#"{{ t("nav.posts") }}"#, context! {})
            .is_err()
    );
}

#[test]
fn asset_url_is_hashed() {
    let out = render_str(r#"{{ asset_url("style.css") }}"#, "en").unwrap();
    let hash = out
        .strip_prefix("/assets/default/")
        .and_then(|rest| rest.strip_suffix("/style.css"))
        .unwrap();
    assert_eq!(hash.len(), 8);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(render_str(r#"{{ asset_url("nope.css") }}"#, "en").is_err());
}

fn with_manifest(manifest: &'static str) -> Vec<(String, Bytes)> {
    builtin::builtin_entries()
        .into_iter()
        .map(|(path, bytes)| {
            if path == "theme.toml" {
                (path, Bytes::from_static(manifest.as_bytes()))
            } else {
                (path, bytes)
            }
        })
        .collect()
}

#[test]
fn theme_rejects_wrong_contract_version() {
    let files = with_manifest(
        "name = \"default\"\nversion = \"1.0.0\"\nfeatherpost = \"2\"\nlicense = \"MIT\"\n",
    );
    let err = Theme::from_entries(files, ThemeSource::Builtin).unwrap_err();
    assert!(err.to_string().contains("contract"), "{err}");
}

#[test]
fn theme_rejects_missing_manifest_field_and_template() {
    let files = with_manifest("name = \"default\"\nfeatherpost = \"1\"\nlicense = \"MIT\"\n");
    let err = Theme::from_entries(files, ThemeSource::Builtin).unwrap_err();
    assert!(err.to_string().starts_with("theme.toml: "), "{err}");
    assert!(err.message.contains("version"), "{err}");
    let files = builtin::builtin_entries()
        .into_iter()
        .filter(|(path, _)| path != "templates/tags.html")
        .collect();
    let err = Theme::from_entries(files, ThemeSource::Builtin).unwrap_err();
    assert!(err.to_string().contains("tags.html"), "{err}");
}

#[test]
fn catalogs_with_different_keys_are_refused() {
    let err = Catalogs::parse("a = \"A\"", "b = \"B\"").err().unwrap();
    assert_eq!(err.path.as_deref(), Some("locales/vi.toml"));
    let err = Catalogs::parse("a = 1", "a = \"A\"").err().unwrap();
    assert_eq!(err.path.as_deref(), Some("locales/en.toml"));
}

#[test]
fn fuel_limit_stops_runaway_templates() {
    let theme = Theme::load_builtin().unwrap();
    let err = theme
        .env
        .render_str(
            "{% for i in range(100000) %}{% for j in range(100) %}{{ j }}{% endfor %}{% endfor %}",
            context! {},
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::OutOfFuel);
}

#[test]
fn output_cap_stops_huge_pages() {
    let theme = Theme::load_builtin().unwrap();
    // One instruction, far under the fuel limit, but 5 MB of output.
    let huge = theme
        .env
        .template_from_str("{{ \"a\" * 5000000 }}")
        .unwrap();
    let err = render_capped(&huge, context! {}).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::WriteFailure);
    let small = theme.env.template_from_str("{{ \"é\" * 3 }}").unwrap();
    assert_eq!(render_capped(&small, context! {}).unwrap(), "ééé");
}

#[test]
fn large_blogs_render_within_the_fuel_limit() {
    let theme = Theme::load_builtin().unwrap();
    let tags: Vec<Value> = (0..10_000)
            .map(|i| {
                context! { name => format!("tag {i}"), slug => format!("t{i}"), url => format!("/tags/t{i}"), count => 1 }
            })
            .collect();
    let out = theme
        .render("tags.html", context! { tags => tags, ..base("en") })
        .unwrap();
    assert!(out.contains("t9999\">tag 9999"));

    let outline: Vec<Value> = (0..2_000)
        .map(|i| context! { level => 2, id => format!("h-{i}"), text => format!("Heading {i}") })
        .collect();
    let out = theme
        .render(
            "post.html",
            context! {
                post => context! {
                    title => "Long", summary => "", slug => "long", url => "/posts/long",
                    published_at => "2026-12-01T23:30:00Z", body_html => "<p>Body</p>",
                    tags => Vec::<Value>::new(), outline => outline, reading_minutes => 1,
                    kind => "text", html => (), cover => (),
                },
                older => (), newer => (), preview => false,
                ..base("en")
            },
        )
        .unwrap();
    assert!(out.contains("h-1999"));
}

#[test]
fn every_builtin_file_is_listed() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../themes/default");
    let mut on_disk = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(&root).unwrap();
                on_disk.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    on_disk.sort();
    let mut listed: Vec<String> = BUILTIN.iter().map(|(p, _)| p.to_string()).collect();
    listed.sort();
    assert_eq!(on_disk, listed);
}
