// SPDX-License-Identifier: AGPL-3.0-or-later

//! Classify the directly connected peer for account bitrate limits.

use std::{
    net::{IpAddr, Ipv6Addr, SocketAddr},
    ops::RangeInclusive,
    str::FromStr,
    sync::Arc,
};

use axum::{extract::ConnectInfo, http::request::Parts};
use gms_types::bitrate::Access;

/// Explicit CIDRs for directly connected peers. The default trusts no peers,
/// including loopback, as a reverse proxy may be running on the same host.
#[derive(Clone, Debug, Default)]
pub struct HomeNetworks(Arc<[RangeInclusive<u128>]>);

impl FromStr for HomeNetworks {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        input
            .split(',')
            .map(subnet)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

// Use the RFC 4291 IPv4-mapped representation for both socket families.
fn mapped_bits(address: IpAddr) -> u128 {
    match address {
        IpAddr::V4(ip) => ip.to_ipv6_mapped().to_bits(),
        IpAddr::V6(ip) => ip.to_bits(),
    }
}

fn private_or_loopback(bits: u128) -> bool {
    match IpAddr::V6(Ipv6Addr::from_bits(bits)).to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
    }
}

fn subnet(entry: &str) -> Result<RangeInclusive<u128>, &'static str> {
    const INVALID: &str = "expected a network address and CIDR prefix length";
    let (address, prefix) = entry.trim().split_once('/').ok_or(INVALID)?;
    let ip = address.parse::<IpAddr>().map_err(|_| INVALID)?;
    if !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return Err(INVALID);
    }
    let prefix = prefix.parse::<u32>().map_err(|_| INVALID)?;
    let width: u32 = if ip.is_ipv4() { 32 } else { 128 };
    let host_bits = width.checked_sub(prefix).ok_or(INVALID)?;
    let host_mask = 1u128.checked_shl(host_bits).ok_or(INVALID)? - 1;
    let first = mapped_bits(ip);
    if first & host_mask != 0 {
        return Err("home CIDRs must have all host bits clear");
    }
    let last = first | host_mask;
    if !private_or_loopback(first) || !private_or_loopback(last) {
        return Err("home CIDRs must be private or loopback");
    }

    // Exclude any overlap with Tailscale's fd7a:115c:a1e0::/48, including
    // larger ULA networks that contain the entire allocation.
    let prefixes = (first >> 80)..=(last >> 80);
    if prefixes.contains(&0xfd7a_115c_a1e0) {
        return Err("home CIDRs must not overlap Tailscale addresses");
    }
    Ok(first..=last)
}

