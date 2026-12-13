//! The Images library: the stored images in a grid with filters and
//! search, the details of one image (alt text, posts using it, its link),
//! upload of one or more images and deletion of unused ones.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use minijinja::{Value, context};
use serde::Deserialize;

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::{self, Locale};
use crate::services::ServiceError;
use crate::services::library::{self, Filter, Kind, LibraryError, MediaRow, UploadFile};
use crate::services::media::ImageProblem;
use crate::services::posts;
use crate::services::staging;
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};
use crate::web::upload::MediaUpload;
use crate::web::upload_file::CsrfUploadToFile;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/admin/media",
            get(show)
                .post(upload)
                .layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/admin/media/{id}", axum::routing::post(save_alt))
        .route("/admin/media/{id}/delete", get(confirm_delete).post(delete))
}

/// Request body limit of an upload of several images: past it the file
/// being read is refused (and the ones before it kept).
const UPLOAD_LIMIT: usize = 100 * 1024 * 1024 + 1024 * 1024;

/// The filter tabs, in display order: query value, catalog key, kind.
const TABS: [(&str, &str, Kind); 3] = [
    ("all", "media.tab_all", Kind::All),
    ("used", "media.tab_used", Kind::Used),
    ("unused", "media.tab_unused", Kind::Unused),
];

/// The page's place in the library: filter, search and page. Parsed by
/// hand: a stray value shows the default instead of an error.
#[derive(Deserialize, Default)]
struct Place {
    filter: Option<String>,
    q: Option<String>,
    page: Option<String>,
    /// `post:<id>`: choosing the cover of that post (works without
    /// JavaScript: each tile is a form).
    pick: Option<String>,
}

#[derive(Deserialize)]
struct ShowQuery {
    #[serde(flatten)]
    place: Place,
    id: Option<String>,
    /// `alt` after the alt text was saved.
    saved: Option<String>,
    /// Set after an image was deleted.
    deleted: Option<String>,
}

#[derive(Deserialize)]
struct AltForm {
    #[serde(default)]
    alt: String,
    #[serde(flatten)]
    place: Place,
}

#[derive(Deserialize)]
struct Empty {}

/// A parsed [`Place`].
struct Spot {
    filter: &'static str,
    kind: Kind,
    q: String,
    page: u32,
    /// The post whose cover is being chosen.
    pick: Option<i64>,
}

impl Place {
    fn spot(&self) -> Spot {
        let (filter, kind) = TABS
            .iter()
            .find(|(name, _, _)| Some(*name) == self.filter.as_deref())
            .map_or(("all", Kind::All), |(name, _, kind)| (*name, *kind));
        Spot {
            filter,
            kind,
            q: self.q.as_deref().unwrap_or_default().trim().to_string(),
            page: self
                .page
                .as_deref()
                .and_then(|p| p.parse().ok())
                .unwrap_or(1)
                .max(1),
            pick: self
                .pick
                .as_deref()
                .and_then(|p| p.strip_prefix("post:"))
                .and_then(|id| id.parse().ok()),
        }
    }
}

impl Spot {
    /// The library URL of this place, with `extra` query pairs.
    fn url(&self, page: u32, extra: &[(&str, String)]) -> String {
        let mut pairs: Vec<(&str, String)> = Vec::new();
        if self.filter != "all" {
            pairs.push(("filter", self.filter.to_string()));
        }
        if !self.q.is_empty() {
            pairs.push(("q", self.q.clone()));
        }
        if page > 1 {
            pairs.push(("page", page.to_string()));
        }
        if let Some(id) = self.pick {
            pairs.push(("pick", format!("post:{id}")));
        }
        pairs.extend(extra.iter().cloned());
        let query = serde_urlencoded::to_string(&pairs).unwrap_or_default();
        if query.is_empty() {
            "/admin/media".to_string()
        } else {
            format!("/admin/media?{query}")
        }
    }
}

