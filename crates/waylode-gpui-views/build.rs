// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Only `waylode-backend` links `waylode_lib`. Cargo scopes
    // `cargo:rustc-link-arg` to the defining package's own final link targets,
    // so this mirrors what the library's own build script passes to the
    // linker. Without the rpath, macOS ends the tests before `main`: it does
    // not find the Swift runtime.
    if std::env::var_os("CARGO_FEATURE_WAYLODE_BACKEND").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
    {
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,FoundationModels");
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
}
