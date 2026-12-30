//! Application state and the host-aware router.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::Context;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tower::ServiceExt;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;

use crate::config::{Config, DeployMode, Site, normalize_host};
use crate::db::Db;
use crate::page_cache::{PAGE_CACHE_BYTES, PageCache};
use crate::render::admin::AdminTemplates;
use crate::security::preview;
use crate::security::rate_limit::RateLimiter;
use crate::services::backup::export::OwnedBackupParts;
use crate::services::backup::{self, BackupParts};
use crate::services::cleanup::{self, CleanupParts, CleanupSource};
use crate::services::google::GoogleEndpoints;
use crate::services::html_posts::HtmlParts;
use crate::services::notifications::{NotifyParts, NotifySource};
use crate::services::remote::drive_connect::DriveEndpoints;
use crate::services::senders::{RealSenders, Senders};
use crate::services::storage::{self, DiskUsage, Snapshot, StorageParts, StorageSource};
use crate::services::theme_store::ThemeStore;
use crate::services::themes::{self, ThemeParts};
use crate::services::views::Views;
use crate::services::{self, ClearPages};
use crate::web;
use fp_theme::Theme;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub db: Db,
    pub admin: Arc<AdminTemplates>,
    /// The active public theme; read it with [`AppState::theme`]. Swapped
    /// at runtime when the admin activates another theme.
    pub theme: Arc<RwLock<Arc<Theme>>>,
    /// The built-in theme, always loaded: the fallback when an uploaded
    /// theme fails, and its assets always resolve.
    pub builtin_theme: Arc<Theme>,
    /// The one theme kept loaded for previews (at most one), if any.
    pub preview_theme: Arc<RwLock<Option<Arc<Theme>>>>,
    /// When the admin last activated a theme (unix seconds, 0 before the
    /// first activation since start): a theme preview started earlier ends.
    pub theme_switched_at: Arc<AtomicI64>,
    /// `(theme key, template)` pairs whose render failure was already
    /// logged, so a broken template logs once, not on every request.
    pub theme_failures: Arc<Mutex<HashSet<(String, String)>>>,
    pub limiter: Arc<RateLimiter>,
    /// One-time first-run setup token, while no account exists.
    pub setup_token: Arc<Mutex<Option<String>>>,
    /// Signs preview links: derived from `SESSION_SECRET`, else random per
    /// process (local mode), so links die with a restart.
    pub preview_key: Arc<[u8; 32]>,
    /// Rendered public pages; cleared after every write.
    pub pages: Arc<PageCache>,
    /// Page views not written yet; `jobs::views` writes them.
    pub views: Arc<Views>,
    /// Wakes the media job (`jobs::media_variants`): notify it after a
    /// commit that stored media.
    pub media_jobs: Arc<tokio::sync::Notify>,
    /// The last storage snapshot (`jobs::storage`), loaded at start from
    /// the `storage_snapshot` setting.
    pub storage_snapshot: Arc<RwLock<Option<Snapshot>>>,
    /// A fixed reading instead of statvfs; tests only.
    pub disk_probe: Arc<RwLock<Option<DiskUsage>>>,
    /// Held while the disk alert rule runs: one evaluator at a time.
    pub alert_lock: Arc<tokio::sync::Mutex<()>>,
    /// Wakes the notification sender: notify it after a commit that queued
    /// email or Telegram deliveries.
    pub notify_wake: Arc<tokio::sync::Notify>,
    /// Email and Telegram senders (configured by the environment); tests
    /// put a fake in their place.
    pub senders: Arc<dyn Senders>,
    /// Wakes the cleanup runner (`jobs::cleanup`) after a run was started.
    pub cleanup_wake: Arc<tokio::sync::Notify>,
    /// Wakes the backup job ("Back up now", a settings change).
    pub backup_wake: Arc<tokio::sync::Notify>,
    /// Bytes sent by the backup run in progress.
    pub backup_progress: Arc<AtomicU64>,
    /// Set by "Back up now"; the backup job takes it.
    pub backup_manual: Arc<AtomicBool>,
    /// Google's endpoints for the Drive connection and client; tests put a
    /// local server in their place.
    pub drive_endpoints: Arc<DriveEndpoints>,
    /// Google sign-in endpoints (injectable for tests).
    pub google_endpoints: Arc<GoogleEndpoints>,
    /// The theme store; tests name a local server.
    pub theme_store: Arc<ThemeStore>,
}

