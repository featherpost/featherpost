use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand, ValueEnum};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Filter, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, filter::FilterExt, filter::filter_fn};

use featherpost::app::{self, AppState};
use featherpost::config::Config;
use featherpost::render::i18n::{Locale, format_bytes};
use featherpost::security::passwords::PasswordProblem;
use featherpost::services::backup::restore::{self, RestoreOptions, RestoreReport};
use featherpost::services::backup::{BackupError, Destination};
use featherpost::services::backup::{connect, restore_data, restore_fetch};
use featherpost::services::remote::Remote;
use featherpost::services::remote::archive::ArchiveRemote;
use featherpost::services::remote::drive::Drive;
use featherpost::services::remote::drive_connect::{self, DriveEndpoints};
use featherpost::services::{self, ServiceError};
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

/// `fpost restore --from`.
#[derive(Clone, Copy, ValueEnum)]
enum Source {
    Drive,
    S3,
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

/// The `restore` subcommand's arguments.
struct RestoreArgs {
    list: bool,
    snapshot: Option<String>,
    check: bool,
    force: bool,
    from: Option<Source>,
    file: Option<PathBuf>,
}

/// Run `fpost restore`; returns the exit code (0 done, 1 refused or failed).
fn restore_command(args: RestoreArgs) -> u8 {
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

async fn create_admin(database: &db::Db, username: &str, name: Option<&str>) -> anyhow::Result<()> {
    // Typed at a terminal: do not echo. Piped (scripts, `docker exec -T`): first line.
    let password = if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        rpassword::prompt_password("Password: ").context("cannot read the password")?
    } else {
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .context("cannot read the password from stdin")?;
        line
    };
    let password = password.trim_end_matches(['\r', '\n']);
    let name = name.unwrap_or_else(|| username.trim().split('@').next().unwrap_or_default());
    match services::users::create_or_reset_admin(database, username, name, password).await {
        Ok(services::users::AdminOutcome::Created) => println!("Administrator created."),
        Ok(services::users::AdminOutcome::Reset { role, disabled }) => {
            println!("Password reset; all sessions of this account were signed out.");
            for line in reset_notes(&role, disabled) {
                println!("{line}");
            }
        }
        Err(ServiceError::Password(problem)) => bail!("{}", password_message(problem)),
        Err(ServiceError::InvalidInput(key)) => bail!("{}", input_message(key)),
        Err(ServiceError::OtherAdminExists(existing)) => bail!(
            "an account already exists ({existing}); invite more people from the admin's Thành viên (Members) screen, or run create-admin with an existing username to reset its password"
        ),
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

fn password_message(problem: PasswordProblem) -> &'static str {
    match problem {
        PasswordProblem::TooShort => "the password needs at least 12 characters",
        PasswordProblem::TooLong => "the password is too long",
        PasswordProblem::TooCommon => "this password is too common; choose another",
    }
}

fn input_message(key: &str) -> &'static str {
    match key {
        "error.username" => "use 3 to 64 letters, digits and . _ - @ for the username",
        "error.display_name" => "enter a name of up to 80 characters",
        _ => "invalid input",
    }
}

/// What `create-admin` did not change on an existing account: it resets
/// the password only, so an author stays an author and a locked account
/// stays locked.
fn reset_notes(role: &str, disabled: bool) -> Vec<String> {
    let mut notes = Vec::new();
    if role != "admin" {
        notes.push(format!(
            "Note: this account is still an {role}, not an administrator; an administrator can change its role in Members (Thành viên)."
        ));
    }
    if disabled {
        notes.push(
            "Note: this account is locked and cannot sign in; an administrator can unlock it in Members (Thành viên).".to_string(),
        );
    }
    notes
}

/// How long, in all, shutdown waits for the background jobs.
const SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

async fn serve(cfg: Config, database: db::Db) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(cfg.bind_addr)
        .await
        .with_context(|| format!("cannot listen on {}", cfg.bind_addr))?;
    tracing::info!(
        addr = %cfg.bind_addr,
        mode = ?cfg.mode,
        version = env!("CARGO_PKG_VERSION"),
        "featherpost listening"
    );
    if let Some(warning) = cfg.exposure_warning() {
        tracing::warn!("{warning}");
    }
    let metrics_listener = match cfg.metrics_addr {
        Some(addr) => {
            let listener = tokio::net::TcpListener::bind(addr)
                .await
                .with_context(|| format!("cannot listen on METRICS_ADDR {addr}"))?;
            tracing::info!(%addr, "metrics listening on /metrics");
            Some(listener)
        }
        None => None,
    };

