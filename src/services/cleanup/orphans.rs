//! Tool "Orphan files": what is on disk under `DATA_DIR/media`,
//! `DATA_DIR/pages` and `DATA_DIR/themes` that the database no longer
//! names.
//!
//! - **media:** a file in `media/<aa>/` that is neither a `media.path` nor
//!   a variant `<sha256>-<w>.webp` of a row's `sha256`;
//! - **pages:** a folder `pages/<id>` with no HTML post `id` (trashed or
//!   not), a folder `pages/<id>/v<n>` with no version row;
//! - **themes:** a folder `themes/<name>` with no installed version, a
//!   folder `themes/<name>/<version>` with no `themes` row (an install
//!   cut off before its row, a delete whose folder removal failed);
//! - a leftover `.tmp-*` entry directly in `media/`, `media/<aa>/`,
//!   `pages/`, `pages/<id>/` or `themes/`.
//!
//! Anything modified less than [`MIN_AGE`] ago is never listed (an upload
//! in progress). Links are never followed nor listed, and the walk stops
//! after [`SCAN_MAX`] entries. Keys are paths relative to `DATA_DIR`
//! (`media/ab/x.webp`, `pages/12/v3`); a key of another form is refused.
//! The run checks each key again under the same rules, holding the only
//! write connection (no row can be committed in between), then removes it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context;

use crate::db::Db;
use crate::repo;
use crate::services::storage::{Orphans, dir_size};

use super::{CleanupSource, Item, Outcome, Preview, Tool};

/// Entries younger than this are never listed nor removed.
pub const MIN_AGE: Duration = Duration::from_secs(3600);

/// The most directory entries one walk looks at.
pub const SCAN_MAX: usize = 200_000;

const TEMP_PREFIX: &str = ".tmp-";

/// What a key names.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Candidate {
    /// `media/<aa>/<name>`: a file.
    MediaFile { folder: String, name: String },
    /// `pages/<id>`: a folder.
    PostDir(i64),
    /// `pages/<id>/v<n>`: a folder.
    VersionDir(i64, i64),
    /// `themes/<name>`: a folder.
    ThemeName(String),
    /// `themes/<name>/<version>`: a folder.
    ThemeVersion(String, String),
    /// A `.tmp-*` entry.
    Temp,
}

impl Candidate {
    fn note(&self) -> &'static str {
        match self {
            Candidate::MediaFile { .. } => "storage.orphan_media",
            Candidate::PostDir(_) => "storage.orphan_post",
            Candidate::VersionDir(..) => "storage.orphan_version",
            Candidate::ThemeName(_) | Candidate::ThemeVersion(..) => "storage.orphan_theme",
            Candidate::Temp => "storage.orphan_temp",
        }
    }
}

/// A folder name of two lowercase hex digits (`media/<aa>`).
fn is_media_folder(name: &str) -> bool {
    name.len() == 2
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `name` as a number written the canonical way.
fn number(name: &str) -> Option<i64> {
    let n: i64 = name.parse().ok()?;
    (n.to_string() == name && n > 0).then_some(n)
}

/// A key's root folder and what it names; `None` for any other form
/// (`..`, `.`, empty parts, backslashes, another root, a deeper path).
fn parse_key(key: &str) -> Option<(&str, Candidate)> {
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

/// Whether `key` names something this tool may remove.
pub fn valid_key(key: &str) -> bool {
    parse_key(key).is_some()
}

/// The hash of a variant file name `<sha256>-<w>.webp`.
fn variant_hash(name: &str) -> Option<&str> {
    let stem = name.strip_suffix(".webp")?;
    let (hash, width) = stem.rsplit_once('-')?;
    number(width)?;
    Some(hash)
}

/// What the database names, read once for a walk.
#[derive(Default)]
struct Known {
    paths: HashSet<String>,
    hashes: HashSet<String>,
    html_posts: HashSet<i64>,
    versions: HashSet<(i64, i64)>,
    themes: HashSet<(String, String)>,
}

impl Known {
    /// Whether the database names `candidate` (it is not an orphan).
    fn names(&self, candidate: &Candidate) -> bool {
        match candidate {
            Candidate::MediaFile { folder, name } => {
                self.paths.contains(&format!("{folder}/{name}"))
                    || variant_hash(name).is_some_and(|h| self.hashes.contains(h))
            }
            Candidate::PostDir(id) => self.html_posts.contains(id),
            Candidate::VersionDir(id, n) => self.versions.contains(&(*id, *n)),
            Candidate::ThemeName(name) => self.themes.iter().any(|(n, _)| n == name),
            Candidate::ThemeVersion(name, version) => {
                self.themes.contains(&(name.clone(), version.clone()))
            }
            Candidate::Temp => false,
        }
    }
}

async fn known(db: &Db) -> anyhow::Result<Known> {
    let mut known = Known::default();
    for (hash, path) in repo::cleanup::media_names(&db.read).await? {
        known.hashes.insert(hash);
        known.paths.insert(path);
    }
    known.html_posts = repo::cleanup::html_post_ids(&db.read)
        .await?
        .into_iter()
        .collect();
    known.versions = repo::cleanup::version_keys(&db.read)
        .await?
        .into_iter()
        .collect();
    known.themes = repo::cleanup::theme_keys(&db.read)
        .await?
        .into_iter()
        .collect();
    Ok(known)
}

/// The bytes of the entry at `path` when it may be removed: of the
/// expected type (a file for a media file, a folder for a post or version
/// folder, either for a temporary entry), not a link, modified at least
/// [`MIN_AGE`] before `now`. `None` otherwise.
fn removable(path: &Path, candidate: &Candidate, now: SystemTime) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let kind = meta.file_type();
    let fits = match candidate {
        Candidate::MediaFile { .. } => kind.is_file(),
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

/// One orphan found by the walk.
struct Found {
    key: String,
    candidate: Candidate,
    bytes: u64,
}

/// The entries of `dir` as (name, is a real folder), links and names that
/// are not UTF-8 left out; counts each against `budget`.
fn entries(dir: &Path, budget: &mut usize) -> Vec<(String, bool)> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in read.flatten() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        // `file_type` does not follow a link.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        if let Ok(name) = entry.file_name().into_string() {
            out.push((name, kind.is_dir()));
        }
    }
    out
}

