// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration contract tests for embedded manifest-driven companion binary
//! compatibility verification in Waylode (GitPulse).
//!
//! Runs with `DC_COMPAT_BINARY` unset and without `dc-compat` on `PATH` to
//! prove the embedded verifier evaluates `packages/shared-contracts/schema-versions/v1.json`
//! directly and produces verdicts identical to the canonical golden vectors
//! and live DevCouncil companion binaries (`devmap`, `dcstore`).

use std::path::Path;

use serde::Deserialize;
use waylode_lib::tool_install::compat::{
    is_available, verify_binary, COMPAT_MANIFEST_DIGEST, EMBEDDED_MANIFEST_JSON, ENV_COMPAT_BINARY,
};

#[derive(Debug, Deserialize)]
struct GoldenFile {
    vectors: Vec<GoldenVector>,
}

#[derive(Debug, Deserialize)]
struct GoldenVector {
    id: String,
    binary: String,
    exit_code: i32,
    stdout: String,
    expect_ok: bool,
    expect_status: String,
    #[serde(default)]
    expect_mismatch_fields: Vec<String>,
    #[serde(default)]
    expect_missing_fields: Vec<String>,
}

#[test]
fn embedded_manifest_matches_shared_contracts() {
    assert!(
        is_available(),
        "embedded compat verifier must be available without dc-compat"
    );
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let v1_disk = std::fs::read_to_string(
        repo_root.join("packages/shared-contracts/schema-versions/v1.json"),
    )
    .expect("read vendored schema-versions/v1.json");
    assert_eq!(EMBEDDED_MANIFEST_JSON, v1_disk);

    let manifest_raw =
        std::fs::read_to_string(repo_root.join("packages/shared-contracts/manifest.json"))
            .expect("read packages/shared-contracts/manifest.json");
    let manifest_doc: serde_json::Value =
        serde_json::from_str(&manifest_raw).expect("parse manifest.json");
    let manifest_schema_digest = manifest_doc
        .get("files")
        .and_then(|f| f.get("schema-versions/v1.json"))
        .and_then(serde_json::Value::as_str)
        .expect("manifest.json must record schema-versions/v1.json sha256");
    assert_eq!(COMPAT_MANIFEST_DIGEST, manifest_schema_digest);
}

#[cfg(unix)]
#[test]
fn golden_vectors_match_embedded_verifier_without_dc_compat() {
    use std::os::unix::fs::PermissionsExt;

    let prev_compat = std::env::var(ENV_COMPAT_BINARY).ok();
    let prev_path = std::env::var("PATH").ok();
    unsafe {
        std::env::remove_var(ENV_COMPAT_BINARY);
        std::env::set_var("PATH", "");
    }

    let vectors_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../protocols/schema-versions/compat-golden-vectors.json");
    let raw = std::fs::read_to_string(&vectors_path).expect("read compat-golden-vectors.json");
    let golden: GoldenFile = serde_json::from_str(&raw).expect("parse compat-golden-vectors.json");
    assert!(
        !golden.vectors.is_empty(),
        "golden vectors must not be empty"
    );

    let dir = std::env::temp_dir().join(format!(
        "gitpulse-compat-contract-golden-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    for vec in &golden.vectors {
        let payload_path = dir.join(format!("{}.out", vec.id));
        std::fs::write(&payload_path, &vec.stdout).unwrap();
        let stub_path = dir.join(format!("stub-{}", vec.id));
        let script = format!(
            "#!/bin/sh\n/bin/cat '{}'\nexit {}\n",
            payload_path.display(),
            vec.exit_code
        );
        std::fs::write(&stub_path, script).unwrap();
        std::fs::set_permissions(&stub_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let stub_str = stub_path.to_string_lossy().to_string();
        let res = verify_binary(vec.binary.as_str(), &stub_str)
            .unwrap_or_else(|e| panic!("vector {} errored: {e}", vec.id));
        assert_eq!(res.ok, vec.expect_ok, "vector {} ok: {:?}", vec.id, res);
        assert_eq!(
            res.status, vec.expect_status,
            "vector {} status: {:?}",
            vec.id, res
        );

        let mut got_mm: Vec<String> = res.mismatches.iter().map(|m| m.field.clone()).collect();
        got_mm.sort();
        let mut exp_mm = vec.expect_mismatch_fields.clone();
        exp_mm.sort();
        assert_eq!(got_mm, exp_mm, "vector {} mismatch fields", vec.id);

        let mut got_missing = res.missing_fields.clone();
        got_missing.sort();
        let mut exp_missing = vec.expect_missing_fields.clone();
        exp_missing.sort();
        assert_eq!(got_missing, exp_missing, "vector {} missing fields", vec.id);
    }

    let _ = std::fs::remove_dir_all(&dir);
    if let Some(v) = prev_compat {
        unsafe { std::env::set_var(ENV_COMPAT_BINARY, v) };
    }
    if let Some(v) = prev_path {
        unsafe { std::env::set_var("PATH", v) };
    }
}

#[test]
fn live_companion_binaries_verify_without_dc_compat() {
    let prev_compat = std::env::var(ENV_COMPAT_BINARY).ok();
    let prev_path = std::env::var("PATH").ok();
    unsafe {
        std::env::remove_var(ENV_COMPAT_BINARY);
        std::env::set_var("PATH", "");
    }

    let devmap_bin = std::env::var("WAYLODE_LIVE_DEVMAP_BIN").ok().or_else(|| {
        let cand =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../DevCouncil/rust/target/debug/devmap");
        cand.exists().then(|| cand.display().to_string())
    });
    let dcstore_bin = std::env::var("WAYLODE_LIVE_DCSTORE_BIN").ok().or_else(|| {
        let cand = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../DevCouncil/rust/target/debug/dcstore");
        cand.exists().then(|| cand.display().to_string())
    });

    if let Some(ref p) = devmap_bin {
        let res = verify_binary("devmap", p)
            .expect("live devmap verification should succeed without dc-compat");
        assert!(
            res.ok && res.status == "compatible",
            "expected live devmap to be compatible, got: {:?}",
            res
        );
    }
    if let Some(ref p) = dcstore_bin {
        let res = verify_binary("dcstore", p)
            .expect("live dcstore verification should succeed without dc-compat");
        assert!(
            res.ok && res.status == "compatible",
            "expected live dcstore to be compatible, got: {:?}",
            res
        );
    }

    if let Some(v) = prev_compat {
        unsafe { std::env::set_var(ENV_COMPAT_BINARY, v) };
    }
    if let Some(v) = prev_path {
        unsafe { std::env::set_var("PATH", v) };
    }
}
