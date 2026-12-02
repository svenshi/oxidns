// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io;
use std::net::{IpAddr, Ipv6Addr};

#[path = "linux_netlink.rs"]
mod netlink;
pub(crate) use netlink::Monitor;

use super::{Network, output, parse_addresses};

pub(super) async fn discover() -> io::Result<Network> {
    let (local, route4, route6) = tokio::join!(
        netlink::local_addresses(),
        netlink::default_route(libc::AF_INET as u8),
        netlink::default_route(libc::AF_INET6 as u8),
    );
    let local = local?;
    let route4 = route4.unwrap_or_else(|error| {
        tracing::debug!(%error, "IPv4 default route discovery failed");
        None
    });
    let route6 = route6.unwrap_or_else(|error| {
        tracing::debug!(%error, "IPv6 default route discovery failed");
        None
    });
    let (mut dns, v6) = tokio::join!(discover_v4(route4.as_ref()), discover_v6(route6.as_ref()));
    dns.extend(v6);
    let gateways = [
        route4.and_then(|r| r.gateway),
        route6.and_then(|r| r.gateway),
    ];
    Ok((dns, gateways, local))
}

async fn discover_v4(route: Option<&netlink::Route>) -> Vec<IpAddr> {
    let Some(route) = route else {
        return Vec::new();
    };
    // Retain the original DHCPv4 behavior, not effective IP4.DNS.
    let lease_path = format!("/run/systemd/netif/leases/{}", route.ifindex);
    let (nm, networkd) = tokio::join!(
        nm_lease(route.ifindex, "DHCP4.OPTION", "domain_name_servers"),
        tokio::fs::read_to_string(lease_path),
    );
    let mut dns = nm;
    dns.retain(IpAddr::is_ipv4);
    if dns.is_empty()
        && let Ok(lease) = networkd
    {
        dns = networkd_dns(&lease);
    }
    dns
}

async fn discover_v6(route: Option<&netlink::Route>) -> Vec<IpAddr> {
    let Some(route) = route else {
        return Vec::new();
    };
    let index = route.ifindex.to_string();
    let networkctl = ["--json=short", "status", &index];
    let (mut dns, networkd) = tokio::join!(
        nm_lease(route.ifindex, "DHCP6.OPTION", "dhcp6_name_servers"),
        output("networkctl", &networkctl),
    );
    if let Ok(text) = networkd {
        dns.extend(networkd_ipv6_dns(&text, route.ifindex));
    }
    dns.retain(IpAddr::is_ipv6);
    dns
}

async fn nm_lease(ifindex: u32, field: &str, option: &str) -> Vec<IpAddr> {
    let Some(name) = netlink::interface_name(ifindex).filter(|name| !name.starts_with('-')) else {
        return Vec::new();
    };
    output("nmcli", &["-e", "no", "-g", field, "device", "show", &name])
        .await
        .map(|text| nm_option(&text, option))
        .unwrap_or_default()
}

fn nm_option(options: &str, name: &str) -> Vec<IpAddr> {
    // Depending on nmcli's output mode, array items are delimited by newlines
    // or pipes.
    options
        .split(['\n', '|'])
        .filter_map(|option| option.trim().split_once('='))
        .filter(|(key, _)| key.trim() == name)
        .flat_map(|(_, value)| parse_addresses(value))
        .collect()
}

fn networkd_dns(lease: &str) -> Vec<IpAddr> {
    lease
        .lines()
        .filter_map(|line| line.strip_prefix("DNS="))
        .flat_map(parse_addresses)
        .filter(IpAddr::is_ipv4)
        .collect()
}

fn networkd_ipv6_dns(output: &str, ifindex: u32) -> Vec<IpAddr> {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(output) else {
        return Vec::new();
    };
    let Some(link) = root
        .get("Interfaces")
        .and_then(|items| items.as_array())
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["Index"].as_u64() == Some(ifindex.into()))
        })
        .or_else(|| (root["Index"].as_u64() == Some(ifindex.into())).then_some(&root))
    else {
        return Vec::new();
    };
    link["DNS"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            if !matches!(entry["ConfigSource"].as_str(), Some("DHCPv6" | "NDisc"))
                || entry["Family"].as_u64() != Some(10)
            {
                return None;
            }
            let bytes = serde_json::from_value::<[u8; 16]>(entry["Address"].clone()).ok()?;
            Some(Ipv6Addr::from(bytes).into())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networkd_extracts_ra_and_dhcpv6_on_selected_interface_only() {
        let text = r#"{"Interfaces":[{"Index":2,"DNS":[
            {"Family":10,"Address":[253,0,0,0,0,0,0,0,0,0,0,0,0,0,0,53],"ConfigSource":"NDisc"},
            {"Family":10,"Address":[253,0,0,0,0,0,0,0,0,0,0,0,0,0,0,54],"ConfigSource":"DHCPv6"},
            {"Family":10,"Address":[253,0,0,0,0,0,0,0,0,0,0,0,0,0,0,56],"ConfigSource":"static"},
            {"Family":10,"Address":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1],"ConfigSource":"runtime"},
            {"Family":2,"Address":[192,0,2,1],"ConfigSource":"DHCPv4"}]},
            {"Index":3,"DNS":[]}]}"#;
        assert_eq!(
            networkd_ipv6_dns(text, 2),
            parse_addresses("fd00::35 fd00::36")
        );
        assert!(networkd_ipv6_dns(text, 3).is_empty());
        assert!(networkd_ipv6_dns(text, 4).is_empty());
    }

    #[test]
    fn lease_options_are_separate_by_family() {
        assert_eq!(
            nm_option(
                "dhcp6_name_servers = fd00::53 fd00::54 | dhcp6_domain_search = lab",
                "dhcp6_name_servers"
            ),
            parse_addresses("fd00::53 fd00::54")
        );
        assert_eq!(
            networkd_dns("DNS=192.0.2.1 fd00::53"),
            parse_addresses("192.0.2.1")
        );
    }
}
