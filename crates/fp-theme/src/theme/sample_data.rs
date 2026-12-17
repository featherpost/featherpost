//! The sample site's content: the posts, tags, pages and covers each sample
//! page shows, in the shapes `web::public` builds, and the pre-rendered
//! "every block type" document. `samples` turns them into render contexts.

use std::sync::LazyLock;

use minijinja::value::Serde;
use minijinja::{Value, context};

use super::samples::{SAMPLE_COVER_640_URL, SAMPLE_COVER_URL};

/// The body of the "every block type" sample: `sample_doc.json`, an editor
/// document using every node, mark and font the server's renderer
/// supports, pre-rendered by that renderer. The renderer stays in the
/// server, whose `tests/theme_sample_doc.rs` keeps this file and
/// [`OUTLINE`] equal to its output.
pub(super) const SAMPLE_DOC_HTML: &str = include_str!("sample_doc.html");

/// One heading of the sample outline, with the fields in the order the
/// server's renderer writes them, so `post.outline|tojson` shows them so.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Heading {
    level: u8,
    pub(super) id: String,
    text: String,
}

/// The outline (h2 and h3 headings) of the pre-rendered sample document,
/// parsed once.
pub(super) static OUTLINE: LazyLock<Vec<Heading>> = LazyLock::new(|| {
    // Embedded and covered by a test: it always parses.
    serde_json::from_str(include_str!("sample_doc_outline.json"))
        .unwrap_or_else(|err| panic!("sample_doc_outline.json: {err}"))
});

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

/// The `post` of the About page, as text or as an HTML page: no slug, tags
/// or cover.
fn about_post(html: bool, frame_base: &str) -> Value {
    let post = if html {
        html_post(frame_base)
    } else {
        post(false)
    };
    context! {
        title => "Nguyễn <Minh> An",
        summary => if html { "" } else { "Kỹ sư & người viết" },
        slug => "",
        url => "/about",
        tags => Vec::<Value>::new(),
        cover => Value::from(()),
        ..post
    }
}

/// `about` of `about.html`: the download button with a PDF (with the
/// owner's label) and the print version as the second, else the print
/// button alone. In a preview the buttons have no address.
fn about(pdf: bool, preview: bool) -> Value {
    let url = if pdf { "/about/cv.pdf" } else { "/about/print" };
    context! {
        button => context! {
            kind => if pdf { "pdf" } else { "print" },
            url => (!preview).then_some(url),
            label => pdf.then_some("Tải CV <PDF>"),
            size_bytes => pdf.then_some(182_000),
            updated_at => pdf.then_some("2026-12-01T23:30:00Z"),
        },
        print => pdf.then(|| context! { url => (!preview).then_some("/about/print") }),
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
pub(super) fn vars(id: &str, frame_base: &str) -> Value {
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
        "about" => context! {
            post => about_post(false, frame_base),
            preview => false,
            about => about(true, false),
        },
        "about-html" => context! {
            post => about_post(true, frame_base),
            preview => false,
            about => about(false, false),
        },
        "about-preview" => context! {
            post => about_post(false, frame_base),
            preview => true,
            about => about(false, true),
        },
        _ => context! {},
    }
}
