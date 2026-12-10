//! Sample contexts for every contract template, and [`Theme::check_samples`]
//! which renders each one. The samples hold exactly the variables of
//! docs/themes.md §5, in the shapes `web::public` builds, so with strict
//! undefined a theme that uses anything else (a typo, a variable from
//! another engine) fails before it goes live.

use minijinja::value::Serde;
use minijinja::{Value, context};

use super::load::{ThemeLoadError, jinja_error};
use super::{Theme, options};
use crate::render::dates::SiteLanguage;

/// One page to render: a contract template and its own variables.
pub(super) struct Sample {
    pub(super) template: &'static str,
    /// What the sample shows, for error messages.
    pub(super) label: &'static str,
    /// Path of the page, for `section` and `canonical`.
    path: &'static str,
    section: &'static str,
    theme_name: String,
    vars: Value,
}

impl Sample {
    /// The full render context: the variables every template receives,
    /// then the sample's own. `branding` gives the site a logo and icon;
    /// `options` is the resolved `options` map.
    pub(super) fn ctx(
        &self,
        language: SiteLanguage,
        branding: bool,
        options: &serde_json::Value,
    ) -> Value {
        let logo = branding
            .then(|| context! { url => "/site/logo-1a2b3c4d.png", width => 160, height => 32 });
        let icon =
            branding.then(|| context! { url => "/site/icon-5e6f7a8b.png", type => "image/png" });
        let base = context! {
            site => context! {
                title => "Sổ tay <Featherpost>",
                description => if branding { "Ghi chép & thử nghiệm" } else { "" },
                language => language.code(),
                timezone_name => "Asia/Ho_Chi_Minh",
                base_url => "https://blog.example.com",
                logo => logo,
                icon => icon,
            },
            nav => context! {
                home => "/",
                posts => "/posts",
                tags => "/tags",
                search => "/search",
                feed => "/feed.xml",
            },
            section => self.section,
            canonical => format!("https://blog.example.com{}", self.path),
            theme_name => self.theme_name.as_str(),
            year => 2026,
            options => Value::from(Serde(options)),
        };
        context! { ..self.vars.clone(), ..base }
    }
}

fn tag_ref(name: &str, slug: &str) -> Value {
    context! { name => name, slug => slug, url => format!("/tags/{slug}") }
}

fn tag_count(name: &str, slug: &str, count: i64) -> Value {
    context! { name => name, slug => slug, url => format!("/tags/{slug}"), count => count }
}

/// `post.html` / `PostItem.html` of an HTML post.
fn html_ref(n: u32, mode: &str) -> Value {
    context! { url => format!("https://pages.example.com/{n}/v2/index.html"), mode => mode }
}

/// A `PostItem`; number 3 is an HTML post.
fn post_item(n: u32) -> Value {
    let html = n == 3;
    context! {
        title => format!("Bài viết <số {n}>"),
        summary => if n.is_multiple_of(2) { String::new() } else { format!("Tóm tắt & ghi chú {n}") },
        url => format!("/posts/bai-viet-{n}"),
        published_at => "2026-12-01T23:30:00Z",
        reading_minutes => n,
        tags => if n.is_multiple_of(2) {
            Vec::new()
        } else {
            vec![tag_ref("Hà Nội", "ha-noi"), tag_ref("rust", "rust")]
        },
        kind => if html { "html" } else { "text" },
        html => html.then(|| html_ref(n, "embedded")),
    }
}

/// A `PostItem` of the search page, with its marked pieces.
fn search_item(n: u32) -> Value {
    let marks = |pieces: &[(&str, bool)]| -> Vec<Value> {
        pieces
            .iter()
            .map(|&(text, marked)| context! { text => text, marked => marked })
            .collect()
    };
    context! {
        title_marks => marks(&[("Bài viết về ", false), ("Hà Nội", true)]),
        summary_marks => marks(&[("Một ngày ở ", false), ("ha noi", true), (" <mùa đông>", false)]),
        ..post_item(n)
    }
}

/// A `Page`.
fn page(number: u32, total_pages: u32, newer: Option<&str>, older: Option<&str>) -> Value {
    context! { number => number, total_pages => total_pages, newer_url => newer, older_url => older }
}

fn post_link(title: &str, slug: &str) -> Value {
    context! { title => title, slug => slug, url => format!("/posts/{slug}") }
}

