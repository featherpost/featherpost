//! Streaming a stored file as a response body, shared by the routes that
//! serve files from disk (HTML post files, media).

use std::io;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use tokio::io::{AsyncRead, ReadBuf};

/// How much of a file is read per body chunk when streaming.
const CHUNK: usize = 64 * 1024;

/// A response body that streams a file from disk in [`CHUNK`]-sized
/// pieces, so a large file is never held in memory whole.
pub(crate) struct FileBody {
    file: tokio::fs::File,
    /// Bytes still to send; the file's length when opened.
    remaining: u64,
    buf: Box<[u8]>,
}

impl FileBody {
    /// Open a regular file; anything else (a folder, a device) is
    /// `NotFound`.
    pub(crate) async fn open(path: &Path) -> io::Result<Self> {
        let file = tokio::fs::File::open(path).await?;
        let meta = file.metadata().await?;
        if !meta.is_file() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(Self {
            file,
            remaining: meta.len(),
            buf: vec![0; CHUNK].into_boxed_slice(),
        })
    }

    /// A `200` streaming the whole file, with its `Content-Type`,
    /// `Content-Length`, `Cache-Control` and `Accept-Ranges: none` (files
    /// are always sent whole). A `HEAD` keeps the headers without a body.
    pub(crate) fn into_response(
        self,
        content_type: &'static str,
        cache_control: &'static str,
    ) -> Response {
        let len = self.remaining;
        let mut res = Body::new(self).into_response();
        let headers = res.headers_mut();
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(cache_control),
        );
        res
    }
}

impl http_body::Body for FileBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(None);
        }
        let want = usize::try_from(this.remaining).map_or(CHUNK, |r| r.min(CHUNK));
        let mut buf = ReadBuf::new(&mut this.buf[..want]);
        match Pin::new(&mut this.file).poll_read(cx, &mut buf) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(err)) => Poll::Ready(Some(Err(err))),
            Poll::Ready(Ok(())) => {
                let read = buf.filled();
                if read.is_empty() {
                    // Shorter than when opened: stored files never change,
                    // so this is a broken disk, not a new file.
                    return Poll::Ready(Some(Err(io::ErrorKind::UnexpectedEof.into())));
                }
                this.remaining -= read.len() as u64;
                Poll::Ready(Some(Ok(http_body::Frame::data(Bytes::copy_from_slice(
                    read,
                )))))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.remaining == 0
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.remaining)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn streams_the_whole_file_in_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let bytes: Vec<u8> = (0..(CHUNK * 2 + 17)).map(|i| i as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let res = FileBody::open(&path)
            .await
            .unwrap()
            .into_response("image/png", "no-store");
        assert_eq!(
            res.headers()[header::CONTENT_LENGTH],
            bytes.len().to_string()
        );
        assert_eq!(res.headers()[header::ACCEPT_RANGES], "none");
        let body = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body.as_ref(), bytes.as_slice());
        assert_eq!(
            FileBody::open(dir.path()).await.err().map(|e| e.kind()),
            Some(io::ErrorKind::NotFound)
        );
    }
}
