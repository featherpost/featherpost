//! The editor form: its fields, the status action it asks for (shared with
//! the HTML post page), the draft it saves and the messages shown next to
//! each field when the save is refused.

use serde::{Deserialize, Serialize};

use crate::app::AppState;
use crate::error::AppError;
use crate::services::ServiceError;
use crate::services::portfolio;
use crate::services::posts::{self, Draft};

/// The editor form. Missing fields count as empty.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct PostForm {
    pub(super) title: String,
    pub(super) summary: String,
    /// Empty keeps the current slug (or derives one from the title).
    pub(super) slug: String,
    /// Comma-separated tag names.
    pub(super) tags: String,
    /// TipTap JSON; empty keeps the current content.
    pub(super) content_json: String,
    pub(super) action: String,
    /// RFC 3339, for `schedule`.
    pub(super) publish_at: String,
    /// `media.id` of the cover; empty for none.
    pub(super) cover_media_id: String,
    /// `cover_media_id` as the page was loaded. When the form sends it, the
    /// cover changes only if `cover_media_id` differs: a tab left open does
    /// not undo a cover set elsewhere (the library's choose page).
    pub(super) cover_loaded: Option<String>,
}

/// `POST /admin/posts/{id}/cover`: the library's "use as cover" form.
#[derive(Deserialize)]
pub(crate) struct CoverForm {
    /// `media.id`; empty removes the cover.
    #[serde(default)]
    pub(super) media_id: String,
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

    pub(super) fn name(self) -> &'static str {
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

    /// The message about the text itself.
    pub(super) fn content(&self) -> Option<&'static str> {
        self.content
    }

    pub(super) fn publish_at(key: &'static str) -> Self {
        Self {
            publish_at: Some(key),
            ..Self::default()
        }
    }
}

/// For a post not stored yet: the error `posts::publish` or
/// `posts::schedule` would give, checked before anything is stored.
pub(super) fn unsaved_action_error(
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

/// A form's action and, for `schedule`, its time.
type Parsed = (Action, Option<jiff::Timestamp>);

/// The action and, for `schedule`, its time. An unknown action is a bad
/// request; a missing or unreadable time is a form error.
pub(super) fn parse_action(form: &PostForm) -> Result<Result<Parsed, FieldErrors>, AppError> {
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
pub(super) fn form_tags(form: &PostForm) -> Vec<&str> {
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
pub(super) fn form_cover(form: &PostForm, stored: Option<i64>) -> Option<i64> {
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
pub(super) fn form_draft<'a>(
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
        (Action::Publish, _) => match posts::publish(db, actor, id).await {
            // The portfolio has its own way, which needs its domain.
            Err(ServiceError::Conflict("portfolio_page")) => {
                portfolio::publish(&state.cfg, db, actor, id).await
            }
            done => done,
        },
        (Action::Schedule, Some(at)) => {
            posts::schedule(db, actor, id, at, jiff::Timestamp::now()).await
        }
        (Action::Schedule, None) => Err(ServiceError::InvalidInput("error.post_schedule_time")),
        (Action::Unschedule, _) => posts::unschedule(db, actor, id).await,
        (Action::Unpublish, _) => posts::unpublish(db, actor, id).await,
    }
}