impl AppState {
    /// Build the shared state, compiling the embedded admin templates. The
    /// built-in theme is active; [`AppState::start`] loads the chosen one.
    pub fn new(cfg: Config, db: Db) -> anyhow::Result<Self> {
        let admin = AdminTemplates::new().context("cannot compile admin templates")?;
        let builtin = Arc::new(Theme::load_builtin().context("cannot load the built-in theme")?);
        let preview_key = match &cfg.session_secret {
            Some(secret) => preview::derive_key(secret.expose()),
            None => preview::random_key(),
        };
        let senders = RealSenders::new(&cfg).context("cannot set up the alert senders")?;
        Ok(Self {
            cfg: Arc::new(cfg),
            db,
            admin: Arc::new(admin),
            theme: Arc::new(RwLock::new(builtin.clone())),
            builtin_theme: builtin,
            preview_theme: Arc::new(RwLock::new(None)),
            theme_switched_at: Arc::new(AtomicI64::new(0)),
            theme_failures: Arc::new(Mutex::new(HashSet::new())),
            limiter: Arc::new(RateLimiter::default()),
            setup_token: Arc::new(Mutex::new(None)),
            preview_key: Arc::new(preview_key),
            pages: Arc::new(PageCache::new(PAGE_CACHE_BYTES)),
            views: Arc::new(Views::default()),
            media_jobs: Arc::new(tokio::sync::Notify::new()),
            storage_snapshot: Arc::new(RwLock::new(None)),
            disk_probe: Arc::new(RwLock::new(None)),
            alert_lock: Arc::new(tokio::sync::Mutex::new(())),
            notify_wake: Arc::new(tokio::sync::Notify::new()),
            senders: Arc::new(senders),
            cleanup_wake: Arc::new(tokio::sync::Notify::new()),
            backup_wake: Arc::new(tokio::sync::Notify::new()),
            backup_progress: Arc::new(AtomicU64::new(0)),
            backup_manual: Arc::new(AtomicBool::new(false)),
            drive_endpoints: Arc::new(DriveEndpoints::google()),
            google_endpoints: Arc::new(GoogleEndpoints::google()),
            theme_store: Arc::new(ThemeStore::featherpost()),
        })
    }
}

#[cfg(test)]
impl AppState {
    /// Pin the disk probe to a healthy reading (10 % used), so the upload
    /// gate and the disk alerts never depend on the machine running the
    /// tests (as `tests/common` does). Tests that need another level set
    /// their own reading afterwards.
    pub(crate) fn with_healthy_disk(self) -> Self {
        *self.disk_probe.write().unwrap() = Some(crate::services::storage::DiskUsage::new(
            1_000_000_000_000,
            900_000_000_000,
        ));
        self
    }
}

