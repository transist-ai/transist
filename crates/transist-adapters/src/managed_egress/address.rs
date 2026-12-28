// SPDX-License-Identifier: MPL-2.0
//! Classify DNS answers before the managed egress broker dials.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

// IANA special-purpose registries, checked 2026-12-27:
// https://www.iana.org/assignments/iana-ipv4-special-registry/
// https://www.iana.org/assignments/iana-ipv6-special-registry/
// Deny all entries, including those marked globally reachable. A parent
// prefix also denies any more specific entries in the registry.
const DENIED_V4: &[(Ipv4Addr, u32)] = &[
    (Ipv4Addr::new(0, 0, 0, 0), 8),       // This network
    (Ipv4Addr::new(10, 0, 0, 0), 8),      // Private use
    (Ipv4Addr::new(100, 64, 0, 0), 10),   // Shared address space
    (Ipv4Addr::new(127, 0, 0, 0), 8),     // Loopback
    (Ipv4Addr::new(169, 254, 0, 0), 16),  // Link-local
    (Ipv4Addr::new(172, 16, 0, 0), 12),   // Private use
    (Ipv4Addr::new(192, 0, 0, 0), 24),    // IETF protocol assignments
    (Ipv4Addr::new(192, 0, 2, 0), 24),    // TEST-NET-1
    (Ipv4Addr::new(192, 31, 196, 0), 24), // AS112-v4
    (Ipv4Addr::new(192, 52, 193, 0), 24), // AMT
    (Ipv4Addr::new(192, 88, 99, 0), 24),  // 6to4 and 6a44 relays
    (Ipv4Addr::new(192, 168, 0, 0), 16),  // Private use
    (Ipv4Addr::new(192, 175, 48, 0), 24), // Direct delegation AS112
    (Ipv4Addr::new(198, 18, 0, 0), 15),   // Benchmarking
    (Ipv4Addr::new(198, 51, 100, 0), 24), // TEST-NET-2
    (Ipv4Addr::new(203, 0, 113, 0), 24),  // TEST-NET-3
    (Ipv4Addr::new(224, 0, 0, 0), 4),     // Multicast (RFC 5771)
    (Ipv4Addr::new(240, 0, 0, 0), 4),     // Reserved, including limited broadcast
];

// Only entries within 2000::/3 need an explicit deny. The scope check also
// excludes mapped and compatible IPv4, translation, local and multicast.
const DENIED_V6: &[(Ipv6Addr, u32)] = &[
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23), // IETF assignments, including Teredo
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32), // Documentation
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16), // 6to4
    (Ipv6Addr::new(0x2620, 0x4f, 0x8000, 0, 0, 0, 0, 0), 48), // Direct delegation AS112
    (Ipv6Addr::new(0x3ffe, 0, 0, 0, 0, 0, 0, 0), 16), // Retired 6bone and old Teredo
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20), // Documentation
];

/// Returns whether an IP address is in public scope for managed egress.
pub(super) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !DENIED_V4.iter().any(|&(network, prefix)| {
            let host_bits = u32::BITS - prefix;
            ip.to_bits() >> host_bits == network.to_bits() >> host_bits
        }),
        IpAddr::V6(ip) => {
            // IANA limits global unicast allocations to 2000::/3.
            // https://www.iana.org/assignments/ipv6-address-space/
            (0x2000..=0x3fff).contains(&ip.segments()[0])
                && !DENIED_V6.iter().any(|&(network, prefix)| {
                    let host_bits = u128::BITS - prefix;
                    ip.to_bits() >> host_bits == network.to_bits() >> host_bits
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_public;

    #[test]
    fn managed_dns_ipv4_range_boundaries() {
        for (ip, public) in [
            ("0.0.0.0", false),
            ("0.255.255.255", false),
            ("1.0.0.0", true),
            ("9.255.255.255", true),
            ("10.0.0.0", false),
            ("10.255.255.255", false),
            ("11.0.0.0", true),
            ("100.63.255.255", true),
            ("100.64.0.0", false),
            ("100.127.255.255", false),
            ("100.128.0.0", true),
            ("127.0.0.0", false),
            ("127.255.255.255", false),
            ("169.253.255.255", true),
            ("169.254.0.0", false),
            ("169.254.255.255", false),
            ("169.255.0.0", true),
            ("172.15.255.255", true),
            ("172.16.0.0", false),
            ("172.31.255.255", false),
            ("172.32.0.0", true),
            ("192.0.0.9", false),
            ("192.0.0.170", false),
            ("192.0.0.255", false),
            ("192.0.1.0", true),
            ("192.0.2.0", false),
            ("192.31.196.1", false),
            ("192.52.193.1", false),
            ("192.88.99.0", false),
            ("192.88.99.255", false),
            ("192.88.100.0", true),
            ("192.168.0.0", false),
            ("192.168.255.255", false),
            ("192.175.48.1", false),
            ("198.17.255.255", true),
            ("198.18.0.0", false),
            ("198.19.255.255", false),
            ("198.20.0.0", true),
            ("198.51.100.0", false),
            ("203.0.113.255", false),
            ("223.255.255.255", true),
            ("224.0.0.0", false),
            ("239.255.255.255", false),
            ("240.0.0.0", false),
            ("255.255.255.255", false),
        ] {
            assert_eq!(is_public(ip.parse().unwrap()), public, "{ip}");
        }
    }

    #[test]
    fn managed_dns_ipv6_range_boundaries() {
        for (ip, public) in [
            ("::", false),
            ("::1", false),
            ("::8.8.8.8", false),
            ("::ffff:8.8.8.8", false),
            ("::ffff:10.0.0.1", false),
            ("::ffff:0:8.8.8.8", false),
            ("64:ff9b::8.8.8.8", false),
            ("64:ff9b:1::1", false),
            ("100::1", false),
            ("100:0:0:1::1", false),
            ("1fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", false),
            ("2000::", true),
            ("2001::", false),
            ("2001:1::3", false),
            ("2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff", false),
            ("2001:200::", true),
            ("2001:db7:ffff:ffff:ffff:ffff:ffff:ffff", true),
            ("2001:db8::", false),
            ("2001:db8:ffff:ffff:ffff:ffff:ffff:ffff", false),
            ("2001:db9::", true),
            ("2002::", false),
            ("2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff", false),
            ("2003::", true),
            ("2606:4700:4700::1111", true),
            ("2620:4f:7fff:ffff:ffff:ffff:ffff:ffff", true),
            ("2620:4f:8000::", false),
            ("2620:4f:8000:ffff:ffff:ffff:ffff:ffff", false),
            ("2620:4f:8001::", true),
            ("3ffe:831f::1", false),
            ("3fff::", false),
            ("3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff", false),
            ("3fff:1000::", true),
            ("3fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", true),
            ("4000::", false),
            ("5f00::1", false),
            ("fc00::", false),
            ("fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", false),
            ("fe80::", false),
            ("febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff", false),
            ("fec0::", false),
            ("ff00::", false),
            ("ff0e::1", false),
        ] {
            assert_eq!(is_public(ip.parse().unwrap()), public, "{ip}");
        }
    }
}
