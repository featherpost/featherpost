//! The commands an operator runs on a finished deployment.

use std::path::{Path, PathBuf};

use crate::envfile::EnvFile;
use crate::error::{CtlError, Result};
use crate::runner::Runner;
use crate::types::DeployMode;
use crate::ui::Ui;

pub mod config;
pub mod init;
pub mod restore;
pub mod service;
pub mod status;

/// What every command needs: the deployment folder, the way to touch the outside world and the
/// output channel.
pub struct Ctx<'a> {
    pub dir: PathBuf,
    pub r: &'a dyn Runner,
    pub ui: &'a mut Ui,
    pub dry_run: bool,
}

/// The deployment's `.env`.
pub(crate) fn read_env(dir: &Path) -> Result<EnvFile> {
    let path = dir.join(".env");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| CtlError::Failed(format!("cannot read {}: {e}", path.display())))?;
    Ok(EnvFile::parse(&text))
}

/// The data folder: `.env`'s `DATA_PATH`, relative paths taken from the deployment folder.
pub(crate) fn data_path(env: &EnvFile, dir: &Path) -> PathBuf {
    let raw = env
        .get("DATA_PATH")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "/srv/featherpost/data".into());
    dir.join(raw)
}

/// The hosts the blog answers on.
pub(crate) fn hosts(env: &EnvFile, mode: DeployMode) -> Vec<String> {
    let keys: &[&str] = match mode {
        DeployMode::Single => &["PUBLIC_HOST"],
        DeployMode::Split => &["PUBLIC_HOST", "ADMIN_HOST", "PAGES_HOST"],
    };
    let mut out: Vec<String> = Vec::new();
    for key in keys {
        if let Some(h) = env.get(key).filter(|h| !h.is_empty())
            && !out.contains(&h)
        {
            out.push(h);
        }
    }
    out
}

/// `1.5 GiB`.
pub(crate) fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    format!("{v:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_bytes_picks_a_unit() {
        assert_eq!(human_bytes(12), "12 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024 / 2), "1.5 GiB");
    }

    #[test]
    fn hosts_follow_the_mode() {
        let env =
            EnvFile::parse("PUBLIC_HOST=a.example\nADMIN_HOST=b.example\nPAGES_HOST=a.example\n");
        assert_eq!(hosts(&env, DeployMode::Single), ["a.example"]);
        assert_eq!(hosts(&env, DeployMode::Split), ["a.example", "b.example"]);
    }
}

/// A deployment folder for the command tests.
#[cfg(test)]
pub(crate) mod testutil {
    use crate::state::{CtlFile, RunState};
    use crate::types::{Channel, DeployMode, Proxy};
    use std::path::PathBuf;

    pub fn deployment(keep: u32) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        CtlFile {
            proxy: Proxy::Caddy,
            mode: DeployMode::Split,
            channel: Channel::Stable,
            keep_snapshots: keep,
            init_step: None,
            answers: None,
            state: Some(RunState {
                version: "0.4.2".into(),
                previous_version: Some("0.4.1".into()),
                last_update_snapshot: None,
                image: None,
            }),
        }
        .save(&dir)
        .unwrap();
        std::fs::write(
            dir.join(".env"),
            format!(
                "PUBLIC_HOST=blog.example\nADMIN_HOST=admin.example\nPAGES_HOST=pages.example\n\
                 SESSION_SECRET=hunter2-very-secret\nDATA_PATH={}/data\n",
                dir.display()
            ),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("data")).unwrap();
        (tmp, dir)
    }
}
