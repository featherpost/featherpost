//! Theme keys: `default` or `name@version`, and version order.

use fp_theme::{BUILTIN_NAME, valid_name, valid_version};

/// Whether `key` could name an installed theme (`default` or a valid
/// `name@version`). Says nothing about whether it is installed.
pub fn is_key(key: &str) -> bool {
    parse_key(key).is_some()
}

/// Compare two `MAJOR.MINOR.PATCH` versions by number.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    version_order(a).cmp(&version_order(b))
}

/// What a theme key names.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Key<'a> {
    Builtin,
    Uploaded { name: &'a str, version: &'a str },
}

/// Parse `default` or `name@version`; anything else (including names that
/// could not have been installed) is `None`. A parsed key is safe to use
/// as path segments.
pub(super) fn parse_key(key: &str) -> Option<Key<'_>> {
    if key == BUILTIN_NAME {
        return Some(Key::Builtin);
    }
    let (name, version) = key.split_once('@')?;
    (valid_name(name) && name != BUILTIN_NAME && valid_version(version))
        .then_some(Key::Uploaded { name, version })
}

/// Sort key of a version: each part by its numeric value (digits only, any
/// length), so `1.10.0` sorts after `1.9.3`.
pub(super) fn version_order(version: &str) -> Vec<(usize, &str)> {
    version
        .split('.')
        .map(|part| {
            let digits = part.trim_start_matches('0');
            (digits.len(), digits)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(parse_key("default"), Some(Key::Builtin));
        assert_eq!(
            parse_key("paper@1.10.0"),
            Some(Key::Uploaded {
                name: "paper",
                version: "1.10.0"
            })
        );
        for bad in [
            "",
            "paper",
            "paper@",
            "@1.0.0",
            "default@1.0.0",
            "Paper@1.0.0",
            "../x@1.0.0",
            "paper@1.0",
            "paper@1.0.0/..",
            "paper@1.0.0@1.0.0",
        ] {
            assert_eq!(parse_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn versions_compare_by_number() {
        let mut v = vec!["1.2.0", "1.10.0", "1.9.3", "0.1.0", "10.0.0", "2.0.0"];
        v.sort_by(|a, b| version_order(b).cmp(&version_order(a)));
        assert_eq!(v, ["10.0.0", "2.0.0", "1.10.0", "1.9.3", "1.2.0", "0.1.0"]);
        assert!(version_order("01.0.0") == version_order("1.0.0"));
        assert!(version_order("99999999999999999999.0.0") > version_order("9.0.0"));
    }
}
