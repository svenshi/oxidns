// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io;
use std::net::{IpAddr, Ipv6Addr};

#[path = "linux_netlink.rs"]
mod netlink;
pub(crate) use netlink::Monitor;

use super::{COMMAND_TIMEOUT, DnsRead, Network, checked_stdout, command_output};

pub(super) async fn discover() -> io::Result<Network> {
    let (local, (dns4, gateway4), (dns6, gateway6)) = tokio::join!(
        netlink::local_addresses(),
        discover_family(libc::AF_INET as u8, false),
        discover_family(libc::AF_INET6 as u8, true),
    );
    // The local-interface list is needed to prevent a forwarding loop.
    Ok(([dns4, dns6], [gateway4, gateway6], local?))
}

async fn discover_family(family: u8, ipv6: bool) -> (DnsRead, Option<IpAddr>) {
    let route = tokio::time::timeout(COMMAND_TIMEOUT, netlink::default_route(family))
        .await
        .map_err(io::Error::other)
        .and_then(|route| route);
    let route = match route {
        Ok(Some(route)) => route,
        Ok(None) => return (DnsRead::Observed(Vec::new()), None),
        Err(_) => return (DnsRead::Unavailable(Vec::new()), None),
    };
    let read = if ipv6 {
        discover_v6(&route).await
    } else {
        discover_v4(&route).await
    };
    (read, route.gateway)
}

async fn discover_v4(route: &netlink::Route) -> DnsRead {
    // Retain the original DHCPv4 behavior, not effective IP4.DNS.
    let lease_path = format!("/run/systemd/netif/leases/{}", route.ifindex);
    let (nm, networkd) = tokio::join!(
        nm_lease(route.ifindex, "DHCP4.OPTION", "domain_name_servers", false),
        tokio::fs::read_to_string(lease_path),
    );
    if matches!(&nm, DnsRead::Observed(addresses) if !addresses.is_empty()) {
        return nm;
    }
    let networkd = match networkd {
        Ok(lease) => DnsRead::from_read(networkd_dns(&lease)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => DnsRead::Unsupported,
        Err(_) => DnsRead::Unavailable(Vec::new()),
    };
    nm.merge(networkd)
}

async fn discover_v6(route: &netlink::Route) -> DnsRead {
    let (nm, networkd) = tokio::join!(
        nm_lease(route.ifindex, "DHCP6.OPTION", "dhcp6_name_servers", true),
        networkd_v6(route.ifindex),
    );
    nm.merge(networkd)
}

async fn nm_lease(ifindex: u32, field: &str, option: &str, ipv6: bool) -> DnsRead {
    let Some(name) = netlink::interface_name(ifindex).filter(|name| !name.starts_with('-')) else {
        return DnsRead::Unavailable(Vec::new());
    };
    match command_output("nmcli", &["-e", "no", "-g", field, "device", "show", &name]).await {
        Err(error) if error.kind() == io::ErrorKind::NotFound => DnsRead::Unsupported,
        // nmcli's documented exit code 8 means NetworkManager is not running.
        Ok(result) if result.status.code() == Some(8) => DnsRead::Unsupported,
        result => DnsRead::from_read(
            result
                .and_then(checked_stdout)
                .and_then(|text| nm_option(&text, option, ipv6)),
        ),
    }
}

async fn networkd_v6(ifindex: u32) -> DnsRead {
    let index = ifindex.to_string();
    match command_output("networkctl", &["--json=short", "status", &index]).await {
        Err(error) if error.kind() == io::ErrorKind::NotFound => DnsRead::Unsupported,
        Ok(result) if !result.status.success()
            && String::from_utf8_lossy(&result.stderr).lines().any(|line| {
                line == "Failed to connect to network service /run/systemd/netif/io.systemd.Network: No such file or directory"
                    || line == "systemd-networkd is not running, output might be incomplete."
            }) => DnsRead::Unsupported,
        result => DnsRead::from_read(result.and_then(checked_stdout).and_then(|text| {
            networkd_ipv6_dns(&text, ifindex)
        })),
    }
}

fn nm_option(options: &str, name: &str, ipv6: bool) -> io::Result<DnsRead> {
    // Depending on nmcli's output mode, array items are delimited by newlines
    // or pipes. A named option missing its separator is not an empty lease.
    let malformed = options
        .split(['\n', '|'])
        .any(|option| option.trim() == name);
    let read = dns_addresses(
        options
            .split(['\n', '|'])
            .filter_map(|option| option.trim().split_once('='))
            .filter(|(key, _)| key.trim() == name)
            .map(|(_, value)| value),
        ipv6,
    )?;
    Ok(if malformed {
        DnsRead::Unavailable(read.into_parts().0)
    } else {
        read
    })
}

fn networkd_dns(lease: &str) -> io::Result<DnsRead> {
    dns_addresses(
        lease.lines().filter_map(|line| line.strip_prefix("DNS=")),
        false,
    )
}

fn dns_addresses<'a>(values: impl Iterator<Item = &'a str>, ipv6: bool) -> io::Result<DnsRead> {
    Ok(DnsRead::from_items(
        values
            .flat_map(|value| {
                value.split(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | ';' | '{' | '}'))
            })
            .filter(|text| !text.is_empty())
            .map(|text| {
                // Ignore valid scoped IPv6 addresses, consistently with other
                // sources.
                let (ip, scope) = text.split_once('%').unwrap_or((text, ""));
                let ip = ip.parse::<IpAddr>().map_err(io::Error::other)?;
                if !scope.is_empty() && !matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local())
                {
                    return Err(io::Error::other(
                        "unexpected scope identifier in DNS option",
                    ));
                }
                Ok((ip.is_ipv6() == ipv6).then_some(ip))
            })
            .filter_map(Result::transpose),
    ))
}

