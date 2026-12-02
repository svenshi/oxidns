// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io;
use std::net::IpAddr;

use tokio::sync::Semaphore;

use super::{Network, output, parse_addresses};

// A timed-out async discovery cannot cancel an active blocking CF call.
static IPV6_DISCOVERY: Semaphore = Semaphore::const_new(1);

pub(super) async fn discover() -> io::Result<Network> {
    let (route4, route6, local) = tokio::join!(
        output("/sbin/route", &["-n", "get", "-inet", "default"]),
        output("/sbin/route", &["-n", "get", "-inet6", "default"]),
        output("/sbin/ifconfig", &[]),
    );
    let route4 = route4.unwrap_or_default();
    let route6 = route6.unwrap_or_default();
    let gateways = [
        field(&route4, "gateway:")
            .and_then(|value| value.parse().ok())
            .filter(IpAddr::is_ipv4),
        field(&route6, "gateway:")
            .and_then(|value| value.parse().ok())
            .filter(IpAddr::is_ipv6),
    ];
    let (dns4, dns6) = tokio::join!(
        async {
            let Some(interface) = route_interface(&route4) else {
                return Vec::new();
            };
            output(
                "/usr/sbin/ipconfig",
                &["getoption", interface, "domain_name_server"],
            )
            .await
            .map(|value| {
                parse_addresses(&value)
                    .into_iter()
                    .filter(IpAddr::is_ipv4)
                    .collect()
            })
            .unwrap_or_default()
        },
        async {
            let Some(interface) = route_interface(&route6) else {
                return Vec::new();
            };
            let interface = interface.to_owned();
            let permit = IPV6_DISCOVERY
                .acquire()
                .await
                .expect("static semaphore is never closed");
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                monitor::ipv6_dns(&interface)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
        },
    );
    Ok((
        dns4.into_iter().chain(dns6).collect(),
        gateways,
        local_addresses(&local?),
    ))
}

fn route_interface(route: &str) -> Option<&str> {
    field(route, "interface:").filter(|interface| {
        !interface.is_empty()
            && interface
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn local_addresses(status: &str) -> Vec<IpAddr> {
    status
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            match fields.next()? {
                "inet" => fields.next()?.parse().ok().map(IpAddr::V4),
                "inet6" => fields
                    .next()?
                    .split('%')
                    .next()?
                    .parse()
                    .ok()
                    .map(IpAddr::V6),
                _ => None,
            }
        })
        .collect()
}

fn field<'a>(route: &'a str, key: &str) -> Option<&'a str> {
    route
        .lines()
        .find_map(|line| line.trim().strip_prefix(key).map(str::trim))
}

#[path = "macos_monitor.rs"]
mod monitor;
pub(crate) use monitor::Monitor;
