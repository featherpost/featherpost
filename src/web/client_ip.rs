//! The client's IP address, as seen through the reverse proxy.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::http::HeaderMap;

use crate::config::{DeployMode, TrustedProxies};

/// The address to rate-limit by.
///
/// When `trusted` trusts the TCP peer (by default a loopback or private
/// address: the reverse proxy in the Docker network; `TRUSTED_PROXIES` names
/// it), the last `X-Forwarded-For` entry is used: the proxy sets the real
/// client address last. Otherwise the peer is used.
pub fn client_ip(
    mode: DeployMode,
    trusted: &TrustedProxies,
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
) -> IpAddr {
    let Some(peer) = peer.map(|p| p.ip()) else {
        return IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    };
    // `local` has no proxy of ours in front: anyone who reaches the port
    // could write the header and get a fresh address on every request.
    if mode == DeployMode::Local || !trusted.trusts(peer) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn xff(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", value.parse().unwrap());
        h
    }

    fn client_ip_default(mode: DeployMode, peer: Option<SocketAddr>, h: &HeaderMap) -> IpAddr {
        client_ip(mode, &TrustedProxies::Private, peer, h)
    }

    fn peer(ip: &str) -> Option<SocketAddr> {
        Some(SocketAddr::new(ip.parse().unwrap(), 5000))
    }

    #[test]
    fn trusted_proxy_uses_last_forwarded_address() {
        assert_eq!(
            client_ip_default(
                DeployMode::Single,
                peer("127.0.0.1"),
                &xff("203.0.113.9, 10.0.0.2")
            ),
            "10.0.0.2".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            client_ip_default(DeployMode::Single, peer("172.18.0.5"), &xff("198.51.100.7")),
            "198.51.100.7".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            client_ip_default(DeployMode::Single, peer("::1"), &xff("2001:db8::1")),
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn public_peer_ignores_header() {
        assert_eq!(
            client_ip_default(DeployMode::Single, peer("198.51.100.1"), &xff("1.2.3.4")),
            "198.51.100.1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn garbage_header_falls_back_to_peer() {
        assert_eq!(
            client_ip_default(DeployMode::Single, peer("10.0.0.3"), &xff("nonsense")),
            "10.0.0.3".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn no_peer_is_unspecified() {
        assert_eq!(
            client_ip_default(DeployMode::Single, None, &xff("1.2.3.4")),
            "0.0.0.0".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn local_mode_ignores_the_header() {
        for from in ["127.0.0.1", "172.18.0.1", "::1"] {
            assert_eq!(
                client_ip_default(DeployMode::Local, peer(from), &xff("203.0.113.9")),
                from.parse::<IpAddr>().unwrap(),
                "{from}"
            );
        }
        assert_eq!(
            client_ip_default(DeployMode::Split, peer("172.18.0.5"), &xff("198.51.100.7")),
            "198.51.100.7".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn a_trusted_proxies_list_ignores_other_private_peers() {
        let only = TrustedProxies::parse(Some("10.0.0.2")).unwrap();
        let from = |p| client_ip(DeployMode::Single, &only, peer(p), &xff("198.51.100.7"));
        assert_eq!(from("10.0.0.2"), "198.51.100.7".parse::<IpAddr>().unwrap());
        // Another host on the private network cannot pick a client address.
        assert_eq!(from("10.0.0.9"), "10.0.0.9".parse::<IpAddr>().unwrap());
        assert_eq!(from("172.18.0.5"), "172.18.0.5".parse::<IpAddr>().unwrap());
    }
}
