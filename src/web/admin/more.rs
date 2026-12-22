//! "More" page: the sections that do not fit in the mobile tab bar.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};

use crate::app::AppState;
use crate::error::AppError;
use crate::security::permissions::Perm;
use crate::services::{access, accounts};
use crate::web::extract::{CsrfToken, CurrentUser};

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/admin/more", get(show_more))
}

async fn show_more(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    // The "N chờ" beside Thành viên, for administrators.
    let pending_invites = if access::can(&current.user, Perm::UserManage) {
        accounts::pending_invite_count(&state.db, &current.user, jiff::Timestamp::now()).await?
    } else {
        0
    };
    // "có bản 0.4.1" only for those who may update the server.
    let update = if access::can(&current.user, Perm::SettingsManage) {
        match crate::services::updates::status(&state.db).await? {
            crate::services::updates::Status::Available { version, .. } => Some(version),
            _ => None,
        }
    } else {
        None
    };
    let page = super::Page {
        template: "more.html",
        active: "more",
        user: Some(&current),
        csrf: Some(&csrf.value),
        extra: minijinja::context! {
            pending_invites => pending_invites,
            version => crate::services::updates::VERSION,
            update => update,
        },
    };
    let html = super::render_page(&state, &headers, page).await?;
    Ok(csrf.attach(html.into_response()))
}
