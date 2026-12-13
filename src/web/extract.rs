//! Custom extractors: the signed-in user and CSRF-checked forms.

use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use axum::body::to_bytes;
use axum::extract::multipart::MultipartError;
use axum::extract::{FromRequest, FromRequestParts, Multipart, Request};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::SemaphorePermit;

use crate::app::AppState;
use crate::error::AppError;
use crate::security::tokens;
use crate::services::users::User;
use crate::services::{DISK_FULL_KEY, ServiceError, staging, storage};
use crate::web::cookies;

/// The signed-in user, put into the request extensions by the session layer.
#[derive(Clone)]
pub(crate) struct CurrentUser {
    pub user: User,
    /// The session cookie value.
    pub token: String,
}

/// Path parameters of an admin page. Unlike axum's `Path`, a value that does
/// not parse (`/admin/posts/abc/edit`) is a 404, not a 400: no such page.
pub(crate) struct PathParams<T>(pub T);

impl<T, S> FromRequestParts<S> for PathParams<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = crate::error::AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        axum::extract::Path::<T>::from_request_parts(parts, state)
            .await
            .map(|axum::extract::Path(value)| Self(value))
            .map_err(|rejection| {
                use axum::extract::path::ErrorKind;
                use axum::extract::rejection::PathRejection;
                // The route does not have the parameters the handler wants:
                // a wiring bug, not a missing page.
                let wiring = match &rejection {
                    PathRejection::MissingPathParams(_) => true,
                    PathRejection::FailedToDeserializePathParams(err) => {
                        matches!(err.kind(), ErrorKind::WrongNumberOfParameters { .. })
                    }
                    _ => false,
                };
                if wiring {
                    crate::error::AppError::Internal(anyhow::anyhow!(rejection.body_text()))
                } else {
                    crate::error::AppError::NotFound
                }
            })
    }
}

/// The CSRF token for forms on this page. When the visitor has none yet a
/// new one is made; the handler must then send [`CsrfToken::set_cookie`].
pub(crate) struct CsrfToken {
    pub value: String,
    pub is_new: bool,
    mode: crate::config::DeployMode,
}

impl CsrfToken {
    /// Add the `Set-Cookie` header to `res` when the token is new.
    pub fn attach(&self, mut res: Response) -> Response {
        if self.is_new {
            res.headers_mut().append(
                header::SET_COOKIE,
                cookies::csrf_cookie(self.mode, &self.value),
            );
        }
        res
    }
}

impl FromRequestParts<AppState> for CsrfToken {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let mode = state.cfg.mode;
        Ok(
            match cookies::read(&parts.headers, cookies::names(mode).csrf) {
                Some(value) => Self {
                    value,
                    is_new: false,
                    mode,
                },
                None => Self {
                    value: tokens::random_hex(),
                    is_new: true,
                    mode,
                },
            },
        )
    }
}

/// The body limit of admin forms.
pub(crate) const MAX_FORM_BYTES: usize = 64 * 1024;

/// A urlencoded form whose `_csrf` field matches the CSRF cookie, of at most
/// `LIMIT` bytes.
pub(crate) struct CsrfForm<T, const LIMIT: usize = MAX_FORM_BYTES>(pub T);

#[derive(Deserialize)]
struct CsrfField {
    #[serde(rename = "_csrf")]
    csrf: Option<String>,
}

fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, "Forbidden").into_response()
}

impl<T: DeserializeOwned, const LIMIT: usize> FromRequest<AppState> for CsrfForm<T, LIMIT> {
    type Rejection = Response;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        let cookie = cookies::read(req.headers(), cookies::names(state.cfg.mode).csrf);
        let bytes = to_bytes(req.into_body(), LIMIT)
            .await
            .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Form too large").into_response())?;
        let field: CsrfField = serde_urlencoded::from_bytes(&bytes).map_err(|_| forbidden())?;
        let valid = match (cookie, field.csrf) {
            (Some(cookie), Some(sent)) => tokens::constant_time_eq(&cookie, &sent),
            _ => false,
        };
        if !valid {
            return Err(forbidden());
        }
        let form = serde_urlencoded::from_bytes(&bytes)
            .map_err(|_| (StatusCode::UNPROCESSABLE_ENTITY, "Invalid form").into_response())?;
        Ok(Self(form))
    }
}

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
    /// [`CsrfUploadToFile::save`] got more than one file.
    const ONE_FILE: &'static str = "error.upload_one_file";
}

