//! `fpost serve`: the web server, the background jobs and a bounded
//! shutdown.

use anyhow::Context;

use featherpost::app::{self, AppState};
use featherpost::config::Config;
use featherpost::db;

/// How long, in all, shutdown waits for the background jobs.
const SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The least time the last page views get to be written, even when the jobs
/// used up [`SHUTDOWN_WAIT`].
const LAST_WRITE: std::time::Duration = std::time::Duration::from_secs(1);

pub(crate) async fn serve(cfg: Config, database: db::Db) -> anyhow::Result<()> {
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
    let views = state.views.clone();
    let view_writer =
        featherpost::jobs::views::spawn(database.clone(), views.clone(), stop_rx.clone());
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
    // Tells an outside monitor the server is alive, when HEARTBEAT_URL is set.
    let heartbeat = state.cfg.heartbeat.as_ref().map(|config| {
        let beat = featherpost::jobs::heartbeat::Heartbeat {
            db: database.clone(),
            tmp_dir: state.cfg.tmp_dir(),
            url: String::from_utf8_lossy(config.url.expose()).into_owned(),
            every: config.every,
            pinger: std::sync::Arc::new(featherpost::services::heartbeat::HttpPinger::new()),
        };
        tracing::info!(every_s = config.every.as_secs(), "heartbeat on");
        featherpost::jobs::heartbeat::spawn(beat, stop_rx.clone())
    });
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
        ("page views", view_writer),
        ("backup job", backup_job),
    ];
    let jobs = jobs
        .into_iter()
        .chain(heartbeat.map(|h| ("heartbeat", h)))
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
    // The views of the last requests, counted after the job stopped.
    let last = featherpost::services::views::flush(&database, &views, jiff::Timestamp::now());
    match tokio::time::timeout_at(deadline.max(tokio::time::Instant::now() + LAST_WRITE), last)
        .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => tracing::warn!(%err, "the last page views could not be written"),
        Err(_) => tracing::warn!("the last page views were not written in time"),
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
