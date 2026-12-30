//! HTML posts: create one by uploading a `.html` page or a `.zip` bundle,
//! and the post's own page: details, display mode, status actions,
//! preview, and its versions (upload a new one, switch back to an old one).
//! Trash, restore, delete forever and preview use the routes every post
//! uses.

use axum::Extension;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::value::Serde;
use minijinja::{Value, context};
use serde::Deserialize;

use super::about_text::text_key;
use super::import_pages::{special_key, special_url};
use super::post_editor_page::{notice_key, saved_key};
use super::post_form::{Action, FieldErrors, apply_action};
use super::posts::{public_base, status_key};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::security::permissions::Perm;
use crate::services::html_posts::{self, DisplayMode, HTML_ZIP_MAX, HtmlMeta, HtmlPost};
use crate::services::posts::Special;
use crate::services::{ServiceError, access};
use crate::web::admin::settings::size_label;
use crate::web::admin::themes::message;
use crate::web::admin::{Page, disk_full_text, locale_for, render_page};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};
use crate::web::temp_upload::save_upload;
use crate::web::upload::HtmlUpload;
use crate::web::upload_file::CsrfUploadToFile;

/// Request body limit of an HTML upload: past [`HTML_ZIP_MAX`] the file is
/// refused, but the rest of the body is read and dropped up to this limit
/// so the browser shows the size message rather than a reset connection.
pub(super) const UPLOAD_LIMIT: usize = HTML_ZIP_MAX + 1024 * 1024;

/// What the file inputs accept.
const ACCEPT: &str = ".html,.htm,.zip";

/// The details form. Missing fields count as empty.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct MetaForm {
    title: String,
    summary: String,
    /// Empty keeps the current slug (or derives one from the title).
    slug: String,
    /// Comma-separated tag names.
    tags: String,
    /// `embedded` or `fullscreen`.
    display_mode: String,
    action: String,
    /// RFC 3339, for `schedule`.
    publish_at: String,
}

#[derive(Deserialize)]
pub(crate) struct PageQuery {
    saved: Option<String>,
    notice: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Empty {}

/// What every handler passes along to render a page.
struct Ctx<'a> {
    state: &'a AppState,
    headers: &'a HeaderMap,
    current: &'a CurrentUser,
    csrf: &'a CsrfToken,
}

impl Ctx<'_> {
    fn locale(&self) -> Locale {
        locale_for(self.headers, Some(self.current))
    }
}

/// `GET /admin/posts/html/new`: the upload form.
pub(crate) async fn new_page(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    access::require(&current.user, Perm::HtmlPostUpload)?;
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    render_new(&ctx, StatusCode::OK, None, false).await
}

/// `POST /admin/posts/html/new`: create a draft from the upload, then go to
/// its page. A refused file shows the form again with the reason.
pub(crate) async fn create(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    mut upload: CsrfUploadToFile<HtmlUpload>,
) -> Result<Response, AppError> {
    // The service refuses too; this also keeps the form page from showing.
    access::require(&current.user, Perm::HtmlPostUpload)?;
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    if let Some(percent) = upload.disk_full {
        let error = disk_full_text(ctx.locale(), percent);
        return render_new(&ctx, StatusCode::UNPROCESSABLE_ENTITY, Some(error), true).await;
    }
    let permit = upload.take_permit().await;
    let error = match save_upload(&state, "html", &mut upload).await? {
        Err(key) => message(ctx.locale(), key, None),
        Ok(file) => {
            let parts = state.html_parts();
            let (user, name, path) = (&current.user, &file.name, &file.path);
            match html_posts::create_from_path(&parts, user, permit, name, path, None, None).await {
                Ok((id, _permit)) => return Ok(to_page(id, "?saved=created")),
                Err(ServiceError::Refused { key, detail }) => {
                    message(ctx.locale(), key, detail.as_deref())
                }
                Err(err) => return Err(err.into()),
            }
        }
    };
    render_new(&ctx, StatusCode::UNPROCESSABLE_ENTITY, Some(error), false).await
}

