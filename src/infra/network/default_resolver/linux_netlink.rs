// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read-only Linux route and address discovery. No external ip command.

use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::{io, mem, ptr};

use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

const HEADER: usize = 16;
const ROUTE_HEADER: usize = 12;
const ADDRESS_HEADER: usize = 8;
const BUFFER_LEN: usize = 64 * 1024;
const LINKDOWN: u32 = 16; // RTNH_F_LINKDOWN

pub(super) struct Route {
    pub(super) ifindex: u32,
    pub(super) gateway: Option<IpAddr>,
    metric: u32,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid routing netlink message",
    )
}

fn sockaddr(groups: u32) -> libc::sockaddr_nl {
    // SAFETY: This Linux C struct contains only integer fields.
    let mut address: libc::sockaddr_nl = unsafe { mem::zeroed() };
    address.nl_family = libc::AF_NETLINK as _;
    address.nl_groups = groups;
    address
}

fn open(groups: u32) -> io::Result<AsyncFd<OwnedFd>> {
    // SAFETY: socket does not access user memory; the returned descriptor is
    // owned.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh successful socket return.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let address = sockaddr(groups);
    // SAFETY: address lives through the call and the length matches its type.
    if unsafe {
        libc::bind(
            fd.as_raw_fd(),
            ptr::from_ref(&address).cast(),
            mem::size_of_val(&address) as _,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OwnedFd remains open with a stable descriptor until dropped.
    unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) }.map_err(Into::into)
}

fn send_request(fd: &OwnedFd, message: &[u8]) -> io::Result<()> {
    let kernel = sockaddr(0);
    // SAFETY: both the message and destination address are valid for their
    // lengths.
    let count = unsafe {
        libc::sendto(
            fd.as_raw_fd(),
            message.as_ptr().cast(),
            message.len(),
            0,
            ptr::from_ref(&kernel).cast(),
            mem::size_of_val(&kernel) as _,
        )
    };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    if count as usize != message.len() {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "short netlink send",
        ));
    }
    Ok(())
}

async fn receive(socket: &AsyncFd<OwnedFd>, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        let mut ready = socket.readable().await?;
        let result = ready.try_io(|socket| {
            let mut peer = sockaddr(0);
            let mut len = mem::size_of_val(&peer) as libc::socklen_t;
            // SAFETY: the buffer, address and length are writable for the call.
            let count = unsafe {
                libc::recvfrom(
                    socket.get_ref().as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    libc::MSG_TRUNC,
                    ptr::from_mut(&mut peer).cast(),
                    &mut len,
                )
            };
            if count < 0 {
                return Err(io::Error::last_os_error());
            }
            if len as usize != mem::size_of_val(&peer)
                || peer.nl_family != libc::AF_NETLINK as u16
                || peer.nl_pid != 0
            {
                return Ok(None);
            }
            if count == 0 || count as usize > buffer.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated netlink datagram",
                ));
            }
            Ok(Some(count as usize))
        });
        match result {
            Ok(Ok(Some(count))) => return Ok(count),
            Ok(Err(error)) if error.kind() != io::ErrorKind::Interrupted => return Err(error),
            _ => {}
        }
    }
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_ne_bytes(data[at..at + 2].try_into().unwrap())
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(data[at..at + 4].try_into().unwrap())
}

fn take_record<'a>(data: &mut &'a [u8], len: usize, minimum: usize) -> io::Result<&'a [u8]> {
    if len < minimum || len > data.len() {
        return Err(invalid());
    }
    let aligned = (len + 3) & !3;
    if aligned > data.len() && len != data.len() {
        return Err(invalid());
    }
    let (record, rest) = data.split_at(aligned.min(data.len()));
    *data = rest;
    Ok(&record[..len])
}

