//! Tool "Orphan files": the walk of `media/`, `pages/` and `themes/`
//! against what the database names (see `orphans` for the rules).

use std::collections::HashSet;
use std::path::Path;
use std::time::SystemTime;

use anyhow::Context;

use super::CleanupSource;
use super::orphans::{
    Candidate, Roots, SCAN_MAX, TEMP_PREFIX, is_media_folder, number, parse_key, removable,
    variant_hash,
};
use crate::db::Db;
use crate::repo;

/// What the database names, read once for a walk.
#[derive(Default)]
struct Known {
    paths: HashSet<String>,
    hashes: HashSet<String>,
    /// The hash of the portfolio's PDF.
    cv: Option<String>,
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
            Candidate::CvFile(hash) => self.cv.as_deref() == Some(hash),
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
    known.cv = repo::portfolio::get(&db.read).await?.pdf_sha256;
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

/// One orphan found by the walk.
pub(super) struct Found {
    pub(super) key: String,
    pub(super) candidate: Candidate,
    pub(super) bytes: u64,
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
        if name == "cv" && is_dir {
            for (file, _) in entries(&pages_dir.join(&name), &mut budget) {
                check("pages", pages_dir, &format!("cv/{file}"));
            }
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

pub(super) async fn walk(state: &impl CleanupSource) -> anyhow::Result<Vec<Found>> {
    let parts = state.cleanup_parts();
    walk_in(parts.db, Roots::of(&parts)).await
}

/// Every orphan below the data folders.
pub(super) async fn walk_in(db: &Db, roots: Roots) -> anyhow::Result<Vec<Found>> {
    let known = known(db).await?;
    tokio::task::spawn_blocking(move || scan(&roots, &known, SystemTime::now()))
        .await
        .context("the orphan walk stopped")
}
