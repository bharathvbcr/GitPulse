//! Headless build script for `waylode-core` (zero Tauri/GTK/WebKit codegen).
//! Mirrors the compile-time metadata env vars (`WAYLODE_BUILD_ID`,
//! `WAYLODE_DC_REDACT_ENGINE`) and check-cfg flags expected by headless modules.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(apple_intelligence)");
    emit_engine_label();
    emit_build_id();
}

fn emit_build_id() {
    println!("cargo:rerun-if-env-changed=WAYLODE_BUILD_ID");
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown-target".to_string());
    let id = std::env::var("WAYLODE_BUILD_ID")
        .ok()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| format!("waylode-core {target}"));
    println!("cargo:rustc-env=WAYLODE_BUILD_ID={}", id.trim());
}

fn emit_engine_label() {
    let vendor_json = "../../src-tauri/vendored/VENDOR.json";
    let redact_toml = "../../src-tauri/vendored/dc-redact/Cargo.toml";
    println!("cargo:rerun-if-changed={vendor_json}");
    println!("cargo:rerun-if-changed={redact_toml}");
    let manifest = std::fs::read_to_string(redact_toml)
        .unwrap_or_else(|error| panic!("cannot read {redact_toml}: {error}"));
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("{redact_toml} has no `version = \"...\"` line"));
    let vendor = std::fs::read_to_string(vendor_json)
        .unwrap_or_else(|error| panic!("cannot read {vendor_json}: {error}"));
    let entry = vendor
        .split_once("\"name\": \"dc-redact\"")
        .unwrap_or_else(|| panic!("{vendor_json} has no dc-redact entry"))
        .1;
    let commit = entry
        .split_once("\"commit\": \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(commit, _)| commit)
        .unwrap_or_else(|| panic!("{vendor_json}'s dc-redact entry has no commit"));
    println!(
        "cargo:rustc-env=WAYLODE_DC_REDACT_ENGINE=dc-redact {version} (devcouncil@{})",
        &commit[..8]
    );
}
