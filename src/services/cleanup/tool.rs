//! The cleanup tools: their names in addresses and in stored rows, and
//! what each one does to the page.

/// A cleanup tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Largest,
    UnusedImages,
    Trash,
    Revisions,
    Recompress,
    Orphans,
    Vacuum,
}

impl Tool {
    /// Every tool, in the Storage page's order.
    pub const ALL: [Tool; 7] = [
        Tool::Largest,
        Tool::UnusedImages,
        Tool::Trash,
        Tool::Revisions,
        Tool::Recompress,
        Tool::Orphans,
        Tool::Vacuum,
    ];

    /// The tools built so far: the Storage page lists only these.
    pub const BUILT: [Tool; 7] = Tool::ALL;

    /// The name in the address (`/admin/storage/<slug>`).
    pub fn slug(self) -> &'static str {
        match self {
            Tool::Largest => "largest",
            Tool::UnusedImages => "unused-images",
            Tool::Trash => "trash",
            Tool::Revisions => "revisions",
            Tool::Recompress => "recompress",
            Tool::Orphans => "orphans",
            Tool::Vacuum => "vacuum",
        }
    }

    /// The stored name (`cleanup_runs.tool`, the audit action
    /// `storage.<code>`, the notification param `tool`).
    pub fn code(self) -> &'static str {
        match self {
            Tool::Largest => "largest",
            Tool::UnusedImages => "unused_images",
            Tool::Trash => "trash",
            Tool::Revisions => "revisions",
            Tool::Recompress => "recompress",
            Tool::Orphans => "orphans",
            Tool::Vacuum => "vacuum",
        }
    }

    /// The tool named `slug` in an address.
    pub fn from_slug(slug: &str) -> Option<Tool> {
        Tool::ALL.into_iter().find(|t| t.slug() == slug)
    }

    /// The tool stored as `code`.
    pub fn from_code(code: &str) -> Option<Tool> {
        Tool::ALL.into_iter().find(|t| t.code() == code)
    }

    /// Built and listed on the Storage page.
    pub fn is_built(self) -> bool {
        Tool::BUILT.contains(&self)
    }

    /// Only shows a list: nothing to confirm or run.
    pub fn view_only(self) -> bool {
        self == Tool::Largest
    }

    /// Acts on its untickable items as a whole (Compact the database):
    /// the confirm posts them. Another tool's untickable item is listed
    /// only, and refused at run time if it is posted anyway.
    pub fn acts_on_whole(self) -> bool {
        self == Tool::Vacuum
    }

    /// A run that acted on an item changed what the blog shows: the page
    /// cache is cleared after it.
    pub fn changes_content(self) -> bool {
        !matches!(self, Tool::Largest | Tool::Vacuum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_codes_round_trip() {
        for tool in Tool::ALL {
            assert_eq!(Tool::from_slug(tool.slug()), Some(tool));
            assert_eq!(Tool::from_code(tool.code()), Some(tool));
        }
        assert_eq!(Tool::UnusedImages.slug(), "unused-images");
        assert_eq!(Tool::UnusedImages.code(), "unused_images");
        assert_eq!(Tool::from_slug("nope"), None);
    }
}
