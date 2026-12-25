//! Sample contexts for every contract template, and [`Theme::check_samples`]
//! which renders each one. The samples hold exactly the variables of
//! docs/themes.md §5, in the shapes `web::public` builds, so with strict
//! undefined a theme that uses anything else (a typo, a variable from
//! another engine) fails before it goes live.
//!
//! Each sample page has an id and a path, so a page can be rendered on its
//! own ([`Theme::render_sample`]) exactly as the check renders it. The
//! sample site's content is in `sample_data`.

use minijinja::value::Serde;
use minijinja::{Value, context};

use super::error::{ThemeLoadError, jinja_error};
use super::sample_data::vars;
use super::{Theme, options};
use crate::color_scheme::{ColorScheme, color_scheme_value};
use crate::dates::SiteLanguage;

/// The origin of the sample HTML post's frame when themes are checked.
pub const CHECK_FRAME_BASE: &str = "https://pages.example.com";

/// The sample cover image (1200 × 675 JPEG): the path the samples give,
/// which `fpost-theme dev` serves.
pub const SAMPLE_COVER_URL: &str =
    "/media/fe/fe3c76d607f0aad16c1ccc8efb2e2a9d8f85de0dbea962440ba00ad5e0a93208.jpg";

/// Its 640 px wide variant (WebP), named in the sample `srcset`.
pub const SAMPLE_COVER_640_URL: &str =
    "/media/fe/fe3c76d607f0aad16c1ccc8efb2e2a9d8f85de0dbea962440ba00ad5e0a93208-640.webp";

/// A sample page: what it is called, the contract template it renders and
/// the path it stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SamplePage {
    /// Stable id, e.g. `post-html`.
    pub id: &'static str,
    /// The contract template, e.g. `post.html`.
    pub template: &'static str,
    /// What the sample shows, for error messages.
    pub label: &'static str,
    /// Path of the page, for `section` and `canonical`.
    pub path: &'static str,
}

/// Every sample page, in the order the check renders them, with the
/// `section` of each. A theme without `about.html` skips its three.
const PAGES: &[(SamplePage, &str)] = &[
    (
        page_of("home", "index.html", "front page with a lead post", "/"),
        "home",
    ),
    (
        page_of(
            "page-2",
            "index.html",
            "page 2 without a lead post",
            "/page/2",
        ),
        "posts",
    ),
    (
        page_of(
            "post",
            "post.html",
            "post with outline, tags and neighbours",
            "/posts/mot-ngay",
        ),
        "posts",
    ),
    (
        page_of(
            "post-all-blocks",
            "post.html",
            "post with every block type",
            "/posts/kitchen-sink",
        ),
        "posts",
    ),
    (
        page_of(
            "post-html",
            "post.html",
            "embedded HTML post",
            "/posts/trang-html",
        ),
        "posts",
    ),
    (
        page_of("post-preview", "post.html", "post preview", "/preview/42"),
        "home",
    ),
    (
        page_of("tag", "tag.html", "tag page", "/tags/ha-noi"),
        "tags",
    ),
    (page_of("tags", "tags.html", "all tags", "/tags"), "tags"),
    (
        page_of(
            "search",
            "search.html",
            "search with a query",
            "/search?q=ha+noi",
        ),
        "search",
    ),
    (
        page_of(
            "search-empty",
            "search.html",
            "search without a query",
            "/search",
        ),
        "search",
    ),
    (
        page_of("about", "about.html", "About page with a PDF", "/about"),
        "about",
    ),
    (
        page_of(
            "about-html",
            "about.html",
            "HTML About page without a PDF",
            "/about-html",
        ),
        "about",
    ),
    (
        page_of(
            "about-preview",
            "about.html",
            "About page preview",
            "/about-preview",
        ),
        "home",
    ),
    (
        page_of("not-found", "404.html", "page not found", "/missing"),
        "home",
    ),
];

const fn page_of(
    id: &'static str,
    template: &'static str,
    label: &'static str,
    path: &'static str,
) -> SamplePage {
    SamplePage {
        id,
        template,
        label,
        path,
    }
}

/// One page to render: a sample page and its own variables.
pub(super) struct Sample {
    pub(super) page: SamplePage,
    section: &'static str,
    theme_name: String,
    vars: Value,
}

