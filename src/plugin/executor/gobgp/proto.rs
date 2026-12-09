// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Hand-written subset of the GoBGP gRPC API schema.
//!
//! Mirrors `proto/api/{gobgp,nlri,attribute,common}.proto` from GoBGP v4.3.0.
//! GoBGP v4 models `Path.nlri` and `Path.pattrs` as explicit `oneof` wrappers
//! rather than `google.protobuf.Any`, so no `Any` packing is required on the
//! wire.
//!
//! Only the messages needed by the `bgp_route` executor are declared. prost
//! skips unknown fields and unknown oneof arms, so a response carrying richer
//! NLRI or attribute types still decodes into these structs.

// --- common.proto ---------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, ::prost::Enumeration)]
#[repr(i32)]
pub(crate) enum TableType {
    Unspecified = 0,
    Global = 1,
    Local = 2,
    AdjIn = 3,
    AdjOut = 4,
    Vrf = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, ::prost::Enumeration)]
#[repr(i32)]
pub(crate) enum Afi {
    Unspecified = 0,
    Ip = 1,
    Ip6 = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, ::prost::Enumeration)]
#[repr(i32)]
pub(crate) enum Safi {
    Unspecified = 0,
    Unicast = 1,
    Multicast = 2,
}

#[derive(Clone, Copy, PartialEq, ::prost::Message)]
pub(crate) struct Family {
    #[prost(enumeration = "Afi", tag = "1")]
    pub(crate) afi: i32,
    #[prost(enumeration = "Safi", tag = "2")]
    pub(crate) safi: i32,
}

impl Family {
    pub(crate) fn ipv4_unicast() -> Self {
        Self {
            afi: Afi::Ip as i32,
            safi: Safi::Unicast as i32,
        }
    }

    pub(crate) fn ipv6_unicast() -> Self {
        Self {
            afi: Afi::Ip6 as i32,
            safi: Safi::Unicast as i32,
        }
    }
}

// --- nlri.proto -----------------------------------------------------------

/// `IPAddressPrefix` — NLRI for AFI=1/2, SAFI=1 (unicast).
#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct IpAddressPrefix {
    #[prost(uint32, tag = "1")]
    pub(crate) prefix_len: u32,
    #[prost(string, tag = "2")]
    pub(crate) prefix: String,
}

/// NLRI wrapper. Only the unicast `prefix` arm is declared.
#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct Nlri {
    #[prost(oneof = "nlri::NlriArm", tags = "1")]
    pub(crate) nlri: Option<nlri::NlriArm>,
}

pub(crate) mod nlri {
    #[derive(Clone, PartialEq, ::prost::Oneof)]
    pub(crate) enum NlriArm {
        #[prost(message, tag = "1")]
        Prefix(super::IpAddressPrefix),
    }
}

impl Nlri {
    /// Unicast prefix NLRI, e.g. `10.0.0.1/32`.
    pub(crate) fn prefix(address: &str, prefix_len: u32) -> Self {
        Self {
            nlri: Some(nlri::NlriArm::Prefix(IpAddressPrefix {
                prefix_len,
                prefix: address.to_string(),
            })),
        }
    }

    /// Extract the unicast prefix, if this NLRI is one.
    pub(crate) fn as_prefix(&self) -> Option<&IpAddressPrefix> {
        match self.nlri.as_ref()? {
            nlri::NlriArm::Prefix(p) => Some(p),
        }
    }
}

// --- attribute.proto ------------------------------------------------------

#[derive(Clone, Copy, PartialEq, ::prost::Message)]
pub(crate) struct OriginAttribute {
    #[prost(uint32, tag = "1")]
    pub(crate) origin: u32,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct NextHopAttribute {
    #[prost(string, tag = "1")]
    pub(crate) next_hop: String,
}

#[derive(Clone, Copy, PartialEq, ::prost::Message)]
pub(crate) struct MultiExitDiscAttribute {
    #[prost(uint32, tag = "1")]
    pub(crate) med: u32,
}

#[derive(Clone, Copy, PartialEq, ::prost::Message)]
pub(crate) struct LocalPrefAttribute {
    #[prost(uint32, tag = "1")]
    pub(crate) local_pref: u32,
}

/// Each entry is the 4-byte community encoded as a big-endian `uint32`
/// (`65001:100` -> `65001 << 16 | 100`).
#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct CommunitiesAttribute {
    #[prost(uint32, repeated, tag = "1")]
    pub(crate) communities: Vec<u32>,
}

/// IPv6 next hops and other AFI/SAFI-qualified NLRIs travel here; the plain
/// `NextHopAttribute` is IPv4 only.
#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct MpReachNlriAttribute {
    #[prost(message, optional, tag = "1")]
    pub(crate) family: Option<Family>,
    #[prost(string, repeated, tag = "2")]
    pub(crate) next_hops: Vec<String>,
    #[prost(message, repeated, tag = "3")]
    pub(crate) nlris: Vec<Nlri>,
}

