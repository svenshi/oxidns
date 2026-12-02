// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::process::Stdio;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout};

use super::{Network, output, parse_addresses};

#[derive(Deserialize)]
struct Route {
    dev: Option<String>,
    gateway: Option<IpAddr>,
    #[serde(default)]
    metric: u32,
    #[serde(default)]
    flags: Vec<String>,
    #[serde(rename = "type")]
    route_type: Option<String>,
}

#[derive(Deserialize)]
struct Interface {
    ifindex: u32,
    ifname: String,
    #[serde(default)]
    addr_info: Vec<Address>,
}

#[derive(Deserialize)]
struct Address {
    local: IpAddr,
}

pub(super) async fn discover() -> io::Result<Network> {
    let (ifaces, route4, route6) = tokio::join!(
        output("ip", &["-j", "addr", "show"]),
        default_route("-4"),
        default_route("-6"),
    );
    let interfaces: Vec<Interface> = serde_json::from_str(&ifaces?)?;
    let (v4, v6) = tokio::join!(
        discover_v4(&interfaces, route4.as_ref()),
        discover_v6(&interfaces, route6.as_ref()),
    );
    let (mut dns, gateway) = v4;
    dns.extend(v6);
    let local = interfaces
        .iter()
        .flat_map(|iface| iface.addr_info.iter().map(|addr| addr.local))
        .collect();
    Ok((dns, gateway, local))
}

async fn default_route(family: &str) -> Option<Route> {
    let text = output("ip", &["-j", family, "route", "show", "default"])
        .await
        .ok()?;
    // IPv6 gateways are intentionally not consumed, so parse just the
    // selected route's interface and ignore its gateway if not IPv4.
    let routes: Vec<Route> = serde_json::from_str(&text).ok()?;
    routes
        .into_iter()
        .filter(|route| {
            route.dev.is_some()
                && route
                    .route_type
                    .as_deref()
                    .is_none_or(|kind| kind == "unicast")
                && !route.flags.iter().any(|flag| flag == "linkdown")
        })
        .min_by_key(|route| route.metric)
}

fn find_interface<'a>(interfaces: &'a [Interface], route: &Route) -> Option<&'a Interface> {
    interfaces
        .iter()
        .find(|iface| Some(iface.ifname.as_str()) == route.dev.as_deref())
}

async fn discover_v4(
    interfaces: &[Interface],
    route: Option<&Route>,
) -> (Vec<IpAddr>, Option<Ipv4Addr>) {
    let Some(route) = route else {
        return Default::default();
    };
    let Some(interface) = find_interface(interfaces, route) else {
        return Default::default();
    };
    // Retain the original DHCPv4 behavior, not effective IP4.DNS.
    let lease_path = format!("/run/systemd/netif/leases/{}", interface.ifindex);
    let nm_args = ["-g", "DHCP4.OPTION", "device", "show", &interface.ifname];
    let (nm, networkd) = tokio::join!(
        output("nmcli", &nm_args),
        tokio::fs::read_to_string(lease_path),
    );
    let mut dns = nm
        .map(|text| nm_option(&text, "domain_name_servers"))
        .unwrap_or_default();
    dns.retain(IpAddr::is_ipv4);
    if dns.is_empty()
        && let Ok(lease) = networkd
    {
        dns = networkd_dns(&lease);
    }
    (
        dns,
        route.gateway.and_then(|ip| match ip {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        }),
    )
}

async fn discover_v6(interfaces: &[Interface], route: Option<&Route>) -> Vec<IpAddr> {
    let Some(route) = route else {
        return Vec::new();
    };
    let Some(interface) = find_interface(interfaces, route) else {
        return Vec::new();
    };
    let index = interface.ifindex.to_string();
    let nm_lease = [
        "-e",
        "no",
        "-g",
        "DHCP6.OPTION",
        "device",
        "show",
        &interface.ifname,
    ];
    let nm_visible = [
        "-e",
        "no",
        "-g",
        "IP6.DNS",
        "device",
        "show",
        &interface.ifname,
    ];
    let networkctl = ["--json=short", "status", &index];
    let (lease, visible, networkd) = tokio::join!(
        output("nmcli", &nm_lease),
        output("nmcli", &nm_visible),
        output("networkctl", &networkctl),
    );
    let mut dns = lease
        .map(|text| nm_option(&text, "dhcp6_name_servers"))
        .unwrap_or_default();
    if let Ok(text) = networkd {
        dns.extend(networkd_ipv6_dns(&text, interface.ifindex));
    }
    // NetworkManager does not expose RDNSS as a DHCP option. Its per-link
    // IPv6 list can expose RDNSS (and visible nonlocal IPv6 configuration).
    // Never consult global resolv.conf, and never label this list DHCP.
    if let Ok(text) = visible {
        dns.extend(parse_addresses(&text));
    }
    dns.retain(IpAddr::is_ipv6);
    dns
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

pub(crate) struct Monitor {
    _child: Child,
    events: Lines<BufReader<ChildStdout>>,
}

impl Monitor {
    pub(crate) fn new() -> io::Result<Self> {
        let mut child = super::command("ip")
            .args(["-o", "monitor", "link", "address", "route"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing ip monitor output"))?;
        Ok(Self {
            _child: child,
            events: BufReader::new(stdout).lines(),
        })
    }

    pub(crate) async fn changed(&mut self) -> io::Result<()> {
        if self.events.next_line().await?.is_some() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "ip monitor stopped",
            ))
        }
    }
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
