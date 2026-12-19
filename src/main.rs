// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! OxiDNS binary entry point.
//!
//! The binary is intentionally thin: it parses CLI arguments and delegates to
//! either foreground runtime startup or operating-system service management.

use oxidns::cli;
use oxidns::infra::error::Result;

#[cfg(all(
    not(target_env = "msvc"),
    target_pointer_width = "64",
    not(feature = "hotpath-alloc")
))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> Result<()> {
    #[cfg(windows)]
    if oxidns::infra::service::try_dispatch_windows_service()? {
        return Ok(());
    }

    cli::run_from_args()
}