impl AppState {
    /// [`AppState::new`], then load the active theme (the built-in one when
    /// the chosen theme fails to load; the failure is logged).
    pub async fn start(cfg: Config, db: Db) -> anyhow::Result<Self> {
        let tmp = cfg.tmp_dir();
        tokio::fs::create_dir_all(&tmp)
            .await
            .with_context(|| format!("cannot create {}", tmp.display()))?;
        let state = Self::new(cfg, db)?;
        let parts = state.theme_parts();
        let theme = themes::load_active(&parts)
            .await
            .context("cannot read the active theme setting")?;
        parts.set_active(theme);
        // A run cut off by the last stop is not resumed: its items already
        // done stay done; the runner starts after this.
        let interrupted = cleanup::interrupt_running(&state.db)
            .await
            .context("cannot close the interrupted cleanup runs")?;
        if interrupted > 0 {
            tracing::warn!(
                interrupted,
                "cleanup runs left running were marked interrupted"
            );
        }
        let interrupted = crate::repo::backups::interrupt_running(&state.db.write)
            .await
            .context("cannot close the interrupted backup runs")?;
        if interrupted > 0 {
            tracing::warn!(
                interrupted,
                "backup runs left running were marked interrupted"
            );
        }
        // Working files of a run, an export or an upload that was cut off.
        for dir in [
            state.cfg.backup_tmp_dir(),
            state.cfg.export_tmp_dir(),
            state.cfg.upload_tmp_dir(),
        ] {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    tracing::warn!(%err, dir = %dir.display(), "cannot remove a backup working folder")
                }
            }
        }
        backup::sync_configured_at(&state.backup_parts(), jiff::Timestamp::now())
            .await
            .context("cannot record when backups were set up")?;
        let snapshot = storage::load(&state.db).await;
        *state
            .storage_snapshot
            .write()
            .unwrap_or_else(|p| p.into_inner()) = snapshot;
        Ok(state)
    }

    /// The parts of the state the theme services work on.
    pub fn theme_parts(&self) -> ThemeParts<'_> {
        ThemeParts {
            db: &self.db,
            themes_dir: self.cfg.themes_dir(),
            active: &self.theme,
            builtin: &self.builtin_theme,
            preview: &self.preview_theme,
            switched_at: &self.theme_switched_at,
            pages: self.pages.as_ref(),
        }
    }

    /// The parts of the state the site reset works on.
    pub fn reset_parts(&self) -> crate::services::site_reset::ResetParts<'_> {
        crate::services::site_reset::ResetParts {
            db: &self.db,
            themes: self.theme_parts(),
            backup: self.backup_parts(),
            views: &self.views,
        }
    }

    /// The parts of the state the HTML post services work on.
    pub fn html_parts(&self) -> HtmlParts<'_> {
        HtmlParts {
            db: &self.db,
            pages_dir: self.cfg.pages_dir(),
            pages: self.pages.as_ref(),
        }
    }

    /// The parts of the state the About page services work on.
    pub fn about_parts(&self) -> crate::services::about::AboutParts<'_> {
        crate::services::about::AboutParts {
            db: &self.db,
            pages: self.pages.clone(),
        }
    }

    /// The parts of the state the portfolio services work on.
    pub fn portfolio_parts(&self) -> crate::services::portfolio::PortfolioParts<'_> {
        crate::services::portfolio::PortfolioParts {
            db: &self.db,
            pages_dir: self.cfg.pages_dir(),
            pages: self.pages.clone(),
        }
    }

    /// The parts of the state the import service works on, with the site's
    /// time zone (from the settings) for front matter dates.
    pub fn import_parts(
        &self,
        site_tz: jiff::tz::TimeZone,
    ) -> crate::services::import::ImportParts<'_> {
        crate::services::import::ImportParts {
            db: &self.db,
            tmp_dir: self.cfg.tmp_dir(),
            media_dir: self.cfg.media_dir(),
            pages_dir: self.cfg.pages_dir(),
            pages: self.pages.clone(),
            site_tz,
        }
    }

    /// The parts of the state the images library works on.
    pub fn library_parts(&self) -> crate::services::library::LibraryParts<'_> {
        crate::services::library::LibraryParts {
            db: &self.db,
            media_dir: self.cfg.media_dir(),
            media_jobs: self.media_jobs.as_ref(),
        }
    }

    /// The parts of the state the storage monitor works on.
    pub fn storage_parts(&self) -> StorageParts<'_> {
        StorageParts {
            db: &self.db,
            data_dir: &self.cfg.data_dir,
            media_dir: self.cfg.media_dir(),
            pages_dir: self.cfg.pages_dir(),
            database_path: &self.cfg.database_path,
            snapshot: &self.storage_snapshot,
            probe: &self.disk_probe,
            alert_lock: &self.alert_lock,
            wake: &self.notify_wake,
            senders: self.senders.as_ref(),
        }
    }

    /// The parts of the state the cleanup tools work on.
    pub fn cleanup_parts(&self) -> CleanupParts<'_> {
        CleanupParts {
            db: &self.db,
            media_dir: self.cfg.media_dir(),
            pages_dir: self.cfg.pages_dir(),
            themes_dir: self.cfg.themes_dir(),
            database_path: &self.cfg.database_path,
            pages: self.pages.as_ref(),
            wake: &self.cleanup_wake,
            decode_budget: crate::services::variants::DecodeBudget::from_mib(
                self.cfg.media_decode_budget_mib,
            ),
        }
    }

    /// The parts of the state the backup services work on.
    pub fn backup_parts(&self) -> BackupParts<'_> {
        BackupParts {
            db: &self.db,
            cfg: &self.cfg,
            wake: &self.backup_wake,
            progress: &self.backup_progress,
            manual: &self.backup_manual,
            drive: &self.drive_endpoints,
            notify: self.notify_parts(),
        }
    }

    /// The backup parts an export task owns.
    pub fn owned_backup_parts(&self) -> OwnedBackupParts {
        OwnedBackupParts {
            db: self.db.clone(),
            cfg: self.cfg.clone(),
            progress: self.backup_progress.clone(),
        }
    }

    /// The parts of the state the notification sender works on.
    pub fn notify_parts(&self) -> NotifyParts<'_> {
        NotifyParts {
            db: &self.db,
            senders: self.senders.as_ref(),
            wake: &self.notify_wake,
            admin_base: self.admin_base(),
        }
    }

    /// `https://{host}` of the admin for links sent outside (the admin
    /// host in split mode, the one host in single mode); `None` locally.
    pub fn admin_base(&self) -> Option<String> {
        self.cfg.admin_origin()
    }

    /// The data folders the maintenance job sweeps.
    pub fn data_dirs(&self) -> crate::jobs::maintenance::DataDirs {
        crate::jobs::maintenance::DataDirs {
            pages: self.cfg.pages_dir(),
            themes: self.cfg.themes_dir(),
            media: self.cfg.media_dir(),
            tmp: self.cfg.tmp_dir(),
        }
    }

    /// The active public theme.
    pub fn theme(&self) -> Arc<Theme> {
        self.theme_parts().active()
    }

    /// The theme kept loaded for previews, if any.
    pub fn preview_theme(&self) -> Option<Arc<Theme>> {
        self.theme_parts().preview()
    }

    /// Remember that `template` of theme `key` failed; `true` the first time.
    pub fn first_theme_failure(&self, key: &str, template: &str) -> bool {
        self.theme_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert((key.to_string(), template.to_string()))
    }

    /// Make a new one-time setup token and remember it (first run only).
    pub fn issue_setup_token(&self) -> String {
        let token = crate::security::tokens::random_hex();
        *self.setup_token_slot() = Some(token.clone());
        token
    }

    /// True when `token` is the current setup token.
    pub fn setup_token_matches(&self, token: &str) -> bool {
        self.setup_token_slot()
            .as_deref()
            .is_some_and(|t| crate::security::tokens::constant_time_eq(t, token))
    }

    /// Forget the setup token once setup is done.
    pub fn clear_setup_token(&self) {
        *self.setup_token_slot() = None;
    }

    fn setup_token_slot(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        // The slot holds a plain string; a poisoned lock still holds a usable value.
        self.setup_token.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl StorageSource for AppState {
    fn storage_parts(&self) -> StorageParts<'_> {
        AppState::storage_parts(self)
    }
}

