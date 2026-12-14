//! `init`: the guided set-up of a new deployment. It saves its progress after each step, so a
//! run that stopped half-way can continue, and it never replaces an existing `.env` value
//! (above all `SESSION_SECRET`) or touches the data folder's content.

use std::io::Write;
use std::net::IpAddr;
use std::path::Path;

use super::{Ctx, data_path, hosts};
use crate::docker::{APP, Compose, Health};
use crate::envfile::EnvFile;
use crate::error::{CtlError, Result};
use crate::health::check_hosts;
use crate::release;
use crate::runner::cmd;
use crate::state::{CtlFile, InitAnswers, RunState};
use crate::templates::{self, proxy_requirements};
use crate::types::{Channel, DeployMode, Proxy};
use crate::ui::Ui;

/// Checks a typed answer; the error is shown under the prompt.
pub(crate) type Validate = fn(&str) -> std::result::Result<(), String>;

/// Where the answers come from: the terminal, or a script in tests.
pub(crate) trait Ask {
    /// The index of the chosen label.
    fn choose(&mut self, ui: &mut Ui, prompt: &str, labels: &[&str]) -> Result<usize>;
    fn text(
        &mut self,
        ui: &mut Ui,
        prompt: &str,
        default: Option<&str>,
        validate: Validate,
    ) -> Result<String>;
}

/// The operator at the terminal.
struct Terminal;

impl Ask for Terminal {
    fn choose(&mut self, ui: &mut Ui, prompt: &str, labels: &[&str]) -> Result<usize> {
        let items: Vec<(usize, String)> = labels
            .iter()
            .enumerate()
            .map(|(i, l)| (i, l.to_string()))
            .collect();
        ui.select(prompt, &items)
    }

    fn text(
        &mut self,
        ui: &mut Ui,
        prompt: &str,
        default: Option<&str>,
        validate: Validate,
    ) -> Result<String> {
        ui.input(prompt, default, validate)
    }
}

/// The steps, numbered from 1; `init_step` is the last one finished.
const STEPS: [&str; 7] = [
    "questions",
    "checks",
    "version",
    "files",
    "data folder",
    "start",
    "finish",
];

/// The helper image that creates the data folder with the app's owner.
const HELPER_IMAGE: &str = "alpine:3";
/// The app's user and group inside the image.
const APP_OWNER: &str = "65532:65532";

pub fn run(ctx: &mut Ctx, force: bool) -> Result<()> {
    if ctx.dry_run {
        return Err(CtlError::Usage("init has no --dry-run".into()));
    }
    let existing = CtlFile::load(&ctx.dir)?;
    if let Some(file) = &existing {
        refuse_if_done(file, &ctx.dir)?;
    }
    if !ctx.ui.can_prompt() {
        return Err(CtlError::Usage(
            "init needs a terminal: run it in an interactive shell".into(),
        ));
    }
    flow(ctx, force, existing, &mut Terminal)
}

/// A finished deployment is never set up again.
fn refuse_if_done(file: &CtlFile, dir: &Path) -> Result<()> {
    let Some(state) = &file.state else {
        return Ok(());
    };
    Err(CtlError::Usage(format!(
        "{} is already set up (version {}, {} mode, proxy {}). Use `fpostctl config check`, \
         `fpostctl update` or `fpostctl restart`; changing hosts or mode is not supported yet",
        dir.display(),
        state.version,
        file.mode.as_str(),
        file.proxy.as_str()
    )))
}

pub(crate) fn flow(
    ctx: &mut Ctx,
    force: bool,
    existing: Option<CtlFile>,
    ask: &mut dyn Ask,
) -> Result<()> {
    // Again here: `run` checks before the terminal test, tests enter through `flow`.
    if let Some(file) = &existing {
        refuse_if_done(file, &ctx.dir)?;
    }
    ctx.ui.intro("Featherpost init");
    let prev = existing.as_ref().and_then(|f| f.answers.clone());
    let stopped = existing
        .as_ref()
        .and_then(|f| f.init_step)
        .filter(|_| prev.is_some())
        .map(|s| s.min(STEPS.len() as u8 - 1));
    let done = match stopped {
        Some(step) if !force => {
            let cont = format!(
                "Continue from step {} ({})",
                step + 1,
                STEPS[usize::from(step)]
            );
            let labels = [
                cont.as_str(),
                "Start over (keeps .env values and the data folder)",
                "Quit",
            ];
            let prompt = format!("init stopped after step {step} of {}", STEPS.len());
            match ask.choose(ctx.ui, &prompt, &labels)? {
                0 => step,
                1 => 0,
                _ => {
                    ctx.ui.outro_ok("Nothing changed");
                    return Ok(());
                }
            }
        }
        _ => 0,
    };

    let answers = match (&prev, done) {
        (Some(a), 1..) => a.clone(),
        _ => ask_answers(ctx, ask, prev.as_ref())?,
    };
    std::fs::create_dir_all(&ctx.dir)?;
    let mut file = CtlFile {
        proxy: answers.proxy,
        mode: answers.mode,
        channel: existing.as_ref().map_or(Channel::Stable, |f| f.channel),
        keep_snapshots: existing.as_ref().map_or(5, |f| f.keep_snapshots),
        init_step: Some(done.max(1)),
        answers: Some(answers.clone()),
        state: None,
    };
    file.save(&ctx.dir)?;

    if done < 2 {
        checks(ctx, &answers)?;
        progress(&mut file, &ctx.dir, 2)?;
    }
    let version = if done < 4 {
        let (rel, channel) = pick_version(ctx)?;
        file.channel = channel;
        progress(&mut file, &ctx.dir, 3)?;
        rel
    } else {
        super::read_env(&ctx.dir)?
            .get("FEATHERPOST_VERSION")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                CtlError::Failed(
                    ".env has no FEATHERPOST_VERSION: run `fpostctl init --force` to start over"
                        .into(),
                )
            })?
    };
    let tag = format!("v{version}");
    if done < 4 {
        write_files(ctx, &answers, &version, &tag)?;
        progress(&mut file, &ctx.dir, 4)?;
    }
    let env = super::read_env(&ctx.dir)?;
    if done < 5 {
        data_folder(ctx, &env)?;
        progress(&mut file, &ctx.dir, 5)?;
    }
    if done < 6 {
        start(ctx, &env, &answers)?;
        progress(&mut file, &ctx.dir, 6)?;
    }
    file.init_step = None;
    file.answers = None;
    file.state = Some(RunState {
        version: version.clone(),
        previous_version: None,
        last_update_snapshot: None,
        image: None,
    });
    file.save(&ctx.dir)?;
    next_steps(ctx, answers.proxy)?;
    ctx.ui.outro_ok(&format!(
        "Featherpost {version} is set up in {}",
        ctx.dir.display()
    ));
    Ok(())
}

