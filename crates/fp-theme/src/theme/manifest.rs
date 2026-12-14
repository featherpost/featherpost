//! `theme.toml`: parsing it and the checks of its name, version, contract
//! and options.

use bytes::Bytes;
use serde::Deserialize;

use super::CONTRACT_VERSION;
use super::error::ThemeLoadError;
use super::load::{BUILTIN_NAME, ThemeSource};
use super::options::{self, OptionDecl};

/// Longest theme name, in characters.
const MAX_NAME_CHARS: usize = 40;
/// `theme.toml` as written. Unknown top-level keys are ignored, so later
/// contract additions do not break older builds' parsing; `[[options]]`
/// entries are checked strictly by [`options::parse`].
#[derive(Deserialize)]
struct RawManifest {
    name: String,
    version: String,
    featherpost: String,
    license: String,
    options: Option<toml::Value>,
}

/// A checked `theme.toml`.
pub(super) struct Manifest {
    pub(super) name: String,
    pub(super) version: String,
    pub(super) options: Vec<OptionDecl>,
}

/// `true` for 1 to [`MAX_NAME_CHARS`] lowercase ASCII letters, digits or `-`.
pub fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME_CHARS).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `true` for `MAJOR.MINOR.PATCH`, ASCII digits only, no leading zeros.
pub fn valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && (*p == "0" || !p.starts_with('0'))
        })
}

pub(super) fn parse_manifest(src: &str, source: ThemeSource) -> Result<Manifest, ThemeLoadError> {
    let err = |message: String| ThemeLoadError::at("theme.toml", message);
    let manifest: RawManifest =
        toml::from_str(src).map_err(|e| ThemeLoadError::toml("theme.toml", src, &e))?;
    if manifest.license.trim().is_empty() {
        return Err(err("license is empty".into()));
    }
    if !valid_name(&manifest.name) {
        return Err(err(format!(
            "name {:?} must be 1 to {MAX_NAME_CHARS} lowercase letters, digits or '-'",
            manifest.name
        )));
    }
    if source == ThemeSource::Uploaded && manifest.name == BUILTIN_NAME {
        return Err(err(format!(
            "the name {BUILTIN_NAME:?} is reserved for the built-in theme"
        )));
    }
    if !valid_version(&manifest.version) {
        return Err(err(format!(
            "version {:?} must be MAJOR.MINOR.PATCH, digits only (for example 1.0.0)",
            manifest.version
        )));
    }
    if manifest.featherpost != CONTRACT_VERSION {
        return Err(err(format!(
            "featherpost = {:?}: this build supports theme contract {CONTRACT_VERSION:?}",
            manifest.featherpost
        )));
    }
    let options = match manifest.options {
        None => Vec::new(),
        Some(toml::Value::Array(list)) => options::parse(list)?,
        Some(_) => return Err(err("options must be a list of [[options]] tables".into())),
    };
    Ok(Manifest {
        name: manifest.name,
        version: manifest.version,
        options,
    })
}

/// Name, version and number of options of the `theme.toml` among
/// `files`, when it parses and passes the manifest checks of an upload;
/// `None` otherwise. For a report on a theme refused after its manifest.
pub(crate) fn manifest_summary(files: &[(String, Bytes)]) -> Option<(String, String, usize)> {
    let (_, bytes) = files.iter().find(|(path, _)| path == "theme.toml")?;
    let src = std::str::from_utf8(bytes).ok()?;
    let manifest = parse_manifest(src, ThemeSource::Uploaded).ok()?;
    Some((manifest.name, manifest.version, manifest.options.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_have_no_leading_zeros() {
        for good in ["0.0.0", "1.0.0", "10.20.30", "0.1.0"] {
            assert!(valid_version(good), "{good}");
        }
        for bad in [
            "01.0.0", "1.00.0", "1.0.01", "00.0.0", "1.0", "1.0.0.0", "a.b.c", "1..0", "",
        ] {
            assert!(!valid_version(bad), "{bad}");
        }
    }
}
