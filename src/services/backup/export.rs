//! A full copy of the blog for download (spec "Making it"): the same
//! objects as a backup run, every file new, written into one streamed zip.
//!
//! [`begin`] takes the turn a backup or a cleanup run would take; [`run`]
//! (its own task) builds the snapshot and the packs in `DATA_DIR/tmp/export`
//! and copies each finished object into a stored zip that goes out through a
//! bounded channel read by the response body ([`ExportBody`]). A reader that
//! goes away or takes nothing for the stall limit cancels the export. The
//! backup chain and its bookkeeping are never touched.

use crate::security::permissions::Perm;
use crate::services::access;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body::{Body, Frame};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::SendTimeoutError;
use zip::write::{SimpleFileOptions, StreamWriter};
use zip::{CompressionMethod, ZipWriter};

use super::manifest::{self, FileEntry, Manifest, ObjRef};
use super::run::{
    self, CatchUnwind, DISK_MARGIN, RunKind, RunOutcome, Unfinished, file_work, internal,
    remove_work, take_turn,
};
use super::{BackupError, BackupParts, crypt};
use crate::config::Config;
use crate::db::Db;
use crate::repo;
use crate::repo::backups::RunCounts;
use crate::services::users::User;

/// An export's pack is closed once it holds this many bytes of files
/// (a backup's holds [`super::pack::PACK_LIMIT`]): less local disk.
pub const EXPORT_PACK_LIMIT: u64 = 64 * 1024 * 1024;
/// No chunk taken by the reader for this long cancels the export.
pub const STALL_LIMIT: Duration = Duration::from_secs(300);
/// The `destination` of an export's run row.
pub const DESTINATION: &str = "download";

/// Bytes in one chunk sent to the reader.
const CHUNK: usize = 64 * 1024;
/// Chunks the channel holds before the writer waits for the reader.
const CHANNEL_CHUNKS: usize = 4;

/// The backup parts an export task owns (it outlives the request).
#[derive(Clone)]
pub struct OwnedBackupParts {
    pub db: Db,
    pub cfg: Arc<Config>,
    /// Bytes sent by the run in progress (shared with backup runs).
    pub progress: Arc<AtomicU64>,
}

/// What an export holds, before packs and gzip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Estimate {
    /// The database size plus the size of every file.
    pub bytes: u64,
    /// Files under `media/`, `pages/` and `themes/`.
    pub files: u64,
}

/// The size of a copy: the database plus the files a backup covers.
pub async fn estimate(cfg: &Config) -> Result<Estimate, BackupError> {
    let (db_path, data_dir) = (cfg.database_path.clone(), cfg.data_dir.clone());
    file_work(move || {
        let db = std::fs::metadata(&db_path)?.len();
        let walked = manifest::walk(&data_dir)?;
        Ok(Estimate {
            bytes: walked.iter().fold(db, |sum, f| sum.saturating_add(f.size)),
            files: walked.len() as u64,
        })
    })
    .await
}

/// The download's name for a copy taken at `stamp`.
pub fn file_name(stamp: &str) -> String {
    format!("featherpost-{stamp}.zip")
}

/// An export that holds the turn. Pass it to [`run`]; dropped instead, its
/// run row ends `failed` (`cancelled`) and the turn is free again.
pub struct ExportJob {
    pub run_id: i64,
    pub stamp: String,
    /// `featherpost-<stamp>.zip`.
    pub file_name: String,
    /// [`EXPORT_PACK_LIMIT`]; tests make it small.
    pub pack_limit: u64,
    guard: Unfinished,
}

