// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Discover DNS servers on the host's default IPv4 and IPv6 networks.

use std::io;
use std::net::IpAddr;
use std::time::Duration;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use tokio::process::Command;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
const COMMAND_TIMEOUT: Duration = if cfg!(windows) {
    Duration::from_secs(5)
} else {
    Duration::from_secs(2)
};

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
// Allow the two sequential command deadlines to report their outcome before
// the outer refresh guard cancels the discovery.
pub(crate) const DISCOVERY_TIMEOUT: Duration = COMMAND_TIMEOUT
    .saturating_mul(2)
    .saturating_add(Duration::from_millis(250));

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(4);

pub(crate) const fn is_supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "macos", windows))
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
type Network = ([DnsRead; 2], [Option<IpAddr>; 2], Vec<IpAddr>);

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
enum DnsRead {
    Observed(Vec<IpAddr>),
    #[cfg(any(target_os = "linux", windows))]
    Unsupported,
    Unavailable(Vec<IpAddr>),
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
impl DnsRead {
    fn into_parts(self) -> (Vec<IpAddr>, bool) {
        match self {
            Self::Observed(addresses) => (addresses, false),
            #[cfg(any(target_os = "linux", windows))]
            Self::Unsupported => (Vec::new(), false),
            Self::Unavailable(addresses) => (addresses, true),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn from_read(read: io::Result<Self>) -> Self {
        match read {
            Ok(read) => read,
            Err(_) => Self::Unavailable(Vec::new()),
        }
    }

    fn from_items(items: impl Iterator<Item = io::Result<IpAddr>>) -> Self {
        let mut addresses = Vec::new();
        let mut incomplete = false;
        for item in items {
            match item {
                Ok(address) => addresses.push(address),
                Err(_) => incomplete = true,
            }
        }
        if incomplete {
            Self::Unavailable(addresses)
        } else {
            Self::Observed(addresses)
        }
    }

    #[cfg(target_os = "linux")]
    fn merge(self, other: Self) -> Self {
        let (mut addresses, incomplete) = self.into_parts();
        let (extra, other_incomplete) = other.into_parts();
        addresses.extend(extra);
        if incomplete || other_incomplete {
            Self::Unavailable(addresses)
        } else {
            Self::Observed(addresses)
        }
    }
}

#[derive(Default, PartialEq, Eq)]
pub(crate) struct ResolverAddresses {
    pub(crate) candidates: Vec<IpAddr>,
    pub(crate) gateways: [Option<IpAddr>; 2],
    /// Indicate a failed discovery read, not a positive observation of no DNS.
    pub(crate) dns_discovery_incomplete: [bool; 2],
}

async fn discover() -> io::Result<ResolverAddresses> {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        let (dns, gateways, local) = platform::discover().await?;
        Ok(select_servers(dns, gateways, &local))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "default_resolver is not supported",
    ))
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use platform::Monitor;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
struct Monitor;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
impl Monitor {
    pub(crate) fn new() -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "default_resolver is not supported",
        ))
    }

    pub(crate) async fn changed(&mut self) -> io::Result<()> {
        std::future::pending().await
    }
}

/// Discover system DNS while watching for changes to the default network.
pub(crate) struct DefaultResolver {
    monitor: Monitor,
}

