//! Sample contexts for every contract template, and [`Theme::check_samples`]
//! which renders each one. The samples hold exactly the variables of
//! docs/themes.md §5, in the shapes `web::public` builds, so with strict
//! undefined a theme that uses anything else (a typo, a variable from
//! another engine) fails before it goes live.
//!
//! Each sample page has an id and a path, so a page can be rendered on its
//! own ([`Theme::render_sample`]) exactly as the check renders it.

use std::sync::LazyLock;

use minijinja::value::Serde;
use minijinja::{Value, context};

use super::error::{ThemeLoadError, jinja_error};
use super::{Theme, options};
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
/// `section` of each.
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

/// The body of the "every block type" sample: `sample_doc.json`, an editor
/// document using every node, mark and font the server's renderer
/// supports, pre-rendered by that renderer. The renderer stays in the
/// server, whose `tests/theme_sample_doc.rs` keeps this file and
/// [`OUTLINE`] equal to its output.
const SAMPLE_DOC_HTML: &str = include_str!("sample_doc.html");

/// One heading of the sample outline, with the fields in the order the
/// server's renderer writes them, so `post.outline|tojson` shows them so.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Heading {
    level: u8,
    id: String,
    text: String,
}

/// The outline (h2 and h3 headings) of the pre-rendered sample document,
/// parsed once.
static OUTLINE: LazyLock<Vec<Heading>> = LazyLock::new(|| {
    // Embedded and covered by a test: it always parses.
    serde_json::from_str(include_str!("sample_doc_outline.json"))
        .unwrap_or_else(|err| panic!("sample_doc_outline.json: {err}"))
});

/// One page to render: a sample page and its own variables.
pub(super) struct Sample {
    pub(super) page: SamplePage,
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
                fonts => context! { heading => Value::from(()), body => Value::from(()), scale => "normal" },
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
            canonical => format!("https://blog.example.com{}", self.page.path),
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

/// `post.html` / `PostItem.html` of an HTML post, framed from `frame_base`.
fn html_ref(n: u32, mode: &str, frame_base: &str) -> Value {
    context! { url => format!("{frame_base}/{n}/v2/index.html"), mode => mode }
}

/// A `Cover`: the sample image, with its variant in `srcset` or (as for
/// an image too small for variants) an empty `srcset`.
fn cover(with_variants: bool) -> Value {
    let srcset = if with_variants {
        format!("{SAMPLE_COVER_640_URL} 640w, {SAMPLE_COVER_URL} 1200w")
    } else {
        String::new()
    };
    context! {
        url => SAMPLE_COVER_URL,
        width => 1200,
        height => 675,
        alt => "Hồ <Gươm> lúc bình minh",
        srcset => srcset,
        share_url => format!("https://blog.example.com{SAMPLE_COVER_URL}"),
    }
}

/// A `PostItem`; number 3 is an HTML post. Number 1 has a cover with
/// variants, number 4 one without.
fn post_item(n: u32, frame_base: &str) -> Value {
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
        html => html.then(|| html_ref(n, "embedded", frame_base)),
        cover => match n {
            1 => Some(cover(true)),
            4 => Some(cover(false)),
            _ => None,
        },
    }
}

/// A `PostItem` of the search page, with its marked pieces.
fn search_item(n: u32, frame_base: &str) -> Value {
    let marks = |pieces: &[(&str, bool)]| -> Vec<Value> {
        pieces
            .iter()
            .map(|&(text, marked)| context! { text => text, marked => marked })
            .collect()
    };
    context! {
        title_marks => marks(&[("Bài viết về ", false), ("Hà Nội", true)]),
        summary_marks => marks(&[("Một ngày ở ", false), ("ha noi", true), (" <mùa đông>", false)]),
        ..post_item(n, frame_base)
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
        cover => (!preview).then(|| cover(true)),
    }
}

/// The `post` whose body uses every block type: [`SAMPLE_DOC_HTML`] and
/// [`OUTLINE`], as the server renders a saved post.
fn all_blocks_post() -> Value {
    context! {
        title => "Mọi khối <trong> một bài",
        summary => "Tiêu đề, danh sách, bảng, ảnh, video và mọi kiểu chữ",
        slug => "kitchen-sink",
        url => "/posts/kitchen-sink",
        published_at => "2026-12-01T23:30:00Z",
        body_html => SAMPLE_DOC_HTML,
        tags => vec![tag_ref("Hà Nội", "ha-noi"), tag_ref("rust", "rust")],
        outline => Value::from(Serde(&*OUTLINE)),
        reading_minutes => 3,
        kind => "text",
        html => Value::from(()),
        cover => Value::from(()),
    }
}