fn post(preview: bool) -> Value {
    let (slug, url) = if preview {
        ("", "/preview/42".to_string())
    } else {
        ("mot-ngay", "/posts/mot-ngay".to_string())
    };
    context! {
        title => "Một ngày <ở> Hà Nội",
        summary => if preview { "" } else { "Tóm tắt" },
        slug => slug,
        url => url,
        published_at => "2026-12-01T23:30:00Z",
        body_html => "<h2 id=\"h-mo-dau\">Mở đầu</h2><p>Nội dung.</p><h3 id=\"h-chi-tiet\">Chi tiết</h3><p>Thêm.</p>",
        tags => if preview { Vec::new() } else { vec![tag_ref("Hà Nội", "ha-noi")] },
        outline => if preview {
            Vec::new()
        } else {
            vec![
                context! { level => 2, id => "h-mo-dau", text => "Mở đầu" },
                context! { level => 3, id => "h-chi-tiet", text => "Chi tiết" },
            ]
        },
        reading_minutes => 4,
        kind => "text",
        html => Value::from(()),
    }
}

/// The `post` of an embedded HTML post: `body_html` is the server's frame
/// markup (shape only; the real listener script is left out).
fn html_post() -> Value {
    context! {
        title => "Trang <HTML> tự làm",
        summary => "",
        slug => "trang-html",
        url => "/posts/trang-html",
        published_at => "2026-12-01T23:30:00Z",
        body_html => "<div class=\"fp-html-frame\"><iframe src=\"https://pages.example.com/7/v2/index.html\" sandbox=\"allow-scripts allow-popups allow-forms\" loading=\"lazy\" referrerpolicy=\"no-referrer\" title=\"Trang HTML\"></iframe></div>",
        tags => vec![tag_ref("rust", "rust")],
        outline => Vec::<Value>::new(),
        reading_minutes => 2,
        kind => "html",
        html => html_ref(7, "embedded"),
    }
}

/// Every sample page for a theme named `theme_name`.
pub(super) fn samples(theme_name: &str) -> Vec<Sample> {
    let sidebar = vec![
        tag_count("Hà Nội", "ha-noi", 3),
        tag_count("rust", "rust", 1),
    ];
    let sample = |template, label, path, section, vars| Sample {
        template,
        label,
        path,
        section,
        theme_name: theme_name.to_string(),
        vars,
    };
    vec![
        sample(
            "index.html",
            "front page with a lead post",
            "/",
            "home",
            context! {
                posts => vec![post_item(2), post_item(3)],
                lead => post_item(1),
                page => page(1, 2, None, Some("/page/2")),
                tags => sidebar.clone(),
            },
        ),
        sample(
            "index.html",
            "page 2 without a lead post",
            "/page/2",
            "posts",
            context! {
                posts => vec![post_item(4)],
                lead => Value::from(()),
                page => page(2, 2, Some("/posts"), None),
                tags => Vec::<Value>::new(),
            },
        ),
        sample(
            "post.html",
            "post with outline, tags and neighbours",
            "/posts/mot-ngay",
            "posts",
            context! {
                post => post(false),
                older => post_link("Bài cũ", "bai-cu"),
                newer => post_link("Bài mới", "bai-moi"),
                preview => false,
            },
        ),
        sample(
            "post.html",
            "embedded HTML post",
            "/posts/trang-html",
            "posts",
            context! {
                post => html_post(),
                older => Value::from(()),
                newer => post_link("Bài mới", "bai-moi"),
                preview => false,
            },
        ),
        sample(
            "post.html",
            "post preview",
            "/preview/42",
            "home",
            context! {
                post => post(true),
                older => Value::from(()),
                newer => Value::from(()),
                preview => true,
            },
        ),
        sample(
            "tag.html",
            "tag page",
            "/tags/ha-noi",
            "tags",
            context! {
                tag => context! { name => "Hà Nội", slug => "ha-noi" },
                posts => vec![post_item(1), post_item(2)],
                page => page(1, 3, None, Some("/tags/ha-noi/page/2")),
            },
        ),
        sample(
            "tags.html",
            "all tags",
            "/tags",
            "tags",
            context! { tags => sidebar },
        ),
        sample(
            "search.html",
            "search with a query",
            "/search?q=ha+noi",
            "search",
            context! {
                query => "ha noi",
                posts => vec![search_item(1), search_item(2)],
                page => page(1, 2, None, Some("/search?q=ha+noi&page=2")),
                total => 12,
            },
        ),
        sample(
            "search.html",
            "search without a query",
            "/search",
            "search",
            context! {
                query => "",
                posts => Vec::<Value>::new(),
                page => page(1, 1, None, None),
                total => 0,
            },
        ),
        sample(
            "404.html",
            "page not found",
            "/missing",
            "home",
            context! {},
        ),
    ]
}