impl DefaultResolver {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {
            monitor: Monitor::new()?,
        })
    }

    pub(crate) async fn discover() -> io::Result<ResolverAddresses> {
        discover().await
    }

    pub(crate) async fn changed(&mut self) -> io::Result<()> {
        self.monitor.changed().await
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn select_servers(
    dns: [DnsRead; 2],
    gateways: [Option<IpAddr>; 2],
    local: &[IpAddr],
) -> ResolverAddresses {
    let usable = |ip: &IpAddr| {
        !local.contains(ip)
            && match ip {
                IpAddr::V4(ip) => {
                    ip.octets()[0] != 0
                        && !ip.is_loopback()
                        && !ip.is_multicast()
                        && !ip.is_broadcast()
                }
                IpAddr::V6(ip) => {
                    !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_multicast()
                // Scoped resolvers cannot be represented by an unscoped upstream.
                && !ip.is_unicast_link_local()
                && ip.to_ipv4_mapped().is_none()
                // Ignore deprecated site-local placeholders returned by some hosts.
                && ip.segments()[0] & 0xffc0 != 0xfec0
                }
            }
    };
    let [(ipv4, incomplete4), (ipv6, incomplete6)] = dns.map(DnsRead::into_parts);
    let mut candidates = Vec::new();
    let addresses = ipv4
        .into_iter()
        .filter(IpAddr::is_ipv4)
        .chain(ipv6.into_iter().filter(IpAddr::is_ipv6));
    for ip in addresses.filter(usable) {
        if !candidates.contains(&ip) {
            candidates.push(ip);
        }
    }
    ResolverAddresses {
        candidates,
        gateways: gateways.map(|gateway| gateway.filter(usable)),
        dns_discovery_incomplete: [incomplete4, incomplete6],
    }
}

#[cfg(any(all(test, any(target_os = "linux", target_os = "macos")), windows))]
fn parse_addresses(value: &str) -> Vec<IpAddr> {
    address_tokens(value)
        .filter_map(|part| part.parse().ok())
        .collect()
}

#[cfg(any(all(test, any(target_os = "linux", target_os = "macos")), windows))]
fn address_tokens(value: &str) -> impl Iterator<Item = &str> {
    value
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | ';' | '{' | '}' | '|'))
        .filter(|part| !part.is_empty())
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program.as_ref());
    cmd.env("LC_ALL", "C").kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
async fn command_output(
    program: impl AsRef<std::ffi::OsStr>,
    args: &[&str],
) -> io::Result<std::process::Output> {
    let mut cmd = command(program);
    cmd.args(args);
    tokio::time::timeout(COMMAND_TIMEOUT, cmd.output()).await?
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn checked_stdout(result: std::process::Output) -> io::Result<String> {
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "DNS discovery command exited with {}",
            result.status
        )));
    }
    String::from_utf8(result.stdout).map_err(io::Error::other)
}

#[cfg(any(target_os = "macos", windows))]
async fn output(program: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> io::Result<String> {
    checked_stdout(command_output(program, args).await?)
}

#[cfg(target_os = "linux")]
#[path = "default_resolver/linux.rs"]
mod platform;

#[cfg(target_os = "macos")]
#[path = "default_resolver/macos.rs"]
mod platform;

#[cfg(windows)]
#[path = "default_resolver/windows.rs"]
mod platform;

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
mod tests {
    use super::*;

    #[test]
    fn rejects_self_and_unusable_resolvers_without_losing_ula() {
        let entries = parse_addresses(
            "127.0.0.1 ::1 :: ::ffff:127.0.0.1 ff02::1 fe80::1 fe80::2%eth0 fec0:0:0:ffff::1 fd00::1 fd00::53 192.168.1.1 fd00::53",
        );
        let (ipv4, ipv6) = entries.into_iter().partition(IpAddr::is_ipv4);
        let found = select_servers(
            [DnsRead::Observed(ipv4), DnsRead::Observed(ipv6)],
            [
                Some(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
                Some("fe80::1".parse().unwrap()),
            ],
            &parse_addresses("fd00::1 192.168.1.1"),
        );
        assert_eq!(found.candidates, parse_addresses("fd00::53"));
        assert_eq!(found.gateways, [None, None]);
        assert_eq!(found.dns_discovery_incomplete, [false, false]);
    }

    #[test]
    fn discovery_failure_is_not_an_empty_announcement() {
        let gateways = [
            Some("192.0.2.1".parse().unwrap()),
            Some("fd00::1".parse().unwrap()),
        ];
        let found = select_servers(
            [
                DnsRead::Unavailable(Vec::new()),
                DnsRead::Observed(parse_addresses("fd00::53")),
            ],
            gateways,
            &[],
        );
        assert_eq!(found.candidates, parse_addresses("fd00::53"));
        assert_eq!(found.gateways, gateways);
        assert_eq!(found.dns_discovery_incomplete, [true, false]);
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn deliberately_unsupported_discovery_is_not_a_failed_read() {
        let found = select_servers(
            [DnsRead::Observed(Vec::new()), DnsRead::Unsupported],
            [None, Some("fd00::1".parse().unwrap())],
            &[],
        );
        assert!(found.candidates.is_empty());
        assert_eq!(found.dns_discovery_incomplete, [false, false]);
    }
}
