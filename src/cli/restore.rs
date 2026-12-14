//! `fpost restore`: list, check or restore a backup from S3, Google Drive
//! or a downloaded copy.

use std::path::PathBuf;

use clap::ValueEnum;

use featherpost::config::Config;
use featherpost::render::i18n::{Locale, format_bytes};
use featherpost::services::backup::restore::{self, RestoreOptions, RestoreReport};
use featherpost::services::backup::{BackupError, Destination};
use featherpost::services::backup::{connect, restore_data, restore_fetch};
use featherpost::services::remote::Remote;
use featherpost::services::remote::archive::ArchiveRemote;
use featherpost::services::remote::drive::Drive;
use featherpost::services::remote::drive_connect::{self, DriveEndpoints};

use super::logging::init_tracing;

/// `fpost restore --from`.
#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Source {
    Drive,
    S3,
}

/// The `restore` subcommand's arguments.
pub(crate) struct RestoreArgs {
    pub(crate) list: bool,
    pub(crate) snapshot: Option<String>,
    pub(crate) check: bool,
    pub(crate) force: bool,
    pub(crate) from: Option<Source>,
    pub(crate) file: Option<PathBuf>,
}

/// Run `fpost restore`; returns the exit code (0 done, 1 refused or failed).
pub(crate) fn restore_command(args: RestoreArgs) -> u8 {
    let cfg = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("error: {err:#}");
            return 1;
        }
    };
    // Only warnings: the command prints its own progress.
    init_tracing("warn");
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cfg.worker_threads)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("error: cannot start async runtime: {err}");
            return 1;
        }
    };
    match runtime.block_on(restore_run(&cfg, args)) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("error: {err}");
            1
        }
    }
}

/// What a restore error says on the terminal.
fn restore_message(err: &BackupError) -> String {
    match err {
        BackupError::Passphrase => {
            "wrong passphrase, or the backup was not made with this key".to_string()
        }
        BackupError::PackMissing => {
            "a pack the backup needs is missing at the destination".to_string()
        }
        BackupError::Io(text) => text.clone(),
        other => other.to_string(),
    }
}

async fn restore_run(cfg: &Config, args: RestoreArgs) -> Result<(), String> {
    let destination = match args.from {
        Some(Source::S3) => Destination::S3,
        Some(Source::Drive) => Destination::Drive,
        None if cfg.backup.s3.is_some() => Destination::S3,
        None => Destination::Drive,
    };
    // An existing blog is refused before any sign-in, download or prompt.
    if !args.list && !args.check && !args.force {
        restore_data::refuse_existing(cfg).map_err(|err| restore_message(&err))?;
    }
    let remote: Box<dyn Remote> = match &args.file {
        Some(path) => Box::new(ArchiveRemote::open(path).map_err(|err| restore_message(&err))?),
        None => open_restore_remote(cfg, destination)?,
    };
    let remote = remote.as_ref();

    // The passphrase: the variable, else typed at a terminal when the
    // backup is encrypted.
    let env_passphrase = match &cfg.backup.passphrase {
        Some(secret) => Some(
            String::from_utf8(secret.expose().to_vec())
                .map_err(|_| restore_message(&BackupError::Passphrase))?,
        ),
        None => None,
    };
    let typed = env_passphrase.is_none();
    let passphrase = match env_passphrase {
        Some(passphrase) => Some(passphrase),
        None => {
            let encrypted = match restore_fetch::chosen(remote, args.snapshot.as_deref()) {
                Ok(entry) => entry.name.ends_with(".age"),
                // `--list` shows an empty destination; the rest report it.
                Err(_) if args.list => false,
                Err(err) => return Err(restore_message(&err)),
            };
            if !encrypted {
                None
            } else if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                Some(
                    rpassword::prompt_password("Backup passphrase: ")
                        .map_err(|err| format!("cannot read the passphrase: {err}"))?,
                )
            } else if args.list {
                None
            } else {
                return Err("the backup is encrypted: set BACKUP_PASSPHRASE, or run the command in a terminal to type it".into());
            }
        }
    };

    let opts = RestoreOptions {
        list: args.list,
        snapshot: args.snapshot,
        check: args.check,
        force: args.force,
        destination,
        from_file: args.file.is_some(),
    };
    if !opts.list && !opts.check {
        let source = match &args.file {
            Some(path) => path.display().to_string(),
            None => destination_label(destination).to_string(),
        };
        println!("Restoring from {source} into {}...", cfg.data_dir.display());
    }
    let report = restore::restore(cfg, remote, passphrase.as_deref(), &opts)
        .await
        .map_err(|err| restore_message(&err))?;
    match report {
        RestoreReport::Listed(backups) => {
            if backups.is_empty() {
                println!("No backups at {}.", destination_label(destination));
            } else {
                println!(
                    "{:<18}{:<25}{:>10}  ENCRYPTED",
                    "STAMP", "LOCAL TIME", "SIZE"
                );
            }
            for b in backups {
                let encrypted = match (b.encrypted, b.readable) {
                    (false, _) => "no",
                    (true, true) => "yes",
                    (true, false) if passphrase.is_some() => "yes (another passphrase)",
                    (true, false) => "yes",
                };
                println!(
                    "{:<18}{:<25}{:>10}  {encrypted}",
                    b.stamp,
                    local_time(&b.stamp),
                    format_bytes(Locale::En, b.size)
                );
            }
        }
        RestoreReport::Checked {
            stamp,
            posts,
            files,
        } => {
            println!(
                "Backup {stamp} ({}) passed the check: {posts} {}, {files} {}, every pack's SHA-256 verified.",
                local_time(&stamp),
                plural(posts, "post"),
                plural(files as i64, "file")
            );
        }
        RestoreReport::Restored {
            stamp,
            posts,
            files,
            bytes,
            moved_to,
        } => {
            println!("Restored backup {stamp} ({}).", local_time(&stamp));
            println!(
                "{posts} {}, {files} {}, {}.",
                plural(posts, "post"),
                plural(files as i64, "file"),
                format_bytes(Locale::En, bytes)
            );
            if let Some(dir) = moved_to {
                println!("The previous data was moved to {}.", dir.display());
            }
            if typed && passphrase.is_some() {
                println!(
                    "Set BACKUP_PASSPHRASE to this passphrase before starting the blog, or the next backup starts a new, unencrypted chain."
                );
            }
            println!("Start the blog with `fpost serve`.");
        }
    }
    Ok(())
}

