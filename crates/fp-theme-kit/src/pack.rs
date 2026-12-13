//! `fpost-theme pack`: check a theme folder exactly as `fpost-theme check` does, then
//! write the zip that was checked as `<name>-<version>.zip`, atomically.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use fp_theme::report::{Input, InputError, Report, check_path};

/// A zip that `pack` wrote.
#[derive(Debug)]
pub struct Packed {
    /// Where it was written.
    pub path: PathBuf,
    /// Its size.
    pub bytes: u64,
    /// SHA-256 of the zip, lowercase hex: the hash the admin lists for the
    /// installed version.
    pub sha256: String,
}

/// Why nothing was written.
#[derive(Debug, thiserror::Error)]
pub enum PackError {
    /// The admin would refuse the theme; the report says why.
    #[error("the admin would refuse this theme")]
    Refused(Box<Report>),
    /// The target exists and `force` was not given.
    #[error("{}: already exists; bump the theme's version or use --force", .0.display())]
    Exists(PathBuf),
    /// The zip could not be written (the message names the path), or the
    /// input is not a folder.
    #[error("{0}")]
    Io(String),
    /// The folder is missing or cannot be read.
    #[error(transparent)]
    Input(InputError),
}

impl PackError {
    /// `1` for a refused theme, `2` for a usage or I/O problem.
    pub fn exit_code(&self) -> u8 {
        match self {
            PackError::Refused(_) => 1,
            PackError::Exists(_) | PackError::Io(_) | PackError::Input(_) => 2,
        }
    }
}

/// Check the theme folder `dir` and write its zip. `out` is a folder to
/// put `<name>-<version>.zip` in (default: the current directory) or,
/// when it ends in `.zip`, the file itself. An existing file is replaced
/// only with `force`. Nothing is written when the theme is refused.
pub fn pack(dir: &Path, out: Option<&Path>, force: bool) -> Result<Packed, PackError> {
    let input = Input::from_path(dir).map_err(PackError::Input)?;
    if let Input::Zip(_) = input {
        return Err(PackError::Io(format!(
            "{}: pack takes a theme folder, not a zip",
            dir.display()
        )));
    }
    let report = check_path(&input, &dir.display().to_string()).map_err(PackError::Input)?;
    if !report.ok() {
        return Err(PackError::Refused(Box::new(report)));
    }
    let (Some(checked), Some(zip)) = (&report.checked, &report.zip) else {
        // A passing report always carries both; refuse rather than guess.
        return Err(PackError::Refused(Box::new(report)));
    };
    let file = format!("{}-{}.zip", checked.theme.name(), checked.theme.version());
    let target = target_path(out, &file);
    if !force && fs::symlink_metadata(&target).is_ok() {
        return Err(PackError::Exists(target));
    }
    write_atomic(&target, zip, force)?;
    Ok(Packed {
        bytes: zip.len() as u64,
        sha256: checked.sha256.clone(),
        path: target,
    })
}

/// `out` itself when it ends in `.zip`, else `out/<file>`; `<file>` in the
/// current directory without `out`.
fn target_path(out: Option<&Path>, file: &str) -> PathBuf {
    match out {
        None => PathBuf::from(file),
        Some(out) if is_zip_name(out) => out.to_path_buf(),
        Some(out) => out.join(file),
    }
}

fn is_zip_name(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
}

/// Write `bytes` to `.<file>.tmp-<16 hex>` next to `target`, then move it
/// into place: over an existing file only with `force`. The temp file is
/// removed on every path.
fn write_atomic(target: &Path, bytes: &[u8], force: bool) -> Result<(), PackError> {
    let name = target
        .file_name()
        .ok_or_else(|| PackError::Io(format!("{}: not a file name", target.display())))?;
    let parent = target.parent().unwrap_or(Path::new(""));
    let temp = parent.join(format!(".{}.tmp-{}", name.to_string_lossy(), random_hex()));
    let cannot =
        |err: io::Error| PackError::Io(format!("cannot write {}: {err}", target.display()));

    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
    if let Err(err) = written {
        // The write error below is the one that matters.
        let _ = fs::remove_file(&temp);
        return Err(cannot(err));
    }

    let placed = if force {
        fs::rename(&temp, target).map_err(cannot)
    } else {
        place_new(&temp, target).map_err(|err| match err.kind() {
            io::ErrorKind::AlreadyExists => PackError::Exists(target.to_path_buf()),
            _ => cannot(err),
        })
    };
    // After a rename the temp file is gone already; this is a no-op then.
    let _ = fs::remove_file(&temp);
    placed
}

/// Move `temp` to `target` without replacing a file that appeared since
/// the first check: a hard link fails if `target` exists. File systems
/// without hard links fall back to a check and a rename.
fn place_new(temp: &Path, target: &Path) -> io::Result<()> {
    match fs::hard_link(temp, target) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(err),
        Err(_) => {
            if fs::symlink_metadata(target).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(temp, target)
        }
    }
}

/// 16 lowercase hex digits from the OS random number generator.
fn random_hex() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("OS random number generator unavailable");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `812 B`, `61.4 KiB`, `17.2 MiB`, as the check report prints sizes.
pub fn size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_is_a_folder_or_a_zip_name() {
        assert_eq!(target_path(None, "a-1.0.0.zip"), Path::new("a-1.0.0.zip"));
        assert_eq!(
            target_path(Some(Path::new("dist")), "a-1.0.0.zip"),
            Path::new("dist/a-1.0.0.zip")
        );
        assert_eq!(
            target_path(Some(Path::new("dist/X.ZIP")), "a-1.0.0.zip"),
            Path::new("dist/X.ZIP")
        );
    }

    #[test]
    fn random_hex_is_16_hex_digits() {
        let hex = random_hex();
        assert_eq!(hex.len(), 16);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(hex, random_hex());
    }

    #[test]
    fn sizes_read_like_the_report() {
        assert_eq!(size(812), "812 B");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(3 * 1024 * 1024 / 2), "1.5 MiB");
    }
}