async fn render_new(
    ctx: &Ctx<'_>,
    status: StatusCode,
    error: Option<String>,
    disk_full: bool,
) -> Result<Response, AppError> {
    let page = Page {
        template: "html_new.html",
        active: "posts",
        user: Some(ctx.current),
        csrf: Some(&ctx.csrf.value),
        extra: context! {
            error => error,
            disk_full => disk_full,
            accept => ACCEPT,
            max_bytes => HTML_ZIP_MAX,
        },
    };
    let html = render_page(ctx.state, ctx.headers, page).await?;
    Ok(ctx.csrf.attach((status, html).into_response()))
}

/// `GET /admin/posts/{id}/html`.
pub(crate) async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    Query(query): Query<PageQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    let stored = html_posts::get(&state.db, &current.user, id).await?;
    let mut view = View::stored(stored);
    view.saved = query.saved.as_deref().and_then(page_saved_key);
    view.notice = query.notice.as_deref().and_then(notice_key);
    render(&ctx, StatusCode::OK, &view).await
}

/// `POST /admin/posts/{id}/html`: save the details, then perform the
/// form's action (save, publish, schedule, unschedule, unpublish).
pub(crate) async fn save(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<MetaForm>,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    let action = Action::parse(&form.action).ok_or(AppError::BadRequest)?;
    let mode = DisplayMode::parse(&form.display_mode).ok_or(AppError::BadRequest)?;
    let at = if action == Action::Schedule {
        match form.publish_at.trim().parse::<jiff::Timestamp>() {
            Ok(at) => Some(at),
            Err(_) => {
                let errors = FieldErrors::publish_at("error.post_schedule_time");
                return rerender(&ctx, id, &form, errors).await;
            }
        }
    } else {
        None
    };
    let tags: Vec<&str> = form
        .tags
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    let meta = HtmlMeta {
        title: &form.title,
        summary: &form.summary,
        slug: Some(form.slug.trim()).filter(|s| !s.is_empty()),
        tags: &tags,
        mode,
    };
    let mut result = html_posts::save_meta(&state.html_parts(), &current.user, id, &meta).await;
    if result.is_ok() {
        result = apply_action(&state, &current.user, id, action, at).await;
    }
    match result {
        Ok(()) => Ok(to_page(id, &format!("?saved={}", action.saved()))),
        Err(ServiceError::Conflict("wrong_status")) => Ok(to_page(
            id,
            &format!("?notice={}", action.wrong_status_notice()),
        )),
        // The page explains that the post is in the trash.
        Err(ServiceError::Conflict("in_trash")) => Ok(to_page(id, "")),
        Err(err) => match FieldErrors::from_service(&err) {
            Some(errors) => rerender(&ctx, id, &form, errors).await,
            None => Err(err.into()),
        },
    }
}

/// `POST /admin/posts/{id}/html/versions`: add an upload as the newest
/// version and make it current.
pub(crate) async fn upload_version(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    mut upload: CsrfUploadToFile<HtmlUpload>,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    if let Some(percent) = upload.disk_full {
        let mut view = View::stored(html_posts::get(&state.db, &current.user, id).await?);
        view.version_error = Some(disk_full_text(ctx.locale(), percent));
        view.version_disk_full = true;
        return render(&ctx, StatusCode::UNPROCESSABLE_ENTITY, &view).await;
    }
    let permit = upload.take_permit().await;
    let error = match save_upload(&state, "html", &mut upload).await? {
        Err(key) => message(ctx.locale(), key, None),
        Ok(file) => match html_posts::add_version_from_path(
            &state.html_parts(),
            &current.user,
            id,
            &file.name,
            &file.path,
            permit,
        )
        .await
        {
            Ok(()) => return Ok(to_page(id, "?saved=version")),
            Err(ServiceError::Refused { key, detail }) => {
                message(ctx.locale(), key, detail.as_deref())
            }
            Err(ServiceError::Conflict("in_trash")) => return Ok(to_page(id, "")),
            Err(err) => return Err(err.into()),
        },
    };
    let mut view = View::stored(html_posts::get(&state.db, &current.user, id).await?);
    view.version_error = Some(error);
    render(&ctx, StatusCode::UNPROCESSABLE_ENTITY, &view).await
}