/// Attribute wrapper. Only the arms the executor reads or writes are declared.
#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct Attribute {
    #[prost(oneof = "attribute::Attr", tags = "2, 4, 5, 6, 9, 12")]
    pub(crate) attr: Option<attribute::Attr>,
}

pub(crate) mod attribute {
    #[derive(Clone, PartialEq, ::prost::Oneof)]
    pub(crate) enum Attr {
        #[prost(message, tag = "2")]
        Origin(super::OriginAttribute),
        #[prost(message, tag = "4")]
        NextHop(super::NextHopAttribute),
        #[prost(message, tag = "5")]
        MultiExitDisc(super::MultiExitDiscAttribute),
        #[prost(message, tag = "6")]
        LocalPref(super::LocalPrefAttribute),
        #[prost(message, tag = "9")]
        Communities(super::CommunitiesAttribute),
        #[prost(message, tag = "12")]
        MpReach(super::MpReachNlriAttribute),
    }
}

// --- gobgp.proto ----------------------------------------------------------

#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct Path {
    #[prost(message, optional, tag = "1")]
    pub(crate) nlri: Option<Nlri>,
    #[prost(message, repeated, tag = "2")]
    pub(crate) pattrs: Vec<Attribute>,
    #[prost(bool, tag = "4")]
    pub(crate) best: bool,
    #[prost(bool, tag = "5")]
    pub(crate) is_withdraw: bool,
    #[prost(message, optional, tag = "9")]
    pub(crate) family: Option<Family>,
    /// Set by GoBGP on paths installed through `AddPath`; usable as a precise
    /// delete handle.
    #[prost(bytes = "vec", tag = "16")]
    pub(crate) uuid: Vec<u8>,
    /// Add-Path identifier. GoBGP carries it into the table, so it can also act
    /// as an ownership tag when no community is configured.
    #[prost(uint32, tag = "18")]
    pub(crate) identifier: u32,
    #[prost(uint32, tag = "19")]
    pub(crate) local_identifier: u32,
}

impl Path {
    /// Communities advertised on this path, if any.
    #[cfg(test)]
    pub(crate) fn communities(&self) -> Option<&[u32]> {
        self.pattrs
            .iter()
            .find_map(|attr| match attr.attr.as_ref()? {
                attribute::Attr::Communities(c) => Some(c.communities.as_slice()),
                _ => None,
            })
    }

    /// Dotted/compressed prefix string (`10.0.0.1/32`).
    pub(crate) fn prefix_string(&self) -> Option<String> {
        let prefix = self.nlri.as_ref()?.as_prefix()?;
        Some(format!("{}/{}", prefix.prefix, prefix.prefix_len))
    }
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct Destination {
    #[prost(string, tag = "1")]
    pub(crate) prefix: String,
    #[prost(message, repeated, tag = "2")]
    pub(crate) paths: Vec<Path>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct AddPathRequest {
    #[prost(enumeration = "TableType", tag = "1")]
    pub(crate) table_type: i32,
    #[prost(string, tag = "2")]
    pub(crate) vrf_id: String,
    #[prost(message, optional, tag = "3")]
    pub(crate) path: Option<Path>,
}

#[cfg(test)]
#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct AddPathResponse {
    #[prost(bytes = "vec", tag = "1")]
    pub(crate) uuid: Vec<u8>,
}

/// Client-streaming batch install. One message can carry many paths, and a path
/// with `is_withdraw` set is processed as a withdrawal, so a single stream can
/// repair both directions of a reconcile pass.
#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct AddPathStreamRequest {
    #[prost(enumeration = "TableType", tag = "1")]
    pub(crate) table_type: i32,
    #[prost(string, tag = "2")]
    pub(crate) vrf_id: String,
    #[prost(message, repeated, tag = "3")]
    pub(crate) paths: Vec<Path>,
}

#[derive(Clone, Copy, PartialEq, ::prost::Message)]
pub(crate) struct AddPathStreamResponse {}

#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct DeletePathRequest {
    #[prost(enumeration = "TableType", tag = "1")]
    pub(crate) table_type: i32,
    #[prost(string, tag = "2")]
    pub(crate) vrf_id: String,
    #[prost(message, optional, tag = "3")]
    pub(crate) family: Option<Family>,
    #[prost(message, optional, tag = "4")]
    pub(crate) path: Option<Path>,
    #[prost(bytes = "vec", tag = "5")]
    pub(crate) uuid: Vec<u8>,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, ::prost::Message)]
pub(crate) struct DeletePathResponse {}

#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct ListPathRequest {
    #[prost(enumeration = "TableType", tag = "1")]
    pub(crate) table_type: i32,
    #[prost(string, tag = "2")]
    pub(crate) name: String,
    #[prost(message, optional, tag = "3")]
    pub(crate) family: Option<Family>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub(crate) struct ListPathResponse {
    #[prost(message, optional, tag = "1")]
    pub(crate) destination: Option<Destination>,
}