fn progress(file: &mut CtlFile, dir: &Path, step: u8) -> Result<()> {
    file.init_step = Some(step);
    file.save(dir)
}

fn valid_host(h: &str) -> std::result::Result<(), String> {
    let ok = !h.is_empty()
        && h.contains('.')
        && h.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-'))
        && !h.starts_with(['.', '-'])
        && !h.ends_with(['.', '-']);
    if ok {
        Ok(())
    } else {
        Err(
            "enter a lowercase host name like blog.example.com, without scheme, port or path"
                .into(),
        )
    }
}

fn valid_email(e: &str) -> std::result::Result<(), String> {
    match e.split_once('@') {
        Some((user, domain)) if !user.is_empty() && domain.contains('.') && !e.contains(' ') => {
            Ok(())
        }
        _ => Err("enter an email address".into()),
    }
}

/// An absolute path that is safe to pass to the helper container's shell.
fn valid_data_path(p: &str) -> std::result::Result<(), String> {
    let name = Path::new(p).file_name();
    if !p.starts_with('/') || name.is_none() {
        return Err("enter an absolute path like /srv/featherpost/data".into());
    }
    if !p
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
    {
        return Err("use only letters, digits, `/`, `.`, `_` and `-`".into());
    }
    Ok(())
}

/// The usage error for an answer that differs from the existing `.env`.
fn agree(env: Option<&EnvFile>, key: &str, answer: &str) -> Result<()> {
    match env.and_then(|e| e.get(key)).filter(|v| !v.is_empty()) {
        Some(v) if v != answer => Err(CtlError::Usage(format!(
            "the existing .env says {key}={v}; changing it is `fpostctl change-host` \
             (not available yet). Edit .env by hand or answer the same."
        ))),
        _ => Ok(()),
    }
}

/// Step 1. Defaults come from an existing `.env`, then from earlier answers; the mode and
/// the hosts must agree with that `.env`.
fn ask_answers(
    ctx: &mut Ctx,
    ask: &mut dyn Ask,
    prev: Option<&InitAnswers>,
) -> Result<InitAnswers> {
    let env = if ctx.dir.join(".env").exists() {
        Some(super::read_env(&ctx.dir)?)
    } else {
        None
    };
    let env = env.as_ref();
    let default = |key: &str, old: Option<&str>| {
        env.and_then(|e| e.get(key))
            .filter(|v| !v.is_empty())
            .or_else(|| old.map(str::to_string))
    };
    let default_data = std::path::absolute(&ctx.dir)?.join("data");
    let default_data = default_data.display().to_string();
    let ui = &mut *ctx.ui;
    let mode = match ask.choose(
        ui,
        "How is the blog reached?",
        &[
            "Split: blog, admin and HTML pages on three host names (recommended)",
            "Single: one host name; admin under /admin, HTML pages under /p/",
        ],
    )? {
        0 => DeployMode::Split,
        _ => DeployMode::Single,
    };
    agree(env, "DEPLOY_MODE", mode.as_str())?;
    let public = ask.text(
        ui,
        "Public host name (the blog)",
        default("PUBLIC_HOST", prev.map(|p| p.public_host.as_str())).as_deref(),
        valid_host,
    )?;
    agree(env, "PUBLIC_HOST", &public)?;
    let (mut admin, mut pages) = (None, None);
    if mode == DeployMode::Split {
        let mut taken = vec![public.clone()];
        for (prompt, key, old, slot) in [
            (
                "Admin host name",
                "ADMIN_HOST",
                prev.and_then(|p| p.admin_host.as_deref()),
                &mut admin,
            ),
            (
                "HTML pages host name",
                "PAGES_HOST",
                prev.and_then(|p| p.pages_host.as_deref()),
                &mut pages,
            ),
        ] {
            let old = default(key, old);
            let host = loop {
                let h = ask.text(ui, prompt, old.as_deref(), valid_host)?;
                agree(env, key, &h)?;
                if taken.contains(&h) {
                    ui.warn(&format!("{h} is already used: each host name must differ"));
                } else {
                    break h;
                }
            };
            taken.push(host.clone());
            *slot = Some(host);
        }
    }
    let proxy = match ask.choose(
        ui,
        "Reverse proxy",
        &[
            "Bundled Caddy: automatic HTTPS, needs ports 80 and 443",
            "None: I already run a reverse proxy",
        ],
    )? {
        0 => Proxy::Caddy,
        _ => Proxy::None,
    };
    let acme_email = match proxy {
        Proxy::Caddy => Some(ask.text(
            ui,
            "Email for Let's Encrypt notices (ACME_EMAIL)",
            default("ACME_EMAIL", prev.and_then(|p| p.acme_email.as_deref())).as_deref(),
            valid_email,
        )?),
        Proxy::None => None,
    };
    let data_default = default(
        "DATA_PATH",
        Some(prev.map_or(default_data.as_str(), |p| p.data_path.as_str())),
    );
    let data_path = ask.text(
        ui,
        "Data folder (DATA_PATH)",
        data_default.as_deref(),
        valid_data_path,
    )?;
    Ok(InitAnswers {
        mode,
        public_host: public,
        admin_host: admin,
        pages_host: pages,
        proxy,
        acme_email,
        data_path,
    })
}

/// The host names of the answers.
fn answer_hosts(a: &InitAnswers) -> Vec<String> {
    std::iter::once(&a.public_host)
        .chain(a.admin_host.iter())
        .chain(a.pages_host.iter())
        .cloned()
        .collect()
}

