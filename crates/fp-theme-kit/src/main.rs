//! `fpost-theme`: the Featherpost theme kit. Parses arguments and maps results to
//! exit codes; the work is in the library (`fp_theme_kit`, `fp_theme`).
//!
//! Exit codes for every command: `0` pass (warnings allowed unless
//! `--strict`), `1` theme refused (or `--strict` with a warning), `2` usage
//! or I/O. Reports go to stdout; I/O problems print `error: …` on stderr.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use fp_theme::SiteLanguage;
use fp_theme::report::{Input, Report, check_path, write_report};
use fp_theme_kit::VERSION;
use fp_theme_kit::dev::{DevOptions, router, say};
use fp_theme_kit::pack::{PackError, pack, size};
use fp_theme_kit::starter::new_theme;

#[derive(Parser)]
#[command(name = "fpost-theme", version = VERSION)]
#[command(about = "Start, check and pack Featherpost themes with the admin's own rules")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write the starter theme into a new folder.
    New {
        /// The folder to create (it may exist if it is empty).
        dir: PathBuf,
        /// The theme's name (default: the folder's name).
        #[arg(long)]
        name: Option<String>,
    },
    /// Check a theme folder or zip as the admin upload would.
    Check {
        /// A theme folder or a `.zip` file.
        path: PathBuf,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Treat warnings as errors (exit 1).
        #[arg(long)]
        strict: bool,
    },
    /// Check a theme folder, then write it as `<name>-<version>.zip`.
    Pack {
        /// The theme folder.
        dir: PathBuf,
        /// A folder to write into (default: the current one), or a path
        /// ending in `.zip`.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Replace an existing zip.
        #[arg(long)]
        force: bool,
    },
    /// Preview every sample page of a theme folder; reloads on change.
    Dev {
        /// The theme folder.
        dir: PathBuf,
        /// The address to listen on (port 0 picks a free one).
        #[arg(long, default_value = "127.0.0.1:4000")]
        bind: String,
        /// The sample site's language at start.
        #[arg(long, value_enum, default_value_t = Lang::En)]
        lang: Lang,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Lang {
    En,
    Vi,
}

/// How often `dev` looks at the folder again, at most.
const DEV_POLL: Duration = Duration::from_millis(250);

fn main() -> ExitCode {
    let cli = Cli::parse();
    ExitCode::from(match cli.command {
        Command::New { dir, name } => new_command(dir, name),
        Command::Check { path, json, strict } => check(path, json, strict),
        Command::Pack { dir, out, force } => pack_command(dir, out, force),
        Command::Dev { dir, bind, lang } => dev_command(dir, bind, lang),
    })
}

fn dev_command(dir: PathBuf, bind: String, lang: Lang) -> u8 {
    match Input::from_path(&dir) {
        Ok(Input::Folder(_)) => {}
        Ok(Input::Zip(_)) => {
            eprintln!(
                "error: {}: dev takes a theme folder, not a zip",
                dir.display()
            );
            return 2;
        }
        Err(err) => {
            eprintln!("error: {err}");
            return 2;
        }
    }
    // Bound and checked before the runtime starts: the first check walks,
    // packs and renders the theme, which is blocking work.
    let listener = match std::net::TcpListener::bind(bind.as_str())
        .and_then(|l| l.set_nonblocking(true).map(|()| l))
    {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("error: cannot listen on {bind}: {err}");
            return 2;
        }
    };
    let bound = match listener.local_addr() {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("error: cannot listen on {bind}: {err}");
            return 2;
        }
    };
    let language = match lang {
        Lang::En => SiteLanguage::En,
        Lang::Vi => SiteLanguage::Vi,
    };
    let (app, banner) = router(DevOptions {
        dir,
        language,
        poll: DEV_POLL,
        bound,
    });
    say(&banner.to_string());
    if let Some(error) = banner.error() {
        say(error);
    }
    if !bound.ip().is_loopback() {
        eprintln!("warning: listening on {bound}: anyone on the network can see this preview");
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("error: cannot start the server: {err}");
            return 2;
        }
    };
    runtime.block_on(async move {
        let listener = match tokio::net::TcpListener::from_std(listener) {
            Ok(listener) => listener,
            Err(err) => {
                eprintln!("error: cannot listen on {bound}: {err}");
                return 2;
            }
        };
        let shutdown = async {
            // No handler means no Ctrl-C; the kit is stopped another way then.
            let _ = tokio::signal::ctrl_c().await;
        };
        match axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await
        {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("error: the server stopped: {err}");
                2
            }
        }
    })
}

fn new_command(dir: PathBuf, name: Option<String>) -> u8 {
    match new_theme(&dir, name.as_deref()) {
        Ok(name) => {
            let shown = dir.display().to_string();
            let cd = if dir == Path::new(".") {
                String::new()
            } else if shown.contains(char::is_whitespace) {
                format!("  cd \"{shown}\"\n")
            } else {
                format!("  cd {shown}\n")
            };
            let text =
                format!("Created the theme {name} in {shown}\n\nNext:\n{cd}  fpost-theme dev .\n");
            match write_quietly(text.as_bytes()) {
                Ok(()) => 0,
                Err(err) => {
                    eprintln!("error: cannot write to stdout: {err}");
                    2
                }
            }
        }
        Err(err) => {
            eprintln!("error: {err}");
            err.exit_code()
        }
    }
}

fn check(path: PathBuf, json: bool, strict: bool) -> u8 {
    let label = path.display().to_string();
    let report = match Input::from_path(&path).and_then(|input| check_path(&input, &label)) {
        Ok(report) => report,
        Err(err) => {
            eprintln!("error: {err}");
            return 2;
        }
    };
    match print_report(&report, json) {
        Ok(()) => report.exit_code(strict),
        Err(code) => code,
    }
}

fn pack_command(dir: PathBuf, out: Option<PathBuf>, force: bool) -> u8 {
    match pack(&dir, out.as_deref(), force) {
        Ok(packed) => {
            let line = format!(
                "Wrote {} ({}, sha256 {})\n",
                packed.path.display(),
                size(packed.bytes),
                packed.sha256
            );
            match write_quietly(line.as_bytes()) {
                Ok(()) => 0,
                Err(err) => {
                    eprintln!("error: cannot write to stdout: {err}");
                    2
                }
            }
        }
        Err(PackError::Refused(report)) => match print_report(&report, false) {
            Ok(()) => 1,
            Err(code) => code,
        },
        Err(err) => {
            eprintln!("error: {err}");
            err.exit_code()
        }
    }
}

/// The report on stdout; a closed pipe is quiet, any other failure is `2`.
fn print_report(report: &Report, json: bool) -> Result<(), u8> {
    write_report(&mut std::io::stdout().lock(), report, json).map_err(|err| {
        eprintln!("error: cannot write the report: {err}");
        2
    })
}

/// `bytes` on stdout, ignoring a reader that went away.
fn write_quietly(bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    match out.write_all(bytes).and_then(|()| out.flush()) {
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn version_contains_the_contract() {
        let version = Cli::command().get_version().unwrap().to_string();
        assert!(version.contains(fp_theme::CONTRACT_VERSION));
        assert!(version.ends_with(&format!("(theme contract {})", fp_theme::CONTRACT_VERSION)));
    }
}
