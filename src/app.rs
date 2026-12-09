//! Application state and the host-aware router.

use std::sync::Arc;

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
use crate::render::admin::AdminTemplates;
use crate::web;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub db: Db,
    pub admin: Arc<AdminTemplates>,
}

impl AppState {
    /// Build the shared state, compiling the embedded admin templates.
    pub fn new(cfg: Config, db: Db) -> anyhow::Result<Self> {
        let admin = AdminTemplates::new().context("cannot compile admin templates")?;
        Ok(Self {
            cfg: Arc::new(cfg),
            db,
            admin: Arc::new(admin),
        })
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
    let public = web::public::routes().with_state(state.clone());
    let admin = web::admin::routes()
        .route("/", get(web::admin::dashboard::redirect_to_admin))
        .with_state(state.clone())
        .layer(SetResponseHeaderLayer::overriding(
            header::HeaderName::from_static("x-robots-tag"),
            HeaderValue::from_static("noindex, nofollow"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'self'; frame-ancestors 'none'; base-uri 'self'"),
        ));
    let combined = web::public::routes()
        .with_state(state.clone())
        .merge(web::admin::routes().with_state(state.clone()));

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
fn request_host(req: &Request) -> Option<String> {
    req.headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| req.uri().authority().map(|a| a.as_str().to_string()))
}
