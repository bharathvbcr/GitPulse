//! Shared SSRF validation and DNS IP-pinning policy for outbound HTTPS clients.
//!
//! Enforces one consistent host and IP boundary across forge clients (`GitLab`,
//! `Bitbucket`), issue trackers (`Linear`, `Jira`), and external `task_source`
//! adapters so trailing-dot hostnames, non-public IPv4/IPv6 ranges, IPv6
//! transition literals, and DNS rebinding cannot reach loopback, private, or
//! cloud metadata endpoints.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Normalizes a hostname or bracketed IP literal by trimming whitespace,
/// stripping outer `[`/`]` brackets, trimming trailing DNS root dots, and
/// lowercasing ASCII characters.
pub(crate) fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Returns `true` when `ip` falls in any non-public IPv4 range:
/// `0.0.0.0/8` (unspecified / "this network"), loopback (`127.0.0.0/8`),
/// RFC 1918 private (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`),
/// link-local (`169.254.0.0/16`), CGNAT (`100.64.0.0/10`), benchmarking
/// (`198.18.0.0/15`), broadcast (`255.255.255.255`), multicast (`224.0.0.0/4`),
/// or reserved (`240.0.0.0/4`).
pub(crate) fn is_disallowed_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 0
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 0b0100_0000)
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
        || octets[0] >= 240
}

/// Returns `true` when `ip` falls in any non-public or transition IPv6 range:
/// loopback (`::1`), unspecified (`::`), multicast (`ff00::/8`), ULA
/// (`fc00::/7`), link-local (`fe80::/10`), IPv4-mapped (`::ffff:0:0/96`),
/// SIIT IPv4-translated (`::ffff:0:0:0/96`), NAT64 (`64:ff9b::/96` and
/// `64:ff9b:1::/48`), 6to4 (`2002::/16`), or Teredo (`2001::/32`).
pub(crate) fn is_disallowed_ipv6(ip: Ipv6Addr) -> bool {
    if ip.to_ipv4_mapped().is_some() {
        return true;
    }
    let segs = ip.segments();
    // SIIT IPv4-translated (`::ffff:0:a.b.c.d`, RFC 2765 / RFC 6145)
    let is_siit = segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0xffff
        && segs[5] == 0;
    // NAT64 well-known prefix (`64:ff9b::/96`, RFC 6052)
    let is_nat64_well_known = segs[0] == 0x0064
        && segs[1] == 0xff9b
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0;
    // NAT64 local-use prefix (`64:ff9b:1::/48`, RFC 8215)
    let is_nat64_local = segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 1;
    // 6to4 (`2002::/16`, RFC 3056)
    let is_6to4 = segs[0] == 0x2002;
    // Teredo (`2001::/32`, RFC 4380)
    let is_teredo = segs[0] == 0x2001 && segs[1] == 0x0000;

    is_siit
        || is_nat64_well_known
        || is_nat64_local
        || is_6to4
        || is_teredo
        || ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (segs[0] & 0xfe00) == 0xfc00
        || (segs[0] & 0xffc0) == 0xfe80
}

/// Returns `true` when `ip` is not a publicly routable unicast address.
pub(crate) fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => is_disallowed_ipv6(v6),
    }
}

/// Returns `true` when `host` (after normalization) is empty, a forbidden
/// local/internal/metadata domain, or a disallowed IPv4/IPv6 literal.
pub(crate) fn is_disallowed_host(host: &str) -> bool {
    let normalized = normalize_host(host);
    if normalized.is_empty()
        || normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
        || normalized == "metadata.google.internal"
    {
        return true;
    }
    if let Ok(ip) = normalized.parse::<IpAddr>() {
        return is_disallowed_ip(ip);
    }
    false
}

/// Validates a resolved address list, failing closed if DNS returned no
/// addresses or if any resolved IP falls in a disallowed range.
pub(crate) fn validate_resolved_addrs(
    host: &str,
    addrs: Vec<SocketAddr>,
) -> Result<Vec<SocketAddr>, String> {
    if addrs.is_empty() {
        return Err(format!("DNS resolution returned no addresses for '{host}'"));
    }
    for addr in &addrs {
        if is_disallowed_ip(addr.ip()) {
            return Err(format!(
                "Refusing private, loopback, or reserved resolved IP '{}' for host '{host}'",
                addr.ip()
            ));
        }
    }
    Ok(addrs)
}