impl CleanupSource for AppState {
    fn cleanup_parts(&self) -> CleanupParts<'_> {
        AppState::cleanup_parts(self)
    }
}

impl backup::BackupSource for AppState {
    fn backup_parts(&self) -> BackupParts<'_> {
        AppState::backup_parts(self)
    }
}

impl NotifySource for AppState {
    fn notify_parts(&self) -> NotifyParts<'_> {
        AppState::notify_parts(self)
    }
}

impl ClearPages for PageCache {
    fn clear_pages(&self) {
        self.clear();
    }
}

#[derive(Clone)]
struct Sites {
    cfg: Arc<Config>,
    public: Router,
    admin: Router,
    combined: Router,
    pages: Router,
    /// The portfolio's own domain.
    portfolio: Router,
    db: Db,
}

/// Build the full application router.
///
/// `/healthz` answers on every host (container health checks use `localhost`).
/// Every other request is dispatched by its `Host` header:
/// - split mode: public host → public routes only, admin host → admin routes
///   only, pages host → the files of HTML posts only;
/// - single/local mode: one host serves all three, admin under `/admin`,
///   HTML post files under `/p/`;
/// - stored images (`/media/…`) answer on the public, admin and one host,
///   never on the pages host;
/// - the portfolio's own domain, set in the admin, serves the portfolio
///   only;
/// - unknown hosts get `421 Misdirected Request`.
pub fn router(state: AppState) -> Router {
    // Previews live with the public routes only: never on the admin host.
    // Stored images carry their own headers. Nested as one service on the
    // public, admin and combined hosts (never the pages host), they own
    // every path below `/media` and sit outside the public layers (page
    // cache, theme preview, public CSP) and the admin ones (session, CSRF).
    let media = web::media::routes().with_state(state.clone());
    let public_routes = || web::public::routes(&state).merge(web::preview::routes());
    let public = public_routes()
        .with_state(state.clone())
        .nest_service(web::media::BASE_PATH, media.clone());
    // The public routes serve the site images on the combined host; the
    // admin host gets them here, outside the admin's `no-store` layer.
    let admin = web::admin::routes(&state, true)
        .merge(web::api::routes(&state))
        .merge(web::site_images::routes())
        .merge(web::fonts::routes())
        .with_state(state.clone())
        .nest_service(web::media::BASE_PATH, media.clone());
    // The pages routes carry their own isolation headers. Nested as one
    // service, they own every path below `/p` and sit outside the public
    // layers (page cache, theme preview, public CSP).
    let pages = web::pages::routes(&state).with_state(state.clone());
    let combined = public_routes()
        .with_state(state.clone())
        .merge(
            web::admin::routes(&state, false)
                .merge(web::api::routes(&state))
                .with_state(state.clone()),
        )
        .nest_service(web::pages::base_path(DeployMode::Single), pages.clone())
        .nest_service(web::media::BASE_PATH, media);

    let sites = Sites {
        cfg: state.cfg.clone(),
        public,
        admin,
        combined,
        pages,
        portfolio: web::public::portfolio::own_host_routes(&state),
        db: state.db.clone(),
    };

    Router::new()
        .route("/healthz", get(web::health::healthz))
        .route("/tls-check", get(web::tls_check::tls_check))
        .with_state(state)
        .fallback(dispatch)
        .with_state(sites)
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::REFERRER_POLICY,
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        ))
        .layer(TraceLayer::new_for_http().make_span_with(request_span))
        .layer(axum::middleware::from_fn(web::metrics::count_responses))
        // Outermost: the id exists before the request's span is made.
        .layer(axum::middleware::from_fn(request_id))
}

