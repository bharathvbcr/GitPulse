// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Cargo scopes `cargo:rustc-link-arg` to the defining package's own final
    // link targets, so linking `waylode_lib` requires mirroring here what its
    // own build script passes to the linker.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Its Swift runtime rpath and weak FoundationModels link.
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,FoundationModels");
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
    embed_windows_manifest();
}

/// Gives both programs and the test programs the application manifest that
/// `src-tauri/build.rs` gives its own.
///
/// With the `gui` feature, `waylode_lib` brought window code along that needs
/// version 6 of comctl32, and Windows loads that version only for a program
/// whose manifest asks for it. Without one, `waylode-worktree.exe` ended with
/// 0xC0000139 before `main` ran. The missing import was `TaskDialogIndirect`,
/// called in `muda` and `tauri-runtime-wry`; that is from reading the code, not
/// from the loader. This crate no longer turns `gui` on; the manifest stays,
/// as nobody has yet run the program on Windows without it.
fn embed_windows_manifest() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let crate_dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"),
    );
    let manifest = crate_dir
        .ancestors()
        .nth(2)
        .expect("this crate is two folders below the repository")
        .join("src-tauri")
        .join("tests.manifest");
    let path = manifest.display();
    assert!(manifest.is_file(), "there is no manifest at {path}");
    println!("cargo:rerun-if-changed={path}");
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{path}");
}
