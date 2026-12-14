//! Rendering a page with the request's theme, and the fallback to the
//! built-in theme when an uploaded one fails.

use std::sync::Arc;

use minijinja::value::Serde;
use minijinja::{Value, context};

use super::Request;
use crate::app::AppState;
use crate::error::AppError;
use crate::render::fonts;
use fp_theme::{Theme, ThemeSource};

/// Uploaded themes rendering at once. A theme is untrusted: its template
/// can be slow or build huge strings within the fuel limit, so uploaded
/// themes render on blocking threads, two at a time, never on the async
/// workers that also serve the admin.
static THEME_RENDERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
/// How long a page waits for a render slot.
const THEME_RENDER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// How long an uploaded theme may take for one page. A slower render keeps
/// its slot until it ends (a thread cannot be stopped), but the visitor
/// gets the built-in theme's page meanwhile.
const THEME_RENDER_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Render `template` with the request's theme. When an uploaded theme
/// fails on a real page (it passed the sample renders, so real data must
/// differ), takes too long, or every render slot is taken, the failure is
/// logged once per theme and template and the same template is rendered
/// with the built-in theme and its default options: saved options belong
/// to the other theme. Built-in failures are errors.
pub(super) async fn render(
    state: &AppState,
    req: &Request,
    template: &str,
    ctx: Value,
) -> Result<String, AppError> {
    let theme = &req.theme;
    if theme.source() != ThemeSource::Uploaded {
        return Ok(with_fonts(req, theme.render(template, ctx)?));
    }
    let err = match render_uploaded(theme.clone(), template, ctx.clone()).await {
        Ok(html) => return Ok(with_fonts(req, html)),
        Err(err) => err,
    };
    let key = theme.key();
    if state.first_theme_failure(&key, template) {
        tracing::error!(
            theme = %key,
            template,
            error = %format!("{err:#}"),
            "theme template failed on a real page; rendering it with the built-in theme"
        );
        // Nobody reads the log: tell the administrators, off this request.
        let (state, theme_name, template) = (state.clone(), key.clone(), template.to_string());
        tokio::spawn(async move {
            let params = serde_json::json!({ "theme": theme_name, "template": template });
            let raised = crate::services::notifications::raise_system(
                &state.notify_parts(),
                crate::services::notifications::THEME_FAILED_KIND,
                crate::services::notifications::Severity::Warning,
                &params,
                false,
            )
            .await;
            if let Err(err) = raised {
                tracing::warn!(error = %format!("{err:#}"), "cannot record the theme failure");
            }
        });
    }
    let builtin = &state.builtin_theme;
    let ctx = context! {
        theme_name => builtin.name(),
        options => Value::from(Serde(builtin.resolve_options(&serde_json::Value::Null))),
        ..ctx
    };
    Ok(with_fonts(req, builtin.render(template, ctx)?))
}

/// Render with an uploaded theme on a blocking thread, within
/// [`THEME_RENDERS`] and [`THEME_RENDER_LIMIT`].
async fn render_uploaded(theme: Arc<Theme>, template: &str, ctx: Value) -> anyhow::Result<String> {
    let template = template.to_string();
    let limits = (THEME_RENDER_WAIT, THEME_RENDER_LIMIT);
    render_off_worker(&THEME_RENDERS, limits, move || theme.render(&template, ctx)).await
}

/// Run `render` on a blocking thread holding a permit of `slots`: an error
/// when no permit comes within `wait` or the render takes longer than
/// `limit` (the thread keeps its permit until the render ends).
async fn render_off_worker<F>(
    slots: &'static tokio::sync::Semaphore,
    (wait, limit): (std::time::Duration, std::time::Duration),
    render: F,
) -> anyhow::Result<String>
where
    F: FnOnce() -> Result<String, fp_theme::ThemeError> + Send + 'static,
{
    let permit = match tokio::time::timeout(wait, slots.acquire()).await {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) | Err(_) => anyhow::bail!("every theme render slot is busy"),
    };
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        render()
    });
    match tokio::time::timeout(limit, task).await {
        Ok(Ok(result)) => Ok(result?),
        Ok(Err(join)) => Err(anyhow::anyhow!("the render panicked: {join}")),
        Err(_) => anyhow::bail!("the render took longer than {limit:?}"),
    }
}

/// Add the blog's font links before the page's `</head>`.
fn with_fonts(req: &Request, html: String) -> String {
    let links = fonts::head_links(&req.fonts, req.site.language);
    fonts::inject_head(&html, &links)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn theme_renders_wait_for_a_slot_and_time_out() {
        use std::time::Duration;
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        // Generous limits where the render must succeed (a loaded test
        // machine), short ones where it must give up.
        let roomy = (Duration::from_secs(5), Duration::from_secs(5));
        let quick = (Duration::from_millis(50), Duration::from_millis(50));
        let ok = render_off_worker(&SLOTS, roomy, || Ok("page".to_string())).await;
        assert_eq!(ok.unwrap(), "page");

        // Too slow: the page gives up, the slot stays taken until it ends.
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let slow = render_off_worker(&SLOTS, quick, move || {
            let _ = wait.recv();
            Ok("late".to_string())
        });
        let err = slow.await.unwrap_err().to_string();
        assert!(err.contains("took longer"), "{err}");
        let busy = render_off_worker(&SLOTS, quick, || Ok("page".to_string())).await;
        assert!(busy.unwrap_err().to_string().contains("busy"));

        release.send(()).unwrap();
        let ok = render_off_worker(&SLOTS, roomy, || Ok("page".to_string())).await;
        assert_eq!(ok.unwrap(), "page");
    }
}
