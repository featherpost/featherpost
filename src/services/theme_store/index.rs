//! The store's index, `index.signed`: its signature, its shape and the checks of
//! every value before anything uses it.

use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;

use fp_theme::{CONTRACT_VERSION, valid_name, valid_version};

use super::StoreError;
use crate::services::themes::{THEME_ZIP_MAX, compare_versions};

/// The one `format` this build reads.
const FORMAT: u64 = 1;
const SIGNATURE_BYTES: usize = 64;
/// Largest screenshot offered, in bytes (3 MiB).
pub(super) const SCREENSHOT_MAX: usize = 3 * 1024 * 1024;
/// Most themes, and most versions of one theme, in an index.
const MAX_ENTRIES: usize = 1000;
/// Longest title, description or licence, in characters.
const MAX_TEXT_CHARS: usize = 300;

/// A checked index: every name, version, hash and size in it is valid.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Index {
    format: u64,
    /// Rises with every publish, so an older signed index is recognised.
    pub sequence: u64,
    pub themes: Vec<StoreTheme>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StoreTheme {
    pub name: String,
    pub title: Text,
    pub description: Text,
    /// The versions offered, newest first.
    pub versions: Vec<StoreVersion>,
    /// Versions withdrawn from the store.
    pub yanked: Vec<String>,
}

/// A text in the admin's two languages.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Text {
    pub en: String,
    pub vi: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StoreVersion {
    pub version: String,
    /// The theme contract it is written for.
    pub contract: String,
    pub license: String,
    /// Size and SHA-256 of the zip.
    pub size: u64,
    pub sha256: String,
    pub screenshot_size: u64,
    pub screenshot_sha256: String,
}

impl StoreTheme {
    /// The newest version this server can run.
    pub fn newest(&self) -> Option<&StoreVersion> {
        self.versions
            .iter()
            .find(|v| v.contract == CONTRACT_VERSION)
    }
}

impl Index {
    pub fn theme(&self, name: &str) -> Option<&StoreTheme> {
        self.themes.iter().find(|t| t.name == name)
    }

    /// Read `file`: an Ed25519 signature ([`SIGNATURE_BYTES`]), then the JSON
    /// it signs. The JSON is parsed only once one of `keys` matches.
    pub(super) fn open(file: &[u8], keys: &[[u8; 32]]) -> Result<Index, StoreError> {
        let (signature, bytes) = file
            .split_at_checked(SIGNATURE_BYTES)
            .ok_or(StoreError::Untrusted("the index has no signature"))?;
        let signed = keys.iter().any(|key| {
            UnparsedPublicKey::new(&ED25519, key)
                .verify(bytes, signature)
                .is_ok()
        });
        if !signed {
            return Err(StoreError::Untrusted("the signature does not match"));
        }
        let index: Index = serde_json::from_slice(bytes)
            .map_err(|_| StoreError::Untrusted("the index cannot be read"))?;
        if index.format != FORMAT {
            return Err(StoreError::Untrusted("the index has another format"));
        }
        if !index.valid() {
            return Err(StoreError::Untrusted("the index has an invalid value"));
        }
        Ok(index)
    }

    fn valid(&self) -> bool {
        self.themes.len() <= MAX_ENTRIES
            && self.themes.iter().enumerate().all(|(i, theme)| {
                valid_name(&theme.name)
                    && self.themes[..i].iter().all(|t| t.name != theme.name)
                    && theme.valid()
            })
    }
}

impl StoreTheme {
    fn valid(&self) -> bool {
        let newest_first = |a: &str, b: &str| compare_versions(a, b).is_gt();
        self.versions.len() <= MAX_ENTRIES
            && self.yanked.len() <= MAX_ENTRIES
            && [&self.title, &self.description]
                .into_iter()
                .all(|t| valid_text(&t.en) && valid_text(&t.vi))
            && self.versions.iter().all(StoreVersion::valid)
            && self
                .versions
                .windows(2)
                .all(|w| newest_first(&w[0].version, &w[1].version))
            && self
                .yanked
                .iter()
                .all(|y| valid_version(y) && self.versions.iter().all(|v| v.version != *y))
    }
}

impl StoreVersion {
    fn valid(&self) -> bool {
        valid_version(&self.version)
            && valid_text(&self.contract)
            && valid_text(&self.license)
            && (1..=THEME_ZIP_MAX as u64).contains(&self.size)
            && (1..=SCREENSHOT_MAX as u64).contains(&self.screenshot_size)
            && valid_sha256(&self.sha256)
            && valid_sha256(&self.screenshot_sha256)
    }
}