async fn dump(
    request: u16,
    response: u16,
    family: u8,
    payload_len: usize,
    mut visit: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    const SEQ: u32 = 1; // A fresh unicast socket is used for every dump.
    let socket = open(0)?;
    let mut packet = [0_u8; HEADER + ROUTE_HEADER];
    let len = HEADER + payload_len;
    packet[..4].copy_from_slice(&(len as u32).to_ne_bytes());
    packet[4..6].copy_from_slice(&request.to_ne_bytes());
    packet[6..8].copy_from_slice(&((libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16).to_ne_bytes());
    packet[8..12].copy_from_slice(&SEQ.to_ne_bytes());
    packet[HEADER] = family;
    send_request(socket.get_ref(), &packet[..len])?;
    let mut buffer = vec![0_u8; BUFFER_LEN];
    loop {
        let count = receive(&socket, &mut buffer).await?;
        let mut data = &buffer[..count];
        while !data.is_empty() {
            if data.len() < HEADER {
                return Err(invalid());
            }
            let len = u32_at(data, 0) as usize;
            let message = take_record(&mut data, len, HEADER)?;
            if u32_at(message, 8) != SEQ {
                continue;
            }
            if u16_at(message, 6) & libc::NLM_F_DUMP_INTR as u16 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "netlink dump changed",
                ));
            }
            let kind = u16_at(message, 4);
            let payload = &message[HEADER..];
            match kind as i32 {
                libc::NLMSG_DONE | libc::NLMSG_ERROR => {
                    if !payload.is_empty() || kind as i32 == libc::NLMSG_ERROR {
                        let errno = i32::from_ne_bytes(
                            payload.get(..4).ok_or_else(invalid)?.try_into().unwrap(),
                        );
                        if errno < 0 {
                            return Err(io::Error::from_raw_os_error(errno.saturating_neg()));
                        }
                        if errno != 0 {
                            return Err(invalid());
                        }
                    }
                    if kind as i32 == libc::NLMSG_DONE {
                        return Ok(());
                    }
                }
                libc::NLMSG_OVERRUN => return Err(io::Error::from_raw_os_error(libc::ENOBUFS)),
                _ if kind == response => visit(payload)?,
                _ => {}
            }
        }
    }
}

fn address(bytes: &[u8], family: u8) -> Option<IpAddr> {
    match i32::from(family) {
        libc::AF_INET => <[u8; 4]>::try_from(bytes)
            .ok()
            .map(|ip| Ipv4Addr::from(ip).into()),
        libc::AF_INET6 => <[u8; 16]>::try_from(bytes)
            .ok()
            .map(|ip| Ipv6Addr::from(ip).into()),
        _ => None,
    }
}

fn next_attribute<'a>(data: &mut &'a [u8]) -> io::Result<(u16, &'a [u8])> {
    if data.len() < 4 {
        return Err(invalid());
    }
    let len = u16_at(data, 0) as usize;
    let attr = take_record(data, len, 4)?;
    Ok((u16_at(attr, 2), &attr[4..]))
}

fn route(payload: &[u8], family: u8) -> io::Result<Option<Route>> {
    if payload.len() < ROUTE_HEADER {
        return Err(invalid());
    }
    // Same scope as ip route show default: unicast default in the main table.
    if payload[0] != family
        || payload[1] != 0
        || payload[2] != 0
        || payload[7] != libc::RTN_UNICAST
        || u32_at(payload, 8) & LINKDOWN != 0
    {
        return Ok(None);
    }
    let mut table = u32::from(payload[4]);
    let mut iface = 0;
    let mut metric = 0;
    let mut gateway = None;
    let mut attrs = &payload[ROUTE_HEADER..];
    while !attrs.is_empty() {
        let (kind, value) = next_attribute(&mut attrs)?;
        match kind {
            libc::RTA_OIF | libc::RTA_PRIORITY | libc::RTA_TABLE => {
                if value.len() != 4 {
                    return Err(invalid());
                }
                match kind {
                    libc::RTA_OIF => iface = u32_at(value, 0),
                    libc::RTA_PRIORITY => metric = u32_at(value, 0),
                    _ => table = u32_at(value, 0),
                }
            }
            libc::RTA_GATEWAY => gateway = address(value, family),
            _ => {}
        }
    }
    Ok(
        (table == u32::from(libc::RT_TABLE_MAIN) && iface != 0).then_some(Route {
            ifindex: iface,
            gateway,
            metric,
        }),
    )
}

