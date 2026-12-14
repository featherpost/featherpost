//! `fpost`: the command line. Parses the arguments and runs a subcommand;
//! the larger ones live in `cli/`.

mod cli;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};

use cli::create_admin::create_admin;
use cli::logging::init_tracing;
use cli::restore::{RestoreArgs, Source, restore_command};
use cli::serve::serve;
use featherpost::config::Config;
use featherpost::services::backup::restore_data;
use featherpost::{db, healthcheck};
use fp_theme::report::{Input, check_path, write_report};

/// Featherpost: a lightweight, self-hosted blog engine.
#[derive(Parser)]
#[command(name = "fpost", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the web server (default).
    Serve,
    /// Apply pending database migrations and exit.
    Migrate,
    /// Exit 0 if the local server answers `GET /healthz` with 200 (for Docker HEALTHCHECK).
    Healthcheck,
    /// Create the first account (an administrator), or reset the password of
    /// an existing account of any role. Reads the password from the first
    /// line of stdin. More people join through invite links (Thành viên).
    CreateAdmin {
        /// Account name used to sign in: 3 to 64 letters, digits and `. _ - @`.
        #[arg(long)]
        username: String,
        /// Display name; defaults to the account name (before any `@`).
        #[arg(long)]
        name: Option<String>,
    },
    /// Theme tools. They need no configuration or database.
    Theme {
        #[command(subcommand)]
        command: ThemeCommand,
    },
    /// Restore the blog from a backup into this data folder (stop the
    /// server first). Exits 0 when done, 1 when refused or failed, 2 on a
    /// usage error.
    Restore {
        /// Print the backups (stamp, local time, size, encrypted) and exit.
        /// Like `--check`, it writes nothing in the data folder except its
        /// own temporary folder under `tmp/` (removed afterwards) and
        /// `secrets/drive.json` when Google Drive has no saved connection
        /// and the sign-in runs first.
        #[arg(long, conflicts_with_all = ["snapshot", "check", "force"])]
        list: bool,
        /// The stamp of the backup to use, as `--list` prints it; the
        /// newest by default.
        #[arg(long, value_name = "STAMP")]
        snapshot: Option<String>,
        /// Download and verify the backup (every pack's SHA-256, hashed as
        /// it streams; the database) without writing to the data folder,
        /// except its own temporary folder under `tmp/` (removed afterwards)
        /// and `secrets/drive.json` when the Google Drive sign-in runs first.
        #[arg(long, conflicts_with = "force")]
        check: bool,
        /// Move the database and the media, pages and themes folders into
        /// `pre-restore-<stamp>/` first, instead of refusing.
        #[arg(long)]
        force: bool,
        /// Where the backups are, when both are set up (default: S3 when its
        /// variables are set, else Google Drive).
        #[arg(long, value_enum)]
        from: Option<Source>,
        /// Restore from a downloaded copy (`featherpost-<stamp>.zip`, from
        /// the admin's Storage page) instead of a destination. It holds one
        /// backup; the backup chain is reset afterwards, so the next backup
        /// to Google Drive or S3 sends every file once.
        #[arg(long, value_name = "PATH", conflicts_with_all = ["from", "list", "snapshot"])]
        file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ThemeCommand {
    /// Check a theme folder or zip exactly as the admin's upload would.
    /// Exits 0 when it passes, 1 when it would be refused (or, with
    /// `--strict`, has a warning), 2 when the path cannot be read.
    Check {
        /// A theme folder (checked as the zip it would pack to) or a `.zip`.
        path: PathBuf,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Treat warnings as failures.
        #[arg(long)]
        strict: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Command::Serve);
    // Before any configuration, tracing or runtime: theme commands run with
    // any (or no) environment.
    if let Command::Theme { command } = command {
        return ExitCode::from(theme(command));
    }
    if let Command::Restore {
        list,
        snapshot,
        check,
        force,
        from,
        file,
    } = command
    {
        let opts = RestoreArgs {
            list,
            snapshot,
            check,
            force,
            from,
            file,
        };
        return ExitCode::from(restore_command(opts));
    }
    match run(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

/// Run a theme command; returns the exit code (0 pass, 1 refused, 2 usage
/// or I/O).
fn theme(command: ThemeCommand) -> u8 {
    match command {
        ThemeCommand::Check { path, json, strict } => {
            let label = path.display().to_string();
            let report = match Input::from_path(&path).and_then(|input| check_path(&input, &label))
            {
                Ok(report) => report,
                Err(err) => {
                    eprintln!("error: {err}");
                    return 2;
                }
            };
            // A closed pipe (`| head -1`) is quiet; the verdict stands.
            if let Err(err) = write_report(&mut std::io::stdout().lock(), &report, json) {
                eprintln!("error: cannot write the report: {err}");
                return 2;
            }
            report.exit_code(strict)
        }
    }
}

fn run(command: Command) -> anyhow::Result<()> {
    let cfg = Config::from_env()?;

    if let Command::Healthcheck = command {
        return healthcheck::run(cfg.bind_addr);
    }

    // While these run, `fpost restore` cannot take the data folder; while a
    // restore runs, they do not start.
    let _serve_lock = match command {
        Command::Serve | Command::Migrate | Command::CreateAdmin { .. } => {
            Some(restore_data::lock_for_serve(&cfg.data_dir)?)
        }
        _ => None,
    };
    // One server per data folder.
    let _single_server = match command {
        Command::Serve => Some(restore_data::lock_single_server(&cfg.data_dir)?),
        _ => None,
    };
    init_tracing("info,tower_http=info,sqlx=warn");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cfg.worker_threads)
        .enable_all()
        .build()
        .context("cannot start async runtime")?;

    runtime.block_on(async move {
        let backups = cfg.data_dir.join("backups");
        let database = db::open(&cfg.database_path, &backups).await?;
        match command {
            Command::Migrate => {
                tracing::info!("migrations applied");
                database.close().await;
                Ok(())
            }
            Command::Serve => serve(cfg, database).await,
            Command::CreateAdmin { username, name } => {
                let result = create_admin(&database, &username, name.as_deref()).await;
                database.close().await;
                result
            }
            Command::Healthcheck | Command::Theme { .. } | Command::Restore { .. } => {
                unreachable!()
            }
        }
    })
}