/// Takes the turn (`Err(Busy)` if a backup, a cleanup or an export runs),
/// after checking the passphrase and that the data disk has room for the
/// database copy and one pack (`Err(DiskFull)`); a refused export leaves no
/// run row. Writes the audit row `backup.export`.
pub async fn begin(parts: &BackupParts<'_>, actor: &User) -> Result<ExportJob, BackupError> {
    if !access::can(actor, Perm::ExportDownload) {
        return Err(BackupError::NotFound);
    }
    let cfg = parts.cfg;
    run::passphrase(cfg)?;
    let db_size = std::fs::metadata(&cfg.database_path)?.len();
    let need = db_size
        .saturating_add(EXPORT_PACK_LIMIT)
        .saturating_add(DISK_MARGIN);
    if run::free_bytes(&cfg.data_dir)? < need {
        return Err(BackupError::DiskFull);
    }
    let run_id = take_turn(parts.db, RunKind::Export.code(), DESTINATION, Some(actor)).await?;
    let guard = Unfinished {
        db: parts.db.clone(),
        run_id,
        work: cfg.export_tmp_dir(),
        armed: true,
        status: "failed",
        error: Some(BackupError::Cancelled.code()),
    };
    repo::audit::insert(
        &parts.db.write,
        Some(actor.id),
        "backup.export",
        None,
        &serde_json::json!({ "run_id": run_id }),
    )
    .await
    .map_err(internal)?;
    let stamp = manifest::stamp(jiff::Timestamp::now());
    Ok(ExportJob {
        run_id,
        file_name: file_name(&stamp),
        stamp,
        pack_limit: EXPORT_PACK_LIMIT,
        guard,
    })
}

/// The writing end of an export: [`run`] sends the zip through it.
pub struct ExportSender {
    tx: mpsc::Sender<Bytes>,
    failed: Arc<OnceLock<String>>,
}

/// The reading end: the response body. It ends cleanly once the zip is
/// complete. An export that failed while the reader was still there ends
/// it with an `Err` frame after the chunks already sent, so the server
/// aborts the response and the browser marks the download as failed.
pub struct ExportBody {
    rx: mpsc::Receiver<Bytes>,
    failed: Arc<OnceLock<String>>,
    ended: bool,
}

/// A bounded channel of a few 64 KiB chunks.
pub fn channel() -> (ExportSender, ExportBody) {
    let (tx, rx) = mpsc::channel(CHANNEL_CHUNKS);
    let failed = Arc::new(OnceLock::new());
    (
        ExportSender {
            tx,
            failed: failed.clone(),
        },
        ExportBody {
            rx,
            failed,
            ended: false,
        },
    )
}

impl Body for ExportBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        if this.ended {
            return Poll::Ready(None);
        }
        match this.rx.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            Poll::Ready(None) => {
                this.ended = true;
                // Every sender is gone, so `run` has decided by now.
                Poll::Ready(
                    this.failed
                        .get()
                        .map(|why| Err(io::Error::other(why.clone()))),
                )
            }
        }
    }
}

/// Make the copy into `out` and end the run row. Run it in its own task
/// (`tokio::spawn`). A reader that goes away or takes no chunk for `stall`
/// ends the row `failed` with `cancelled`; a panic or another failure ends
/// it `failed` too; unless the reader went away, the body then ends on an
/// error. The working folder is removed whatever happened.
pub async fn run(
    parts: OwnedBackupParts,
    job: ExportJob,
    out: ExportSender,
    stall: Duration,
) -> RunOutcome {
    let ExportJob {
        run_id,
        stamp,
        pack_limit,
        mut guard,
        ..
    } = job;
    let work = guard.work.clone();
    parts.progress.store(0, Ordering::Relaxed);
    // Held until the outcome is known: the body cannot end before `run`
    // has said whether it failed.
    let ExportSender { tx, failed } = out;
    let keep_open = tx.clone();
    let sent = Arc::new(AtomicU64::new(0));
    let abort = Arc::new(AtomicBool::new(false));
    let writer = ChannelWriter {
        tx,
        handle: tokio::runtime::Handle::current(),
        stall,
        buf: Vec::with_capacity(CHUNK),
        sent: sent.clone(),
        progress: parts.progress.clone(),
        abort: abort.clone(),
        failed: None,
    };
    let zip = OuterZip {
        zip: Some(ZipWriter::new_stream(writer)),
        abort,
    };

    let mut counts = RunCounts::default();
    let result = CatchUnwind(Box::pin(steps(
        &parts,
        &stamp,
        pack_limit,
        &work,
        zip,
        &mut counts,
    )))
    .await
    .unwrap_or_else(|_| {
        tracing::error!(run_id, "export panicked");
        Err(BackupError::Io(
            "the export stopped on an internal error".into(),
        ))
    });
    counts.bytes_sent = i64::try_from(sent.load(Ordering::Relaxed)).unwrap_or(i64::MAX);

    let clean = work.clone();
    match tokio::task::spawn_blocking(move || remove_work(&clean)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::warn!(%err, "cannot empty the export working folder"),
        Err(err) => tracing::warn!(%err, "cannot empty the export working folder"),
    }

    let (status, done_stamp, error, outcome) = match result {
        Ok(()) => (
            "success",
            Some(stamp.as_str()),
            None,
            RunOutcome::Success {
                run_id,
                stamp: stamp.clone(),
            },
        ),
        Err(err) => {
            let code = err.code();
            // A reader still there learns of it; one gone needs nothing.
            if !keep_open.is_closed() {
                // Already set by an earlier failure: the first reason is kept.
                let _ = failed.set(format!("the export failed: {code}"));
            }
            if matches!(err, BackupError::Cancelled) {
                tracing::info!(run_id, "export cancelled: the download stopped");
            } else {
                tracing::warn!(run_id, code, error = %err, "export failed");
            }
            (
                "failed",
                None,
                Some(code),
                RunOutcome::Failed { run_id, code },
            )
        }
    };
    match repo::backups::finish_run(&parts.db.write, run_id, status, &counts, done_stamp, error)
        .await
    {
        Ok(()) => guard.armed = false,
        // The guard ends the row instead.
        Err(err) => {
            tracing::error!(run_id, error = %format!("{err:#}"), "cannot end the export run")
        }
    }
    outcome
}

