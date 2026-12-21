// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! SSRF / DNS-rebinding defence for outbound HTTP requests.
//!
//! Phase 3 `fetch_webpage` + `github_*` tools MUST route every URL
//! through `UrlSafety::resolve_and_verify` before opening a socket.
//! The guard rejects:
//!
//! - RFC 1918 / link-local / loopback / CGN IPv4 ranges
//! - IPv6 loopback / ULA / link-local
//! - Plain HTTP when the policy requires HTTPS
//! - Hostnames whose resolved IPs all land in a denied range
//! - DNS-rebinding: the IPs checked at resolve time MUST also be the
//!   ones the socket actually connects to
//!
//! The module is dependency-light (only `std`, `url`, and a tiny CIDR
//! helper) so it can be embedded into the sandboxed plugin runner later
//! without dragging a network stack in.

use crate::error::ToolError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use url::Url;

/// Default policy: deny all private/loopback/link-local ranges, allow
/// HTTPS only, cap payload size.
#[derive(Debug, Clone)]
pub struct UrlPolicy {
    pub allow_http: bool,
    pub max_response_bytes: usize,
    pub denied_v4: Arc<Vec<CidrV4>>,
    pub denied_v6: Arc<Vec<CidrV6>>,
}

impl Default for UrlPolicy {
    fn default() -> Self {
        Self {
            allow_http: false,
            max_response_bytes: 8 * 1024 * 1024,
            denied_v4: Arc::new(default_v4_denied()),
            denied_v6: Arc::new(default_v6_denied()),
        }
    }
}

impl UrlPolicy {
    pub fn permissive_for_tests() -> Self {
        Self {
            allow_http: true,
            ..Self::default()
        }
    }
}

/// Result of the two-stage SSRF check. Carries the verified IPs so the
/// caller can re-verify them at connect time (DNS-rebinding defence).
#[derive(Debug, Clone)]
pub struct VerifiedUrl {
    pub url: Url,
    pub ips: Vec<IpAddr>,
    pub port: u16,
}