/// What the page shows besides the library itself.
#[derive(Default)]
struct Extras {
    /// The open image.
    id: Option<i64>,
    /// Catalog key of a notice.
    notice: Option<&'static str>,
    /// Refused uploads, ready to show.
    errors: Vec<String>,
    /// The upload was refused because the disk is full: `errors` holds
    /// that message, shown with a link to the Storage page.
    disk_full: bool,
    /// The alt text sent, and why it was refused.
    alt_error: Option<(String, &'static str)>,
}

async fn show(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(query): Query<ShowQuery>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let extras = Extras {
        id: query.id.as_deref().and_then(|id| id.parse().ok()),
        notice: match (query.saved.as_deref(), query.deleted.is_some()) {
            (Some("alt"), _) => Some("media.saved_alt"),
            (_, true) => Some("media.deleted"),
            _ => None,
        },
        ..Extras::default()
    };
    let spot = query.place.spot();
    render(
        &state,
        &headers,
        &current,
        &csrf,
        &spot,
        StatusCode::OK,
        extras,
    )
    .await
}

/// `POST /admin/media`: store each file in turn under the one upload slot.
/// All stored: back to the page with the last one open (while choosing a
/// cover, `?pick=` in the action: back to that choice). Otherwise the page
/// lists what was refused (the stored ones are kept).
async fn upload(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    Query(place): Query<Place>,
    csrf: CsrfToken,
    headers: HeaderMap,
    mut upload: CsrfUploadToFile<MediaUpload>,
) -> Result<Response, AppError> {
    let locale = super::locale_for(&headers, Some(&current));
    if let Some(percent) = upload.disk_full {
        let spot = Place {
            pick: place.pick,
            ..Place::default()
        }
        .spot();
        let extras = Extras {
            errors: vec![super::disk_full_text(locale, percent)],
            disk_full: true,
            ..Extras::default()
        };
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        return render(&state, &headers, &current, &csrf, &spot, status, extras).await;
    }
    let permit = Arc::new(upload.take_permit().await);
    let dir = staging::temp_dir_in(&state.cfg.tmp_dir());
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|err| AppError::Internal(err.into()))?;
    let result = store_all(&state, &current, &permit, &mut upload, &dir, locale).await;
    let cleanup = dir.clone();
    // Cleanup only: a folder left behind goes with the next temporary-folder sweep.
    let _ = tokio::task::spawn_blocking(move || staging::remove_dir(&cleanup)).await;
    let (last, errors) = result?;
    drop(permit);
    let spot = Place {
        pick: place.pick,
        ..Place::default()
    }
    .spot();
    if errors.is_empty()
        && let Some(id) = last
    {
        let url = match spot.pick {
            Some(_) => spot.url(1, &[]),
            None => format!("/admin/media?id={id}"),
        };
        return Ok(Redirect::to(&url).into_response());
    }
    let status = if last.is_some() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    let extras = Extras {
        id: last,
        errors,
        ..Extras::default()
    };
    render(&state, &headers, &current, &csrf, &spot, status, extras).await
}

/// Write the files of `upload` into `dir` and store each; returns the last
/// stored ID and the messages of the refused files.
async fn store_all(
    state: &AppState,
    current: &CurrentUser,
    permit: &Arc<tokio::sync::SemaphorePermit<'static>>,
    upload: &mut CsrfUploadToFile<MediaUpload>,
    dir: &std::path::Path,
    locale: Locale,
) -> Result<(Option<i64>, Vec<String>), AppError> {
    let files = upload
        .save_all(dir)
        .await
        .map_err(|err| AppError::Internal(err.into()))?;
    let parts = state.library_parts();
    let mut last = None;
    let mut errors = Vec::new();
    for file in files {
        let file = match file {
            Ok(file) => file,
            Err((name, key)) => {
                errors.push(message(locale, key, &name));
                continue;
            }
        };
        let name = file.name.clone();
        let file = UploadFile {
            name: file.name,
            path: file.path,
            size: file.size,
        };
        match library::upload(&parts, &current.user, permit, file).await {
            Ok(row) => last = Some(row.id),
            Err(LibraryError::Image(problem)) => {
                errors.push(message(locale, problem_key(problem), &name));
            }
            Err(LibraryError::Busy(_)) => {
                // The next files would wait as long: they are left out.
                errors.push(message(locale, "media.upload_busy", &name));
                break;
            }
            Err(err) => return Err(library_error(err)),
        }
    }
    Ok((last, errors))
}

