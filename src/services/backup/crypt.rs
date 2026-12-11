//! Streaming gzip and age (scrypt passphrase) for backup files. Everything
//! runs on the caller's thread with 64 KiB buffers; callers use
//! `spawn_blocking`.

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;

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

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// What was written: its size and SHA-256 (lowercase hex).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub size: u64,
    pub sha256: String,
}

/// Counts and hashes what passes through.
struct HashWriter<W> {
    inner: W,
    hash: Sha256,
    size: u64,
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

/// `src` → gzip (if `gzip`) → age (if a passphrase) → `dst`. The returned
/// size and hash are those of `dst`.
pub fn seal_file(
    src: &Path,
    dst: &Path,
    gzip: bool,
    passphrase: Option<&str>,
) -> Result<Sealed, BackupError> {
    let mut input = BufReader::with_capacity(BUF, File::open(src)?);
    let out = HashWriter {
        inner: BufWriter::with_capacity(BUF, File::create(dst)?),
        hash: Sha256::new(),
        size: 0,
    };

    // Each stage is finished in order: gzip trailer, age final chunk, flush.
    let mut out = match passphrase {
        Some(passphrase) => {
            let mut recipient = age::scrypt::Recipient::new(SecretString::from(passphrase));
            recipient.set_work_factor(WORK_FACTOR);
            let encryptor = age::Encryptor::with_recipients(std::iter::once(&recipient as _))
                .map_err(|_| BackupError::Passphrase)?;
            let sink = encryptor.wrap_output(out)?;
            finish_age(copy_through(&mut input, sink, gzip)?)?
        }
        None => copy_through(&mut input, out, gzip)?,
    };
    out.flush()?;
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

fn finish_age<W: Write>(sink: age::stream::StreamWriter<W>) -> io::Result<W> {
    sink.finish()
}

/// The reverse of [`seal_file`]. An age file is recognised by its header.
pub fn open_file(
    src: &Path,
    dst: &Path,
    gzip: bool,
    passphrase: Option<&str>,
) -> Result<(), BackupError> {
    let mut input = BufReader::with_capacity(BUF, File::open(src)?);
    let encrypted = input.fill_buf()?.starts_with(AGE_MAGIC);
    let mut out = BufWriter::with_capacity(BUF, File::create(dst)?);

    if encrypted {
        let passphrase = passphrase.ok_or(BackupError::Passphrase)?;
        let decryptor = age::Decryptor::new_buffered(input).map_err(map_decrypt)?;
        let mut identity = age::scrypt::Identity::new(SecretString::from(passphrase));
        identity.set_max_work_factor(WORK_FACTOR);
        let reader = decryptor
            .decrypt(std::iter::once(&identity as _))
            .map_err(map_decrypt)?;
        copy_out(BufReader::with_capacity(BUF, reader), &mut out, gzip)?;
    } else {
        copy_out(input, &mut out, gzip)?;
    }
    out.flush()?;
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
