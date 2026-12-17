//! `fpost-theme new`: the starter theme (`crates/fp-theme-kit/starter/`), embedded
//! in the binary, written into a new folder under a name of the author's
//! choosing.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use fp_theme::{BUILTIN_NAME, valid_name};

/// One starter file: its path inside the theme and its bytes, embedded from
/// `crates/fp-theme-kit/starter/<path>`.
macro_rules! starter_file {
    ($path:literal) => {
        ($path, include_bytes!(concat!("../starter/", $path)))
    };
}

/// Every file of the starter theme: its path inside the theme and its
/// bytes, sorted by path as `fp_theme::folder::walk` lists them. A test
/// keeps this list equal to the folder.
pub const STARTER: &[(&str, &[u8])] = &[
    starter_file!("LICENSE"),
    starter_file!("README.md"),
    starter_file!("assets/icon.svg"),
    starter_file!("assets/screenshot.png"),
    starter_file!("assets/style.css"),
    starter_file!("locales/en.toml"),
    starter_file!("locales/vi.toml"),
    starter_file!("templates/404.html"),
    starter_file!("templates/_paging.html"),
    starter_file!("templates/_post_item.html"),
    starter_file!("templates/about.html"),
    starter_file!("templates/base.html"),
    starter_file!("templates/index.html"),
    starter_file!("templates/post.html"),
    starter_file!("templates/search.html"),
    starter_file!("templates/tag.html"),
    starter_file!("templates/tags.html"),
    starter_file!("theme.toml"),
];

/// The starter's own name and version lines in `theme.toml`, which `new`
/// rewrites; nothing else in the file changes.
const NAME_LINE: &str = "name = \"starter\"";
const VERSION_LINE: &str = "version = \"1.0.0\"";
/// The version of a new theme.
const NEW_VERSION: &str = "0.1.0";

/// The theme-name rule, as the error messages state it.
const NAME_RULE: &str = "a theme name is 1-40 lowercase letters, digits or '-'";

/// Why `new` wrote nothing (or, for `Io`, stopped part way).
#[derive(Debug, thiserror::Error)]
pub enum NewError {
    /// The target exists and holds something.
    #[error("{}: already exists and is not empty; choose a new folder", .0.display())]
    NotEmpty(PathBuf),
    /// The name (given, or taken from the folder) breaks the rule.
    #[error("{name:?} is not a valid theme name: {NAME_RULE}{hint}")]
    Name {
        name: String,
        /// `; pass --name <name>` when the name came from the folder.
        hint: &'static str,
    },
    /// `default` belongs to the built-in theme.
    #[error(
        "the name \"{BUILTIN_NAME}\" is reserved for the built-in theme; choose another with --name <name>"
    )]
    Reserved,
    /// A file or folder could not be read or written; the message names it.
    #[error("{0}")]
    Io(String),
}

impl NewError {
    /// Always `2`: every failure of `new` is a usage or I/O problem.
    pub fn exit_code(&self) -> u8 {
        2
    }
}

/// Write the starter theme into `dir` (created when missing; refused when
/// it holds anything) as the theme `name`, or the folder's own name when
/// `name` is `None`. In `theme.toml` only the name and the version
/// (`0.1.0`) change. Returns the theme's name.
pub fn new_theme(dir: &Path, name: Option<&str>) -> Result<String, NewError> {
    let name = choose_name(dir, name)?;
    prepare_dir(dir)?;
    for (path, bytes) in STARTER {
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|err| cannot_write(parent, &err))?;
        }
        let bytes = if *path == "theme.toml" {
            manifest(bytes, &name).into_bytes()
        } else {
            bytes.to_vec()
        };
        // `create_new`: never replace a file that appeared meanwhile.
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|err| cannot_write(&target, &err))?;
    }
    Ok(name)
}

/// The given name, else the folder's last segment; checked either way.
fn choose_name(dir: &Path, name: Option<&str>) -> Result<String, NewError> {
    let (name, hint) = match name {
        Some(name) => (name.to_string(), ""),
        None => (folder_name(dir), "; pass --name <name>"),
    };
    if name == BUILTIN_NAME {
        return Err(NewError::Reserved);
    }
    if !valid_name(&name) {
        return Err(NewError::Name { name, hint });
    }
    Ok(name)
}

/// The last segment of `dir`; for `.` or `..`, of the folder it resolves
/// to. Empty when there is none (the rule then refuses it).
fn folder_name(dir: &Path) -> String {
    let resolved;
    let dir = match dir.file_name() {
        Some(_) => dir,
        None => {
            resolved = fs::canonicalize(dir).unwrap_or_default();
            &resolved
        }
    };
    dir.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Create `dir`, or accept it when it is an empty folder.
fn prepare_dir(dir: &Path) -> Result<(), NewError> {
    match fs::symlink_metadata(dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(dir).map_err(|err| cannot_write(dir, &err))
        }
        Err(err) => Err(NewError::Io(format!(
            "cannot read {}: {err}",
            dir.display()
        ))),
        Ok(meta) if meta.file_type().is_symlink() => Err(NewError::Io(format!(
            "{}: is a symbolic link; choose a new folder",
            dir.display()
        ))),
        Ok(meta) if !meta.is_dir() => Err(NewError::Io(format!(
            "{}: exists and is not a folder; choose a new folder",
            dir.display()
        ))),
        Ok(_) => {
            let mut entries = fs::read_dir(dir)
                .map_err(|err| NewError::Io(format!("cannot read {}: {err}", dir.display())))?;
            match entries.next() {
                None => Ok(()),
                Some(_) => Err(NewError::NotEmpty(dir.to_path_buf())),
            }
        }
    }
}

/// The starter's `theme.toml` with `name` and the new version.
fn manifest(starter: &[u8], name: &str) -> String {
    let text = std::str::from_utf8(starter).expect("the starter's theme.toml is UTF-8");
    text.replacen(NAME_LINE, &format!("name = \"{name}\""), 1)
        .replacen(VERSION_LINE, &format!("version = \"{NEW_VERSION}\""), 1)
}

fn cannot_write(path: &Path, err: &std::io::Error) -> NewError {
    NewError::Io(format!("cannot write {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_holds_the_lines_new_rewrites_once() {
        let (_, bytes) = STARTER.iter().find(|(p, _)| *p == "theme.toml").unwrap();
        let text = std::str::from_utf8(bytes).unwrap();
        assert_eq!(text.matches(NAME_LINE).count(), 1);
        assert_eq!(text.matches(VERSION_LINE).count(), 1);
        let renamed = manifest(bytes, "paper");
        assert!(renamed.contains("name = \"paper\""));
        assert!(renamed.contains("version = \"0.1.0\""));
        assert!(!renamed.contains(NAME_LINE) && !renamed.contains(VERSION_LINE));
    }

    #[test]
    fn the_name_comes_from_the_last_segment() {
        assert_eq!(folder_name(Path::new("themes/my-blog")), "my-blog");
        assert_eq!(folder_name(Path::new("my-blog/")), "my-blog");
        assert_eq!(
            choose_name(Path::new("x/My Blog"), Some("ok")).unwrap(),
            "ok"
        );
        assert!(matches!(
            choose_name(Path::new("x/My Blog"), None),
            Err(NewError::Name { hint, .. }) if hint.contains("--name")
        ));
        assert!(matches!(
            choose_name(Path::new("x/ok"), Some("")),
            Err(NewError::Name { .. })
        ));
    }
}
