//! `/admin/users`: the members screen (administrators only, mounted behind
//! `Perm::UserManage`), invites and the account actions. The invite and
//! reset link handlers are in `user_links.rs`.
//!
//! A link is shown once, in the page that answers the form that made it;
//! the list of pending invites never carries one. Account actions answer
//! with a redirect to the list and a fixed notice or refusal code.

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::security::permissions::Role;
use crate::services::accounts::{self, Member, Members};
use crate::services::{self, ServiceError};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

use super::user_links::{
    email_invite, email_reset, invite, invite_form, renew, reset_link, revoke,
};
use super::{Page, locale_for, render_page, text};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/users", get(list))
        .route("/admin/users/invite", get(invite_form).post(invite))
        .route("/admin/users/invites/{id}/renew", post(renew))
        .route("/admin/users/invites/{id}/revoke", post(revoke))
        .route("/admin/users/invites/{id}/email", post(email_invite))
        .route("/admin/users/{id}", get(person))
        .route("/admin/users/{id}/role", post(change_role))
        .route("/admin/users/{id}/lock", post(lock))
        .route("/admin/users/{id}/unlock", post(unlock))
        .route("/admin/users/{id}/sessions", post(sign_out_everywhere))
        .route("/admin/users/{id}/reset-link", post(reset_link))
        .route("/admin/users/{id}/reset-link/email", post(email_reset))
        .route("/admin/users/{id}/google/unlink", post(unlink_google))
}

/// The three roles, most powerful first, as the screens list them.
pub(super) const ROLES: [Role; 3] = [Role::Admin, Role::Editor, Role::Author];

/// The catalog key of a role's name.
pub(super) fn role_key(role: Role) -> &'static str {
    match role {
        Role::Admin => "role.admin",
        Role::Editor => "role.editor",
        Role::Author => "role.author",
    }
}

/// The day of a stored UTC timestamp in the blog's time zone: `14/12/2026`
/// (Vietnamese) or `2026-12-14`; the stored text if it does not parse.
pub(super) fn local_date(locale: Locale, tz: &TimeZone, stamp: &str) -> String {
    let Ok(at) = stamp.parse::<Timestamp>() else {
        return stamp.to_string();
    };
    let local = tz.to_datetime(at);
    match locale {
        Locale::Vi => local.strftime("%d/%m/%Y").to_string(),
        _ => local.strftime("%Y-%m-%d").to_string(),
    }
}

/// A stored UTC timestamp in the blog's time zone: `14/12/2026 10:02`
/// (Vietnamese) or `2026-12-14 10:02`; the stored text if it does not parse.
pub(super) fn local_datetime(locale: Locale, tz: &TimeZone, stamp: &str) -> String {
    let Ok(at) = stamp.parse::<Timestamp>() else {
        return stamp.to_string();
    };
    let local = tz.to_datetime(at);
    match locale {
        Locale::Vi => local.strftime("%d/%m/%Y %H:%M").to_string(),
        _ => local.strftime("%Y-%m-%d %H:%M").to_string(),
    }
}

/// Notices after an action, by the code in `?done=`.
const NOTICES: [(&str, &str); 6] = [
    ("role", "members.done_role"),
    ("locked", "members.done_locked"),
    ("unlocked", "members.done_unlocked"),
    ("sessions", "members.done_sessions"),
    ("revoked", "members.done_revoked"),
    ("google_unlinked", "members.done_google_unlinked"),
];

/// Refusals, by the code in `?error=` (the service's conflict codes, and
/// `google_self` for unlinking your own Google account here).
const REFUSALS: [(&str, &str); 5] = [
    ("self", "members.error_self"),
    ("last_admin", "members.error_last_admin"),
    ("locked", "members.error_locked"),
    ("invite_old", "members.error_invite_old"),
    ("google_self", "members.error_google_self"),
];

/// Where the install guide explains the Google client (`GOOGLE_CLIENT_ID`).
const GOOGLE_GUIDE_URL: &str =
    "https://github.com/featherpost/featherpost#google-sign-in-and-drive";

