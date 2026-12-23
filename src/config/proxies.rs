//! `TRUSTED_PROXIES`: the peers whose `X-Forwarded-For` is believed.

use std::net::IpAddr;

use anyhow::{Context, bail};

/// One address or a CIDR range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpRange {
    base: IpAddr,
    bits: u8,
}

impl IpRange {
    fn parse(s: &str) -> anyhow::Result<Self> {
        let (ip, bits) = match s.split_once('/') {
            Some((ip, bits)) => (ip, Some(bits)),
            None => (s, None),
        };
        let base: IpAddr = ip
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse()
            .with_context(|| format!("`{s}` is not an IP address or a range like 10.0.0.0/24"))?;
        let max = if base.is_ipv4() { 32 } else { 128 };
        let bits = match bits {
            None => max,
            Some(b) => match b.parse::<u8>() {
                Ok(b) if b <= max => b,
                _ => bail!("`{s}`: the prefix length must be 0 to {max}"),
            },
        };
        Ok(Self { base, bits })
    }

    fn contains(&self, ip: IpAddr) -> bool {
        let ip = match (self.base, ip) {
            // A v4 peer can arrive as ::ffff:a.b.c.d on a dual-stack socket.
            (IpAddr::V4(_), IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
                Some(v4) => IpAddr::V4(v4),
                None => return false,
            },
            _ => ip,
        };
        match (self.base, ip) {
            (IpAddr::V4(b), IpAddr::V4(i)) => prefix_eq(&b.octets(), &i.octets(), self.bits),
            (IpAddr::V6(b), IpAddr::V6(i)) => prefix_eq(&b.octets(), &i.octets(), self.bits),
            _ => false,
        }
    }
}

fn prefix_eq(a: &[u8], b: &[u8], bits: u8) -> bool {
    let full = usize::from(bits / 8);
    if a[..full] != b[..full] {
        return false;
    }
    let rest = bits % 8;
    rest == 0 || {
        let mask = 0xffu8 << (8 - rest);
        a[full] & mask == b[full] & mask
    }
}

/// Whose `X-Forwarded-For` the app believes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum TrustedProxies {
    /// Unset: any loopback or private peer (the bundled Caddy on the Docker network, or a proxy
    /// on the same host). Every host on a shared private network is believed too.
    #[default]
    Private,
    /// `TRUSTED_PROXIES`: loopback and these addresses or ranges only.
    Only(Vec<IpRange>),
}

impl TrustedProxies {
    /// `TRUSTED_PROXIES`: addresses or CIDR ranges, separated by commas or spaces; unset or
    /// empty keeps [`TrustedProxies::Private`].
    pub fn parse(value: Option<&str>) -> anyhow::Result<Self> {
        let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(Self::Private);
        };
        let ranges = value
            .split([',', ' '])
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(IpRange::parse)
            .collect::<anyhow::Result<Vec<_>>>()
            .context("invalid TRUSTED_PROXIES")?;
        Ok(Self::Only(ranges))
    }

    /// Whether `peer`, the TCP peer of a request, may set the client address.
    pub fn trusts(&self, peer: IpAddr) -> bool {
        if peer.is_loopback() {
            return true;
        }
        match self {
            Self::Private => is_private(peer),
            Self::Only(ranges) => ranges.iter().any(|r| r.contains(peer)),
        }
    }
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.is_loopback() || v4.is_private(),
            None => (v6.segments()[0] & 0xfe00) == 0xfc00,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn unset_or_empty_trusts_private_peers() {
        for v in [None, Some(""), Some("  ")] {
            let t = TrustedProxies::parse(v).unwrap();
            assert_eq!(t, TrustedProxies::Private);
            assert!(t.trusts(ip("127.0.0.1")) && t.trusts(ip("::1")));
            assert!(t.trusts(ip("10.1.2.3")) && t.trusts(ip("172.18.0.5")));
            assert!(t.trusts(ip("192.168.1.9")) && t.trusts(ip("fd00::5")));
            assert!(t.trusts(ip("::ffff:10.0.0.2")));
            assert!(!t.trusts(ip("100.64.0.1")) && !t.trusts(ip("203.0.113.9")));
        }
    }

    #[test]
    fn a_list_trusts_only_its_addresses_and_loopback() {
        let t = TrustedProxies::parse(Some("10.0.0.2, 100.64.0.0/10 fd00:1::/64")).unwrap();
        assert!(t.trusts(ip("10.0.0.2")) && t.trusts(ip("::ffff:10.0.0.2")));
        assert!(!t.trusts(ip("10.0.0.3")) && !t.trusts(ip("172.18.0.5")));
        assert!(t.trusts(ip("100.100.1.1")) && !t.trusts(ip("100.128.0.1")));
        assert!(t.trusts(ip("fd00:1::9")) && !t.trusts(ip("fd00:2::9")));
        assert!(t.trusts(ip("127.0.0.1")) && t.trusts(ip("::1")));
        let t = TrustedProxies::parse(Some("172.16.0.0/12")).unwrap();
        assert!(t.trusts(ip("172.31.255.1")) && !t.trusts(ip("172.32.0.1")));
    }

    #[test]
    fn bad_entries_are_refused() {
        for bad in [
            "10.0.0.300",
            "10.0.0.0/33",
            "fd00::/129",
            "proxy.local",
            "10.0.0.0/x",
        ] {
            let err = TrustedProxies::parse(Some(bad)).unwrap_err();
            assert!(
                format!("{err:#}").contains("TRUSTED_PROXIES"),
                "{bad}: {err:#}"
            );
        }
    }
}
