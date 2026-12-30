//! The report of an analysed upload and what the screens list: entry
//! kind, image outcomes, counts, warnings, the created draft and the
//! unfinished sessions.

use crate::services::posts::Special;
use serde::{Deserialize, Serialize};

/// What an import becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A rich-text post.
    Markdown,
    /// An HTML post.
    Html,
}

/// What the content is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// A new draft post.
    #[default]
    Post,
    /// The About page.
    About,
    /// The portfolio, which takes HTML only.
    Portfolio,
}

impl Target {
    /// The special page the upload is for; `None` for a post.
    pub fn page(self) -> Option<Special> {
        match self {
            Self::Post => None,
            Self::About => Some(Special::About),
            Self::Portfolio => Some(Special::Portfolio),
        }
    }
}

/// What happens to one image reference of a Markdown file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Found; will be stored.
    Stored,
    /// Found ignoring case; will be stored.
    Case,
    /// Not in the upload.
    Missing,
    /// `http(s)://`: kept as a remote image, never fetched.
    External,
    /// Not PNG, JPEG, GIF or WebP (SVG, AVIF, HEIC…).
    UnsupportedType,
    /// The bytes are not the image the name says, or too many pixels.
    Invalid,
    /// Over 20 MiB.
    TooLarge,
    /// `data:`, `file:`, `//host`, another scheme, or outside the folder.
    UnsupportedSource,
}

impl Outcome {
    /// The catalog key of its label (`import.result_<outcome>`).
    pub fn key(self) -> &'static str {
        match self {
            Self::Stored => "import.result_stored",
            Self::Case => "import.result_case",
            Self::Missing => "import.result_missing",
            Self::External => "import.result_external",
            Self::UnsupportedType => "import.result_unsupported_type",
            Self::Invalid => "import.result_invalid",
            Self::TooLarge => "import.result_too_large",
            Self::UnsupportedSource => "import.result_unsupported_source",
        }
    }

    /// Whether the image is stored at confirm.
    pub fn found(self) -> bool {
        matches!(self, Self::Stored | Self::Case)
    }

    /// Whether the post shows a "missing image" box in its place.
    pub fn boxed(self) -> bool {
        !self.found() && self != Self::External
    }
}

/// One image reference of the entry file, in document order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageRow {
    /// As written in the Markdown.
    pub reference: String,
    /// The upload's file it matched, if any.
    pub found: Option<String>,
    pub outcome: Outcome,
    /// For a missing image: where it was looked for (an added image of
    /// that file name goes there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
}

/// The count chips of the report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// Images matched (stored or case).
    pub found: u32,
    /// Images that become a "missing image" box (every other outcome but
    /// external).
    pub missing: u32,
    /// Remote images.
    pub external: u32,
    /// Files skipped (server and browser).
    pub skipped: u32,
}

impl Counts {
    pub(super) fn of(rows: &[ImageRow], skipped: usize) -> Self {
        let count = |f: &dyn Fn(Outcome) -> bool| {
            u32::try_from(rows.iter().filter(|r| f(r.outcome)).count()).unwrap_or(u32::MAX)
        };
        Self {
            found: count(&|o| o.found()),
            missing: count(&|o| o.boxed()),
            external: count(&|o| o == Outcome::External),
            skipped: u32::try_from(skipped).unwrap_or(u32::MAX),
        }
    }
}

/// Rows left out of each capped list (at most [`LIST_MAX`] are kept).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Truncated {
    pub images: u32,
    pub links_external: u32,
    pub links_dropped: u32,
    pub skipped: u32,
    pub other_markdown: u32,
    pub unused_added: u32,
    pub gps: u32,
    pub front_ignored: u32,
    pub missing_local: u32,
    pub external: u32,
}

/// The front matter of a Markdown file, as the report shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontMatterReport {
    /// `yaml`, `toml`, or none.
    pub format: Option<String>,
    /// Keys used, as written.
    pub used: Vec<String>,
    /// Keys and constructs not used.
    pub ignored: Vec<String>,
    /// Catalog keys (`import.front_*`).
    pub warnings: Vec<String>,
}

/// What the report says about an HTML entry page (report only; M8 decides
/// what is stored).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlReport {
    /// The page's `<title>`.
    pub title: Option<String>,
    /// Local `src`/`href` targets not in the bundle, as written.
    pub missing_local: Vec<String>,
    /// Resources loaded from other sites (`http(s)://`, `//host`).
    pub external: Vec<String>,
}

/// What confirming does to the special page the upload is for, as it is now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageChange {
    /// The title the page will have.
    pub title: String,
    /// The page is published: the new content goes live on confirm.
    pub published: bool,
    /// The page's kind when it differs from the upload's: that page goes
    /// to the trash.
    pub replaces_kind: Option<Kind>,
}

/// What an upload holds and what confirming it will do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The upload's file name.
    pub name: String,
    #[serde(default)]
    pub target: Target,
    /// For a special page; worked out each time the report is read, since
    /// the page may change before the confirm.
    #[serde(default)]
    pub change: Option<PageChange>,
    pub kind: Kind,
    /// Size of the upload.
    pub size_bytes: u64,
    /// Files in the upload (1 for a single file).
    pub file_count: u64,
    /// The entry file (a path in the upload; `index.html` for a single
    /// HTML file).
    pub entry: String,
    /// Every Markdown and HTML file: the entry choices.
    pub candidates: Vec<String>,
    /// The entry was picked among several files: the admin should check.
    pub several_entries: bool,
    /// The draft's title.
    pub title: Option<String>,
    /// The title is the file's own (front matter or a leading h1), not its
    /// name or an HTML `<title>`.
    #[serde(default)]
    pub title_stated: bool,
    /// One row per image reference (Markdown).
    pub images: Vec<ImageRow>,
    /// The chips, over every row (also those past [`LIST_MAX`]).
    pub counts: Counts,
    /// Links kept (`http(s)`).
    pub links_external: Vec<String>,
    /// Link targets dropped (text kept).
    pub links_dropped: Vec<String>,
    /// Files not imported because of their type (server and browser),
    /// sorted.
    pub skipped: Vec<String>,
    /// Markdown files other than the entry: one post per import.
    pub other_markdown: Vec<String>,
    /// Raw HTML tags and blocks dropped.
    pub raw_html_removed: u32,
    pub front: FrontMatterReport,
    /// For an HTML import.
    pub html: Option<HtmlReport>,
    /// Catalog keys (`import.warn_*`).
    pub warnings: Vec<String>,
    /// JPEG files that carry a GPS location (shown as `import.info_gps`:
    /// it is removed when they are stored).
    pub gps: Vec<String>,
    /// Files of the last "add images" upload that matched no missing
    /// image.
    pub unused_added: Vec<String>,
    pub truncated: Truncated,
}

impl Report {
    /// The count chips.
    pub fn counts(&self) -> Counts {
        self.counts
    }
}

/// The draft an import created, or the special page it updated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    pub post_id: i64,
    #[serde(default)]
    pub target: Target,
    pub kind: Kind,
    /// Distinct images stored.
    pub images_stored: u32,
    /// References shown as a "missing image" box.
    pub images_missing: u32,
    /// Remote images kept.
    pub images_external: u32,
}

/// A session as [`report`] finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReportState {
    Open(Box<Report>),
    /// Already confirmed: go to the post.
    Confirmed(Created),
}

/// An unfinished import, for the upload page's list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub name: String,
    pub target: Target,
    pub kind: Option<Kind>,
    pub entry: Option<String>,
    /// RFC 3339 (UTC).
    pub created_at: String,
}