fn key_for(table: &[(&str, &'static str)], code: Option<&str>) -> Option<&'static str> {
    let code = code?;
    table.iter().find(|(c, _)| *c == code).map(|(_, key)| *key)
}

#[derive(Deserialize)]
struct ListQuery {
    done: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct PersonQuery {
    /// `lock` or `unlink`: the sheet asks once more before locking the
    /// account or unlinking its Google account.
    confirm: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Empty {}

#[derive(Deserialize)]
struct RoleForm {
    #[serde(default)]
    role: String,
    /// `1` on the second submit, from the question; without it the role
    /// is not saved and the person's sheet asks once more.
    #[serde(default)]
    confirm: String,
}

/// The question a person's sheet asks before an account action.
enum Question {
    None,
    Lock,
    Unlink,
    Role(Role),
}

/// A role chosen in a form: only the three codes; anything else is refused.
pub(super) fn chosen_role(code: &str) -> Option<Role> {
    ROLES.into_iter().find(|r| r.code() == code)
}

/// One account as the list and the sheet show it.
fn person_value(locale: Locale, m: &Member, now: Timestamp) -> Value {
    let initial: String = m
        .display_name
        .chars()
        .take(1)
        .flat_map(char::to_uppercase)
        .collect();
    let last_login = match (&m.last_login_at, m.is_self) {
        (_, true) => text(locale, "members.active_now"),
        (Some(at), false) => super::notifications::relative_time(locale, at, now),
        (None, false) => text(locale, "members.never"),
    };
    context! {
        id => m.id,
        username => &m.username,
        display_name => &m.display_name,
        initial => initial,
        role => m.role.code(),
        role_key => role_key(m.role),
        locked => m.locked,
        is_self => m.is_self,
        is_last_admin => m.is_last_admin,
        // Nobody changes their own account here, nor the last admin's.
        can_change => !m.is_self && !m.is_last_admin,
        last_login => last_login,
        google_email => &m.google_email,
    }
}

/// The members screen in `template` (the list, or the list under a sheet
/// or dialog), with `extra` values for the template.
pub(super) async fn members_page(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &str,
    template: &str,
    extra: Value,
) -> Result<Html<String>, AppError> {
    let members = accounts::list(&state.db, &current.user, Timestamp::now()).await?;
    members_page_of(state, headers, current, csrf, template, &members, extra).await
}

/// [`members_page`] for a list already read.
async fn members_page_of(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &str,
    template: &str,
    members: &Members,
    extra: Value,
) -> Result<Html<String>, AppError> {
    let now = Timestamp::now();
    let locale = locale_for(headers, Some(current));
    let site = services::settings::site(&state.db).await?;
    let people: Vec<Value> = members
        .people
        .iter()
        .map(|m| person_value(locale, m, now))
        .collect();
    let invites: Vec<Value> = members
        .invites
        .iter()
        .map(|i| {
            context! {
                id => i.id,
                // An invite made before invites carried an email shows its name.
                display_name => i.email.as_deref().unwrap_or(&i.display_name),
                // Made before invites carried an email: it can only be revoked.
                old => i.email.is_none(),
                role_key => role_key(i.role),
                created => local_datetime(locale, &site.timezone, &i.created_at),
                expires => local_datetime(locale, &site.timezone, &i.expires_at),
            }
        })
        .collect();
    let roles: Vec<Value> = ROLES
        .iter()
        .map(|r| context! { code => r.code(), name_key => role_key(*r) })
        .collect();
    let page = Page {
        template,
        active: "users",
        user: Some(current),
        csrf: Some(csrf),
        extra: context! {
            // The phone tab bar has no Members tab: it lives under "More".
            tab_active => "more",
            people_count => people.len(),
            invite_count => invites.len(),
            people => people,
            invites => invites,
            roles => roles,
            // Invites are accepted only with Google: without it, none is made.
            google_available => super::google::available(state, headers),
            google_unavailable => super::google::unavailable(state, headers),
            google_guide => GOOGLE_GUIDE_URL,
            ..extra
        },
    };
    render_page(state, headers, page).await
}

async fn list(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<ListQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let extra = context! {
        notice => key_for(&NOTICES, query.done.as_deref()),
        error => key_for(&REFUSALS, query.error.as_deref()),
    };
    let html = members_page(&state, &headers, &current, &csrf.value, "users.html", extra).await?;
    Ok(csrf.attach(html.into_response()))
}

/// `GET /admin/users/{id}`: one person's sheet over the list (the phone
/// layout's bottom sheet; also the page without JavaScript).
/// With `?confirm=lock` or `?confirm=unlink` the sheet asks once more
/// before locking or unlinking Google (the row menu and the phone sheet
/// link here, and this works without JavaScript).
async fn person(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    Query(query): Query<PersonQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let question = match query.confirm.as_deref() {
        Some("lock") => Question::Lock,
        Some("unlink") => Question::Unlink,
        _ => Question::None,
    };
    let html = person_sheet(&state, &headers, &current, &csrf.value, id, question).await?;
    Ok(csrf.attach(html.into_response()))
}

/// The sheet of person `id`, asking `question` when it applies to them
/// (never for your own account, the last administrator, or a lock of a
/// locked account); `None` for an unknown id.
async fn person_sheet(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &str,
    id: i64,
    question: Question,
) -> Result<Html<String>, AppError> {
    let now = Timestamp::now();
    let locale = locale_for(headers, Some(current));
    let members = accounts::list(&state.db, &current.user, now).await?;
    let member = members
        .people
        .iter()
        .find(|m| m.id == id)
        .ok_or(AppError::NotFound)?;
    let facts = accounts::person_facts(&state.db, &current.user, id).await?;
    let site = services::settings::site(&state.db).await?;
    let changeable = !member.is_self && !member.is_last_admin;
    let confirm_lock = matches!(question, Question::Lock) && changeable && !member.locked;
    let confirm_unlink = matches!(question, Question::Unlink)
        && changeable
        && !member.locked
        && member.google_email.is_some();
    let confirm_role = match question {
        Question::Role(role) if changeable && role != member.role => Some(context! {
            code => role.code(),
            name_key => role_key(role),
        }),
        _ => None,
    };
    let extra = context! {
        person => person_value(locale, member, now),
        joined => local_date(locale, &site.timezone, &facts.joined_at),
        post_count => facts.post_count,
        confirm_lock => confirm_lock,
        confirm_unlink => confirm_unlink,
        confirm_role => confirm_role,
    };
    members_page_of(
        state,
        headers,
        current,
        csrf,
        "users_person.html",
        &members,
        extra,
    )
    .await
}

/// The list again after an account action, with its notice.
fn done(code: &str) -> Response {
    Redirect::to(&format!("/admin/users?done={code}")).into_response()
}

/// A refused account action: the list with the reason (own account, last
/// administrator, locked account, an invite too old to renew or email);
/// anything else is an error page.
pub(super) fn refused(err: ServiceError) -> Result<Response, AppError> {
    match err {
        ServiceError::Conflict(code) if key_for(&REFUSALS, Some(code)).is_some() => {
            Ok(Redirect::to(&format!("/admin/users?error={code}")).into_response())
        }
        err => Err(err.into()),
    }
}

/// Change someone's role in two submits: the first (from the sheet or the
/// list) shows the person's sheet asking once more, naming the new role;
/// the second (`confirm=1`, from that question) saves. When there is
/// nothing to ask (your own account, the last administrator, the same
/// role) the first submit goes straight to the service, which refuses or
/// does nothing.
async fn change_role(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<RoleForm>,
) -> Result<Response, AppError> {
    let role = chosen_role(&form.role).ok_or(AppError::BadRequest)?;
    if form.confirm != "1" {
        let members = accounts::list(&state.db, &current.user, Timestamp::now()).await?;
        let member = members
            .people
            .iter()
            .find(|m| m.id == id)
            .ok_or(AppError::NotFound)?;
        if !member.is_self && !member.is_last_admin && member.role != role {
            let question = Question::Role(role);
            let html = person_sheet(&state, &headers, &current, &csrf.value, id, question).await?;
            return Ok(csrf.attach(html.into_response()));
        }
    }
    match accounts::change_role(&state.db, &current.user, id, role).await {
        Ok(()) => Ok(done("role")),
        Err(err) => refused(err),
    }
}

async fn lock(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    match accounts::lock(&state.db, &current.user, id).await {
        Ok(()) => Ok(done("locked")),
        Err(err) => refused(err),
    }
}

async fn unlock(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    match accounts::unlock(&state.db, &current.user, id).await {
        Ok(()) => Ok(done("unlocked")),
        Err(err) => refused(err),
    }
}

async fn sign_out_everywhere(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    match accounts::sign_out_everywhere(&state.db, &current.user, id).await {
        Ok(()) => Ok(done("sessions")),
        Err(err) => refused(err),
    }
}

/// Remove someone's Google link; that person is signed out everywhere.
async fn unlink_google(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    match services::user_identities::admin_unlink(&state.db, &current.user, id, Timestamp::now())
        .await
    {
        Ok(()) => Ok(done("google_unlinked")),
        // You unlink your own Google account in Settings, not here.
        Err(ServiceError::Conflict("self")) => {
            Ok(Redirect::to("/admin/users?error=google_self").into_response())
        }
        Err(err) => refused(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_codes_become_messages() {
        assert_eq!(key_for(&NOTICES, Some("role")), Some("members.done_role"));
        assert_eq!(key_for(&NOTICES, Some("<script>")), None);
        assert_eq!(key_for(&REFUSALS, None), None);
        assert_eq!(chosen_role("editor"), Some(Role::Editor));
        assert_eq!(chosen_role("root"), None);
    }

    #[test]
    fn local_datetime_uses_the_zone() {
        let tz = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        let stamp = "2026-12-14T03:02:00.000Z";
        assert_eq!(local_datetime(Locale::Vi, &tz, stamp), "14/12/2026 10:02");
        assert_eq!(local_datetime(Locale::En, &tz, stamp), "2026-12-14 10:02");
        assert_eq!(local_datetime(Locale::En, &tz, "nonsense"), "nonsense");
    }
}
