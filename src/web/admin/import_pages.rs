//! The pages of the import: step 1 (the upload form and the open
//! sessions), step 2 (the report) and the import's 404. The handlers are
//! in `import.rs`.

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::value::Serde;
use minijinja::{Value, context};

use crate::app::AppState;
use crate::error::AppError;
use crate::render::i18n::Locale;
use crate::security::permissions::Perm;
use crate::services::import::{self, ImportParts, Kind, Report, ReportState, Target};
use crate::services::posts::Special;
use crate::services::{ServiceError, access, html_posts, media, settings};
use crate::web::admin::settings::size_label;
use crate::web::admin::{Page, locale_for, render_page};
use crate::web::extract::{CsrfToken, CurrentUser};

/// Blog › About, where an import for the About page starts and ends.
pub(super) const ABOUT_URL: &str = "/admin/blog/about";
/// The same for the portfolio.
pub(super) const PORTFOLIO_URL: &str = "/admin/portfolio";

/// Where the special page `page` is managed.
pub(super) fn special_url(page: Special) -> &'static str {
    match page {
        Special::About => ABOUT_URL,
        Special::Portfolio => PORTFOLIO_URL,
    }
}

/// The catalog key of the name of `page`.
pub(super) fn special_key(page: Special) -> &'static str {
    match page {
        Special::About => "about.page",
        Special::Portfolio => "nav.portfolio",
    }
}

/// The start of the catalog keys and the `target` value of an upload for a
/// special page; none for a post.
fn dest(target: Target) -> Option<&'static str> {
    target.page().map(|page| match page {
        Special::About => "about",
        Special::Portfolio => "portfolio",
    })
}

/// What the plain file input of step 1 accepts.
const ACCEPT: &str = ".md,.markdown,.html,.htm,.zip";
/// What the "Choose files" input accepts (several files, zipped by the
/// browser): posts, zips and images.
const ACCEPT_FILES: &str = ".md,.markdown,.html,.htm,.zip,.png,.jpg,.jpeg,.gif,.webp";
/// What the add-missing-images input accepts.
const ACCEPT_IMAGES: &str = ".png,.jpg,.jpeg,.gif,.webp,.zip";
/// Image types checked against the image size limit in the browser.
const IMAGE_EXTENSIONS: &str = "png jpg jpeg gif webp";
/// Most files the browser puts in one zip (the zip limit).
const MAX_FILES: usize = 2000;

/// What every handler passes along to render a page.
pub(super) struct Ctx<'a> {
    pub state: &'a AppState,
    pub headers: &'a HeaderMap,
    pub current: &'a CurrentUser,
    pub csrf: &'a CsrfToken,
}

impl Ctx<'_> {
    pub(super) fn locale(&self) -> Locale {
        locale_for(self.headers, Some(self.current))
    }
}

/// The import service's parts, with the site's time zone for dates in
/// front matter.
pub(super) async fn parts(state: &AppState) -> Result<ImportParts<'_>, AppError> {
    let site = settings::site(&state.db).await?;
    Ok(state.import_parts(site.timezone))
}
pub(super) fn report_url(id: &str) -> String {
    format!("/admin/import/{id}")
}

/// Step 1 for `target`; the one for a special page is `NotFound` for anyone who does not manage the blog.
pub(super) async fn render_upload(
    ctx: &Ctx<'_>,
    status: StatusCode,
    target: Target,
    error: Option<String>,
    notice: Option<&'static str>,
    disk_full: bool,
) -> Result<Response, AppError> {
    if target.page().is_some() {
        access::require(&ctx.current.user, Perm::BlogManage)?;
    }
    let parts = parts(ctx.state).await?;
    let sessions: Vec<Value> = import::open_sessions(&parts, &ctx.current.user)
        .await?
        .into_iter()
        .map(|s| {
            context! {
                url => report_url(&s.id),
                cancel_url => format!("{}/cancel", report_url(&s.id)),
                name => s.name,
                page_key => s.target.page().map(special_key),
                fallback => fallback_time(&s.created_at),
                created_at => s.created_at,
            }
        })
        .collect();
    let page = Page {
        template: "import_upload.html",
        active: nav_item(target),
        user: Some(ctx.current),
        csrf: Some(&ctx.csrf.value),
        extra: context! {
            tab_active => tab(target),
            dest => dest(target),
            back_url => target.page().map(|p| Value::from_safe_string(special_url(p).to_string())),
            back_key => target.page().map(special_key),
            error => error,
            disk_full => disk_full,
            notice => notice,
            sessions => sessions,
            max_session => import::MAX_OPEN_SESSIONS,
            in_section => false,
            ..drop_context(target)
        },
    };
    let html = render_page(ctx.state, ctx.headers, page).await?;
    Ok(ctx.csrf.attach((status, html).into_response()))
}

