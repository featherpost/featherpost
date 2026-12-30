//! Tool "Orphan files": what is on disk under `DATA_DIR/media`,
//! `DATA_DIR/pages` and `DATA_DIR/themes` that the database no longer
//! names.
//!
//! - **media:** a file in `media/<aa>/` that is neither a `media.path` nor
//!   a variant `<sha256>-<w>.webp` of a row's `sha256`;
//! - **pages:** a folder `pages/<id>` with no HTML post `id` (trashed or
//!   not), a folder `pages/<id>/v<n>` with no version row;
//! - **cv:** a file in `pages/cv/` that is not the portfolio's PDF
//!   (`<sha256>.pdf`, named by `portfolio_page`);
//! - **themes:** a folder `themes/<name>` with no installed version, a
//!   folder `themes/<name>/<version>` with no `themes` row (an install
//!   cut off before its row, a delete whose folder removal failed);
//! - a leftover `.tmp-*` entry directly in `media/`, `media/<aa>/`,
//!   `pages/`, `pages/<id>/`, `pages/cv/` or `themes/`.
//!
//! Anything modified less than [`MIN_AGE`] ago is never listed (an upload
//! in progress; a new PDF is named by its row within moments, long before
//! that). Links are never followed nor listed, and the walk stops
//! after [`SCAN_MAX`] entries. Keys are paths relative to `DATA_DIR`
//! (`media/ab/x.webp`, `pages/12/v3`); a key of another form is refused.
//! The run checks each key again under the same rules, holding the only
//! write connection (no row can be committed in between), then removes it.
//! The walk itself is in `orphans_walk.rs`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context;

use crate::db::Db;
use crate::repo;
use crate::services::storage::{Orphans, dir_size};

use super::orphans_walk::{walk, walk_in};
use super::{CleanupSource, Item, Outcome, Preview, Tool};

/// Entries younger than this are never listed nor removed.
pub const MIN_AGE: Duration = Duration::from_secs(3600);

/// The most directory entries one walk looks at.
pub const SCAN_MAX: usize = 200_000;

pub(super) const TEMP_PREFIX: &str = ".tmp-";

/// What a key names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Candidate {
    /// `media/<aa>/<name>`: a file.
    MediaFile { folder: String, name: String },
    /// `pages/<id>`: a folder.
    PostDir(i64),
    /// `pages/<id>/v<n>`: a folder.
    VersionDir(i64, i64),
    /// `pages/cv/<sha256>.pdf`: the hash.
    CvFile(String),
    /// `themes/<name>`: a folder.
    ThemeName(String),
    /// `themes/<name>/<version>`: a folder.
    ThemeVersion(String, String),
    /// A `.tmp-*` entry.
    Temp,
}

impl Candidate {
    pub(super) fn note(&self) -> &'static str {
        match self {
            Candidate::MediaFile { .. } => "storage.orphan_media",
            Candidate::PostDir(_) => "storage.orphan_post",
            Candidate::VersionDir(..) => "storage.orphan_version",
            Candidate::CvFile(_) => "storage.orphan_cv",
            Candidate::ThemeName(_) | Candidate::ThemeVersion(..) => "storage.orphan_theme",
            Candidate::Temp => "storage.orphan_temp",
        }
    }
}

/// A folder name of two lowercase hex digits (`media/<aa>`).
pub(super) fn is_media_folder(name: &str) -> bool {
    name.len() == 2
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `name` as a number written the canonical way.
pub(super) fn number(name: &str) -> Option<i64> {
    let n: i64 = name.parse().ok()?;
    (n.to_string() == name && n > 0).then_some(n)
}

/// A key's root folder and what it names; `None` for any other form
/// (`..`, `.`, empty parts, backslashes, another root, a deeper path).
pub(super) fn parse_key(key: &str) -> Option<(&str, Candidate)> {
    if key.contains(['\\', '\0']) {
        return None;
    }
    let parts: Vec<&str> = key.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return None;
    }
    let temp = |name: &str| name.starts_with(TEMP_PREFIX) && name.len() > TEMP_PREFIX.len();
    let candidate = match parts.as_slice() {
        ["media" | "pages" | "themes", name] if temp(name) => Candidate::Temp,
        ["themes", name] if fp_theme::valid_name(name) => Candidate::ThemeName((*name).to_string()),
        ["themes", name, version]
            if fp_theme::valid_name(name) && fp_theme::valid_version(version) =>
        {
            Candidate::ThemeVersion((*name).to_string(), (*version).to_string())
        }
        ["media", folder, name] if is_media_folder(folder) => {
            if temp(name) {
                Candidate::Temp
            } else {
                Candidate::MediaFile {
                    folder: (*folder).to_string(),
                    name: (*name).to_string(),
                }
            }
        }
        ["pages", "cv", name] if temp(name) => Candidate::Temp,
        ["pages", "cv", name] => Candidate::CvFile(cv_hash(name)?.to_string()),
        ["pages", id] => Candidate::PostDir(number(id)?),
        ["pages", id, name] => {
            number(id)?;
            if temp(name) {
                Candidate::Temp
            } else {
                let version = number(name.strip_prefix('v')?)?;
                Candidate::VersionDir(number(id)?, version)
            }
        }
        _ => return None,
    };
    Some((parts[0], candidate))
}

