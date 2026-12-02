// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io;
use std::net::IpAddr;

use tokio::sync::Semaphore;

use super::{COMMAND_TIMEOUT, DnsRead, Network, checked_stdout, command_output, output};

// One blocking call per family; a stuck IPv6 read must not starve IPv4.
static IPV4_DISCOVERY: Semaphore = Semaphore::const_new(1);
static IPV6_DISCOVERY: Semaphore = Semaphore::const_new(1);

pub(super) async fn discover() -> io::Result<Network> {
    let ((dns4, gateway4), (dns6, gateway6), local) = tokio::join!(
        discover_family("-inet"),
        discover_family("-inet6"),
        output("/sbin/ifconfig", &[]),
    );
    Ok(([dns4, dns6], [gateway4, gateway6], local_addresses(&local?)))
}

async fn discover_family(family: &str) -> (DnsRead, Option<IpAddr>) {
    let route = match command_output("/sbin/route", &["-n", "get", family, "default"])
        .await
        .and_then(read_route)
    {
        Ok(Some(route)) => route,
        Ok(None) => return (DnsRead::Observed(Vec::new()), None),
        Err(_) => return (DnsRead::Unavailable(Vec::new()), None),
    };
    let ipv6 = family == "-inet6";
    let gateway = field(&route, "gateway:")
        .and_then(|value| value.parse().ok())
        .filter(|ip: &IpAddr| ip.is_ipv6() == ipv6);
    let Some(interface) = route_interface(&route) else {
        return (DnsRead::Unavailable(Vec::new()), None);
    };
    let limit = if ipv6 {
        &IPV6_DISCOVERY
    } else {
        &IPV4_DISCOVERY
    };
    let interface = interface.to_owned();
    let result = tokio::time::timeout(COMMAND_TIMEOUT, async {
        let permit = limit
            .acquire()
            .await
            .expect("static semaphore is never closed");
        // A detached blocking call keeps its permit until it exits.
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if ipv6 {
                monitor::ipv6_dns(&interface)
            } else {
                monitor::ipv4_dns(&interface).map(DnsRead::Observed)
            }
        })
        .await
        .map_err(io::Error::other)?
    })
    .await
    .map_err(io::Error::other)
    .and_then(|result| result);
    (DnsRead::from_read(result), gateway)
}

fn read_route(result: std::process::Output) -> io::Result<Option<String>> {
    let stderr = String::from_utf8_lossy(&result.stderr);
    // Apple's route prints the kernel's ESRCH as "not in table" on the
    // write path, or "message indicates error 3" in the returned GET.
    if stderr.lines().any(|line| {
        line == "route: writing to routing socket: not in table"
            || line == "route: message indicates error 3: No such process"
    }) {
        return Ok(None);
    }
    if !stderr.is_empty() {
        return Err(io::Error::other("could not read default route"));
    }
    checked_stdout(result).map(Some)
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
