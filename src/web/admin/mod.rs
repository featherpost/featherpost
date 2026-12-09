//! Admin routes. All admin paths live under `/admin`.

use axum::Router;
use axum::http::{HeaderMap, header};
use axum::response::Html;
use minijinja::context;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n;

mod assets;
pub(crate) mod dashboard;
mod more;

pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(dashboard::routes())
        .merge(more::routes())
        .merge(assets::routes())
}

/// Render an admin page in the visitor's language. `active` names the
/// navigation item to highlight.
fn render_page(
    state: &AppState,
    headers: &HeaderMap,
    template: &str,
    active: &str,
) -> Result<Html<String>, AppError> {
    // Lossy decoding: one stray non-ASCII byte must not discard the whole header.
    let accept = headers
        .get(header::ACCEPT_LANGUAGE)
        .map(|v| String::from_utf8_lossy(v.as_bytes()));
    let locale = i18n::negotiate(accept.as_deref());
    let html = state.admin.render(
        template,
        context! {
            locale => locale.code(),
            // Stored per account from M2 on; until then follow the system.
            color_mode => "system",
            active => active,
        },
    )?;
    Ok(Html(html))
}