/// The hash in a PDF file name `<64 hex>.pdf`.
pub(super) fn cv_hash(name: &str) -> Option<&str> {
    let hash = name.strip_suffix(".pdf")?;
    (hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(hash)
}

/// Whether `key` names something this tool may remove.
pub fn valid_key(key: &str) -> bool {
    parse_key(key).is_some()
}

/// The hash of a variant file name `<sha256>-<w>.webp`.
pub(super) fn variant_hash(name: &str) -> Option<&str> {
    let stem = name.strip_suffix(".webp")?;
    let (hash, width) = stem.rsplit_once('-')?;
    number(width)?;
    Some(hash)
}

/// The bytes of the entry at `path` when it may be removed: of the
/// expected type (a file for a media file, a folder for a post or version
/// folder, either for a temporary entry), not a link, modified at least
/// [`MIN_AGE`] before `now`. `None` otherwise.
pub(super) fn removable(path: &Path, candidate: &Candidate, now: SystemTime) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let kind = meta.file_type();
    let fits = match candidate {
        Candidate::MediaFile { .. } | Candidate::CvFile(_) => kind.is_file(),
        Candidate::PostDir(_)
        | Candidate::VersionDir(..)
        | Candidate::ThemeName(_)
        | Candidate::ThemeVersion(..) => kind.is_dir(),
        Candidate::Temp => kind.is_file() || kind.is_dir(),
    };
    if !fits {
        return None;
    }
    let age = now.duration_since(meta.modified().ok()?).ok()?;
    if age < MIN_AGE {
        return None;
    }
    Some(if kind.is_dir() {
        dir_size(path)
    } else {
        meta.len()
    })
}

/// The data folders the tool looks in.
pub struct Roots {
    pub media: PathBuf,
    pub pages: PathBuf,
    pub themes: PathBuf,
}

impl Roots {
    pub(super) fn of(parts: &super::CleanupParts<'_>) -> Self {
        Roots {
            media: parts.media_dir.clone(),
            pages: parts.pages_dir.clone(),
            themes: parts.themes_dir.clone(),
        }
    }
}

/// How many orphans there are and what they take (one bounded walk): the
/// storage monitor keeps it in its snapshot for [`estimate`].
pub(crate) async fn totals(db: &Db, roots: Roots) -> anyhow::Result<Orphans> {
    let found = walk_in(db, roots).await?;
    Ok(Orphans {
        count: found.len() as u64,
        bytes: found
            .iter()
            .fold(0u64, |sum, f| sum.saturating_add(f.bytes)),
    })
}

/// Every orphan, largest first, all ticked.
pub async fn preview(state: &impl CleanupSource) -> Result<Preview, crate::services::ServiceError> {
    let items = walk(state)
        .await?
        .into_iter()
        .map(|f| Item {
            label: f.key.clone(),
            note: Some(f.candidate.note().into()),
            key: f.key,
            bytes: f.bytes,
            ticked: true,
            tickable: true,
            count: None,
            used_by: Vec::new(),
            thumb: None,
            when: None,
            resize: None,
        })
        .collect();
    Ok(Preview::new(Tool::Orphans, items))
}

/// What removing every orphan frees, as the last storage measurement
/// found it (0 before the first one): the Storage page asks on every
/// load, so it does not walk the folders. The preview walks them live.
pub async fn estimate(state: &impl CleanupSource) -> Result<u64, crate::services::ServiceError> {
    Ok(crate::services::storage::cached(&state.storage_parts())
        .await
        .and_then(|snap| snap.orphans)
        .map_or(0, |o| o.bytes))
}

/// The path of a parsed key below the data folders, when every folder on
/// the way is a real folder (not a link).
fn resolve(roots: &Roots, key: &str) -> Option<PathBuf> {
    let (root, rest) = key.split_once('/')?;
    let base = match root {
        "media" => &roots.media,
        "pages" => &roots.pages,
        "themes" => &roots.themes,
        _ => return None,
    };
    let mut path = base.to_path_buf();
    let parts: Vec<&str> = rest.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        path.push(part);
        if i + 1 < parts.len() {
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.file_type().is_dir() {
                return None;
            }
        }
    }
    Some(path)
}

