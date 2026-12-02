// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Networking primitives and protocol-facing infrastructure for OxiDNS.
//!
//! This module contains the transport and connection-building pieces that sit
//! underneath the server and upstream plugins. In the main request path, these
//! components are responsible for:
//!
//! - turning configured listen addresses into bound sockets;
//! - applying TLS settings for encrypted DNS transports;
//! - providing low-level UDP/TCP/QUIC transport helpers; and
//! - constructing pooled upstream resolvers for outbound queries.
//!
//! The intent is to keep protocol and socket handling isolated from the policy
//! pipeline (`DnsContext -> matcher / executor / provider`) while still making
//! the hot path explicit and easy to reason about.
//!
//! Submodules:
//!
//! - [`buffer_pool`]: shared reusable wire buffers for short-lived encoding and
//!   transport writes;
//! - `dial`: low-level outbound UDP/TCP/TLS/QUIC connection establishment;
//! - `ip`: shared IP address normalization helpers;
//! - [`listen`]: shared listen-address parsing helpers used by server and API
//!   entry points.
//! - [`proxy`]: outbound proxy parsing and proxy-aware TCP dialing;
//! - [`tls_config`]: TLS certificate, key, and client configuration loading for
//!   DoT, DoQ, and HTTPS-based DNS.
//! - [`transport`]: reusable transport adapters for UDP, TCP, and QUIC I/O.
//! - [`upstream`]: outbound DNS resolver construction, bootstrap resolution,
//!   and connection pooling across supported upstream protocols.
pub mod buffer_pool;
pub(crate) mod deadline;
#[cfg(feature = "plugin-dhcp-dns-servers")]
pub(crate) mod default_resolver;
pub(crate) mod dial;
#[cfg(feature = "_http-client")]
pub mod http_client;
pub(crate) mod ip;
pub mod listen;
pub(crate) mod metrics;
pub(crate) mod outbound;
pub mod proxy;
pub(crate) mod resolver;
#[cfg(any(feature = "_tls-client", feature = "_tls-server"))]
pub mod tls_config;
pub mod transport;
pub(crate) mod udp_socket;
pub mod upstream;