fn problem_key(problem: ImageProblem) -> &'static str {
    match problem {
        ImageProblem::UnsupportedType => "error.media_unsupported",
        ImageProblem::Invalid => "error.media_invalid",
        ImageProblem::TooLarge => "error.media_too_large",
    }
}

/// The catalog text of `key` with `{name}` filled.
fn message(locale: Locale, key: &str, name: &str) -> String {
    i18n::translate(locale, key)
        .unwrap_or(key)
        .replace("{name}", name)
}

fn library_error(err: LibraryError) -> AppError {
    match err {
        LibraryError::NotFound => AppError::NotFound,
        LibraryError::InUse => AppError::Conflict,
        LibraryError::AltTooLong | LibraryError::Image(_) => AppError::Unprocessable,
        LibraryError::Busy(_) => AppError::Busy,
        LibraryError::Internal(err) => AppError::Internal(err),
    }
}

/// `POST /admin/media/{id}`: save the alt text.
async fn save_alt(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(form): CsrfForm<AltForm>,
) -> Result<Response, AppError> {
    let spot = form.place.spot();
    match library::set_alt(&state.db, &current.user, id, &form.alt).await {
        Ok(()) => {
            let url = spot.url(
                spot.page,
                &[("id", id.to_string()), ("saved", "alt".to_string())],
            );
            Ok(Redirect::to(&url).into_response())
        }
        Err(LibraryError::AltTooLong) => {
            let extras = Extras {
                id: Some(id),
                alt_error: Some((form.alt, "error.alt_too_long")),
                ..Extras::default()
            };
            render(
                &state,
                &headers,
                &current,
                &csrf,
                &spot,
                StatusCode::UNPROCESSABLE_ENTITY,
                extras,
            )
            .await
        }
        Err(err) => Err(library_error(err)),
    }
}

/// `GET /admin/media/{id}/delete`: confirm, or the posts that use it.
async fn confirm_delete(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    render_delete(&state, &headers, &current, &csrf, id, StatusCode::OK).await
}

/// `POST /admin/media/{id}/delete`.
async fn delete(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<i64>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    match library::delete(&state.db, &state.cfg.media_dir(), &current.user, id).await {
        Ok(()) => Ok(Redirect::to("/admin/media?deleted=1").into_response()),
        // Used in the meantime: the page now lists the posts.
        Err(LibraryError::InUse) => {
            render_delete(&state, &headers, &current, &csrf, id, StatusCode::CONFLICT).await
        }
        Err(err) => Err(library_error(err)),
    }
}

async fn render_delete(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    id: i64,
    status: StatusCode,
) -> Result<Response, AppError> {
    // An image the user may not delete has no delete page either.
    let row = library::get(&state.db, id)
        .await
        .map_err(AppError::Internal)?
        .filter(|row| library::may_manage(&current.user, row.uploaded_by))
        .ok_or(AppError::NotFound)?;
    let (used_by, more) = used_by(state, current, id).await?;
    let page = super::Page {
        template: "media_delete.html",
        active: "media",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "media",
            image => context! {
                id => row.id,
                name => &row.name,
                alt => &row.alt,
                thumb_url => safe(&row.thumb_url),
                used => row.used,
            },
            used_by => used_by,
            used_more => more,
            back_url => format!("/admin/media?id={id}"),
        },
    };
    let html = super::render_page(state, headers, page).await?;
    Ok(csrf.attach((status, html).into_response()))
}

/// The posts using image `id` that `current` may see, for the template,
/// and how many more of those there are.
async fn used_by(
    state: &AppState,
    current: &CurrentUser,
    id: i64,
) -> Result<(Vec<Value>, i64), AppError> {
    let (posts, total) = library::used_by(&state.db, Some(&current.user), id, library::USED_BY_MAX)
        .await
        .map_err(AppError::Internal)?;
    let more = total - i64::try_from(posts.len()).unwrap_or(0);
    let posts = posts
        .into_iter()
        .map(|post| {
            // Built from a number: nothing to escape.
            let edit_url = if post.kind == "html" {
                format!("/admin/posts/{}/html", post.id)
            } else {
                format!("/admin/posts/{}/edit", post.id)
            };
            context! { title => post.title, edit_url => safe(&edit_url) }
        })
        .collect();
    Ok((posts, more.max(0)))
}

