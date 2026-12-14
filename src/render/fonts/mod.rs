//! The app font catalog: ten families, embedded in the binary.
//!
//! The files come from Fontsource (see `scripts/fetch-fonts.sh`); every
//! family ships `latin`, `latin-ext` and `vietnamese` subsets. Later
//! layers build the stylesheet and serve `/fonts/*` from this catalog.

mod catalog;
mod stylesheet;

pub use catalog::{
    CATALOG, Category, Face, Family, Subset, catalog_version, family, file, license,
};
pub use stylesheet::{FontChoice, Scale, head_links, inject_head, stylesheet};
