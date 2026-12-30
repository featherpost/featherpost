//! Step 3 of the import: the confirm, which creates the draft or fills the
//! About page, and the counts its notice shows on the editor. The route is
//! in `import.rs`.

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};

use super::import::Empty;
use super::import_pages::{Ctx, not_found, parts, post_url, show_report, special_url};
use crate::app::AppState;
use crate::error::AppError;
use crate::services::import::{self, Kind};
use crate::services::{ServiceError, staging};
use crate::web::admin::themes::message;
use crate::web::extract::{CsrfForm, CsrfToken, CurrentUser, PathParams};

/// Largest count shown in the import notice; anything else in the query
/// is ignored.
const NOTICE_COUNT_MAX: u32 = 1_000_000;

/// `POST /admin/import/{id}/confirm`: create the draft and open it, or
/// return to the About page's section.
pub(super) async fn confirm(
    State(state): State<AppState>,
    Extension(current): Extension<CurrentUser>,
    PathParams(id): PathParams<String>,
    csrf: CsrfToken,
    headers: HeaderMap,
    CsrfForm(_): CsrfForm<Empty>,
) -> Result<Response, AppError> {
    let ctx = Ctx {
        state: &state,
        headers: &headers,
        current: &current,
        csrf: &csrf,
    };
    let parts = parts(&state).await?;
    let permit = staging::upload_permit().await;
    match import::confirm(&parts, &current.user, permit, &id, ctx.locale()).await {
        Ok(created) => {
            // A Markdown confirm may have stored images.
            state.media_jobs.notify_one();
            if let Some(page) = created.target.page() {
                let url = format!("{}?saved=replaced", special_url(page));
                return Ok(Redirect::to(&url).into_response());
            }
            let query = match created.kind {
                Kind::Markdown => format!(
                    "?saved=imported&stored={}&missing={}",
                    created.images_stored, created.images_missing
                ),
                Kind::Html => "?saved=imported".to_string(),
            };
            Ok(Redirect::to(&format!("{}{query}", post_url(&created))).into_response())
        }
        Err(ServiceError::NotFound) => not_found(&ctx).await,
        Err(err) => match on_report(err) {
            Ok((key, detail)) => {
                let error = message(ctx.locale(), key, detail.as_deref());
                show_report(
                    &ctx,
                    &id,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Some(error),
                    false,
                )
                .await
            }
            Err(err) => Err(err.into()),
        },
    }
}

/// The counts of the import notice on the editor (`?stored=&missing=`):
/// both small whole numbers, else none.
pub(crate) fn notice_counts(stored: Option<&str>, missing: Option<&str>) -> Option<(u32, u32)> {
    let count = |value: Option<&str>| {
        let value = value?;
        if value.is_empty() || value.len() > 7 || !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        value.parse::<u32>().ok().filter(|n| *n <= NOTICE_COUNT_MAX)
    };
    Some((count(stored)?, count(missing)?))
}

/// A confirm error shown on step 2 as its message: a refusal, or details
/// the draft cannot take (`posts::create_imported`'s checks). Anything else
/// is given back.
fn on_report(err: ServiceError) -> Result<(&'static str, Option<String>), ServiceError> {
    match err {
        ServiceError::Refused { key, detail } => Ok((key, detail)),
        ServiceError::InvalidInput(key) => Ok((key, None)),
        err => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::i18n::Locale;

    #[test]
    fn notice_counts_are_small_whole_numbers() {
        assert_eq!(notice_counts(Some("2"), Some("0")), Some((2, 0)));
        assert_eq!(
            notice_counts(Some("1000000"), Some("1")),
            Some((1_000_000, 1))
        );
        for bad in ["", "-1", "+1", "1.5", "99999999", "1e3", " 1", "x"] {
            assert_eq!(notice_counts(Some(bad), Some("1")), None, "{bad:?}");
            assert_eq!(notice_counts(Some("1"), Some(bad)), None, "{bad:?}");
        }
        assert_eq!(notice_counts(None, Some("1")), None);
        assert_eq!(notice_counts(Some("1"), None), None);
    }

    #[test]
    fn confirm_errors_the_draft_cannot_take_are_shown_on_step_two() {
        for key in [
            "error.post_content_too_large",
            "error.post_content",
            "error.post_tags",
            "error.post_title",
            "error.post_summary",
        ] {
            let (shown, detail) = on_report(ServiceError::InvalidInput(key)).unwrap();
            assert_eq!((shown, detail), (key, None));
            for locale in [Locale::En, Locale::Vi] {
                assert_ne!(message(locale, key, None), key, "{key} in {locale:?}");
            }
        }
        let refused = ServiceError::Refused {
            key: "error.import_too_long",
            detail: None,
        };
        assert_eq!(on_report(refused).unwrap(), ("error.import_too_long", None));
        assert!(matches!(
            on_report(ServiceError::Conflict("x")),
            Err(ServiceError::Conflict("x"))
        ));
    }
}