/// Forwarding headers cannot identify the peer of the server's TCP connection.
pub fn classify(parts: &Parts) -> Access {
    let Some(ConnectInfo(peer)) = parts.extensions.get::<ConnectInfo<SocketAddr>>() else {
        return Access::Remote;
    };
    let Some(networks) = parts.extensions.get::<HomeNetworks>() else {
        return Access::Remote;
    };
    let address = mapped_bits(peer.ip());
    if networks.0.iter().any(|range| range.contains(&address)) {
        Access::Home
    } else {
        Access::Remote
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::{
        Extension, Router,
        body::Body,
        http::{Request, StatusCode},
        routing::get,
    };
    use gms_types::bitrate::Access::{Home, Remote};
    use tower::ServiceExt;

    fn check(networks: Option<&HomeNetworks>, peer: Option<&str>) -> Access {
        let (mut parts, _) = Request::new(()).into_parts();
        if let Some(networks) = networks {
            parts.extensions.insert(networks.clone());
        }
        if let Some(peer) = peer {
            parts
                .extensions
                .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 49152)));
        }
        classify(&parts)
    }

    #[test]
    fn missing_peer_or_configuration_keeps_even_loopback_remote() {
        let empty = HomeNetworks::default();
        let explicit = "127.0.0.0/8, ::1/128".parse::<HomeNetworks>().unwrap();
        assert_eq!(check(Some(&explicit), None), Remote);
        for peer in ["127.0.0.1", "127.255.255.255", "::ffff:127.0.0.1", "::1"] {
            assert_eq!(check(None, Some(peer)), Remote);
            assert_eq!(check(Some(&empty), Some(peer)), Remote);
            assert_eq!(check(Some(&explicit), Some(peer)), Home);
        }
    }

    #[test]
    fn only_explicit_private_subnets_include_their_boundaries() {
        let nets = "10.0.0.0/8, 172.16.0.0/12, 192.168.4.128/25, fd14:1234:5678::/64"
            .parse::<HomeNetworks>()
            .unwrap();
        for peer in [
            "10.0.0.0",
            "10.255.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.4.128",
            "192.168.4.255",
            "::ffff:192.168.4.129",
            "fd14:1234:5678::",
            "fd14:1234:5678:0:ffff:ffff:ffff:ffff",
        ] {
            assert_eq!(check(Some(&nets), Some(peer)), Home, "{peer}");
        }
        for peer in [
            "9.255.255.255",
            "11.0.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.168.4.127",
            "192.168.5.0",
            "::ffff:192.168.4.127",
            "::192.168.4.129",
            "fd14:1234:5678:1::",
            "127.0.0.1",
            "::1",
            "100.64.0.1",
            "169.254.1.2",
            "fd7a:115c:a1e0::1",
            "fe80::1",
            "2001:db8::1",
        ] {
            assert_eq!(check(Some(&nets), Some(peer)), Remote, "{peer}");
        }
    }

    #[test]
    fn mapped_cidrs_use_ipv6_prefix_lengths_and_match_ipv4_peers() {
        let nets = "::ffff:192.168.7.0/120,10.0.0.1/32,fd7a:115c:a1e1::5/128"
            .parse::<HomeNetworks>()
            .unwrap();
        for peer in [
            "192.168.7.1",
            "::ffff:c0a8:7ff",
            "::ffff:10.0.0.1",
            "fd7a:115c:a1e1::5",
        ] {
            assert_eq!(check(Some(&nets), Some(peer)), Home, "{peer}");
        }
        for peer in ["192.168.6.1", "10.0.0.2", "fd7a:115c:a1e1::6"] {
            assert_eq!(check(Some(&nets), Some(peer)), Remote, "{peer}");
        }
    }

    #[test]
    fn malformed_or_unsafe_networks_reject_the_entire_configuration() {
        for invalid in [
            "",
            "  ",
            ",",
            "10.0.0.0/8,",
            "10.0.0.0/8,,::1/128",
            "10.0.0.0/8,example.test/24",
            "10.0.0.0",
            "10.0.0.0/",
            "10.0.0.0/+8",
            "10.0.0.0/33",
            "::1/129",
            "10.0.0.1/8",
            "fd14::1/64",
            "::ffff:10.0.0.0/8",
            "0.0.0.0/0",
            "::/0",
            "10.0.0.0/7",
            "172.16.0.0/11",
            "192.168.0.0/15",
            "127.0.0.0/7",
            "::/127",
            "203.0.113.1/32",
            "2001:db8::/32",
            "169.254.0.0/16",
            "fe80::/10",
            "100.64.0.0/10",
            "::ffff:100.64.1.1/128",
            "fc00::/7",
            "fd00::/8",
            "fd7a:115c:a1e0::/47",
            "fd7a:115c:a1e0::/48",
            "fd7a:115c:a1e0:1::/64",
            "fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff/128",
        ] {
            assert!(invalid.parse::<HomeNetworks>().is_err(), "{invalid}");
        }
    }

    // Axum 0.8.9 derives ConnectInfo from the service target. No listener
    // or trusted forwarding middleware is involved in this check.
    #[tokio::test]
    async fn forged_headers_cannot_override_the_service_peer() {
        let networks = "192.168.10.0/24".parse::<HomeNetworks>().unwrap();
        let service = Router::new()
            .route(
                "/",
                get(|request: Request<Body>| async move {
                    match classify(&request.into_parts().0) {
                        Home => StatusCode::OK,
                        Remote => StatusCode::FORBIDDEN,
                    }
                }),
            )
            .layer(Extension(networks))
            .into_make_service_with_connect_info::<SocketAddr>();
        for (peer, status) in [
            ("192.168.10.8:81", StatusCode::OK),
            ("100.64.12.4:90", StatusCode::FORBIDDEN),
        ] {
            let app = service
                .clone()
                .oneshot(peer.parse::<SocketAddr>().unwrap())
                .await
                .unwrap();
            let request = Request::get("/")
                .header("Forwarded", "for=192.168.10.5")
                .header("X-Forwarded-For", "192.168.10.5")
                .header("X-Real-IP", "192.168.10.5")
                .body(Body::empty())
                .unwrap();
            assert_eq!(app.oneshot(request).await.unwrap().status(), status);
        }
    }
}