/// A URL built by this module from numbers, validated media paths and the
/// configured host: nothing to escape (minijinja would escape its `/`).
fn safe(url: &str) -> Value {
    Value::from_safe_string(url.to_string())
}

/// `512 B`, `24 KB`, `1.4 MB`, `18.4 GB`; Vietnamese writes `1,4 MB`.
fn size_label(locale: Locale, bytes: u64) -> String {
    const KB: u64 = 1024;
    #[allow(clippy::cast_precision_loss)] // A label: one decimal is all it shows.
    let decimal = |unit: u64, name: &str| {
        let text = format!("{:.1} {name}", bytes as f64 / unit as f64);
        match locale {
            Locale::Vi => text.replace('.', ","),
            Locale::En => text,
        }
    };
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < KB * KB {
        format!("{} KB", (bytes + KB / 2) / KB)
    } else if bytes < KB * KB * KB {
        decimal(KB * KB, "MB")
    } else {
        decimal(KB * KB * KB, "GB")
    }
}

/// The catalog key (and count) of what the media job did with an image,
/// and whether it is a warning.
fn variants_state(row: &MediaRow) -> (&'static str, usize, bool) {
    if row.variant_error.as_deref() == Some("clean") {
        return ("media.variants_clean", 0, true);
    }
    match (&row.variants, row.variant_error.as_deref()) {
        (None, _) => ("media.variants_pending", 0, false),
        (Some(v), _) if v.len() == 1 => ("media.variants_made_one", 1, false),
        (Some(v), _) if !v.is_empty() => ("media.variants_made", v.len(), false),
        (Some(_), None | Some("small")) => ("media.variants_small", 0, false),
        (Some(_), Some("animated")) => ("media.variants_animated", 0, false),
        (Some(_), Some("too_many_pixels")) => ("media.variants_too_large", 0, false),
        (Some(_), Some(_)) => ("media.variants_failed", 0, false),
    }
}