pub(super) async fn default_route(family: u8) -> io::Result<Option<Route>> {
    let mut best: Option<Route> = None;
    dump(
        libc::RTM_GETROUTE,
        libc::RTM_NEWROUTE,
        family,
        ROUTE_HEADER,
        |payload| {
            if let Some(current) = route(payload, family)?
                && best
                    .as_ref()
                    .is_none_or(|saved| current.metric < saved.metric)
            {
                best = Some(current);
            }
            Ok(())
        },
    )
    .await?;
    Ok(best)
}

pub(super) async fn local_addresses() -> io::Result<Vec<IpAddr>> {
    let mut addresses = Vec::new();
    dump(
        libc::RTM_GETADDR,
        libc::RTM_NEWADDR,
        libc::AF_UNSPEC as u8,
        ADDRESS_HEADER,
        |payload| {
            if payload.len() < ADDRESS_HEADER {
                return Err(invalid());
            }
            let family = payload[0];
            let mut address_attr = None;
            let mut local_attr = None;
            let mut attrs = &payload[ADDRESS_HEADER..];
            while !attrs.is_empty() {
                let (kind, value) = next_attribute(&mut attrs)?;
                match kind {
                    libc::IFA_ADDRESS => address_attr = address(value, family),
                    libc::IFA_LOCAL => local_attr = address(value, family),
                    _ => {}
                }
            }
            // On point-to-point links IFA_ADDRESS is the peer, not the local
            // address.
            if let Some(ip) = local_attr.or(address_attr) {
                addresses.push(ip);
            }
            Ok(())
        },
    )
    .await?;
    Ok(addresses)
}

pub(super) fn interface_name(ifindex: u32) -> Option<String> {
    let mut name = [0; libc::IF_NAMESIZE];
    // SAFETY: if_indextoname writes a NUL-terminated name in an IF_NAMESIZE
    // buffer on success.
    unsafe {
        let result = libc::if_indextoname(ifindex, name.as_mut_ptr());
        (!result.is_null()).then(|| {
            CStr::from_ptr(name.as_ptr())
                .to_str()
                .ok()
                .map(str::to_owned)
        })?
    }
}

// A route for a non-default prefix cannot change the main-table default
// route selected by this resolver. Keep link/address and unknown events
// conservative so we cannot reuse a prior LAN's connections after a move.
fn may_change_default(mut data: &[u8]) -> io::Result<bool> {
    while !data.is_empty() {
        if data.len() < HEADER {
            return Err(invalid());
        }
        let len = u32_at(data, 0) as usize;
        let message = take_record(&mut data, len, HEADER)?;
        match u16_at(message, 4) {
            libc::RTM_NEWROUTE | libc::RTM_DELROUTE => {
                let payload = message
                    .get(HEADER..HEADER + ROUTE_HEADER)
                    .ok_or_else(invalid)?;
                if payload[1] == 0 {
                    return Ok(true);
                }
            }
            kind if i32::from(kind) == libc::NLMSG_NOOP => {}
            _ => return Ok(true),
        }
    }
    Ok(false)
}

pub(crate) struct Monitor {
    socket: AsyncFd<OwnedFd>,
    buffer: Vec<u8>,
}

impl Monitor {
    pub(crate) fn new() -> io::Result<Self> {
        let groups = libc::RTMGRP_LINK
            | libc::RTMGRP_IPV4_IFADDR
            | libc::RTMGRP_IPV6_IFADDR
            | libc::RTMGRP_IPV4_ROUTE
            | libc::RTMGRP_IPV6_ROUTE;
        Ok(Self {
            socket: open(groups as u32)?,
            buffer: vec![0; BUFFER_LEN],
        })
    }