/// The response header that names a request, also in every log line of
/// its span: someone reporting an error can quote it.
pub const REQUEST_ID: header::HeaderName = header::HeaderName::from_static("x-request-id");

/// Give the request a fresh 16-hex-digit id (a client's own value is
/// replaced: logs must not carry what a visitor chose) and send it back.
async fn request_id(mut req: Request, next: axum::middleware::Next) -> Response {
    let id = crate::security::tokens::random_hex()[..16].to_string();
    let value = HeaderValue::from_str(&id).unwrap_or_else(|_| HeaderValue::from_static("-"));
    req.headers_mut().insert(REQUEST_ID, value.clone());
    let mut res = next.run(req).await;
    res.headers_mut().insert(REQUEST_ID, value);
    res
}

/// The span of one request, as tower-http's default (`request`, at debug
/// level, with method, URI and version), but with the token of an invite
/// or reset link or of the setup page, and Google's code, left out:
/// `RUST_LOG=debug` must not write working links or codes.
fn request_span<B>(req: &axum::http::Request<B>) -> tracing::Span {
    let id = req
        .headers()
        .get(REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-");
    // At error level, so a failure logged inside it names the request even
    // when debug logs are off; the access lines themselves stay at debug.
    tracing::error_span!(
        "request",
        id = %id,
        method = %req.method(),
        uri = %logged_uri(req.uri()),
        version = ?req.version(),
    )
}

/// `uri` as logged: the token segment of `/admin/invite/…` and
/// `/admin/reset/…` becomes `…` (what follows it is kept, their query
/// dropped; `/admin/invite/resume` carries no token); the query of
/// `/admin/setup` (its `token`) is dropped, and that of the Google callback
/// (`code`, `state`) becomes `…`.
fn logged_uri(uri: &axum::http::Uri) -> String {
    let path = uri.path();
    if path == "/admin/invite/resume" {
        return path.to_string();
    }
    for prefix in ["/admin/invite/", "/admin/reset/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            let tail = rest.find('/').map_or("", |at| &rest[at..]);
            return format!("{prefix}…{tail}");
        }
    }
    if path == "/admin/setup" {
        return path.to_string();
    }
    // Both OAuth callbacks carry a one-time code in the query.
    let callbacks = [
        "/admin/auth/google/callback",
        crate::services::backup::connect::CALLBACK_PATH,
    ];
    if callbacks.contains(&path) && uri.query().is_some() {
        return format!("{path}?…");
    }
    uri.to_string()
}

