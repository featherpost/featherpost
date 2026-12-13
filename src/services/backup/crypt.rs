//! Streaming gzip and age (scrypt passphrase) for backup files. Everything
//! runs on the caller's thread with 64 KiB buffers; callers use
//! `spawn_blocking`.

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use age::secrecy::SecretString;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};

use super::BackupError;

const BUF: usize = 64 * 1024;
/// scrypt log2(N): 32 MiB per run, inside the container budget (age's own
/// default, 18, needs 256 MiB).
const WORK_FACTOR: u8 = 15;
/// The first bytes of every age file.
const AGE_MAGIC: &[u8] = b"age-encryption.org/v1\n";

/// The key id stored in settings and manifests: `plain` without a
/// passphrase, else 16 hex digits of a salted SHA-256.
pub fn key_id(passphrase: Option<&str>) -> String {
    let Some(passphrase) = passphrase else {
        return "plain".to_string();
    };
    let mut hash = Sha256::new();
    hash.update(b"featherpost backup key v1\0");
    hash.update(passphrase.as_bytes());
    hex(&hash.finalize())[..16].to_string()
}

pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        // Writing to a String cannot fail.
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The first 12 hex digits of the SHA-256 of `text`: a short name that
/// tells two texts apart without showing them.
pub(super) fn short_hash(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))[..12].to_string()
}

/// What was written: its size and SHA-256 (lowercase hex).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub size: u64,
    pub sha256: String,
}

/// Counts and hashes what passes through.
pub(super) struct HashWriter<W> {
    inner: W,
    hash: Sha256,
    size: u64,
}

impl HashWriter<io::Sink> {
    /// Counts and hashes, keeping nothing (a download checked as it
    /// streams).
    pub(super) fn sink() -> Self {
        Self {
            inner: io::sink(),
            hash: Sha256::new(),
            size: 0,
        }
    }

    /// The bytes written and their SHA-256 (lowercase hex).
    pub(super) fn finish(self) -> (u64, String) {
        (self.size, hex(&self.hash.finalize()))
    }
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hash.update(&buf[..n]);
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Size and SHA-256 of a file.
pub fn sha256_file(path: &Path) -> io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; BUF];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, hex(&hash.finalize())))
}

/// A sibling file that becomes `dst` only on [`Part::commit`]; dropped
/// otherwise, it is deleted, so a failure leaves nothing behind.
pub(super) struct Part {
    path: PathBuf,
    done: bool,
}

impl Part {
    fn new(dst: &Path) -> Self {
        let mut name = dst.as_os_str().to_owned();
        name.push(".part");
        Self::at(PathBuf::from(name))
    }