async fn steps(
    parts: &OwnedBackupParts,
    stamp: &str,
    pack_limit: u64,
    work: &Path,
    mut zip: OuterZip,
    counts: &mut RunCounts,
) -> Result<(), BackupError> {
    let cfg = &*parts.cfg;

    // 1. Preconditions: `begin` checked the disk; the passphrase as text.
    let passphrase = run::passphrase(cfg)?;
    let encrypted = passphrase.is_some();
    let key_id = crypt::key_id(passphrase.as_deref());

    // 2. Snapshot: a copy of the database without sessions and delivery
    // errors, gzipped and sealed, as a backup's.
    remove_work(work)?;
    std::fs::create_dir_all(work)?;
    let raw = work.join(format!("{stamp}.db"));
    repo::backups::vacuum_into(&parts.db.read, &raw)
        .await
        .map_err(internal)?;
    let rows = repo::backups::strip_snapshot(&raw)
        .await
        .map_err(internal)?;
    if rows != ["ok"] {
        return Err(BackupError::Integrity(format!(
            "the database copy: {}",
            rows.join("; ")
        )));
    }
    let snapshot_db_size = std::fs::metadata(&raw)?.len();
    let snapshot_file = work.join(format!("{stamp}.db.gz.sealed"));
    run::seal(raw, snapshot_file.clone(), true, passphrase.clone()).await?;

    // 3. Every file is new.
    let data_dir = cfg.data_dir.clone();
    let walked = file_work(move || Ok(manifest::walk(&data_dir)?)).await?;
    #[cfg(test)]
    if let Some(hook) = run::tests::AFTER_WALK.take() {
        hook();
    }

    // 4. Packs, each written into the zip and removed before the next is
    // built; then the snapshot and the manifest.
    let mut packs: Vec<ObjRef> = Vec::new();
    let mut files: Vec<FileEntry> = Vec::new();
    let mut todo = walked;
    while !todo.is_empty() {
        let plain = work.join("pack.zip");
        let (data_dir, work_dir, dst) = (cfg.data_dir.clone(), work.to_path_buf(), plain.clone());
        let built =
            file_work(move || run::build_pack(&data_dir, &work_dir, &dst, todo, pack_limit))
                .await?;
        todo = built.rest;
        if built.dropped > 0 {
            counts.files_dropped += i64::try_from(built.dropped).unwrap_or(i64::MAX);
            tracing::info!(
                files = built.dropped,
                "files changed or vanished while read; the export leaves them out"
            );
        }
        if built.added.is_empty() {
            continue;
        }
        let n = u32::try_from(packs.len() + 1).map_err(internal)?;
        let file = if encrypted {
            let sealed = work.join("pack.zip.sealed");
            run::seal(plain, sealed.clone(), false, passphrase.clone()).await?;
            sealed
        } else {
            plain
        };
        let name = manifest::pack_name(stamp, n, encrypted);
        let obj;
        (zip, obj) = zip_work(zip, move |z| z.add(name, &file)).await?;
        packs.push(obj);
        #[cfg(test)]
        if tests::FAIL_AFTER_PACK.take() {
            return Err(BackupError::Io("injected failure".into()));
        }
        files.extend(built.added.into_iter().map(|f| FileEntry {
            path: f.path,
            size: f.size,
            mtime_ns: f.mtime_ns,
            pack: n,
        }));
    }
    counts.files_new = i64::try_from(files.len()).unwrap_or(i64::MAX);

    let name = manifest::snapshot_name(stamp, encrypted);
    let mut snapshot;
    (zip, snapshot) = zip_work(zip, move |z| z.add(name, &snapshot_file)).await?;
    snapshot.db_size = Some(snapshot_db_size);
    counts.db_bytes = i64::try_from(snapshot.size).unwrap_or(i64::MAX);

    let doc = Manifest {
        format: Manifest::FORMAT,
        stamp: stamp.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        encrypted,
        key_id,
        snapshot,
        packs,
        files,
        export: true,
    };
    let json = work.join(format!("{stamp}.json"));
    // Written as it is serialised, never whole in memory.
    let mut out = std::io::BufWriter::new(std::fs::File::create(&json)?);
    serde_json::to_writer(&mut out, &doc).map_err(internal)?;
    std::io::Write::flush(&mut out)?;
    drop(out);
    let manifest_file = work.join(format!("{stamp}.json.gz.sealed"));
    run::seal(json, manifest_file.clone(), true, passphrase).await?;
    let name = manifest::manifest_name(stamp, encrypted);
    (zip, _) = zip_work(zip, move |z| z.add(name, &manifest_file)).await?;

    // The central directory, and the last chunk.
    file_work(move || zip.finish()).await
}

