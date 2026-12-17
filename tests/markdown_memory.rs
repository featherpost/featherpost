//! Working memory of the Markdown converter. A counting allocator records
//! the peak heap of one `convert` call on inputs of the largest accepted
//! size (`MD_FILE_MAX`) that make many small nodes, next to the peak of
//! pulldown-cmark alone on the same input (its event tree for the whole
//! file is built before the first event). The
//! converter's own share must stay small: a long paragraph is refused while
//! it is buffered, not after it is held whole and turned into JSON values.
//! This file holds one test: the allocator is global to the binary, and a
//! second test running in parallel would skew the peak.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use featherpost::render::markdown::{self, ImageRef, MD_FILE_MAX, Options, Resolved};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// Largest heap the converter may add to the parser's own peak: about the
/// JSON values of a document at the 2 MiB limit made of small nodes.
const OVER_PARSER: usize = 48 * 1024 * 1024;

fn fill(unit: &str) -> Vec<u8> {
    let mut s = unit.repeat(MD_FILE_MAX / unit.len());
    s.truncate(MD_FILE_MAX);
    s.into_bytes()
}

/// Peak heap above the level before `f`, in bytes.
fn peak<T>(f: impl FnOnce() -> T) -> (usize, T) {
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let out = f();
    (PEAK.load(Ordering::Relaxed) - base, out)
}

/// The parser alone, with the converter's options.
fn parser_peak(md: &[u8]) -> usize {
    use pulldown_cmark::{Options as O, Parser};
    let text = std::str::from_utf8(md).expect("test input is UTF-8");
    let opts = O::ENABLE_TABLES
        | O::ENABLE_STRIKETHROUGH
        | O::ENABLE_TASKLISTS
        | O::ENABLE_FOOTNOTES
        | O::ENABLE_GFM
        | O::ENABLE_WIKILINKS;
    peak(|| Parser::new_ext(text, opts).count()).0
}

/// The converter's peak and whether it accepted the file.
fn convert_peak(md: &[u8]) -> (usize, bool) {
    let mut resolve = |img: &ImageRef| {
        if img.src.starts_with("https://") {
            Resolved::Src(img.src.to_string())
        } else {
            Resolved::Missing {
                reference: img.src.to_string(),
            }
        }
    };
    let label = |p: &str| format!("Missing image: {p}");
    let opts = Options {
        missing_label: &label,
        leading_h1_is_title: false,
    };
    peak(|| markdown::convert(md, &mut resolve, &opts).is_ok())
}

#[test]
fn largest_input_stays_close_to_the_parser() {
    let cases: &[(&str, Vec<u8>)] = &[
        ("plain paragraph", fill("a")),
        ("emphasis runs", fill("*a* ")),
        ("strong runs", fill("**a** ")),
        ("mixed marks", fill("*a* **b** ~~c~~ ")),
        ("code spans", fill("`a` ")),
        ("hard breaks", fill("a\\\n")),
        ("links", fill("[a](https://x.y/z) ")),
        (
            "long-href links",
            fill(&format!("[a](https://x.y/{}) ", "b".repeat(200))),
        ),
        ("bare URLs", fill("https://x.y ")),
        ("footnote refs", fill("[^1] ")),
        ("missing images", fill("![a](b.png) ")),
        ("remote images", fill("![a](https://x.y/b.png) ")),
        ("short paragraphs", fill("*a*\n\n")),
        ("list items", fill("- *a*\n")),
        ("table cells", fill("|*a*|*b*|\n")),
        ("headings", fill("# *a* *b*\n")),
    ];
    let mib = |n: usize| n as f64 / (1024.0 * 1024.0);
    let mut report = String::new();
    let mut over = Vec::new();
    for (name, md) in cases {
        let parser = parser_peak(md);
        let (convert, ok) = convert_peak(md);
        report.push_str(&format!(
            "{name}: convert {:.1} MiB, parser {:.1} MiB ({})\n",
            mib(convert),
            mib(parser),
            if ok { "accepted" } else { "refused" }
        ));
        if convert > parser + OVER_PARSER {
            over.push(*name);
        }
        if *name == "emphasis runs" {
            assert!(!ok, "a paragraph of `*a* ` at the size limit is too long");
        }
    }
    eprintln!("{report}");
    assert!(
        over.is_empty(),
        "too much over the parser: {over:?}\n{report}"
    );
}