    /// A part file at an exact path.
    pub(super) fn at(path: PathBuf) -> Self {
        Self { path, done: false }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn create(&self) -> io::Result<File> {
        File::create(&self.path)
    }

    pub(super) fn commit(mut self, dst: &Path) -> io::Result<()> {
        std::fs::rename(&self.path, dst)?;
        self.done = true;
        Ok(())
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.done {
            // Cleanup only: a file already gone, or one left behind, changes no result here.
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// `src` → gzip (if `gzip`) → age (if a passphrase) → `dst`. The returned
/// size and hash are those of `dst`. `dst` appears only when complete.
///
/// A passphrase is only used for output; a plaintext input given to
/// [`open_file`] with a passphrase set is accepted on purpose (old
/// unencrypted backup chains stay readable).
pub fn seal_file(
    src: &Path,
    dst: &Path,
    gzip: bool,
    passphrase: Option<&str>,
) -> Result<Sealed, BackupError> {
    let mut input = BufReader::with_capacity(BUF, File::open(src)?);
    let part = Part::new(dst);
    let out = HashWriter {
        inner: BufWriter::with_capacity(BUF, part.create()?),
        hash: Sha256::new(),
        size: 0,
    };

    // Each stage is finished in order: gzip trailer, age final chunk, flush.
    let mut out = match passphrase {
        Some(passphrase) => {
            let mut recipient = age::scrypt::Recipient::new(SecretString::from(passphrase));
            recipient.set_work_factor(WORK_FACTOR);
            let encryptor = age::Encryptor::with_recipients(std::iter::once(&recipient as _))
                .expect("a single scrypt recipient is always accepted");
            let sink = encryptor.wrap_output(out)?;
            copy_through(&mut input, sink, gzip)?.finish()?
        }
        None => copy_through(&mut input, out, gzip)?,
    };
    out.flush()?;
    part.commit(dst)?;
    Ok(Sealed {
        size: out.size,
        sha256: hex(&out.hash.finalize()),
    })
}

/// Copies `input` into `sink`, gzipping on the way; returns the sink.
fn copy_through<W: Write>(input: &mut impl Read, sink: W, gzip: bool) -> io::Result<W> {
    if gzip {
        let mut gz = GzEncoder::new(sink, Compression::default());
        io::copy(input, &mut gz)?;
        gz.finish()
    } else {
        let mut sink = sink;
        io::copy(input, &mut sink)?;
        Ok(sink)
    }
}

/// Remembers a failed write, to tell it from a failed read.
struct Tracked<W> {
    inner: W,
    failed: Option<io::Error>,
}

impl<W: Write> Write for Tracked<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf).inspect_err(|e| {
            self.failed = Some(io::Error::new(e.kind(), e.to_string()));
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The reverse of [`seal_file`]. An age file is recognised by its header.
/// Nothing is created at `dst` unless the whole file decrypts.
pub fn open_file(
    src: &Path,
    dst: &Path,
    gzip: bool,
    passphrase: Option<&str>,
) -> Result<(), BackupError> {
    let mut input = BufReader::with_capacity(BUF, File::open(src)?);
    let encrypted = input.fill_buf()?.starts_with(AGE_MAGIC);

    // Check the header and the passphrase before creating anything.
    let reader: Box<dyn Read> = if encrypted {
        let passphrase = passphrase.ok_or(BackupError::Passphrase)?;
        let decryptor = age::Decryptor::new_buffered(input).map_err(map_decrypt)?;
        let mut identity = age::scrypt::Identity::new(SecretString::from(passphrase));
        identity.set_max_work_factor(WORK_FACTOR);
        let reader = decryptor
            .decrypt(std::iter::once(&identity as _))
            .map_err(map_decrypt)?;
        Box::new(BufReader::with_capacity(BUF, reader))
    } else {
        Box::new(input)
    };

    let part = Part::new(dst);
    let mut out = Tracked {
        inner: BufWriter::with_capacity(BUF, part.create()?),
        failed: None,
    };
    if let Err(err) = copy_out(reader, &mut out, gzip) {
        // A failed write is the disk's; a failed read is a damaged file.
        return Err(match out.failed.take() {
            Some(write) => write.into(),
            None => BackupError::Integrity(format!("the file is damaged: {err}")),
        });
    }
    out.flush()?;
    part.commit(dst)?;
    Ok(())
}

fn copy_out(reader: impl Read, out: &mut impl Write, gzip: bool) -> io::Result<()> {
    if gzip {
        io::copy(&mut GzDecoder::new(reader), out)?;
    } else {
        let mut reader = reader;
        io::copy(&mut reader, out)?;
    }
    Ok(())
}

fn map_decrypt(err: age::DecryptError) -> BackupError {
    match err {
        age::DecryptError::DecryptionFailed
        | age::DecryptError::KeyDecryptionFailed
        | age::DecryptError::NoMatchingKeys => BackupError::Passphrase,
        age::DecryptError::ExcessiveWork { .. } => BackupError::Io(format!(
            "encrypted with a stronger scrypt setting than this server accepts (max {WORK_FACTOR})"
        )),
        age::DecryptError::Io(e) => e.into(),
        other => BackupError::Io(format!("cannot read the encrypted file: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random_file(dir: &Path, name: &str, len: usize) -> std::path::PathBuf {
        let mut bytes = vec![0u8; len];
        getrandom::fill(&mut bytes).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn assert_nothing_left(dir: &Path, dst: &Path) {
        assert!(!dst.exists(), "dst must not exist");
        let parts: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".part"))
            .collect();
        assert!(parts.is_empty(), "left behind: {parts:?}");
    }

    #[test]
    fn corrupt_middle_is_integrity_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let src = random_file(dir.path(), "a", 300_000);
        let sealed = dir.path().join("a.age");
        let back = dir.path().join("a.back");
        seal_file(&src, &sealed, true, Some("correct horse battery")).unwrap();
        let mut bytes = std::fs::read(&sealed).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xff;
        std::fs::write(&sealed, bytes).unwrap();
        let err = open_file(&sealed, &back, true, Some("correct horse battery")).unwrap_err();
        assert_eq!(err.code(), "integrity");
        assert_nothing_left(dir.path(), &back);
    }

    #[test]
    fn too_strong_work_factor_is_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let sealed = dir.path().join("a.age");
        let back = dir.path().join("a.back");
        let mut recipient =
            age::scrypt::Recipient::new(SecretString::from("correct horse battery"));
        recipient.set_work_factor(16);
        let enc = age::Encryptor::with_recipients(std::iter::once(&recipient as _)).unwrap();
        let mut w = enc.wrap_output(File::create(&sealed).unwrap()).unwrap();
        w.write_all(b"hello").unwrap();
        w.finish().unwrap();
        let err = open_file(&sealed, &back, false, Some("correct horse battery")).unwrap_err();
        assert_eq!(err.code(), "io");
        assert!(err.to_string().contains("stronger scrypt setting"), "{err}");
        assert_nothing_left(dir.path(), &back);
    }

    #[test]
    fn seal_leaves_no_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let sealed = dir.path().join("a.gz");
        let err = seal_file(&dir.path().join("missing"), &sealed, true, None).unwrap_err();
        assert_eq!(err.code(), "io");
        assert_nothing_left(dir.path(), &sealed);
    }

    #[test]
    fn seal_open_roundtrip_plain_gzip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a");
        std::fs::write(&src, "featherpost ".repeat(25_000)).unwrap();
        let sealed = dir.path().join("a.gz");
        let back = dir.path().join("a.back");
        seal_file(&src, &sealed, true, None).unwrap();
        let raw = std::fs::read(&sealed).unwrap();
        assert_eq!(&raw[..2], &[0x1f, 0x8b], "gzip magic");
        assert!(raw.len() < 300_000);
        open_file(&sealed, &back, true, None).unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), std::fs::read(&back).unwrap());
    }

