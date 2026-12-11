//! S3-compatible destination: path-style URLs, SigV4 with the file's real
//! SHA-256, single `PUT`s (packs stay under every provider's limit).

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use percent_encoding::utf8_percent_encode;

use super::sigv4;
use super::{BackupError, Remote, RemoteEntry, retry_with};
use crate::config::S3Config;

/// The S3 client. Holds the secret key; it has no `Debug`.
pub struct S3 {
    agent: ureq::Agent,
    endpoint: url::Url,
    bucket: String,
    region: String,
    access: String,
    secret: Vec<u8>,
    prefix: String,
    /// The wait between retries ([`std::thread::sleep`]; instant in tests).
    sleep: fn(Duration),
}

/// SHA-256 of an empty body.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
/// Longest error or listing body read into memory.
const ERROR_BODY_MAX: u64 = 64 * 1024;
const LIST_BODY_MAX: u64 = 16 * 1024 * 1024;
const BUF: usize = 64 * 1024;

impl S3 {
    pub fn new(cfg: &S3Config) -> Self {
        // ring and webpki roots, as for the alert senders (no aws-lc).
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_connect(Some(Duration::from_secs(30)))
            // Idle limits per read or write; no overall limit on a big upload.
            .timeout_per_read(Some(Duration::from_secs(120)))
            .timeout_per_write(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            // A redirect (wrong region) is reported, not followed.
            .max_redirects(0)
            .user_agent(concat!("featherpost/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            agent,
            endpoint: cfg.endpoint.clone(),
            bucket: cfg.bucket.clone(),
            region: cfg.region.clone(),
            access: cfg.access_key.clone(),
            secret: cfg.secret_key.expose().to_vec(),
            prefix: cfg.prefix.clone(),
            sleep: std::thread::sleep,
        }
    }

    /// `<endpoint path>/<bucket>`, path-style.
    fn bucket_url(&self) -> url::Url {
        let mut url = self.endpoint.clone();
        let base = url.path().trim_end_matches('/').to_string();
        url.set_path(&format!("{base}/{}", encode(&self.bucket)));
        url.set_query(None);
        url
    }

    /// The URL of the object `name` (under the prefix); every path segment
    /// encoded once, as SigV4 for S3 signs it.
    fn object_url(&self, name: &str) -> url::Url {
        let mut url = self.bucket_url();
        let key: Vec<String> = format!("{}{name}", self.prefix)
            .split('/')
            .map(encode)
            .collect();
        let path = format!("{}/{}", url.path(), key.join("/"));
        url.set_path(&path);
        url
    }

    /// Sign `headers` for the request; returns the signature (to redact).
    fn sign(
        &self,
        method: &str,
        url: &url::Url,
        headers: &mut Vec<(String, String)>,
        payload_sha256: &str,
    ) -> String {
        headers.push(("x-amz-content-sha256".into(), payload_sha256.into()));
        let creds = sigv4::Credentials {
            access: &self.access,
            secret: &self.secret,
            region: &self.region,
            service: "s3",
        };
        sigv4::sign(
            method,
            url,
            headers,
            payload_sha256,
            &creds,
            jiff::Timestamp::now(),
        )
        .signature
    }

    /// The body of a 2xx answer, or the error the status maps to.
    fn check(
        &self,
        status: u16,
        mut body: ureq::Body,
        signature: &str,
    ) -> Result<ureq::Body, BackupError> {
        if (200..300).contains(&status) {
            return Ok(body);
        }
        if status == 429 || status >= 500 {
            tracing::warn!(status, "S3 is busy or failing");
            return Err(BackupError::Network);
        }
        if status == 403 {
            return Err(BackupError::S3Denied);
        }
        let text = body
            .with_config()
            .limit(ERROR_BODY_MAX)
            .lossy_utf8(true)
            .read_to_string()
            .unwrap_or_default();
        let code = tag(&text, "Code").map(unescape).unwrap_or_default();
        if status == 404 && code == "NoSuchBucket" {
            return Err(BackupError::S3NotFound);
        }
        let message = tag(&text, "Message").map(unescape).unwrap_or_default();
        let secret = String::from_utf8_lossy(&self.secret);
        Err(BackupError::remote(
            &format!("S3 {status} {code}: {message}"),
            &[&secret, signature],
        ))
    }

    fn get_once(&self, url: &url::Url, to: &Path) -> Result<(), BackupError> {
        let mut headers = Vec::new();
        let signature = self.sign("GET", url, &mut headers, EMPTY_SHA256);
        let response = with_headers(self.agent.get(url.as_str()), &headers)
            .call()
            .map_err(transport)?;
        let status = response.status().as_u16();
        let body = match self.check(status, response.into_body(), &signature) {
            // The bucket is there (else `S3NotFound`), the object is not.
            Err(BackupError::Remote(_)) if status == 404 => return Err(BackupError::PackMissing),
            other => other?,
        };
        let mut reader = body.into_reader();
        let mut out = File::create(to)?;
        let mut buf = vec![0u8; BUF];
        loop {
            let n = reader.read(&mut buf).map_err(|err| {
                tracing::warn!(error = %err, "S3 download broke off");
                BackupError::Network
            })?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
        }
        out.sync_all()?;
        Ok(())
    }

    /// One `ListObjectsV2` page: entries (names without the prefix) and
    /// the continuation token when there is more.
    fn list_page(
        &self,
        prefix: &str,
        token: Option<&str>,
    ) -> Result<(Vec<RemoteEntry>, Option<String>), BackupError> {
        let mut query = format!(
            "list-type=2&prefix={}",
            encode(&format!("{}{prefix}", self.prefix))
        );
        if let Some(token) = token {
            query.push_str(&format!("&continuation-token={}", encode(token)));
        }
        let mut url = self.bucket_url();
        url.set_query(Some(&query));
        let mut headers = Vec::new();
        let signature = self.sign("GET", &url, &mut headers, EMPTY_SHA256);
        let response = with_headers(self.agent.get(url.as_str()), &headers)
            .call()
            .map_err(transport)?;
        let status = response.status().as_u16();
        let xml = self
            .check(status, response.into_body(), &signature)?
            .with_config()
            .limit(LIST_BODY_MAX)
            .read_to_string()
            .map_err(transport)?;

        let mut entries = Vec::new();
        for block in blocks(&xml, "Contents") {
            let key = tag(block, "Key").map(unescape).unwrap_or_default();
            let Some(name) = key.strip_prefix(&self.prefix) else {
                continue;
            };
            let size = tag(block, "Size")
                .and_then(|s| s.trim().parse().ok())
                .ok_or_else(|| {
                    BackupError::Remote(format!("S3 listing has no valid size for {name}"))
                })?;
            entries.push(RemoteEntry {
                name: name.to_string(),
                size,
                id: None,
            });
        }
        let next = if tag(&xml, "IsTruncated").map(str::trim) == Some("true") {
            match tag(&xml, "NextContinuationToken") {
                Some(token) => Some(unescape(token)),
                None => {
                    return Err(BackupError::Remote(
                        "S3 listing is truncated without a continuation token".into(),
                    ));
                }
            }
        } else {
            None
        };
        Ok((entries, next))
    }
}

impl Remote for S3 {
    fn kind(&self) -> &'static str {
        "s3"
    }

    fn put(
        &self,
        name: &str,
        file: &Path,
        size: u64,
        sha256: &str,
    ) -> Result<Option<String>, BackupError> {
        let url = self.object_url(name);
        retry_with(&self.sleep, || {
            let body = File::open(file)?;
            if body.metadata()?.len() != size {
                return Err(BackupError::Integrity(format!(
                    "{name} changed size before upload"
                )));
            }
            let mut headers = Vec::new();
            let signature = self.sign("PUT", &url, &mut headers, sha256);
            // `File` sends its length as Content-Length.
            let response = with_headers(self.agent.put(url.as_str()), &headers)
                .send(body)
                .map_err(transport)?;
            let status = response.status().as_u16();
            self.check(status, response.into_body(), &signature)?;
            Ok(None)
        })
    }

    fn get(&self, name: &str, _id: Option<&str>, to: &Path) -> Result<(), BackupError> {
        let url = self.object_url(name);
        retry_with(&self.sleep, || {
            let result = self.get_once(&url, to);
            if result.is_err() {
                let _ = std::fs::remove_file(to);
            }
            result
        })
    }

    fn list(&self, prefix: &str) -> Result<Vec<RemoteEntry>, BackupError> {
        let mut all = Vec::new();
        let mut token: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            let (entries, next) =
                retry_with(&self.sleep, || self.list_page(prefix, token.as_deref()))?;
            all.extend(entries);
            match next {
                Some(next) if !seen.insert(next.clone()) => {
                    return Err(BackupError::Remote(
                        "S3 listing repeated a continuation token".into(),
                    ));
                }
                Some(next) => token = Some(next),
                None => return Ok(all),
            }
        }
    }

