// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! TLS configuration for secure DNS protocols.
//!
//! Split into two halves so a build that only needs one side does not drag in
//! the other's dependencies:
//!
//! - `client` (`_tls-client`): pre-built client `ClientConfig`s for DoT / DoH /
//!   DoQ upstreams, validated against the bundled `webpki-roots`.
//! - `server` (`_tls-server`): certificate / key loading for DoT / DoH / DoQ
//!   servers and the management API.
//!
//! Both halves use the same AWS-LC crypto provider.

use std::sync::{Arc, LazyLock};

use rustls::crypto::{CryptoProvider, aws_lc_rs};

#[cfg(feature = "_tls-client")]
mod client;
#[cfg(feature = "_tls-server")]
mod server;

#[cfg(any(feature = "plugin-ros-address-list", feature = "plugin-ros-route"))]
pub(crate) use client::secure_client_config_with_additional_roots;
#[cfg(feature = "_tls-client")]
pub(crate) use client::{insecure_client_config, secure_client_config};
#[cfg(feature = "_tls-server")]
pub use server::{load_server_tls_config, load_tls_config};

static CRYPTO_PROVIDER: LazyLock<Arc<CryptoProvider>> =
    LazyLock::new(|| Arc::new(aws_lc_rs::default_provider()));

pub(crate) fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::clone(&CRYPTO_PROVIDER)
}

#[cfg(test)]
mod tests {
    use rustls::NamedGroup;

    use super::crypto_provider;

    #[test]
    fn provider_supports_hybrid_key_exchange() {
        let provider = crypto_provider();
        assert!(
            provider
                .kx_groups
                .iter()
                .any(|group| group.name() == NamedGroup::X25519MLKEM768)
        );
    }
}