/// Step 2: Docker, then for the bundled Caddy the ports and DNS.
fn checks(ctx: &mut Ctx, answers: &InitAnswers) -> Result<()> {
    let step = ctx.ui.step_start("Checking Docker");
    if let Err(err) = Compose::new(ctx.r, &ctx.dir).check_available() {
        ctx.ui.step_fail(step, "");
        return Err(err);
    }
    let info = ctx
        .r
        .run(&cmd("docker", &["info", "--format", "{{.ServerVersion}}"]));
    if !matches!(info, Ok(ref o) if o.code == 0) {
        ctx.ui.step_fail(step, "");
        return Err(CtlError::Failed(
            "Docker is installed but this user cannot use it: add yourself to the docker group \
             (sudo usermod -aG docker $USER), then log in again"
                .into(),
        ));
    }
    ctx.ui.step_ok(step, "");
    if answers.proxy == Proxy::None {
        return Ok(());
    }
    check_ports(ctx)?;
    check_dns(ctx, &answer_hosts(answers));
    Ok(())
}

/// The ports 80 and 443 in `ss -ltnH` output, in the order seen.
fn busy_ports(ss: &str) -> Vec<u16> {
    let mut out = Vec::new();
    for line in ss.lines() {
        let Some(local) = line.split_whitespace().nth(3) else {
            continue;
        };
        let port = local.rsplit(':').next().and_then(|p| p.parse::<u16>().ok());
        if let Some(p @ (80 | 443)) = port
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

fn check_ports(ctx: &mut Ctx) -> Result<()> {
    let busy = match ctx.r.run(&cmd("ss", &["-ltnH"])) {
        Ok(out) if out.code == 0 => busy_ports(&out.stdout),
        _ => {
            ctx.ui
                .warn("cannot tell whether ports 80 and 443 are free (`ss -ltnH` failed)");
            return Ok(());
        }
    };
    if busy.is_empty() {
        ctx.ui.info("Ports 80 and 443 are free");
        return Ok(());
    }
    // A run that stopped after starting the containers holds the ports with its own Caddy.
    let ours = matches!(
        Compose::new(ctx.r, &ctx.dir).health("caddy"),
        Ok(Health::Healthy | Health::Starting | Health::Unhealthy)
    );
    if ours {
        ctx.ui
            .info("Ports 80 and 443 are used by this deployment's Caddy");
        return Ok(());
    }
    let list: Vec<String> = busy.iter().map(u16::to_string).collect();
    Err(CtlError::Failed(format!(
        "port {} already in use: the bundled Caddy needs 80 and 443. Stop the program that \
         uses {}, or choose the proxy `None` and keep your own reverse proxy",
        list.join(" and "),
        if busy.len() == 1 { "it" } else { "them" }
    )))
}

/// The machine's addresses from `ip -j addr`; `None` when it cannot tell.
fn machine_addresses(ctx: &Ctx) -> Option<Vec<IpAddr>> {
    let out = ctx.r.run(&cmd("ip", &["-j", "addr"])).ok()?;
    if out.code != 0 {
        return None;
    }
    let ifaces: Vec<serde_json::Value> = serde_json::from_str(&out.stdout).ok()?;
    let ips = ifaces
        .iter()
        .flat_map(|i| i["addr_info"].as_array().cloned().unwrap_or_default())
        .filter_map(|a| a["local"].as_str()?.parse().ok())
        .collect();
    Some(ips)
}

fn join_ips(ips: &[IpAddr]) -> String {
    ips.iter()
        .map(IpAddr::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Warnings only: behind NAT the machine does not know its public address.
fn check_dns(ctx: &mut Ctx, hosts: &[String]) {
    let Some(here) = machine_addresses(ctx) else {
        ctx.ui
            .warn("cannot read this machine's addresses (`ip -j addr` failed): DNS not checked");
        return;
    };
    for host in hosts {
        let ips = ctx.r.resolve(host);
        if ips.is_empty() {
            ctx.ui.warn(&format!(
                "{host} does not resolve yet: Caddy cannot get its certificate until it does"
            ));
        } else if ips.iter().any(|ip| here.contains(ip)) {
            ctx.ui.info(&format!("{host} points to this machine"));
        } else {
            ctx.ui.warn(&format!(
                "{host} points to {}, not to this machine ({}); fine if it is behind NAT",
                join_ips(&ips),
                join_ips(&here)
            ));
        }
    }
}

/// Step 3: the newest stable release, or the newest release candidate when there is none.
fn pick_version(ctx: &mut Ctx) -> Result<(String, Channel)> {
    let list = release::list(ctx.r)?;
    if let Ok(r) = release::pick(&list, Channel::Stable, None) {
        ctx.ui.info(&format!("Version {}", r.version));
        return Ok((r.version.to_string(), Channel::Stable));
    }
    let r = release::pick(&list, Channel::Rc, None)?;
    ctx.ui.warn(&format!(
        "no stable release yet: using release candidate {} and following the rc channel",
        r.version
    ));
    Ok((r.version.to_string(), Channel::Rc))
}

/// The `.env` values the answers give.
fn answer_values(a: &InitAnswers) -> Vec<(&'static str, String)> {
    let mut v = vec![
        ("DEPLOY_MODE", a.mode.as_str().to_string()),
        ("PUBLIC_HOST", a.public_host.clone()),
    ];
    match a.mode {
        DeployMode::Split => {
            v.push(("ADMIN_HOST", a.admin_host.clone().unwrap_or_default()));
            v.push(("PAGES_HOST", a.pages_host.clone().unwrap_or_default()));
        }
        // Blank, so the example's sample hosts are not merged in: they mean nothing here.
        DeployMode::Single => {
            v.push(("ADMIN_HOST", String::new()));
            v.push(("PAGES_HOST", String::new()));
        }
    }
    if a.proxy == Proxy::Caddy {
        v.push(("ACME_EMAIL", a.acme_email.clone().unwrap_or_default()));
        v.push(("CADDYFILE", format!("./Caddyfile.{}", a.mode.as_str())));
    }
    v.push(("DATA_PATH", a.data_path.clone()));
    v
}

/// 32 random bytes as hex.
fn new_secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| CtlError::Failed(format!("random number generator: {e}")))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Step 4: `.env` and the template files. A `.env` already there keeps every value; only
/// the version is replaced and missing keys are added.
fn write_files(ctx: &mut Ctx, a: &InitAnswers, version: &str, tag: &str) -> Result<()> {
    let step = ctx.ui.step_start("Writing the deployment files");
    let example = EnvFile::parse(&release::file_at(ctx.r, tag, "deploy/.env.example")?);
    let plan = templates::plan(ctx.r, tag, a.proxy, a.mode)?;
    let path = ctx.dir.join(".env");
    let fresh = !path.exists();
    let mut env = if fresh {
        example.clone()
    } else {
        super::read_env(&ctx.dir)?
    };
    let mut kept = Vec::new();
    for (key, value) in answer_values(a) {
        match env.get(key).filter(|v| !v.is_empty()) {
            Some(old) if !fresh => {
                if old != value && !value.is_empty() {
                    kept.push(format!("{key} kept as `{old}` (from the existing .env)"));
                }
            }
            _ => env.set(key, &value),
        }
    }
    if !fresh {
        let today = ctx.r.now().strftime("%Y-%m-%d").to_string();
        env.merge_from_example(&example, &today);
    }
    let has = |k: &str| env.get(k).is_some_and(|v| !v.is_empty());
    if !has("SESSION_SECRET") && !has("SESSION_SECRET_FILE") {
        env.set("SESSION_SECRET", &new_secret()?);
    }
    env.set("FEATHERPOST_VERSION", version);
    write_private(&path, &env.to_string())?;
    templates::apply(&ctx.dir, &plan)?;
    ctx.ui.step_ok(step, &format!("version {version}"));
    for k in kept {
        ctx.ui.warn(&k);
    }
    Ok(())
}

/// Write a file only its owner can read (mode 600), through a temporary file.
fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Step 5: create the data folder owned by the app's user; existing data is used as is.
fn data_folder(ctx: &mut Ctx, env: &EnvFile) -> Result<()> {
    let data = std::path::absolute(data_path(env, &ctx.dir))?;
    let shown = data.display().to_string();
    valid_data_path(&shown).map_err(|e| CtlError::Usage(format!("DATA_PATH {shown}: {e}")))?;
    let has_content = data
        .read_dir()
        .map(|mut d| d.next().is_some())
        .unwrap_or(false);
    if has_content {
        ctx.ui.info(&format!(
            "{} is not empty: existing data will be used (the server migrates it on start)",
            data.display()
        ));
        return Ok(());
    }
    let (Some(parent), Some(name)) = (data.parent(), data.file_name()) else {
        return Err(CtlError::Usage(format!(
            "DATA_PATH {} is not a folder path",
            data.display()
        )));
    };
    let name = name.to_string_lossy();
    let step = ctx.ui.step_start(&format!("Creating {}", data.display()));
    let c = cmd(
        "docker",
        &[
            "run",
            "--rm",
            "-v",
            &format!("{}:/p", parent.display()),
            HELPER_IMAGE,
            "sh",
            "-c",
            &format!("mkdir -p \"/p/$1\" && chown {APP_OWNER} \"/p/$1\""),
            "_",
            &name,
        ],
    );
    let out = ctx.r.run(&c)?;
    if out.code != 0 {
        ctx.ui.step_fail(step, "");
        return Err(CtlError::Failed(format!(
            "cannot create {} (exit {}): {}",
            data.display(),
            out.code,
            out.stderr.trim()
        )));
    }
    ctx.ui.step_ok(step, &format!("owner {APP_OWNER}"));
    Ok(())
}

/// Step 6: pull, start, wait for health, then ask each host.
fn start(ctx: &mut Ctx, env: &EnvFile, a: &InitAnswers) -> Result<()> {
    let c = Compose::new(ctx.r, &ctx.dir);
    let step = ctx.ui.step_start("Pulling the Featherpost image");
    let pulled = c.pull(APP);
    finish_step(ctx.ui, step, pulled)?;
    let step = ctx.ui.step_start("Starting the containers");
    let up = c.up();
    finish_step(ctx.ui, step, up)?;
    c.wait_healthy(APP, ctx.ui)?;
    for h in check_hosts(ctx.r, &hosts(env, a.mode), a.proxy) {
        if h.ok {
            ctx.ui.info(&format!("{} answers: {}", h.host, h.detail));
        } else {
            ctx.ui.warn(&format!(
                "{} does not answer yet ({}); certificates can take a minute. \
                 Check later with `fpostctl config check`",
                h.host, h.detail
            ));
        }
    }
    Ok(())
}

fn finish_step(ui: &mut Ui, step: crate::ui::StepId, res: Result<()>) -> Result<()> {
    match res {
        Ok(()) => {
            ui.step_ok(step, "");
            Ok(())
        }
        Err(err) => {
            ui.step_fail(step, "");
            Err(err)
        }
    }
}

/// Step 7: how to create the first admin, and for no proxy what the proxy must do.
fn next_steps(ctx: &mut Ctx, proxy: Proxy) -> Result<()> {
    let logs = Compose::new(ctx.r, &ctx.dir)
        .logs(APP, 200)
        .unwrap_or_default();
    if let Some(line) = logs.lines().find(|l| l.contains("/admin/setup?token=")) {
        ctx.ui
            .info("Next: open the admin set-up link from the logs:");
        ctx.ui.raw(line.trim());
        ctx.ui
            .info("or create the first admin with: fpostctl run -- create-admin --username <you>");
    } else {
        ctx.ui.info(
            "Next: create the first admin with: fpostctl run -- create-admin --username <you>",
        );
    }
    if proxy == Proxy::None {
        let compose = std::fs::read_to_string(ctx.dir.join("docker-compose.yml"))?;
        ctx.ui.info("Your reverse proxy must do this:");
        ctx.ui.raw(proxy_requirements(&compose).trim_end());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::testutil::deployment;
    use crate::envfile::{EnvFile, Level};
    use crate::runner::fake::FakeRunner;
    use crate::runner::{HttpResp, Out};
    use crate::state::{InitAnswers, RunState};
    use crate::types::{Channel, DeployMode, Proxy};
    use crate::ui::{Captured, Mode};
    use std::collections::VecDeque;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    const ENV_EXAMPLE: &str = include_str!("../../../../deploy/.env.example");
    const NO_PROXY: &str = include_str!("../../../../deploy/docker-compose.no-proxy.yml");
    const RELEASES: &str = "https://api.github.com/repos/featherpost/featherpost/releases";
    const HEALTHY: &str =
        "{\"Service\":\"featherpost\",\"State\":\"running\",\"Health\":\"healthy\"}\n";
    const SETUP_LINE: &str =
        "featherpost-1  | INFO open https://admin.example/admin/setup?token=abc123 to set up";
    const HERE: &str = "203.0.113.7";

    /// Scripted answers: a select answer is the start of the label to pick, a text answer
    /// of `""` takes the default. Records each prompt with its default.
    struct Script {
        answers: VecDeque<&'static str>,
        asked: Vec<(String, Option<String>)>,
    }

    fn script(answers: &[&'static str]) -> Script {
        Script {
            answers: answers.iter().copied().collect(),
            asked: Vec::new(),
        }
    }

    impl Ask for Script {
        fn choose(&mut self, _ui: &mut Ui, prompt: &str, labels: &[&str]) -> Result<usize> {
            self.asked.push((prompt.to_string(), None));
            let a = self.answers.pop_front().expect("no scripted answer left");
            Ok(labels
                .iter()
                .position(|l| l.starts_with(a))
                .unwrap_or_else(|| panic!("no label starts with {a:?} in {labels:?}")))
        }

        fn text(
            &mut self,
            _ui: &mut Ui,
            prompt: &str,
            default: Option<&str>,
            validate: Validate,
        ) -> Result<String> {
            self.asked
                .push((prompt.to_string(), default.map(str::to_string)));
            let a = self.answers.pop_front().expect("no scripted answer left");
            let v = if a.is_empty() {
                default.expect("no default to take").to_string()
            } else {
                a.to_string()
            };
            validate(&v).unwrap_or_else(|e| panic!("{v:?} rejected: {e}"));
            Ok(v)
        }
    }

    fn ok(stdout: &str) -> Out {
        Out {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn resp(status: u16, body: &str) -> std::result::Result<HttpResp, String> {
        Ok(HttpResp {
            status,
            body: body.into(),
            millis: 7,
        })
    }

    fn releases_json(tags: &[&str]) -> String {
        let items: Vec<String> = tags
            .iter()
            .map(|t| {
                format!(
                    "{{\"tag_name\":\"{t}\",\"draft\":false,\"body\":\"\",\
                     \"published_at\":\"2026-12-01T00:00:00Z\"}}"
                )
            })
            .collect();
        format!("[{}]", items.join(","))
    }

    fn raw(tag: &str, file: &str) -> String {
        format!("https://raw.githubusercontent.com/featherpost/featherpost/{tag}/deploy/{file}")
    }

    const SS_FREE: &str = "LISTEN 0 4096 0.0.0.0:22 0.0.0.0:*\nLISTEN 0 4096 [::]:22 [::]:*\n";

    fn ip_json() -> String {
        format!(
            "[{{\"ifname\":\"lo\",\"addr_info\":[{{\"local\":\"127.0.0.1\"}}]}},\
             {{\"ifname\":\"eth0\",\"addr_info\":[{{\"local\":\"{HERE}\"}},\
             {{\"local\":\"2001:db8::7\"}}]}}]"
        )
    }

    /// A machine with free ports and DNS pointing here (see [`base`]).
    fn machine(dir: &Path, tags: &[&str]) -> FakeRunner {
        let r = base(dir, tags);
        r.on("ss -ltnH", ok(SS_FREE));
        r.on("ip -j addr", ok(&ip_json()));
        r
    }

    /// A machine with Docker, GitHub answering with `tags` and a container that becomes
    /// healthy; the port and address probes are left to the test.
    fn base(dir: &Path, tags: &[&str]) -> FakeRunner {
        let r = FakeRunner::new();
        let p = format!("docker compose --project-directory {}", dir.display());
        r.on(
            "docker compose version",
            ok("Docker Compose version v2.30.0"),
        );
        r.on("docker info", ok("27.3.1\n"));
        for h in ["blog.example", "admin.example", "pages.example"] {
            r.on_resolve(h, vec![HERE.parse().unwrap()]);
        }
        r.on("docker run --rm", ok(""));
        r.on(&format!("{p} pull"), ok(""));
        r.on(&format!("{p} up"), ok(""));
        r.on(&format!("{p} ps"), ok(HEALTHY));
        r.on(&format!("{p} logs"), ok(&format!("{SETUP_LINE}\n")));
        r.on_http(RELEASES, resp(200, &releases_json(tags)));
        for tag in tags {
            r.on_http(&raw(tag, ".env.example"), resp(200, ENV_EXAMPLE));
            r.on_http(&raw(tag, "docker-compose.yml"), resp(200, "services: {}\n"));
            r.on_http(
                &raw(tag, "docker-compose.no-proxy.yml"),
                resp(200, NO_PROXY),
            );
            r.on_http(&raw(tag, "Caddyfile.split"), resp(200, "split\n"));
            r.on_http(&raw(tag, "Caddyfile.single"), resp(200, "single\n"));
        }
        r.on_http("https://", resp(200, "ok"));
        r.on_http("http://127.0.0.1:3000/healthz", resp(200, "ok"));
        r
    }

    fn ctx<'a>(dir: &Path, r: &'a FakeRunner, ui: &'a mut Ui) -> Ctx<'a> {
        Ctx {
            dir: dir.to_path_buf(),
            r,
            ui,
            dry_run: false,
        }
    }

    /// Run the flow with scripted answers in plain mode.
    fn go(dir: &Path, r: &FakeRunner, force: bool, s: &mut Script) -> (Result<()>, Captured) {
        let (mut ui, cap) = Ui::capture(Mode::Plain, false);
        let existing = CtlFile::load(dir).unwrap();
        let res = flow(&mut ctx(dir, r, &mut ui), force, existing, s);
        (res, cap)
    }

    const SPLIT_CADDY: &[&str] = &[
        "Split",
        "blog.example",
        "admin.example",
        "pages.example",
        "Bundled Caddy",
        "me@blog.example",
        "",
    ];

    fn env_of(dir: &Path) -> EnvFile {
        EnvFile::parse(&std::fs::read_to_string(dir.join(".env")).unwrap())
    }

    fn answers(dir: &Path) -> InitAnswers {
        InitAnswers {
            mode: DeployMode::Split,
            public_host: "blog.example".into(),
            admin_host: Some("admin.example".into()),
            pages_host: Some("pages.example".into()),
            proxy: Proxy::Caddy,
            acme_email: Some("me@blog.example".into()),
            data_path: format!("{}/data", dir.display()),
        }
    }

    /// The `fpostctl.toml` of an init that stopped after `step`.
    fn stopped_at(dir: &Path, step: u8) {
        CtlFile {
            proxy: Proxy::Caddy,
            mode: DeployMode::Split,
            channel: Channel::Stable,
            keep_snapshots: 5,
            init_step: Some(step),
            answers: Some(answers(dir)),
            state: None,
        }
        .save(dir)
        .unwrap();
    }

    fn tempdir() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().to_path_buf();
        (t, p)
    }

    #[test]
    fn init_happy_path_caddy_split() {
        let (_t, dir) = tempdir();
        let r = machine(&dir, &["v0.4.2", "v0.4.1", "v0.5.0-rc.1"]);
        let mut s = script(SPLIT_CADDY);
        let (res, cap) = go(&dir, &r, false, &mut s);
        res.unwrap();

        let env = env_of(&dir);
        assert_eq!(env.get("FEATHERPOST_VERSION").as_deref(), Some("0.4.2"));
        assert_eq!(env.get("DEPLOY_MODE").as_deref(), Some("split"));
        assert_eq!(env.get("ADMIN_HOST").as_deref(), Some("admin.example"));
        assert_eq!(env.get("CADDYFILE").as_deref(), Some("./Caddyfile.split"));
        let secret = env.get("SESSION_SECRET").unwrap();
        assert_eq!(secret.len(), 64);
        assert!(secret.chars().all(|c| c.is_ascii_hexdigit()));
        let errors: Vec<_> = env
            .check(DeployMode::Split, Proxy::Caddy)
            .into_iter()
            .filter(|f| f.level == Level::Error)
            .collect();
        assert!(errors.is_empty(), "{errors:?}");
        let mode = std::fs::metadata(dir.join(".env"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        for f in [
            "docker-compose.yml",
            "Caddyfile.split",
            "caddy.d/custom.caddy",
        ] {
            assert!(dir.join(f).is_file(), "{f} missing");
        }

        let file = CtlFile::load(&dir).unwrap().unwrap();
        assert_eq!(file.init_step, None);
        assert_eq!(file.channel, Channel::Stable);
        assert_eq!(file.state.unwrap().version, "0.4.2");

        let calls = r.calls();
        let p = format!("docker compose --project-directory {}", dir.display());
        let data = dir.join("data");
        assert!(calls.contains(&format!(
            "docker run --rm -v {}:/p alpine:3 sh -c mkdir -p \"/p/$1\" && chown 65532:65532 \"/p/$1\" _ data",
            dir.display()
        )), "{calls:#?}");
        assert!(calls.contains(&"docker info --format {{.ServerVersion}}".to_string()));
        assert!(!data.exists() || data.read_dir().unwrap().next().is_none());
        let up = calls.iter().position(|c| *c == format!("{p} up -d"));
        let pull = calls
            .iter()
            .position(|c| c.starts_with(&format!("{p} pull")));
        assert!(pull.is_some() && up.is_some() && pull < up, "{calls:#?}");
        assert!(calls.contains(&"GET https://admin.example/healthz".to_string()));

        let out = cap.out();
        assert!(
            out.contains("fpostctl run -- create-admin --username <you>"),
            "{out}"
        );
        assert!(out.contains("/admin/setup?token=abc123"), "{out}");
    }

    #[test]
    fn init_refuses_when_done() {
        let (_t, dir) = deployment(5);
        let before = std::fs::read_to_string(dir.join(".env")).unwrap();
        let r = FakeRunner::new();
        let (mut ui, _cap) = Ui::capture(Mode::Plain, false);
        match run(&mut ctx(&dir, &r, &mut ui), false) {
            Err(CtlError::Usage(m)) => {
                assert!(m.contains("already set up"), "{m}");
                assert!(m.contains("0.4.2"), "{m}");
                for cmd in ["config check", "update", "restart"] {
                    assert!(m.contains(cmd), "{m}");
                }
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(r.calls().is_empty());
        assert_eq!(std::fs::read_to_string(dir.join(".env")).unwrap(), before);
    }

    #[test]
    fn init_needs_a_terminal() {
        let (_t, dir) = tempdir();
        let r = FakeRunner::new();
        let (mut ui, _cap) = Ui::capture(Mode::Plain, false);
        match run(&mut ctx(&dir, &r, &mut ui), false) {
            Err(CtlError::Usage(m)) => assert!(m.contains("init needs a terminal"), "{m}"),
            other => panic!("unexpected: {other:?}"),
        }
        assert!(r.calls().is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn init_resume_continues_from_saved_step() {
        let (_t, dir) = tempdir();
        stopped_at(&dir, 4);
        std::fs::write(
            dir.join(".env"),
            format!(
                "DEPLOY_MODE=split\nPUBLIC_HOST=blog.example\nADMIN_HOST=admin.example\n\
                 PAGES_HOST=pages.example\nSESSION_SECRET=kept-secret-kept-secret-kept-secret\n\
                 FEATHERPOST_VERSION=0.4.1\nDATA_PATH={}/data\n",
                dir.display()
            ),
        )
        .unwrap();
        std::fs::write(dir.join("docker-compose.yml"), "services: {}\n").unwrap();
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("data/featherpost.db"), "db").unwrap();
        let r = machine(&dir, &["v0.4.2"]);
        let mut s = script(&["Continue"]);
        let (res, cap) = go(&dir, &r, false, &mut s);
        res.unwrap();

        assert_eq!(s.asked.len(), 1, "{:?}", s.asked);
        assert!(s.answers.is_empty());
        let calls = r.calls();
        assert!(
            !calls
                .iter()
                .any(|c| c.starts_with("GET https://api.github.com"))
        );
        assert!(
            !calls
                .iter()
                .any(|c| c.starts_with("docker compose version"))
        );
        assert!(!calls.iter().any(|c| c.starts_with("docker run")));
        assert!(calls.iter().any(|c| c.ends_with(" up -d")), "{calls:#?}");
        assert!(
            cap.out().contains("existing data will be used"),
            "{}",
            cap.out()
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("data/featherpost.db")).unwrap(),
            "db"
        );
        let file = CtlFile::load(&dir).unwrap().unwrap();
        assert_eq!(file.init_step, None);
        assert_eq!(file.state.unwrap().version, "0.4.1");
    }

    #[test]
    fn init_resume_can_quit() {
        let (_t, dir) = tempdir();
        stopped_at(&dir, 2);
        let r = machine(&dir, &["v0.4.2"]);
        let mut s = script(&["Quit"]);
        let (res, _cap) = go(&dir, &r, false, &mut s);
        res.unwrap();
        assert!(r.calls().is_empty());
        assert!(!dir.join(".env").exists());
        assert_eq!(CtlFile::load(&dir).unwrap().unwrap().init_step, Some(2));
    }

    #[test]
    fn init_start_over_keeps_session_secret() {
        for force in [false, true] {
            let (_t, dir) = tempdir();
            stopped_at(&dir, 5);
            let old = format!(
                "DEPLOY_MODE=split\nPUBLIC_HOST=old.example\nSESSION_SECRET=existing-secret-existing-secret-1\n\
                 FEATHERPOST_VERSION=0.4.1\nDATA_PATH={}/data\nMY_OWN=keep me\n",
                dir.display()
            );
            std::fs::write(dir.join(".env"), &old).unwrap();
            std::fs::create_dir_all(dir.join("data")).unwrap();
            std::fs::write(dir.join("data/featherpost.db"), "db").unwrap();
            std::fs::create_dir_all(dir.join("caddy.d")).unwrap();
            std::fs::write(dir.join("caddy.d/custom.caddy"), "mine\n").unwrap();
            let r = machine(&dir, &["v0.4.2"]);
            let mut answers = if force { vec![] } else { vec!["Start over"] };
            answers.extend(["Split", "", "", "", "Bundled Caddy", "", ""]);
            let mut s = script(&answers);
            let (res, cap) = go(&dir, &r, force, &mut s);
            res.unwrap();

            // The saved answers are offered as defaults.
            // Defaults come from .env first, then from the saved answers.
            let default = |w: &str| {
                s.asked
                    .iter()
                    .find(|(p, _)| p.contains(w))
                    .unwrap()
                    .1
                    .clone()
            };
            assert_eq!(default("Public host").as_deref(), Some("old.example"));
            assert_eq!(default("Admin host").as_deref(), Some("admin.example"));
            let env = env_of(&dir);
            assert_eq!(
                env.get("SESSION_SECRET").as_deref(),
                Some("existing-secret-existing-secret-1")
            );
            assert_eq!(env.get("PUBLIC_HOST").as_deref(), Some("old.example"));
            assert_eq!(env.get("MY_OWN").as_deref(), Some("keep me"));
            assert_eq!(env.get("ADMIN_HOST").as_deref(), Some("admin.example"));
            assert_eq!(env.get("FEATHERPOST_VERSION").as_deref(), Some("0.4.2"));
            assert!(!cap.out().contains("existing-secret"));
            assert_eq!(
                std::fs::read_to_string(dir.join("data/featherpost.db")).unwrap(),
                "db"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("caddy.d/custom.caddy")).unwrap(),
                "mine\n"
            );
            assert!(dir.join("Caddyfile.split").is_file());
        }
    }

    #[test]
    fn init_no_stable_release_uses_rc_channel() {
        let (_t, dir) = tempdir();
        let r = machine(&dir, &["v0.5.0-rc.2", "v0.5.0-rc.1"]);
        let mut s = script(SPLIT_CADDY);
        let (res, cap) = go(&dir, &r, false, &mut s);
        res.unwrap();
        assert_eq!(
            env_of(&dir).get("FEATHERPOST_VERSION").as_deref(),
            Some("0.5.0-rc.2")
        );
        let file = CtlFile::load(&dir).unwrap().unwrap();
        assert_eq!(file.channel, Channel::Rc);
        assert_eq!(
            file.state,
            Some(RunState {
                version: "0.5.0-rc.2".into(),
                previous_version: None,
                last_update_snapshot: None,
                image: None,
            })
        );
        assert!(
            cap.out().contains("warning: no stable release"),
            "{}",
            cap.out()
        );
    }

    #[test]
    fn init_dns_mismatch_is_warning_not_error() {
        let (_t, dir) = tempdir();
        let r = machine(&dir, &["v0.4.2"]);
        r.on_resolve("admin.example", vec!["198.51.100.9".parse().unwrap()]);
        r.on_resolve("pages.example", vec![]);
        let mut s = script(SPLIT_CADDY);
        let (res, cap) = go(&dir, &r, false, &mut s);
        res.unwrap();
        let out = cap.out();
        assert!(
            out.contains("warning: admin.example points to 198.51.100.9"),
            "{out}"
        );
        assert!(
            out.contains("warning: pages.example does not resolve"),
            "{out}"
        );
        assert!(!out.contains("warning: blog.example"), "{out}");
        assert!(CtlFile::load(&dir).unwrap().unwrap().state.is_some());
    }

    #[test]
    fn init_cannot_tell_dns_or_ports_is_warning() {
        let (_t, dir) = tempdir();
        let r = base(&dir, &["v0.4.2"]);
        let missing = Out {
            code: 127,
            stdout: String::new(),
            stderr: "not found".into(),
        };
        r.on("ss -ltnH", missing.clone());
        r.on("ip -j addr", missing);
        let mut s = script(SPLIT_CADDY);
        let (res, cap) = go(&dir, &r, false, &mut s);
        res.unwrap();
        let out = cap.out();
        assert!(out.contains("warning: cannot tell whether ports"), "{out}");
        assert!(
            out.contains("warning: cannot read this machine's addresses"),
            "{out}"
        );
        assert!(!r.calls().iter().any(|c| c.starts_with("resolve ")));
    }

    #[test]
    fn init_busy_port_fails_before_writing() {
        let (_t, dir) = tempdir();
        let r = base(&dir, &["v0.4.2"]);
        r.on(
            "ss -ltnH",
            ok("LISTEN 0 511 0.0.0.0:80 0.0.0.0:*\nLISTEN 0 511 [::]:443 [::]:*\n"),
        );
        r.on("ip -j addr", ok(&ip_json()));
        // `ps` lists only the app: no Caddy of this deployment holds the ports.
        let mut s = script(SPLIT_CADDY);
        let (res, _cap) = go(&dir, &r, false, &mut s);
        match res {
            Err(CtlError::Failed(m)) => assert!(m.contains("80") && m.contains("443"), "{m}"),
            other => panic!("unexpected: {other:?}"),
        }
        assert!(!dir.join(".env").exists());
        assert_eq!(CtlFile::load(&dir).unwrap().unwrap().init_step, Some(1));
    }

    #[test]
    fn init_none_proxy_skips_ports_and_dns() {
        let (_t, dir) = tempdir();
        let r = machine(&dir, &["v0.4.2"]);
        let mut s = script(&["Single", "blog.example", "None", ""]);
        let (res, cap) = go(&dir, &r, false, &mut s);
        res.unwrap();
        assert!(s.answers.is_empty());
        assert!(!s.asked.iter().any(|(p, _)| p.contains("ACME")));
        let calls = r.calls();
        for c in &calls {
            assert!(
                !c.starts_with("ss ") && !c.starts_with("ip ") && !c.starts_with("resolve "),
                "{c}"
            );
        }
        assert!(
            calls.contains(&"GET http://127.0.0.1:3000/healthz (Host: blog.example)".to_string())
        );
        let env = env_of(&dir);
        assert_eq!(env.get("CADDYFILE"), None);
        assert_eq!(env.get("DEPLOY_MODE").as_deref(), Some("single"));
        assert_eq!(env.get("ADMIN_HOST").as_deref(), Some(""));
        assert_eq!(
            std::fs::read_to_string(dir.join("docker-compose.yml")).unwrap(),
            NO_PROXY
        );
        assert!(!dir.join("Caddyfile.single").exists());
        let out = cap.out();
        assert!(out.contains("Nginx example"), "{out}");
        assert_eq!(CtlFile::load(&dir).unwrap().unwrap().proxy, Proxy::None);
    }

    #[test]
    fn init_start_over_cannot_change_mode_or_hosts() {
        let cases: [(&[&'static str], &str); 2] = [
            (&["Start over", "Single"], "DEPLOY_MODE=split"),
            (
                &["Start over", "Split", "new.example"],
                "PUBLIC_HOST=blog.example",
            ),
        ];
        for (answers, said) in cases {
            let (_t, dir) = tempdir();
            stopped_at(&dir, 5);
            let toml = std::fs::read_to_string(dir.join("fpostctl.toml")).unwrap();
            let env = "DEPLOY_MODE=split\nPUBLIC_HOST=blog.example\nSESSION_SECRET=s\n";
            std::fs::write(dir.join(".env"), env).unwrap();
            let r = machine(&dir, &["v0.4.2"]);
            let mut s = script(answers);
            let (res, _cap) = go(&dir, &r, false, &mut s);
            match res {
                Err(CtlError::Usage(m)) => {
                    assert!(m.contains(&format!("the existing .env says {said}")), "{m}");
                    assert!(m.contains("change-host"), "{m}");
                }
                other => panic!("unexpected: {other:?}"),
            }
            assert!(r.calls().is_empty(), "{:?}", r.calls());
            assert_eq!(std::fs::read_to_string(dir.join(".env")).unwrap(), env);
            assert_eq!(
                std::fs::read_to_string(dir.join("fpostctl.toml")).unwrap(),
                toml
            );
        }
    }

    #[test]
    fn init_docker_without_daemon_access_fails() {
        let (_t, dir) = tempdir();
        let r = FakeRunner::new();
        r.on(
            "docker compose version",
            ok("Docker Compose version v2.30.0"),
        );
        r.on(
            "docker info",
            Out {
                code: 1,
                stdout: String::new(),
                stderr: "permission denied while trying to connect to the Docker daemon".into(),
            },
        );
        let mut s = script(SPLIT_CADDY);
        let (res, _cap) = go(&dir, &r, false, &mut s);
        match res {
            Err(CtlError::Failed(m)) => {
                assert!(m.contains("this user cannot use it"), "{m}");
                assert!(m.contains("sudo usermod -aG docker $USER"), "{m}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(!dir.join(".env").exists());
    }

    #[test]
    fn init_rejects_unsafe_data_path_from_env() {
        let (_t, dir) = tempdir();
        stopped_at(&dir, 4);
        std::fs::write(
            dir.join(".env"),
            "DEPLOY_MODE=split\nPUBLIC_HOST=blog.example\nFEATHERPOST_VERSION=0.4.1\n\
             DATA_PATH='/srv/my data;reboot'\n",
        )
        .unwrap();
        let r = machine(&dir, &["v0.4.2"]);
        let mut s = script(&["Continue"]);
        let (res, _cap) = go(&dir, &r, false, &mut s);
        match res {
            Err(CtlError::Usage(m)) => assert!(m.contains("DATA_PATH"), "{m}"),
            other => panic!("unexpected: {other:?}"),
        }
        assert!(!r.calls().iter().any(|c| c.starts_with("docker run")));
        assert_eq!(CtlFile::load(&dir).unwrap().unwrap().init_step, Some(4));
    }

    #[test]
    fn init_single_mode_keeps_sample_hosts_out_of_existing_env() {
        let (_t, dir) = tempdir();
        std::fs::write(
            dir.join(".env"),
            "DEPLOY_MODE=single\nPUBLIC_HOST=blog.example\n",
        )
        .unwrap();
        let r = machine(&dir, &["v0.4.2"]);
        let mut s = script(&["Single", "", "None", ""]);
        let (res, _cap) = go(&dir, &r, false, &mut s);
        res.unwrap();
        let env = env_of(&dir);
        assert_eq!(env.get("ADMIN_HOST").as_deref(), Some(""));
        assert_eq!(env.get("PAGES_HOST").as_deref(), Some(""));
        assert_eq!(env.get("PUBLIC_HOST").as_deref(), Some("blog.example"));
    }

    #[test]
    fn listening_ports_are_parsed() {
        let ss = "LISTEN 0 4096 0.0.0.0:8080 0.0.0.0:*\nLISTEN 0 511 [::]:443 [::]:*\n\
                  LISTEN 0 511 127.0.0.1:80 0.0.0.0:*\n";
        assert_eq!(busy_ports(ss), vec![443, 80]);
        assert!(busy_ports("").is_empty());
    }
}
