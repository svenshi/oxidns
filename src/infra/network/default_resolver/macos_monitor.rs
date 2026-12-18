// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::ffi::{CStr, CString, c_char, c_void};
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::ptr::{self, NonNull};
use std::sync::Arc;

use tokio::sync::mpsc::{self, Receiver, Sender};

use super::DnsRead;

type CfRef = *const c_void;
type Queue = *mut c_void;

#[repr(C)]
struct StoreContext {
    version: isize,
    info: *const c_void,
    retain: Option<unsafe extern "C" fn(CfRef) -> CfRef>,
    release: Option<unsafe extern "C" fn(CfRef)>,
    copy_description: Option<unsafe extern "C" fn(CfRef) -> CfRef>,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: u8;
    fn CFRelease(object: CfRef);
    fn CFGetTypeID(object: CfRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFDataGetTypeID() -> usize;
    fn CFDataGetLength(data: CfRef) -> isize;
    fn CFDataGetBytePtr(data: CfRef) -> *const u8;
    fn CFDictionaryGetValue(dictionary: CfRef, key: CfRef) -> CfRef;
    fn CFArrayGetCount(array: CfRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CfRef, index: isize) -> CfRef;
    fn CFStringGetCString(string: CfRef, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFStringCreateWithCString(allocator: CfRef, value: *const c_char, encoding: u32) -> CfRef;
    fn CFArrayCreate(
        allocator: CfRef,
        values: *const CfRef,
        count: isize,
        callbacks: CfRef,
    ) -> CfRef;
}

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCreate(
        allocator: CfRef,
        name: CfRef,
        callback: Option<unsafe extern "C" fn(CfRef, CfRef, *mut c_void)>,
        context: *mut StoreContext,
    ) -> CfRef;
    fn SCDynamicStoreCopyValue(store: CfRef, key: CfRef) -> CfRef;
    fn SCError() -> std::ffi::c_int;
    fn SCDynamicStoreSetNotificationKeys(store: CfRef, keys: CfRef, patterns: CfRef) -> u8;
    fn SCDynamicStoreSetDispatchQueue(store: CfRef, queue: Queue) -> u8;
}

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attrs: Queue) -> Queue;
    fn dispatch_release(queue: Queue);
}

unsafe extern "C" fn retain(context: CfRef) -> CfRef {
    // SAFETY: The pointer comes from Arc::as_ptr and the caller owns a
    // reference.
    unsafe { Arc::increment_strong_count(context.cast::<Sender<()>>()) };
    context
}

unsafe extern "C" fn release(context: CfRef) {
    // SAFETY: This balances a retain performed by the dynamic store.
    unsafe { Arc::decrement_strong_count(context.cast::<Sender<()>>()) };
}

unsafe extern "C" fn changed(_: CfRef, _: CfRef, context: *mut c_void) {
    // SAFETY: The dynamic store retains the sender for the callback's lifetime.
    let sender = unsafe { &*context.cast::<Sender<()>>() };
    let _ = sender.try_send(());
}

struct Cf(NonNull<c_void>);

impl Cf {
    fn new(raw: CfRef, error: &'static str) -> io::Result<Self> {
        NonNull::new(raw.cast_mut())
            .map(Self)
            .ok_or_else(|| io::Error::other(error))
    }

    fn string(value: &CStr) -> io::Result<Self> {
        // SAFETY: value is NUL-terminated; 0x08000100 denotes UTF-8.
        let raw = unsafe { CFStringCreateWithCString(ptr::null(), value.as_ptr(), 0x0800_0100) };
        Self::new(raw, "could not create dynamic store string")
    }

    fn as_ptr(&self) -> CfRef {
        self.0.as_ptr()
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        // SAFETY: Cf owns a reference returned by a Create function.
        unsafe { CFRelease(self.as_ptr()) };
    }
}

fn resolver_store() -> io::Result<Cf> {
    let name = Cf::string(c"OxiDNS resolver discovery")?;
    // SAFETY: The name is a live CFString; this read-only session has no
    // callback or context.
    Cf::new(
        unsafe { SCDynamicStoreCreate(ptr::null(), name.as_ptr(), None, ptr::null_mut()) },
        "could not open resolver dynamic store",
    )
}

fn primary_service(store: &Cf, interface: &str, global_key: &CStr) -> io::Result<String> {
    let global = store_value(store, global_key)?
        .ok_or_else(|| io::Error::other("primary network service is not published"))?;
    let published_interface = cf_string_value(dict_value(&global, c"PrimaryInterface")?);
    if published_interface.as_deref() != Some(interface) {
        return Err(io::Error::other(
            "primary network service disagrees with default route",
        ));
    }
    cf_string_value(dict_value(&global, c"PrimaryService")?)
        .filter(|s| !s.is_empty() && !s.contains('/'))
        .ok_or_else(|| io::Error::other("invalid primary network service"))
}