impl Theme {
    /// Render every contract template with the sample contexts, in both site
    /// languages, with and without a site logo and icon, with the default
    /// options and with the variants of [`options::sample_variants`]. The
    /// first failure names the template at fault and the line.
    pub fn check_samples(&self) -> Result<(), ThemeLoadError> {
        let variants = options::sample_variants(&self.options);
        for sample in samples(&self.name) {
            for (changed, values) in &variants {
                for language in [SiteLanguage::En, SiteLanguage::Vi] {
                    for branding in [false, true] {
                        let fallback = format!("templates/{}", sample.template);
                        let rendered = self
                            .env
                            .get_template(sample.template)
                            .and_then(|t| t.render(sample.ctx(language, branding, values)));
                        if let Err(err) = rendered {
                            let mut err = jinja_error(&err, &fallback);
                            let options = if changed.is_empty() {
                                String::new()
                            } else {
                                format!(", options: {changed}")
                            };
                            err.message.push_str(&format!(
                                " [sample: {}, {}{options}]",
                                sample.label,
                                language.code()
                            ));
                            return Err(err);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use bytes::Bytes;

    use super::*;
    use crate::render::theme::load::builtin_entries;
    use crate::render::theme::{Theme, ThemeSource};

    /// The built-in theme's `theme.toml` renamed `paper`, options kept.
    fn paper_manifest() -> String {
        let builtin = include_str!("../../../themes/default/theme.toml");
        builtin.replacen("name = \"default\"", "name = \"paper\"", 1)
    }

    fn theme_with_files(changes: &[(&str, &str)]) -> Theme {
        let mut files: Vec<(String, Bytes)> = builtin_entries()
            .into_iter()
            .filter(|(p, _)| !changes.iter().any(|(c, _)| c == p))
            .collect();
        for (path, content) in changes {
            files.push((path.to_string(), Bytes::from(content.to_string())));
        }
        if !changes.iter().any(|(p, _)| *p == "theme.toml") {
            files.retain(|(p, _)| p != "theme.toml");
            files.push(("theme.toml".to_string(), Bytes::from(paper_manifest())));
        }
        Theme::from_entries(files, ThemeSource::Uploaded).unwrap()
    }

    fn theme_with(path: &str, content: &str) -> Theme {
        theme_with_files(&[(path, content)])
    }

    fn defaults() -> serde_json::Value {
        Theme::load_builtin()
            .unwrap()
            .resolve_options(&serde_json::Value::Null)
    }

    fn render_sample(theme: &Theme, label: &str, options: &serde_json::Value) -> String {
        let sample = samples(theme.name())
            .into_iter()
            .find(|s| s.label == label)
            .unwrap();
        theme
            .render(
                sample.template,
                sample.ctx(SiteLanguage::En, false, options),
            )
            .unwrap()
    }

    #[test]
    fn show_toc_false_hides_the_table_of_contents() {
        let theme = Theme::load_builtin().unwrap();
        let label = "post with outline, tags and neighbours";
        let shown = render_sample(&theme, label, &defaults());
        assert!(shown.contains("class=\"sidebar toc\""), "{shown}");
        let mut options = defaults();
        options["show_toc"] = serde_json::Value::Bool(false);
        let hidden = render_sample(&theme, label, &options);
        assert!(!hidden.contains("class=\"sidebar toc\""), "{hidden}");
        assert!(hidden.contains("h-mo-dau"), "the body keeps its headings");
    }

    #[test]
    fn accent_is_emitted_as_a_css_variable() {
        let theme = Theme::load_builtin().unwrap();
        let out = render_sample(&theme, "page not found", &defaults());
        assert!(
            out.contains("<style>:root{--accent:#15171c}</style>"),
            "{out}"
        );
        let mut options = defaults();
        options["accent"] = serde_json::Value::from("#2448a8");
        let out = render_sample(&theme, "page not found", &options);
        assert!(
            out.contains("<style>:root{--accent:#2448a8}</style>"),
            "{out}"
        );
        let css = include_str!("../../../themes/default/assets/style.css");
        assert!(
            css.contains("--accent: #15171c;"),
            "a default in the stylesheet"
        );
        assert!(
            css.contains("var(--accent)"),
            "the stylesheet uses the accent"
        );
    }

    #[test]
    fn a_branch_only_a_non_default_option_reaches_is_checked() {
        let theme = theme_with(
            "templates/404.html",
            "{% extends \"base.html\" %}{% block content %}\n{% if not options.show_toc %}{{ nope }}{% endif %}{% endblock %}",
        );
        let err = theme.check_samples().unwrap_err();
        assert_eq!(err.path.as_deref(), Some("templates/404.html"), "{err}");
        assert!(err.message.contains("show_toc=false"), "{err}");
    }

    #[test]
    fn an_undeclared_option_fails_the_samples() {
        let theme = theme_with("templates/_paging.html", "{{ options.layout }}");
        let err = theme.check_samples().unwrap_err();
        assert_eq!(err.path.as_deref(), Some("templates/_paging.html"), "{err}");
    }

    #[test]
    fn builtin_theme_renders_every_sample() {
        Theme::load_builtin().unwrap().check_samples().unwrap();
    }

    #[test]
    fn a_typo_variable_is_named_with_its_template() {
        let theme = theme_with(
            "templates/post.html",
            "{% extends \"base.html\" %}{% block content %}\n{{ post.titel }}{% endblock %}",
        );
        let err = theme.check_samples().unwrap_err();
        assert_eq!(err.path.as_deref(), Some("templates/post.html"), "{err}");
        assert!(err.message.contains("line 2"), "{err}");
    }

    #[test]
    fn a_variable_outside_the_contract_fails() {
        let theme = theme_with("templates/_paging.html", "{{ page.number }} {{ author }}");
        let err = theme.check_samples().unwrap_err();
        assert_eq!(err.path.as_deref(), Some("templates/_paging.html"), "{err}");
        assert!(err.message.starts_with("line 1: "), "{err}");
        assert!(err.message.contains("author"), "{err}");
    }

    #[test]
    fn a_failing_base_template_is_named() {
        let theme = theme_with("templates/base.html", "{{ site.owner }}");
        let err = theme.check_samples().unwrap_err();
        assert_eq!(err.path.as_deref(), Some("templates/base.html"), "{err}");
    }

    fn keys(value: &Value) -> BTreeSet<String> {
        value
            .try_iter()
            .unwrap()
            .map(|k| k.as_str().unwrap().to_string())
            .collect()
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    /// The samples carry exactly the variables of docs/themes.md §5.
    #[test]
    fn samples_match_the_contract() {
        let common = [
            "site",
            "nav",
            "section",
            "canonical",
            "theme_name",
            "year",
            "options",
        ];
        let per_template: &[(&str, &[&str])] = &[
            ("index.html", &["posts", "lead", "page", "tags"]),
            ("post.html", &["post", "older", "newer", "preview"]),
            ("tag.html", &["tag", "posts", "page"]),
            ("tags.html", &["tags"]),
            ("search.html", &["query", "posts", "page", "total"]),
            ("404.html", &[]),
        ];
        let post_item = set(&[
            "title",
            "summary",
            "url",
            "published_at",
            "reading_minutes",
            "tags",
            "kind",
            "html",
        ]);
        let all = samples("default");
        for (template, _) in per_template {
            assert!(all.iter().any(|s| s.template == *template), "{template}");
        }
        for sample in &all {
            let (_, extra) = per_template
                .iter()
                .find(|(t, _)| *t == sample.template)
                .unwrap();
            let expected: BTreeSet<String> = common
                .iter()
                .chain(extra.iter())
                .map(|s| s.to_string())
                .collect();
            let ctx = sample.ctx(SiteLanguage::En, true, &defaults());
            assert_eq!(keys(&ctx), expected, "{}", sample.label);
            assert_eq!(
                keys(&ctx.get_attr("options").unwrap()),
                set(&["accent", "show_toc"])
            );

            let site = ctx.get_attr("site").unwrap();
            assert_eq!(
                keys(&site),
                set(&[
                    "title",
                    "description",
                    "language",
                    "timezone_name",
                    "base_url",
                    "logo",
                    "icon"
                ])
            );
            assert_eq!(
                keys(&site.get_attr("logo").unwrap()),
                set(&["url", "width", "height"])
            );
            assert_eq!(keys(&site.get_attr("icon").unwrap()), set(&["url", "type"]));
            let plain = sample
                .ctx(SiteLanguage::Vi, false, &defaults())
                .get_attr("site")
                .unwrap();
            assert!(plain.get_attr("logo").unwrap().is_none());
            assert!(plain.get_attr("icon").unwrap().is_none());
            assert_eq!(
                keys(&ctx.get_attr("nav").unwrap()),
                set(&["home", "posts", "tags", "search", "feed"])
            );

            if let Ok(page) = ctx.get_attr("page")
                && !page.is_undefined()
            {
                assert_eq!(
                    keys(&page),
                    set(&["number", "total_pages", "newer_url", "older_url"])
                );
            }
            if let Ok(posts) = ctx.get_attr("posts")
                && !posts.is_undefined()
            {
                for item in posts.try_iter().unwrap() {
                    let mut want = post_item.clone();
                    if sample.template == "search.html" {
                        want.extend(set(&["title_marks", "summary_marks"]));
                    }
                    assert_eq!(keys(&item), want, "{}", sample.label);
                }
            }
            if sample.template == "post.html" {
                assert_eq!(
                    keys(&ctx.get_attr("post").unwrap()),
                    set(&[
                        "title",
                        "summary",
                        "slug",
                        "url",
                        "published_at",
                        "body_html",
                        "tags",
                        "outline",
                        "reading_minutes",
                        "kind",
                        "html"
                    ])
                );
            }
            if sample.template == "tag.html" {
                assert_eq!(keys(&ctx.get_attr("tag").unwrap()), set(&["name", "slug"]));
            }
        }
    }

    fn keys_of(value: &Value) -> Vec<String> {
        keys(value).into_iter().collect()
    }

    #[test]
    fn the_builtin_post_page_links_an_html_post_full_screen() {
        let theme = Theme::load_builtin().unwrap();
        let out = render_sample(&theme, "embedded HTML post", &defaults());
        assert!(
            out.contains(r#"<a class="html-fullscreen" href="https:&#x2f;&#x2f;pages.example.com&#x2f;7&#x2f;v2&#x2f;index.html">Open full screen</a>"#),
            "{out}"
        );
        assert!(
            out.contains(r#"<div class="fp-html-frame"><iframe"#),
            "{out}"
        );
        let text = render_sample(
            &theme,
            "post with outline, tags and neighbours",
            &defaults(),
        );
        assert!(!text.contains("html-fullscreen"), "{text}");
        let css = include_str!("../../../themes/default/assets/style.css");
        assert!(css.contains(".fp-html-frame iframe {\n  width: 100%;\n  height: 80vh;"));
    }

    #[test]
    fn samples_cover_the_listed_cases() {
        let all = samples("default");
        let has = |template: &str, test: &dyn Fn(&Value) -> bool| {
            all.iter()
                .filter(|s| s.template == template)
                .any(|s| test(&s.ctx(SiteLanguage::En, false, &defaults())))
        };
        let attr = |v: &Value, name: &str| v.get_attr(name).unwrap();
        assert!(has("search.html", &|c| attr(c, "query").as_str() == Some("")));
        assert!(has("search.html", &|c| !attr(c, "query")
            .as_str()
            .unwrap()
            .is_empty()));
        assert!(has("index.html", &|c| !attr(c, "lead").is_none()
            && attr(&attr(c, "page"), "number").as_usize() == Some(1)));
        assert!(has("index.html", &|c| attr(c, "lead").is_none()
            && attr(&attr(c, "page"), "number").as_usize() == Some(2)));
        assert!(has("post.html", &|c| attr(c, "preview").is_true()));
        // Both kinds of post, in lists and on their own page.
        let kind = |v: &Value| attr(v, "kind").as_str().map(str::to_string);
        assert!(has("post.html", &|c| kind(&attr(c, "post")).as_deref()
            == Some("html")
            && !attr(&attr(c, "post"), "html").is_none()));
        assert!(has("post.html", &|c| kind(&attr(c, "post")).as_deref()
            == Some("text")
            && attr(&attr(c, "post"), "html").is_none()));
        assert!(has("index.html", &|c| attr(c, "posts")
            .try_iter()
            .unwrap()
            .any(|item| kind(&item).as_deref() == Some("html")
                && keys_of(&attr(&item, "html")) == ["mode", "url"])));
        assert!(has("search.html", &|c| attr(c, "posts")
            .try_iter()
            .unwrap()
            .any(
                |item| kind(&item).as_deref() == Some("text") && attr(&item, "html").is_none()
            )));
        assert!(has("post.html", &|c| !attr(c, "preview").is_true()
            && !attr(c, "older").is_none()
            && !attr(c, "newer").is_none()
            && attr(&attr(c, "post"), "outline").len() > Some(0)));
    }
}
