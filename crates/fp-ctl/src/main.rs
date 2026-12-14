//! `fpostctl`: parses arguments and maps results to exit codes; the work is in
//! the library (`fp_ctl`).
//!
//! Exit codes: `0` ok, `1` failed, `2` usage, `10` `update --check` found an
//! update. Errors print `error: …` on stderr.

use std::process::ExitCode;

use clap::{CommandFactory, Parser};
use fp_ctl::cli::Cli;
use fp_ctl::error::{CtlError, Result, exit_code};

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        None => {
            let _ = Cli::command().print_help();
            Err(CtlError::Usage("no command given".into()))
        }
        Some(_) => Err(CtlError::Failed("not implemented yet".into())),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(exit_code(&err))
        }
    }
}
