//! AWS Signature Version 4 for the S3 client: header signing only (no
//! presigned URLs, no chunked payloads).

use hmac::{Hmac, KeyInit, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use sha2::{Digest, Sha256};

use crate::services::backup::crypt::hex;

type HmacSha256 = Hmac<Sha256>;

/// Characters SigV4 percent-encodes: everything but `A-Z a-z 0-9 - _ . ~`.
pub const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Who signs, and for which region and service (`s3` in production).
pub struct Credentials<'a> {
    pub access: &'a str,
    pub secret: &'a [u8],
    pub region: &'a str,
    pub service: &'a str,
}

/// The intermediate texts of one signature; tests compare them with the
/// AWS test suite. The caller only needs `signature` (to redact it).
pub struct Signed {
    pub canonical_request: String,
    pub string_to_sign: String,
    pub authorization: String,
    pub signature: String,
}

/// Sign a request: sets `x-amz-date` (and `host` when missing) in
/// `headers`, signs every header in it, then appends `authorization`.
///
/// The URL path must already be URI-encoded (it is used as is, the S3 way);
/// the query is re-encoded and sorted.
pub fn sign(
    method: &str,
    url: &url::Url,
    headers: &mut Vec<(String, String)>,
    payload_sha256: &str,
    creds: &Credentials<'_>,
    now: jiff::Timestamp,
) -> Signed {
    let amz_date = now.strftime("%Y%m%dT%H%M%SZ").to_string();
    let day = &amz_date[..8];
    headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("x-amz-date") && !name.eq_ignore_ascii_case("authorization")
    });
    headers.push(("x-amz-date".to_string(), amz_date.clone()));
    if !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("host")) {
        headers.push(("host".to_string(), host(url)));
    }

    let mut canonical: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), trim_value(value)))
        .collect();
    canonical.sort();
    let signed_headers = canonical
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let header_lines: String = canonical
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect();
    let path = if url.path().is_empty() {
        "/"
    } else {
        url.path()
    };
    let canonical_request = format!(
        "{method}\n{path}\n{}\n{header_lines}\n{signed_headers}\n{payload_sha256}",
        canonical_query(url.query().unwrap_or("")),
    );

    let scope = format!("{day}/{}/{}/aws4_request", creds.region, creds.service);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical_request.as_bytes()))
    );

    let mut key = b"AWS4".to_vec();
    key.extend_from_slice(creds.secret);
    let key = hmac(&key, day.as_bytes());
    let key = hmac(&key, creds.region.as_bytes());
    let key = hmac(&key, creds.service.as_bytes());
    let key = hmac(&key, b"aws4_request");
    let signature = hex(&hmac(&key, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        creds.access
    );
    headers.push(("authorization".to_string(), authorization.clone()));
    Signed {
        canonical_request,
        string_to_sign,
        authorization,
        signature,
    }
}