pub(super) fn ipv4_dns(interface: &str) -> io::Result<Vec<IpAddr>> {
    let store = resolver_store()?;
    let service = primary_service(&store, interface, c"State:/Network/Global/IPv4")?;
    // Use the same per-service DHCP state and Option_6 as Apple's DHCPInfo API,
    // rather than ipconfig's ambiguous exit status or the effective DNS list.
    let key = CString::new(format!("State:/Network/Service/{service}/DHCP"))?;
    let Some(dhcp) = store_value(&store, &key)? else {
        return Ok(Vec::new());
    };
    let option = dict_value(&dhcp, c"Option_6")?;
    if option.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: The owned DHCP dictionary keeps the borrowed CFData alive.
    unsafe {
        if CFGetTypeID(option) != CFDataGetTypeID() {
            return Err(io::Error::other("DHCP DNS option is not data"));
        }
        let length = CFDataGetLength(option);
        let data = CFDataGetBytePtr(option);
        if !(1..=4096).contains(&length) || data.is_null() {
            return Err(io::Error::other("invalid DHCP DNS option length"));
        }
        decode_ipv4_option(std::slice::from_raw_parts(data, length as usize))
    }
}

fn decode_ipv4_option(bytes: &[u8]) -> io::Result<Vec<IpAddr>> {
    let addresses = bytes.chunks_exact(4);
    if bytes.is_empty() || !addresses.remainder().is_empty() {
        return Err(io::Error::other("invalid DHCP DNS option length"));
    }
    Ok(addresses
        .map(|ip| Ipv4Addr::new(ip[0], ip[1], ip[2], ip[3]).into())
        .collect())
}

/// IPConfiguration publishes the automatically obtained DHCPv6/RDNSS addresses
/// to the service's State DNS key. Do not read the merged Global DNS or Setup
/// DNS: they can reflect a manual override on the interface.
pub(super) fn ipv6_dns(interface: &str) -> io::Result<DnsRead> {
    let store = resolver_store()?;
    let service = primary_service(&store, interface, c"State:/Network/Global/IPv6")?;
    let key = CString::new(format!("State:/Network/Service/{service}/DNS"))?;
    let Some(dns) = store_value(&store, &key)? else {
        return Ok(DnsRead::Observed(Vec::new()));
    };
    let servers = dict_value(&dns, c"ServerAddresses")?;
    // SAFETY: The borrowed value remains live while `dns` is held. Check the
    // type before using array accessors, and each index is within its count.
    unsafe {
        if servers.is_null() {
            return Ok(DnsRead::Observed(Vec::new()));
        }
        if CFGetTypeID(servers) != CFArrayGetTypeID() {
            return Err(io::Error::other(
                "dynamic store DNS servers are not an array",
            ));
        }
        Ok(DnsRead::from_items(
            (0..CFArrayGetCount(servers)).filter_map(|i| {
                let row = || -> io::Result<Option<IpAddr>> {
                    let value = cf_string_value(CFArrayGetValueAtIndex(servers, i))
                        .ok_or_else(|| io::Error::other("invalid dynamic store DNS server"))?;
                    // The service list can contain DHCPv4; keep only IPv6.
                    let address = value
                        .split('%')
                        .next()
                        .unwrap_or_default()
                        .parse::<IpAddr>()
                        .map_err(io::Error::other)?;
                    Ok(address.is_ipv6().then_some(address))
                };
                row().transpose()
            }),
        ))
    }
}

fn store_value(store: &Cf, key: &CStr) -> io::Result<Option<Cf>> {
    const SC_STATUS_NO_KEY: std::ffi::c_int = 1004;
    let key = Cf::string(key)?;
    // SAFETY: The store and key are live. CopyValue returns an owned CF object.
    let value = unsafe { SCDynamicStoreCopyValue(store.as_ptr(), key.as_ptr()) };
    if let Some(value) = NonNull::new(value.cast_mut()) {
        return Ok(Some(Cf(value)));
    }
    // SAFETY: Read SystemConfiguration's last error immediately on this thread.
    let code = unsafe { SCError() };
    if code == SC_STATUS_NO_KEY {
        Ok(None)
    } else {
        Err(io::Error::other(format!(
            "could not read resolver dynamic store (SCError: {code})"
        )))
    }
}

