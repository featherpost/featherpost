//! Snapshots of a blog's data and configuration under `<dir>/snapshots/<stamp>-<reason>/`.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::docker::{APP, Compose};
use crate::envfile;
use crate::error::{CtlError, Result};
use crate::runner::{Cmd, Runner};
use crate::state::CtlFile;
use crate::types::Proxy;
use crate::ui::Ui;

/// The throw-away container that reads and writes the data folder (owned by uid 65532).
pub const HELPER_IMAGE: &str = "alpine:3";

/// Copied while the app runs.
const FILES: &[&str] = &["media", "pages", "themes"];
/// Copied while the app is stopped.
const DB: &[&str] = &[
    "featherpost.db",
    "featherpost.db-wal",
    "featherpost.db-shm",
    "secrets",
];
const ARCHIVES: [&str; 2] = ["files.tar.gz", "db.tar.gz"];
/// Moves every entry of `$1` (dot files too) into `$2`.
const MOVE_SCRIPT: &str = "set -e; for f in \"$1\"/* \"$1\"/.[!.]* \"$1\"/..?*; do \
     if [ -e \"$f\" ] || [ -L \"$f\" ]; then mv \"$f\" \"$2\"/; fi; done";

/// One snapshot folder.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Snapshot {
    /// `<yyyymmdd-hhmmss>-<reason>`.
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub reason: String,
}

fn stamp(r: &dyn Runner) -> String {
    r.now().strftime("%Y%m%d-%H%M%S").to_string()
}

/// The reason of a folder named `<yyyymmdd-hhmmss>-<reason>`.
fn reason_of(name: &str) -> Option<&str> {
    let (head, reason) = (name.get(..16)?, name.get(16..)?);
    let b = head.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    (digits(0..8) && b[8] == b'-' && digits(9..15) && b[15] == b'-' && !reason.is_empty())
        .then_some(reason)
}

/// `host:container[:ro]` for `docker run -v`.
fn mount(host: &Path, at: &str, read_only: bool) -> Result<String> {
    let h = host.display().to_string();
    if h.contains(':') {
        return Err(CtlError::Usage(format!(
            "{h} cannot be mounted into a container: the path contains ':'"
        )));
    }
    Ok(format!("{h}:{at}{}", if read_only { ":ro" } else { "" }))
}

/// `docker run --rm -v … <helper> <command…>`; a non-zero exit fails with what it printed.
fn helper(r: &dyn Runner, mounts: &[String], command: &[&str], what: &str) -> Result<String> {
    let mut args = vec!["run".to_string(), "--rm".to_string()];
    for m in mounts {
        args.push("-v".into());
        args.push(m.clone());
    }
    args.push(HELPER_IMAGE.into());
    args.extend(command.iter().map(|a| a.to_string()));
    let out = r.run(&Cmd {
        program: "docker".into(),
        args,
    })?;
    if out.code != 0 {
        return Err(CtlError::Failed(format!(
            "{what} failed (exit {}): {}",
            out.code,
            out.stderr.trim()
        )));
    }
    Ok(out.stdout)
}

/// Shell that sets `$@` to the members present in the current folder.
fn present(members: &[&str]) -> String {
    format!(
        "set --; for f in {}; do if [ -e \"$f\" ]; then set -- \"$@\" \"$f\"; fi; done",
        members.join(" ")
    )
}

/// Archive the members present in `/data` to `/out/<archive>`, owned like `/out`. With no
/// member, write an empty archive (two zero blocks) by hand: busybox tar refuses to.
fn tar_script(archive: &str, members: &[&str]) -> String {
    format!(
        "set -e; cd /data; {}; if [ $# -eq 0 ]; then head -c 1024 /dev/zero | gzip -c > /out/{archive}; \
         else tar -czf /out/{archive} \"$@\"; fi; chown \"$(stat -c %u:%g /out)\" /out/{archive}",
        present(members)
    )
}

/// Total size of the files under `path` (what cannot be read counts as nothing).
fn size_of(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(path)
        .map(|it| it.flatten().map(|e| size_of(&e.path())).sum())
        .unwrap_or(0)
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
    } else {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(src, dst)?;
    }
    Ok(())
}

