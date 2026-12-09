// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Construction of the BGP paths this executor installs and withdraws.
//!
//! GoBGP rejects a non-withdraw path without a valid next hop
//! (`nexthop not found`), and IPv6 next hops must travel inside
//! `MP_REACH_NLRI`. Both rules live here so callers only deal with addresses.

use std::net::IpAddr;

use super::proto::{
    self, Attribute, CommunitiesAttribute, Family, MpReachNlriAttribute, NextHopAttribute, Nlri,
    OriginAttribute, Path,
};

/// ORIGIN attribute value for IGP.
const ORIGIN_IGP: u32 = 0;

/// High half of the Add-Path identifier reserved for OxiDNS-owned paths.
pub(crate) const OWNER_NAMESPACE: u16 = 0x4F58; // "OX"

/// Stable ownership tag derived from a plugin tag.
///
/// Deterministic so a restarted instance recognises the paths it installed
/// before the restart.
pub(crate) fn owner_identifier(tag: &str) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for byte in tag.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    (u32::from(OWNER_NAMESPACE) << 16) | (hash & 0xFFFF)
}

/// Host prefix length for an address.
pub(crate) fn host_prefix_len(address: IpAddr) -> u32 {
    match address {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    }
}

pub(crate) fn family_for(address: IpAddr) -> Family {
    match address {
        IpAddr::V4(_) => Family::ipv4_unicast(),
        IpAddr::V6(_) => Family::ipv6_unicast(),
    }
}

/// Parse `1.2.3.4/32` or `2001:db8::1/128` back into an address.
pub(crate) fn parse_prefix(prefix: &str) -> Option<IpAddr> {
    let (address, _) = prefix.split_once('/')?;
    address.parse().ok()
}

/// Whether an address may be announced as a BGP host route.
///
/// Sinkhole answers (`0.0.0.0`), loopback, link-local, multicast, broadcast,
/// RFC1918 and ULA space are not valid global prefixes. Announcing them carries
/// no routing value and can make a peer reject the update or reset the session.
pub(crate) fn is_announceable(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            !v4.is_unspecified()
                && !v4.is_broadcast()
                && !v4.is_loopback()
                && !v4.is_multicast()
                && !v4.is_link_local()
                && !v4.is_private()
                // 0.0.0.0/8 "this network"
                && octets[0] != 0
                // 100.64.0.0/10 carrier-grade NAT
                && !(octets[0] == 100 && (64..=127).contains(&octets[1]))
        }
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            !v6.is_unspecified()
                && !v6.is_loopback()
                && !v6.is_multicast()
                // fc00::/7 unique local
                && (segments[0] & 0xfe00) != 0xfc00
                // fe80::/10 link local
                && (segments[0] & 0xffc0) != 0xfe80
        }
    }
}

/// A host route (`/32` or `/128`) carrying origin, optional community and the
/// family-appropriate next hop.
pub(crate) fn host_route(
    address: IpAddr,
    next_hop: &str,
    community: Option<u32>,
    identifier: u32,
) -> Path {
    let family = family_for(address);
    let nlri = Nlri::prefix(&address.to_string(), host_prefix_len(address));

    let mut pattrs = vec![Attribute {
        attr: Some(proto::attribute::Attr::Origin(OriginAttribute {
            origin: ORIGIN_IGP,
        })),
    }];

    if let Some(community) = community {
        pattrs.push(Attribute {
            attr: Some(proto::attribute::Attr::Communities(CommunitiesAttribute {
                communities: vec![community],
            })),
        });
    }

    match address {
        IpAddr::V4(_) => pattrs.push(Attribute {
            attr: Some(proto::attribute::Attr::NextHop(NextHopAttribute {
                next_hop: next_hop.to_string(),
            })),
        }),
        // IPv6 next hops are only legal inside MP_REACH_NLRI, which repeats the
        // NLRI it announces.
        IpAddr::V6(_) => pattrs.push(Attribute {
            attr: Some(proto::attribute::Attr::MpReach(MpReachNlriAttribute {
                family: Some(family),
                next_hops: vec![next_hop.to_string()],
                nlris: vec![nlri.clone()],
            })),
        }),
    }

    Path {
        nlri: Some(nlri),
        pattrs,
        best: false,
        is_withdraw: false,
        family: Some(family),
        uuid: Vec::new(),
        identifier,
        local_identifier: 0,
    }
}

