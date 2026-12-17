//! The editor page: what it shows, its own content security policy and
//! the notices of the `?saved=` and `?notice=` values.

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use minijinja::value::Serde;
use minijinja::{Value, context};

use super::about_text::{editor_texts, text_key};
use super::import_pages::ABOUT_URL;
use super::post_form::{Action, FieldErrors, PostForm, form_cover};
use crate::app::AppState;
use crate::error::AppError;
use crate::render::doc;
use crate::services::library;
use crate::services::posts::{Editable, RevisionSummary};
use crate::web::admin::{Page, locale_for, render_page};
use crate::web::extract::{CsrfToken, CurrentUser};

/// The editor's own policy: TipTap sets inline styles, and embeds may load
/// YouTube and Vimeo players. Every other admin page keeps the strict one.
/// `form-action` comes last: `editor_csp` appends the public host to it.
const EDITOR_CSP: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' https: http: data:; frame-src https://www.youtube-nocookie.com https://player.vimeo.com; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

/// The editor policy without its `script-src` (the admin layer adds it), also
/// used by the revision preview, which shows the same content. In split mode
/// the preview form's redirect lands on the public host, which `form-action`
/// must allow.
pub(super) fn editor_csp(state: &AppState) -> HeaderValue {
    let base = super::public_base(state);
    if base.is_empty() {
        return HeaderValue::from_static(EDITOR_CSP);
    }
    HeaderValue::from_str(&format!("{EDITOR_CSP} {base}"))
        .unwrap_or_else(|_| HeaderValue::from_static(EDITOR_CSP))
}

/// Revisions listed in the sidebar.
const SIDEBAR_REVISIONS: usize = 3;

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
pub(super) struct View {
    pub(super) id: Option<i64>,
    /// The post is the About page: no slug, tags, cover, schedule or trash.
    pub(super) about: bool,
    pub(super) title: String,
    pub(super) summary: String,
    pub(super) slug: String,
    pub(super) tags: String,
    pub(super) content_json: String,
    pub(super) status: String,
    pub(super) published_at: Option<String>,
    /// When the current revision was saved: the editor offers a copy kept
    /// in the browser only if it is newer.
    pub(super) revision_at: Option<String>,
    /// The current revision. Every manual save makes a newer one, so the
    /// editor clears its local copy only once this has grown.
    pub(super) revision_id: Option<i64>,
    pub(super) trashed: bool,
    /// (saved_at, title, content_json) of unsaved work.
    pub(super) autosave: Option<(String, String, String)>,
    /// Manual revisions, newest first.
    pub(super) revisions: Vec<RevisionSummary>,
    /// The action chosen in the status select, when a form came back.
    pub(super) chosen: Option<Action>,
    pub(super) publish_at: String,
    pub(super) errors: FieldErrors,
    pub(super) saved: Option<&'static str>,
    pub(super) notice: Option<&'static str>,
    /// Just imported: (images stored, images missing).
    pub(super) imported: Option<(u32, u32)>,
    /// The cover's `media.id`.
    pub(super) cover: Option<i64>,
    /// The stored cover, sent back as `cover_loaded`; `cover` differs when
    /// a form that changed it came back.
    pub(super) stored_cover: Option<i64>,
}

impl View {
    pub(super) fn stored(editable: &Editable, revisions: Vec<RevisionSummary>) -> Self {
        let post = &editable.post;
        let tags: Vec<&str> = editable.tags.iter().map(|t| t.name.as_str()).collect();
        Self {
            id: Some(post.id),
            about: post.is_about(),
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
    pub(super) fn with_input(mut self, form: &PostForm) -> Self {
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
            // The form saves before its action: one the page refuses must
            // not be offered.
            "draft" if self.about => &[
                (Action::Save, "editor.choice_draft", "editor.save_draft"),
                (Action::Publish, "editor.choice_publish", "editor.publish"),
            ],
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

pub(super) async fn render(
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
        Some(id) => library::get(&state.db, id).await.map_err(AppError::from)?,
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
                label => text_key(view.about, label),
                button => text_key(view.about, button),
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
        i18n => Value::from(Serde(editor_texts(locale, view.about))),
    };
    let page = Page {
        template: "editor.html",
        active: if view.about { "blog" } else { "posts" },
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            id => view.id,
            about => view.about,
            tab_active => if view.about { "more" } else { "posts" },
            about_url => Value::from_safe_string(ABOUT_URL.to_string()),
            title => &view.title,
            summary => &view.summary,
            slug => &view.slug,
            tags => &view.tags,
            status => view.status(),
            status_key => status_key,
            trashed => view.trashed,
            choices => choices,
            primary_action => selected.name(),
            primary_label => text_key(view.about, primary),
            publish_at => &view.publish_at,
            revisions => revisions,
            errors => Value::from(Serde(&view.errors)),
            content_error => view.errors.content().map(|key| text_key(view.about, key)),
            saved => view.saved.map(|key| text_key(view.about, key)),
            notice => view.notice.map(|key| text_key(view.about, key)),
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