    let state = AppState::start(cfg, database.clone()).await?;
    tokio::task::spawn_blocking(featherpost::security::passwords::warm_up)
        .await
        .context("cannot prepare password hashing")?;
    if featherpost::services::auth::needs_setup(&database).await? {
        let token = state.issue_setup_token();
        tracing::warn!("first-run setup: open /admin/setup?token={token} on the admin host");
    }
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let scheduler =
        featherpost::jobs::scheduler::spawn(database.clone(), state.pages.clone(), stop_rx.clone());
    // It starts on the rows left pending (a v0.2 upgrade, a restart).
    let media_jobs = featherpost::jobs::media_variants::spawn(
        database.clone(),
        state.cfg.media_dir(),
        featherpost::services::variants::DecodeBudget::from_mib(state.cfg.media_decode_budget_mib),
        state.pages.clone(),
        state.media_jobs.clone(),
        stop_rx.clone(),
    );
    let storage = featherpost::jobs::storage::spawn(state.clone(), stop_rx.clone());
    // It starts on the deliveries left pending (a restart).
    let notify = featherpost::jobs::notify::spawn(state.clone(), stop_rx.clone());
    // Asks GitHub only while Settings › System has the daily check on.
    let update_check = featherpost::jobs::update_check::spawn(state.clone(), stop_rx.clone());
    // Runs left `running` were marked interrupted by `AppState::start`.
    let cleanup = featherpost::jobs::cleanup::spawn(
        state.clone(),
        state.cleanup_wake.clone(),
        stop_rx.clone(),
    );
    // Scheduled and manual backups, the weekly restore check, backup alerts.
    let backup_job = featherpost::jobs::backup::spawn(state.clone(), stop_rx.clone());
    let dirs = state.data_dirs();
    let mut stopping = stop_rx.clone();
    let metrics = metrics_listener.map(|listener| {
        let mut stop = stop_rx.clone();
        let router = featherpost::web::metrics::router(state.clone());
        tokio::spawn(async move {
            let served = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    // An error means the sender is gone: stopping either way.
                    let _ = stop.wait_for(|stop| *stop).await;
                })
                .await;
            if let Err(err) = served {
                tracing::error!(error = %err, "metrics listener stopped");
            }
        })
    });
    let maintenance =
        featherpost::jobs::maintenance::spawn(database.clone(), dirs, state.clone(), stop_rx);
    // The jobs get the stop signal with the server, not after its
    // connections drained, so both wind down at once.
    let stop_tx = std::sync::Arc::new(stop_tx);
    let stop_on_signal = stop_tx.clone();
    let serving = axum::serve(
        listener,
        app::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        // An error only means every job already stopped (no receiver left).
        let _ = stop_on_signal.send(true);
    })
    .into_future();
    // A slow client (a large upload) must not hold the drain open until
    // the container is killed: open requests get SHUTDOWN_WAIT.
    let served = tokio::select! {
        served = serving => served.context("server error"),
        () = async {
            // An error means the sender is gone: stopping either way.
            let _ = stopping.wait_for(|stop| *stop).await;
            tokio::time::sleep(SHUTDOWN_WAIT).await;
        } => {
            tracing::warn!(wait_s = SHUTDOWN_WAIT.as_secs(), "open requests cut off at shutdown");
            Ok(())
        }
    };

    // Already sent on a signal; this covers a server that stopped on its own.
    let _ = stop_tx.send(true);
    // One deadline for every job together, not 5 s each: `docker stop`
    // kills the process 10 s after its signal, and the database must be
    // closed before that.
    //
    // A cleanup item or a picture in progress finishes first (a cut-off
    // row is retried, a run left `running` is marked interrupted at the
    // next start). A backup or restore check is not cut off by the stop
    // signal; if it outlasts the deadline, the process exits under it and
    // the next start marks its row interrupted and empties its folder.
    let deadline = tokio::time::Instant::now() + SHUTDOWN_WAIT;
    let jobs = [
        ("scheduler", scheduler),
        ("maintenance", maintenance),
        ("storage monitor", storage),
        ("notification sender", notify),
        ("update check", update_check),
        ("cleanup runner", cleanup),
        ("media job", media_jobs),
        ("backup job", backup_job),
    ];
    let jobs = jobs
        .into_iter()
        .chain(metrics.map(|m| ("metrics listener", m)));
    for (name, job) in jobs {
        if tokio::time::timeout_at(deadline, job).await.is_err() {
            tracing::warn!(
                job = name,
                wait_s = SHUTDOWN_WAIT.as_secs(),
                "a job did not stop in time"
            );
        }
    }
    served?;

    // A backup that outlasted the wait above still holds a connection:
    // `close` may wait for it. That is acceptable: SQLite is crash-safe, and
    // if the process is killed meanwhile the next start marks the run
    // interrupted and empties its working folder.
    database.close().await;
    tracing::info!("shut down cleanly");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        // No handler means no Ctrl-C; SIGTERM below still stops the server.
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutdown signal received");
}