/// `POST /admin/posts/{id}/html/versions/{version}/current`: switch back to
/// an older version. Nothing is deleted.
pub(crate) async fn make_current(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams((id, version)): PathParams<(i64, i64)>,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    match html_posts::rollback(&state.html_parts(), &current.user, id, version).await {
        Ok(()) => Ok(to_page(id, "?saved=rolled_back")),
        Err(ServiceError::Conflict("already_current")) => {
            Ok(to_page(id, "?notice=already_current"))
        }
        Err(ServiceError::Conflict("in_trash")) => Ok(to_page(id, "")),
        Err(err) => Err(err.into()),
    }
}

/// 303 to the post's page with `query` (empty, or starting with `?`).
fn to_page(id: i64, query: &str) -> Response {
    Redirect::to(&format!("/admin/posts/{id}/html{query}")).into_response()
}

/// `?saved=` values of this page, then the editor's.
fn page_saved_key(value: &str) -> Option<&'static str> {
    match value {
        "created" => Some("html.saved_created"),
        "version" => Some("html.saved_version"),
        "rolled_back" => Some("html.saved_rolled_back"),
        "imported" => Some("import.notice_imported_html"),
        other => saved_key(other),
    }
}

/// The page again with status 422: the stored post with the submitted
/// details on top and the messages next to their fields.
async fn rerender(
    ctx: &Ctx<'_>,
    id: i64,
    form: &MetaForm,
    errors: FieldErrors,
) -> Result<Response, AppError> {
    let mut view = View::stored(html_posts::get(&ctx.state.db, &ctx.current.user, id).await?);
    view.title.clone_from(&form.title);
    view.summary.clone_from(&form.summary);
    view.slug.clone_from(&form.slug);
    view.tags.clone_from(&form.tags);
    view.display_mode.clone_from(&form.display_mode);
    view.publish_at.clone_from(&form.publish_at);
    view.errors = errors;
    render(ctx, StatusCode::UNPROCESSABLE_ENTITY, &view).await
}

/// Everything the page shows.
struct View {
    stored: HtmlPost,
    title: String,
    summary: String,
    slug: String,
    tags: String,
    display_mode: String,
    publish_at: String,
    errors: FieldErrors,
    saved: Option<&'static str>,
    notice: Option<&'static str>,
    /// A refused version upload, ready to show.
    version_error: Option<String>,
    /// `version_error` is the disk-full refusal (shown with a link).
    version_disk_full: bool,
}

impl View {
    fn stored(stored: HtmlPost) -> Self {
        let post = &stored.post;
        let tags: Vec<&str> = stored.tags.iter().map(|t| t.name.as_str()).collect();
        Self {
            title: post.title.clone(),
            summary: post.summary.clone(),
            slug: post.slug.clone().unwrap_or_default(),
            tags: tags.join(", "),
            display_mode: post.display_mode.clone(),
            publish_at: match post.status.as_str() {
                "scheduled" => post.published_at.clone().unwrap_or_default(),
                _ => String::new(),
            },
            errors: FieldErrors::default(),
            saved: None,
            notice: None,
            version_error: None,
            version_disk_full: false,
            stored,
        }
    }
}

/// A stored time as shown until the browser formats the `<time>` element:
/// `YYYY-MM-DD HH:MM` (UTC).
fn fallback_time(rfc3339: &str) -> String {
    rfc3339
        .chars()
        .take(16)
        .collect::<String>()
        .replace('T', " ")
}