/// `f` on the blocking pool with the zip moved in, and the zip back out.
async fn zip_work<T: Send + 'static>(
    mut zip: OuterZip,
    f: impl FnOnce(&mut OuterZip) -> Result<T, BackupError> + Send + 'static,
) -> Result<(OuterZip, T), BackupError> {
    file_work(move || {
        let value = f(&mut zip)?;
        Ok((zip, value))
    })
    .await
}

/// The outer zip. Dropped before [`OuterZip::finish`] (a failure, a
/// cancel, a panic), it writes nothing more: the reader gets a zip without
/// its central directory, which no unzip tool takes for a whole copy.
struct OuterZip {
    zip: Option<ZipWriter<StreamWriter<ChannelWriter>>>,
    abort: Arc<AtomicBool>,
}

impl OuterZip {
    /// Copy the finished object `file` in as entry `name` and remove it.
    fn add(&mut self, name: String, file: &Path) -> Result<ObjRef, BackupError> {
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
    fn finish(mut self) -> Result<(), BackupError> {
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

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::sync::Arc;

    use http_body_util::BodyExt as _;

    use super::*;
    use crate::config::{Config, Secret};
    use crate::repo;
    use crate::services::backup::run::tests::{AFTER_WALK, FAKE_FREE, Fixture};
    use crate::services::backup::run::{DISK_MARGIN, RunKind, RunOutcome};
    use crate::services::backup::{BackupParts, crypt, manifest};
    use crate::services::users::User;

    thread_local! {
        /// Fails the export once, right after its first pack went out.
        pub(super) static FAIL_AFTER_PACK: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    /// Every frame of `body`: the data frames' bytes, then `Err(text)` if
    /// the body ended on an error.
    async fn drain(mut body: ExportBody) -> (Vec<u8>, Result<(), String>) {
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            match frame {
                Ok(frame) => bytes.extend_from_slice(frame.data_ref().unwrap()),
                Err(err) => {
                    assert!(body.frame().await.is_none(), "nothing after the error");
                    return (bytes, Err(err.to_string()));
                }
            }
        }
        (bytes, Ok(()))
    }

    async fn admin(f: &Fixture) -> User {
        let id = match repo::users::find_by_username(&f.state.db.read, "admin")
            .await
            .unwrap()
        {
            Some(user) => return user,
            None => repo::users::insert(&f.state.db.write, "admin", "Admin", None)
                .await
                .unwrap(),
        };
        repo::users::find_by_id(&f.state.db.read, id)
            .await
            .unwrap()
            .unwrap()
    }

    fn owned(f: &Fixture, cfg: &Config) -> OwnedBackupParts {
        OwnedBackupParts {
            db: f.state.db.clone(),
            cfg: Arc::new(cfg.clone()),
            progress: f.state.backup_progress.clone(),
        }
    }

    async fn start(f: &Fixture, cfg: &Config) -> ExportJob {
        let parts = BackupParts {
            cfg,
            ..f.state.backup_parts()
        };
        begin(&parts, &admin(f).await).await.unwrap()
    }

    /// An export collected into memory.
    struct Done {
        outcome: RunOutcome,
        stamp: String,
        bytes: Vec<u8>,
    }

    async fn export_with(f: &Fixture, cfg: &Config, limit: Option<u64>) -> Done {
        let mut job = start(f, cfg).await;
        if let Some(limit) = limit {
            job.pack_limit = limit;
        }
        let stamp = job.stamp.clone();
        let (tx, body) = channel();
        let (outcome, bytes) = tokio::join!(run(owned(f, cfg), job, tx, STALL_LIMIT), async {
            body.collect().await.unwrap().to_bytes().to_vec()
        });
        Done {
            outcome,
            stamp,
            bytes,
        }
    }

    async fn export(f: &Fixture) -> Done {
        export_with(f, &f.state.cfg, None).await
    }

    async fn row(f: &Fixture, run_id: i64) -> repo::backups::RunRow {
        repo::backups::run_by_id(&f.state.db.read, run_id)
            .await
            .unwrap()
            .unwrap()
    }

    fn base_files(f: &Fixture) {
        f.write("media/ab/1.jpg", b"one");
        f.write("media/ab/2.jpg", b"two two");
        f.write("pages/1/v1/index.html", b"<p>page</p>");
        f.write("themes/plain/theme.toml", b"name = \"plain\"");
    }

    fn archive(bytes: &[u8]) -> zip::ZipArchive<std::io::Cursor<Vec<u8>>> {
        zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec())).unwrap()
    }

