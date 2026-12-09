// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Live checks for the manager helpers against a real gobgpd. Ignored by
//! default; set `OXIDNS_GOBGP_TEST_ADDR` and run with `--ignored`.

use std::net::IpAddr;
use std::time::Duration;

use super::config::{self, BgpRouteConfig};
use super::lease::LeaseTable;
use crate::config::types::PluginConfig;
use crate::plugin::executor::gobgp::client::GobgpClient;
use crate::plugin::executor::gobgp::observe::{Observation, ObservedAddr};
use crate::plugin::executor::gobgp::path::{host_route, withdraw};
use crate::plugin::executor::gobgp::proto::Family;
use crate::plugin::executor::gobgp::rib;

const NEXTHOP: &str = "192.0.2.254";

fn config_for(tag: &str) -> Option<BgpRouteConfig> {
    let address = std::env::var("OXIDNS_GOBGP_TEST_ADDR").ok()?;
    let yaml = format!("address: {address}\ncommunity: \"65001:100\"\nnexthop4: {NEXTHOP}\n");
    let plugin = PluginConfig {
        tag: tag.to_string(),
        plugin_type: "bgp_route".to_string(),
        args: Some(serde_yaml_ng::from_str(&yaml).expect("yaml")),
    };
    config::parse(&plugin).ok()
}

async fn client() -> Option<GobgpClient> {
    let address = std::env::var("OXIDNS_GOBGP_TEST_ADDR").ok()?;
    GobgpClient::connect(&address, Duration::from_secs(5), Duration::from_secs(10))
        .await
        .ok()
}

fn observation(domain: &str, addresses: &[&str]) -> Observation {
    Observation {
        domain: domain.to_string(),
        addrs: addresses
            .iter()
            .map(|raw| ObservedAddr {
                addr: raw.parse::<IpAddr>().expect("ip"),
                ttl: 300,
            })
            .collect(),
    }
}

async fn present(client: &GobgpClient, prefix: &str) -> bool {
    client
        .list_paths(Family::ipv4_unicast())
        .await
        .expect("list")
        .iter()
        .any(|destination| destination.prefix == prefix)
}

#[tokio::test]
#[ignore = "requires OXIDNS_GOBGP_TEST_ADDR"]
async fn live_batch_apply_and_withdraw() {
    let (Some(config), Some(client)) = (config_for("live_batch"), client().await) else {
        return;
    };
    let addresses: Vec<IpAddr> = ["203.0.113.61", "203.0.113.62", "203.0.113.63"]
        .iter()
        .filter_map(|raw| raw.parse().ok())
        .collect();

    let adds: Vec<_> = addresses
        .iter()
        .map(|address| host_route(*address, NEXTHOP, config.community, config.identifier))
        .collect();
    client.apply_paths(adds).await.expect("batch add");
    for address in &addresses {
        assert!(present(&client, &format!("{address}/32")).await);
    }

    let withdraws: Vec<_> = addresses
        .iter()
        .map(|address| withdraw(*address, config.identifier))
        .collect();
    client.apply_paths(withdraws).await.expect("batch withdraw");
    for address in &addresses {
        assert!(!present(&client, &format!("{address}/32")).await);
    }
}

/// A prefix installed by another instance must not be re-added by ours.
#[tokio::test]
#[ignore = "requires OXIDNS_GOBGP_TEST_ADDR"]
async fn live_shared_prefix_does_not_ping_pong() {
    let (Some(mut config), Some(client)) = (config_for("live_shared"), client().await) else {
        return;
    };
    let other = config.identifier.wrapping_add(1);
    config.recognized.push(other);
    let address: IpAddr = "203.0.113.71".parse().expect("ip");

    client
        .apply_paths(vec![host_route(address, NEXTHOP, config.community, other)])
        .await
        .expect("other instance writes the prefix");

    let actual = client
        .list_paths(Family::ipv4_unicast())
        .await
        .expect("list");
    let mut desired = std::collections::BTreeSet::new();
    desired.insert(address);
    let recognized: std::collections::HashSet<u32> = config.recognized.iter().copied().collect();
    let plan = rib::plan(&desired, &actual, config.identifier, &recognized);
    assert!(
        plan.is_empty(),
        "shared prefix must not be re-added: {plan:?}"
    );

    client
        .apply_paths(vec![withdraw(address, other)])
        .await
        .expect("cleanup");
}

/// TTL expiry must drop the lease and leave no residue.
#[tokio::test]
#[ignore = "requires OXIDNS_GOBGP_TEST_ADDR"]
async fn live_lease_expiry_withdraws() {
    let Some(config) = config_for("live_expiry") else {
        return;
    };
    let mut leases = LeaseTable::new();
    leases.apply(
        &observation("expiry.example", &["203.0.113.81"]),
        config.ttl,
        1_000,
    );
    assert_eq!(leases.desired().len(), 1);
    assert_eq!(
        leases.expire(u64::MAX / 2),
        vec!["203.0.113.81".parse::<IpAddr>().expect("ip")]
    );
    assert!(leases.desired().is_empty());
}