    fn delete(&self, name: &str, _id: Option<&str>) -> Result<(), BackupError> {
        let url = self.object_url(name);
        retry_with(&self.sleep, || {
            let mut headers = Vec::new();
            let signature = self.sign("DELETE", &url, &mut headers, EMPTY_SHA256);
            let response = with_headers(self.agent.delete(url.as_str()), &headers)
                .call()
                .map_err(transport)?;
            let status = response.status().as_u16();
            match self.check(status, response.into_body(), &signature) {
                // Already gone (S3 itself answers 204 for a missing key).
                Err(BackupError::Remote(_)) if status == 404 => Ok(()),
                other => other.map(|_| ()),
            }
        })
    }
}

fn with_headers<B>(
    mut request: ureq::RequestBuilder<B>,
    headers: &[(String, String)],
) -> ureq::RequestBuilder<B> {
    for (name, value) in headers {
        request = request.header(name, value);
    }
    request
}

/// A ureq failure: `network` (retried) for connection, timeout and broken
/// streams; `remote` (not retried) for the rest, such as an oversized or
/// non-UTF-8 body.
fn transport(err: ureq::Error) -> BackupError {
    let network = match &err {
        ureq::Error::Io(io) => io.kind() != std::io::ErrorKind::InvalidData,
        ureq::Error::Timeout(_)
        | ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::Protocol(_)
        | ureq::Error::BodyStalled => true,
        _ => false,
    };
    tracing::warn!(error = %err, network, "S3 request failed");
    if network {
        BackupError::Network
    } else {
        BackupError::Remote(format!("S3 client error: {err}"))
    }
}