/// Resolves `(host, port)` and verifies every returned [`SocketAddr`] passes
/// [`is_disallowed_ip`] so callers can pin the validated addresses per request.
pub(crate) async fn resolve_and_validate_host(
    host: &str,
    port: u16,
) -> Result<Vec<SocketAddr>, String> {
    if is_disallowed_host(host) {
        return Err(format!(
            "Refusing private, loopback, or metadata API host '{host}'"
        ));
    }
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("DNS resolution failed for '{host}': {e}"))?
        .collect();
    validate_resolved_addrs(host, addrs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_brackets_case_and_trailing_dots() {
        assert_eq!(normalize_host("LOCALHOST."), "localhost");
        assert_eq!(
            normalize_host("  metadata.google.internal... "),
            "metadata.google.internal"
        );
        assert_eq!(normalize_host("[::1]"), "::1");
        assert_eq!(normalize_host("[64:ff9b::127.0.0.1]"), "64:ff9b::127.0.0.1");
    }

    #[test]
    fn blocks_disallowed_hostnames_including_trailing_dots() {
        for host in [
            "",
            ".",
            "localhost",
            "localhost.",
            "LOCALHOST..",
            "api.localhost",
            "api.localhost.",
            "printer.local",
            "printer.local.",
            "service.internal",
            "service.internal.",
            "metadata.google.internal",
            "metadata.google.internal.",
            "127.0.0.1.",
        ] {
            assert!(
                is_disallowed_host(host),
                "expected '{host}' to be disallowed"
            );
        }

        for host in [
            "gitlab.com",
            "api.bitbucket.org",
            "acme.atlassian.net",
            "1.1.1.1",
        ] {
            assert!(!is_disallowed_host(host), "expected '{host}' to be allowed");
        }
    }

    #[test]
    fn blocks_all_non_public_ipv4_ranges() {
        for ip in [
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.254",
            "198.18.0.1",
            "198.19.255.254",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
        ] {
            let parsed: Ipv4Addr = ip.parse().unwrap();
            assert!(
                is_disallowed_ipv4(parsed),
                "expected IPv4 {ip} to be disallowed"
            );
        }

        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "198.20.0.1",
        ] {
            let parsed: Ipv4Addr = ip.parse().unwrap();
            assert!(
                !is_disallowed_ipv4(parsed),
                "expected IPv4 {ip} to be allowed"
            );
        }
    }

    #[test]
    fn blocks_all_non_public_and_transition_ipv6_ranges() {
        for ip in [
            "::1",
            "::",
            "ff02::1",
            "fc00::1",
            "fd00:ec2::254",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:1.1.1.1",
            "::ffff:0:127.0.0.1",
            "::ffff:0:1.1.1.1",
            "64:ff9b::127.0.0.1",
            "64:ff9b::1.1.1.1",
            "64:ff9b:1::1",
            "2002:7f00:1::",
            "2002:0101:0101::",
            "2001::1",
        ] {
            let parsed: Ipv6Addr = ip.parse().unwrap();
            assert!(
                is_disallowed_ipv6(parsed),
                "expected IPv6 {ip} to be disallowed"
            );
        }

        for ip in ["2606:4700:4700::1111", "2001:4860:4860::8888"] {
            let parsed: Ipv6Addr = ip.parse().unwrap();
            assert!(
                !is_disallowed_ipv6(parsed),
                "expected IPv6 {ip} to be allowed"
            );
        }
    }

    #[test]
    fn validate_resolved_addrs_fails_closed_on_empty_or_any_disallowed_ip() {
        assert!(validate_resolved_addrs("empty.example", Vec::new()).is_err());

        let public_addr: SocketAddr = "93.184.216.34:443".parse().unwrap();
        let loopback_addr: SocketAddr = "127.0.0.1:443".parse().unwrap();
        let metadata_addr: SocketAddr = "169.254.169.254:443".parse().unwrap();

        assert_eq!(
            validate_resolved_addrs("public.example", vec![public_addr]).unwrap(),
            vec![public_addr]
        );
        // Mixed public + private must fail closed.
        assert!(
            validate_resolved_addrs("rebind.example", vec![public_addr, loopback_addr]).is_err()
        );
        assert!(validate_resolved_addrs("meta.example", vec![metadata_addr]).is_err());
    }
}
