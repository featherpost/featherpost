//! The post editor's handlers and the form actions it submits. Every action
//! saves the editor's content first, then changes the status
//! (docs/uml/sequences.md §5). The page itself is in `post_editor_page.rs`,
//! the form in `post_form.rs`.

use axum::Extension;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::post_editor_page::{View, notice_key, render, saved_key};
use super::post_form::{
    Action, CoverForm, FieldErrors, PostForm, apply_action, form_draft, form_tags, parse_action,
    unsaved_action_error,
};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::doc;
use crate::services::ServiceError;
use crate::services::posts;
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

/// The editor form carries the whole document: room for the largest one
/// `render::doc` accepts, percent-encoded (at most 3 bytes per byte), plus
/// 64 KiB for the other fields.
const EDITOR_FORM_BYTES: usize = 3 * doc::MAX_JSON_BYTES + 64 * 1024;

#[derive(Deserialize)]
pub(crate) struct EditQuery {
    saved: Option<String>,
    notice: Option<String>,
    /// After an import (`saved=imported`): images stored and missing.
    stored: Option<String>,
    missing: Option<String>,
}

/// `GET /admin/posts/new`: an empty editor. Nothing is stored until the
/// first save (the form) or autosave (the API).
pub(crate) async fn new_post(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let view = View::default();
    render(&state, &headers, &current, &csrf, StatusCode::OK, &view).await
}

/// `GET /admin/posts/{id}/edit`.
pub(crate) async fn edit(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    Query(query): Query<EditQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    // An HTML post has no rich text: its own page edits it.
    if posts::get(&state.db, &current.user, id).await?.kind == "html" {
        return Ok(Redirect::to(&format!("/admin/posts/{id}/html")).into_response());
    }
    let editable = posts::get_for_edit(&state.db, &current.user, id).await?;
    let revisions = posts::revisions(&state.db, &current.user, id).await?;
    let mut view = View::stored(&editable, revisions);
    view.saved = query.saved.as_deref().and_then(saved_key);
    view.notice = query.notice.as_deref().and_then(notice_key);
    if query.saved.as_deref() == Some("imported") {
        view.imported = crate::web::admin::import_confirm::notice_counts(
            query.stored.as_deref(),
            query.missing.as_deref(),
        );
    }
    render(&state, &headers, &current, &csrf, StatusCode::OK, &view).await
}

/// `POST /admin/posts`: create a post from the form, then act like `update`.
/// The post and its first save are stored together: a form the save
/// rejects leaves no empty post behind.
pub(crate) async fn create(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<PostForm, EDITOR_FORM_BYTES>,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    // Check the request before storing anything.
    let (action, at) = match parse_action(&form)? {
        Ok(parsed) => parsed,
        Err(errors) => return render_unsaved(&ctx, &form, errors).await,
    };
    // What publishing or scheduling would refuse after the save, refused
    // here, so the refusal stores no post.
    if let Some(key) = unsaved_action_error(&form, action, at) {
        let errors =
            FieldErrors::from_service(&ServiceError::InvalidInput(key)).unwrap_or_default();
        return render_unsaved(&ctx, &form, errors).await;
    }
    let tags = form_tags(&form);
    let draft = form_draft(&form, doc::empty_doc(), None, &tags);
    match posts::create_with(&state.db, &current.user, &draft).await {
        Ok(id) => finish(&ctx, id, &form, action, apply(&ctx, id, action, at).await).await,
        Err(err) => match FieldErrors::from_service(&err) {
            Some(errors) => render_unsaved(&ctx, &form, errors).await,
            None => Err(err.into()),
        },
    }
}

/// The new-post editor again with status 422: nothing was stored.
async fn render_unsaved(
    ctx: &Ctx<'_>,
    form: &PostForm,
    errors: FieldErrors,
) -> Result<Response, AppError> {
    let view = View {
        errors,
        ..View::default()
    }
    .with_input(form);
    render(
        ctx.state,
        ctx.headers,
        ctx.current,
        ctx.csrf,
        StatusCode::UNPROCESSABLE_ENTITY,
        &view,
    )
    .await
}

/// `POST /admin/posts/{id}`: save, then perform the form's action.
pub(crate) async fn update(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<PostForm, EDITOR_FORM_BYTES>,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    match parse_action(&form)? {
        Ok((action, at)) => act(&ctx, id, &form, action, at).await,
        Err(errors) => rerender(&ctx, id, &form, errors).await,
    }
}

