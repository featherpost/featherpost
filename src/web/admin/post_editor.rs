//! The post editor page and the form actions it submits. Every action saves
//! the editor's content first, then changes the status (docs/uml/sequences.md §5).

use axum::Extension;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::value::Serde;
use minijinja::{Value, context};
use serde::{Deserialize, Serialize};

use crate::app::AppState;
use crate::error::AppError;
use crate::render::doc;
use crate::render::i18n;
use crate::services::ServiceError;
use crate::services::library;
use crate::services::posts::{self, Draft, Editable, RevisionSummary};
use crate::web::admin::{Page, locale_for, render_page};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

/// The editor's own policy: TipTap sets inline styles, and embeds may load
/// YouTube and Vimeo players. Every other admin page keeps the strict one.
/// `form-action` comes last: `editor_csp` appends the public host to it.
const EDITOR_CSP: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

/// The editor policy without its `script-src` (the admin layer adds it), also
/// used by the revision preview, which shows the same content. In split mode
/// the preview form's redirect lands on the public host, which `form-action`
/// must allow.
pub(super) fn editor_csp(state: &AppState) -> HeaderValue {
    let base = super::posts::public_base(state);
    if base.is_empty() {
        return HeaderValue::from_static(EDITOR_CSP);
    }
    HeaderValue::from_str(&format!("{EDITOR_CSP} {base}"))
        .unwrap_or_else(|_| HeaderValue::from_static(EDITOR_CSP))
}

/// The editor form carries the whole document: room for the largest one
/// `render::doc` accepts, percent-encoded (at most 3 bytes per byte), plus
/// 64 KiB for the other fields.
const EDITOR_FORM_BYTES: usize = 3 * doc::MAX_JSON_BYTES + 64 * 1024;

/// Revisions listed in the sidebar.
const SIDEBAR_REVISIONS: usize = 3;

/// The editor form. Missing fields count as empty.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct PostForm {
    title: String,
    summary: String,
    /// Empty keeps the current slug (or derives one from the title).
    slug: String,
    /// Comma-separated tag names.
    tags: String,
    /// TipTap JSON; empty keeps the current content.
    content_json: String,
    action: String,
    /// RFC 3339, for `schedule`.
    publish_at: String,
    /// `media.id` of the cover; empty for none.
    cover_media_id: String,
    /// `cover_media_id` as the page was loaded. When the form sends it, the
    /// cover changes only if `cover_media_id` differs: a tab left open does
    /// not undo a cover set elsewhere (the library's choose page).
    cover_loaded: Option<String>,
}

/// `POST /admin/posts/{id}/cover`: the library's "use as cover" form.
#[derive(Deserialize)]
pub(crate) struct CoverForm {
    /// `media.id`; empty removes the cover.
    #[serde(default)]
    media_id: String,
}

#[derive(Deserialize)]
pub(crate) struct EditQuery {
    saved: Option<String>,
    notice: Option<String>,
    /// After an import (`saved=imported`): images stored and missing.
    stored: Option<String>,
    missing: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Save,
    Publish,
    Schedule,
    Unschedule,
    Unpublish,
}

impl Action {
    pub(super) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "save" => Self::Save,
            "publish" => Self::Publish,
            "schedule" => Self::Schedule,
            "unschedule" => Self::Unschedule,
            "unpublish" => Self::Unpublish,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Publish => "publish",
            Self::Schedule => "schedule",
            Self::Unschedule => "unschedule",
            Self::Unpublish => "unpublish",
        }
    }

    /// `?saved=` after success.
    pub(super) fn saved(self) -> &'static str {
        match self {
            Self::Save => "draft",
            Self::Publish => "published",
            Self::Schedule => "scheduled",
            Self::Unschedule => "unscheduled",
            Self::Unpublish => "unpublished",
        }
    }

    /// `?notice=` when the post is not in a state the action applies to.
    pub(super) fn wrong_status_notice(self) -> &'static str {
        match self {
            Self::Save | Self::Publish | Self::Schedule => "already_published",
            Self::Unschedule => "not_scheduled",
            Self::Unpublish => "not_published",
        }
    }
}

/// Catalog keys of the messages shown next to each field.
#[derive(Default, Serialize)]
pub(super) struct FieldErrors {
    title: Option<&'static str>,
    summary: Option<&'static str>,
    slug: Option<&'static str>,
    tags: Option<&'static str>,
    cover: Option<&'static str>,
    content: Option<&'static str>,
    publish_at: Option<&'static str>,
    /// Anything not tied to one field.
    form: Option<&'static str>,
}