async fn dispatch(State(sites): State<Sites>, req: Request) -> Response {
    let host = request_host(&req);
    let target = match sites.cfg.classify(host.as_deref()) {
        Site::Public => sites.public,
        Site::Admin => sites.admin,
        Site::Combined => sites.combined,
        Site::Pages => sites.pages,
        // Only a host the configuration does not name costs this lookup.
        Site::Unknown if is_portfolio_host(&sites, host.as_deref()).await => sites.portfolio,
        Site::Unknown => {
            return (
                StatusCode::MISDIRECTED_REQUEST,
                "This host is not served here.\n",
            )
                .into_response();
        }
    };
    match target.oneshot(req).await {
        Ok(res) => res,
        Err(never) => match never {},
    }
}

/// Whether `host` is the portfolio's own domain.
async fn is_portfolio_host(sites: &Sites, host: Option<&str>) -> bool {
    match services::portfolio::own_host(&sites.cfg, &sites.db).await {
        Ok(own) => own.is_some() && own == host.map(normalize_host),
        Err(err) => {
            tracing::error!(%err, "cannot read the portfolio's domain");
            false
        }
    }
}

/// Host from the `Host` header, or from the URI authority (HTTP/2).
/// The request host: the `Host` header, else the URI authority (HTTP/2).
pub(crate) fn request_host(req: &Request) -> Option<String> {
    req.headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| req.uri().authority().map(|a| a.as_str().to_string()))
}

#[cfg(test)]
mod trace_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::layer::SubscriberExt;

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
    fn trace_logging_never_shows_a_link_token() {
        let token = "ab".repeat(32);
        for json in [false, true] {
            let out = Captured::default();
            let writer = out.clone();
            let fmt = tracing_subscriber::fmt::layer().with_writer(move || writer.clone());
            let requests = || {
                for path in [
                    format!("/admin/invite/{token}"),
                    format!("/admin/reset/{token}?x=1"),
                    "/admin/posts/kept-path".to_string(),
                ] {
                    let req = Request::builder().uri(path).body(()).unwrap();
                    let span = request_span(&req);
                    let _entered = span.enter();
                    tracing::debug!("inside the request");
                }
            };
            if json {
                let subscriber = tracing_subscriber::registry().with(fmt.json());
                tracing::subscriber::with_default(subscriber, requests);
            } else {
                let subscriber = tracing_subscriber::registry().with(fmt);
                tracing::subscriber::with_default(subscriber, requests);
            }
            let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
            assert!(!text.contains(&token), "{text}");
            assert!(text.contains("/admin/invite/…"), "{text}");
            assert!(text.contains("/admin/reset/…"), "{text}");
            assert!(text.contains("/admin/posts/kept-path"), "{text}");
        }
    }

    #[test]
    fn logged_paths_hide_only_link_tokens() {
        assert_eq!(
            logged_uri(&"/admin/invite/abc".parse().unwrap()),
            "/admin/invite/…"
        );
        assert_eq!(
            logged_uri(&"/admin/reset/abc?q=1".parse().unwrap()),
            "/admin/reset/…"
        );
        assert_eq!(
            logged_uri(&"/admin/users?done=role".parse().unwrap()),
            "/admin/users?done=role"
        );
        assert_eq!(
            logged_uri(&"/admin/invite".parse().unwrap()),
            "/admin/invite"
        );
        assert_eq!(
            logged_uri(&"/admin/setup?token=abc".parse().unwrap()),
            "/admin/setup"
        );
        assert_eq!(logged_uri(&"/admin/setup".parse().unwrap()), "/admin/setup");
    }

    #[test]
    fn logged_paths_hide_google_secrets() {
        let logged = |uri: &str| logged_uri(&uri.parse().unwrap());
        assert_eq!(
            logged("/admin/invite/abc123/google"),
            "/admin/invite/…/google"
        );
        assert_eq!(
            logged("/admin/invite/abc123/google?x=1"),
            "/admin/invite/…/google"
        );
        assert_eq!(logged("/admin/invite/resume"), "/admin/invite/resume");
        assert_eq!(
            logged("/admin/auth/google/callback?code=x&state=y"),
            "/admin/auth/google/callback?…"
        );
        assert_eq!(
            logged("/admin/auth/google/callback"),
            "/admin/auth/google/callback"
        );
        assert_eq!(
            logged("/admin/settings/backup/drive/callback?code=x&state=y"),
            "/admin/settings/backup/drive/callback?…"
        );
    }
}
