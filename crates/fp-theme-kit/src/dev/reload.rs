//! Loading the theme folder and loading it again when it changes: the
//! fingerprint of the folder, the check (the same as `fpost-theme check`),
//! and the problem a refused theme or a failed render shows.

use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use bytes::Bytes;
use fp_theme::folder::fingerprint;
use fp_theme::report::{Finding, Input, Report, Stats, check_path};
use fp_theme::{Theme, ThemeLoadError};

use super::kit::Settings;
use super::pages::{self, Problem};
use super::server::Shared;

/// A theme that loaded, with its files (for source excerpts of render
/// errors) and what the walk skipped.
pub(super) struct Loaded {
    pub(super) theme: Theme,
    pub(super) files: Vec<(String, Bytes)>,
    pub(super) skipped: Vec<String>,
}

pub(super) type Fingerprint = Result<Vec<(String, u64, SystemTime)>, String>;
pub(super) type Loading = Result<Arc<Loaded>, Arc<Report>>;

pub(super) fn take_fingerprint(dir: &FsPath) -> Fingerprint {
    fingerprint(dir).map_err(|err| err.to_string())
}

/// Check the folder as `fpost-theme check` does; a theme that passes is loaded.
pub(super) fn load(dir: &FsPath) -> Loading {
    let label = dir.display().to_string();
    match check_path(&Input::Folder(dir.to_path_buf()), &label) {
        Ok(mut report) => match report.checked.take() {
            Some(checked) if report.error.is_none() => Ok(Arc::new(Loaded {
                theme: checked.theme,
                files: checked.files,
                skipped: std::mem::take(&mut report.skipped),
            })),
            _ => {
                report.zip = None;
                Err(Arc::new(report))
            }
        },
        Err(err) => Err(Arc::new(unreadable(label, err.to_string()))),
    }
}

/// A report for a folder that cannot be read.
fn unreadable(label: String, message: String) -> Report {
    Report {
        input: label,
        kind: "folder",
        theme: None,
        stats: Stats::default(),
        error: Some(Finding {
            code: "unreadable",
            path: None,
            line: None,
            message,
            sample: None,
            excerpt: None,
        }),
        warnings: Vec::new(),
        skipped: Vec::new(),
        checked: None,
        zip: None,
    }
}

pub(super) fn report_problem(report: &Report) -> Problem {
    let finding = report.error.as_ref();
    Problem {
        location: pages::location(
            finding.and_then(|f| f.path.as_deref()),
            finding.and_then(|f| f.line),
        ),
        message: finding.map_or_else(
            || "the theme was refused".to_string(),
            |f| f.message.clone(),
        ),
        sample: finding.and_then(|f| f.sample.clone()),
        settings: None,
        line: finding.and_then(|f| f.line),
        excerpt: finding.and_then(|f| f.excerpt.clone()).unwrap_or_default(),
        skipped: report.skipped.clone(),
    }
}

pub(super) fn render_problem(err: &ThemeLoadError, loaded: &Loaded, settings: String) -> Problem {
    let excerpt = match (&err.path, err.line) {
        (Some(path), Some(line)) => loaded
            .files
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, bytes)| pages::excerpt(bytes, line))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    Problem {
        location: pages::location(err.path.as_deref(), err.line),
        message: err.message.clone(),
        sample: err.sample.clone(),
        settings: Some(settings),
        line: err.line,
        excerpt,
        skipped: loaded.skipped.clone(),
    }
}

impl Shared {
    /// The theme and settings to answer with, after looking at the folder
    /// again when the last look is older than the poll interval.
    pub(super) async fn current(&self) -> (Loading, Settings) {
        let mut dev = self.dev.lock().await;
        if dev.last_look.elapsed() >= self.poll {
            let dir = Arc::clone(&self.dir);
            let print = tokio::task::spawn_blocking(move || take_fingerprint(&dir))
                .await
                .unwrap_or_else(|err| Err(err.to_string()));
            dev.last_look = Instant::now();
            if print != dev.fingerprint {
                dev.fingerprint = print;
                let dir = Arc::clone(&self.dir);
                let started = Instant::now();
                let loaded = tokio::task::spawn_blocking(move || load(&dir))
                    .await
                    .unwrap_or_else(|err| {
                        Err(Arc::new(unreadable(
                            self.dir.display().to_string(),
                            err.to_string(),
                        )))
                    });
                match &loaded {
                    Ok(new) => {
                        dev.terminal.say(
                            format!(
                                "reloaded {} {} ({} ms)",
                                new.theme.name(),
                                new.theme.version(),
                                started.elapsed().as_millis()
                            ),
                            true,
                        );
                        // Options the theme no longer declares are dropped.
                        dev.settings.options = new.theme.resolve_options(&dev.settings.options);
                    }
                    Err(report) => {
                        dev.terminal.say(report_problem(report).one_line(), true);
                    }
                }
                dev.loaded = loaded;
            }
        }
        (dev.loaded.clone(), dev.settings.clone())
    }
}
