// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! OxiDNS binary entry point.
//!
//! The binary is intentionally thin: it parses CLI arguments and delegates to
//! either foreground runtime startup or operating-system service management.

use oxidns::cli;
use oxidns::infra::allocator;
use oxidns::infra::error::Result;

#[cfg(all(
    not(target_env = "msvc"),
    target_pointer_width = "64",
    not(feature = "hotpath-alloc")
))]
#[global_allocator]
static GLOBAL: allocator::ProcessAllocator = allocator::ProcessAllocator;

// mimalloc reads the THP setting in its own constructor (priority 101).
// Only the executable should change process-wide defaults, not library users.
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    not(feature = "hotpath-alloc")
))]
#[used]
#[unsafe(link_section = ".init_array.00100")]
static INIT_ALLOCATOR: unsafe extern "C" fn() = allocator::init_linux;

fn main() -> Result<()> {
    allocator::validate()?;
    #[cfg(windows)]
    if oxidns::infra::service::try_dispatch_windows_service()? {
        return Ok(());
    }

    cli::run_from_args()
}