    pub(crate) async fn changed(&mut self) -> io::Result<()> {
        loop {
            match receive(&self.socket, &mut self.buffer).await {
                Ok(count) if matches!(may_change_default(&self.buffer[..count]), Ok(false)) => {
                    tokio::task::yield_now().await;
                }
                Ok(_) => return Ok(()),
                // Lost or malformed notifications require a fresh snapshot.
                Err(error)
                    if error.raw_os_error() == Some(libc::ENOBUFS)
                        || error.kind() == io::ErrorKind::InvalidData =>
                {
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(raw: &mut Vec<u8>, kind: u16, value: &[u8]) {
        raw.extend_from_slice(&((4 + value.len()) as u16).to_ne_bytes());
        raw.extend_from_slice(&kind.to_ne_bytes());
        raw.extend_from_slice(value);
        raw.resize(raw.len().next_multiple_of(4), 0);
    }

    #[test]
    fn default_resolver_ignores_nondefault_route_notifications_only() {
        let mut event = [0; HEADER + ROUTE_HEADER];
        let len = event.len() as u32;
        event[..4].copy_from_slice(&len.to_ne_bytes());
        event[4..6].copy_from_slice(&libc::RTM_NEWROUTE.to_ne_bytes());
        event[HEADER + 1] = 24;
        assert!(!may_change_default(&event).unwrap());
        assert!(may_change_default(&event[..HEADER]).is_err());
        event[HEADER + 1] = 0;
        assert!(may_change_default(&event).unwrap());
        event[4..6].copy_from_slice(&libc::RTM_NEWLINK.to_ne_bytes());
        assert!(may_change_default(&event).unwrap());
    }

    #[test]
    fn default_resolver_parses_native_main_table_route() {
        let family = libc::AF_INET6 as u8;
        let mut row = vec![0; ROUTE_HEADER];
        row[0] = family;
        row[7] = libc::RTN_UNICAST;
        attr(
            &mut row,
            libc::RTA_TABLE,
            &u32::from(libc::RT_TABLE_MAIN).to_ne_bytes(),
        );
        attr(&mut row, libc::RTA_OIF, &7_u32.to_ne_bytes());
        attr(&mut row, libc::RTA_PRIORITY, &42_u32.to_ne_bytes());
        attr(
            &mut row,
            libc::RTA_GATEWAY,
            &"fd00::1".parse::<Ipv6Addr>().unwrap().octets(),
        );
        let found = route(&row, family).unwrap().unwrap();
        assert_eq!(found.ifindex, 7);
        assert_eq!(found.metric, 42);
        assert_eq!(found.gateway, Some("fd00::1".parse().unwrap()));
        assert!(route(&row, libc::AF_INET as u8).unwrap().is_none());
        row[1] = 64;
        assert!(route(&row, family).unwrap().is_none());
        row[1] = 0;
        row[8..12].copy_from_slice(&LINKDOWN.to_ne_bytes());
        assert!(route(&row, family).unwrap().is_none());
        row[8..12].copy_from_slice(&0_u32.to_ne_bytes());
        row.pop();
        assert!(route(&row, family).is_err());
    }

    #[tokio::test]
    #[ignore = "requires a local Linux network namespace with readable netlink"]
    async fn default_resolver_reads_kernel_without_ip_command() {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let ips = local_addresses().await.unwrap();
            assert!(ips.iter().any(IpAddr::is_loopback));
            let _ = default_route(libc::AF_INET as u8).await.unwrap();
            let _ = default_route(libc::AF_INET6 as u8).await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires Linux route multicast subscriptions"]
    async fn default_resolver_subscribes_without_ip_command() {
        let _monitor = Monitor::new().unwrap();
    }
}