    #[test]
    fn seal_open_roundtrip_encrypted() {
        let dir = tempfile::tempdir().unwrap();
        let src = random_file(dir.path(), "a", 3 * 1024 * 1024);
        let sealed = dir.path().join("a.gz.age");
        let back = dir.path().join("a.back");
        seal_file(&src, &sealed, true, Some("correct horse battery")).unwrap();
        let raw = std::fs::read(&sealed).unwrap();
        assert!(raw.starts_with(AGE_MAGIC));
        open_file(&sealed, &back, true, Some("correct horse battery")).unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), std::fs::read(&back).unwrap());

        // Without gzip too (packs).
        let packed = dir.path().join("a.age");
        seal_file(&src, &packed, false, Some("correct horse battery")).unwrap();
        open_file(&packed, &back, false, Some("correct horse battery")).unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), std::fs::read(&back).unwrap());
    }

    #[test]
    fn wrong_passphrase_is_passphrase_error() {
        let dir = tempfile::tempdir().unwrap();
        let src = random_file(dir.path(), "a", 10_000);
        let sealed = dir.path().join("a.age");
        let back = dir.path().join("a.back");
        seal_file(&src, &sealed, true, Some("correct horse battery")).unwrap();
        let err = open_file(&sealed, &back, true, Some("wrong horse battery")).unwrap_err();
        assert_eq!(err.code(), "passphrase");
        assert!(!err.to_string().contains("horse"));
        assert_nothing_left(dir.path(), &back);
    }

    #[test]
    fn encrypted_without_passphrase_is_passphrase_error() {
        let dir = tempfile::tempdir().unwrap();
        let src = random_file(dir.path(), "a", 10_000);
        let sealed = dir.path().join("a.age");
        let back = dir.path().join("a.back");
        seal_file(&src, &sealed, true, Some("correct horse battery")).unwrap();
        let err = open_file(&sealed, &back, true, None).unwrap_err();
        assert_eq!(err.code(), "passphrase");
        assert_nothing_left(dir.path(), &back);
    }

    #[test]
    fn key_id_stable_and_short() {
        let id = key_id(Some("correct horse battery"));
        assert_eq!(id, key_id(Some("correct horse battery")));
        assert_eq!(id.len(), 16);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(id, key_id(Some("correct horse batterz")));
        assert_eq!(key_id(None), "plain");
    }

    #[test]
    fn sealed_hash_matches_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = random_file(dir.path(), "a", 200_000);
        for pass in [None, Some("correct horse battery")] {
            let sealed = dir.path().join("out");
            let got = seal_file(&src, &sealed, true, pass).unwrap();
            let (size, sha) = sha256_file(&sealed).unwrap();
            assert_eq!((got.size, got.sha256), (size, sha));
            assert_eq!(size, std::fs::metadata(&sealed).unwrap().len());
        }
    }

    #[test]
    fn error_codes_and_redaction() {
        let err = BackupError::remote("bad token s3cr3t-value here", &["s3cr3t-value"]);
        assert_eq!(err.code(), "remote");
        assert!(!err.to_string().contains("s3cr3t-value"));
        let full: BackupError = io::Error::from(io::ErrorKind::StorageFull).into();
        assert_eq!(full.code(), "disk_full");
    }
}
