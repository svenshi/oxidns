// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! `bgp_route` plugin configuration.
//!
//! `community` and each next hop are optional at the config level; a next hop
//! is only required for an address family that actually receives routes,
//! because GoBGP refuses a non-withdraw path without one.

use std::net::IpAddr;
use std::time::Duration;

use serde::Deserialize;

use crate::config::types::PluginConfig;
use crate::infra::error::{DnsError, Result};
use crate::plugin::executor::gobgp::community;
use crate::plugin::executor::gobgp::path::owner_identifier;

const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 5;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 10;
const DEFAULT_TTL: u32 = 300;
const DEFAULT_MIN_TTL: u32 = 60;
const DEFAULT_MAX_TTL: u32 = 3600;
const DEFAULT_QUEUE_CAPACITY: usize = 16_384;
const DEFAULT_RECONCILE_SECS: u64 = 300;
const DEFAULT_DOMAIN_PRUNE_SECS: u64 = 30;
const DEFAULT_WAIT_TIMEOUT_MS: u64 = 8_000;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Args {
    address: String,
    community: Option<String>,
    /// Optional provider whose domain-set membership gates lease retention.
    domain_set: Option<String>,
    nexthop4: Option<String>,
    nexthop6: Option<String>,
    connect_timeout: Option<u64>,
    request_timeout: Option<u64>,
    ttl: TtlArgs,
    snapshot: Option<String>,
    reconcile_interval: Option<String>,
    domain_prune_interval: Option<String>,
    cleanup_on_shutdown: Option<bool>,
    #[serde(rename = "async")]
    async_mode: Option<bool>,
    wait_timeout: Option<String>,
    queue_capacity: Option<usize>,
    /// Explicit ownership identifier; derived from the plugin tag when omitted.
    identifier: Option<u32>,
    /// Identifiers of every instance sharing this table. Paths carrying any of
    /// them are treated as siblings and never evicted.
    identifiers: Vec<u32>,
    persistent: PersistentArgs,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct TtlArgs {
    /// Lease used when the answer carries no TTL.
    default: Option<u32>,
    min: Option<u32>,
    max: Option<u32>,
    /// `>0` forces this lease and ignores the answer TTL.
    fixed: Option<u32>,
    /// Never expire; routes stay until explicitly withdrawn.
    persist: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct PersistentArgs {
    ips: Vec<String>,
}

/// How long an injected route stays in the RIB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TtlPolicy {
    /// No lease; withdrawn only on cleanup or reconcile.
    Persist,
    /// Ignore the answer TTL and use this value.
    Fixed(u32),
    /// Clamp the answer TTL into `[min, max]`, falling back to `default`.
    Answer { default: u32, min: u32, max: u32 },
}

impl TtlPolicy {
    /// Lease length in seconds, or `None` when the route never expires.
    pub(super) fn lease_secs(self, answer_ttl: u32) -> Option<u32> {
        match self {
            TtlPolicy::Persist => None,
            TtlPolicy::Fixed(value) => Some(value.max(1)),
            TtlPolicy::Answer { default, min, max } => {
                let base = if answer_ttl == 0 { default } else { answer_ttl };
                let floor = min.max(1);
                Some(base.clamp(floor, max.max(floor)))
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct BgpRouteConfig {
    pub(super) address: String,
    pub(super) community: Option<u32>,
    /// Provider whose domain membership gates lease retention, when set.
    pub(super) domain_set: Option<String>,
    pub(super) nexthop4: Option<String>,
    pub(super) nexthop6: Option<String>,
    pub(super) connect_timeout: Duration,
    pub(super) request_timeout: Duration,
    pub(super) ttl: TtlPolicy,
    pub(super) snapshot: Option<String>,
    pub(super) reconcile_interval: Duration,
    /// How often retained leases are re-checked against `domain_set`.
    pub(super) domain_prune_interval: Duration,
    pub(super) cleanup_on_shutdown: bool,
    pub(super) async_mode: bool,
    pub(super) wait_timeout: Duration,
    pub(super) queue_capacity: usize,
    pub(super) identifier: u32,
    /// Identifiers we treat as siblings, always including our own.
    pub(super) recognized: Vec<u32>,
    pub(super) persistent: Vec<IpAddr>,
}

impl BgpRouteConfig {
    /// Next hop for one address family, if configured.
    pub(super) fn next_hop(&self, address: IpAddr) -> Option<&str> {
        match address {
            IpAddr::V4(_) => self.nexthop4.as_deref(),
            IpAddr::V6(_) => self.nexthop6.as_deref(),
        }
    }
}

fn parse_duration_secs(raw: &str, field: &str) -> Result<u64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(DnsError::plugin(format!("bgp_route '{field}' is empty")));
    }
    let (digits, multiplier) = match raw.char_indices().last() {
        Some((at, unit)) if unit.is_ascii_alphabetic() => {
            let multiplier = match unit.to_ascii_lowercase() {
                's' => 1,
                'm' => 60,
                'h' => 3600,
                _ => {
                    return Err(DnsError::plugin(format!(
                        "bgp_route '{field}' has an unsupported unit: {raw}"
                    )));
                }
            };
            (&raw[..at], multiplier)
        }
        _ => (raw, 1),
    };
    let value: u64 = digits.trim().parse().map_err(|_| {
        DnsError::plugin(format!(
            "bgp_route '{field}' is not a valid duration: {raw}"
        ))
    })?;
    Ok(value.saturating_mul(multiplier))
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_next_hop(value: Option<String>, field: &str, want_v4: bool) -> Result<Option<String>> {
    let Some(hop) = non_empty(value) else {
        return Ok(None);
    };
    let parsed: IpAddr = hop.parse().map_err(|_| {
        DnsError::plugin(format!("bgp_route '{field}' is not an IP address: {hop}"))
    })?;
    if parsed.is_ipv4() != want_v4 {
        return Err(DnsError::plugin(format!(
            "bgp_route '{field}' has the wrong address family: {hop}"
        )));
    }
    Ok(Some(hop))
}

/// GoBGP gRPC targets must be `host:port` without a scheme. A bare host would
/// silently fall back to the scheme default port and fail to connect, so it is
/// rejected here instead.
fn validate_address(address: &str) -> Result<()> {
    if address.contains("://") {
        return Err(DnsError::plugin(format!(
            "bgp_route 'address' must not include a scheme: `{address}`"
        )));
    }
    let Some((host, port)) = address.rsplit_once(':') else {
        return Err(DnsError::plugin(format!(
            "bgp_route 'address' must be host:port (got `{address}`)"
        )));
    };
    // A bare IPv6 literal also splits on ':', so require brackets when the host
    // part is IPv6.
    if host.is_empty() || (host.matches(':').count() > 0 && !host.starts_with('[')) {
        return Err(DnsError::plugin(format!(
            "bgp_route 'address' must be host:port (got `{address}`)"
        )));
    }
    if port.parse::<u16>().is_err() {
        return Err(DnsError::plugin(format!(
            "bgp_route 'address' has an invalid port: `{address}`"
        )));
    }
    Ok(())
}

/// Resolve plugin args into a validated config.
pub(super) fn parse(plugin_config: &PluginConfig) -> Result<BgpRouteConfig> {
    let Some(args) = plugin_config.args.clone() else {
        return Err(DnsError::plugin("bgp_route plugin requires args"));
    };
    let raw = serde_yaml_ng::from_value::<Args>(args)
        .map_err(|e| DnsError::plugin(format!("failed to parse bgp_route config: {e}")))?;

    let address = non_empty(Some(raw.address))
        .ok_or_else(|| DnsError::plugin("bgp_route 'address' is required"))?;
    validate_address(&address)?;

    let community = match non_empty(raw.community) {
        Some(raw) => Some(community::encode(&raw)?),
        None => None,
    };

    let domain_set = non_empty(raw.domain_set);

    let nexthop4 = parse_next_hop(raw.nexthop4, "nexthop4", true)?;
    let nexthop6 = parse_next_hop(raw.nexthop6, "nexthop6", false)?;
    if nexthop4.is_none() && nexthop6.is_none() {
        return Err(DnsError::plugin(
            "bgp_route requires at least one of 'nexthop4' or 'nexthop6'",
        ));
    }

    let ttl = if raw.ttl.persist.unwrap_or(false) {
        TtlPolicy::Persist
    } else if let Some(fixed) = raw.ttl.fixed.filter(|v| *v > 0) {
        TtlPolicy::Fixed(fixed)
    } else {
        TtlPolicy::Answer {
            default: raw.ttl.default.unwrap_or(DEFAULT_TTL),
            min: raw.ttl.min.unwrap_or(DEFAULT_MIN_TTL),
            max: raw.ttl.max.unwrap_or(DEFAULT_MAX_TTL),
        }
    };

    let reconcile_interval = Duration::from_secs(match non_empty(raw.reconcile_interval) {
        Some(raw) => parse_duration_secs(&raw, "reconcile_interval")?,
        None => DEFAULT_RECONCILE_SECS,
    });

    let domain_prune_interval = Duration::from_secs(match non_empty(raw.domain_prune_interval) {
        Some(raw) => parse_duration_secs(&raw, "domain_prune_interval")?,
        None => DEFAULT_DOMAIN_PRUNE_SECS,
    });

    let wait_timeout = Duration::from_millis(match non_empty(raw.wait_timeout) {
        Some(raw) => parse_duration_secs(&raw, "wait_timeout")?.saturating_mul(1000),
        None => DEFAULT_WAIT_TIMEOUT_MS,
    });

    let mut persistent = Vec::new();
    for entry in raw.persistent.ips {
        let parsed: IpAddr = entry.trim().parse().map_err(|_| {
            DnsError::plugin(format!("bgp_route persistent ip is invalid: {entry}"))
        })?;
        persistent.push(parsed);
    }

    let own = raw
        .identifier
        .unwrap_or_else(|| owner_identifier(&plugin_config.tag));
    let mut recognized: Vec<u32> = Vec::new();
    for id in raw.identifiers.into_iter().chain(std::iter::once(own)) {
        if !recognized.contains(&id) {
            recognized.push(id);
        }
    }

    Ok(BgpRouteConfig {
        address,
        community,
        domain_set,
        nexthop4,
        nexthop6,
        connect_timeout: Duration::from_secs(
            raw.connect_timeout
                .unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECS)
                .max(1),
        ),
        request_timeout: Duration::from_secs(
            raw.request_timeout
                .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS)
                .max(1),
        ),
        ttl,
        snapshot: non_empty(raw.snapshot),
        reconcile_interval,
        domain_prune_interval,
        cleanup_on_shutdown: raw.cleanup_on_shutdown.unwrap_or(true),
        async_mode: raw.async_mode.unwrap_or(true),
        wait_timeout,
        queue_capacity: raw.queue_capacity.unwrap_or(DEFAULT_QUEUE_CAPACITY).max(1),
        identifier: own,
        recognized,
        persistent,
    })
}

/// Provider tag whose domain membership gates lease retention, if configured.
///
/// Read straight from the raw args so dependency analysis still sees the
/// reference when unrelated fields are invalid.
pub(super) fn domain_set_tag(plugin_config: &PluginConfig) -> Option<String> {
    plugin_config
        .args
        .clone()
        .and_then(|args| serde_yaml_ng::from_value::<Args>(args).ok())
        .and_then(|args| non_empty(args.domain_set))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_yaml(raw: &str) -> Result<BgpRouteConfig> {
        let config = PluginConfig {
            tag: "bgp_test".to_string(),
            plugin_type: "bgp_route".to_string(),
            args: Some(serde_yaml_ng::from_str::<serde_yaml_ng::Value>(raw).expect("yaml")),
        };
        parse(&config)
    }

    #[test]
    fn community_and_one_next_hop_are_enough() {
        let config =
            parse_yaml("address: 127.0.0.1:50051\nnexthop4: 192.0.2.254\n").expect("valid config");
        assert!(config.community.is_none());
        assert_eq!(config.nexthop4.as_deref(), Some("192.0.2.254"));
        assert!(config.nexthop6.is_none());
        assert_eq!(
            config.ttl,
            TtlPolicy::Answer {
                default: DEFAULT_TTL,
                min: DEFAULT_MIN_TTL,
                max: DEFAULT_MAX_TTL,
            }
        );
    }

    #[test]
    fn next_hop_family_is_validated() {
        assert!(parse_yaml("address: a:1\nnexthop4: 2001:db8::1\n").is_err());
        assert!(parse_yaml("address: a:1\nnexthop6: 10.0.0.1\n").is_err());
    }

    #[test]
    fn at_least_one_next_hop_is_required() {
        let err = parse_yaml("address: a:1\n").expect_err("must reject");
        assert!(err.to_string().contains("nexthop"));
    }

    #[test]
    fn ttl_persist_never_expires() {
        let config = parse_yaml("address: a:1\nnexthop4: 192.0.2.254\nttl:\n  persist: true\n")
            .expect("valid");
        assert_eq!(config.ttl.lease_secs(120), None);
    }

    #[test]
    fn ttl_answer_is_clamped() {
        let config = parse_yaml(
            "address: a:1\nnexthop4: 192.0.2.254\nttl:\n  default: 300\n  min: 60\n  max: 900\n",
        )
        .expect("valid");
        assert_eq!(config.ttl.lease_secs(10), Some(60));
        assert_eq!(config.ttl.lease_secs(5000), Some(900));
        assert_eq!(config.ttl.lease_secs(0), Some(300));
    }

    #[test]
    fn ttl_fixed_wins() {
        let config =
            parse_yaml("address: a:1\nnexthop4: 192.0.2.254\nttl:\n  fixed: 120\n").expect("valid");
        assert_eq!(config.ttl.lease_secs(9999), Some(120));
    }

    #[test]
    fn identifier_defaults_from_tag() {
        let config = parse_yaml("address: a:1\nnexthop4: 192.0.2.254\n").expect("valid");
        assert_eq!(config.identifier, owner_identifier("bgp_test"));
    }

    #[test]
    fn address_requires_host_and_port() {
        assert!(parse_yaml("address: 192.0.2.10\nnexthop4: 192.0.2.254\n").is_err());
        assert!(parse_yaml("address: 192.0.2.10:50051\nnexthop4: 192.0.2.254\n").is_ok());
        assert!(parse_yaml("address: 192.0.2.10:abc\nnexthop4: 192.0.2.254\n").is_err());
        assert!(parse_yaml("address: '[::1]:50051'\nnexthop4: 192.0.2.254\n").is_ok());
        assert!(parse_yaml("address: 2001:db8::1\nnexthop4: 192.0.2.254\n").is_err());
        assert!(parse_yaml("address: 'http://192.0.2.10:50051'\nnexthop4: 192.0.2.254\n").is_err());
    }

    #[test]
    fn recognized_identifiers_include_own() {
        let config = parse_yaml(
            "address: a:1\nnexthop4: 192.0.2.1\nidentifier: 1001\nidentifiers: [1001, 1002]\n",
        )
        .expect("valid");
        assert_eq!(config.identifier, 1001);
        assert_eq!(config.recognized, vec![1001, 1002]);
    }

    #[test]
    fn recognized_defaults_to_own_only() {
        let config = parse_yaml("address: a:1\nnexthop4: 192.0.2.1\n").expect("valid");
        assert_eq!(config.recognized, vec![config.identifier]);
    }

    #[test]
    fn durations_accept_units() {
        assert_eq!(parse_duration_secs("30s", "x").unwrap(), 30);
        assert_eq!(parse_duration_secs("10m", "x").unwrap(), 600);
        assert_eq!(parse_duration_secs("1h", "x").unwrap(), 3600);
        assert_eq!(parse_duration_secs("300", "x").unwrap(), 300);
        assert!(parse_duration_secs("5d", "x").is_err());
    }

    #[test]
    fn domain_set_is_optional_and_trimmed() {
        let config = parse_yaml("address: a:1\nnexthop4: 192.0.2.254\n").expect("valid");
        assert!(config.domain_set.is_none());

        let config =
            parse_yaml("address: a:1\nnexthop4: 192.0.2.254\ndomain_set: '  corp_domains  '\n")
                .expect("valid");
        assert_eq!(config.domain_set.as_deref(), Some("corp_domains"));

        let config =
            parse_yaml("address: a:1\nnexthop4: 192.0.2.254\ndomain_set: '   '\n").expect("valid");
        assert!(config.domain_set.is_none());
    }

    #[test]
    fn domain_prune_interval_accepts_units() {
        let config =
            parse_yaml("address: a:1\nnexthop4: 192.0.2.254\ndomain_prune_interval: 10s\n")
                .expect("valid");
        assert_eq!(config.domain_prune_interval, Duration::from_secs(10));

        let config = parse_yaml("address: a:1\nnexthop4: 192.0.2.254\ndomain_prune_interval: 2m\n")
            .expect("valid");
        assert_eq!(config.domain_prune_interval, Duration::from_secs(120));

        let config = parse_yaml("address: a:1\nnexthop4: 192.0.2.254\n").expect("valid");
        assert_eq!(
            config.domain_prune_interval,
            Duration::from_secs(DEFAULT_DOMAIN_PRUNE_SECS)
        );
    }

    #[test]
    fn dependency_tag_reads_domain_set() {
        let plugin = PluginConfig {
            tag: "bgp_test".to_string(),
            plugin_type: "bgp_route".to_string(),
            args: Some(
                serde_yaml_ng::from_str::<serde_yaml_ng::Value>(
                    "address: a:1\nnexthop4: 192.0.2.254\ndomain_set: corp_domains\n",
                )
                .expect("yaml"),
            ),
        };
        assert_eq!(domain_set_tag(&plugin).as_deref(), Some("corp_domains"));
    }
}
