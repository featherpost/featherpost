//! Admin routes. All admin paths live under `/admin`.

use axum::Router;
use axum::response::{Html, Redirect};
use axum::routing::get;

use crate::app::AppState;
use crate::web::page;

pub fn routes() -> Router<AppState> {
    Router::new().route("/admin", get(dashboard))
}

/// On the dedicated admin host, `/` sends people to the dashboard.
pub async fn redirect_to_admin() -> Redirect {
    Redirect::to("/admin")
}

async fn dashboard() -> Html<String> {
    Html(page(
        "Featherpost admin",
        "<h1>Featherpost admin</h1>\n<p>Sign-in and content management arrive in milestone M1.</p>",
    ))
}