fn networkd_ipv6_dns(output: &str, ifindex: u32) -> io::Result<DnsRead> {
    let root = serde_json::from_str::<serde_json::Value>(output)?;
    let link = root
        .get("Interfaces")
        .and_then(|items| items.as_array())
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["Index"].as_u64() == Some(ifindex.into()))
        })
        .or_else(|| (root["Index"].as_u64() == Some(ifindex.into())).then_some(&root))
        .ok_or_else(|| io::Error::other("missing selected interface in networkctl output"))?;
    let Some(dns) = link.get("DNS") else {
        return Ok(DnsRead::Observed(Vec::new()));
    };
    let dns = dns
        .as_array()
        .ok_or_else(|| io::Error::other("invalid networkctl DNS array"))?;
    Ok(DnsRead::from_items(dns.iter().filter_map(|entry| {
        let row = || -> io::Result<Option<IpAddr>> {
            let family = entry["Family"]
                .as_u64()
                .ok_or_else(|| io::Error::other("invalid networkctl DNS family"))?;
            if family != libc::AF_INET6 as u64 {
                return Ok(None);
            }
            let source = entry["ConfigSource"]
                .as_str()
                .ok_or_else(|| io::Error::other("unknown networkctl DNS source"))?;
            if !matches!(source, "DHCPv6" | "NDisc") {
                return Ok(None);
            }
            let bytes = serde_json::from_value::<[u8; 16]>(entry["Address"].clone())?;
            Ok(Some(Ipv6Addr::from(bytes).into()))
        };
        row().transpose()
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::network::default_resolver::parse_addresses;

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
            networkd_ipv6_dns(text, 2).unwrap().into_parts().0,
            parse_addresses("fd00::35 fd00::36")
        );
        assert!(
            networkd_ipv6_dns(text, 3)
                .unwrap()
                .into_parts()
                .0
                .is_empty()
        );
        assert!(networkd_ipv6_dns(text, 4).is_err());
    }

    #[test]
    fn lease_options_are_separate_by_family() {
        assert_eq!(
            nm_option(
                "dhcp6_name_servers = fd00::53 fd00::54 | dhcp6_domain_search = lab",
                "dhcp6_name_servers",
                true
            )
            .unwrap()
            .into_parts()
            .0,
            parse_addresses("fd00::53 fd00::54")
        );
        assert_eq!(
            networkd_dns("DNS=192.0.2.1 fd00::53")
                .unwrap()
                .into_parts()
                .0,
            parse_addresses("192.0.2.1")
        );
    }

    #[test]
    fn preserves_dns_read_failures_and_other_candidates() {
        assert!(networkd_ipv6_dns("invalid JSON", 2).is_err());
        assert_eq!(
            networkd_ipv6_dns(r#"{"Index":2,"DNS":[{"Family":10}]}"#, 2)
                .unwrap()
                .into_parts(),
            (vec![], true)
        );
        assert_eq!(
            networkd_dns("DNS=192.0.2.53 not-an-address")
                .unwrap()
                .into_parts(),
            (parse_addresses("192.0.2.53"), true)
        );
        assert_eq!(
            nm_option(
                "dhcp6_name_servers | dhcp6_name_servers=fd00::53",
                "dhcp6_name_servers",
                true
            )
            .unwrap()
            .into_parts(),
            (parse_addresses("fd00::53"), true),
        );
        assert!(
            nm_option(
                "dhcp6_name_servers=not-an-address fd00::53",
                "dhcp6_name_servers",
                true
            )
            .unwrap()
            .into_parts()
                == (parse_addresses("fd00::53"), true)
        );
        let partial =
            DnsRead::Observed(parse_addresses("fd00::53")).merge(DnsRead::Unavailable(Vec::new()));
        assert_eq!(partial.into_parts(), (parse_addresses("fd00::53"), true));
    }
}