/// Remove orphan `key` if it still is one; skipped otherwise (a refused
/// key, a link, too young, named by a row now, gone).
pub async fn run_one(state: &impl CleanupSource, key: &str) -> anyhow::Result<Outcome> {
    let Some((_, candidate)) = parse_key(key) else {
        return Ok(Outcome::Skipped);
    };
    let parts = state.cleanup_parts();
    // Held until the entry is gone: no row naming it can commit meanwhile.
    let mut conn = parts
        .db
        .write
        .acquire()
        .await
        .context("cannot get the write connection")?;
    let named = match &candidate {
        Candidate::MediaFile { folder, name } => {
            repo::media::path_in_use(&mut *conn, &format!("{folder}/{name}")).await?
                || match variant_hash(name) {
                    Some(hash) => repo::cleanup::sha256_exists(&mut *conn, hash).await?,
                    None => false,
                }
        }
        Candidate::CvFile(hash) => repo::cleanup::cv_named(&mut *conn, hash).await?,
        Candidate::PostDir(id) => repo::cleanup::html_post_exists(&mut *conn, *id).await?,
        Candidate::VersionDir(id, n) => repo::cleanup::version_exists(&mut *conn, *id, *n).await?,
        Candidate::ThemeName(name) => repo::cleanup::theme_exists(&mut *conn, name, None).await?,
        Candidate::ThemeVersion(name, version) => {
            repo::cleanup::theme_exists(&mut *conn, name, Some(version)).await?
        }
        Candidate::Temp => false,
    };
    if named {
        return Ok(Outcome::Skipped);
    }
    let (roots, key) = (Roots::of(&parts), key.to_string());
    let removed = tokio::task::spawn_blocking(move || -> anyhow::Result<Option<u64>> {
        let Some(path) = resolve(&roots, &key) else {
            return Ok(None);
        };
        let Some(bytes) = removable(&path, &candidate, SystemTime::now()) else {
            return Ok(None);
        };
        let meta = std::fs::symlink_metadata(&path)?;
        let result = if meta.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match result {
            Ok(()) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err).with_context(|| format!("cannot remove {key}")),
        }
    })
    .await
    .context("the orphan removal stopped")??;
    drop(conn);
    Ok(removed.map_or(Outcome::Skipped, |freed| Outcome::Done { freed }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_outside_the_data_folders_are_refused() {
        for key in [
            "../db.sqlite",
            "media/../db.sqlite",
            "media/ab/../../x",
            "media/./ab/x",
            "media//x",
            "media/ab/x/y",
            "media/AB/x",
            "media/abc/x",
            "media/ab/",
            "media",
            "pages/",
            "pages/abc",
            "pages/01",
            "pages/0",
            "pages/1/x",
            "pages/1/v01",
            "pages/1/v2/x",
            "pages/cv",
            "pages/cv/x.pdf",
            "pages/cv/notes.txt",
            "pages/cv/ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789.pdf",
            "pages/cv/.tmp-",
            "pages/cv/a/b.pdf",
            "themes/Paper",
            "themes/paper/1.0",
            "themes/paper/01.0.0",
            "themes/paper/1.0.0/x",
            "themes/../x",
            "/etc/passwd",
            "media\\ab\\x",
            "media/.tmp-",
        ] {
            assert!(!valid_key(key), "{key}");
        }
        assert_eq!(
            parse_key("media/ab/x.webp").unwrap().1,
            Candidate::MediaFile {
                folder: "ab".into(),
                name: "x.webp".into()
            }
        );
        assert_eq!(parse_key("pages/12").unwrap().1, Candidate::PostDir(12));
        assert_eq!(
            parse_key("pages/12/v3").unwrap().1,
            Candidate::VersionDir(12, 3)
        );
        let hash = "0123456789abcdef".repeat(4);
        assert_eq!(
            parse_key(&format!("pages/cv/{hash}.pdf")).unwrap().1,
            Candidate::CvFile(hash)
        );
        assert_eq!(
            parse_key("themes/paper").unwrap().1,
            Candidate::ThemeName("paper".into())
        );
        assert_eq!(
            parse_key("themes/paper/1.0.0").unwrap().1,
            Candidate::ThemeVersion("paper".into(), "1.0.0".into())
        );
        for key in [
            "media/.tmp-a",
            "media/ab/.tmp-a",
            "pages/.tmp-a",
            "pages/4/.tmp-a",
            "pages/cv/.tmp-a",
            "themes/.tmp-a",
        ] {
            assert_eq!(parse_key(key).unwrap().1, Candidate::Temp, "{key}");
        }
    }

    #[test]
    fn variant_names() {
        assert_eq!(variant_hash("abc-640.webp"), Some("abc"));
        assert_eq!(variant_hash("abc.webp"), None);
        assert_eq!(variant_hash("abc-x.webp"), None);
        assert_eq!(variant_hash("abc-640.png"), None);
    }
}