/// A relative path inside the deployment folder, or `None` (absolute, or leaving it).
fn inside(raw: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in Path::new(raw).components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// What phase 3 copies: `.env`, `docker-compose.yml`, the Caddyfile in use and `caddy.d/`.
fn config_files(dir: &Path, ui: &mut Ui) -> Vec<PathBuf> {
    let mut files = vec![PathBuf::from(".env"), PathBuf::from("docker-compose.yml")];
    let proxy = CtlFile::load(dir).ok().flatten().map(|f| f.proxy);
    if proxy != Some(Proxy::None) {
        let env = fs::read_to_string(dir.join(".env")).unwrap_or_default();
        let raw = envfile::EnvFile::parse(&env)
            .get("CADDYFILE")
            .unwrap_or_else(|| "./Caddyfile.split".into());
        match inside(&raw) {
            Some(p) => files.push(p),
            None => ui.warn(&format!(
                "CADDYFILE={raw} is outside the deployment folder; it is not in the snapshot"
            )),
        }
    }
    files.push(PathBuf::from("caddy.d"));
    files.retain(|f| dir.join(f).exists());
    files
}

/// Take a snapshot in three phases: the files while the app runs, the database with the app
/// stopped (it starts again whatever happens), then the configuration.
pub fn create(
    c: &Compose,
    dir: &Path,
    data_path: &Path,
    reason: &str,
    ui: &mut Ui,
) -> Result<Snapshot> {
    let plain = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.');
    if reason.is_empty() || reason.starts_with('.') || !reason.chars().all(plain) {
        return Err(CtlError::Usage(format!(
            "snapshot reason `{reason}`: use letters, digits, '-', '_' and '.'"
        )));
    }
    let dir = std::path::absolute(dir)?;
    let data = std::path::absolute(data_path)?;
    let name = format!("{}-{reason}", stamp(c.r));
    let root = dir.join("snapshots");
    fs::create_dir_all(&root)?;
    let path = root.join(&name);
    match fs::create_dir(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(CtlError::Failed(format!("snapshot {name} already exists")));
        }
        other => other?,
    }
    if let Err(err) = phases(c, &dir, &data, &path, ui) {
        // The folder is new and ours: a half-made snapshot must not be restored later.
        if let Err(rm) = fs::remove_dir_all(&path) {
            ui.warn(&format!(
                "could not remove the incomplete snapshot {}: {rm}",
                path.display()
            ));
        }
        return Err(err);
    }
    Ok(Snapshot {
        bytes: size_of(&path),
        name,
        path,
        reason: reason.to_string(),
    })
}

fn phases(c: &Compose, dir: &Path, data: &Path, path: &Path, ui: &mut Ui) -> Result<()> {
    let mounts = [mount(data, "/data", true)?, mount(path, "/out", false)?];

    let step = ui.step_start("Copying media, pages and themes");
    let script = tar_script(ARCHIVES[0], FILES);
    if let Err(err) = helper(c.r, &mounts, &["sh", "-c", &script], "copying the files") {
        ui.step_fail(step, "");
        return Err(err);
    }
    ui.step_ok(step, "");

    let step = ui.step_start("Copying the database (app stopped)");
    if let Err(err) = c.stop(APP) {
        let _ = c.start(APP);
        ui.step_fail(step, "");
        return Err(err);
    }
    let script = tar_script(ARCHIVES[1], DB);
    let archived = helper(c.r, &mounts, &["sh", "-c", &script], "copying the database");
    // The app starts again whatever happened to the archive.
    let started = c.start(APP);
    let failure = match (archived, started) {
        (Ok(_), Ok(())) => None,
        (Err(a), Ok(())) => Some(a),
        (Ok(_), Err(s)) => Some(CtlError::Failed(format!(
            "the database was copied but the app did not start again: {s}"
        ))),
        (Err(a), Err(s)) => Some(CtlError::Failed(format!(
            "{a}; the app did not start again either: {s}"
        ))),
    };
    if let Some(err) = failure {
        ui.step_fail(step, "");
        return Err(err);
    }
    ui.step_ok(step, "");

    let step = ui.step_start("Copying the configuration");
    let cfg = path.join("config");
    let copied = config_files(dir, ui)
        .iter()
        .try_for_each(|f| copy_tree(&dir.join(f), &cfg.join(f)));
    if let Err(err) = copied {
        ui.step_fail(step, "");
        return Err(err);
    }
    ui.step_ok(step, "");
    Ok(())
}

