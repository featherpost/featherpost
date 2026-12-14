//! The check report of `fpost theme check` and `fpost-theme check`: decide
//! what the input is, walk and pack a folder (or read a zip), run
//! [`check_zip`](crate::check::check_zip) on the bytes, and format the
//! verdict as text or JSON.
//!
//! A folder is checked as the zip [`pack_bytes`](crate::pack::pack_bytes)
//! makes of it, so the verdict is the upload's own. The check stops at the
//! first error, like the upload; warnings (accepted by the upload) are
//! collected in full.
//! Nothing here prints or writes: the binaries print [`Report::to_text`]
//! or [`Report::to_json`] and exit with [`Report::exit_code`].
//!
//! The input is in `input`, the check and its verdict in `verdict`, the
//! text and JSON output in `output`.

mod input;
mod output;
mod verdict;

pub use input::{Input, InputError};
pub use output::write_report;
pub use verdict::{Finding, Report, Stats, ThemeSummary, check_path, upload_warnings};

/// Languages and brandings every sample page is rendered in.
const LANGUAGES: usize = 2;
const BRANDINGS: usize = 2;

const MIB: u64 = 1024 * 1024;