/// One line of 1 to [`MAX_TEXT_CHARS`] characters.
fn valid_text(text: &str) -> bool {
    (1..=MAX_TEXT_CHARS).contains(&text.chars().count()) && !text.chars().any(char::is_control)
}

fn valid_sha256(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::{Value, json};

    use super::*;

    fn pair(seed: u8) -> (Ed25519KeyPair, [u8; 32]) {
        let pair = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
        let public = pair.public_key().as_ref().try_into().unwrap();
        (pair, public)
    }

    fn signed(key: &Ed25519KeyPair, bytes: &[u8]) -> Vec<u8> {
        [key.sign(bytes).as_ref(), bytes].concat()
    }

    fn sample() -> Value {
        let version = |v: &str, contract: &str| {
            json!({
                "version": v, "contract": contract, "license": "AGPL-3.0-only",
                "size": 10, "sha256": "a".repeat(64),
                "screenshot_size": 10, "screenshot_sha256": "b".repeat(64),
            })
        };
        json!({
            "format": 1, "sequence": 7, "later_field": true,
            "themes": [{
                "name": "paper",
                "title": { "en": "Paper", "vi": "Giấy" },
                "description": { "en": "A theme", "vi": "Một theme" },
                "versions": [version("2.0.0", "2"), version("1.10.0", "1"), version("1.9.0", "1")],
                "yanked": ["1.8.0"],
            }],
        })
    }

    fn read(value: &Value) -> Result<Index, StoreError> {
        let (key, public) = pair(1);
        let bytes = serde_json::to_vec(value).unwrap();
        Index::open(&signed(&key, &bytes), &[public])
    }

    #[test]
    fn a_signed_index_is_read() {
        let index = read(&sample()).unwrap();
        assert_eq!(index.sequence, 7);
        let paper = index.theme("paper").unwrap();
        // 2.0.0 needs a contract this server does not have.
        assert_eq!(paper.newest().unwrap().version, "1.10.0");
        assert!(index.theme("other").is_none());
    }

    #[test]
    fn only_a_known_key_over_these_very_bytes_counts() {
        let (first, first_public) = pair(1);
        let (spare, spare_public) = pair(2);
        let (stranger, _) = pair(3);
        let keys = [first_public, spare_public];
        let bytes = serde_json::to_vec(&sample()).unwrap();
        assert!(Index::open(&signed(&first, &bytes), &keys).is_ok());
        assert!(Index::open(&signed(&spare, &bytes), &keys).is_ok());

        let refused = |file: &[u8], keys: &[[u8; 32]]| {
            Index::open(file, keys) == Err(StoreError::Untrusted("the signature does not match"))
        };
        assert!(refused(&signed(&stranger, &bytes), &keys));
        assert!(refused(&signed(&first, &bytes), &[]));
        assert!(refused(&[&[0; 64], &bytes[..]].concat(), &keys));
        let mut changed = signed(&first, &bytes);
        changed.push(b' ');
        assert!(refused(&changed, &keys));
        // The bare JSON, and a file shorter than a signature.
        assert!(refused(&bytes, &keys));
        assert!(Index::open(b"{}", &keys).is_err());
    }

    #[test]
    fn a_signed_index_with_a_bad_value_is_refused() {
        let cases: [(&str, Value); 14] = [
            ("/format", json!(2)),
            ("/sequence", json!(-1)),
            ("/themes/0/name", json!("../paper")),
            ("/themes/0/title/en", json!("")),
            ("/themes/0/title/vi", json!("a\nb")),
            ("/themes/0/description/en", json!("x".repeat(301))),
            ("/themes/0/versions/0/version", json!("2.0")),
            ("/themes/0/versions/0/version", json!("1.0.0")),
            ("/themes/0/versions/0/sha256", json!("A".repeat(64))),
            ("/themes/0/versions/0/size", json!(THEME_ZIP_MAX + 1)),
            ("/themes/0/versions/0/size", json!(0)),
            (
                "/themes/0/versions/0/screenshot_size",
                json!(SCREENSHOT_MAX + 1),
            ),
            ("/themes/0/yanked/0", json!("1.9.0")),
            ("/themes/0/yanked/0", json!("../1")),
        ];
        for (path, value) in cases {
            let mut index = sample();
            *index.pointer_mut(path).unwrap() = value.clone();
            assert!(read(&index).is_err(), "{path} = {value}");
        }
        let mut twice = sample();
        let theme = twice["themes"][0].clone();
        twice["themes"].as_array_mut().unwrap().push(theme);
        assert!(read(&twice).is_err());
    }
}