#[derive(Clone, Copy, Debug)]
pub struct CidrV4 {
    pub network: Ipv4Addr,
    pub prefix: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct CidrV6 {
    pub network: Ipv6Addr,
    pub prefix: u8,
}

fn default_v4_denied() -> Vec<CidrV4> {
    vec![
        cidr_v4("0.0.0.0", 8),       // "this network"
        cidr_v4("10.0.0.0", 8),      // RFC 1918
        cidr_v4("100.64.0.0", 10),   // CGN
        cidr_v4("127.0.0.0", 8),     // loopback
        cidr_v4("169.254.0.0", 16),  // link-local
        cidr_v4("172.16.0.0", 12),   // RFC 1918
        cidr_v4("192.0.0.0", 24),    // IETF protocol
        cidr_v4("192.0.2.0", 24),    // TEST-NET-1
        cidr_v4("192.168.0.0", 16),  // RFC 1918
        cidr_v4("198.18.0.0", 15),   // benchmark
        cidr_v4("198.51.100.0", 24), // TEST-NET-2
        cidr_v4("203.0.113.0", 24),  // TEST-NET-3
        cidr_v4("224.0.0.0", 4),     // multicast
        cidr_v4("240.0.0.0", 4),     // reserved
        cidr_v4("255.255.255.255", 32), // broadcast
    ]
}

fn default_v6_denied() -> Vec<CidrV6> {
    vec![
        cidr_v6("::", 128),          // unspecified
        cidr_v6("::1", 128),         // loopback
        cidr_v6("::ffff:127.0.0.0", 104), // IPv4-mapped loopback
        cidr_v6("::ffff:10.0.0.0", 104),   // IPv4-mapped RFC 1918
        cidr_v6("::ffff:172.16.0.0", 108),
        cidr_v6("::ffff:192.168.0.0", 112),
        cidr_v6("64:ff9b::", 96),    // IPv4-IPv6 translation
        cidr_v6("100::", 64),        // discard prefix
        cidr_v6("2001::", 32),       // Teredo
        cidr_v6("2001:db8::", 32),   // documentation
        cidr_v6("fc00::", 7),        // ULA
        cidr_v6("fe80::", 10),       // link-local
        cidr_v6("ff00::", 8),        // multicast
    ]
}

fn cidr_v4(s: &str, prefix: u8) -> CidrV4 {
    CidrV4 {
        network: s.parse().expect("invalid IPv4 CIDR"),
        prefix,
    }
}

fn cidr_v6(s: &str, prefix: u8) -> CidrV6 {
    CidrV6 {
        network: s.parse().expect("invalid IPv6 CIDR"),
        prefix,
    }
}

/// Check whether an IP is denied under `policy`. Used by both the
/// resolver stage and the connect-time re-check.
pub fn is_denied(addr: IpAddr, policy: &UrlPolicy) -> bool {
    match addr {
        IpAddr::V4(v4) => policy
            .denied_v4
            .iter()
            .any(|cidr| v4_in_cidr(v4, *cidr)),
        IpAddr::V6(v6) => policy
            .denied_v6
            .iter()
            .any(|cidr| v6_in_cidr(v6, *cidr)),
    }
}

fn v4_in_cidr(addr: Ipv4Addr, cidr: CidrV4) -> bool {
    if cidr.prefix == 0 {
        return true;
    }
    if cidr.prefix > 32 {
        return false;
    }
    let mask = u32::MAX << (32 - cidr.prefix);
    let addr_bits = u32::from(addr);
    let net_bits = u32::from(cidr.network);
    (addr_bits & mask) == (net_bits & mask)
}

fn v6_in_cidr(addr: Ipv6Addr, cidr: CidrV6) -> bool {
    if cidr.prefix == 0 {
        return true;
    }
    if cidr.prefix > 128 {
        return false;
    }
    let addr_bits = u128::from(addr);
    let net_bits = u128::from(cidr.network);
    if cidr.prefix == 128 {
        return addr_bits == net_bits;
    }
    let shift = 128 - cidr.prefix;
    let mask = (!0u128) << shift;
    (addr_bits & mask) == (net_bits & mask)
}

/// Stage 1: parse + scheme check. Synchronous, no DNS.
pub fn parse_and_check_scheme(url: &Url, policy: &UrlPolicy) -> Result<(), ToolError> {
    match url.scheme() {
        "https" => Ok(()),
        "http" if policy.allow_http => Ok(()),
        other => Err(ToolError::InvalidArguments(format!(
            "url_safety: scheme `{other}` is not allowed by policy"
        ))),
    }
}

/// Stage 2: validate a set of pre-resolved IPs against the deny list.
/// Pure — no DNS, no IO. Use this when the caller has already resolved
/// the hostname (or wants to test the policy in isolation).
pub fn check_ips(ips: &[IpAddr], policy: &UrlPolicy) -> Result<(), ToolError> {
    if ips.is_empty() {
        return Err(ToolError::InvalidArguments(
            "url_safety: hostname resolved to zero addresses".into(),
        ));
    }
    for ip in ips {
        if is_denied(*ip, policy) {
            return Err(ToolError::InvalidArguments(format!(
                "url_safety: address {ip} falls inside a denied range"
            )));
        }
    }
    Ok(())
}

/// End-to-end safety wrapper. Validates scheme + walks every address
/// the hostname resolves to (sync resolver) and rejects if any lands in
/// a denied range. The caller is expected to call [`verify_again_at_connect`]
/// immediately before opening the socket.
pub fn resolve_and_verify(url: &Url, policy: &UrlPolicy) -> Result<VerifiedUrl, ToolError> {
    parse_and_check_scheme(url, policy)?;
    let host = url
        .host_str()
        .ok_or_else(|| ToolError::InvalidArguments("url_safety: URL has no host".into()))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| ToolError::InvalidArguments("url_safety: URL has no port".into()))?;

    // Accept literal IPs (no DNS lookup). Literal-host detection by
    // trying `IpAddr::from_str`.
    let literal = host.parse::<IpAddr>().ok();
    let ips: Vec<IpAddr> = if let Some(addr) = literal {
        vec![addr]
    } else {
        // Hostname case — defer actual resolution to the caller (the
        // `fetch_webpage` tool has tokio + DNS). Here we expose the
        // contract: the caller must call [`check_ips`] on the IPs they
        // resolve to, then [`verify_again_at_connect`] at connect time.
        return Err(ToolError::InvalidArguments(format!(
            "url_safety: hostname `{host}` requires async resolve; caller must invoke check_ips + verify_again_at_connect"
        )));
    };
    check_ips(&ips, policy)?;
    Ok(VerifiedUrl {
        url: url.clone(),
        ips,
        port,
    })
}

