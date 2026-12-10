//! `fptk`: the Featherpost theme kit. Parses arguments and maps results to
//! exit codes; the work is in the library (`fp_theme_kit`, `fp_theme`).
//!
//! Exit codes for every command: `0` pass (warnings allowed unless
//! `--strict`), `1` theme refused (or `--strict` with a warning), `2` usage
//! or I/O. Reports go to stdout; I/O problems print `error: …` on stderr.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use fp_theme::report::{Input, Report, check_path, write_report};
use fp_theme_kit::VERSION;
use fp_theme_kit::pack::{PackError, pack, size};
use fp_theme_kit::starter::new_theme;

#[derive(Parser)]
#[command(name = "fp-theme-kit", bin_name = "fptk", version = VERSION)]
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
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    ExitCode::from(match cli.command {
        Command::New { dir, name } => new_command(dir, name),
        Command::Check { path, json, strict } => check(path, json, strict),
        Command::Pack { dir, out, force } => pack_command(dir, out, force),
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
            let text = format!("Created the theme {name} in {shown}\n\nNext:\n{cd}  fptk dev .\n");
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
