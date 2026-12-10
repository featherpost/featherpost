//! The Featherpost theme kit (`fpost-theme`): start a theme from the starter,
//! preview it locally ([`dev`]), and check and pack a theme folder with the
//! admin's own rules. Every verdict
//! comes from the `fp-theme` library (`fp_theme::check::check_zip`), the
//! code the admin upload runs, so the kit cannot accept a theme the admin
//! refuses.
//!
//! `main.rs` only parses arguments and maps results to exit codes:
//! `0` pass, `1` theme refused (or `--strict` with a warning), `2` usage
//! or I/O.

pub mod dev;
pub mod pack;
pub mod starter;

use fp_theme::CONTRACT_VERSION;

/// The parts of [`VERSION`], joined at compile time.
const VERSION_PARTS: [&str; 4] = [
    env!("CARGO_PKG_VERSION"),
    " (theme contract ",
    CONTRACT_VERSION,
    ")",
];

const VERSION_LEN: usize = {
    let mut len = 0;
    let mut i = 0;
    while i < VERSION_PARTS.len() {
        len += VERSION_PARTS[i].len();
        i += 1;
    }
    len
};

const VERSION_BYTES: [u8; VERSION_LEN] = {
    let mut out = [0u8; VERSION_LEN];
    let mut at = 0;
    let mut i = 0;
    while i < VERSION_PARTS.len() {
        let part = VERSION_PARTS[i].as_bytes();
        let mut j = 0;
        while j < part.len() {
            out[at] = part[j];
            at += 1;
            j += 1;
        }
        i += 1;
    }
    out
};

/// `--version`: the kit's version and the theme contract it checks
/// against, `0.1.0 (theme contract 1)`, so an author can match the kit to
/// a Featherpost release.
pub const VERSION: &str = match std::str::from_utf8(&VERSION_BYTES) {
    Ok(version) => version,
    Err(_) => panic!("the version is not UTF-8"),
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_names_the_library_contract() {
        assert_eq!(
            VERSION,
            format!(
                "{} (theme contract {CONTRACT_VERSION})",
                env!("CARGO_PKG_VERSION")
            )
        );
        assert!(VERSION.contains(CONTRACT_VERSION));
    }
}
