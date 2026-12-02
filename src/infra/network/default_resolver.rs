// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Discover DNS servers on the host's default IPv4 and IPv6 networks.

use std::io;
use std::net::IpAddr;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use std::time::Duration;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use tokio::process::Command;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
const COMMAND_TIMEOUT: Duration = if cfg!(windows) {
    Duration::from_secs(5)
} else {
    Duration::from_secs(2)
};

pub(crate) const fn is_supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "macos", windows))
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
type Network = (Vec<IpAddr>, [Option<IpAddr>; 2], Vec<IpAddr>);

#[derive(Default)]
pub(crate) struct ResolverAddresses {
    pub(crate) candidates: Vec<IpAddr>,
    pub(crate) gateways: [Option<IpAddr>; 2],
}

async fn discover() -> io::Result<ResolverAddresses> {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        let (dns, gateways, local) =
            tokio::time::timeout(2 * COMMAND_TIMEOUT, platform::discover()).await??;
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

/// The shared list of system-discovered DNS addresses, independent of
/// forwarding.
pub(crate) struct DefaultResolver {
    addresses: ResolverAddresses,
    monitor: Monitor,
}

impl DefaultResolver {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {
            addresses: ResolverAddresses::default(),
            monitor: Monitor::new()?,
        })
    }

    /// Cache the first complete observation. A newer event supersedes any read
    /// that was still in progress when it arrived.
    pub(crate) async fn refresh(&mut self) -> io::Result<&ResolverAddresses> {
        loop {
            tokio::select! {
                biased;
                event = self.monitor.changed() => event?,
                result = discover() => {
                    self.addresses = result.unwrap_or_else(|error| {
                        tracing::debug!(%error, "Default DNS discovery failed");
                        ResolverAddresses::default()
                    });
                    return Ok(&self.addresses);
                }
            }
        }
    }

    pub(crate) async fn changed(&mut self) -> io::Result<()> {
        self.monitor.changed().await?;
        self.addresses = ResolverAddresses::default();
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn select_servers(
    dns: Vec<IpAddr>,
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
    let mut candidates = Vec::new();
    for ip in dns.into_iter().filter(usable) {
        if !candidates.contains(&ip) {
            candidates.push(ip);
        }
    }
    ResolverAddresses {
        candidates,
        gateways: gateways.map(|gateway| gateway.filter(usable)),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn parse_addresses(value: &str) -> Vec<IpAddr> {
    value
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | ';' | '{' | '}' | '|'))
        .filter_map(|part| part.parse().ok())
        .collect()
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
async fn output(program: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> io::Result<String> {
    let program = program.as_ref();
    let mut cmd = command(program);
    cmd.args(args);
    let result = tokio::time::timeout(COMMAND_TIMEOUT, cmd.output()).await??;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "{program:?} exited with {}",
            result.status
        )));
    }
    String::from_utf8(result.stdout).map_err(io::Error::other)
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
        let found = select_servers(
            entries,
            [
                Some(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
                Some("fe80::1".parse().unwrap()),
            ],
            &parse_addresses("fd00::1 192.168.1.1"),
        );
        assert_eq!(found.candidates, parse_addresses("fd00::53"));
        assert_eq!(found.gateways, [None, None]);
    }
}
