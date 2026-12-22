//! The client's IP address, as seen through the reverse proxy.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::http::HeaderMap;

use crate::config::DeployMode;

/// The address to rate-limit by.
///
/// When the TCP peer is a loopback or private address (the reverse proxy in
/// the Docker network), the last `X-Forwarded-For` entry is used: Caddy
/// appends the real client address last. Otherwise the peer is used.
pub fn client_ip(mode: DeployMode, peer: Option<SocketAddr>, headers: &HeaderMap) -> IpAddr {
    let Some(peer) = peer.map(|p| p.ip()) else {
        return IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    };
    // `local` has no proxy of ours in front: anyone who reaches the port
    // could write the header and get a fresh address on every request.
    if mode == DeployMode::Local || !is_internal(peer) {
        return peer;
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .rev()
        .find_map(|part| part.trim().parse::<IpAddr>().ok())
        .unwrap_or(peer)
}

fn is_internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xff(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", value.parse().unwrap());
        h
    }

    fn peer(ip: &str) -> Option<SocketAddr> {
        Some(SocketAddr::new(ip.parse().unwrap(), 5000))
    }

    #[test]
    fn trusted_proxy_uses_last_forwarded_address() {
        assert_eq!(
            client_ip(
                DeployMode::Single,
                peer("127.0.0.1"),
                &xff("203.0.113.9, 10.0.0.2")
            ),
            "10.0.0.2".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            client_ip(DeployMode::Single, peer("172.18.0.5"), &xff("198.51.100.7")),
            "198.51.100.7".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            client_ip(DeployMode::Single, peer("::1"), &xff("2001:db8::1")),
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn public_peer_ignores_header() {
        assert_eq!(
            client_ip(DeployMode::Single, peer("198.51.100.1"), &xff("1.2.3.4")),
            "198.51.100.1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn garbage_header_falls_back_to_peer() {
        assert_eq!(
            client_ip(DeployMode::Single, peer("10.0.0.3"), &xff("nonsense")),
            "10.0.0.3".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn no_peer_is_unspecified() {
        assert_eq!(
            client_ip(DeployMode::Single, None, &xff("1.2.3.4")),
            "0.0.0.0".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn local_mode_ignores_the_header() {
        for from in ["127.0.0.1", "172.18.0.1", "::1"] {
            assert_eq!(
                client_ip(DeployMode::Local, peer(from), &xff("203.0.113.9")),
                from.parse::<IpAddr>().unwrap(),
                "{from}"
            );
        }
        assert_eq!(
            client_ip(DeployMode::Split, peer("172.18.0.5"), &xff("198.51.100.7")),
            "198.51.100.7".parse::<IpAddr>().unwrap()
        );
    }
}