fn dict_value(dict: &Cf, key: &CStr) -> io::Result<CfRef> {
    let key = Cf::string(key)?;
    // SAFETY: Both objects are live; inspect the store value's type first.
    unsafe {
        if CFGetTypeID(dict.as_ptr()) != CFDictionaryGetTypeID() {
            return Err(io::Error::other(
                "resolver dynamic store value is not a dictionary",
            ));
        }
        Ok(CFDictionaryGetValue(dict.as_ptr(), key.as_ptr()))
    }
}

fn cf_string_value(value: CfRef) -> Option<String> {
    let mut bytes = [0; 256];
    // SAFETY: Callers hold the parent CF object while reading this value.
    // GetCString writes at most the buffer length and NUL-terminates on
    // success.
    unsafe {
        if value.is_null()
            || CFGetTypeID(value) != CFStringGetTypeID()
            || CFStringGetCString(value, bytes.as_mut_ptr(), bytes.len() as isize, 0x0800_0100) == 0
        {
            return None;
        }
        CStr::from_ptr(bytes.as_ptr())
            .to_str()
            .ok()
            .map(str::to_owned)
    }
}

struct Registration {
    store: Cf,
    queue: NonNull<c_void>,
}

// SAFETY: The store uses a serial dispatch queue, and its retained context
// exclusively exposes a thread-safe Sender to callbacks.
unsafe impl Send for Registration {}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: We still own the store and queue; the framework retains the
        // callback context until it is no longer in use.
        unsafe {
            SCDynamicStoreSetDispatchQueue(self.store.as_ptr(), ptr::null_mut());
            dispatch_release(self.queue.as_ptr());
        }
    }
}

pub(crate) struct Monitor {
    _registration: Registration,
    events: Receiver<()>,
}

impl Monitor {
    pub(crate) fn new() -> io::Result<Self> {
        let (sender, events) = mpsc::channel(1);
        let sender = Arc::new(sender);
        let mut context = StoreContext {
            version: 0,
            info: Arc::as_ptr(&sender).cast(),
            retain: Some(retain),
            release: Some(release),
            copy_description: None,
        };
        let name = Cf::string(c"OxiDNS")?;
        let regex = Cf::string(c"^State:/Network/(Global/(IPv4|IPv6|DNS)|Interface/[^/]+/(Link|IPv4|IPv6|AirPort)|Service/[^/]+/(IPv4|IPv6|DHCP|DHCPv6|DNS))$")?;
        // SAFETY: All pointers are live and the context has matching ownership
        // callbacks.
        let store = Cf::new(
            unsafe {
                SCDynamicStoreCreate(ptr::null(), name.as_ptr(), Some(changed), &mut context)
            },
            "could not open the dynamic store",
        )?;
        let pattern = regex.as_ptr();
        // SAFETY: The callback table is the CoreFoundation-provided static.
        let patterns = Cf::new(
            unsafe {
                CFArrayCreate(
                    ptr::null(),
                    &pattern,
                    1,
                    (&raw const kCFTypeArrayCallBacks).cast(),
                )
            },
            "could not create the dynamic store patterns",
        )?;
        if unsafe {
            SCDynamicStoreSetNotificationKeys(store.as_ptr(), ptr::null(), patterns.as_ptr())
        } == 0
        {
            return Err(io::Error::other(
                "could not subscribe to dynamic store notifications",
            ));
        }
        // SAFETY: The label is NUL-terminated and a null attribute selects a
        // serial queue.
        let queue = NonNull::new(unsafe {
            dispatch_queue_create(c"oxidns.network".as_ptr(), ptr::null_mut())
        })
        .ok_or_else(|| io::Error::other("could not create the dynamic store queue"))?;
        let registration = Registration { store, queue };
        if unsafe { SCDynamicStoreSetDispatchQueue(registration.store.as_ptr(), queue.as_ptr()) }
            == 0
        {
            return Err(io::Error::other(
                "could not start dynamic store notifications",
            ));
        }
        Ok(Self {
            _registration: registration,
            events,
        })
    }

    pub(crate) async fn changed(&mut self) -> io::Result<()> {
        self.events
            .recv()
            .await
            .ok_or_else(|| io::Error::other("dynamic store notification stream stopped"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_only_complete_dhcpv4_address_octets() {
        assert_eq!(
            decode_ipv4_option(&[192, 0, 2, 53, 198, 51, 100, 53]).unwrap(),
            [
                "192.0.2.53".parse::<IpAddr>().unwrap(),
                "198.51.100.53".parse().unwrap()
            ],
        );
        assert!(decode_ipv4_option(&[]).is_err());
        assert!(decode_ipv4_option(&[192, 0, 2, 53, 198]).is_err());
    }
}