/// Another upload kept the heavy upload slot for [`staging::upload_wait`]:
/// the body is read and dropped (answering mid-upload makes browsers show
/// a reset connection), then "busy, try again" (503).
async fn busy(req: Request, state: &AppState) -> Response {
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
async fn disk_full<K: UploadKind>(state: &AppState) -> Option<u8> {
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
/// streamed to a file in the import session ([`CsrfUploadToFile`]).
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
/// request ([`CsrfUploadToFile::save_all`]).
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

fn too_big(err: &MultipartError) -> bool {
    err.status() == StatusCode::PAYLOAD_TOO_LARGE
}

/// What the `_csrf` field of a multipart form said.
#[derive(PartialEq, Eq)]
enum Token {
    Valid,
    /// The body went over the route limit before the token was read. No
    /// state changes without a valid token, so the caller only says the
    /// file is too large.
    BodyTooLarge,
}

/// `req` with a body that fails once the client sends nothing for
/// [`staging::upload_idle`]: the read ends as a broken upload and the
/// upload slot is let go, instead of a stalled client keeping it.
fn idle_limited(req: Request) -> Request {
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
async fn multipart_with_token(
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
async fn drain(form: &mut Multipart) {
    while let Ok(Some(mut rest)) = form.next_field().await {
        while let Ok(Some(_)) = rest.chunk().await {}
    }
}

/// [`drain`], telling whether another named file came.
async fn drain_had_file(form: &mut Multipart) -> bool {
    let mut had_file = false;
    while let Ok(Some(mut rest)) = form.next_field().await {
        had_file |= rest.file_name().is_some_and(|name| !name.is_empty());
        while let Ok(Some(_)) = rest.chunk().await {}
    }
    had_file
}

/// Bytes kept of each text field read before the file of a
/// [`CsrfUploadToFile`] (the rest is read and dropped).
const TEXT_FIELD_MAX: usize = 128 * 1024;
/// Text fields kept before the file.
const TEXT_FIELDS_MAX: usize = 8;

/// A `multipart/form-data` upload streamed to a file: `_csrf` first (a
/// missing or wrong token is a 403), then optional text fields, then the
/// `file` field, which [`CsrfUploadToFile::save`] writes to the path the
/// handler picks from its name, counting and hashing the bytes. Past
/// `K::MAX_BYTES` the partial file is removed and the rest of the body is
/// read and dropped (up to the route's body limit), so the page with the
/// message reaches the browser. The file is never held in memory.
///
/// A heavy kind waits for the app-wide upload slot before the body is read
/// ([`CsrfUploadToFile::permit`]).
pub(crate) struct CsrfUploadToFile<K: UploadKind> {
    form: Multipart,
    /// Set when the body was refused before the file was reached.
    early: Option<&'static str>,
    permit: Option<SemaphorePermit<'static>>,
    /// The used percent when the disk is full: the body was read and
    /// dropped, and `save` / `save_all` refuse with [`DISK_FULL_KEY`].
    pub disk_full: Option<u8>,
    kind: PhantomData<K>,
}

/// A file written by [`CsrfUploadToFile::save`].
#[derive(Debug)]
pub(crate) struct SavedFile {
    /// The file name the browser sent.
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    /// SHA-256 of the bytes, lowercase hex.
    pub sha256: String,
}

/// What [`CsrfUploadToFile::save`] did. `T` is what the handler's `target`
/// returned with the path (handed back for clean-up), `E` its refusal.
pub(crate) enum Saved<T, E> {
    /// The file is written. `fields` are the text fields sent before it.
    Done {
        file: SavedFile,
        fields: Vec<(String, String)>,
        extra: T,
    },
    /// No file, an unnamed one, or a body over the limit before the file:
    /// `target` was not called and nothing was written.
    Refused { key: &'static str },
    /// `target` refused the file name.
    Rejected(E),
    /// The file was refused while it was written (too large, empty, the
    /// body ended early, or another file followed); what was written is
    /// removed.
    Failed { key: &'static str, extra: T },
    /// The disk refused the write; what was written is removed.
    Broken { error: std::io::Error, extra: T },
}

impl<K: UploadKind> FromRequest<AppState> for CsrfUploadToFile<K> {
    type Rejection = Response;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        if let Some(percent) = disk_full::<K>(state).await {
            let (mut form, _) = multipart_with_token(req, state).await?;
            drain(&mut form).await;
            return Ok(Self {
                form,
                early: Some(DISK_FULL_KEY),
                permit: None,
                disk_full: Some(percent),
                kind: PhantomData,
            });
        }
        let permit = if K::HEAVY {
            match staging::upload_permit_within(staging::upload_wait()).await {
                Some(permit) => Some(permit),
                None => return Err(busy(req, state).await),
            }
        } else {
            None
        };
        let (form, token) = multipart_with_token(req, state).await?;
        Ok(Self {
            form,
            early: (token == Token::BodyTooLarge).then_some(K::TOO_LARGE_UNNAMED),
            permit,
            disk_full: None,
            kind: PhantomData,
        })
    }
}

/// [`CsrfUploadToFile`] for the JSON API: the CSRF token is the
/// `X-CSRF-Token` header (checked before the upload slot is taken or any of
/// the body is read), and the body is a multipart form of `file` fields.
pub(crate) struct ApiUploadToFile<K: UploadKind>(pub CsrfUploadToFile<K>);

impl<K: UploadKind> FromRequest<AppState> for ApiUploadToFile<K> {
    type Rejection = crate::web::api::v1::ApiError;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        let (mut parts, body) = req.into_parts();
        CsrfHeader::from_request_parts(&mut parts, state).await?;
        let req = Request::from_parts(parts, body);
        if let Some(percent) = disk_full::<K>(state).await {
            if let Ok(mut form) = Multipart::from_request(req, state).await {
                drain(&mut form).await;
            }
            return Err(crate::web::api::v1::ApiError::disk_full(percent));
        }
        let permit = if K::HEAVY {
            match staging::upload_permit_within(staging::upload_wait()).await {
                Some(permit) => Some(permit),
                None => {
                    if let Ok(mut form) = Multipart::from_request(req, state).await {
                        drain(&mut form).await;
                    }
                    return Err(crate::web::api::v1::ApiError::upload_busy());
                }
            }
        } else {
            None
        };
        let form = Multipart::from_request(idle_limited(req), state)
            .await
            .map_err(|_| crate::web::api::v1::ApiError::bad_request())?;
        Ok(Self(CsrfUploadToFile {
            form,
            early: None,
            permit,
            disk_full: None,
            kind: PhantomData,
        }))
    }
}

/// Removes a partly written file when dropped, unless kept: an error, or
/// a request dropped mid-upload (the client went away), leaves nothing.
struct PartialFile(Option<PathBuf>);

impl PartialFile {
    fn keep(mut self) -> PathBuf {
        self.0.take().unwrap_or_default()
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            // Cleanup only: a file already gone, or one left behind, changes no result here.
            let _ = std::fs::remove_file(path);
        }
    }
}

impl<K: UploadKind> CsrfUploadToFile<K> {
    /// The upload slot for the service: the one taken before the body was
    /// read, else one taken now.
    pub async fn take_permit(&mut self) -> SemaphorePermit<'static> {
        match self.permit.take() {
            Some(permit) => permit,
            None => staging::upload_permit().await,
        }
    }

    /// Read the text fields up to the `file` field, ask `target` where to
    /// write a file of that name, and stream the file there.
    pub async fn save<T, E>(
        &mut self,
        target: impl AsyncFnOnce(&str) -> Result<(PathBuf, T), E>,
    ) -> Saved<T, E> {
        let refused = |key| Saved::Refused { key };
        if let Some(key) = self.early {
            return refused(key);
        }
        let form = &mut self.form;
        let mut fields = Vec::new();
        let mut field = loop {
            match form.next_field().await {
                Ok(Some(field)) if field.name() == Some("file") => break field,
                Ok(Some(mut field)) => {
                    let name = field.name().unwrap_or_default().to_string();
                    let mut value = Vec::new();
                    loop {
                        match field.chunk().await {
                            Ok(Some(chunk)) => {
                                let room = TEXT_FIELD_MAX.saturating_sub(value.len());
                                value.extend_from_slice(&chunk[..room.min(chunk.len())]);
                            }
                            Ok(None) => break,
                            Err(err) if too_big(&err) => return refused(K::TOO_LARGE_UNNAMED),
                            Err(_) => return refused(K::MISSING),
                        }
                    }
                    if fields.len() < TEXT_FIELDS_MAX {
                        fields.push((name, String::from_utf8_lossy(&value).into_owned()));
                    }
                }
                Ok(None) => return refused(K::MISSING),
                Err(err) if too_big(&err) => return refused(K::TOO_LARGE_UNNAMED),
                Err(_) => return refused(K::MISSING),
            }
        };
        let name = field.file_name().unwrap_or_default().to_string();
        // An empty file input still sends the field, with no name.
        if name.is_empty() {
            while let Ok(Some(_)) = field.chunk().await {}
            drain(form).await;
            return refused(K::MISSING);
        }
        let (path, extra) = match target(&name).await {
            Ok(found) => found,
            Err(err) => {
                while let Ok(Some(_)) = field.chunk().await {}
                drain(form).await;
                return Saved::Rejected(err);
            }
        };
        let partial = PartialFile(Some(path.clone()));
        let mut out = match tokio::fs::File::create(&path).await {
            Ok(file) => tokio::io::BufWriter::new(file),
            Err(error) => {
                while let Ok(Some(_)) = field.chunk().await {}
                drain(form).await;
                return Saved::Broken { error, extra };
            }
        };
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        let failed = loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    size += chunk.len() as u64;
                    if size > K::MAX_BYTES as u64 {
                        break Some(K::TOO_LARGE);
                    }
                    hasher.update(&chunk);
                    if let Err(error) = out.write_all(&chunk).await {
                        drop(out);
                        drop(partial);
                        while let Ok(Some(_)) = field.chunk().await {}
                        drain(form).await;
                        return Saved::Broken { error, extra };
                    }
                }
                Ok(None) => break (size == 0).then_some(K::MISSING),
                Err(err) if too_big(&err) => break Some(K::TOO_LARGE),
                // Cut short (the browser cancelled).
                Err(_) => break Some(K::MISSING),
            }
        };
        if let Some(key) = failed {
            drop(out);
            drop(partial);
            while let Ok(Some(_)) = field.chunk().await {}
            drain(form).await;
            return Saved::Failed { key, extra };
        }
        if let Err(error) = out.flush().await {
            drop(out);
            drop(partial);
            drain(form).await;
            return Saved::Broken { error, extra };
        }
        drop(out);
        // One file per request: a second one is refused, not dropped. The
        // read field must be dropped before the next one can be read.
        drop(field);
        if drain_had_file(form).await {
            drop(partial);
            return Saved::Failed {
                key: K::ONE_FILE,
                extra,
            };
        }
        let sha256 = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Saved::Done {
            file: SavedFile {
                name,
                path: partial.keep(),
                size,
                sha256,
            },
            fields,
            extra,
        }
    }
}

