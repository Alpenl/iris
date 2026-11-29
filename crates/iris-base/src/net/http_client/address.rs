//! Conservative IP address classification based on IANA special-purpose registries,
//! plus domain-resolution allowance for local TUN Fake-IP (`198.18.0.0/15`,
//! `2001:2::/48`, `fc00::/18`) and RFC 6052 Well-Known NAT64 (`64:ff9b::/96`
//! wrapping globally routable IPv4).

use std::net::{IpAddr, Ipv4Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressKind {
    Public,
    Private,
    Loopback,
    Forbidden,
}

/// Conservative public-address profile based on IANA special-purpose registries.
/// Special-purpose exceptions are denied for raw IP literals; this is not a physical-location claim.
pub fn address_kind(address: IpAddr) -> AddressKind {
    match address.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            if ip.is_loopback() {
                AddressKind::Loopback
            } else if ip.is_private() || (a == 100 && (64..=127).contains(&b)) {
                AddressKind::Private
            } else if a == 0
                || a >= 224
                || ip.is_link_local()
                || (a == 192 && b == 0 && (c == 0 || c == 2))
                || (a == 192 && b == 88 && c == 99)
                || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113)
            {
                AddressKind::Forbidden
            } else {
                AddressKind::Public
            }
        }
        IpAddr::V6(ip) => {
            let [a, b, _, _, _, _, _, _] = ip.segments();
            if ip.is_loopback() {
                AddressKind::Loopback
            } else if ip.is_unique_local() {
                if ip
                    == "fd00:ec2::254"
                        .parse::<std::net::Ipv6Addr>()
                        .expect("constant address")
                {
                    AddressKind::Forbidden
                } else {
                    AddressKind::Private
                }
            } else if (a & 0xe000) != 0x2000
                || a == 0x2002
                || (a == 0x2001 && (b < 0x200 || b == 0xdb8))
                || (a == 0x3fff && b < 0x1000)
            {
                AddressKind::Forbidden
            } else {
                AddressKind::Public
            }
        }
    }
}

/// Returns `true` when `address` is a virtual TUN Fake-IP or RFC 6052 Well-Known NAT64
/// address synthesized by the OS / local TUN adapter (e.g. Surge, Mihomo/Clash, Sing-box,
/// or Apple DNS64/NAT64) for a **domain** lookup.
///
/// Security invariants:
/// - Never permits raw IP literals in URLs (callers must check `Host::Domain(_)`).
/// - Rejects RFC 4193 `fd00::/8` local ULAs (including `fd00:ec2::254`), RFC 1918 LANs,
///   CGNAT `100.64.0.0/10`, loopback, and link-local ranges.
/// - Only permits `64:ff9b::/96` when its embedded 32-bit IPv4 suffix is [`AddressKind::Public`]
///   (blocking NAT64-wrapped private/loopback/benchmark IPv4 such as `64:ff9b::c0a8:1`).
pub fn is_tun_or_nat64_domain_ip(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            a == 198 && (b == 18 || b == 19)
        }
        IpAddr::V6(ip) => {
            let [a, b, c, d, e, f, g, h] = ip.segments();
            if a == 0x2001 && b == 0x0002 && c == 0 {
                return true;
            }
            if a == 0xfc00 && (b & 0xc000) == 0 {
                return true;
            }
            if a == 0x0064 && b == 0xff9b && c == 0 && d == 0 && e == 0 && f == 0 {
                let embedded = Ipv4Addr::from((u32::from(g) << 16) | u32::from(h));
                return address_kind(IpAddr::V4(embedded)) == AddressKind::Public;
            }
            false
        }
    }
}

/// Returns `true` if `address` is globally routable or an allowed TUN/NAT64 domain IP.
pub fn is_public_or_tun_domain_ip(address: IpAddr) -> bool {
    address_kind(address) == AddressKind::Public || is_tun_or_nat64_domain_ip(address)
}

#[cfg(test)]
mod tests {
    use super::{AddressKind, address_kind, is_public_or_tun_domain_ip, is_tun_or_nat64_domain_ip};
    use std::net::IpAddr;

    #[test]
    fn tun_fake_ip_and_public_nat64_are_permitted_only_for_domains_not_literals() {
        for tun_ip in [
            "198.18.0.1",
            "198.19.255.254",
            "2001:2::1",
            "fc00::1",
            "fc00:3fff::abcd",
            "64:ff9b::101:101",
        ] {
            let ip: IpAddr = tun_ip.parse().unwrap();
            assert_ne!(
                address_kind(ip),
                AddressKind::Public,
                "raw literal {tun_ip} must stay non-Public"
            );
            assert!(is_tun_or_nat64_domain_ip(ip), "{tun_ip}");
            assert!(is_public_or_tun_domain_ip(ip), "{tun_ip}");
        }

        for denied in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.1.1",
            "100.64.1.2",
            "169.254.169.254",
            "::1",
            "fe80::1",
            "fd00::1",
            "fd00:ec2::254",
            "fc00:4000::1",
            "64:ff9b::c0a8:1",
            "64:ff9b::7f00:1",
            "64:ff9b::c612:1",
            "2001:db8::1",
        ] {
            let ip: IpAddr = denied.parse().unwrap();
            assert!(!is_tun_or_nat64_domain_ip(ip), "must deny {denied}");
            assert!(!is_public_or_tun_domain_ip(ip), "must deny {denied}");
        }
    }
}
