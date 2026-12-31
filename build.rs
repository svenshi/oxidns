// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

fn main() {
    println!("cargo:rerun-if-env-changed=TARGET");

    if let Ok(target) = std::env::var("TARGET") {
        println!("cargo:rustc-env=OXIDNS_BUILD_TARGET={target}");
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && std::env::var("CARGO_CFG_TARGET_POINTER_WIDTH").as_deref() == Ok("64")
        && std::env::var_os("CARGO_FEATURE_HOTPATH_ALLOC").is_none()
    {
        let include = std::env::var_os("DEP_MIMALLOC_INCLUDE_DIR")
            .expect("libmimalloc-sys must provide the mimalloc headers");
        println!("cargo:rerun-if-changed=src/infra/mimalloc.c");
        cc::Build::new()
            .include(include)
            .file("src/infra/mimalloc.c")
            .compile("oxidns_mimalloc");
    }
}
