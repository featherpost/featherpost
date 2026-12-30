//! `GET /tls-check?domain=…`: whether a reverse proxy may get a certificate
//! for `domain`. Caddy asks before it does (`on_demand_tls`), so the
//! portfolio's own domain works as soon as it is saved in the admin, and
//! nobody can make the server ask for certificates of other names.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::Deserialize;

use crate::app::AppState;
use crate::config::{DeployMode, Site, normalize_host};
use crate::error::AppError;
use crate::services::portfolio;

#[derive(Deserialize)]
pub struct Params {
    #[serde(default)]
    domain: String,
}

/// `200` for a host this application serves, else `404`.
pub async fn tls_check(
    State(state): State<AppState>,
    Query(params): Query<Params>,
) -> Result<StatusCode, AppError> {
    let domain = normalize_host(&params.domain);
    let configured =
        state.cfg.mode != DeployMode::Local && state.cfg.classify(Some(&domain)) != Site::Unknown;
    if configured || portfolio::own_host(&state.cfg, &state.db).await? == Some(domain) {
        return Ok(StatusCode::OK);
    }
    Ok(StatusCode::NOT_FOUND)
}
