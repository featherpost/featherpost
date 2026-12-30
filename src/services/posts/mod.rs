//! Rich-text posts: drafts, revisions, tags, the life cycle and queries
//! (docs/uml/states.md §1).

mod checks;
mod edit;
mod fields;
mod lifecycle;
mod listing;
mod preview;
mod public;
pub(crate) mod special;

pub use crate::repo::posts::PostRow as Post;
pub use crate::repo::posts::Special;
pub use crate::repo::posts::TagRef;
pub use crate::repo::revisions::{RevisionRow as Revision, RevisionSummary};
pub use crate::repo::tags::Tag;

pub(crate) use checks::{audit, check, check_visible, refuse_special};
pub use edit::{
    Draft, Editable, autosave, create, create_with, get, get_for_edit, restore_revision, revision,
    revisions, save, set_cover,
};
pub(crate) use edit::{Imported, create_imported, create_in};
pub(crate) use fields::{Meta, check_meta, derive_slug, write_meta};
pub(in crate::services) use lifecycle::publish_portfolio;
pub use lifecycle::{
    publish, publish_due, purge, purge_as, restore, schedule, trash, unpublish, unschedule,
};
pub use listing::{
    AdminFilter, AuthorFilter, Page, PostListItem, admin_tags, list_admin, list_admin_tagged,
    search_admin,
};
pub use preview::{PreviewPost, check_preview_link, check_previewable, preview};
pub use public::{
    PostLink, PublicPost, SitemapEntry, last_change, latest_for_feed, list_published,
    list_published_by_tag, neighbours, published_about, published_by_slug, published_portfolio,
    search_published, sitemap_entries,
};

/// Most characters in a post title.
pub(crate) const MAX_TITLE_CHARS: usize = 200;
const MAX_SUMMARY_CHARS: usize = 300;
const MAX_TAGS: usize = 20;
/// Most characters in a tag name.
pub(crate) const MAX_TAG_CHARS: usize = 50;