async fn render(
    state: &AppState,
    headers: &HeaderMap,
    current: &CurrentUser,
    csrf: &CsrfToken,
    spot: &Spot,
    status: StatusCode,
    extras: Extras,
) -> Result<Response, AppError> {
    let locale = super::locale_for(headers, Some(current));
    let filter = Filter {
        kind: spot.kind,
        q: (!spot.q.is_empty()).then(|| spot.q.clone()),
        page: spot.page,
    };
    let result = library::list(&state.db, &filter)
        .await
        .map_err(AppError::Internal)?;
    let (count, bytes) = library::summary(&state.db)
        .await
        .map_err(AppError::Internal)?;
    let pages = result.pages();
    let current_page = result.page;
    let first = if result.total == 0 {
        0
    } else {
        i64::from(current_page - 1) * i64::from(library::PER_PAGE) + 1
    };
    let last = first + i64::try_from(result.items.len()).unwrap_or(0) - 1;

    let tiles: Vec<Value> = result
        .items
        .iter()
        .map(|row| {
            context! {
                id => row.id,
                name => &row.name,
                alt => &row.alt,
                thumb_url => safe(&row.thumb_url),
                href => spot.url(current_page, &[("id", row.id.to_string())]),
                selected => Some(row.id) == extras.id,
                used => row.used,
            }
        })
        .collect();
    let tabs: Vec<Value> = TABS
        .iter()
        .map(|(name, key, _)| {
            let tab = Spot {
                filter: name,
                kind: Kind::All,
                q: String::new(),
                page: 1,
                pick: spot.pick,
            };
            context! {
                key => *key,
                href => tab.url(1, &[]),
                current => *name == spot.filter,
            }
        })
        .collect();

    // Choosing a cover: the post must exist and not be in the trash.
    let pick = match spot.pick {
        Some(id) => match posts::get(&state.db, &current.user, id).await {
            Ok(post) if post.deleted_at.is_none() => Some(post),
            Ok(_) | Err(ServiceError::NotFound) => None,
            Err(err) => return Err(err.into()),
        },
        None => None,
    };
    let pick_value = pick.as_ref().map(|post| {
        let back_url = if post.kind == "html" {
            format!("/admin/posts/{}/html", post.id)
        } else {
            format!("/admin/posts/{}/edit", post.id)
        };
        context! {
            id => post.id,
            title => &post.title,
            // Built from a number: nothing to escape.
            back_url => safe(&back_url),
            action => safe(&format!("/admin/posts/{}/cover", post.id)),
        }
    });
    let selected = match extras.id.filter(|_| pick.is_none()) {
        Some(id) => library::get(&state.db, id)
            .await
            .map_err(AppError::Internal)?,
        None => None,
    };
    let details = match &selected {
        Some(row) => {
            let (used_by, more) = used_by(state, current, row.id).await?;
            let (variants_key, variants_n, warning) = variants_state(row);
            let (alt, alt_error) = match &extras.alt_error {
                Some((sent, key)) => (sent.as_str(), Some(*key)),
                None => (row.alt.as_str(), None),
            };
            Some(context! {
                id => row.id,
                name => &row.name,
                url => safe(&row.url),
                thumb_url => safe(&row.thumb_url),
                copy_url => safe(&format!("{}{}", super::public_base(state), row.url)),
                width => row.width,
                height => row.height,
                size => size_label(locale, row.size_bytes),
                variants_key => variants_key,
                variants_n => variants_n,
                variants_warning => warning,
                alt => alt,
                saved_alt => &row.alt,
                alt_error => alt_error,
                used => row.used,
                used_by => used_by,
                used_more => more,
                close_url => spot.url(current_page, &[]),
            })
        }
        None => None,
    };
    let count_key = if count == 1 {
        "media.count_one"
    } else {
        "media.count"
    };

    let page = super::Page {
        template: "media.html",
        active: "media",
        user: Some(current),
        csrf: Some(&csrf.value),
        extra: context! {
            tab_active => "media",
            count => count,
            count_key => count_key,
            total_size => size_label(locale, bytes),
            filter_tabs => tabs,
            filter => spot.filter,
            q => &spot.q,
            page => current_page,
            tiles => tiles,
            details => details,
            pick => pick_value,
            notice => extras.notice,
            errors => extras.errors,
            disk_full => extras.disk_full,
            first => first,
            last => last,
            total => result.total,
            prev_url => (current_page > 1).then(|| spot.url(current_page - 1, &[])),
            next_url => (current_page < pages).then(|| spot.url(current_page + 1, &[])),
        },
    };
    let html = super::render_page(state, headers, page).await?;
    Ok(csrf.attach((status, html).into_response()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_image_slot_is_a_503_not_a_refusal() {
        let err = library_error(LibraryError::Busy(crate::services::staging::ImageWorkBusy));
        assert!(matches!(err, AppError::Busy));
    }

    #[test]
    fn size_labels_follow_the_language() {
        assert_eq!(size_label(Locale::En, 512), "512 B");
        assert_eq!(size_label(Locale::En, 24 * 1024 + 100), "24 KB");
        assert_eq!(size_label(Locale::En, 1536 * 1024), "1.5 MB");
        assert_eq!(size_label(Locale::Vi, 1536 * 1024), "1,5 MB");
        let gb = 1024 * 1024 * 1024;
        assert_eq!(size_label(Locale::Vi, gb * 184 / 10), "18,4 GB");
    }

    #[test]
    fn urls_keep_the_place() {
        let spot = Place {
            filter: Some("unused".into()),
            q: Some(" beach ".into()),
            page: Some("x".into()),
            pick: None,
        }
        .spot();
        assert_eq!(spot.page, 1);
        assert_eq!(
            spot.url(2, &[("id", "5".into())]),
            "/admin/media?filter=unused&q=beach&page=2&id=5"
        );
        assert_eq!(Place::default().spot().url(1, &[]), "/admin/media");
        let odd = Place {
            filter: Some("nope".into()),
            ..Place::default()
        }
        .spot();
        assert_eq!(odd.filter, "all");
        let pick = Place {
            pick: Some("post:7".into()),
            ..Place::default()
        }
        .spot();
        assert_eq!(pick.pick, Some(7));
        assert_eq!(pick.url(2, &[]), "/admin/media?page=2&pick=post%3A7");
        for bad in ["7", "post:", "post:x", "page:7"] {
            let spot = Place {
                pick: Some(bad.into()),
                ..Place::default()
            }
            .spot();
            assert_eq!(spot.pick, None, "{bad}");
        }
    }
}