/// `host[:port]`, the port only when it is not the scheme's default (as
/// the HTTP client sends it).
fn host(url: &url::Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

/// Trimmed, with inner runs of spaces collapsed to one.
fn trim_value(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Every `key=value` pair decoded, re-encoded strictly, sorted.
fn canonical_query(query: &str) -> String {
    let mut pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (encode(key), encode(value))
        })
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn encode(raw: &str) -> String {
    let decoded = percent_decode_str(raw).decode_utf8_lossy();
    utf8_percent_encode(&decoded, UNRESERVED).to_string()
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes keys of any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    /// One case of the AWS SigV4 test suite (or the S3 documentation).
    struct Vector {
        name: &'static str,
        method: &'static str,
        url: &'static str,
        headers: &'static [(&'static str, &'static str)],
        access: &'static str,
        secret: &'static str,
        service: &'static str,
        now: &'static str,
        canonical_request: &'static str,
        /// `None` where only the canonical request is checked.
        string_to_sign: Option<&'static str>,
        authorization: Option<&'static str>,
    }

    const SUITE_ACCESS: &str = "AKIDEXAMPLE";
    const SUITE_SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    const SUITE_NOW: &str = "2015-08-30T12:36:00Z";

    const VECTORS: &[Vector] = &[
        Vector {
            name: "get-vanilla",
            method: "GET",
            url: "https://example.amazonaws.com/",
            headers: &[
                ("Host", "example.amazonaws.com"),
                ("X-Amz-Date", "20150830T123600Z"),
            ],
            access: SUITE_ACCESS,
            secret: SUITE_SECRET,
            service: "service",
            now: SUITE_NOW,
            canonical_request: "GET\n/\n\nhost:example.amazonaws.com\nx-amz-date:20150830T123600Z\n\nhost;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            string_to_sign: Some(
                "AWS4-HMAC-SHA256\n20150830T123600Z\n20150830/us-east-1/service/aws4_request\nbb579772317eb040ac9ed261061d46c1f17a8133879d6129b6e1c25292927e63",
            ),
            authorization: Some(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31",
            ),
        },
        Vector {
            name: "get-vanilla-query-order-key-case",
            method: "GET",
            url: "https://example.amazonaws.com/?Param2=value2&Param1=value1",
            headers: &[
                ("Host", "example.amazonaws.com"),
                ("X-Amz-Date", "20150830T123600Z"),
            ],
            access: SUITE_ACCESS,
            secret: SUITE_SECRET,
            service: "service",
            now: SUITE_NOW,
            canonical_request: "GET\n/\nParam1=value1&Param2=value2\nhost:example.amazonaws.com\nx-amz-date:20150830T123600Z\n\nhost;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            string_to_sign: Some(
                "AWS4-HMAC-SHA256\n20150830T123600Z\n20150830/us-east-1/service/aws4_request\n816cd5b414d056048ba4f7c5386d6e0533120fb1fcfa93762cf0fc39e2cf19e0",
            ),
            authorization: Some(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500",
            ),
        },
        Vector {
            name: "post-header-key-sort",
            method: "POST",
            url: "https://example.amazonaws.com/",
            headers: &[
                ("Host", "example.amazonaws.com"),
                ("My-Header1", "value1"),
                ("X-Amz-Date", "20150830T123600Z"),
            ],
            access: SUITE_ACCESS,
            secret: SUITE_SECRET,
            service: "service",
            now: SUITE_NOW,
            canonical_request: "POST\n/\n\nhost:example.amazonaws.com\nmy-header1:value1\nx-amz-date:20150830T123600Z\n\nhost;my-header1;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            string_to_sign: Some(
                "AWS4-HMAC-SHA256
20150830T123600Z
20150830/us-east-1/service/aws4_request
9368318c2967cf6de74404b30c65a91e8f6253e0a8659d6d5319f1a812f87d65",
            ),
            authorization: Some(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;my-header1;x-amz-date, Signature=c5410059b04c1ee005303aed430f6e6645f61f4dc9e1461ec8f8916fdf18852c",
            ),
        },
        // S3 documentation, "Example: GET Object".
        Vector {
            name: "s3-get-object",
            method: "GET",
            url: "https://examplebucket.s3.amazonaws.com/test.txt",
            headers: &[
                ("Host", "examplebucket.s3.amazonaws.com"),
                ("Range", "bytes=0-9"),
                ("x-amz-content-sha256", EMPTY_SHA),
            ],
            access: "AKIAIOSFODNN7EXAMPLE",
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            service: "s3",
            now: "2013-05-24T00:00:00Z",
            canonical_request: "GET\n/test.txt\n\nhost:examplebucket.s3.amazonaws.com\nrange:bytes=0-9\nx-amz-content-sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\nx-amz-date:20130524T000000Z\n\nhost;range;x-amz-content-sha256;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            string_to_sign: Some(
                "AWS4-HMAC-SHA256\n20130524T000000Z\n20130524/us-east-1/s3/aws4_request\n7344ae5b7ee6c3e7e6b0fe0640412a37625d1fbfff95c48bbb2dc43964946972",
            ),
            authorization: Some(
                "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41",
            ),
        },
    ];

    #[test]
    fn sigv4_matches_aws_vectors() {
        for v in VECTORS {
            let url = url::Url::parse(v.url).unwrap();
            let mut headers: Vec<(String, String)> = v
                .headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect();
            let creds = Credentials {
                access: v.access,
                secret: v.secret.as_bytes(),
                region: "us-east-1",
                service: v.service,
            };
            let signed = sign(
                v.method,
                &url,
                &mut headers,
                EMPTY_SHA,
                &creds,
                v.now.parse().unwrap(),
            );
            assert_eq!(signed.canonical_request, v.canonical_request, "{}", v.name);
            if let Some(sts) = v.string_to_sign {
                assert_eq!(signed.string_to_sign, sts, "{}", v.name);
            }
            if let Some(auth) = v.authorization {
                assert_eq!(signed.authorization, auth, "{}", v.name);
            }
            assert!(
                headers
                    .iter()
                    .any(|(n, val)| n == "authorization" && *val == signed.authorization),
                "{}",
                v.name
            );
        }
    }

    #[test]
    fn host_header_added_with_port_and_query_encoded() {
        let url = url::Url::parse("http://127.0.0.1:9000/b/k?prefix=a%2Fb&list-type=2").unwrap();
        let mut headers = Vec::new();
        let creds = Credentials {
            access: "A",
            secret: b"S",
            region: "auto",
            service: "s3",
        };
        let signed = sign(
            "GET",
            &url,
            &mut headers,
            EMPTY_SHA,
            &creds,
            SUITE_NOW.parse().unwrap(),
        );
        assert!(
            signed
                .canonical_request
                .starts_with("GET\n/b/k\nlist-type=2&prefix=a%2Fb\nhost:127.0.0.1:9000\n")
        );
    }
}
