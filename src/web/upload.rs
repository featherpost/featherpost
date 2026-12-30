//! File uploads read in memory ([`CsrfUpload`]), the upload kinds and
//! their limits, and the multipart reading every upload shares: the CSRF
//! field first, the idle limit, the heavy upload slot and the disk gate.

use std::marker::PhantomData;

use axum::extract::multipart::MultipartError;
use axum::extract::{FromRequest, Multipart, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use tokio::sync::SemaphorePermit;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::tokens;
use crate::services::{DISK_FULL_KEY, ServiceError, staging, storage};
use crate::web::cookies;
use crate::web::extract::forbidden;

/// What a [`CsrfUpload`] accepts: the largest file and the catalog keys of
/// its refusals.
pub(crate) trait UploadKind {
    /// Largest file read, in bytes.
    const MAX_BYTES: usize;
    /// No file, or an empty one.
    const MISSING: &'static str;
    /// The file is over [`Self::MAX_BYTES`] (`{name}` is the file name).
    const TOO_LARGE: &'static str;
    /// The body went over the route limit before the file was reached.
    const TOO_LARGE_UNNAMED: &'static str;
    /// A heavy upload (unpacked on disk): it takes the app-wide upload
    /// slot ([`staging::upload_permit`]) before the body is read.
    const HEAVY: bool;
    /// Refused while the disk is full ([`storage::check_upload`]), checked
    /// before the upload slot is taken or the file is read.
    const GATED: bool;
    /// [`save`](crate::web::upload_file::CsrfUploadToFile::save) of a file
    /// upload got more than one file.
    const ONE_FILE: &'static str = "error.upload_one_file";
}

/// Another upload kept the heavy upload slot for [`staging::upload_wait`]:
/// the body is read and dropped (answering mid-upload makes browsers show
/// a reset connection), then "busy, try again" (503).
pub(super) async fn busy(req: Request, state: &AppState) -> Response {
    match multipart_with_token(req, state).await {
        Ok((mut form, _)) => {
            drain(&mut form).await;
            AppError::Busy.into_response()
        }
        Err(rejection) => rejection,
    }
}

/// The upload gate for kind `K`: the used percent when the disk is full
/// and `K` is gated, else `None`.
pub(super) async fn disk_full<K: UploadKind>(state: &AppState) -> Option<u8> {
    if !K::GATED {
        return None;
    }
    match storage::check_upload(&state.storage_parts()).await {
        Err(ServiceError::DiskFull { percent }) => Some(percent),
        Err(err) => {
            tracing::warn!(error = %err, "upload gate failed");
            None
        }
        Ok(()) => None,
    }
}

/// A logo or page icon: at most
/// [`site_images::MAX_BYTES`](crate::services::site_images::MAX_BYTES).
pub(crate) struct ImageUpload;

impl UploadKind for ImageUpload {
    const MAX_BYTES: usize = crate::services::site_images::MAX_BYTES;
    const MISSING: &'static str = "error.image_missing";
    const TOO_LARGE: &'static str = "error.image_too_large";
    const TOO_LARGE_UNNAMED: &'static str = "error.upload_too_large";
    const HEAVY: bool = false;
    const GATED: bool = false;
}

/// A blog cover image: at most
/// [`site_images::COVER_MAX_BYTES`](crate::services::site_images::COVER_MAX_BYTES).
pub(crate) struct CoverUpload;

impl UploadKind for CoverUpload {
    const MAX_BYTES: usize = crate::services::site_images::COVER_MAX_BYTES;
    const MISSING: &'static str = "error.image_missing";
    const TOO_LARGE: &'static str = "error.cover_too_large";
    const TOO_LARGE_UNNAMED: &'static str = "error.cover_upload_too_large";
    const HEAVY: bool = false;
    const GATED: bool = false;
}

/// The portfolio's PDF: at most
/// [`PDF_MAX`](crate::services::portfolio::PDF_MAX), streamed to a file.
pub(crate) struct CvUpload;

impl UploadKind for CvUpload {
    #[allow(clippy::cast_possible_truncation)] // 10 MiB fits every usize we build for.
    const MAX_BYTES: usize = crate::services::portfolio::PDF_MAX as usize;
    const MISSING: &'static str = "error.cv_missing";
    const TOO_LARGE: &'static str = "error.cv_too_large";
    const TOO_LARGE_UNNAMED: &'static str = "error.cv_too_large";
    const HEAVY: bool = false;
    const GATED: bool = true;
}

/// A theme zip: at most
/// [`THEME_ZIP_MAX`](crate::services::themes::THEME_ZIP_MAX).
pub(crate) struct ThemeUpload;

impl UploadKind for ThemeUpload {
    const MAX_BYTES: usize = crate::services::themes::THEME_ZIP_MAX;
    const MISSING: &'static str = "error.theme_missing";
    const TOO_LARGE: &'static str = "error.theme_too_large";
    const TOO_LARGE_UNNAMED: &'static str = "error.theme_too_large";
    const HEAVY: bool = true;
    const GATED: bool = true;
}

/// An HTML post: a `.html` / `.htm` page or a `.zip` bundle, at most
/// [`HTML_ZIP_MAX`](crate::services::html_posts::HTML_ZIP_MAX) (a single
/// page has a lower limit, checked by the service).
pub(crate) struct HtmlUpload;

impl UploadKind for HtmlUpload {
    const MAX_BYTES: usize = crate::services::html_posts::HTML_ZIP_MAX;
    const MISSING: &'static str = "error.html_missing";
    const TOO_LARGE: &'static str = "error.html_upload_too_large";
    const TOO_LARGE_UNNAMED: &'static str = "error.html_upload_too_large";
    const HEAVY: bool = true;
    const GATED: bool = true;
}

/// An import upload (step 1, or missing images on step 2): at most
/// [`IMPORT_UPLOAD_MAX`](crate::services::import::IMPORT_UPLOAD_MAX),
/// streamed to a file in the import session
/// ([`CsrfUploadToFile`](crate::web::upload_file::CsrfUploadToFile)).
pub(crate) struct ImportUpload;

impl UploadKind for ImportUpload {
    #[allow(clippy::cast_possible_truncation)] // 100 MiB fits every usize we build for.
    const MAX_BYTES: usize = crate::services::import::IMPORT_UPLOAD_MAX as usize;
    const MISSING: &'static str = "error.import_missing";
    const TOO_LARGE: &'static str = "error.import_too_large";
    const TOO_LARGE_UNNAMED: &'static str = "error.import_too_large";
    const HEAVY: bool = true;
    const GATED: bool = true;
}

/// Images for the library: each at most
/// [`IMAGE_MAX`](crate::services::media::IMAGE_MAX), several in one
/// request
/// ([`save_all`](crate::web::upload_file::CsrfUploadToFile::save_all)).
pub(crate) struct MediaUpload;

impl UploadKind for MediaUpload {
    #[allow(clippy::cast_possible_truncation)] // 20 MiB fits every usize we build for.
    const MAX_BYTES: usize = crate::services::media::IMAGE_MAX as usize;
    const MISSING: &'static str = "error.media_missing";
    const TOO_LARGE: &'static str = "error.media_too_large";
    const TOO_LARGE_UNNAMED: &'static str = "error.media_upload_too_large";
    const HEAVY: bool = true;
    const GATED: bool = true;
}

/// A `multipart/form-data` upload of one file: a `_csrf` field matching the
/// CSRF cookie, then a `file` field. A missing or wrong token is a 403; a
/// file problem is in `bytes` (`Err` holds a catalog key of `K`) so the
/// handler can show it on the page. The file is read up to `K::MAX_BYTES`
/// and no further: past that, the rest of the body is read and dropped (up
/// to the route's body limit) so the answer reaches the browser.
///
/// A heavy kind (`K::HEAVY`) first waits for the app-wide upload slot, so
/// at most one heavy body is read and unpacked at a time; the slot is in
/// `permit`, for the handler to pass to the service.
pub(crate) struct CsrfUpload<K: UploadKind = ImageUpload> {
    /// The file name the browser sent (may be empty).
    pub name: String,
    pub bytes: Result<Vec<u8>, &'static str>,
    /// The upload slot, taken before the body was read: `Some` for heavy
    /// kinds, `None` otherwise.
    pub permit: Option<SemaphorePermit<'static>>,
    /// The used percent when the disk is full: `bytes` is then
    /// `Err(`[`DISK_FULL_KEY`]`)` and the body was read and dropped.
    pub disk_full: Option<u8>,
    kind: PhantomData<K>,
}

impl<K: UploadKind> FromRequest<AppState> for CsrfUpload<K> {
    type Rejection = Response;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        if let Some(percent) = disk_full::<K>(state).await {
            let (mut form, _) = multipart_with_token(req, state).await?;
            drain(&mut form).await;
            let mut upload = Self::refused(String::new(), DISK_FULL_KEY);
            upload.disk_full = Some(percent);
            return Ok(upload);
        }
        let permit = if K::HEAVY {
            match staging::upload_permit_within(staging::upload_wait()).await {
                Some(permit) => Some(permit),
                None => return Err(busy(req, state).await),
            }
        } else {
            None
        };
        let mut upload = Self::read(req, state).await?;
        upload.permit = permit;
        Ok(upload)
    }
}