fn plural(n: i64, word: &str) -> String {
    if n == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

fn destination_label(d: Destination) -> &'static str {
    match d {
        Destination::Drive => "Google Drive",
        Destination::S3 => "S3",
    }
}

/// A stamp in this machine's time zone (`2026-12-12 16:02 +07`).
fn local_time(stamp: &str) -> String {
    restore_fetch::stamp_time(stamp)
        .map(|t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M %:z")
                .to_string()
        })
        .unwrap_or_default()
}

/// The destination client for a restore. Drive without a saved connection
/// starts the paste-back sign-in. Debug builds read the backups from the
/// folder `FPOST_TEST_REMOTE_DIR` instead, for the tests.
fn open_restore_remote(cfg: &Config, d: Destination) -> Result<Box<dyn Remote>, String> {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("FPOST_TEST_REMOTE_DIR") {
        return Ok(Box::new(
            featherpost::services::remote::test_support::FsRemote::new(dir.into()),
        ));
    }
    match d {
        Destination::S3 => {
            let s3 = cfg.backup.s3.as_ref().ok_or(
                "S3 is not set up: set BACKUP_S3_ENDPOINT, BACKUP_S3_BUCKET, BACKUP_S3_ACCESS_KEY and BACKUP_S3_SECRET_KEY",
            )?;
            Ok(Box::new(featherpost::services::remote::s3::S3::new(s3)))
        }
        Destination::Drive => {
            let client = cfg.google.clone().ok_or(
                "no backup place is set up: set the BACKUP_S3_* variables, or GOOGLE_CLIENT_ID and GOOGLE_CLIENT_SECRET for Google Drive",
            )?;
            let ep = DriveEndpoints::google();
            let saved =
                drive_connect::load_token(&cfg.secrets_dir()).map_err(|err| format!("{err:#}"))?;
            let token = match saved {
                Some(token) => token,
                None => {
                    let mut read_line = || {
                        let mut line = String::new();
                        std::io::stdin().read_line(&mut line)?;
                        Ok(line)
                    };
                    let mut print = |line: &str| println!("{line}");
                    connect::drive_paste_flow(cfg, &ep, &mut read_line, &mut print)
                        .map_err(|err| restore_message(&err))?
                }
            };
            Ok(Box::new(Drive::new(ep, client, token)))
        }
    }
}
