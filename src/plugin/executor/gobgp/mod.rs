// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! GoBGP integration shared by the `bgp_route` executor.
//!
//! Layout:
//! - [`proto`]: hand-written prost schema subset of the GoBGP gRPC API.
//! - [`client`]: gRPC transport (`AddPath` / `DeletePath` / `ListPath`).
//! - [`community`]: community encoding.
//! - [`path`]: path construction and the ownership identifier.
//! - [`observe`]: extraction of answer addresses from a DNS exchange.
//! - [`rib`]: reconcile planning against the live RIB.

pub(crate) mod client;
pub(crate) mod community;
pub(crate) mod observe;
pub(crate) mod path;
pub(crate) mod proto;
pub(crate) mod rib;

#[cfg(test)]
mod live;
