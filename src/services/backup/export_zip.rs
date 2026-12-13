//! The outer zip of an export, streamed into the channel the response body
//! reads: each finished object is copied in as a stored entry, through a
//! writer that sends 64 KiB chunks, waits for a slow reader up to the stall
//! limit, and goes quiet once the reader is gone or the export aborted.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::SendTimeoutError;
use zip::write::{SimpleFileOptions, StreamWriter};
use zip::{CompressionMethod, ZipWriter};

use super::BackupError;
use super::crypt;
use super::manifest::ObjRef;
use super::work::internal;

/// Bytes in one chunk sent to the reader.
const CHUNK: usize = 64 * 1024;

/// The outer zip. Dropped before [`OuterZip::finish`] (a failure, a
/// cancel, a panic), it writes nothing more: the reader gets a zip without
/// its central directory, which no unzip tool takes for a whole copy.
pub(super) struct OuterZip {
    zip: Option<ZipWriter<StreamWriter<ChannelWriter>>>,
    abort: Arc<AtomicBool>,
}

impl OuterZip {
    /// A zip sent into `tx` from the blocking pool (it blocks on the current
    /// runtime): a reader that takes nothing for `stall` cancels it. `sent`
    /// and `progress` count the bytes the reader was handed.
    pub(super) fn new(
        tx: mpsc::Sender<Bytes>,
        stall: Duration,
        sent: Arc<AtomicU64>,
        progress: Arc<AtomicU64>,
    ) -> Self {
        let abort = Arc::new(AtomicBool::new(false));
        let writer = ChannelWriter {
            tx,
            handle: tokio::runtime::Handle::current(),
            stall,
            buf: Vec::with_capacity(CHUNK),
            sent,
            progress,
            abort: abort.clone(),
            failed: None,
        };
        Self {
            zip: Some(ZipWriter::new_stream(writer)),
            abort,
        }
    }

    /// Copy the finished object `file` in as entry `name` and remove it.
    pub(super) fn add(&mut self, name: String, file: &Path) -> Result<ObjRef, BackupError> {
        let (size, sha256) = crypt::sha256_file(file)?;
        let zip = self
            .zip
            .as_mut()
            .ok_or_else(|| internal("the export zip is closed"))?;
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(size >= u64::from(u32::MAX));
        zip.start_file(name.as_str(), options).map_err(zip_err)?;
        let copied = io::copy(&mut File::open(file)?, zip).map_err(out_err)?;
        if copied != size {
            return Err(BackupError::Io(format!(
                "{name} changed while it was copied"
            )));
        }
        // Cleanup only: a file already gone, or one left behind, changes no result here.
        let _ = std::fs::remove_file(file);
        Ok(ObjRef {
            name,
            size,
            sha256,
            db_size: None,
        })
    }

    /// Write the central directory and send what is left.
    pub(super) fn finish(mut self) -> Result<(), BackupError> {
        let zip = self
            .zip
            .take()
            .ok_or_else(|| internal("the export zip is closed"))?;
        let mut writer = zip.finish().map_err(zip_err)?.into_inner();
        writer.flush().map_err(out_err)
    }
}

impl Drop for OuterZip {
    fn drop(&mut self) {
        if let Some(zip) = self.zip.take() {
            // `ZipWriter` writes its central directory on drop: discard it.
            self.abort.store(true, Ordering::Relaxed);
            drop(zip);
        }
    }
}

/// A send that failed because the reader went away or stalled.
fn out_err(err: io::Error) -> BackupError {
    match err.kind() {
        io::ErrorKind::BrokenPipe | io::ErrorKind::TimedOut => BackupError::Cancelled,
        _ => err.into(),
    }
}

fn zip_err(err: zip::result::ZipError) -> BackupError {
    match err {
        zip::result::ZipError::Io(err) => out_err(err),
        other => BackupError::Io(other.to_string()),
    }
}

/// Buffers 64 KiB and sends it into the channel; used on the blocking pool
/// only. A closed channel is `BrokenPipe`, a reader that takes nothing for
/// `stall` is `TimedOut`. After a failure or an abort it takes and drops
/// every byte, so the zip writer's own clean-up never waits.
struct ChannelWriter {
    tx: mpsc::Sender<Bytes>,
    handle: tokio::runtime::Handle,
    stall: Duration,
    buf: Vec<u8>,
    /// Bytes the reader was handed.
    sent: Arc<AtomicU64>,
    progress: Arc<AtomicU64>,
    abort: Arc<AtomicBool>,
    failed: Option<io::ErrorKind>,
}

impl ChannelWriter {
    fn dead(&self) -> bool {
        self.failed.is_some() || self.abort.load(Ordering::Relaxed)
    }

    fn send(&mut self) -> io::Result<()> {
        if let Some(kind) = self.failed {
            return Err(kind.into());
        }
        if self.buf.is_empty() || self.abort.load(Ordering::Relaxed) {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::replace(&mut self.buf, Vec::with_capacity(CHUNK)));
        let len = chunk.len() as u64;
        let kind = match self
            .handle
            .block_on(self.tx.send_timeout(chunk, self.stall))
        {
            Ok(()) => {
                self.sent.fetch_add(len, Ordering::Relaxed);
                self.progress.fetch_add(len, Ordering::Relaxed);
                return Ok(());
            }
            Err(SendTimeoutError::Closed(_)) => io::ErrorKind::BrokenPipe,
            Err(SendTimeoutError::Timeout(_)) => io::ErrorKind::TimedOut,
        };
        self.failed = Some(kind);
        Err(kind.into())
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.dead() {
            return Ok(data.len());
        }
        let n = data.len().min(CHUNK - self.buf.len());
        self.buf.extend_from_slice(&data[..n]);
        if self.buf.len() == CHUNK {
            self.send()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send()
    }
}