impl<K: UploadKind> CsrfUpload<K> {
    /// The upload slot for the service: the one taken before the body was
    /// read, else (a kind that is not heavy) one taken now.
    pub async fn take_permit(&mut self) -> SemaphorePermit<'static> {
        match self.permit.take() {
            Some(permit) => permit,
            None => staging::upload_permit().await,
        }
    }

    async fn read(req: Request, state: &AppState) -> Result<Self, Response> {
        let (mut form, token) = multipart_with_token(req, state).await?;
        if token == Token::BodyTooLarge {
            return Ok(Self::refused(String::new(), K::TOO_LARGE_UNNAMED));
        }
        let mut field = match form.next_field().await {
            Ok(Some(field)) if field.name() == Some("file") => field,
            _ => return Ok(Self::refused(String::new(), K::MISSING)),
        };
        let name = field.file_name().unwrap_or_default().to_string();
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if bytes.len() + chunk.len() > K::MAX_BYTES {
                        drop(bytes);
                        // Drain: answering mid-upload makes the server close
                        // the connection, which browsers show as a reset.
                        while let Ok(Some(_)) = field.chunk().await {}
                        while let Ok(Some(mut rest)) = form.next_field().await {
                            while let Ok(Some(_)) = rest.chunk().await {}
                        }
                        return Ok(Self::refused(name, K::TOO_LARGE));
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(err) if err.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                    return Ok(Self::refused(name, K::TOO_LARGE));
                }
                Err(_) => return Ok(Self::refused(name, K::MISSING)),
            }
        }
        if bytes.is_empty() {
            return Ok(Self::refused(name, K::MISSING));
        }
        Ok(Self {
            name,
            bytes: Ok(bytes),
            permit: None,
            disk_full: None,
            kind: PhantomData,
        })
    }

    fn refused(name: String, key: &'static str) -> Self {
        Self {
            name,
            bytes: Err(key),
            permit: None,
            disk_full: None,
            kind: PhantomData,
        }
    }
}

