//! Public blog routes, rendered through the theme (docs/themes.md).

mod assets;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, header};
use axum::response::Html;
use axum::routing::get;
use minijinja::{Value, context};

use crate::app::AppState;
use crate::config::{Config, DeployMode};
use crate::error::AppError;
use crate::services;
use crate::services::settings::Site;

pub fn routes() -> Router<AppState> {
    Router::new().route("/", get(index)).merge(assets::routes())
}

/// The context every theme template receives (`site`, `nav`, `canonical`,
/// `theme_name`); page handlers add their own variables to it.
pub fn base_ctx(state: &AppState, site: &Site, base_url: &str, path: &str) -> Value {
    context! {
        site => context! {
            title => site.title.as_str(),
            description => site.description.as_str(),
            language => site.language.code(),
            timezone_name => site.timezone_name.as_str(),
            base_url => base_url,
        },
        nav => context! {
            home => "/",
            tags => "/tags",
            search => "/search",
            feed => "/feed.xml",
        },
        canonical => format!("{base_url}{path}"),
        theme_name => state.theme.name(),
    }
}

/// Absolute base URL of the blog, without a trailing slash:
/// `https://{PUBLIC_HOST}` in split and single mode, `http://{Host}` locally.
pub(crate) fn base_url(cfg: &Config, host: Option<&str>) -> String {
    match (cfg.mode, cfg.public_host.as_deref()) {
        (DeployMode::Split | DeployMode::Single, Some(public)) => format!("https://{public}"),
        _ => format!("http://{}", host.unwrap_or("localhost")),
    }
}

/// Home page (a stub until the post list lands).
async fn index(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    let site = services::settings::site(&state.db).await?;
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let base = base_url(&state.cfg, host);
    let ctx = context! {
        posts => Vec::<Value>::new(),
        lead => (),
        page => context! { number => 1, total_pages => 1, newer_url => (), older_url => () },
        tags => Vec::<Value>::new(),
        ..base_ctx(&state, &site, &base, "/")
    };
    Ok(Html(state.theme.render("index.html", ctx)?))
}
