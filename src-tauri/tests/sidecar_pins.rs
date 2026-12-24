// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The revisions `build.rs` compiles in are the ones the manifests name, and
//! its reader of those manifests refuses anything that is not a full one. The
//! public keys for signed helper downloads are the ones the build was given.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

// The same reader `build.rs` uses. Included here and not from `src/`, whose
// modules the contract tests walk.
#[path = "../build_support/sidecar_pins.rs"]
mod build_sidecar_pins;
#[path = "../build_support/verifying_keys.rs"]
mod build_verifying_keys;

use std::fs;
use std::path::Path;

#[test]
fn sidecar_pin_env_vars_match_vendor_and_shared_manifests() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let vendor_json =
        fs::read_to_string(manifest_dir.join("vendored/VENDOR.json")).expect("VENDOR.json");
    let sidecar_pins_json =
        fs::read_to_string(manifest_dir.join("../sidecar-pins.json")).expect("sidecar-pins.json");

    assert_eq!(
        env!("WAYLODE_DEVMAP_REV"),
        build_sidecar_pins::extract_devmap_rev(&vendor_json).unwrap()
    );
    assert_eq!(
        waylode_lib::tool_install::compat::DC_COMPAT_PIN_REV,
        build_sidecar_pins::extract_dc_compat_rev(&sidecar_pins_json).unwrap()
    );
    let expected_manvi = build_sidecar_pins::extract_manvi_rev(&sidecar_pins_json).unwrap();
    assert_eq!(env!("WAYLODE_MANVI_REV"), expected_manvi);
    assert_eq!(
        env!("WAYLODE_MANVI_GO_INSTALL"),
        build_sidecar_pins::manvi_go_install_spec(&expected_manvi)
    );
}

#[test]
fn sidecar_pin_parser_rejects_missing_malformed_or_mismatched_shas() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let sha_a = "a".repeat(40);
    let sha_b = "b".repeat(40);

    // Missing or non-40-hex manvi_rev fails.
    assert!(build_sidecar_pins::extract_manvi_rev("{}").is_err());
    assert!(build_sidecar_pins::extract_manvi_rev(r#"{"manvi_rev": "main"}"#).is_err());
    assert!(build_sidecar_pins::extract_manvi_rev(r#"{"manvi_rev": "5260fa88"}"#).is_err());
    assert!(build_sidecar_pins::extract_manvi_rev(&format!(
        r#"{{"manvi_rev": "{}"}}"#,
        "A".repeat(40)
    ))
    .is_err());
    assert_eq!(
        build_sidecar_pins::extract_manvi_rev(&format!(r#"{{"manvi_rev": "{sha_a}"}}"#)).unwrap(),
        sha_a
    );

    // VENDOR.json with matching devmap-* commits succeeds.
    let matching_vendor = format!(
        r#"{{
          "crates": [
            {{"name": "devmap-store", "origin": {{"repo": "devcouncil", "commit": "{sha_a}"}}}},
            {{"name": "devmap-query", "origin": {{"repo": "devcouncil", "commit": "{sha_a}"}}}}
          ]
        }}"#
    );
    assert_eq!(
        build_sidecar_pins::extract_devmap_rev(&matching_vendor).unwrap(),
        sha_a
    );

    // Disagreement across devmap-* crates fails.
    let mismatched_vendor = format!(
        r#"{{
          "crates": [
            {{"name": "devmap-store", "origin": {{"repo": "devcouncil", "commit": "{sha_a}"}}}},
            {{"name": "devmap-query", "origin": {{"repo": "devcouncil", "commit": "{sha_b}"}}}}
          ]
        }}"#
    );
    assert!(build_sidecar_pins::extract_devmap_rev(&mismatched_vendor).is_err());

    // Missing devmap-* entry or short SHA fails.
    assert!(build_sidecar_pins::extract_devmap_rev(r#"{"crates": []}"#).is_err());
    let short_sha_vendor = r#"{"crates": [{"name": "devmap-store", "origin": {"repo": "devcouncil", "commit": "a123c9ee"}}]}"#;
    assert!(build_sidecar_pins::extract_devmap_rev(short_sha_vendor).is_err());
}

/// Holds for a build without keys and for a release's build with them: the
/// release runs this suite with the variable its installers are built with.
#[test]
fn compiled_verifying_keys_are_the_ones_the_build_was_given() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let given = option_env!("WAYLODE_SIDECAR_VERIFYING_KEYS").unwrap_or_default();
    let given = build_verifying_keys::parse_verifying_keys(given).expect("build.rs accepted it");
    let compiled = waylode_lib::tool_install::release::PRODUCTION_SIDECAR_VERIFYING_KEYS;
    assert_eq!(compiled.len(), given.len());
    for (compiled, given) in compiled.iter().zip(&given) {
        assert_eq!(compiled.id, given.id);
        assert_eq!(compiled.bytes, given.bytes, "{}", given.id);
        // 32 bytes are not yet a key: about half of all values are none, and a
        // few are keys no signature is accepted for.
        let key = ed25519_dalek::VerifyingKey::from_bytes(&compiled.bytes)
            .unwrap_or_else(|error| panic!("{} is not an Ed25519 key: {error}", given.id));
        assert!(!key.is_weak(), "{} is a weak Ed25519 key", given.id);
    }
}