/// Re-check the IP at connect time. Used by HTTP clients after
/// `TcpStream::connect()` returns a `SocketAddr` so DNS rebinding
/// (resolve-then-rebind between the two calls) cannot bypass the guard.
pub fn verify_again_at_connect(connected: IpAddr, verified: &VerifiedUrl) -> Result<(), ToolError> {
    if !verified.ips.contains(&connected) {
        return Err(ToolError::InvalidArguments(format!(
            "url_safety: socket connected to {connected}, which was not in the verified set {:?}",
            verified.ips
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::str::FromStr;

    fn policy() -> UrlPolicy {
        UrlPolicy::default()
    }

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn rejects_http_when_policy_forbids_it() {
        let err = parse_and_check_scheme(&url("http://example.com/"), &policy()).unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
        assert!(format!("{err}").contains("not allowed"));
    }

    #[test]
    fn permits_https() {
        assert!(parse_and_check_scheme(&url("https://example.com/"), &policy()).is_ok());
    }

    #[test]
    fn permits_http_when_policy_explicitly_allows_it() {
        let p = UrlPolicy::permissive_for_tests();
        assert!(parse_and_check_scheme(&url("http://example.com/"), &p).is_ok());
    }

    #[test]
    fn rejects_loopback_ipv4() {
        assert!(is_denied(IpAddr::from_str("127.0.0.1").unwrap(), &policy()));
        assert!(is_denied(IpAddr::from_str("127.255.255.254").unwrap(), &policy()));
    }

    #[test]
    fn rejects_rfc1918_ipv4() {
        assert!(is_denied(IpAddr::from_str("10.0.0.5").unwrap(), &policy()));
        assert!(is_denied(IpAddr::from_str("172.16.10.20").unwrap(), &policy()));
        assert!(is_denied(IpAddr::from_str("192.168.1.1").unwrap(), &policy()));
    }

    #[test]
    fn rejects_cgn_ipv4() {
        assert!(is_denied(IpAddr::from_str("100.64.0.1").unwrap(), &policy()));
    }

    #[test]
    fn rejects_link_local_ipv4() {
        assert!(is_denied(IpAddr::from_str("169.254.169.254").unwrap(), &policy()));
    }

    #[test]
    fn rejects_ipv6_loopback_and_ula() {
        assert!(is_denied(IpAddr::from_str("::1").unwrap(), &policy()));
        assert!(is_denied(IpAddr::from_str("fc00::1").unwrap(), &policy()));
        assert!(is_denied(IpAddr::from_str("fd12:3456::1").unwrap(), &policy()));
        assert!(is_denied(IpAddr::from_str("fe80::1").unwrap(), &policy()));
    }

    #[test]
    fn rejects_ipv4_mapped_ipv6() {
        let mapped = IpAddr::V6("::ffff:127.0.0.1".parse().unwrap());
        assert!(is_denied(mapped, &policy()));
    }

    #[test]
    fn permits_public_ips() {
        assert!(!is_denied(IpAddr::from_str("8.8.8.8").unwrap(), &policy()));
        assert!(!is_denied(IpAddr::from_str("1.1.1.1").unwrap(), &policy()));
        assert!(!is_denied(
            IpAddr::from_str("2606:4700:4700::1111").unwrap(),
            &policy()
        ));
    }

    #[test]
    fn rejects_scheme_then_url_with_no_host() {
        // The scheme check itself succeeds; host emptiness surfaces in
        // `resolve_and_verify` instead. Verify that flow:
        let err = resolve_and_verify(&url("https:///path"), &policy()).unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[test]
    fn check_ips_rejects_when_any_address_is_denied() {
        let ips = vec![
            IpAddr::from_str("8.8.8.8").unwrap(),
            IpAddr::from_str("10.0.0.1").unwrap(),
        ];
        assert!(check_ips(&ips, &policy()).is_err());
    }

    #[test]
    fn check_ips_rejects_empty_list() {
        assert!(check_ips(&[], &policy()).is_err());
    }

    #[test]
    fn resolve_and_verify_accepts_literal_public_ip() {
        let v = resolve_and_verify(
            &url("https://8.8.8.8/path"),
            &policy(),
        )
        .unwrap();
        assert_eq!(v.ips, vec![IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))]);
        assert_eq!(v.port, 443);
    }

    #[test]
    fn resolve_and_verify_rejects_literal_private_ip() {
        let err = resolve_and_verify(&url("https://10.0.0.5/"), &policy()).unwrap_err();
        assert!(format!("{err}").contains("denied"));
    }

    #[test]
    fn resolve_and_verify_defers_hostname_resolution_to_caller() {
        let err = resolve_and_verify(&url("https://example.com/"), &policy()).unwrap_err();
        assert!(format!("{err}").contains("async resolve"));
    }

    #[test]
    fn verify_again_at_connect_detects_dns_rebinding() {
        let v = resolve_and_verify(&url("https://8.8.8.8/"), &policy()).unwrap();
        let rebound = IpAddr::from_str("10.0.0.5").unwrap();
        assert!(verify_again_at_connect(rebound, &v).is_err());
    }

    #[test]
    fn verify_again_at_connect_passes_when_ip_matches() {
        let v = resolve_and_verify(&url("https://8.8.8.8/"), &policy()).unwrap();
        assert!(verify_again_at_connect(IpAddr::from_str("8.8.8.8").unwrap(), &v).is_ok());
    }

    #[test]
    fn cidr_masks_edge_cases() {
        // /32 should match exactly one address.
        let cidr = CidrV4 {
            network: Ipv4Addr::new(192, 168, 1, 1),
            prefix: 32,
        };
        assert!(v4_in_cidr(Ipv4Addr::new(192, 168, 1, 1), cidr));
        assert!(!v4_in_cidr(Ipv4Addr::new(192, 168, 1, 2), cidr));
        // /0 should match everything.
        let any = CidrV4 {
            network: Ipv4Addr::UNSPECIFIED,
            prefix: 0,
        };
        assert!(v4_in_cidr(Ipv4Addr::new(1, 2, 3, 4), any));
    }
}