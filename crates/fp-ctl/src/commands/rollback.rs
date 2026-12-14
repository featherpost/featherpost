//! `rollback`: go back to the version and data of the snapshot the last update made.

use std::path::Path;

use super::restore::pretty_time;
use super::{Ctx, data_path, read_env};
use crate::docker::{APP, Compose};
use crate::error::{CtlError, Result};
use crate::snapshot;
use crate::state;
use crate::ui::Ui;

/// The image the Compose files use when `FEATHERPOST_IMAGE` is not set.
pub(crate) const OFFICIAL_IMAGE: &str = "ghcr.io/featherpost/featherpost";

/// A question to the operator; injected so tests can read and answer it.
type Confirm<'c> = dyn FnMut(&mut Ui, &str) -> Result<bool> + 'c;

pub fn run(ctx: &mut Ctx) -> Result<()> {
    restore_last(ctx, false)
}

/// Put back the snapshot of the last update. `auto` is the rollback inside `update`: it asks
/// nothing (the snapshot is seconds old).
pub fn restore_last(ctx: &mut Ctx, auto: bool) -> Result<()> {
    restore_last_with(ctx, auto, &mut |ui, q| ui.confirm(q, false))
}

/// `FEATHERPOST_IMAGE` of a `.env`, when it names an image other than the official one.
pub(crate) fn custom_image(dir: &Path) -> Option<String> {
    read_env(dir)
        .ok()?
        .get("FEATHERPOST_IMAGE")
        .filter(|i| !i.is_empty() && i != OFFICIAL_IMAGE)
}

/// `2026-12-14 10:00:00 UTC` from `20261214-100000-update`.
fn taken_at(name: &str) -> String {
    let pretty = pretty_time(name);
    match pretty.split_once(" (") {
        Some((time, _)) => time.to_string(),
        None => pretty,
    }
}