impl FieldErrors {
    /// The message for a service error, or `None` if it is not about the input.
    pub(super) fn from_service(err: &ServiceError) -> Option<Self> {
        let key = match err {
            ServiceError::Conflict("slug_taken") => "error.post_slug_taken",
            ServiceError::InvalidInput(key) => key,
            _ => return None,
        };
        let mut errors = Self::default();
        let slot = match key {
            "error.post_title" | "error.post_title_required" => &mut errors.title,
            "error.post_summary" => &mut errors.summary,
            "error.post_slug" | "error.post_slug_taken" => &mut errors.slug,
            "error.post_tags" => &mut errors.tags,
            "error.post_cover" => &mut errors.cover,
            "error.post_content" | "error.post_content_too_large" => &mut errors.content,
            "error.post_schedule_past" | "error.post_schedule_time" => &mut errors.publish_at,
            _ => &mut errors.form,
        };
        *slot = Some(key);
        Some(errors)
    }

    pub(super) fn publish_at(key: &'static str) -> Self {
        Self {
            publish_at: Some(key),
            ..Self::default()
        }
    }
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
        view.imported = crate::web::admin::import::notice_counts(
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

/// For a post not stored yet: the error `posts::publish` or
/// `posts::schedule` would give, checked before anything is stored.
fn unsaved_action_error(
    form: &PostForm,
    action: Action,
    at: Option<jiff::Timestamp>,
) -> Option<&'static str> {
    if !matches!(action, Action::Publish | Action::Schedule) {
        return None;
    }
    if form.title.trim().is_empty() {
        return Some("error.post_title_required");
    }
    match at {
        Some(at) if action == Action::Schedule && at <= jiff::Timestamp::now() => {
            Some("error.post_schedule_past")
        }
        _ => None,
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

/// A form's action and, for `schedule`, its time.
type Parsed = (Action, Option<jiff::Timestamp>);

/// The action and, for `schedule`, its time. An unknown action is a bad
/// request; a missing or unreadable time is a form error.
fn parse_action(form: &PostForm) -> Result<Result<Parsed, FieldErrors>, AppError> {
    let action = Action::parse(&form.action).ok_or(AppError::BadRequest)?;
    if action != Action::Schedule {
        return Ok(Ok((action, None)));
    }
    Ok(match form.publish_at.trim().parse::<jiff::Timestamp>() {
        Ok(at) => Ok((action, Some(at))),
        Err(_) => Err(FieldErrors::publish_at("error.post_schedule_time")),
    })
}

/// Tag names from the comma-separated field.
fn form_tags(form: &PostForm) -> Vec<&str> {
    form.tags
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect()
}

/// Whether the form changed the cover from the one its page was loaded
/// with. A form without `cover_loaded` always sets the cover it names.
fn cover_touched(form: &PostForm) -> bool {
    form.cover_loaded
        .as_deref()
        .is_none_or(|loaded| loaded.trim() != form.cover_media_id.trim())
}

/// The cover a form saves: the one it names when it changed it, else the
/// `stored` one. Empty is none; anything that is not a number becomes 0,
/// which no image has, so the save refuses it by the field.
fn form_cover(form: &PostForm, stored: Option<i64>) -> Option<i64> {
    if !cover_touched(form) {
        return stored;
    }
    match form.cover_media_id.trim() {
        "" => None,
        value => Some(value.parse().unwrap_or(0)),
    }
}

/// The draft a form saves; an empty `content_json` (no JavaScript) keeps
/// `current_content`, an untouched cover keeps `current_cover`.
fn form_draft<'a>(
    form: &'a PostForm,
    current_content: &'a str,
    current_cover: Option<i64>,
    tags: &'a [&'a str],
) -> Draft<'a> {
    let content_json = if form.content_json.trim().is_empty() {
        current_content
    } else {
        form.content_json.as_str()
    };
    Draft {
        title: &form.title,
        summary: &form.summary,
        slug: Some(form.slug.trim()).filter(|s| !s.is_empty()),
        content_json,
        tags,
        cover_media_id: form_cover(form, current_cover),
    }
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

/// The status change of `action` on post `id` (text or HTML); `at` is the
/// time of a `schedule`.
pub(super) async fn apply_action(
    state: &AppState,
    actor: &crate::services::users::User,
    id: i64,
    action: Action,
    at: Option<jiff::Timestamp>,
) -> Result<(), ServiceError> {
    let db = &state.db;
    match (action, at) {
        (Action::Save, _) => Ok(()),
        (Action::Publish, _) => posts::publish(db, actor, id).await,
        (Action::Schedule, Some(at)) => {
            posts::schedule(db, actor, id, at, jiff::Timestamp::now()).await
        }
        (Action::Schedule, None) => Err(ServiceError::InvalidInput("error.post_schedule_time")),
        (Action::Unschedule, _) => posts::unschedule(db, actor, id).await,
        (Action::Unpublish, _) => posts::unpublish(db, actor, id).await,
    }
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

pub(super) fn saved_key(value: &str) -> Option<&'static str> {
    Some(match value {
        "draft" => "editor.saved_draft",
        "published" => "editor.saved_published",
        "scheduled" => "editor.saved_scheduled",
        "unscheduled" => "editor.saved_unscheduled",
        "unpublished" => "editor.saved_unpublished",
        "restored" => "editor.saved_restored",
        "cover" => "editor.saved_cover",
        _ => return None,
    })
}

pub(super) fn notice_key(value: &str) -> Option<&'static str> {
    Some(match value {
        "already_published" => "editor.notice_already_published",
        "not_scheduled" => "editor.notice_not_scheduled",
        "not_published" => "editor.notice_not_published",
        "already_current" => "editor.notice_already_current",
        _ => return None,
    })
}

