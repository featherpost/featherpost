//! A canned HTTP server on 127.0.0.1 for the destination clients' tests.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// One request as the stub server read it: the request line, the headers
/// (lowercased names) and the body.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub line: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// One canned answer.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Reply {
    pub fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

/// A server that answers each connection with the next canned
/// `(status, body)` and records what it got.
pub fn stub(responses: Vec<(u16, String)>) -> (url::Url, Arc<Mutex<Vec<Recorded>>>) {
    stub_replies(
        responses
            .into_iter()
            .map(|(status, body)| Reply::new(status, body))
            .collect(),
    )
}

/// [`stub`] with answers that carry headers.
pub fn stub_replies(responses: Vec<Reply>) -> (url::Url, Arc<Mutex<Vec<Recorded>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    std::thread::spawn(move || {
        for reply in responses {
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
            let mut answer = format!("HTTP/1.1 {} X\r\n", reply.status);
            for (name, value) in &reply.headers {
                answer.push_str(&format!("{name}: {value}\r\n"));
            }
            answer.push_str(&format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.body.len(),
                reply.body
            ));
            // The client may have gone; a stub server does not care.
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    let url = url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    (url, seen)
}