/// `LOG_FORMAT=json` for machine-readable logs (default in Docker), otherwise human-readable.
/// `default` is the filter when `RUST_LOG` is not set.
fn init_tracing(default: &str) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    let json = std::env::var("LOG_FORMAT").is_ok_and(|v| v.eq_ignore_ascii_case("json"));
    tracing_subscriber::registry()
        .with(log_layer(json, std::io::stdout).with_filter(log_filter(filter)))
        .init();
}

/// The log output, as text or JSON lines, written to `writer`.
fn log_layer<S, W>(json: bool, writer: W) -> Box<dyn Layer<S> + Send + Sync>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let layer = tracing_subscriber::fmt::layer().with_writer(writer);
    if json {
        layer.json().boxed()
    } else {
        layer.boxed()
    }
}

/// `RUST_LOG`'s filter, then a cap that no `RUST_LOG` can lift: the HTTP
/// client used for Telegram logs the request URL (`…/bot<token>/…`) and
/// the raw bytes it sends at debug and trace level, so its targets
/// (`ureq`, `ureq_proto`) only ever log at info and above. Without the
/// cap, `RUST_LOG=trace` would print the bot token.
fn log_filter<S>(filter: EnvFilter) -> impl Filter<S> + Send + Sync + 'static
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    filter.and(filter_fn(|meta| {
        let target = meta.target();
        let sender = ["ureq", "ureq_proto"].iter().any(|crate_name| {
            target == *crate_name || target.starts_with(&format!("{crate_name}::"))
        });
        !sender || *meta.level() <= tracing::Level::INFO
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn create_admin_says_what_a_reset_left_unchanged() {
        assert!(reset_notes("admin", false).is_empty());
        let notes = reset_notes("author", true);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("still an author"), "{notes:?}");
        assert!(notes[1].contains("locked"), "{notes:?}");
        assert!(reset_notes("editor", false)[0].contains("still an editor"));
    }

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn trace_logging_never_shows_the_telegram_request() {
        for json in [false, true] {
            let out = Captured::default();
            let writer = out.clone();
            let filter = EnvFilter::new("trace,ureq=trace,ureq::run=trace,ureq_proto=trace");
            let subscriber = tracing_subscriber::registry()
                .with(log_layer(json, move || writer.clone()).with_filter(log_filter(filter)));
            tracing::subscriber::with_default(subscriber, || {
                tracing::debug!(target: "ureq::run", "POST https://api.telegram.org/bot123:ABC/x");
                tracing::trace!(target: "ureq_proto::util", "bot123:ABC");
                tracing::trace!(target: "ureq", "bot123:ABC");
                tracing::info!(target: "ureq::run", "kept-info");
                tracing::trace!(target: "featherpost::jobs", "kept-trace");
                tracing::trace!(target: "ureqx", "kept-other");
            });
            let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
            assert!(!text.contains("123:ABC"), "{text}");
            for kept in ["kept-info", "kept-trace", "kept-other"] {
                assert!(text.contains(kept), "{kept}: {text}");
            }
        }
    }
}