/// A withdraw for one host route.
///
/// GoBGP skips the next-hop check on withdrawals and matches on
/// NLRI + identifier, so no attributes are needed.
pub(crate) fn withdraw(address: IpAddr, identifier: u32) -> Path {
    Path {
        nlri: Some(Nlri::prefix(&address.to_string(), host_prefix_len(address))),
        pattrs: Vec::new(),
        best: false,
        is_withdraw: true,
        family: Some(family_for(address)),
        uuid: Vec::new(),
        identifier,
        local_identifier: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn is_next_hop(path: &Path) -> bool {
        path.pattrs
            .iter()
            .any(|a| matches!(a.attr, Some(proto::attribute::Attr::NextHop(_))))
    }

    fn is_mp_reach(path: &Path) -> bool {
        path.pattrs
            .iter()
            .any(|a| matches!(a.attr, Some(proto::attribute::Attr::MpReach(_))))
    }

    #[test]
    fn owner_identifier_is_stable_and_namespaced() {
        let a = owner_identifier("bgp_chatgpt");
        assert_eq!(a, owner_identifier("bgp_chatgpt"));
        assert_ne!(a, owner_identifier("bgp_corp"));
        assert_eq!((a >> 16) as u16, OWNER_NAMESPACE);
        assert_ne!(a, 0);
    }

    #[test]
    fn ipv4_host_route_uses_next_hop_attribute() {
        let path = host_route(
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            "192.0.2.254",
            Some(1),
            7,
        );
        assert_eq!(path.prefix_string().as_deref(), Some("10.0.0.1/32"));
        assert_eq!(path.identifier, 7);
        assert_eq!(path.communities(), Some(&[1u32][..]));
        assert!(is_next_hop(&path));
        assert!(!is_mp_reach(&path));
    }

    #[test]
    fn ipv6_host_route_uses_mp_reach() {
        let addr: IpAddr = "2001:db8::1".parse().expect("ipv6");
        let path = host_route(addr, "2001:db8::ffff", None, 7);
        assert_eq!(path.prefix_string().as_deref(), Some("2001:db8::1/128"));
        assert!(is_mp_reach(&path));
        assert!(!is_next_hop(&path));
    }

    #[test]
    fn community_is_optional() {
        let path = host_route(
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            "192.0.2.254",
            None,
            7,
        );
        assert!(path.communities().is_none());
    }

    #[test]
    fn withdraw_carries_no_attributes() {
        let path = withdraw(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 7);
        assert!(path.is_withdraw);
        assert!(path.pattrs.is_empty());
        assert_eq!(path.identifier, 7);
    }

    #[test]
    fn filters_non_announceable_addresses() {
        for raw in [
            "0.0.0.0",
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.1.1",
            "224.0.0.1",
            "255.255.255.255",
            "100.64.0.1",
            "::",
            "::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
        ] {
            let address: IpAddr = raw.parse().expect("ip");
            assert!(!is_announceable(address), "{raw} must not be announceable");
        }
    }

    #[test]
    fn keeps_public_and_test_net_addresses() {
        for raw in [
            "8.8.8.8",
            "198.51.100.47",
            "192.0.2.1",
            "203.0.113.7",
            "2001:db8::1",
        ] {
            let address: IpAddr = raw.parse().expect("ip");
            assert!(is_announceable(address), "{raw} should be announceable");
        }
    }

    #[test]
    fn parse_prefix_handles_both_families() {
        assert_eq!(
            parse_prefix("10.0.0.1/32"),
            Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)))
        );
        assert!(parse_prefix("2001:db8::1/128").is_some());
        assert!(parse_prefix("not-a-prefix").is_none());
    }
}