impl Sample {
    /// The full render context: the variables every template receives,
    /// then the sample's own. `branding` gives the site a logo, an icon
    /// and a cover;
    /// `options` is the resolved `options` map, `scheme` the reader's choice
    /// of a light or dark page.
    pub(super) fn ctx(
        &self,
        language: SiteLanguage,
        branding: bool,
        scheme: Option<ColorScheme>,
        options: &serde_json::Value,
    ) -> Value {
        let logo = branding
            .then(|| context! { url => "/site/logo-1a2b3c4d.png", width => 160, height => 32 });
        let icon =
            branding.then(|| context! { url => "/site/icon-5e6f7a8b.png", type => "image/png" });
        let cover = branding.then(|| {
            context! {
                url => "/site/cover-9c0d1e2f.jpg",
                width => 1200,
                height => 675,
                position => "center",
                share_url => "https://blog.example.com/site/cover-9c0d1e2f.jpg",
            }
        });
        // Like the server: the 404 leads home.
        let back = match self.page.id {
            "not-found" => "/",
            _ => self.page.path,
        };
        let base = context! {
            site => context! {
                title => "Sổ tay <Featherpost>",
                description => if branding { "Ghi chép & thử nghiệm" } else { "" },
                language => language.code(),
                timezone_name => "Asia/Ho_Chi_Minh",
                base_url => "https://blog.example.com",
                fonts => context! { heading => Value::from(()), body => Value::from(()), scale => "normal" },
                logo => logo,
                icon => icon,
                cover => cover,
            },
            nav => context! {
                home => "/",
                posts => "/posts",
                tags => "/tags",
                // The 404 sample stands for a blog without the page.
                about => (self.page.id != "not-found").then_some("/about"),
                search => "/search",
                feed => "/feed.xml",
            },
            section => self.section,
            canonical => format!("https://blog.example.com{}", self.page.path),
            theme_name => self.theme_name.as_str(),
            year => 2026,
            options => Value::from(Serde(options)),
            // Previews send no form, so they have no button.
            color_scheme => color_scheme_value(
                scheme,
                Value::from_safe_string(back.to_string()),
                !matches!(self.page.id, "post-preview" | "about-preview"),
            ),
        };
        context! { ..self.vars.clone(), ..base }
    }
}

/// The sample page `page` for a theme named `theme_name`.
fn sample(page: SamplePage, section: &'static str, theme_name: &str, frame_base: &str) -> Sample {
    Sample {
        page,
        section,
        theme_name: theme_name.to_string(),
        vars: vars(page.id, frame_base),
    }
}

/// Every sample page for a theme named `theme_name`, HTML post frames
/// served from `frame_base`.
#[cfg(test)]
pub(super) fn samples(theme_name: &str, frame_base: &str) -> Vec<Sample> {
    PAGES
        .iter()
        .map(|&(page, section)| sample(page, section, theme_name, frame_base))
        .collect()
}

/// The reader's choice in one of the check's renders (see
/// [`Theme::check_samples`]).
fn check_scheme(language: SiteLanguage, branding: bool) -> Option<ColorScheme> {
    branding.then_some(match language {
        SiteLanguage::En => ColorScheme::Dark,
        SiteLanguage::Vi => ColorScheme::Light,
    })
}

/// `<label>, <lang>[, options: <changed>]`: which sample render failed.
fn sample_name(page: &SamplePage, language: SiteLanguage, changed: &str) -> String {
    let options = if changed.is_empty() {
        String::new()
    } else {
        format!(", options: {changed}")
    };
    format!("{}, {}{options}", page.label, language.code())
}

impl Theme {
    /// Every sample page, in the order [`Theme::check_samples`] renders
    /// them, without those of an optional template the theme does not have.
    pub fn sample_pages(&self) -> Vec<SamplePage> {
        PAGES
            .iter()
            .map(|&(page, _)| page)
            .filter(|page| self.has_template(page.template))
            .collect()
    }

    /// The option sets the check renders with: the defaults first (with an
    /// empty description), then variants that reach every value, each with
    /// a short description of what differs from the defaults.
    pub fn sample_option_sets(&self) -> Vec<(String, serde_json::Value)> {
        options::sample_variants(&self.options)
    }

