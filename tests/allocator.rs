// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::process::Command;

fn version() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oxidns"));
    command.arg("--version").env_remove("OXIDNS_ALLOCATOR");
    command
}

#[test]
fn allocator_selection_is_validated_at_startup() {
    let system = version()
        .env("OXIDNS_ALLOCATOR", "system")
        .output()
        .unwrap();
    assert!(system.status.success());

    let invalid = version()
        .env("OXIDNS_ALLOCATOR", "unknown")
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("OXIDNS_ALLOCATOR"));

    let mimalloc = version()
        .env("OXIDNS_ALLOCATOR", "mimalloc")
        .output()
        .unwrap();
    assert_eq!(
        mimalloc.status.success(),
        cfg!(all(
            not(target_env = "msvc"),
            target_pointer_width = "64",
            not(feature = "hotpath-alloc")
        ))
    );
}

#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    not(feature = "hotpath-alloc")
))]
#[test]
fn linux_defaults_precede_mimalloc_init_and_allow_overrides() {
    // Inspect the native constructor's output, before main can change options.
    let options = |settings: &[(&str, &str)]| {
        let output = version()
            .env_clear()
            .env("MIMALLOC_VERBOSE", "1")
            .envs(settings.iter().copied())
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    let defaults = options(&[]);
    assert!(defaults.contains("option 'allow_thp': 0"));
    assert!(defaults.contains("option 'purge_delay': 100"));

    let overrides = options(&[
        ("OXIDNS_ALLOCATOR", "mimalloc"),
        ("MIMALLOC_ALLOW_THP", "1"),
        ("MIMALLOC_PURGE_DELAY", "10"),
    ]);
    assert!(overrides.contains("option 'allow_thp': 1"));
    assert!(overrides.contains("option 'purge_delay': 10"));

    let system = options(&[("OXIDNS_ALLOCATOR", "system"), ("MIMALLOC_ALLOW_THP", "0")]);
    assert!(system.contains("option 'allow_thp': 1"));
}
