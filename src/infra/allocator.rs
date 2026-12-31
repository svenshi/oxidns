// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Process-wide allocator selection for the OxiDNS executable.

pub use platform::*;

use crate::infra::error::{DnsError, Result};

fn invalid_allocator() -> DnsError {
    DnsError::config("OXIDNS_ALLOCATOR must be 'system' or 'mimalloc'")
}

#[cfg(not(all(
    not(target_env = "msvc"),
    target_pointer_width = "64",
    not(feature = "hotpath-alloc")
)))]
mod platform {
    use super::{DnsError, Result, invalid_allocator};

    pub fn name() -> &'static str {
        "system"
    }

    pub fn validate() -> Result<()> {
        match std::env::var_os("OXIDNS_ALLOCATOR").as_deref() {
            None => Ok(()),
            Some(value) if value == "system" => Ok(()),
            Some(value) if value == "mimalloc" => Err(DnsError::config(
                "OXIDNS_ALLOCATOR=mimalloc is unavailable in this build",
            )),
            Some(_) => Err(invalid_allocator()),
        }
    }
}

#[cfg(all(
    not(target_env = "msvc"),
    target_pointer_width = "64",
    not(feature = "hotpath-alloc")
))]
mod platform {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::ffi::CStr;
    use std::sync::OnceLock;

    use mimalloc::MiMalloc;

    use super::{Result, invalid_allocator};

    pub struct ProcessAllocator;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Backend {
        Mimalloc,
        System,
        Invalid,
    }

    static BACKEND: OnceLock<Backend> = OnceLock::new();

    // The first allocation can precede main. Reading the environment here must
    // never allocate, and every pointer must return to its original allocator.
    #[inline(always)]
    fn backend() -> Backend {
        *BACKEND.get_or_init(|| {
            // SAFETY: The executable selects its allocator before starting any
            // threads or modifying the environment. getenv returns a C string
            // or null. We only borrow it for this comparison.
            unsafe {
                let value = libc::getenv(c"OXIDNS_ALLOCATOR".as_ptr());
                if value.is_null() {
                    return Backend::Mimalloc;
                }
                match CStr::from_ptr(value).to_bytes() {
                    b"mimalloc" => Backend::Mimalloc,
                    b"system" => Backend::System,
                    _ => Backend::Invalid,
                }
            }
        })
    }

    pub fn validate() -> Result<()> {
        // An invalid value uses System until main can report the error.
        if backend() == Backend::Invalid {
            return Err(invalid_allocator());
        }
        Ok(())
    }

    /// # Safety
    /// Call once from the executable's init array, before mimalloc initializes
    /// its options and before any worker threads start.
    #[cfg(target_os = "linux")]
    pub unsafe extern "C" fn init_linux() {
        unsafe extern "C" {
            fn oxidns_mimalloc_defaults(enabled: bool);
        }
        // SAFETY: The caller guarantees exclusive access to the startup
        // options.
        unsafe { oxidns_mimalloc_defaults(backend() == Backend::Mimalloc) }
    }

    pub fn name() -> &'static str {
        if BACKEND.get() == Some(&Backend::Mimalloc) {
            "mimalloc"
        } else {
            "system"
        }
    }

    pub(crate) fn reclaim_memory() {
        if BACKEND.get() == Some(&Backend::Mimalloc) {
            // SAFETY: mi_collect is thread-safe and applies to the calling
            // heap.
            unsafe { libmimalloc_sys::mi_collect(true) }
        }
    }

    // SAFETY: The backend is fixed for the process lifetime. Each operation
    // forwards the caller's layout and pointer unchanged to that backend.
    unsafe impl GlobalAlloc for ProcessAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if backend() == Backend::Mimalloc {
                unsafe { MiMalloc.alloc(layout) }
            } else {
                unsafe { System.alloc(layout) }
            }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            if backend() == Backend::Mimalloc {
                unsafe { MiMalloc.alloc_zeroed(layout) }
            } else {
                unsafe { System.alloc_zeroed(layout) }
            }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            if backend() == Backend::Mimalloc {
                unsafe { MiMalloc.dealloc(ptr, layout) }
            } else {
                unsafe { System.dealloc(ptr, layout) }
            }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            if backend() == Backend::Mimalloc {
                unsafe { MiMalloc.realloc(ptr, layout, new_size) }
            } else {
                unsafe { System.realloc(ptr, layout, new_size) }
            }
        }
    }
}