fn encode(raw: &str) -> String {
    utf8_percent_encode(raw, sigv4::UNRESERVED).to_string()
}

/// The text of the first `<name>…</name>` in `xml`, still escaped.
fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    blocks(xml, name).next()
}

/// The text of every `<name>…</name>` in `xml`, in order.
fn blocks<'a>(xml: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let mut rest = xml;
    std::iter::from_fn(move || {
        let start = rest.find(&open)? + open.len();
        let len = rest[start..].find(&close)?;
        let text = &rest[start..start + len];
        rest = &rest[start + len + close.len()..];
        Some(text)
    })
}

/// XML text with the five named entities and numeric references decoded.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';') else { break };
        let entity = &rest[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .map(|hex| u32::from_str_radix(hex, 16))
                .or_else(|| entity.strip_prefix('#').map(str::parse))
                .and_then(Result::ok)
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::config::Secret;

    const SECRET: &str = "SECRETKEYxyz/abc";

    /// One request as the stub server read it: the head (request line and
    /// headers, lowercased names) and the body.
    #[derive(Debug, Clone)]
    struct Recorded {
        line: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Recorded {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        }
    }

    /// A server on 127.0.0.1 that answers each connection with the next
    /// canned `(status, body)` and records what it got.
    fn stub(responses: Vec<(u16, String)>) -> (url::Url, Arc<Mutex<Vec<Recorded>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        std::thread::spawn(move || {
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut headers = Vec::new();
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    let h = h.trim_end();
                    if h.is_empty() {
                        break;
                    }
                    let (n, v) = h.split_once(':').unwrap();
                    headers.push((n.trim().to_ascii_lowercase(), v.trim().to_string()));
                }
                let len: usize = headers
                    .iter()
                    .find(|(n, _)| n == "content-length")
                    .map_or(0, |(_, v)| v.parse().unwrap());
                let mut req_body = vec![0u8; len];
                reader.read_exact(&mut req_body).unwrap();
                record.lock().unwrap().push(Recorded {
                    line: line.trim_end().to_string(),
                    headers,
                    body: req_body,
                });
                let answer = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        let url = url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        (url, seen)
    }

    fn client(endpoint: url::Url) -> S3 {
        let mut s3 = S3::new(&S3Config {
            endpoint,
            bucket: "bkt".into(),
            region: "us-east-1".into(),
            access_key: "AKID".into(),
            secret_key: Secret::new(SECRET),
            prefix: "fp/".into(),
        });
        s3.sleep = |_| {};
        s3
    }

    fn error_xml(code: &str, message: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{code}</Code><Message>{message}</Message><RequestId>1</RequestId></Error>"
        )
    }

    #[test]
    fn s3_put_request_shape() {
        let (endpoint, seen) = stub(vec![(200, String::new())]);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pack");
        std::fs::write(&file, b"pack bytes, really").unwrap();
        let (size, sha) = crate::services::backup::crypt::sha256_file(&file).unwrap();

        let id = client(endpoint.clone())
            .put("packs/a b.tar", &file, size, &sha)
            .unwrap();
        assert_eq!(id, None);

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let req = &seen[0];
        assert_eq!(req.line, "PUT /bkt/fp/packs/a%20b.tar HTTP/1.1");
        assert_eq!(req.header("x-amz-content-sha256"), Some(sha.as_str()));
        assert_eq!(
            req.header("content-length"),
            Some(size.to_string().as_str())
        );
        assert_eq!(req.body, b"pack bytes, really");
        let port = endpoint.port().unwrap();
        assert_eq!(
            req.header("host"),
            Some(format!("127.0.0.1:{port}").as_str())
        );

        // The signature is the one SigV4 gives for what was sent.
        let auth = req.header("authorization").unwrap();
        assert!(
            auth.starts_with("AWS4-HMAC-SHA256 Credential=AKID/"),
            "{auth}"
        );
        assert!(
            auth.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date,"),
            "{auth}"
        );
        let amz_date = req.header("x-amz-date").unwrap();
        let d = amz_date;
        let now: jiff::Timestamp = format!(
            "{}-{}-{}T{}:{}:{}Z",
            &d[..4],
            &d[4..6],
            &d[6..8],
            &d[9..11],
            &d[11..13],
            &d[13..15]
        )
        .parse()
        .unwrap();
        let url = endpoint.join("/bkt/fp/packs/a%20b.tar").unwrap();
        let mut headers = vec![
            ("x-amz-content-sha256".to_string(), sha.clone()),
            ("host".to_string(), format!("127.0.0.1:{port}")),
        ];
        let creds = sigv4::Credentials {
            access: "AKID",
            secret: SECRET.as_bytes(),
            region: "us-east-1",
            service: "s3",
        };
        let signed = sigv4::sign("PUT", &url, &mut headers, &sha, &creds, now);
        assert_eq!(auth, signed.authorization);
    }

    #[test]
    fn s3_list_pages() {
        let page1 = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult><Name>bkt</Name><Prefix>fp/packs/</Prefix><KeyCount>2</KeyCount><IsTruncated>true</IsTruncated><NextContinuationToken>tok/1+=</NextContinuationToken>\
            <Contents><Key>fp/packs/a.tar</Key><LastModified>2026-12-12T00:00:00.000Z</LastModified><Size>10</Size><StorageClass>STANDARD</StorageClass></Contents>\
            <Contents><Key>fp/packs/b.tar</Key><Size>20</Size></Contents></ListBucketResult>";
        let page2 = "<ListBucketResult><IsTruncated>false</IsTruncated>\
            <Contents><Key>fp/packs/c&amp;d.tar</Key><Size>30</Size></Contents></ListBucketResult>";
        let (endpoint, seen) = stub(vec![(200, page1.into()), (200, page2.into())]);

        let entries = client(endpoint).list("packs/").unwrap();
        let names: Vec<(&str, u64)> = entries.iter().map(|e| (e.name.as_str(), e.size)).collect();
        assert_eq!(
            names,
            vec![
                ("packs/a.tar", 10),
                ("packs/b.tar", 20),
                ("packs/c&d.tar", 30)
            ]
        );
        assert!(entries.iter().all(|e| e.id.is_none()));

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].line.starts_with("GET /bkt?"), "{}", seen[0].line);
        assert!(seen[0].line.contains("list-type=2"), "{}", seen[0].line);
        assert!(
            seen[0].line.contains("prefix=fp%2Fpacks%2F"),
            "{}",
            seen[0].line
        );
        assert!(!seen[0].line.contains("continuation-token"));
        assert!(
            seen[1].line.contains("continuation-token=tok%2F1%2B%3D"),
            "{}",
            seen[1].line
        );
    }

    #[test]
    fn s3_errors_map() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, b"x").unwrap();

        // 403: denied, not retried.
        let (endpoint, seen) = stub(vec![(403, error_xml("AccessDenied", "Access Denied"))]);
        let err = client(endpoint).put("a", &file, 1, "00").unwrap_err();
        assert_eq!(err.code(), "s3_denied");
        assert_eq!(seen.lock().unwrap().len(), 1);

        // 404 NoSuchBucket: the bucket is missing.
        let (endpoint, _) = stub(vec![(
            404,
            error_xml("NoSuchBucket", "The specified bucket does not exist"),
        )]);
        let err = client(endpoint).list("").unwrap_err();
        assert_eq!(err.code(), "s3_not_found");

        // 503: retried three times, then a network error.
        let busy = error_xml("SlowDown", "Please reduce your request rate.");
        let (endpoint, seen) = stub(vec![(503, busy.clone()); 4]);
        let err = client(endpoint)
            .get("a", None, &dir.path().join("out"))
            .unwrap_err();
        assert_eq!(err.code(), "network");
        assert_eq!(seen.lock().unwrap().len(), 4);

        // 503 then success: the retry wins.
        let (endpoint, seen) = stub(vec![(503, busy), (200, "body".into())]);
        let out = dir.path().join("out");
        client(endpoint).get("a", None, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"body");
        assert_eq!(seen.lock().unwrap().len(), 2);

        // Anything else: `remote`, with the code and message, secrets removed.
        let (endpoint, _) = stub(vec![(
            400,
            error_xml("InvalidArgument", &format!("bad key {SECRET} &amp; more")),
        )]);
        let err = client(endpoint).put("a", &file, 1, "00").unwrap_err();
        assert_eq!(err.code(), "remote");
        let text = err.to_string();
        assert!(text.contains("InvalidArgument"), "{text}");
        assert!(text.contains("bad key *** & more"), "{text}");
        assert!(!text.contains(SECRET), "{text}");

        // Nothing could connect: network.
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let endpoint = url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        assert_eq!(client(endpoint).list("").unwrap_err().code(), "network");
    }

    #[test]
    fn s3_delete_404_is_ok() {
        let (endpoint, seen) = stub(vec![
            (404, error_xml("NoSuchKey", "gone")),
            (204, String::new()),
        ]);
        let s3 = client(endpoint);
        s3.delete("snapshots/x.db.gz", None).unwrap();
        s3.delete("snapshots/x.db.gz", None).unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].line, "DELETE /bkt/fp/snapshots/x.db.gz HTTP/1.1");

        let (endpoint, _) = stub(vec![(404, error_xml("NoSuchBucket", "no bucket"))]);
        let err = client(endpoint).delete("x", None).unwrap_err();
        assert_eq!(err.code(), "s3_not_found");
    }

    #[test]
    fn s3_get_missing_is_pack_missing() {
        let (endpoint, seen) = stub(vec![(404, error_xml("NoSuchKey", "gone"))]);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let err = client(endpoint).get("packs/p.tar", None, &out).unwrap_err();
        assert_eq!(err.code(), "pack_missing");
        assert_eq!(seen.lock().unwrap().len(), 1, "not retried");
        assert!(!out.exists());
    }

    #[test]
    fn s3_list_rejects_bad_size_and_repeated_token() {
        let bad = "<ListBucketResult><IsTruncated>false</IsTruncated>\
            <Contents><Key>fp/a</Key><Size>ten</Size></Contents></ListBucketResult>";
        let (endpoint, _) = stub(vec![(200, bad.into())]);
        assert_eq!(client(endpoint).list("").unwrap_err().code(), "remote");

        let page = "<ListBucketResult><IsTruncated>true</IsTruncated>\
            <NextContinuationToken>same</NextContinuationToken>\
            <Contents><Key>fp/a</Key><Size>1</Size></Contents></ListBucketResult>";
        let (endpoint, seen) = stub(vec![(200, page.into()), (200, page.into())]);
        assert_eq!(client(endpoint).list("").unwrap_err().code(), "remote");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn s3_non_utf8_listing_is_remote_not_retried() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(Mutex::new(0));
        let counter = count.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                *counter.lock().unwrap() += 1;
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap() > 2 {
                    line.clear();
                }
                let body = b"<ListBucketResult>\xff\xfe</ListBucketResult>";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        let endpoint = url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        assert_eq!(client(endpoint).list("").unwrap_err().code(), "remote");
        assert_eq!(*count.lock().unwrap(), 1);
    }

    #[test]
    fn s3_get_streams_to_file() {
        let (endpoint, seen) = stub(vec![(200, "snapshot bytes".into())]);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("snap");
        client(endpoint)
            .get("snapshots/s.db.gz", None, &out)
            .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"snapshot bytes");
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].line, "GET /bkt/fp/snapshots/s.db.gz HTTP/1.1");
        assert_eq!(
            seen[0].header("x-amz-content-sha256"),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
    }
}