/// The `post` of an embedded HTML post: `body_html` is the server's frame
/// markup (shape only; the real listener script is left out).
fn html_post(frame_base: &str) -> Value {
    context! {
        title => "Trang <HTML> tự làm",
        summary => "",
        slug => "trang-html",
        url => "/posts/trang-html",
        published_at => "2026-12-01T23:30:00Z",
        body_html => format!("<div class=\"fp-html-frame\"><iframe src=\"{frame_base}/7/v2/index.html\" sandbox=\"allow-scripts allow-popups allow-forms\" loading=\"lazy\" referrerpolicy=\"no-referrer\" title=\"Trang HTML\"></iframe></div>"),
        tags => vec![tag_ref("rust", "rust")],
        outline => Vec::<Value>::new(),
        reading_minutes => 2,
        kind => "html",
        html => html_ref(7, "embedded", frame_base),
        cover => Value::from(()),
    }
}

fn sidebar() -> Vec<Value> {
    vec![
        tag_count("Hà Nội", "ha-noi", 3),
        tag_count("rust", "rust", 1),
    ]
}

/// The variables of the sample page `id`; `frame_base` is the origin of
/// HTML post frames.
fn vars(id: &str, frame_base: &str) -> Value {
    match id {
        "home" => context! {
            posts => vec![post_item(2, frame_base), post_item(3, frame_base)],
            lead => post_item(1, frame_base),
            page => page(1, 2, None, Some("/page/2")),
            tags => sidebar(),
        },
        "page-2" => context! {
            posts => vec![post_item(4, frame_base)],
            lead => Value::from(()),
            page => page(2, 2, Some("/posts"), None),
            tags => Vec::<Value>::new(),
        },
        "post" => context! {
            post => post(false),
            older => post_link("Bài cũ", "bai-cu"),
            newer => post_link("Bài mới", "bai-moi"),
            preview => false,
        },
        "post-all-blocks" => context! {
            post => all_blocks_post(),
            older => post_link("Bài cũ", "bai-cu"),
            newer => Value::from(()),
            preview => false,
        },
        "post-html" => context! {
            post => html_post(frame_base),
            older => Value::from(()),
            newer => post_link("Bài mới", "bai-moi"),
            preview => false,
        },
        "post-preview" => context! {
            post => post(true),
            older => Value::from(()),
            newer => Value::from(()),
            preview => true,
        },
        "tag" => context! {
            tag => context! { name => "Hà Nội", slug => "ha-noi" },
            posts => vec![post_item(1, frame_base), post_item(2, frame_base)],
            page => page(1, 3, None, Some("/tags/ha-noi/page/2")),
        },
        "tags" => context! { tags => sidebar() },
        "search" => context! {
            query => "ha noi",
            posts => vec![search_item(1, frame_base), search_item(2, frame_base)],
            page => page(1, 2, None, Some("/search?q=ha+noi&page=2")),
            total => 12,
        },
        "search-empty" => context! {
            query => "",
            posts => Vec::<Value>::new(),
            page => page(1, 1, None, None),
            total => 0,
        },
        _ => context! {},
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
    /// Every sample page, in the order [`Theme::check_samples`] renders them.
    pub fn sample_pages(&self) -> Vec<SamplePage> {
        PAGES.iter().map(|&(page, _)| page).collect()
    }

    /// The option sets the check renders with: the defaults first (with an
    /// empty description), then variants that reach every value, each with
    /// a short description of what differs from the defaults.
    pub fn sample_option_sets(&self) -> Vec<(String, serde_json::Value)> {
        options::sample_variants(&self.options)
    }

    /// Render the sample page `id` in `language`, with or without a site
    /// logo and icon, with the resolved `options`; HTML post frames point at
    /// `frame_base` ([`CHECK_FRAME_BASE`] for the check). A failure names
    /// the template, the line and the sample (`<label>, <lang>`).
    pub fn render_sample(
        &self,
        id: &str,
        language: SiteLanguage,
        branding: bool,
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
            .and_then(|t| t.render(sample.ctx(language, branding, options)))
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
            let Ok(html) =
                self.render_sample(page.id, SiteLanguage::En, false, &options, CHECK_FRAME_BASE)
            else {
                continue;
            };
            if crate::head::find_head_end(&html).is_none() {
                found.push(page.template);
            }
        }
        found
    }

    /// Render every sample page in both site languages, with and without a
    /// site logo and icon, with every set of [`Theme::sample_option_sets`].
    /// The first failure names the template at fault, the line and the
    /// sample.
    pub fn check_samples(&self) -> Result<(), ThemeLoadError> {
        let sets = self.sample_option_sets();
        for page in self.sample_pages() {
            for (changed, values) in &sets {
                for language in [SiteLanguage::En, SiteLanguage::Vi] {
                    for branding in [false, true] {
                        self.render_sample(page.id, language, branding, values, CHECK_FRAME_BASE)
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
            let ctx = sample.ctx(SiteLanguage::En, true, &defaults());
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
            if sample.page.template == "post.html" {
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
                            .render(sample.ctx(language, branding, &options))
                            .unwrap();
                        let via = theme
                            .render_sample(
                                sample.page.id,
                                language,
                                branding,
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
                .render_sample("post-html", SiteLanguage::En, false, &defaults(), base)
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
        let ctx = home.ctx(SiteLanguage::En, false, &defaults());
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