    /// Render the sample page `id` in `language`, with or without a site
    /// logo, icon and cover, for a reader who chose `scheme`, with the
    /// resolved `options`; HTML post frames point at
    /// `frame_base` ([`CHECK_FRAME_BASE`] for the check). A failure names
    /// the template, the line and the sample (`<label>, <lang>`).
    pub fn render_sample(
        &self,
        id: &str,
        language: SiteLanguage,
        branding: bool,
        scheme: Option<ColorScheme>,
        options: &serde_json::Value,
        frame_base: &str,
    ) -> Result<String, ThemeLoadError> {
        let &(page, section) = PAGES
            .iter()
            .find(|(page, _)| page.id == id)
            .ok_or_else(|| ThemeLoadError::new(format!("no sample page {id:?}")))?;
        let sample = sample(page, section, &self.name, frame_base);
        self.env
            .get_template(page.template)
            .and_then(|t| t.render(sample.ctx(language, branding, scheme, options)))
            .map_err(|err| {
                let mut err = jinja_error(&err, &format!("templates/{}", page.template));
                err.sample = Some(sample_name(&page, language, ""));
                err
            })
    }

    /// The templates (each once, in sample order) whose sample page has no
    /// `</head>` outside HTML comments (ASCII case-insensitive), rendered with the default options
    /// in English. The blog's fonts cannot be added to such a page.
    pub fn templates_without_head_end(&self) -> Vec<&'static str> {
        let options = self.resolve_options(&serde_json::Value::Null);
        let mut found: Vec<&'static str> = Vec::new();
        for page in self.sample_pages() {
            if found.contains(&page.template) {
                continue;
            }
            let Ok(html) = self.render_sample(
                page.id,
                SiteLanguage::En,
                false,
                None,
                &options,
                CHECK_FRAME_BASE,
            ) else {
                continue;
            };
            if crate::head::find_head_end(&html).is_none() {
                found.push(page.template);
            }
        }
        found
    }

    /// Render every sample page in both site languages, with and without a
    /// site logo, icon and cover, with every set of [`Theme::sample_option_sets`].
    /// The branded renders are those of a reader who chose a dark (English)
    /// or light (Vietnamese) page, so every choice is rendered without more
    /// renders.
    /// The first failure names the template at fault, the line and the
    /// sample.
    pub fn check_samples(&self) -> Result<(), ThemeLoadError> {
        let sets = self.sample_option_sets();
        for page in self.sample_pages() {
            for (changed, values) in &sets {
                for language in [SiteLanguage::En, SiteLanguage::Vi] {
                    for branding in [false, true] {
                        let scheme = check_scheme(language, branding);
                        self.render_sample(
                            page.id,
                            language,
                            branding,
                            scheme,
                            values,
                            CHECK_FRAME_BASE,
                        )
                        .map_err(|mut err| {
                            err.sample = Some(sample_name(&page, language, changed));
                            err
                        })?;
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
    use crate::theme::builtin::builtin_entries;
    use crate::theme::sample_data::{OUTLINE, SAMPLE_DOC_HTML};
    use crate::theme::{CONTRACT_TEMPLATES, Theme, ThemeSource};

    /// The built-in theme's `theme.toml` renamed `paper`, options kept.
    fn paper_manifest() -> String {
        let builtin = include_str!("../../../../themes/default/theme.toml");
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
        let sample = samples(theme.name(), CHECK_FRAME_BASE)
            .into_iter()
            .find(|s| s.page.label == label)
            .unwrap();
        theme
            .render(
                sample.page.template,
                sample.ctx(SiteLanguage::En, false, None, options),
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
        let css = include_str!("../../../../themes/default/assets/style.css");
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
        assert!(err.to_string().contains("show_toc=false"), "{err}");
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
        assert_eq!(err.line, Some(2), "{err}");
    }

    #[test]
    fn a_variable_outside_the_contract_fails() {
        let theme = theme_with("templates/_paging.html", "{{ page.number }} {{ author }}");
        let err = theme.check_samples().unwrap_err();
        assert_eq!(err.path.as_deref(), Some("templates/_paging.html"), "{err}");
        assert_eq!(err.line, Some(1), "{err}");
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
            "color_scheme",
        ];
        let per_template: &[(&str, &[&str])] = &[
            ("index.html", &["posts", "lead", "page", "tags"]),
            ("post.html", &["post", "older", "newer", "preview"]),
            ("tag.html", &["tag", "posts", "page"]),
            ("tags.html", &["tags"]),
            ("search.html", &["query", "posts", "page", "total"]),
            ("about.html", &["post", "preview", "about"]),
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
            "cover",
        ]);
        let cover = set(&["url", "width", "height", "alt", "srcset", "share_url"]);
        let all = samples("default", CHECK_FRAME_BASE);
        for (template, _) in per_template {
            assert!(
                all.iter().any(|s| s.page.template == *template),
                "{template}"
            );
        }
        for sample in &all {
            let (_, extra) = per_template
                .iter()
                .find(|(t, _)| *t == sample.page.template)
                .unwrap();
            let expected: BTreeSet<String> = common
                .iter()
                .chain(extra.iter())
                .map(|s| s.to_string())
                .collect();
            let ctx = sample.ctx(SiteLanguage::En, true, None, &defaults());
            assert_eq!(keys(&ctx), expected, "{}", sample.page.label);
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
                    "fonts",
                    "logo",
                    "icon",
                    "cover"
                ])
            );
            assert_eq!(
                keys(&site.get_attr("logo").unwrap()),
                set(&["url", "width", "height"])
            );
            assert_eq!(keys(&site.get_attr("icon").unwrap()), set(&["url", "type"]));
            assert_eq!(
                keys(&site.get_attr("cover").unwrap()),
                set(&["url", "width", "height", "position", "share_url"])
            );
            let plain = sample
                .ctx(SiteLanguage::Vi, false, None, &defaults())
                .get_attr("site")
                .unwrap();
            assert!(plain.get_attr("logo").unwrap().is_none());
            assert!(plain.get_attr("icon").unwrap().is_none());
            assert!(plain.get_attr("cover").unwrap().is_none());
            assert_eq!(
                keys(&ctx.get_attr("color_scheme").unwrap()),
                set(&["current", "action", "back"])
            );
            assert_eq!(
                keys(&ctx.get_attr("nav").unwrap()),
                set(&["home", "posts", "tags", "about", "search", "feed"])
            );
            assert_eq!(
                ctx.get_attr("nav")
                    .unwrap()
                    .get_attr("about")
                    .unwrap()
                    .is_none(),
                sample.page.template == "404.html",
                "{}",
                sample.page.label
            );
            if sample.page.template == "about.html" {
                // Like the server's preview address, which is no menu section.
                let preview = ctx.get_attr("preview").unwrap().is_true();
                let section = if preview { "home" } else { "about" };
                assert_eq!(ctx.get_attr("section").unwrap().as_str(), Some(section));
                let about = ctx.get_attr("about").unwrap();
                assert_eq!(keys(&about), set(&["button", "print"]));
                let button = about.get_attr("button").unwrap();
                assert_eq!(
                    keys(&button),
                    set(&["kind", "url", "label", "size_bytes", "updated_at"])
                );
                // The second button goes with the PDF, and only with it.
                let print = about.get_attr("print").unwrap();
                assert_eq!(
                    print.is_none(),
                    button.get_attr("kind").unwrap().as_str() != Some("pdf")
                );
                if !print.is_none() {
                    assert_eq!(keys(&print), set(&["url"]));
                }
            }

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
                    if sample.page.template == "search.html" {
                        want.extend(set(&["title_marks", "summary_marks"]));
                    }
                    assert_eq!(keys(&item), want, "{}", sample.page.label);
                    let item_cover = item.get_attr("cover").unwrap();
                    if !item_cover.is_none() {
                        assert_eq!(keys(&item_cover), cover, "{}", sample.page.label);
                    }
                }
            }
            if matches!(sample.page.template, "post.html" | "about.html") {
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
                        "html",
                        "cover"
                    ])
                );
                let post_cover = ctx.get_attr("post").unwrap().get_attr("cover").unwrap();
                if !post_cover.is_none() {
                    assert_eq!(keys(&post_cover), cover, "{}", sample.page.label);
                }
            }
            if sample.page.template == "tag.html" {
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
        let css = include_str!("../../../../themes/default/assets/style.css");
        assert!(css.contains(".fp-html-frame iframe {\n  width: 100%;\n  height: 80vh;"));
    }

    #[test]
    fn the_builtin_theme_shows_the_sample_cover() {
        let theme = Theme::load_builtin().unwrap();
        let esc = |url: &str| url.replace('/', "&#x2f;");
        let post = render_sample(
            &theme,
            "post with outline, tags and neighbours",
            &defaults(),
        );
        let cover = post.find("<img class=\"post-cover\"").expect("a cover");
        assert!(cover < post.find("<h1").unwrap(), "above the title: {post}");
        assert!(post.contains(&esc(SAMPLE_COVER_640_URL)), "{post}");
        assert!(
            post.contains(r#"loading="eager" fetchpriority="high""#),
            "{post}"
        );
        assert!(
            post.contains(&format!(
                r#"<meta property="og:image" content="{}">"#,
                esc(&format!("https://blog.example.com{SAMPLE_COVER_URL}"))
            )),
            "{post}"
        );
        let home = render_sample(&theme, "front page with a lead post", &defaults());
        let lead = home
            .find("<img class=\"lead-cover\"")
            .expect("the lead's cover");
        assert!(lead < home.find("lead-title").unwrap(), "{home}");
        assert!(
            home.contains(r#"loading="eager" fetchpriority="high" decoding="async""#),
            "{home}"
        );
        let preview = render_sample(&theme, "post preview", &defaults());
        assert!(!preview.contains("post-cover"), "{preview}");
        assert!(!preview.contains("og:image"), "{preview}");
        let page_2 = render_sample(&theme, "page 2 without a lead post", &defaults());
        assert!(page_2.contains("class=\"post-row-cover\""), "{page_2}");
        assert!(!page_2.contains("srcset"), "no variants: {page_2}");
    }

    #[test]
    fn a_theme_that_ignores_the_cover_passes() {
        let theme = theme_with_files(&[
            (
                "templates/post.html",
                "{% extends \"base.html\" %}{% block content %}<h1>{{ post.title }}</h1>{% endblock %}",
            ),
            ("templates/_post_item.html", "<p>{{ item.title }}</p>"),
        ]);
        theme.check_samples().unwrap();
    }

    #[test]
    fn samples_cover_the_listed_cases() {
        let all = samples("default", CHECK_FRAME_BASE);
        let has = |template: &str, test: &dyn Fn(&Value) -> bool| {
            all.iter()
                .filter(|s| s.page.template == template)
                .any(|s| test(&s.ctx(SiteLanguage::En, false, None, &defaults())))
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
        // Covers: on a post page and not, in lists with and without
        // variants (`srcset` empty), and missing.
        let srcset = |v: &Value| attr(&attr(v, "cover"), "srcset").to_string();
        assert!(has("post.html", &|c| !attr(&attr(c, "post"), "cover").is_none()));
        assert!(has("post.html", &|c| attr(&attr(c, "post"), "cover").is_none()));
        let items = |c: &Value| attr(c, "posts").try_iter().unwrap().collect::<Vec<_>>();
        assert!(has("index.html", &|c| !attr(c, "lead").is_none()
            && !srcset(&attr(c, "lead")).is_empty()));
        assert!(has("index.html", &|c| items(c).iter().any(|i| !attr(
            i, "cover"
        )
        .is_none()
            && srcset(i).is_empty())));
        assert!(has("index.html", &|c| items(c)
            .iter()
            .any(|i| attr(i, "cover").is_none())));
        assert!(has("post.html", &|c| !attr(c, "preview").is_true()
            && !attr(c, "older").is_none()
            && !attr(c, "newer").is_none()
            && attr(&attr(c, "post"), "outline").len() > Some(0)));
    }

    #[test]
    fn a_sample_failure_names_the_sample_apart_from_the_message() {
        let theme = theme_with("templates/tags.html", "{{ nope }}");
        let err = theme.check_samples().unwrap_err();
        assert_eq!(err.sample.as_deref(), Some("all tags, en"), "{err}");
        assert!(!err.message.contains("[sample"), "{err:?}");
        assert!(
            err.to_string().ends_with(" [sample: all tags, en]"),
            "{err}"
        );

        let theme = theme_with(
            "templates/404.html",
            "{% extends \"base.html\" %}{% block content %}{% if not options.show_toc %}{{ nope }}{% endif %}{% endblock %}",
        );
        let err = theme.check_samples().unwrap_err();
        assert_eq!(
            err.sample.as_deref(),
            Some("page not found, en, options: show_toc=false"),
            "{err}"
        );
    }

    #[test]
    fn sample_pages_match_the_table() {
        let theme = Theme::load_builtin().unwrap();
        let pages: Vec<(&str, &str, &str)> = theme
            .sample_pages()
            .iter()
            .map(|p| (p.id, p.template, p.path))
            .collect();
        assert_eq!(
            pages,
            [
                ("home", "index.html", "/"),
                ("page-2", "index.html", "/page/2"),
                ("post", "post.html", "/posts/mot-ngay"),
                ("post-all-blocks", "post.html", "/posts/kitchen-sink"),
                ("post-html", "post.html", "/posts/trang-html"),
                ("post-preview", "post.html", "/preview/42"),
                ("tag", "tag.html", "/tags/ha-noi"),
                ("tags", "tags.html", "/tags"),
                ("search", "search.html", "/search?q=ha+noi"),
                ("search-empty", "search.html", "/search"),
                ("about", "about.html", "/about"),
                ("about-html", "about.html", "/about-html"),
                ("about-preview", "about.html", "/about-preview"),
                ("not-found", "404.html", "/missing"),
            ]
        );
        let ids: BTreeSet<&str> = pages.iter().map(|p| p.0).collect();
        assert_eq!(ids.len(), pages.len(), "ids are unique");
        // `base.html` is rendered by every page through `extends`.
        for template in CONTRACT_TEMPLATES.iter().filter(|t| **t != "base.html") {
            assert!(pages.iter().any(|p| p.1 == *template), "{template}");
        }
        let labels: BTreeSet<&str> = theme.sample_pages().iter().map(|p| p.label).collect();
        assert_eq!(labels.len(), pages.len(), "labels are unique");
        let kitchen = theme
            .sample_pages()
            .into_iter()
            .find(|p| p.id == "post-all-blocks")
            .unwrap();
        assert_eq!(kitchen.label, "post with every block type");
    }

    #[test]
    fn a_theme_without_about_html_passes_and_skips_its_samples() {
        let files = builtin_entries()
            .into_iter()
            .filter(|(path, _)| path != "templates/about.html")
            .collect();
        let theme = Theme::from_entries(files, ThemeSource::Builtin).unwrap();
        assert!(!theme.has_template("about.html"));
        assert!(theme.has_template("post.html"));
        theme.check_samples().unwrap();
        let pages = theme.sample_pages();
        assert!(pages.iter().all(|page| page.template != "about.html"));
        let builtin = Theme::load_builtin().unwrap();
        assert!(builtin.has_template("about.html"));
        assert_eq!(pages.len() + 3, builtin.sample_pages().len());
    }

    #[test]
    fn a_failing_about_html_is_named() {
        let theme = theme_with("templates/about.html", "\n{{ older.url }}");
        let err = theme.check_samples().unwrap_err();
        assert_eq!(err.path.as_deref(), Some("templates/about.html"), "{err}");
        assert_eq!(err.line, Some(2), "{err}");
    }

    #[test]
    fn the_about_samples_show_both_kinds_and_both_buttons() {
        let theme = Theme::load_builtin().unwrap();
        let render = |id: &str, language| {
            theme
                .render_sample(id, language, false, None, &defaults(), CHECK_FRAME_BASE)
                .unwrap()
        };
        let text = render("about", SiteLanguage::En);
        // The owner's label, escaped, and the print version beside it.
        assert!(text.contains("Tải CV &lt;PDF&gt;</a>"), "{text}");
        assert!(!text.contains("Download PDF"), "{text}");
        assert!(
            text.contains("<a class=\"button about-button about-print\" href=\"&#x2f;about&#x2f;print\" target=\"_blank\" rel=\"noopener\">"),
            "{text}"
        );
        assert!(text.contains("Print page</a>"), "{text}");
        assert!(text.contains("182 kB · updated December 2, 2026"), "{text}");
        assert!(!text.contains("fp-html-frame"), "{text}");
        let html = render("about-html", SiteLanguage::Vi);
        assert!(html.contains("In &#x2f; Lưu PDF"), "{html}");
        assert!(!html.contains("about-print"), "{html}");
        assert!(
            html.contains("target=\"_blank\" rel=\"noopener\""),
            "{html}"
        );
        assert!(
            html.contains("<div class=\"fp-html-frame\"><iframe"),
            "{html}"
        );
        // A preview's button leads nowhere: no `href` at all.
        let preview = render("about-preview", SiteLanguage::En);
        assert!(preview.contains("Preview, not published."), "{preview}");
        assert!(
            preview.contains("<a class=\"button about-button\" aria-disabled=\"true\">"),
            "{preview}"
        );
        assert!(!preview.contains("\"none\""), "{preview}");
        // Without the page there is no menu item.
        let missing = render("not-found", SiteLanguage::En);
        assert!(!missing.contains(">About</a>"), "{missing}");
        assert!(text.contains(">About</a>"), "{text}");
    }

    /// The check reaches both choices and the reader who made none.
    #[test]
    fn every_choice_of_a_light_or_dark_page_is_checked() {
        for current in ["\"dark\"", "\"light\"", "none"] {
            let theme = theme_with(
                "templates/404.html",
                &format!("{{% if color_scheme.current == {current} %}}{{{{ nope }}}}{{% endif %}}"),
            );
            let err = theme.check_samples().unwrap_err();
            assert_eq!(err.path.as_deref(), Some("templates/404.html"), "{current}");
        }
    }

    #[test]
    fn the_builtin_button_offers_the_other_page() {
        let theme = Theme::load_builtin().unwrap();
        let render = |id: &str, scheme| {
            theme
                .render_sample(
                    id,
                    SiteLanguage::En,
                    false,
                    scheme,
                    &defaults(),
                    CHECK_FRAME_BASE,
                )
                .unwrap()
        };
        let form = "action=\"/color-scheme\" method=\"post\"";
        let back = "<input type=\"hidden\" name=\"back\" value=\"/tags\">";
        for scheme in [None, Some(ColorScheme::Light)] {
            let html = render("tags", scheme);
            assert!(html.contains("<html lang=\"en\">"), "{html}");
            assert!(html.contains(form) && html.contains(back), "{html}");
            assert!(html.contains("name=\"scheme\" value=\"dark\""), "{html}");
        }
        let dark = render("tags", Some(ColorScheme::Dark));
        assert!(dark.contains("<html lang=\"en\" class=\"dark\">"), "{dark}");
        assert!(dark.contains("name=\"scheme\" value=\"light\""), "{dark}");
        // A preview's policy sends no form, but it shows the reader's choice.
        let preview = render("post-preview", Some(ColorScheme::Dark));
        assert!(preview.contains("class=\"dark\""), "{preview}");
        assert!(!preview.contains("name=\"scheme\""), "{preview}");
    }

    #[test]
    fn samples_carry_the_default_font_choice() {
        let theme = theme_with(
            "templates/404.html",
            "{{ site.fonts.scale }}|{{ site.fonts.heading is none }}|{{ site.fonts.body is none }}",
        );
        let html = theme
            .render_sample(
                "not-found",
                SiteLanguage::En,
                false,
                None,
                &theme.resolve_options(&serde_json::Value::Null),
                CHECK_FRAME_BASE,
            )
            .unwrap();
        assert_eq!(html, "normal|True|True");
    }

    #[test]
    fn render_sample_is_the_render_the_check_makes() {
        let theme = Theme::load_builtin().unwrap();
        let all = samples(theme.name(), CHECK_FRAME_BASE);
        assert_eq!(all.len(), theme.sample_pages().len());
        for (_, options) in theme.sample_option_sets() {
            for sample in &all {
                for language in [SiteLanguage::En, SiteLanguage::Vi] {
                    for branding in [false, true] {
                        let direct = theme
                            .env
                            .get_template(sample.page.template)
                            .unwrap()
                            .render(sample.ctx(
                                language,
                                branding,
                                check_scheme(language, branding),
                                &options,
                            ))
                            .unwrap();
                        let via = theme
                            .render_sample(
                                sample.page.id,
                                language,
                                branding,
                                check_scheme(language, branding),
                                &options,
                                CHECK_FRAME_BASE,
                            )
                            .unwrap();
                        assert_eq!(via, direct, "{} {language:?} {branding}", sample.page.id);
                    }
                }
            }
        }
        let err = theme
            .render_sample(
                "nope",
                SiteLanguage::En,
                false,
                None,
                &defaults(),
                CHECK_FRAME_BASE,
            )
            .unwrap_err();
        assert!(err.to_string().contains("nope"), "{err}");
    }

    #[test]
    fn render_sample_names_the_sample_on_failure() {
        let theme = theme_with("templates/tags.html", "{{ nope }}");
        let err = theme
            .render_sample(
                "tags",
                SiteLanguage::Vi,
                true,
                None,
                &defaults(),
                CHECK_FRAME_BASE,
            )
            .unwrap_err();
        assert_eq!(err.path.as_deref(), Some("templates/tags.html"), "{err}");
        assert_eq!(err.sample.as_deref(), Some("all tags, vi"), "{err}");
    }

    #[test]
    fn frame_base_moves_the_html_post_frame() {
        let theme = Theme::load_builtin().unwrap();
        let render = |base: &str| {
            theme
                .render_sample(
                    "post-html",
                    SiteLanguage::En,
                    false,
                    None,
                    &defaults(),
                    base,
                )
                .unwrap()
        };
        let kit = render("/_kit/pages");
        assert!(
            kit.contains(r#"<iframe src="/_kit/pages/7/v2/index.html""#),
            "{kit}"
        );
        assert!(!kit.contains("pages.example.com"), "{kit}");
        let check = render(CHECK_FRAME_BASE);
        assert!(
            check.contains(r#"<iframe src="https://pages.example.com/7/v2/index.html""#),
            "{check}"
        );
        assert_eq!(CHECK_FRAME_BASE, "https://pages.example.com");
        // List items of HTML posts point at the frame base too.
        let home = samples("default", "/_kit/pages").remove(0);
        let ctx = home.ctx(SiteLanguage::En, false, None, &defaults());
        let urls: Vec<String> = ctx
            .get_attr("posts")
            .unwrap()
            .try_iter()
            .unwrap()
            .filter_map(|item| {
                let html = item.get_attr("html").unwrap();
                (!html.is_none()).then(|| html.get_attr("url").unwrap().to_string())
            })
            .collect();
        assert_eq!(urls, ["/_kit/pages/3/v2/index.html"]);
    }

    #[test]
    fn the_sample_outline_keeps_the_renderer_field_order() {
        // `post.outline|tojson` shows the fields in the order the server's
        // renderer writes them: level, id, text.
        let theme = theme_with(
            "templates/post.html",
            "{% extends \"base.html\" %}{% block content %}<pre>{{ post.outline|tojson }}</pre>{% endblock %}",
        );
        let out = theme
            .render_sample(
                "post-all-blocks",
                SiteLanguage::En,
                false,
                None,
                &defaults(),
                CHECK_FRAME_BASE,
            )
            .unwrap();
        let level = out.find("level").unwrap();
        let id = out.find("\"id\"").unwrap();
        let text = out.find("\"text\"").unwrap();
        assert!(level < id && id < text, "{out}");
        // The parsed outline is the file, field for field.
        let file: serde_json::Value =
            serde_json::from_str(include_str!("sample_doc_outline.json")).unwrap();
        assert_eq!(serde_json::to_value(&*OUTLINE).unwrap(), file);
    }

    #[test]
    fn the_builtin_theme_renders_every_block_type() {
        let theme = Theme::load_builtin().unwrap();
        let first_id = &OUTLINE[0].id;
        for language in [SiteLanguage::En, SiteLanguage::Vi] {
            let out = theme
                .render_sample(
                    "post-all-blocks",
                    language,
                    true,
                    None,
                    &defaults(),
                    CHECK_FRAME_BASE,
                )
                .unwrap();
            assert!(
                out.contains(SAMPLE_DOC_HTML),
                "the body is the rendered document"
            );
            assert!(out.contains(&format!("href=\"#{first_id}\"")), "{out}");
        }
        theme.check_samples().unwrap();
    }

    #[test]
    fn missing_strings_lists_unknown_keys_sorted() {
        let theme = theme_with(
            "templates/404.html",
            "{% extends \"base.html\" %}{% block content %}{{ t('nope') }}{% endblock %}",
        );
        assert!(theme.missing_strings().is_empty());
        theme.check_samples().unwrap();
        assert_eq!(
            theme.missing_strings(),
            [("en", "nope".to_string()), ("vi", "nope".to_string())]
        );
        let builtin = Theme::load_builtin().unwrap();
        builtin.check_samples().unwrap();
        assert!(builtin.missing_strings().is_empty());
    }
}