/// The file types and limits of the drop zone (`import_drop.html`), on step
/// 1 and where a special page is managed. The portfolio takes HTML only.
pub(super) fn drop_context(target: Target) -> Value {
    if target == Target::Portfolio {
        return html_drop_context();
    }
    let mut keep: Vec<&str> = import::MARKDOWN_BUNDLE_EXTENSIONS.to_vec();
    keep.extend(
        html_posts::ALLOWED_EXTENSIONS
            .iter()
            .filter(|e| !import::MARKDOWN_BUNDLE_EXTENSIONS.contains(e)),
    );
    // Someone who may not import HTML (an author) is offered Markdown only:
    // the template picks these when `can.html` is false.
    let not_html = |list: &str| {
        list.split(',')
            .filter(|e| !matches!(*e, ".html" | ".htm"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let markdown_only: Vec<&str> = import::ACCEPTED_EXTENSIONS
        .iter()
        .copied()
        .filter(|e| !matches!(*e, "html" | "htm"))
        .collect();
    context! {
        accept => ACCEPT,
        accept_md => not_html(ACCEPT),
        accept_files => ACCEPT_FILES,
        accept_files_md => not_html(ACCEPT_FILES),
        keep => keep.join(" "),
        accepted => import::ACCEPTED_EXTENSIONS.join(" "),
        accepted_md => markdown_only.join(" "),
        images => IMAGE_EXTENSIONS,
        max_bytes => import::IMPORT_UPLOAD_MAX,
        max_image => media::IMAGE_MAX,
        max_files => MAX_FILES,
    }
}

/// [`drop_context`] for HTML alone.
fn html_drop_context() -> Value {
    const HTML: &str = ".html,.htm,.zip";
    const HTML_FILES: &str = "html htm zip";
    context! {
        accept => HTML,
        accept_md => HTML,
        // Several files: the page with what it uses.
        accept_files => html_posts::ALLOWED_EXTENSIONS
            .iter()
            .map(|e| format!(".{e}"))
            .chain([".zip".to_string()])
            .collect::<Vec<_>>()
            .join(","),
        accept_files_md => HTML,
        keep => html_posts::ALLOWED_EXTENSIONS.join(" "),
        accepted => HTML_FILES,
        accepted_md => HTML_FILES,
        images => IMAGE_EXTENSIONS,
        max_bytes => import::IMPORT_UPLOAD_MAX,
        max_image => media::IMAGE_MAX,
        max_files => MAX_FILES,
    }
}

/// The menu item an import for `target` belongs to.
fn nav_item(target: Target) -> &'static str {
    match target {
        Target::Post => "posts",
        Target::About => "blog",
        Target::Portfolio => "portfolio",
    }
}

/// The phone tab for `target`: the special pages have none of
/// their own, they are under More.
fn tab(target: Target) -> &'static str {
    match target {
        Target::Post => "posts",
        Target::About | Target::Portfolio => "more",
    }
}

/// `YYYY-MM-DD HH:MM` (UTC), shown until the browser formats the time.
fn fallback_time(rfc3339: &str) -> String {
    rfc3339
        .chars()
        .take(16)
        .collect::<String>()
        .replace('T', " ")
}

/// The import's 404 page: unknown, expired, cancelled or another user's
/// session, with a way back to step 1.
pub(super) async fn not_found(ctx: &Ctx<'_>) -> Result<Response, AppError> {
    let page = Page {
        template: "error.html",
        active: "posts",
        user: Some(ctx.current),
        csrf: None,
        extra: context! {
            status => 404,
            signed_in => true,
            title_key => "import.gone_title",
            body_key => "import.gone_body",
            back_href => "/admin/import",
            back_key => "import.start_new",
        },
    };
    let html = render_page(ctx.state, ctx.headers, page).await?;
    Ok((StatusCode::NOT_FOUND, html).into_response())
}

/// What an import made: the editor, the HTML post's page, or where
/// the special page is managed.
pub(super) fn post_url(created: &import::Created) -> String {
    if let Some(page) = created.target.page() {
        return special_url(page).to_string();
    }
    match created.kind {
        Kind::Markdown => format!("/admin/posts/{}/edit", created.post_id),
        Kind::Html => format!("/admin/posts/{}/html", created.post_id),
    }
}

/// Step 2 for session `id` with `status` and an optional message about
/// added images; the post when confirmed; the import 404 page when gone.
pub(super) async fn show_report(
    ctx: &Ctx<'_>,
    id: &str,
    status: StatusCode,
    error: Option<String>,
    disk_full: bool,
) -> Result<Response, AppError> {
    let parts = parts(ctx.state).await?;
    match import::report(&parts, &ctx.current.user, id).await {
        Ok(ReportState::Open(report)) => {
            render_report(ctx, id, &report, status, error, disk_full).await
        }
        Ok(ReportState::Confirmed(created)) => {
            Ok(Redirect::to(&post_url(&created)).into_response())
        }
        Err(ServiceError::NotFound) => not_found(ctx).await,
        Err(err) => Err(err.into()),
    }
}

async fn render_report(
    ctx: &Ctx<'_>,
    id: &str,
    report: &Report,
    status: StatusCode,
    error: Option<String>,
    disk_full: bool,
) -> Result<Response, AppError> {
    let rows: Vec<Value> = report
        .images
        .iter()
        .map(|row| {
            context! {
                reference => &row.reference,
                found => &row.found,
                result_key => row.outcome.key(),
                tone => if row.outcome.found() {
                    "found"
                } else if row.outcome.boxed() {
                    "missing"
                } else {
                    "other"
                },
            }
        })
        .collect();
    // Where each missing image was looked for, once each.
    // Images that can be added: missing ones, and files whose check
    // failed (an added file of the same name replaces them).
    let (mut missing, mut unusable): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    for row in &report.images {
        let (list, path) = match row.outcome {
            import::Outcome::Missing => (
                &mut missing,
                row.resolved.as_deref().unwrap_or(&row.reference),
            ),
            import::Outcome::Invalid | import::Outcome::TooLarge => match &row.found {
                Some(found) => (&mut unusable, found.as_str()),
                None => continue,
            },
            _ => continue,
        };
        if !list.iter().any(|m| m == path) {
            list.push(path.to_string());
        }
    }
    let base = report_url(id);
    let page = Page {
        template: "import_report.html",
        active: nav_item(report.target),
        user: Some(ctx.current),
        csrf: Some(&ctx.csrf.value),
        extra: context! {
            tab_active => tab(report.target),
            dest => dest(report.target),
            report => Value::from(Serde(report)),
            portfolio => report.target == Target::Portfolio,
            portfolio_address => ctx.state.cfg.portfolio_address(),
            kind_key => match report.kind {
                Kind::Markdown => "import.kind_markdown",
                Kind::Html => "import.kind_html",
            },
            size => size_label(report.size_bytes),
            rows => rows,
            missing => missing,
            unusable => unusable,
            error => error,
            disk_full => disk_full,
            entry_url => format!("{base}/entry"),
            files_url => format!("{base}/files"),
            confirm_url => format!("{base}/confirm"),
            cancel_url => format!("{base}/cancel"),
            accept_images => ACCEPT_IMAGES,
            keep => import::ADD_EXTENSIONS.join(" "),
            images => IMAGE_EXTENSIONS,
            max_bytes => import::IMPORT_UPLOAD_MAX,
            max_image => media::IMAGE_MAX,
            max_files => MAX_FILES,
        },
    };
    let html = render_page(ctx.state, ctx.headers, page).await?;
    Ok(ctx.csrf.attach((status, html).into_response()))
}