/// The data folders the tool looks in.
pub struct Roots {
    pub media: PathBuf,
    pub pages: PathBuf,
    pub themes: PathBuf,
}

impl Roots {
    fn of(parts: &super::CleanupParts<'_>) -> Self {
        Roots {
            media: parts.media_dir.clone(),
            pages: parts.pages_dir.clone(),
            themes: parts.themes_dir.clone(),
        }
    }
}

/// Walk `media/`, `pages/` and `themes/` (blocking).
fn scan(roots: &Roots, known: &Known, now: SystemTime) -> Vec<Found> {
    let (media_dir, pages_dir) = (roots.media.as_path(), roots.pages.as_path());
    let mut budget = SCAN_MAX;
    let mut found = Vec::new();
    let mut check = |root: &str, base: &Path, rel: &str| {
        let key = format!("{root}/{rel}");
        let Some((_, candidate)) = parse_key(&key) else {
            return;
        };
        if known.names(&candidate) {
            return;
        }
        if let Some(bytes) = removable(&base.join(rel), &candidate, now) {
            found.push(Found {
                key,
                candidate,
                bytes,
            });
        }
    };

    for (name, is_dir) in entries(media_dir, &mut budget) {
        if name.starts_with(TEMP_PREFIX) {
            check("media", media_dir, &name);
        } else if is_dir && is_media_folder(&name) {
            for (file, _) in entries(&media_dir.join(&name), &mut budget) {
                check("media", media_dir, &format!("{name}/{file}"));
            }
        }
    }

    for (name, is_dir) in entries(pages_dir, &mut budget) {
        if name.starts_with(TEMP_PREFIX) {
            check("pages", pages_dir, &name);
            continue;
        }
        let Some(id) = number(&name).filter(|_| is_dir) else {
            continue;
        };
        if !known.html_posts.contains(&id) {
            // The whole folder; its versions are not listed apart.
            check("pages", pages_dir, &name);
            continue;
        }
        for (sub, _) in entries(&pages_dir.join(&name), &mut budget) {
            check("pages", pages_dir, &format!("{name}/{sub}"));
        }
    }

    let themes_dir = roots.themes.as_path();
    for (name, is_dir) in entries(themes_dir, &mut budget) {
        if name.starts_with(TEMP_PREFIX) || !is_dir {
            check("themes", themes_dir, &name);
            continue;
        }
        if !known.names(&Candidate::ThemeName(name.clone())) {
            // The whole folder; its versions are not listed apart.
            check("themes", themes_dir, &name);
            continue;
        }
        for (version, _) in entries(&themes_dir.join(&name), &mut budget) {
            check("themes", themes_dir, &format!("{name}/{version}"));
        }
    }
    found
}

async fn walk(state: &impl CleanupSource) -> anyhow::Result<Vec<Found>> {
    let parts = state.cleanup_parts();
    walk_in(parts.db, Roots::of(&parts)).await
}

/// Every orphan below the data folders.
async fn walk_in(db: &Db, roots: Roots) -> anyhow::Result<Vec<Found>> {
    let known = known(db).await?;
    tokio::task::spawn_blocking(move || scan(&roots, &known, SystemTime::now()))
        .await
        .context("the orphan walk stopped")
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
