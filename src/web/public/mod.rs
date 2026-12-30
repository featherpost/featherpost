//! Public blog routes, rendered through the theme (docs/themes.md).

mod about;
mod assets;
mod cache;
mod color_scheme;
mod contract;
mod feeds;
pub(crate) mod headers;
mod home;
mod not_found;
pub(crate) mod portfolio;
mod posts;
mod request;
mod search;
mod tags;
pub(crate) mod theme_preview;
mod theme_render;
mod views;

pub(crate) use posts::{Framed, render_preview};
pub(crate) use request::base_url;
pub use request::section;

use axum::Router;
use axum::middleware::from_fn_with_state;

use crate::app::AppState;
use contract::{cover_value, post_item, tag_count, tag_ref, url};
use not_found::finish;
use request::Request;
use theme_render::render;

/// Every public route. Unknown paths get the theme's 404 page.
/// Pages, tags and feeds go through the page cache; search (it depends on
/// the query), the portfolio, assets (already in memory) and 404s do not.
/// On its own domain the portfolio has a router of its own
/// ([`portfolio::routes`]). The page cache keeps a copy for each choice of a light or dark
/// page ([`color_scheme`]). A theme preview cookie switches the theme for
/// its browser ([`theme_preview`]).
pub fn routes(state: &AppState) -> Router<AppState> {
    let cached = Router::new()
        .merge(home::routes())
        .merge(posts::routes())
        .merge(tags::routes())
        .merge(about::routes())
        .merge(feeds::routes())
        .route_layer(from_fn_with_state(state.clone(), cache::page_cache))
        .merge(portfolio::blog_routes())
        // Outside the page cache, so pages served from it count too.
        .route_layer(from_fn_with_state(state.clone(), views::count));
    Router::new()
        .merge(cached)
        .merge(search::routes())
        .merge(color_scheme::routes())
        .merge(about::download_routes())
        .merge(portfolio::blog_download_routes())
        .merge(assets::routes())
        .merge(crate::web::site_images::routes())
        .merge(crate::web::fonts::routes())
        .fallback(not_found::fallback)
        .layer(from_fn_with_state(state.clone(), theme_preview::layer))
}