/// `POST /admin/posts/{id}/cover`: set (or, empty, remove) the cover from
/// the library's choose page, then back to the post.
pub(crate) async fn set_cover(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    CsrfForm(form): CsrfForm<CoverForm>,
) -> Result<Response, AppError> {
    let cover = match form.media_id.trim() {
        "" => None,
        value => Some(value.parse().map_err(|_| AppError::Unprocessable)?),
    };
    match posts::set_cover(&state.db, &current.user, id, cover).await {
        Ok(()) => {
            // An HTML post has its own page; the editor would redirect
            // there and drop the notice.
            let page = if posts::get(&state.db, &current.user, id).await?.kind == "html" {
                "html"
            } else {
                "edit"
            };
            Ok(Redirect::to(&format!("/admin/posts/{id}/{page}?saved=cover")).into_response())
        }
        // The edit page explains that the post is in the trash.
        Err(ServiceError::Conflict("in_trash")) => {
            Ok(Redirect::to(&format!("/admin/posts/{id}/edit")).into_response())
        }
        Err(ServiceError::InvalidInput(_)) => Err(AppError::Unprocessable),
        Err(err) => Err(err.into()),
    }
}

/// What every handler passes along to render a page.
struct Ctx<'a> {
    state: &'a AppState,
    headers: &'a HeaderMap,
    current: &'a CurrentUser,
    csrf: &'a CsrfToken,
}

/// Save the form, then perform its action.
async fn act(
    ctx: &Ctx<'_>,
    id: i64,
    form: &PostForm,
    action: Action,
    at: Option<jiff::Timestamp>,
) -> Result<Response, AppError> {
    let editable = posts::get_for_edit(&ctx.state.db, &ctx.current.user, id).await?;
    let tags = form_tags(form);
    let draft = form_draft(
        form,
        &editable.revision.content_json,
        editable.post.cover_media_id,
        &tags,
    );
    let mut result = posts::save(&ctx.state.db, &ctx.current.user, id, &draft).await;
    if result.is_ok() {
        result = apply(ctx, id, action, at).await;
    }
    finish(ctx, id, form, action, result).await
}

/// The status change of an action, after its save.
async fn apply(
    ctx: &Ctx<'_>,
    id: i64,
    action: Action,
    at: Option<jiff::Timestamp>,
) -> Result<(), ServiceError> {
    apply_action(ctx.state, &ctx.current.user, id, action, at).await
}

/// The answer to a form action on a stored post.
async fn finish(
    ctx: &Ctx<'_>,
    id: i64,
    form: &PostForm,
    action: Action,
    result: Result<(), ServiceError>,
) -> Result<Response, AppError> {
    let edit_url = format!("/admin/posts/{id}/edit");
    match result {
        Ok(()) => Ok(Redirect::to(&format!("{edit_url}?saved={}", action.saved())).into_response()),
        Err(ServiceError::Conflict("wrong_status")) => Ok(Redirect::to(&format!(
            "{edit_url}?notice={}",
            action.wrong_status_notice()
        ))
        .into_response()),
        // The edit page explains that the post is in the trash.
        Err(ServiceError::Conflict("in_trash")) => Ok(Redirect::to(&edit_url).into_response()),
        Err(err) => match FieldErrors::from_service(&err) {
            Some(errors) => rerender(ctx, id, form, errors).await,
            None => Err(err.into()),
        },
    }
}

/// The editor again with status 422: the stored post with the submitted
/// values on top and the messages next to their fields.
async fn rerender(
    ctx: &Ctx<'_>,
    id: i64,
    form: &PostForm,
    errors: FieldErrors,
) -> Result<Response, AppError> {
    let editable = posts::get_for_edit(&ctx.state.db, &ctx.current.user, id).await?;
    let revisions = posts::revisions(&ctx.state.db, &ctx.current.user, id).await?;
    let mut view = View::stored(&editable, revisions).with_input(form);
    view.errors = errors;
    render(
        ctx.state,
        ctx.headers,
        ctx.current,
        ctx.csrf,
        StatusCode::UNPROCESSABLE_ENTITY,
        &view,
    )
    .await
}