async fn render(ctx: &Ctx<'_>, status: StatusCode, view: &View) -> Result<Response, AppError> {
    let post = &view.stored.post;
    let trashed = post.deleted_at.is_some();
    let special = post.special();
    let own_text = |key| match (special, key) {
        // It is not on the blog, which these texts name.
        (Some(Special::Portfolio), "editor.unpublish") => "portfolio.unpublish",
        (Some(Special::Portfolio), "editor.saved_unpublished") => "portfolio.saved_unpublished",
        _ => text_key(special.is_some(), key),
    };
    let public_url = match (&post.slug, post.status.as_str()) {
        (_, "published") if special == Some(Special::Portfolio) => {
            let origin = ctx.state.cfg.portfolio_origin();
            origin.map(|origin| format!("{origin}/"))
        }
        (_, "published") if special.is_some() => Some(format!("{}/about", public_base(ctx.state))),
        (Some(slug), "published") if !trashed => {
            Some(format!("{}/posts/{slug}", public_base(ctx.state)))
        }
        _ => None,
    };
    let versions: Vec<Value> = view
        .stored
        .versions
        .iter()
        .map(|v| {
            context! {
                version => v.version,
                created_at => &v.created_at,
                created_fallback => fallback_time(&v.created_at),
                file_count => v.file_count,
                size => size_label(u64::try_from(v.size_bytes).unwrap_or(0)),
                entry => &v.entry,
                current => v.current,
            }
        })
        .collect();
    let current = view.stored.versions.iter().find(|v| v.current);
    let page = Page {
        template: "html_post.html",
        active: match special {
            None => "posts",
            Some(Special::About) => "blog",
            Some(Special::Portfolio) => "portfolio",
        },
        user: Some(ctx.current),
        csrf: Some(&ctx.csrf.value),
        extra: context! {
            id => post.id,
            // A special page: its name, and where it is managed.
            special => special.map(special_key),
            back_url => Value::from_safe_string(
                special.map_or("/admin/posts", special_url).to_string(),
            ),
            portfolio => special == Some(Special::Portfolio),
            tab_active => if special.is_some() { "more" } else { "posts" },
            title => &view.title,
            summary => &view.summary,
            slug => &view.slug,
            tags => &view.tags,
            display_mode => &view.display_mode,
            publish_at => &view.publish_at,
            status => &post.status,
            status_key => status_key(&post.status),
            scheduled_at => (post.status == "scheduled").then_some(post.published_at.as_deref()).flatten(),
            published_at => (post.status == "published").then_some(post.published_at.as_deref()).flatten(),
            trashed => trashed,
            public_url => public_url,
            // The portfolio is published only onto its own domain.
            no_host => special == Some(Special::Portfolio) && ctx.state.cfg.portfolio_host.is_none(),
            versions => versions,
            current_version => current.map(|v| v.version),
            skipped => current.map(|v| v.skipped.clone()).unwrap_or_default(),
            errors => Value::from(Serde(&view.errors)),
            saved => view.saved.map(own_text),
            notice => view.notice.map(own_text),
            publish_label => own_text("editor.publish"),
            unpublish_label => own_text("editor.unpublish"),
            version_error => &view.version_error,
            version_disk_full => view.version_disk_full,
            accept => ACCEPT,
            max_bytes => HTML_ZIP_MAX,
        },
    };
    let html = render_page(ctx.state, ctx.headers, page).await?;
    Ok(ctx.csrf.attach((status, html).into_response()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_times_are_minutes_in_utc() {
        assert_eq!(
            fallback_time("2026-12-10T08:05:59.123Z"),
            "2026-12-10 08:05"
        );
        assert_eq!(fallback_time("short"), "short");
    }

    #[test]
    fn saved_keys_cover_this_page_and_the_editor() {
        assert_eq!(page_saved_key("created"), Some("html.saved_created"));
        assert_eq!(page_saved_key("published"), Some("editor.saved_published"));
        assert_eq!(page_saved_key("nope"), None);
    }
}