pub(super) fn too_big(err: &MultipartError) -> bool {
    err.status() == StatusCode::PAYLOAD_TOO_LARGE
}

/// What the `_csrf` field of a multipart form said.
#[derive(PartialEq, Eq)]
pub(super) enum Token {
    Valid,
    /// The body went over the route limit before the token was read. No
    /// state changes without a valid token, so the caller only says the
    /// file is too large.
    BodyTooLarge,
}

/// `req` with a body that fails once the client sends nothing for
/// [`staging::upload_idle`]: the read ends as a broken upload and the
/// upload slot is let go, instead of a stalled client keeping it.
pub(super) fn idle_limited(req: Request) -> Request {
    let idle = staging::upload_idle();
    req.map(|body| axum::body::Body::new(IdleBody::new(body, idle)))
}

/// A request body with an idle limit: see [`idle_limited`].
struct IdleBody {
    inner: axum::body::Body,
    idle: std::time::Duration,
    timer: std::pin::Pin<Box<tokio::time::Sleep>>,
}

impl IdleBody {
    fn new(inner: axum::body::Body, idle: std::time::Duration) -> Self {
        Self {
            inner,
            idle,
            timer: Box::pin(tokio::time::sleep(idle)),
        }
    }
}

impl http_body::Body for IdleBody {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        use std::task::Poll;
        let this = &mut *self;
        match std::pin::Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(frame) => {
                let deadline = tokio::time::Instant::now() + this.idle;
                this.timer.as_mut().reset(deadline);
                Poll::Ready(frame)
            }
            Poll::Pending => match this.timer.as_mut().poll(cx) {
                Poll::Ready(()) => {
                    tracing::warn!(idle_s = this.idle.as_secs(), "upload stalled: dropped");
                    Poll::Ready(Some(Err(axum::Error::new(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "the upload stalled",
                    )))))
                }
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// The multipart form of `req` after its first field, `_csrf`, matched the
/// CSRF cookie: so nothing of a file is read without the token. A missing or
/// wrong token is the 403 response.
pub(super) async fn multipart_with_token(
    req: Request,
    state: &AppState,
) -> Result<(Multipart, Token), Response> {
    let cookie = cookies::read(req.headers(), cookies::names(state.cfg.mode).csrf);
    let mut form = Multipart::from_request(idle_limited(req), state)
        .await
        .map_err(|_| forbidden())?;
    let sent = match form.next_field().await {
        Ok(Some(field)) if field.name() == Some("_csrf") => match field.text().await {
            Ok(text) => text,
            Err(err) if too_big(&err) => return Ok((form, Token::BodyTooLarge)),
            Err(_) => return Err(forbidden()),
        },
        Err(err) if too_big(&err) => return Ok((form, Token::BodyTooLarge)),
        _ => return Err(forbidden()),
    };
    let valid = cookie.is_some_and(|cookie| tokens::constant_time_eq(&cookie, &sent));
    if !valid {
        return Err(forbidden());
    }
    Ok((form, Token::Valid))
}

/// Read and drop the rest of a multipart body: answering mid-upload makes
/// the server close the connection, which browsers show as a reset. The
/// route's body limit bounds it.
pub(super) async fn drain(form: &mut Multipart) {
    while let Ok(Some(mut rest)) = form.next_field().await {
        while let Ok(Some(_)) = rest.chunk().await {}
    }
}

/// [`drain`], telling whether another named file came.
pub(super) async fn drain_had_file(form: &mut Multipart) -> bool {
    let mut had_file = false;
    while let Ok(Some(mut rest)) = form.next_field().await {
        had_file |= rest.file_name().is_some_and(|name| !name.is_empty());
        while let Ok(Some(_)) = rest.chunk().await {}
    }
    had_file
}
