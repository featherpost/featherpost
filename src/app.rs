//! Application state and the host-aware router.

use std::sync::{Arc, Mutex};

use anyhow::Context;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tower::ServiceExt;
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;

use crate::config::{Config, Site};
use crate::db::Db;
use crate::page_cache::{PAGE_CACHE_BYTES, PageCache};
use crate::render::admin::AdminTemplates;
use crate::render::theme::Theme;
use crate::security::preview;
use crate::security::rate_limit::RateLimiter;
use crate::web;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub db: Db,
    pub admin: Arc<AdminTemplates>,
    /// The public theme (the built-in default theme in M5).
    pub theme: Arc<Theme>,
    pub limiter: Arc<RateLimiter>,
    /// One-time first-run setup token, while no account exists.
    pub setup_token: Arc<Mutex<Option<String>>>,
    /// Signs preview links: derived from `SESSION_SECRET`, else random per
    /// process (local mode), so links die with a restart.
    pub preview_key: Arc<[u8; 32]>,
    /// Rendered public pages; cleared after every write.
    pub pages: Arc<PageCache>,
}

impl AppState {
    /// Build the shared state, compiling the embedded admin templates.
    pub fn new(cfg: Config, db: Db) -> anyhow::Result<Self> {
        let admin = AdminTemplates::new().context("cannot compile admin templates")?;
        let theme = Theme::load_builtin().context("cannot load the built-in theme")?;
        let preview_key = match &cfg.session_secret {
            Some(secret) => preview::derive_key(secret.expose()),
            None => preview::random_key(),
        };
        Ok(Self {
            cfg: Arc::new(cfg),
            db,
            admin: Arc::new(admin),
            theme: Arc::new(theme),
            limiter: Arc::new(RateLimiter::default()),
            setup_token: Arc::new(Mutex::new(None)),
            preview_key: Arc::new(preview_key),
            pages: Arc::new(PageCache::new(PAGE_CACHE_BYTES)),
        })
    }
}

impl AppState {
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

#[derive(Clone)]
struct Sites {
    cfg: Arc<Config>,
    public: Router,
    admin: Router,
    combined: Router,
}

/// Build the full application router.
///
/// `/healthz` answers on every host (container health checks use `localhost`).
/// Every other request is dispatched by its `Host` header:
/// - split mode: public host → public routes only, admin host → admin routes only;
/// - single/local mode: one host serves both, admin under `/admin`;
/// - unknown hosts get `421 Misdirected Request`.
pub fn router(state: AppState) -> Router {
    // Previews live with the public routes only: never on the admin host.
    let public_routes = || web::public::routes(&state).merge(web::preview::routes());
    let public = public_routes().with_state(state.clone());
    // The public routes serve the site images on the combined host; the
    // admin host gets them here, outside the admin's `no-store` layer.
    let admin = web::admin::routes(&state, true)
        .merge(web::api::routes(&state))
        .merge(web::site_images::routes())
        .with_state(state.clone());
    let combined = public_routes().with_state(state.clone()).merge(
        web::admin::routes(&state, false)
            .merge(web::api::routes(&state))
            .with_state(state.clone()),
    );

    let sites = Sites {
        cfg: state.cfg.clone(),
        public,
        admin,
        combined,
    };

    Router::new()
        .route("/healthz", get(web::health::healthz))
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
        .layer(TraceLayer::new_for_http())
}

async fn dispatch(State(sites): State<Sites>, req: Request) -> Response {
    let host = request_host(&req);
    let target = match sites.cfg.classify(host.as_deref()) {
        Site::Public => sites.public,
        Site::Admin => sites.admin,
        Site::Combined => sites.combined,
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

/// Host from the `Host` header, or from the URI authority (HTTP/2).
/// The request host: the `Host` header, else the URI authority (HTTP/2).
pub(crate) fn request_host(req: &Request) -> Option<String> {
    req.headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| req.uri().authority().map(|a| a.as_str().to_string()))
}
