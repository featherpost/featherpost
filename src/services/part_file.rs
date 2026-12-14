//! A file written beside its final name and moved there only when whole.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// A sibling file that becomes `dst` only on [`Part::commit`]; dropped
/// otherwise, it is deleted, so a failure leaves nothing behind.
pub struct Part {
    path: PathBuf,
    done: bool,
}

impl Part {
    pub fn new(dst: &Path) -> Self {
        let mut name = dst.as_os_str().to_owned();
        name.push(".part");
        Self::at(PathBuf::from(name))
    }

    /// A part file at an exact path.
    pub fn at(path: PathBuf) -> Self {
        Self { path, done: false }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn create(&self) -> io::Result<File> {
        File::create(&self.path)
    }

    pub fn commit(mut self, dst: &Path) -> io::Result<()> {
        std::fs::rename(&self.path, dst)?;
        self.done = true;
        Ok(())
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.done {
            // Cleanup only: a file already gone, or one left behind, changes no result here.
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