/// The snapshots, newest first. Only folders named `<yyyymmdd-hhmmss>-<reason>` count.
pub fn list(dir: &Path) -> Result<Vec<Snapshot>> {
    let entries = match fs::read_dir(dir.join("snapshots")) {
        Ok(it) => it,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for e in entries {
        let e = e?;
        if !e.file_type()?.is_dir() {
            continue;
        }
        let Some(name) = e.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if let Some(reason) = reason_of(&name) {
            out.push(Snapshot {
                reason: reason.to_string(),
                bytes: size_of(&e.path()),
                path: e.path(),
                name,
            });
        }
    }
    out.sort_by(|a, b| b.name.cmp(&a.name));
    Ok(out)
}

/// Remove all but the `keep` newest snapshots; `protect` is never removed (and does not count
/// toward `keep`). Returns the names removed, newest first.
pub fn prune(dir: &Path, keep: u32, protect: &str) -> Result<Vec<String>> {
    let mut kept = 0;
    let mut removed = Vec::new();
    for s in list(dir)? {
        if s.name == protect {
            continue;
        }
        if kept < keep {
            kept += 1;
            continue;
        }
        fs::remove_dir_all(&s.path).map_err(|e| {
            CtlError::Failed(format!("cannot remove snapshot {}: {e}", s.path.display()))
        })?;
        removed.push(s.name);
    }
    Ok(removed)
}

/// Put a snapshot back: stop the app, move the current data aside into
/// `snapshots/<stamp>-before-rollback/data/`, unpack, copy the configuration back byte for
/// byte, start and wait for health. Once the data is moved nothing is ever deleted: a failure
/// names both folders.
pub fn restore(
    c: &Compose,
    dir: &Path,
    data_path: &Path,
    snap: &Snapshot,
    ui: &mut Ui,
) -> Result<()> {
    for a in ARCHIVES {
        if !snap.path.join(a).is_file() {
            return Err(CtlError::Failed(format!(
                "snapshot {} is incomplete: {a} is missing",
                snap.name
            )));
        }
    }
    let dir = std::path::absolute(dir)?;
    let data = std::path::absolute(data_path)?;
    let snap_path = std::path::absolute(&snap.path)?;
    let aside_rel = PathBuf::from("snapshots").join(format!("{}-before-rollback", stamp(c.r)));
    let aside_root = dir.join(&aside_rel);
    let aside = aside_root.join("data");
    fs::create_dir_all(dir.join("snapshots"))?;
    fs::create_dir(&aside_root)
        .map_err(|e| CtlError::Failed(format!("cannot create {}: {e}", aside_root.display())))?;
    fs::create_dir(&aside)?;

    let step = ui.step_start("Stopping the app");
    if let Err(err) = c.stop(APP) {
        ui.step_fail(step, "");
        let _ = c.start(APP);
        let _ = fs::remove_dir(&aside).and_then(|()| fs::remove_dir(&aside_root));
        return Err(err);
    }
    ui.step_ok(step, "");

    let recover = |doing: &str, err: CtlError, stopped: bool| {
        CtlError::Failed(format!(
            "restore failed while {doing}: {err}\nNothing was deleted. The data that was in \
             place is in {}; the snapshot is in {}.{}",
            aside.display(),
            snap_path.display(),
            if stopped {
                " The app is left stopped."
            } else {
                ""
            }
        ))
    };

    let step = ui.step_start("Moving the current data aside");
    let moved = match data.strip_prefix(&dir) {
        // Same mount for both ends, so `mv` renames instead of copying.
        Ok(rel) if !rel.as_os_str().is_empty() => {
            let src = format!("/w/{}", rel.display());
            let dst = format!("/w/{}/data", aside_rel.display());
            let mounts = [mount(&dir, "/w", false)?];
            helper(
                c.r,
                &mounts,
                &["sh", "-c", MOVE_SCRIPT, "sh", &src, &dst],
                "moving",
            )
        }
        _ => {
            let mounts = [
                mount(&data, "/data", false)?,
                mount(&aside, "/aside", false)?,
            ];
            let args = ["sh", "-c", MOVE_SCRIPT, "sh", "/data", "/aside"];
            helper(c.r, &mounts, &args, "moving")
        }
    };
    if let Err(err) = moved {
        ui.step_fail(step, "");
        return Err(recover("moving the current data aside", err, true));
    }
    ui.step_ok(step, &aside.display().to_string());

    let step = ui.step_start(&format!("Unpacking snapshot {}", snap.name));
    let mounts = [
        mount(&data, "/data", false)?,
        mount(&snap_path, "/in", true)?,
    ];
    let script = "set -e; tar -xzpf /in/files.tar.gz -C /data; tar -xzpf /in/db.tar.gz -C /data";
    if let Err(err) = helper(c.r, &mounts, &["sh", "-c", script], "unpacking") {
        ui.step_fail(step, "");
        return Err(recover("unpacking the snapshot", err, true));
    }
    ui.step_ok(step, "");

    let step = ui.step_start("Putting back the configuration");
    if let Err(err) = put_back_config(&snap_path.join("config"), &dir, Path::new("")) {
        ui.step_fail(step, "");
        return Err(recover("putting back the configuration", err, true));
    }
    ui.step_ok(step, "");

    let step = ui.step_start("Starting the app");
    if let Err(err) = c.start(APP) {
        ui.step_fail(step, "");
        return Err(recover("starting the app", err, false));
    }
    ui.step_ok(step, "");
    c.wait_healthy(APP, ui)
        .map_err(|err| recover("waiting for the app", err, false))
}

/// Copy every file under `config/` back to the deployment folder (write then rename). Files
/// the snapshot does not hold are left alone.
fn put_back_config(src: &Path, dir: &Path, rel: &Path) -> Result<()> {
    let here = src.join(rel);
    if !here.exists() {
        return Ok(());
    }
    for e in fs::read_dir(&here)? {
        let e = e?;
        let rel = rel.join(e.file_name());
        if e.file_type()?.is_dir() {
            put_back_config(src, dir, &rel)?;
            continue;
        }
        let dest = dir.join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut tmp_name = e.file_name();
        tmp_name.push(".fpostctl-tmp");
        let tmp = dest.with_file_name(tmp_name);
        fs::copy(e.path(), &tmp)?;
        fs::rename(&tmp, &dest)?;
    }
    Ok(())
}

/// What a snapshot copies, measured in the helper container (`du -sk`).
pub fn bytes_to_copy(r: &dyn Runner, data_path: &Path) -> Result<u64> {
    let data = std::path::absolute(data_path)?;
    let mut members = FILES.to_vec();
    members.extend_from_slice(DB);
    let script = format!(
        "cd /data; {}; if [ $# -eq 0 ]; then echo 0; else du -sk \"$@\" | awk '{{s+=$1}} END {{print s}}'; fi",
        present(&members)
    );
    let mounts = [mount(&data, "/data", true)?];
    let out = helper(r, &mounts, &["sh", "-c", &script], "measuring the data")?;
    out.trim()
        .parse::<u64>()
        .map(|k| k * 1024)
        .map_err(|_| CtlError::Failed(format!("cannot read the data size from `{}`", out.trim())))
}

/// Free space where snapshots go, measured in the helper container (`df -k`).
pub fn free_bytes(r: &dyn Runner, dir: &Path) -> Result<u64> {
    let root = std::path::absolute(dir)?.join("snapshots");
    fs::create_dir_all(&root)?;
    let mounts = [mount(&root, "/s", true)?];
    let out = helper(r, &mounts, &["df", "-Pk", "/s"], "measuring free space")?;
    out.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .and_then(|l| l.split_whitespace().nth(3))
        .and_then(|v| v.parse::<u64>().ok())
        .map(|k| k * 1024)
        .ok_or_else(|| CtlError::Failed(format!("cannot read free space from `{}`", out.trim())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Out;
    use crate::runner::fake::FakeRunner;
    use crate::ui::Mode;
    use std::fs;

    fn ok(stdout: &str) -> Out {
        Out {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn fail(stderr: &str) -> Out {
        Out {
            code: 1,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }

    /// A deployment folder with its configuration files and a data folder inside it.
    fn deployment() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        fs::write(
            dir.join(".env"),
            "CADDYFILE=./Caddyfile.split\nSESSION_SECRET=s\n",
        )
        .unwrap();
        fs::write(dir.join("docker-compose.yml"), "services: {}\n").unwrap();
        fs::write(dir.join("Caddyfile.split"), "blog.example {}\n").unwrap();
        fs::write(dir.join("Caddyfile.single"), "unused\n").unwrap();
        fs::create_dir_all(dir.join("caddy.d")).unwrap();
        fs::write(dir.join("caddy.d/site.caddy"), "# mine\n").unwrap();
        (tmp, dir, data)
    }

    /// The calls that matter for ordering, as short labels.
    fn labels(r: &FakeRunner) -> Vec<&'static str> {
        r.calls()
            .iter()
            .filter_map(|c| {
                if c.starts_with("docker run")
                    && c.contains("tar -czf")
                    && c.contains("files.tar.gz")
                {
                    Some("tar files")
                } else if c.starts_with("docker run")
                    && c.contains("tar -czf")
                    && c.contains("db.tar.gz")
                {
                    Some("tar db")
                } else if c.starts_with("docker run") && c.contains("mv ") {
                    Some("move aside")
                } else if c.starts_with("docker run") && c.contains("tar -xzpf") {
                    Some("unpack")
                } else if c.ends_with(" stop featherpost") {
                    Some("stop")
                } else if c.ends_with(" start featherpost") {
                    Some("start")
                } else if c.contains(" ps --all ") {
                    Some("ps")
                } else {
                    None
                }
            })
            .collect()
    }

    fn healthy(r: &FakeRunner, dir: &Path) {
        r.on(
            &format!("docker compose --project-directory {} ps", dir.display()),
            ok("{\"Service\":\"featherpost\",\"State\":\"running\",\"Health\":\"healthy\"}\n"),
        );
    }

    #[test]
    fn snapshot_runs_phases_in_order_and_restarts_app() {
        let (_tmp, dir, data) = deployment();
        let r = FakeRunner::new();
        r.on("docker", ok(""));
        let c = Compose::new(&r, &dir);
        let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
        let snap = create(&c, &dir, &data, "before-update", &mut ui).unwrap();

        assert_eq!(labels(&r), vec!["tar files", "stop", "tar db", "start"]);
        assert_eq!(snap.name, "20261214-114500-before-update");
        assert_eq!(snap.reason, "before-update");
        assert_eq!(
            snap.path,
            dir.join("snapshots/20261214-114500-before-update")
        );

        let calls = r.calls();
        let files = calls.iter().find(|c| c.contains("files.tar.gz")).unwrap();
        assert!(
            files.contains(&format!("-v {}:/data:ro", data.display())),
            "{files}"
        );
        assert!(
            files.contains(&format!("-v {}:/out", snap.path.display())),
            "{files}"
        );
        assert!(files.contains(" alpine:3 "), "{files}");
        assert!(files.contains("media pages themes"), "{files}");
        // Busybox tar refuses an empty archive: a blog with none of the members still gets a
        // valid (empty) one.
        assert!(!files.contains("-T /dev/null"), "{files}");
        assert!(
            files.contains("head -c 1024 /dev/zero | gzip -c > /out/files.tar.gz"),
            "{files}"
        );
        let db = calls.iter().find(|c| c.contains("db.tar.gz")).unwrap();
        assert!(
            db.contains("featherpost.db featherpost.db-wal featherpost.db-shm secrets"),
            "{db}"
        );

        let cfg = snap.path.join("config");
        assert_eq!(
            fs::read(cfg.join(".env")).unwrap(),
            fs::read(dir.join(".env")).unwrap()
        );
        assert!(cfg.join("docker-compose.yml").is_file());
        assert!(cfg.join("Caddyfile.split").is_file());
        assert!(!cfg.join("Caddyfile.single").exists());
        assert_eq!(
            fs::read_to_string(cfg.join("caddy.d/site.caddy")).unwrap(),
            "# mine\n"
        );
        let expected: u64 = [
            ".env",
            "docker-compose.yml",
            "Caddyfile.split",
            "caddy.d/site.caddy",
        ]
        .iter()
        .map(|f| fs::metadata(dir.join(f)).unwrap().len())
        .sum();
        assert_eq!(snap.bytes, expected);
    }

    #[test]
    fn snapshot_restarts_app_even_if_db_archive_fails() {
        let (_tmp, dir, data) = deployment();
        let r = FakeRunner::new();
        r.on("docker run", ok(""));
        r.on("docker run", fail("tar: short write"));
        r.on("docker compose", ok(""));
        let c = Compose::new(&r, &dir);
        let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
        let err = create(&c, &dir, &data, "manual", &mut ui).unwrap_err();

        assert!(matches!(err, CtlError::Failed(_)));
        assert!(err.to_string().contains("short write"), "{err}");
        assert_eq!(labels(&r), vec!["tar files", "stop", "tar db", "start"]);
        // The half-made snapshot is not left behind to be restored later.
        assert!(list(&dir).unwrap().is_empty());
    }

    #[test]
    fn snapshot_skips_caddyfile_without_proxy_and_missing_files() {
        let (_tmp, dir, data) = deployment();
        fs::write(
            dir.join("fpostctl.toml"),
            "proxy = \"none\"\nmode = \"split\"\nchannel = \"stable\"\n",
        )
        .unwrap();
        fs::remove_dir_all(dir.join("caddy.d")).unwrap();
        let r = FakeRunner::new();
        r.on("docker", ok(""));
        let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
        let snap = create(&Compose::new(&r, &dir), &dir, &data, "manual", &mut ui).unwrap();
        let cfg = snap.path.join("config");
        assert!(cfg.join(".env").is_file());
        assert!(!cfg.join("Caddyfile.split").exists());
        assert!(!cfg.join("caddy.d").exists());
    }

    #[test]
    fn snapshot_reason_must_be_a_plain_word() {
        let (_tmp, dir, data) = deployment();
        let r = FakeRunner::new();
        let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
        let err = create(&Compose::new(&r, &dir), &dir, &data, "../x", &mut ui).unwrap_err();
        assert!(matches!(err, CtlError::Usage(_)));
        assert!(r.calls().is_empty());
    }

    fn make(dir: &Path, name: &str) {
        let p = dir.join("snapshots").join(name);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("db.tar.gz"), "12345").unwrap();
    }

    #[test]
    fn list_is_newest_first_and_ignores_other_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        make(dir, "20261201-090000-manual");
        make(dir, "20261210-120000-before-update");
        make(dir, "notes");
        fs::write(dir.join("snapshots/20261211-000000-file"), "x").unwrap();
        let got = list(dir).unwrap();
        let names: Vec<_> = got.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["20261210-120000-before-update", "20261201-090000-manual"]
        );
        assert_eq!(got[0].reason, "before-update");
        assert_eq!(got[0].bytes, 5);
        assert!(list(&dir.join("nowhere")).unwrap().is_empty());
    }

    #[test]
    fn prune_keeps_n_and_never_the_protected_one() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for d in 1..=6 {
            make(dir, &format!("202612{d:02}-000000-manual"));
        }
        make(dir, "notes");
        let removed = prune(dir, 2, "20261201-000000-manual").unwrap();
        assert_eq!(
            removed,
            vec![
                "20261204-000000-manual",
                "20261203-000000-manual",
                "20261202-000000-manual"
            ]
        );
        let left: Vec<_> = list(dir).unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(
            left,
            vec![
                "20261206-000000-manual",
                "20261205-000000-manual",
                "20261201-000000-manual"
            ]
        );
        assert!(dir.join("snapshots/notes").is_dir());
        assert!(prune(dir, 5, "").unwrap().is_empty());
    }

    /// A snapshot as `create` leaves it, with an older configuration.
    fn saved(dir: &Path) -> Snapshot {
        let path = dir.join("snapshots/20261201-090000-before-update");
        fs::create_dir_all(path.join("config/caddy.d")).unwrap();
        fs::write(path.join("files.tar.gz"), "f").unwrap();
        fs::write(path.join("db.tar.gz"), "d").unwrap();
        fs::write(path.join("config/.env"), "FEATHERPOST_VERSION=0.4.2\n").unwrap();
        fs::write(path.join("config/caddy.d/site.caddy"), "# old\n").unwrap();
        list(dir).unwrap().remove(0)
    }

    #[test]
    fn restore_moves_current_data_aside_before_unpacking() {
        let (_tmp, dir, data) = deployment();
        let snap = saved(&dir);
        let r = FakeRunner::new();
        healthy(&r, &dir);
        r.on("docker", ok(""));
        let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
        restore(&Compose::new(&r, &dir), &dir, &data, &snap, &mut ui).unwrap();

        assert_eq!(
            labels(&r),
            vec!["stop", "move aside", "unpack", "start", "ps"]
        );
        let aside = dir.join("snapshots/20261214-114500-before-rollback/data");
        assert!(aside.is_dir());
        let calls = r.calls();
        let mv = calls.iter().find(|c| c.contains("mv ")).unwrap();
        assert!(
            mv.contains(&data.display().to_string()) || mv.contains(":/w"),
            "{mv}"
        );
        let unpack = calls.iter().find(|c| c.contains("tar -xzpf")).unwrap();
        assert!(
            unpack.contains(&format!("-v {}:/data ", data.display())),
            "{unpack}"
        );
        assert!(
            unpack.contains(&format!("-v {}:/in:ro", snap.path.display())),
            "{unpack}"
        );
        assert!(
            unpack.contains("files.tar.gz") && unpack.contains("db.tar.gz"),
            "{unpack}"
        );
        // Configuration back byte for byte; files the snapshot lacks stay.
        assert_eq!(
            fs::read_to_string(dir.join(".env")).unwrap(),
            "FEATHERPOST_VERSION=0.4.2\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("caddy.d/site.caddy")).unwrap(),
            "# old\n"
        );
        assert!(dir.join("docker-compose.yml").is_file());
    }

    #[test]
    fn restore_failure_after_moving_names_both_folders_and_deletes_nothing() {
        let (_tmp, dir, data) = deployment();
        let snap = saved(&dir);
        let r = FakeRunner::new();
        r.on("docker run", ok(""));
        r.on("docker run", fail("tar: invalid magic"));
        r.on("docker compose", ok(""));
        let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
        let err = restore(&Compose::new(&r, &dir), &dir, &data, &snap, &mut ui).unwrap_err();

        assert!(matches!(err, CtlError::Failed(_)));
        let msg = err.to_string();
        let aside = dir.join("snapshots/20261214-114500-before-rollback/data");
        assert!(msg.contains(&aside.display().to_string()), "{msg}");
        assert!(msg.contains(&snap.path.display().to_string()), "{msg}");
        assert!(msg.contains("invalid magic"), "{msg}");
        assert_eq!(labels(&r), vec!["stop", "move aside", "unpack"]);
        assert!(aside.is_dir());
        assert!(snap.path.join("db.tar.gz").is_file());
        // The configuration was not touched either.
        assert!(
            fs::read_to_string(dir.join(".env"))
                .unwrap()
                .contains("CADDYFILE")
        );
    }

    #[test]
    fn restore_refuses_an_incomplete_snapshot_before_touching_anything() {
        let (_tmp, dir, data) = deployment();
        let snap = saved(&dir);
        fs::remove_file(snap.path.join("db.tar.gz")).unwrap();
        let r = FakeRunner::new();
        let (mut ui, _cap) = Ui::capture(Mode::Plain, true);
        let err = restore(&Compose::new(&r, &dir), &dir, &data, &snap, &mut ui).unwrap_err();
        assert!(err.to_string().contains("db.tar.gz"), "{err}");
        assert!(r.calls().is_empty());
    }

    #[test]
    fn sizes_come_from_the_helper_container() {
        let r = FakeRunner::new();
        r.on("docker run", ok("2048\n"));
        assert_eq!(
            bytes_to_copy(&r, Path::new("/srv/fp/data")).unwrap(),
            2048 * 1024
        );
        let call = r.calls().pop().unwrap();
        assert!(call.contains("-v /srv/fp/data:/data:ro alpine:3"), "{call}");
        assert!(call.contains("du -sk"), "{call}");
        assert!(
            call.contains("featherpost.db featherpost.db-wal featherpost.db-shm"),
            "{call}"
        );

        let tmp = tempfile::tempdir().unwrap();
        let r = FakeRunner::new();
        r.on(
            "docker run",
            ok(
                "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                /dev/sda1 1000 600 400 60% /s\n",
            ),
        );
        assert_eq!(free_bytes(&r, tmp.path()).unwrap(), 400 * 1024);
        let call = r.calls().pop().unwrap();
        assert!(call.contains("df -Pk /s"), "{call}");
        assert!(tmp.path().join("snapshots").is_dir());

        let r = FakeRunner::new();
        r.on("docker run", ok("garbage"));
        assert!(bytes_to_copy(&r, Path::new("/srv/fp/data")).is_err());
    }
}
