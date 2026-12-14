//! `fpostctl`: parses arguments and maps results to exit codes; the work is in
//! the library (`fp_ctl`).
//!
//! Exit codes: `0` ok, `1` failed, `2` usage, `10` `update --check` found an
//! update. Errors print `error: …` on stderr.

use std::process::ExitCode;

use clap::{CommandFactory, Parser};
use fp_ctl::cli::{Cli, Command, ConfigCmd};
use fp_ctl::commands::{Ctx, config, init, restore, service, status};
use fp_ctl::error::{CtlError, Result, exit_code};
use fp_ctl::runner::SystemRunner;
use fp_ctl::ui::{Mode, Ui};

/// Runs the command; the value is the process exit code.
fn run(cli: Cli) -> Result<u8> {
    let Some(command) = cli.command else {
        let _ = Cli::command().print_help();
        return Err(CtlError::Usage("no command given".into()));
    };
    if !matches!(
        command,
        Command::Status
            | Command::Versions
            | Command::Logs { .. }
            | Command::Start
            | Command::Stop
            | Command::Restart
            | Command::Run { .. }
            | Command::Snapshot
            | Command::Snapshots
            | Command::Restore { .. }
            | Command::Config(_)
            | Command::Init { .. }
    ) {
        return Err(CtlError::Failed("not implemented yet".into()));
    }
    if cli.host.is_some() {
        return Err(CtlError::Failed("--host is not implemented yet".into()));
    }
    let mut ui = Ui::new(Mode::detect(cli.json), cli.yes);
    let mut ctx = Ctx {
        dir: cli.dir,
        r: &SystemRunner,
        ui: &mut ui,
        dry_run: cli.dry_run,
    };
    match command {
        Command::Status => status::run(&mut ctx)?,
        Command::Versions => status::versions(&mut ctx)?,
        Command::Logs {
            follow,
            errors,
            since,
            caddy,
        } => service::logs(&mut ctx, follow, errors, since.as_deref(), caddy)?,
        Command::Start => service::start(&mut ctx)?,
        Command::Stop => service::stop(&mut ctx)?,
        Command::Restart => service::restart(&mut ctx)?,
        Command::Run { args } => {
            let code = service::run(&mut ctx, &args)?;
            return Ok(exit_byte(code));
        }
        Command::Snapshot => service::snapshot(&mut ctx)?,
        Command::Snapshots => service::snapshots(&mut ctx)?,
        Command::Restore {
            snapshot,
            file,
            from,
        } => restore::run(&mut ctx, snapshot, file, from)?,
        Command::Config(ConfigCmd::Check) => config::check(&mut ctx)?,
        Command::Init {
            print_proxy_config: true,
            ..
        } => config::print_proxy_config(&mut ctx)?,
        Command::Init { force, .. } => init::run(&mut ctx, force)?,
        _ => unreachable!("filtered above"),
    }
    Ok(0)
}

/// A child's exit code as a process exit code.
fn exit_byte(code: i32) -> u8 {
    if code < 0 { 1 } else { code.min(255) as u8 }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(exit_code(&err))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::exit_byte;

    #[test]
    fn child_codes_map_to_exit_bytes() {
        assert_eq!(exit_byte(-1), 1);
        assert_eq!(exit_byte(0), 0);
        assert_eq!(exit_byte(3), 3);
        assert_eq!(exit_byte(300), 255);
    }
}