/// Everything the editor template shows.
#[derive(Default)]
struct View {
    id: Option<i64>,
    title: String,
    summary: String,
    slug: String,
    tags: String,
    content_json: String,
    status: String,
    published_at: Option<String>,
    /// When the current revision was saved: the editor offers a copy kept
    /// in the browser only if it is newer.
    revision_at: Option<String>,
    /// The current revision. Every manual save makes a newer one, so the
    /// editor clears its local copy only once this has grown.
    revision_id: Option<i64>,
    trashed: bool,
    /// (saved_at, title, content_json) of unsaved work.
    autosave: Option<(String, String, String)>,
    /// Manual revisions, newest first.
    revisions: Vec<RevisionSummary>,
    /// The action chosen in the status select, when a form came back.
    chosen: Option<Action>,
    publish_at: String,
    errors: FieldErrors,
    saved: Option<&'static str>,
    notice: Option<&'static str>,
    /// Just imported: (images stored, images missing).
    imported: Option<(u32, u32)>,
    /// The cover's `media.id`.
    cover: Option<i64>,
    /// The stored cover, sent back as `cover_loaded`; `cover` differs when
    /// a form that changed it came back.
    stored_cover: Option<i64>,
}

impl View {
    fn stored(editable: &Editable, revisions: Vec<RevisionSummary>) -> Self {
        let post = &editable.post;
        let tags: Vec<&str> = editable.tags.iter().map(|t| t.name.as_str()).collect();
        Self {
            id: Some(post.id),
            title: post.title.clone(),
            summary: post.summary.clone(),
            slug: post.slug.clone().unwrap_or_default(),
            tags: tags.join(", "),
            content_json: editable.revision.content_json.clone(),
            status: post.status.clone(),
            published_at: post.published_at.clone(),
            revision_at: Some(editable.revision.created_at.clone()),
            revision_id: Some(editable.revision.id),
            trashed: post.deleted_at.is_some(),
            autosave: editable.autosave.as_ref().map(|a| {
                (
                    a.created_at.clone(),
                    a.title.clone(),
                    a.content_json.clone(),
                )
            }),
            revisions: revisions.into_iter().filter(|r| !r.is_autosave).collect(),
            cover: post.cover_media_id,
            stored_cover: post.cover_media_id,
            publish_at: match post.status.as_str() {
                "scheduled" => post.published_at.clone().unwrap_or_default(),
                _ => String::new(),
            },
            ..Self::default()
        }
    }

    /// Put the submitted values over the stored ones.
    fn with_input(mut self, form: &PostForm) -> Self {
        self.title.clone_from(&form.title);
        self.summary.clone_from(&form.summary);
        self.slug.clone_from(&form.slug);
        self.tags.clone_from(&form.tags);
        if !form.content_json.trim().is_empty() {
            self.content_json.clone_from(&form.content_json);
        }
        self.publish_at.clone_from(&form.publish_at);
        self.cover = form_cover(form, self.stored_cover);
        self.chosen = Action::parse(&form.action);
        self
    }

    fn status(&self) -> &str {
        if self.status.is_empty() {
            "draft"
        } else {
            &self.status
        }
    }

    /// The status select: (action, option label, primary button label).
    /// The first entry describes the post as it is.
    fn choices(&self) -> &'static [(Action, &'static str, &'static str)] {
        match self.status() {
            "published" => &[
                (Action::Save, "editor.choice_published", "editor.update"),
                (
                    Action::Unpublish,
                    "editor.choice_unpublish",
                    "editor.unpublish",
                ),
            ],
            "scheduled" => &[
                (
                    Action::Schedule,
                    "editor.choice_schedule",
                    "editor.schedule",
                ),
                (
                    Action::Unschedule,
                    "editor.choice_draft",
                    "editor.unschedule",
                ),
                (Action::Publish, "editor.choice_publish", "editor.publish"),
            ],
            _ => &[
                (Action::Save, "editor.choice_draft", "editor.save_draft"),
                (
                    Action::Schedule,
                    "editor.choice_schedule",
                    "editor.schedule",
                ),
                (Action::Publish, "editor.choice_publish", "editor.publish"),
            ],
        }
    }

    /// The selected choice: the submitted one, else "Publish now" for a
    /// draft, else the post's current state.
    fn selected(&self) -> Action {
        let choices = self.choices();
        if let Some(chosen) = self
            .chosen
            .filter(|c| choices.iter().any(|(a, _, _)| a == c))
        {
            return chosen;
        }
        match self.status() {
            "published" => Action::Save,
            "scheduled" => Action::Schedule,
            _ => Action::Publish,
        }
    }
}

