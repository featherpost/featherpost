//! The `/admin/posts` area: its routes and the post list. The handlers of
//! the other pages are in the sibling files: the editor (`post_editor.rs`,
//! with `post_form.rs` and `post_editor_page.rs`), the pages of HTML posts
//! (`post_html.rs`), revisions (`post_revisions.rs`) and the trash
//! (`post_trash.rs`).

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, Redirect};
use axum::routing::{get, post};
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::permissions::Perm;
use crate::security::preview;
use crate::services::posts::{self, AdminFilter, AuthorFilter, PostListItem};
use crate::services::{access, accounts, views};
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};
use crate::web::middleware::require_perm;
use axum::middleware::from_fn;

use super::post_editor as editor;
use super::post_html as html;
use super::post_revisions as revisions;
use super::post_trash as trash;
use super::views_chart;

const PER_PAGE: u32 = 20;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin/posts", get(list).post(editor::create))
        .route("/admin/posts/new", get(editor::new_post))
        .route(
            "/admin/posts/html/new",
            get(html::new_page)
                .post(html::create)
                .layer(DefaultBodyLimit::max(html::UPLOAD_LIMIT))
                // Before the upload slot is taken and the body read.
                .route_layer(from_fn(|req, next| {
                    require_perm(Perm::HtmlPostUpload, req, next)
                })),
        )
        .route("/admin/posts/{id}/html", get(html::show).post(html::save))
        .route(
            "/admin/posts/{id}/html/versions",
            post(html::upload_version)
                .layer(DefaultBodyLimit::max(html::UPLOAD_LIMIT))
                .route_layer(from_fn(|req, next| {
                    require_perm(Perm::HtmlPostUpload, req, next)
                })),
        )
        .route(
            "/admin/posts/{id}/html/versions/{version}/current",
            post(html::make_current),
        )
        .route("/admin/posts/{id}", post(editor::update))
        .route("/admin/posts/{id}/edit", get(editor::edit))
        .route("/admin/posts/{id}/cover", post(editor::set_cover))
        .route("/admin/posts/{id}/revisions", get(revisions::show))
        .route("/admin/posts/{id}/preview", post(preview))
        .route("/admin/posts/{id}/trash", post(trash::trash))
        .route("/admin/posts/{id}/restore", post(trash::restore))
        .route(
            "/admin/posts/{id}/purge",
            get(trash::confirm_purge).post(trash::purge),
        )
        .route(
            "/admin/posts/{id}/revisions/{revision_id}/restore",
            post(revisions::restore),
        )
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
    q: Option<String>,
    /// Parsed by hand: a stray `page=abc` shows page 1 instead of an error.
    page: Option<String>,
    /// `trashed`, `restored`, `purged`, `in_trash` or `not_in_trash`.
    notice: Option<String>,
    /// The post the notice is about (for the Undo form); numeric or ignored.
    post: Option<String>,
    /// `mine` or the ID of an account; anything else, an unknown ID
    /// included, shows everybody's posts (an author only ever sees their own).
    author: Option<String>,
    /// A tag's slug; an unknown one is dropped.
    tag: Option<String>,
}

/// The `author` query value as a filter.
fn author_filter(value: Option<&str>) -> AuthorFilter {
    match value.map(str::trim) {
        Some("mine") => AuthorFilter::Mine,
        Some(id) => id
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .map_or(AuthorFilter::Any, AuthorFilter::User),
        None => AuthorFilter::Any,
    }
}

/// The tabs, in display order: query value, catalog key, filter.
const TABS: [(&str, &str, AdminFilter); 6] = [
    ("all", "posts.tab_all", AdminFilter::All),
    ("published", "posts.tab_published", AdminFilter::Published),
    ("draft", "posts.tab_draft", AdminFilter::Drafts),
    ("scheduled", "posts.tab_scheduled", AdminFilter::Scheduled),
    ("html", "posts.tab_html", AdminFilter::Html),
    ("trash", "posts.tab_trash", AdminFilter::Trash),
];

/// The catalog key of a post status's label.
pub(super) fn status_key(status: &str) -> &'static str {
    match status {
        "published" => "posts.status_published",
        "scheduled" => "posts.status_scheduled",
        _ => "posts.status_draft",
    }
}

/// The views of a row: its total and whether it links to the post's page.
struct RowViews {
    text: String,
    label: String,
    linked: bool,
}

