//! Where things live in the data folder.

use std::path::PathBuf;

use super::Config;

impl Config {
    /// Where uploaded themes are installed: `DATA_DIR/themes`, one folder
    /// per name, one sub-folder per version.
    pub fn themes_dir(&self) -> PathBuf {
        self.data_dir.join("themes")
    }

    /// Where the files of HTML posts live: `DATA_DIR/pages`, one folder per
    /// post, one sub-folder per version (`<post_id>/v<n>/`).
    pub fn pages_dir(&self) -> PathBuf {
        self.data_dir.join("pages")
    }

    /// Where uploaded images live: `DATA_DIR/media`.
    pub fn media_dir(&self) -> PathBuf {
        self.data_dir.join("media")
    }

    /// Working space of uploads in progress: `DATA_DIR/tmp`.
    pub fn tmp_dir(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }

    /// Secrets kept on disk (the Drive token): `DATA_DIR/secrets`.
    pub fn secrets_dir(&self) -> PathBuf {
        self.data_dir.join("secrets")
    }

    /// Working space of backup runs: `DATA_DIR/tmp/backup`.
    pub fn backup_tmp_dir(&self) -> PathBuf {
        self.tmp_dir().join("backup")
    }

    /// Working space of an export (a full copy for download):
    /// `DATA_DIR/tmp/export`.
    pub fn export_tmp_dir(&self) -> PathBuf {
        self.tmp_dir().join("export")
    }

    /// Uploads streamed to disk before they are unpacked (HTML posts);
    /// emptied at start-up.
    pub fn upload_tmp_dir(&self) -> PathBuf {
        self.tmp_dir().join("upload")
    }
}
