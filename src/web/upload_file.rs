//! File uploads streamed to disk ([`CsrfUploadToFile`], and
//! [`ApiUploadToFile`] for the JSON API): never held in memory, counted and
//! hashed as they are written.

use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use axum::extract::{FromRequest, FromRequestParts, Multipart, Request};
use axum::response::Response;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::SemaphorePermit;

use crate::app::AppState;
use crate::services::{DISK_FULL_KEY, staging};
use crate::web::extract::CsrfHeader;
use crate::web::upload::{
    Token, UploadKind, busy, disk_full, drain, drain_had_file, idle_limited, multipart_with_token,
    too_big,
};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::upload::MediaUpload;
    use axum::Router;
    use axum::body::Body;
    use axum::http::header;
    use tower::ServiceExt;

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
}