/// The current document as a JSON value, falling back to the empty one.
fn parse_doc(json: &str) -> serde_json::Value {
    serde_json::from_str(json)
        .or_else(|_| serde_json::from_str(doc::empty_doc()))
        .unwrap_or(serde_json::Value::Null)
}

async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    status: StatusCode,
    view: &View,
) -> Result<Response, AppError> {
    let locale = locale_for(headers, Some(current));
    let blog_fonts = crate::services::fonts::choice(&state.db).await?;
    let font_names: Vec<&str> = crate::render::fonts::CATALOG
        .iter()
        .map(|f| f.name)
        .collect();
    // A cover no longer in the library (a form that came back) shows as
    // none, so sending the form again removes it.
    let cover = match view.cover {
        Some(id) => library::get(&state.db, id)
            .await
            .map_err(AppError::Internal)?,
        None => None,
    };
    let content_json = if view.content_json.is_empty() {
        doc::empty_doc().to_string()
    } else {
        view.content_json.clone()
    };
    let selected = view.selected();
    let choices: Vec<Value> = view
        .choices()
        .iter()
        .map(|(action, label, button)| {
            context! {
                action => action.name(),
                label => *label,
                button => *button,
                selected => *action == selected,
            }
        })
        .collect();
    let primary = view
        .choices()
        .iter()
        .find(|(action, _, _)| *action == selected)
        .map_or("editor.publish", |(_, _, button)| *button);
    let status_key = match view.status() {
        "published" => "posts.status_published",
        "scheduled" => "posts.status_scheduled",
        _ => "posts.status_draft",
    };
    let revisions: Vec<Value> = view
        .revisions
        .iter()
        .take(SIDEBAR_REVISIONS)
        .map(|r| {
            // Shown until the browser formats the `<time>` element.
            let fallback: String = r.created_at.chars().take(16).collect();
            context! {
                title => &r.title,
                created_at => &r.created_at,
                fallback => fallback.replace('T', " "),
            }
        })
        .collect();
    // Handed to editor.js. `tojson` escapes `<`, `>`, `&` and `'`, so no
    // text in the post can end the `<script>` element.
    let data = context! {
        id => view.id,
        title => &view.title,
        content => Value::from(Serde(parse_doc(&content_json))),
        autosave => view.autosave.as_ref().map(|(saved_at, title, content)| context! {
            saved_at => saved_at,
            title => title,
            content => Value::from(Serde(parse_doc(content))),
        }),
        status => view.status(),
        published_at => &view.published_at,
        revision_at => &view.revision_at,
        revision_id => view.revision_id,
        read_only => view.trashed,
        csrf => &csrf.value,
        api_base => "/api/v1",
        i18n => Value::from(Serde(i18n::with_prefix(locale, "editor."))),
    };
    let page = Page {
        template: "editor.html",
        active: "posts",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            id => view.id,
            title => &view.title,
            summary => &view.summary,
            slug => &view.slug,
            tags => &view.tags,
            status => view.status(),
            status_key => status_key,
            trashed => view.trashed,
            choices => choices,
            primary_action => selected.name(),
            primary_label => primary,
            publish_at => &view.publish_at,
            revisions => revisions,
            errors => Value::from(Serde(&view.errors)),
            saved => view.saved,
            notice => view.notice,
            imported => view.imported.map(|(stored, missing)| context! { stored, missing }),
            cover_loaded => view.stored_cover,
            cover => cover.map(|row| context! {
                id => row.id,
                // Built from a checked media path: nothing to escape.
                thumb_url => Value::from_safe_string(row.thumb_url),
            }),
            data => data,
            fonts_css_url => Value::from_safe_string(blog_fonts.stylesheet_url()),
            fonts_data => serde_json::to_string(&font_names).unwrap_or_else(|_| "[]".into()),
        },
    };
    let html = render_page(state, headers, page).await?;
    let mut res = (status, html).into_response();
    res.headers_mut()
        .insert(header::CONTENT_SECURITY_POLICY, editor_csp(state));
    Ok(csrf.attach(res))
}
