// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Live checks against a real gobgpd. Ignored by default; set
//! `OXIDNS_GOBGP_TEST_ADDR` and run with `--ignored`.

use std::net::IpAddr;
use std::time::Duration;

use super::client::GobgpClient;
use super::community::encode;
use super::path::{host_route, owner_identifier, withdraw};
use super::proto::Family;

async fn test_client() -> Option<GobgpClient> {
    let address = std::env::var("OXIDNS_GOBGP_TEST_ADDR").ok()?;
    Some(
        GobgpClient::connect(&address, Duration::from_secs(5), Duration::from_secs(10))
            .await
            .ok()?,
    )
}

fn addr(raw: &str) -> IpAddr {
    raw.parse().expect("ip")
}

async fn present(client: &GobgpClient, family: Family, prefix: &str) -> bool {
    client
        .list_paths(family)
        .await
        .expect("list paths")
        .iter()
        .any(|destination| destination.prefix == prefix)
}

#[tokio::test]
#[ignore = "requires OXIDNS_GOBGP_TEST_ADDR"]
async fn live_add_list_withdraw() {
    let Some(client) = test_client().await else {
        return;
    };
    let identifier = owner_identifier("live_v4");
    let ip = addr("203.0.113.7");

    client
        .add_path(host_route(
            ip,
            "192.0.2.254",
            Some(encode("65001:100").unwrap()),
            identifier,
        ))
        .await
        .expect("add path");
    assert!(present(&client, Family::ipv4_unicast(), "203.0.113.7/32").await);

    client
        .delete_path(Family::ipv4_unicast(), withdraw(ip, identifier))
        .await
        .expect("withdraw");
    assert!(!present(&client, Family::ipv4_unicast(), "203.0.113.7/32").await);
}

#[tokio::test]
#[ignore = "requires OXIDNS_GOBGP_TEST_ADDR"]
async fn live_ipv6_uses_mp_reach() {
    let Some(client) = test_client().await else {
        return;
    };
    let identifier = owner_identifier("live_v6");
    let ip = addr("2001:db8::1");

    client
        .add_path(host_route(ip, "2001:db8::ffff", None, identifier))
        .await
        .expect("add path");
    assert!(
        present(&client, Family::ipv6_unicast(), "2001:db8::1/128").await,
        "ipv6 path must be accepted via MP_REACH"
    );

    client
        .delete_path(Family::ipv6_unicast(), withdraw(ip, identifier))
        .await
        .expect("withdraw");
    assert!(!present(&client, Family::ipv6_unicast(), "2001:db8::1/128").await);
}
