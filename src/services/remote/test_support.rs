//! A [`Remote`] on the local disk for tests (unit tests and `tests/*.rs`
//! debug builds); not compiled into release builds.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::{BackupError, Remote, RemoteEntry};

/// Objects are files under `root`. Every call is recorded in `calls` as
/// `"<op> <name or prefix>"`; `fail_on` makes the next call whose record
/// starts with its text fail once with its error; `on_put` runs once, at
/// the next put, before anything is stored (to panic or to block there);
/// `got_to` records where each `get` wrote.
pub struct FsRemote {
    root: PathBuf,
    pub calls: Mutex<Vec<String>>,
    pub got_to: Mutex<Vec<PathBuf>>,
    pub fail_on: Mutex<Option<(String, BackupError)>>,
    pub on_put: Mutex<Option<PutHook>>,
}

/// See [`FsRemote::on_put`]; called with the object name.
pub type PutHook = Box<dyn FnOnce(&str) + Send>;

impl FsRemote {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            calls: Mutex::new(Vec::new()),
            got_to: Mutex::new(Vec::new()),
            fail_on: Mutex::new(None),
            on_put: Mutex::new(None),
        }
    }

    fn record(&self, call: String) -> Result<(), BackupError> {
        let mut fail_on = self.fail_on.lock().unwrap();
        let fails = fail_on
            .as_ref()
            .is_some_and(|(start, _)| call.starts_with(start.as_str()));
        self.calls.lock().unwrap().push(call);
        match fail_on.take_if(|_| fails) {
            Some((_, err)) => Err(err),
            None => Ok(()),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Remote for FsRemote {
    fn kind(&self) -> &'static str {
        "fs"
    }

    /// The folder: another `FsRemote` root is another place.
    fn place(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }

    fn put(
        &self,
        name: &str,
        file: &Path,
        size: u64,
        _sha256: &str,
    ) -> Result<Option<String>, BackupError> {
        // Taken out first: a hook that panics must not poison the lock.
        let hook = self.on_put.lock().unwrap().take();
        if let Some(hook) = hook {
            hook(name);
        }
        self.record(format!("put {name}"))?;
        if std::fs::metadata(file)?.len() != size {
            return Err(BackupError::Integrity(format!(
                "{name} changed size before upload"
            )));
        }
        let dst = self.path(name);
        std::fs::create_dir_all(dst.parent().unwrap())?;
        std::fs::copy(file, dst)?;
        Ok(None)
    }

    fn get(&self, name: &str, _id: Option<&str>, to: &Path) -> Result<(), BackupError> {
        self.record(format!("get {name}"))?;
        self.got_to.lock().unwrap().push(to.to_path_buf());
        match std::fs::copy(self.path(name), to) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(BackupError::PackMissing),
            Err(e) => Err(e.into()),
        }
    }

    fn get_hashed(&self, name: &str, _id: Option<&str>) -> Result<(u64, String), BackupError> {
        self.record(format!("hash {name}"))?;
        match crate::services::backup::crypt::sha256_file(&self.path(name)) {
            Ok(found) => Ok(found),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(BackupError::PackMissing),
            Err(e) => Err(e.into()),
        }
    }

    fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, BackupError> {
        self.record(format!("list {prefix}"))?;
        let mut out = Vec::new();
        walk(&self.root, &self.root, &mut out)?;
        out.retain(|e| e.name.starts_with(prefix));
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn delete(&self, name: &str, _id: Option<&str>) -> Result<(), BackupError> {
        self.record(format!("delete {name}"))?;
        match std::fs::remove_file(self.path(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<RemoteEntry>) -> Result<(), BackupError> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            walk(root, &path, out)?;
        } else {
            let rel = path.strip_prefix(root).unwrap();
            let name = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            out.push(RemoteEntry {
                name,
                size: entry.metadata()?.len(),
                id: None,
            });
        }
    }
    Ok(())
}