/// One table row for the template.
fn row(item: PostListItem, public_base: &str, views: RowViews) -> Value {
    let status_key = status_key(&item.status);
    let view_url = match (&item.slug, item.status.as_str()) {
        (Some(slug), "published") if item.deleted_at.is_none() => {
            Some(format!("{public_base}/posts/{slug}"))
        }
        _ => None,
    };
    // An HTML post is edited on its own page, not in the rich-text editor.
    let edit_url = if item.kind == "html" {
        format!("/admin/posts/{}/html", item.id)
    } else {
        format!("/admin/posts/{}/edit", item.id)
    };
    // `updated_at` is RFC 3339 UTC; its first ten characters are the date,
    // shown until the browser formats the `<time>` element.
    let updated_date: String = item.updated_at.chars().take(10).collect();
    let stats = views
        .linked
        .then(|| Value::from_safe_string(format!("/admin/posts/{}/stats", item.id)));
    context! {
        stats_url => stats,
        views => views.text,
        views_label => views.label,
        id => item.id,
        title => item.title,
        slug => item.slug,
        status => item.status,
        status_key => status_key,
        tags => item.tags.iter().map(|t| context! { name => &t.name, slug => &t.slug }).collect::<Vec<_>>(),
        updated_at => item.updated_at,
        updated_date => updated_date,
        view_url => view_url,
        html => item.kind == "html",
        author_name => item.author_name,
        // Built from a number: nothing to escape (minijinja would escape `/`).
        edit_url => Value::from_safe_string(edit_url),
    }
}

/// `https://{PUBLIC_HOST}` when the blog has its own host, else empty so
/// links stay relative.
pub(crate) fn public_base(state: &AppState) -> String {
    state.cfg.separate_public_origin().unwrap_or_default()
}

/// `POST /admin/posts/{id}/preview`: sign a short-lived link and send the
/// browser to the public host. Saves nothing; the form carries only `_csrf`.
async fn preview(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    CsrfForm(_): CsrfForm<trash::Empty>,
) -> Result<Redirect, AppError> {
    Ok(Redirect::to(&preview_link(&state, &current, id).await?))
}

/// A signed, short-lived link to post `id` on the public host. Unknown and
/// trashed posts get none.
pub(super) async fn preview_link(
    state: &AppState,
    current: &CurrentUser,
    id: i64,
) -> Result<String, AppError> {
    posts::check_previewable(&state.db, &current.user, id).await?;
    let expires_at = jiff::Timestamp::now().as_second() + preview::PREVIEW_TTL_SECS;
    let token = preview::sign(&state.preview_key, id, expires_at);
    Ok(format!("{}/preview/{token}", public_base(state)))
}

/// The `author` query value of a filter (`None` for everybody's posts).
fn author_value(author: AuthorFilter) -> Option<String> {
    match author {
        AuthorFilter::Any => None,
        AuthorFilter::Mine => Some("mine".to_string()),
        AuthorFilter::User(id) => Some(id.to_string()),
    }
}

/// A list URL for a tab, search text, page, author and tag filter.
fn list_url(status: &str, q: &str, page: u32, author: AuthorFilter, tag: &str) -> String {
    let mut pairs: Vec<(&str, String)> = Vec::new();
    if status != "all" {
        pairs.push(("status", status.to_string()));
    }
    if !q.is_empty() {
        pairs.push(("q", q.to_string()));
    }
    if page > 1 {
        pairs.push(("page", page.to_string()));
    }
    if let Some(value) = author_value(author) {
        pairs.push(("author", value));
    }
    if !tag.is_empty() {
        pairs.push(("tag", tag.to_string()));
    }
    let query = serde_urlencoded::to_string(&pairs).unwrap_or_default();
    if query.is_empty() {
        "/admin/posts".to_string()
    } else {
        format!("/admin/posts?{query}")
    }
}

