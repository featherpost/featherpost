//! `featherpost healthcheck`: a tiny HTTP client for container health checks.
//!
//! The runtime image is distroless (no shell, no curl), so the binary checks
//! itself by calling `GET /healthz` on the local listener.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use anyhow::{Context, bail};

pub fn run(bind_addr: SocketAddr) -> anyhow::Result<()> {
    let target = if bind_addr.ip().is_unspecified() {
        SocketAddr::new(
            if bind_addr.is_ipv4() {
                [127, 0, 0, 1].into()
            } else {
                std::net::Ipv6Addr::LOCALHOST.into()
            },
            bind_addr.port(),
        )
    } else {
        bind_addr
    };

    let timeout = Duration::from_secs(3);
    let mut stream = TcpStream::connect_timeout(&target, timeout)
        .with_context(|| format!("cannot connect to {target}"))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;

    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    let status_line = response.lines().next().unwrap_or_default();
    if status_line.split_whitespace().nth(1) == Some("200") {
        Ok(())
    } else {
        bail!("unhealthy: {status_line}")
    }
}