fn restore_last_with(ctx: &mut Ctx, auto: bool, confirm: &mut Confirm) -> Result<()> {
    let mut file = state::require(&ctx.dir)?;
    let mut st = file
        .state
        .clone()
        .unwrap_or_else(|| unreachable!("require checks it"));
    let (Some(prev), Some(name)) = (st.previous_version.clone(), st.last_update_snapshot.clone())
    else {
        return Err(CtlError::Usage(
            "nothing to roll back to: no update by fpostctl has left a version and a snapshot \
             to go back to (`fpostctl restore` puts back any snapshot)"
                .into(),
        ));
    };
    let snap = snapshot::list(&ctx.dir)?
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| {
            CtlError::Failed(format!(
                "the snapshot of the last update, {name}, is not in {}; nothing was changed",
                ctx.dir.join("snapshots").display()
            ))
        })?;
    let data = data_path(&read_env(&ctx.dir)?, &ctx.dir);
    let c = Compose::new(ctx.r, &ctx.dir);
    let recreate = c.cmd(&["up", "--no-start", APP]);

    if !auto {
        if ctx.dry_run {
            ctx.ui.info("dry run: nothing is changed. Would run:");
            for l in [
                format!("put back the configuration saved in snapshot {name}"),
                recreate.line(),
                c.cmd(&["stop", APP]).line(),
                format!(
                    "move {} aside into snapshots/ and unpack snapshot {name}",
                    data.display()
                ),
                c.cmd(&["start", APP]).line(),
                format!("wait until {APP} is healthy"),
                c.cmd(&["up", "-d"]).line(),
            ] {
                ctx.ui.info(&format!("  {l}"));
            }
            return Ok(());
        }
        let question = format!(
            "Roll back from {} to {prev}? Everything written since {} (posts, images, settings) will be lost.",
            st.version,
            taken_at(&name)
        );
        if !confirm(ctx.ui, &question)? {
            ctx.ui.info("Nothing rolled back.");
            return Ok(());
        }
    }

    // The container must not run the newer image on the restored data: bring back the saved
    // configuration and recreate the app's container from it, stopped, before the restore
    // starts it.
    let step = ctx
        .ui
        .step_start(&format!("Recreating the app container for {prev}"));
    let recreated = snapshot::put_back_config(&snap.path.join("config"), &ctx.dir, Path::new(""))
        .and_then(|()| {
            let out = ctx.r.run(&recreate)?;
            if out.code == 0 {
                Ok(())
            } else {
                Err(CtlError::Failed(format!(
                    "docker compose up --no-start failed (exit {}): {}",
                    out.code,
                    out.stderr.trim()
                )))
            }
        });
    if let Err(err) = recreated {
        ctx.ui.step_fail(step, "");
        return Err(CtlError::Failed(format!(
            "rollback failed while recreating the app container: {err}. The data was not \
             touched; the configuration of {prev} is back in {}; the app may be stopped. \
             The snapshot is in {}.",
            ctx.dir.display(),
            snap.path.display()
        )));
    }
    ctx.ui.step_ok(step, "");

    snapshot::restore(&c, &ctx.dir, &data, &snap, ctx.ui)?;

    // Bring the other services (the proxy) in line with the restored configuration.
    if let Err(err) = c.up() {
        ctx.ui.warn(&format!(
            "the app runs {prev}, but `docker compose up -d` failed: {err}"
        ));
    }
    st.version = prev.clone();
    st.previous_version = None;
    st.image = custom_image(&ctx.dir);
    file.state = Some(st);
    file.save(&ctx.dir)?;
    ctx.ui
        .outro_ok(&format!("Rolled back to {prev} (snapshot {name})"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::testutil::{Rig, deployment};
    use crate::runner::Out;
    use crate::state::CtlFile;
    use crate::ui::Mode;
    use std::path::Path;

    const NAME: &str = "20261214-100000-update";
    const HEALTHY: &str =
        "{\"Service\":\"featherpost\",\"State\":\"running\",\"Health\":\"healthy\"}\n";
    /// Odd bytes on purpose: CRLF, trailing spaces, no final newline.
    const SAVED_ENV: &[u8] = b"PUBLIC_HOST=blog.example\r\nSESSION_SECRET=old  \n# end";
    const SAVED_COMPOSE: &[u8] = b"services:\n  featherpost:\n    image: old\n";

    fn ok(stdout: &str) -> Out {
        Out {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn set_state(dir: &Path, version: &str, prev: Option<&str>, snap: Option<&str>) {
        let mut file = CtlFile::load(dir).unwrap().unwrap();
        let st = file.state.as_mut().unwrap();
        st.version = version.into();
        st.previous_version = prev.map(str::to_string);
        st.last_update_snapshot = snap.map(str::to_string);
        file.save(dir).unwrap();
    }

    fn make_snapshot(dir: &Path) {
        let p = dir.join("snapshots").join(NAME);
        std::fs::create_dir_all(p.join("config")).unwrap();
        std::fs::write(p.join("files.tar.gz"), "x").unwrap();
        std::fs::write(p.join("db.tar.gz"), "x").unwrap();
        std::fs::write(p.join("config/.env"), SAVED_ENV).unwrap();
        std::fs::write(p.join("config/docker-compose.yml"), SAVED_COMPOSE).unwrap();
    }

    fn rig(dir: &Path) -> Rig {
        let rig = Rig::new(dir);
        rig.on(" ps --all --format json featherpost", ok(HEALTHY));
        rig.fake.on("docker", ok(""));
        rig
    }

    fn go(dir: &Path, r: &Rig, ui: &mut Ui, auto: bool, confirm: &mut Confirm) -> Result<()> {
        let mut ctx = Ctx {
            dir: dir.to_path_buf(),
            r,
            ui,
            dry_run: false,
        };
        restore_last_with(&mut ctx, auto, confirm)
    }

    fn never(_: &mut Ui, q: &str) -> Result<bool> {
        panic!("asked `{q}`")
    }

    #[test]
    fn rollback_without_previous_is_usage() {
        // The test deployment has a previous version but no update snapshot.
        let (_t, dir) = deployment(5);
        for (prev, snap) in [(Some("0.4.1"), None), (None, Some(NAME)), (None, None)] {
            set_state(&dir, "0.4.2", prev, snap);
            make_snapshot(&dir);
            let r = rig(&dir);
            let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
            let err = go(&dir, &r, &mut ui, false, &mut never).unwrap_err();
            assert!(matches!(err, CtlError::Usage(_)), "{err}");
            assert!(err.to_string().contains("nothing to roll back"), "{err}");
            assert!(r.events().is_empty(), "{:?}", r.events());
        }
    }

    #[test]
    fn missing_snapshot_fails_and_changes_nothing() {
        let (_t, dir) = deployment(5);
        set_state(&dir, "0.4.3", Some("0.4.2"), Some(NAME));
        let r = rig(&dir);
        let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
        let err = go(&dir, &r, &mut ui, false, &mut never).unwrap_err();
        assert!(matches!(err, CtlError::Failed(_)), "{err}");
        assert!(err.to_string().contains(NAME), "{err}");
        assert!(r.events().is_empty(), "{:?}", r.events());
    }

    #[test]
    fn rollback_restores_config_byte_for_byte() {
        let (_t, dir) = deployment(5);
        set_state(&dir, "0.4.3", Some("0.4.2"), Some(NAME));
        make_snapshot(&dir);
        std::fs::write(dir.join("docker-compose.yml"), "services: {new: 1}\n").unwrap();

        // Declined: nothing runs.
        let r = rig(&dir);
        let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
        go(&dir, &r, &mut ui, false, &mut |_, _| Ok(false)).unwrap();
        assert!(r.events().is_empty(), "{:?}", r.events());

        let r = rig(&dir);
        let (mut ui, cap) = Ui::capture(Mode::Plain, true);
        let mut question = String::new();
        go(&dir, &r, &mut ui, false, &mut |_, q| {
            question = q.to_string();
            Ok(true)
        })
        .unwrap();
        assert!(
            question.contains(
                "Everything written since 2026-12-14 10:00:00 UTC (posts, images, settings) will be lost."
            ),
            "{question}"
        );
        assert_eq!(std::fs::read(dir.join(".env")).unwrap(), SAVED_ENV);
        assert_eq!(
            std::fs::read(dir.join("docker-compose.yml")).unwrap(),
            SAVED_COMPOSE
        );
        let labels = r.labels();
        assert_eq!(
            labels,
            [
                "write",
                "recreate",
                "stop",
                "move aside",
                "unpack",
                "start",
                "health",
                "up"
            ],
            "{labels:?}"
        );
        let st = CtlFile::load(&dir).unwrap().unwrap().state.unwrap();
        assert_eq!(st.version, "0.4.2");
        assert_eq!(st.previous_version, None);
        assert!(cap.out().contains("Rolled back to 0.4.2"), "{}", cap.out());

        // Nothing left to roll back to.
        let r = rig(&dir);
        let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
        let err = go(&dir, &r, &mut ui, false, &mut never).unwrap_err();
        assert!(matches!(err, CtlError::Usage(_)), "{err}");
    }

    #[test]
    fn automatic_rollback_asks_nothing() {
        let (_t, dir) = deployment(5);
        set_state(&dir, "0.4.3", Some("0.4.2"), Some(NAME));
        make_snapshot(&dir);
        let r = rig(&dir);
        let (mut ui, _cap) = Ui::capture(Mode::Plain, false);
        go(&dir, &r, &mut ui, true, &mut never).unwrap();
        assert_eq!(std::fs::read(dir.join(".env")).unwrap(), SAVED_ENV);
    }

    #[test]
    fn dry_run_changes_nothing() {
        let (_t, dir) = deployment(5);
        set_state(&dir, "0.4.3", Some("0.4.2"), Some(NAME));
        make_snapshot(&dir);
        let before = std::fs::read(dir.join(".env")).unwrap();
        let r = rig(&dir);
        let (mut ui, cap) = Ui::capture(Mode::Plain, true);
        let mut ctx = Ctx {
            dir: dir.clone(),
            r: &r,
            ui: &mut ui,
            dry_run: true,
        };
        restore_last_with(&mut ctx, false, &mut never).unwrap();
        assert!(r.events().is_empty(), "{:?}", r.events());
        assert_eq!(std::fs::read(dir.join(".env")).unwrap(), before);
        assert!(cap.out().contains("dry run"), "{}", cap.out());
        assert!(cap.out().contains(NAME), "{}", cap.out());
    }
}