async fn list(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<ListQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Html<String>, AppError> {
    // The HTML tab is for those who may upload HTML posts.
    let html_tab = access::can(&current.user, Perm::HtmlPostUpload);
    let (status, filter) = TABS
        .iter()
        .filter(|(name, _, _)| html_tab || *name != "html")
        .find(|(name, _, _)| Some(*name) == query.status.as_deref())
        .map_or(("all", AdminFilter::All), |(name, _, f)| (*name, *f));
    // Search only applies to the "All" tab.
    let q = match (status, query.q.as_deref().map(str::trim)) {
        ("all", Some(q)) => q.to_string(),
        _ => String::new(),
    };
    let page_no = query
        .page
        .as_deref()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);

    // Those who see only their own posts have no filter to keep.
    let all_posts = access::can(&current.user, Perm::PostEditAny);
    let people = if all_posts {
        accounts::post_authors(&state.db, &current.user).await?
    } else {
        Vec::new()
    };
    let author = match author_filter(query.author.as_deref()) {
        _ if !all_posts => AuthorFilter::Any,
        // No such account: everybody's posts, and the value is dropped from
        // every link, so the list and the filter agree.
        AuthorFilter::User(id) if !people.iter().any(|p| p.id == id) => AuthorFilter::Any,
        author => author,
    };
    // The tag filter's choices; an unknown slug shows every tag's posts.
    let tags = posts::admin_tags(&state.db, &current.user).await?;
    let tag = query
        .tag
        .as_deref()
        .filter(|_| q.is_empty())
        .map(str::trim)
        .and_then(|slug| tags.iter().find(|t| t.slug == slug));
    let tag_id = tag.map(|t| t.id);
    let tag_slug = tag.map(|t| t.slug.clone()).unwrap_or_default();
    let fetch = |page_no| {
        let (db, actor, q) = (&state.db, &current.user, &q);
        async move {
            if q.is_empty() {
                posts::list_admin_tagged(db, actor, filter, author, tag_id, page_no, PER_PAGE).await
            } else {
                posts::search_admin(db, actor, q, author, page_no, PER_PAGE).await
            }
        }
    };
    let mut result = fetch(page_no).await?;
    let pages = result.pages();
    // A page past the end (e.g. after trashing the only post on the last
    // page) shows the last page instead of an empty list.
    if result.page > pages {
        result = fetch(pages).await?;
    }
    let first = if result.total == 0 {
        0
    } else {
        i64::from(result.page - 1) * i64::from(PER_PAGE) + 1
    };
    let last = first + i64::try_from(result.items.len()).unwrap_or(0) - 1;
    let base = public_base(&state);
    let total = result.total;
    let current_page = result.page;
    let ids: Vec<i64> = result.items.iter().map(|i| i.id).collect();
    let locale = super::locale_for(&headers, Some(&current));
    // The list still shows when the numbers cannot be read.
    let totals = views::totals(&state.db, &current.user, &ids)
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(?err, "cannot read the page views");
            std::collections::HashMap::new()
        });
    let rows: Vec<Value> = result
        .items
        .into_iter()
        .map(|i| {
            let total = totals.get(&i.id).copied().unwrap_or(0);
            let text = views_chart::count(locale, total);
            let key = if total == 1 {
                "stats.post_link_one"
            } else {
                "stats.post_link"
            };
            let views = RowViews {
                label: views_chart::fill(locale, key, &[("n", text.clone())]),
                linked: views::has_stats(&i.status, i.published_at.as_deref(), total),
                text,
            };
            row(i, &base, views)
        })
        .collect();
    let tabs: Vec<Value> = TABS
        .iter()
        .filter(|(name, _, _)| html_tab || *name != "html")
        .map(|(name, key, _)| {
            context! {
                key => *key,
                href => list_url(name, "", 1, author, &tag_slug),
                current => *name == status,
            }
        })
        .collect();

    // The author filter's choices: everybody, mine, then each person.
    let authors: Option<Vec<Value>> = if all_posts {
        let selected = author_value(author).unwrap_or_default();
        let mut choices = vec![
            (String::new(), super::text(locale, "posts.author_any")),
            ("mine".to_string(), super::text(locale, "posts.author_mine")),
        ];
        choices.extend(people.into_iter().map(|p| {
            let label = if p.locked {
                super::text(locale, "posts.author_locked").replace("{name}", &p.display_name)
            } else {
                p.display_name
            };
            (p.id.to_string(), label)
        }));
        Some(
            choices
                .into_iter()
                .map(|(value, label)| {
                    context! { selected => value == selected, value => value, label => label }
                })
                .collect(),
        )
    } else {
        None
    };

    // Search does not filter by tag, so the filter is not offered with it.
    let tag_choices: Option<Vec<Value>> = (q.is_empty() && !tags.is_empty()).then(|| {
        let mut choices = vec![context! {
            value => "",
            label => super::text(locale, "posts.tag_any"),
            selected => tag_slug.is_empty(),
        }];
        choices.extend(tags.iter().map(|t| {
            context! { value => &t.slug, label => &t.name, selected => t.slug == tag_slug }
        }));
        choices
    });
    let notice = query.notice.as_deref().and_then(trash::notice_key);
    let undo_id = match (query.notice.as_deref(), query.post.as_deref()) {
        (Some("trashed"), Some(id)) => id.parse::<i64>().ok(),
        _ => None,
    };

    let page = super::Page {
        template: "posts.html",
        active: "posts",
        user: Some(&current),
        csrf: Some(csrf.value.as_str()),
        extra: context! {
            rows => rows,
            notice => notice,
            undo_id => undo_id,
            status_tabs => tabs,
            status => status,
            q => &q,
            authors => authors,
            author => author_value(author),
            first => first,
            last => last,
            total => total,
            tags => tag_choices,
            tag => &tag_slug,
            clear_filters_url => list_url(status, "", 1, AuthorFilter::Any, ""),
            prev_url => (current_page > 1).then(|| list_url(status, &q, current_page - 1, author, &tag_slug)),
            next_url => (current_page < pages).then(|| list_url(status, &q, current_page + 1, author, &tag_slug)),
        },
    };
    super::render_page(&state, &headers, page).await
}