/// A file of [`CsrfUploadToFile::save_all`]: written, or refused with the
/// name the browser sent and the catalog key of the reason.
pub(crate) type EachFile = Result<SavedFile, (String, &'static str)>;

impl<K: UploadKind> CsrfUploadToFile<K> {
    /// Write every `file` field to `dir/<n>` (`dir` exists; other fields
    /// and empty file inputs are read and dropped). A file over
    /// `K::MAX_BYTES`, or empty, is refused and the next one read; a body
    /// over the route limit ends the list with one `K::TOO_LARGE_UNNAMED`
    /// refusal (the files before it are kept), one cut short with the file
    /// being read refused as `K::MISSING`. No file at all is one `K::MISSING` refusal. A disk
    /// error is returned (what was written of that file is removed).
    pub async fn save_all(&mut self, dir: &Path) -> std::io::Result<Vec<EachFile>> {
        if let Some(key) = self.early {
            return Ok(vec![Err((String::new(), key))]);
        }
        /// How reading one file ended.
        enum End {
            Done,
            /// This file is refused; the next one can be read.
            Refused(&'static str),
            /// This file is refused and the body cannot be read further.
            Stop(&'static str),
        }
        let form = &mut self.form;
        let mut out: Vec<EachFile> = Vec::new();
        loop {
            let mut field = match form.next_field().await {
                Ok(Some(field)) => field,
                Ok(None) => break,
                Err(err) => {
                    let key = if too_big(&err) {
                        K::TOO_LARGE_UNNAMED
                    } else {
                        K::MISSING
                    };
                    out.push(Err((String::new(), key)));
                    break;
                }
            };
            let name = match field.name() {
                Some("file") => field.file_name().unwrap_or_default().to_string(),
                _ => String::new(),
            };
            if name.is_empty() {
                while let Ok(Some(_)) = field.chunk().await {}
                continue;
            }
            let path = dir.join(out.len().to_string());
            let partial = PartialFile(Some(path.clone()));
            let mut file = tokio::io::BufWriter::new(tokio::fs::File::create(&path).await?);
            let mut hasher = Sha256::new();
            let mut size: u64 = 0;
            let end = loop {
                match field.chunk().await {
                    Ok(Some(chunk)) => {
                        size += chunk.len() as u64;
                        if size > K::MAX_BYTES as u64 {
                            break End::Refused(K::TOO_LARGE);
                        }
                        hasher.update(&chunk);
                        if let Err(error) = file.write_all(&chunk).await {
                            drop((file, partial));
                            while let Ok(Some(_)) = field.chunk().await {}
                            drop(field);
                            drain(form).await;
                            return Err(error);
                        }
                    }
                    Ok(None) if size == 0 => break End::Refused(K::MISSING),
                    Ok(None) => break End::Done,
                    // The whole request went over the route limit: this
                    // file may be small, the request is what is too large.
                    Err(err) if too_big(&err) => break End::Stop(K::TOO_LARGE_UNNAMED),
                    // Cut short (the browser cancelled).
                    Err(_) => break End::Stop(K::MISSING),
                }
            };
            match end {
                End::Done => {
                    if let Err(error) = file.flush().await {
                        drop((file, partial));
                        drop(field);
                        drain(form).await;
                        return Err(error);
                    }
                    drop(file);
                    let sha256 = hasher
                        .finalize()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    out.push(Ok(SavedFile {
                        name,
                        path: partial.keep(),
                        size,
                        sha256,
                    }));
                }
                End::Refused(key) => {
                    drop((file, partial));
                    while let Ok(Some(_)) = field.chunk().await {}
                    out.push(Err((name, key)));
                }
                End::Stop(key) => {
                    drop((file, partial));
                    let name = if key == K::TOO_LARGE_UNNAMED {
                        String::new()
                    } else {
                        name
                    };
                    out.push(Err((name, key)));
                    break;
                }
            }
        }
        if out.is_empty() {
            out.push(Err((String::new(), K::MISSING)));
        }
        Ok(out)
    }
}

/// Marker that the `X-CSRF-Token` header equals the CSRF cookie (JSON API).
pub(crate) struct CsrfHeader;

impl FromRequestParts<AppState> for CsrfHeader {
    type Rejection = crate::web::api::v1::ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let cookie = cookies::read(&parts.headers, cookies::names(state.cfg.mode).csrf);
        let sent = parts
            .headers
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok());
        match (cookie, sent) {
            (Some(cookie), Some(sent)) if tokens::constant_time_eq(&cookie, sent) => Ok(Self),
            _ => Err(crate::web::api::v1::ApiError::csrf()),
        }
    }
}

/// The TCP peer address, when the server was started with connect info.
pub(crate) struct PeerAddr(pub Option<std::net::SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for PeerAddr {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0);
        Ok(Self(peer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::routing::get;
    use tower::ServiceExt;

    async fn status(app: Router, uri: &str) -> StatusCode {
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        app.oneshot(req).await.unwrap().status()
    }

    /// A local-mode state on a fresh data directory.
    async fn state() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_string_lossy().into_owned();
        let cfg = crate::config::Config::from_lookup(|key| match key {
            "DATA_DIR" => Some(data.clone()),
            _ => None,
        })
        .unwrap();
        let db = crate::db::open(&cfg.database_path, &cfg.data_dir.join("backups"))
            .await
            .unwrap();
        (dir, AppState::new(cfg, db).unwrap().with_healthy_disk())
    }

    /// POST `files` to a route that answers with what `save_all` returned
    /// (`ok <name> <size>` or `err <name> <key>` per line), under a
    /// request limit of `limit` bytes.
    async fn save_all_reply(limit: usize, files: &[(&str, usize)]) -> String {
        use axum::extract::DefaultBodyLimit;
        use axum::routing::post;
        use http_body_util::BodyExt;
        let (dir, state) = state().await;
        let target = dir.path().join("up");
        std::fs::create_dir_all(&target).unwrap();
        let handler = async move |mut upload: CsrfUploadToFile<MediaUpload>| {
            let lines: Vec<String> = upload
                .save_all(&target)
                .await
                .unwrap()
                .into_iter()
                .map(|each| match each {
                    Ok(file) => format!("ok {} {}", file.name, file.size),
                    Err((name, key)) => format!("err {name} {key}"),
                })
                .collect();
            lines.join("\n")
        };
        let app = Router::new()
            .route("/up", post(handler).layer(DefaultBodyLimit::max(limit)))
            .with_state(state);
        const B: &str = "XfpTestBoundary";
        let mut body =
            format!("--{B}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\ntok\r\n")
                .into_bytes();
        for (name, size) in files {
            body.extend_from_slice(
                format!(
                    "--{B}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend(std::iter::repeat_n(b'x', *size));
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{B}--\r\n").as_bytes());
        let req = Request::builder()
            .method("POST")
            .uri("/up")
            .header(header::COOKIE, "fp_csrf=tok")
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={B}"),
            )
            // In small pieces, as a browser's upload arrives.
            .body(Body::new(Pieces(
                body.chunks(256).map(|c| c.to_vec().into()).collect(),
                false,
            )))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// A request body sent in pieces, as a browser's upload arrives: each
    /// piece after a pause (the reader would otherwise take them all at once).
    struct Pieces(std::collections::VecDeque<axum::body::Bytes>, bool);

    impl http_body::Body for Pieces {
        type Data = axum::body::Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
            self.1 = !self.1;
            if self.1 {
                cx.waker().wake_by_ref();
                return std::task::Poll::Pending;
            }
            std::task::Poll::Ready(
                self.0
                    .pop_front()
                    .map(|piece| Ok(http_body::Frame::data(piece))),
            )
        }
    }

    #[tokio::test]
    async fn save_all_keeps_every_file_under_the_limits() {
        assert_eq!(
            save_all_reply(
                64 * 1024,
                &[("a.png", 300), ("", 0), ("b.png", 0), ("c.png", 10)]
            )
            .await,
            "ok a.png 300\nerr b.png error.media_missing\nok c.png 10"
        );
        assert_eq!(
            save_all_reply(64 * 1024, &[]).await,
            "err  error.media_missing"
        );
    }

    #[tokio::test]
    async fn a_request_over_the_limit_keeps_the_files_before_it() {
        // The third file is small: the request as a whole is too large.
        assert_eq!(
            save_all_reply(
                4096,
                &[
                    ("a.png", 1000),
                    ("b.png", 1000),
                    ("c.png", 3000),
                    ("d.png", 10)
                ]
            )
            .await,
            "ok a.png 1000\nok b.png 1000\nerr  error.media_upload_too_large"
        );
    }

    #[tokio::test]
    async fn unparseable_value_is_not_found() {
        let app = Router::new().route("/p/{id}", get(|PathParams(_): PathParams<i64>| async {}));
        assert_eq!(status(app, "/p/abc").await, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn route_without_the_parameter_is_a_server_error() {
        // A handler wired to a route that has no such parameter is a bug in
        // the router, not a missing page.
        let app = Router::new().route("/p", get(|PathParams(_): PathParams<i64>| async {}));
        assert_eq!(status(app, "/p").await, StatusCode::INTERNAL_SERVER_ERROR);
    }
}