    fn names(bytes: &[u8]) -> Vec<String> {
        archive(bytes)
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect()
    }

    /// Entry `name` copied to a file in the fixture folder.
    fn entry_file(f: &Fixture, bytes: &[u8], name: &str) -> std::path::PathBuf {
        let mut zip = archive(bytes);
        let mut entry = zip.by_name(name).unwrap();
        let mut body = Vec::new();
        entry.read_to_end(&mut body).unwrap();
        let path = f.dir.path().join(name.replace('/', "_"));
        std::fs::write(&path, body).unwrap();
        path
    }

    fn read_manifest(f: &Fixture, done: &Done, passphrase: Option<&str>) -> Manifest {
        let name = manifest::manifest_name(&done.stamp, passphrase.is_some());
        let sealed = entry_file(f, &done.bytes, &name);
        let json = f.dir.path().join("manifest.json");
        crypt::open_file(&sealed, &json, true, passphrase).unwrap();
        serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap()
    }

    fn export_tmp_gone(f: &Fixture) -> bool {
        !f.state.cfg.export_tmp_dir().exists()
    }

    async fn count(f: &Fixture, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
            .fetch_one(&f.state.db.read)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn export_roundtrips_layout() {
        let f = Fixture::new().await;
        base_files(&f);
        let done = export(&f).await;
        let RunOutcome::Success { run_id, stamp } = &done.outcome else {
            panic!("expected a success, got {:?}", done.outcome);
        };
        assert_eq!(stamp, &done.stamp);
        let s = &done.stamp;
        assert_eq!(
            names(&done.bytes),
            [
                format!("packs/{s}-1.zip"),
                format!("snapshots/{s}.db.gz"),
                format!("manifests/{s}.json.gz"),
            ]
        );

        let m = read_manifest(&f, &done, None);
        assert!(m.export);
        assert!(!m.encrypted);
        assert_eq!(m.files.len(), 4);
        assert_eq!(m.packs.len(), 1);
        for obj in m.packs.iter().chain([&m.snapshot]) {
            let file = entry_file(&f, &done.bytes, &obj.name);
            assert_eq!(
                crypt::sha256_file(&file).unwrap(),
                (obj.size, obj.sha256.clone())
            );
        }

        let row = row(&f, *run_id).await;
        assert_eq!(row.kind, "export");
        assert_eq!(row.destination, "download");
        assert_eq!(row.status, "success");
        assert_eq!(row.stamp.as_deref(), Some(s.as_str()));
        assert_eq!(row.files_new, 4);
        assert_eq!(row.bytes_sent, done.bytes.len() as i64);
        assert_eq!(row.db_bytes, m.snapshot.size as i64);
        assert!(export_tmp_gone(&f));
        assert_eq!(
            count(
                &f,
                "SELECT COUNT(*) FROM audit_log WHERE action = 'backup.export' \
                 AND user_id IS NOT NULL"
            )
            .await,
            1
        );
    }

    #[tokio::test]
    async fn export_snapshot_has_no_sessions() {
        let f = Fixture::new().await;
        let db = &f.state.db;
        let user = admin(&f).await;
        sqlx::query("INSERT INTO sessions (id, user_id, expires_at) VALUES ('hash', ?, 'x')")
            .bind(user.id)
            .execute(&db.write)
            .await
            .unwrap();
        sqlx::query("INSERT INTO notifications (kind, severity) VALUES ('k', 'info')")
            .execute(&db.write)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO notification_deliveries (notification_id, channel, last_error) \
             VALUES (1, 'email', 'smtp said no')",
        )
        .execute(&db.write)
        .await
        .unwrap();
        let done = export(&f).await;
        assert!(matches!(done.outcome, RunOutcome::Success { .. }));

        let sealed = entry_file(
            &f,
            &done.bytes,
            &manifest::snapshot_name(&done.stamp, false),
        );
        let copy = f.dir.path().join("copy.db");
        crypt::open_file(&sealed, &copy, true, None).unwrap();
        use sqlx::Connection as _;
        let mut conn =
            sqlx::SqliteConnection::connect(&format!("sqlite://{}?mode=ro", copy.display()))
                .await
                .unwrap();
        for (table, want) in [
            ("sessions", 0),
            ("notification_deliveries", 0),
            ("users", 1),
        ] {
            let n: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                    .fetch_one(&mut conn)
                    .await
                    .unwrap();
            assert_eq!(n, want, "{table}");
        }
    }

