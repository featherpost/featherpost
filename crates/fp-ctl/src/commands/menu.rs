//! The menu: `fpostctl` with no command on a terminal.

use semver::Version;

use super::{Ctx, human_bytes, init, restore, rollback, service, status, update};
use crate::docker::{APP, Compose};
use crate::error::{CtlError, Result};
use crate::release;
use crate::snapshot;
use crate::state::{CtlFile, RunState};

/// What the operator can pick.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Init,
    Update,
    Status,
    Logs,
    Snapshot,
    Restore,
    Rollback,
    Restart,
    Quit,
}

/// The items for a running deployment: "Update" only with a newer version (`newer`), "Roll
/// back" only with a previous version.
pub fn items(state: &RunState, newer: Option<&str>) -> Vec<(Action, String)> {
    let mut out = Vec::new();
    if let Some(v) = newer {
        out.push((Action::Update, format!("Update to {v}")));
    }
    out.push((Action::Status, "Status".into()));
    out.push((Action::Logs, "Logs".into()));
    out.push((Action::Snapshot, "Snapshot now".into()));
    out.push((Action::Restore, "Restore\u{2026}".into()));
    if let Some(prev) = &state.previous_version {
        out.push((Action::Rollback, format!("Roll back to {prev}")));
    }
    out.push((Action::Restart, "Restart".into()));
    out.push((Action::Quit, "Quit".into()));
    out
}

/// The items when there is no deployment yet.
pub fn items_without_deployment() -> Vec<(Action, String)> {
    vec![
        (Action::Init, "Set up a new deployment (init)".into()),
        (Action::Quit, "Quit".into()),
    ]
}

/// Print the header; the value is the newer version, when there is one. Nothing slow runs
/// here (no size probes) and a GitHub failure only leaves the update line out.
fn header(ctx: &mut Ctx, file: &CtlFile, st: &RunState) -> Option<String> {
    let health = Compose::new(ctx.r, &ctx.dir)
        .health(APP)
        .map(status::health_word)
        .unwrap_or("unavailable");
    let newest = snapshot::list(&ctx.dir)
        .ok()
        .and_then(|l| l.into_iter().next());
    let newer = release::list(ctx.r).ok().and_then(|rels| {
        let current = Version::parse(st.version.trim_start_matches('v')).ok()?;
        release::newer_than(&rels, &current, file.channel)
            .first()
            .map(|r| r.version.to_string())
    });
    let ui = &mut *ctx.ui;
    ui.intro("Featherpost");
    ui.info(&format!("Version: {}", st.version));
    if let Some(w) = status::unfinished(st) {
        ui.warn(&w);
    }
    ui.info(&format!("Container: {health}"));
    match &newest {
        Some(s) => ui.info(&format!(
            "Last snapshot: {} ({})",
            s.name,
            human_bytes(s.bytes)
        )),
        None => ui.info("Last snapshot: none"),
    }
    if let Some(v) = &newer {
        ui.info(&format!("Update: {v} is available"));
    }
    newer
}

pub fn run(ctx: &mut Ctx) -> Result<()> {
    if !ctx.ui.can_prompt() {
        return Err(CtlError::Usage("the menu needs a terminal".into()));
    }
    let loaded = CtlFile::load(&ctx.dir)?;
    let action = match loaded
        .as_ref()
        .and_then(|f| f.state.as_ref().map(|s| (f, s)))
    {
        Some((file, st)) => {
            let newer = header(ctx, file, st);
            ctx.ui
                .select("What do you want to do?", &items(st, newer.as_deref()))?
        }
        None => {
            ctx.ui.intro("Featherpost");
            ctx.ui
                .info(&format!("No finished deployment in {}", ctx.dir.display()));
            ctx.ui
                .select("What do you want to do?", &items_without_deployment())?
        }
    };
    match action {
        Action::Init => init::run(ctx, false),
        Action::Update => update::run(ctx, false, None, None, None).map(drop),
        Action::Status => status::run(ctx),
        Action::Logs => service::logs(ctx, false, false, None, false),
        Action::Snapshot => service::snapshot(ctx),
        Action::Restore => restore::run(ctx, None, None, None),
        Action::Rollback => rollback::run(ctx),
        Action::Restart => service::restart(ctx),
        Action::Quit => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::fake::FakeRunner;
    use crate::ui::{Mode, Ui};

    fn state(prev: Option<&str>) -> RunState {
        RunState {
            version: "0.4.1".into(),
            previous_version: prev.map(str::to_string),
            last_update_snapshot: None,
            image: None,
            pending_version: None,
        }
    }

    fn actions(v: &[(Action, String)]) -> Vec<Action> {
        v.iter().map(|(a, _)| *a).collect()
    }

    #[test]
    fn menu_hides_rollback_without_previous_version() {
        let none = items(&state(None), None);
        assert_eq!(
            actions(&none),
            [
                Action::Status,
                Action::Logs,
                Action::Snapshot,
                Action::Restore,
                Action::Restart,
                Action::Quit
            ]
        );
        let all = items(&state(Some("0.4.0")), Some("0.4.3"));
        assert_eq!(all[0], (Action::Update, "Update to 0.4.3".to_string()));
        assert!(all.contains(&(Action::Rollback, "Roll back to 0.4.0".to_string())));
        assert_eq!(all.last().unwrap().0, Action::Quit);
    }

    #[test]
    fn menu_without_deployment_offers_init_and_quit() {
        let v = items_without_deployment();
        assert_eq!(actions(&v), [Action::Init, Action::Quit]);
        assert_eq!(v[0].1, "Set up a new deployment (init)");
    }

    #[test]
    fn header_survives_github_failure_and_skips_size_probes() {
        let dir = tempfile::tempdir().unwrap();
        let r = FakeRunner::new();
        let (mut ui, cap) = Ui::capture(Mode::Pretty, false);
        let mut ctx = Ctx {
            dir: dir.path().to_path_buf(),
            r: &r,
            ui: &mut ui,
            dry_run: false,
        };
        let file = CtlFile {
            proxy: crate::types::Proxy::Caddy,
            mode: crate::types::DeployMode::Single,
            channel: crate::types::Channel::Stable,
            keep_snapshots: 5,
            init_step: None,
            answers: None,
            state: None,
        };
        let mut st = state(None);
        st.pending_version = Some("0.4.3".into());
        assert_eq!(header(&mut ctx, &file, &st), None);
        let text = cap.out();
        assert!(text.contains("Version: 0.4.1"), "{text}");
        assert!(text.contains("did not finish"), "{text}");
        assert!(text.contains("Last snapshot: none"), "{text}");
        assert!(!text.contains("Update:"), "{text}");
        assert!(
            r.calls().iter().all(|c| !c.contains("du ")),
            "{:?}",
            r.calls()
        );
    }
}