    #[tokio::test]
    async fn export_encrypted_with_passphrase() {
        let f = Fixture::new().await;
        base_files(&f);
        let mut cfg = (*f.state.cfg).clone();
        cfg.backup.passphrase = Some(Secret::new("a passphrase of words"));
        let done = export_with(&f, &cfg, None).await;
        assert!(matches!(done.outcome, RunOutcome::Success { .. }));
        let names = names(&done.bytes);
        assert_eq!(names.len(), 3);
        assert!(names.iter().all(|n| n.ends_with(".age")), "{names:?}");

        let sealed = entry_file(&f, &done.bytes, &names[2]);
        let out = f.dir.path().join("plain.json");
        assert_eq!(
            crypt::open_file(&sealed, &out, true, None)
                .unwrap_err()
                .code(),
            "passphrase"
        );
        let m = read_manifest(&f, &done, Some("a passphrase of words"));
        assert!(m.encrypted && m.export);
        assert_eq!(m.key_id, crypt::key_id(Some("a passphrase of words")));
        let pack = entry_file(&f, &done.bytes, &m.packs[0].name);
        crypt::open_file(
            &pack,
            &f.dir.path().join("pack.zip"),
            false,
            Some("a passphrase of words"),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn export_leaves_backup_state_alone() {
        let f = Fixture::new().await;
        base_files(&f);
        assert!(matches!(
            f.run(RunKind::Manual, 0).await,
            RunOutcome::Success { .. }
        ));
        f.write("media/ef/5.jpg", b"five");
        let state = async |f: &Fixture| {
            let counts = (
                count(f, "SELECT COUNT(*) FROM backup_files").await,
                count(f, "SELECT COUNT(*) FROM backup_objects").await,
                count(f, "SELECT COUNT(*) FROM backup_manifest_packs").await,
            );
            let keys: Vec<(String, String)> = sqlx::query_as(
                "SELECT key, value FROM settings WHERE key LIKE 'backup_%' ORDER BY key",
            )
            .fetch_all(&f.state.db.read)
            .await
            .unwrap();
            (counts, keys)
        };
        let before = state(&f).await;
        assert!(before.1.iter().any(|(k, _)| k == "backup_chain"));
        let done = export(&f).await;
        assert!(matches!(done.outcome, RunOutcome::Success { .. }));
        assert_eq!(state(&f).await, before);
    }

    #[tokio::test]
    async fn packs_split_at_limit() {
        let f = Fixture::new().await;
        for n in 1..=3 {
            f.write(&format!("media/ab/{n}.jpg"), &[b'x'; 600]);
        }
        let done = export_with(&f, &f.state.cfg, Some(1024)).await;
        assert!(matches!(done.outcome, RunOutcome::Success { .. }));
        let m = read_manifest(&f, &done, None);
        assert!(m.packs.len() >= 2, "{:?}", m.packs);
        assert_eq!(m.files.len(), 3);
        let names = names(&done.bytes);
        for (i, obj) in m.packs.iter().enumerate() {
            assert_eq!(
                obj.name,
                manifest::pack_name(&done.stamp, i as u32 + 1, false)
            );
            assert_eq!(names[i], obj.name);
        }
    }

    #[tokio::test]
    async fn changing_file_is_dropped() {
        let f = Fixture::new().await;
        base_files(&f);
        let grows = f.state.cfg.data_dir.join("media/ab/2.jpg");
        AFTER_WALK.set(Some(Box::new(move || {
            std::fs::write(grows, b"two two and more").unwrap()
        })));
        let done = export(&f).await;
        let RunOutcome::Success { run_id, .. } = done.outcome else {
            panic!("expected a success, got {:?}", done.outcome);
        };
        let row = row(&f, run_id).await;
        assert_eq!((row.files_new, row.files_dropped), (3, 1));
        let m = read_manifest(&f, &done, None);
        assert_eq!(m.files.len(), 3);
        assert!(m.files.iter().all(|e| e.path != "media/ab/2.jpg"));
    }

    fn big_files(f: &Fixture) {
        for n in 1..=3 {
            f.write(&format!("media/ab/{n}.bin"), &vec![n as u8; 512 * 1024]);
        }
    }

    async fn assert_cancelled(f: &Fixture, outcome: &RunOutcome) {
        let RunOutcome::Failed { run_id, code } = outcome else {
            panic!("expected a failure, got {outcome:?}");
        };
        assert_eq!(*code, "cancelled");
        assert_eq!(*code, BackupError::Cancelled.code());
        let row = row(f, *run_id).await;
        assert_eq!(
            (row.status.as_str(), row.error.as_deref()),
            ("failed", Some("cancelled"))
        );
        assert!(export_tmp_gone(f));
        // The turn is free again.
        start(f, &f.state.cfg).await;
    }

    #[tokio::test]
    async fn cancel_when_reader_drops() {
        let f = Fixture::new().await;
        big_files(&f);
        let job = start(&f, &f.state.cfg).await;
        let (tx, mut body) = channel();
        let (outcome, ()) =
            tokio::join!(run(owned(&f, &f.state.cfg), job, tx, STALL_LIMIT), async {
                let first = body.frame().await.unwrap().unwrap();
                assert!(first.is_data());
                drop(body);
            });
        assert_cancelled(&f, &outcome).await;
    }

    #[tokio::test]
    async fn cancel_when_reader_stalls() {
        let f = Fixture::new().await;
        big_files(&f);
        let job = start(&f, &f.state.cfg).await;
        let (tx, body) = channel();
        let outcome = run(
            owned(&f, &f.state.cfg),
            job,
            tx,
            std::time::Duration::from_millis(200),
        )
        .await;
        assert_cancelled(&f, &outcome).await;
        // The reader is still there: it gets what was sent, then an error.
        let (bytes, end) = drain(body).await;
        assert!(!bytes.is_empty());
        assert!(end.is_err(), "a stalled export must not end cleanly");
    }

    #[tokio::test]
    async fn failure_midway_aborts_the_body() {
        let f = Fixture::new().await;
        big_files(&f);
        let mut job = start(&f, &f.state.cfg).await;
        job.pack_limit = 1024;
        let (tx, body) = channel();
        FAIL_AFTER_PACK.set(true);
        let (outcome, (bytes, end)) = tokio::join!(
            run(owned(&f, &f.state.cfg), job, tx, STALL_LIMIT),
            drain(body)
        );
        FAIL_AFTER_PACK.set(false);
        let RunOutcome::Failed { run_id, code } = outcome else {
            panic!("expected a failure, got {outcome:?}");
        };
        assert_eq!(code, "io");
        assert!(bytes.len() > 256 * 1024, "the first pack went out");
        assert!(end.is_err(), "a failed export must not end cleanly");
        let row = row(&f, run_id).await;
        assert_eq!(
            (row.status.as_str(), row.error.as_deref()),
            ("failed", Some("io"))
        );
        assert!(export_tmp_gone(&f));
    }

    #[test]
    fn body_fits_an_axum_response() {
        let (_tx, body) = channel();
        let _ = axum::body::Body::new(body);
    }

    #[tokio::test]
    async fn finished_export_ends_cleanly() {
        let f = Fixture::new().await;
        base_files(&f);
        let job = start(&f, &f.state.cfg).await;
        let (tx, body) = channel();
        let (outcome, (bytes, end)) = tokio::join!(
            run(owned(&f, &f.state.cfg), job, tx, STALL_LIMIT),
            drain(body)
        );
        assert!(matches!(outcome, RunOutcome::Success { .. }));
        assert_eq!(end, Ok(()));
        assert_eq!(names(&bytes).len(), 3);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn export_on_the_server_runtime() {
        let f = Fixture::new().await;
        base_files(&f);
        big_files(&f);
        let job = start(&f, &f.state.cfg).await;
        let (tx, body) = channel();
        let task = tokio::spawn(run(owned(&f, &f.state.cfg), job, tx, STALL_LIMIT));
        let bytes = body.collect().await.unwrap().to_bytes();
        assert!(matches!(task.await.unwrap(), RunOutcome::Success { .. }));
        assert_eq!(names(&bytes).len(), 3);
    }

    #[tokio::test]
    async fn dropped_job_ends_the_row() {
        let f = Fixture::new().await;
        let job = start(&f, &f.state.cfg).await;
        let run_id = job.run_id;
        drop(job);
        for _ in 0..200 {
            if row(&f, run_id).await.status != "running" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let row = row(&f, run_id).await;
        assert_eq!(
            (row.status.as_str(), row.error.as_deref()),
            ("failed", Some("cancelled"))
        );
    }

    #[tokio::test]
    async fn busy_while_backup_running() {
        let f = Fixture::new().await;
        repo::backups::insert_run(&f.state.db.write, "manual", "s3", None)
            .await
            .unwrap()
            .unwrap();
        let user = admin(&f).await;
        let err = begin(&f.state.backup_parts(), &user).await.err().unwrap();
        assert_eq!(err.code(), "busy");
        assert_eq!(count(&f, "SELECT COUNT(*) FROM backup_runs").await, 1);
        assert_eq!(
            count(
                &f,
                "SELECT COUNT(*) FROM audit_log WHERE action = 'backup.export'"
            )
            .await,
            0
        );
    }

    #[tokio::test]
    async fn disk_full_before_anything() {
        let f = Fixture::new().await;
        let user = admin(&f).await;
        let need = std::fs::metadata(&f.state.cfg.database_path).unwrap().len()
            + EXPORT_PACK_LIMIT
            + DISK_MARGIN;
        FAKE_FREE.with(|c| c.set(Some(need - 1)));
        let err = begin(&f.state.backup_parts(), &user).await.err();
        FAKE_FREE.with(|c| c.set(Some(need)));
        let ok = begin(&f.state.backup_parts(), &user).await;
        FAKE_FREE.with(|c| c.set(None));
        assert_eq!(err.unwrap().code(), "disk_full");
        let job = ok.unwrap();
        assert_eq!(
            count(&f, "SELECT COUNT(*) FROM backup_runs").await,
            1,
            "the refused export left no row"
        );
        assert_eq!(job.file_name, format!("featherpost-{}.zip", job.stamp));
        assert_eq!(job.pack_limit, EXPORT_PACK_LIMIT);
    }

    #[tokio::test]
    async fn estimate_counts_database_and_files() {
        let f = Fixture::new().await;
        base_files(&f);
        let db = std::fs::metadata(&f.state.cfg.database_path).unwrap().len();
        let e = estimate(&f.state.cfg).await.unwrap();
        assert_eq!(e.files, 4);
        assert_eq!(e.bytes, db + 3 + 7 + 11 + 14);
    }
}
