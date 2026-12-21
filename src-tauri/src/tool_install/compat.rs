// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Client for the DevCouncil-owned `dc-compat` binary compatibility verifier.
//!
//! Pins the expected `dc-compat` wire protocol version and the SHA-256 hex
//! digest of `DevCouncil/protocols/schema-versions/v1.json`. Before trusting
//! any check result, this module verifies `dc-compat --version` in a neutral
//! temporary directory with a bounded timeout and fails closed if `dc-compat`
//! is missing, timed out, or reports an outdated manifest digest.

use std::collections::BTreeMap;
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::process;

/// Pinned `dc-compat` JSON-on-stdio wire protocol version.
pub const COMPAT_PROTOCOL_VERSION: u32 = 1;

/// Pinned SHA-256 hex digest of `packages/shared-contracts/schema-versions/v1.json`,
/// derived at compile time by `build.rs` to stay synchronized with `dc-compat`.
pub const COMPAT_MANIFEST_DIGEST: &str = env!("WAYLODE_COMPAT_MANIFEST_DIGEST");

/// Pinned DevCouncil commit SHA for `dc-compat`, derived at compile time from
/// `sidecar-pins.json` by `build.rs`.
pub const DC_COMPAT_PIN_REV: &str = env!("WAYLODE_DC_COMPAT_REV");

/// Optional environment variable pointing directly at the `dc-compat` binary.
pub const ENV_COMPAT_BINARY: &str = "DC_COMPAT_BINARY";

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_VERSION_BYTES: usize = 64 * 1024;
const MAX_CHECK_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Deserialize)]
struct CompatVersionReply {
    ok: bool,
    #[serde(default)]
    id: String,
    #[serde(default)]
    component: String,
    #[serde(default)]
    protocol_version: u32,
    #[serde(default)]
    manifest_digest: String,
}

#[derive(Debug, Clone, Serialize)]
struct CompatCheckRequest<'a> {
    protocol_version: u32,
    timeout_ms: u64,
    binaries: Vec<CompatBinaryTarget<'a>>,
}

#[derive(Debug, Clone, Serialize)]
struct CompatBinaryTarget<'a> {
    name: &'a str,
    path: &'a str,
}

/// One schema or capability mismatch reported by `dc-compat`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct CompatFieldMismatch {
    pub field: String,
    pub expected: Value,
    pub reported: Value,
}

/// Structured compatibility verdict for one companion binary.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CompatBinaryResult {
    pub name: String,
    pub path: String,
    pub ok: bool,
    pub status: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub expected: BTreeMap<String, Value>,
    #[serde(default)]
    pub reported: BTreeMap<String, Value>,
    #[serde(default)]
    pub mismatches: Vec<CompatFieldMismatch>,
    #[serde(default)]
    pub missing_fields: Vec<String>,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub remediation: String,
}

#[derive(Debug, Clone, Deserialize)]
struct CompatCheckResponse {
    protocol_version: u32,
    manifest_digest: String,
    results: Vec<CompatBinaryResult>,
}

/// Returns whether a component id is verified through the shared `dc-compat` CLI.
pub(crate) fn is_managed_by_compat(id: &str) -> bool {
    matches!(
        id,
        "devmap" | "dcstore" | "dcverify" | "dcgrep" | "devcouncil"
    )
}

/// Returns whether a `dc-compat` verifier binary is configured or present on PATH.
pub(crate) fn is_available() -> bool {
    resolve_compat_binary().is_ok()
}

fn resolve_compat_binary() -> Result<String, String> {
    if let Ok(override_path) = std::env::var(ENV_COMPAT_BINARY) {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    process::find_external_tool("dc-compat").ok_or_else(|| {
        format!(
            "shared compatibility verifier `dc-compat` not found on PATH (expected manifest digest {COMPAT_MANIFEST_DIGEST}); install matching DevCouncil release"
        )
    })
}

fn verify_compat_verifier(bin: &str) -> Result<(), String> {
    let mut cmd = Command::new(bin);
    cmd.arg("--version");
    cmd.current_dir(std::env::temp_dir());
    let run = process::run_bounded_capped(
        cmd,
        "dc-compat --version",
        VERSION_TIMEOUT,
        None,
        MAX_VERSION_BYTES,
    )
    .and_then(|r| r.require_complete("dc-compat --version"))
    .map_err(|e| format!("`dc-compat --version` failed: {}", e.into_message()))?;

    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        return Err(format!("`dc-compat --version` failed: {stderr}"));
    }

    let reply: CompatVersionReply = serde_json::from_slice(&run.stdout)
        .map_err(|e| format!("`dc-compat --version` returned invalid JSON: {e}"))?;

    if !reply.ok || (reply.id != "dc-compat" && reply.component != "dc-compat") {
        return Err(format!(
            "`dc-compat --version` reported unexpected identity {:?}",
            reply.id
        ));
    }
    if reply.protocol_version != COMPAT_PROTOCOL_VERSION {
        return Err(format!(
            "stale `dc-compat` verifier: protocol_version={}, expected={COMPAT_PROTOCOL_VERSION}; update dc-compat",
            reply.protocol_version
        ));
    }
    if reply.manifest_digest != COMPAT_MANIFEST_DIGEST {
        return Err(format!(
            "stale `dc-compat` verifier: manifest_digest={:?}, expected={COMPAT_MANIFEST_DIGEST:?}; update dc-compat to match DevCouncil v1.json",
            reply.manifest_digest
        ));
    }
    Ok(())
}

/// Verifies one companion binary through the shared `dc-compat` verifier.
///
/// Fails closed if `dc-compat` is missing, timed out, or reports an outdated
/// protocol version or manifest digest.
pub(crate) fn verify_binary(name: &str, path: &str) -> Result<CompatBinaryResult, String> {
    let compat_bin = resolve_compat_binary()?;
    verify_compat_verifier(&compat_bin)?;

    let req = CompatCheckRequest {
        protocol_version: COMPAT_PROTOCOL_VERSION,
        timeout_ms: CHECK_TIMEOUT.as_millis() as u64,
        binaries: vec![CompatBinaryTarget { name, path }],
    };
    let payload =
        serde_json::to_vec(&req).map_err(|e| format!("serialize dc-compat request: {e}"))?;

    let mut cmd = Command::new(&compat_bin);
    cmd.arg("check");
    cmd.current_dir(std::env::temp_dir());
    let run = process::run_bounded_capped(
        cmd,
        "dc-compat check",
        CHECK_TIMEOUT,
        Some(&payload),
        MAX_CHECK_BYTES,
    )
    .and_then(|r| r.require_complete("dc-compat check"))
    .map_err(|e| format!("`dc-compat check` failed: {}", e.into_message()))?;

    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        return Err(format!("`dc-compat check` failed: {stderr}"));
    }

    let resp: CompatCheckResponse = serde_json::from_slice(&run.stdout)
        .map_err(|e| format!("`dc-compat check` returned invalid JSON: {e}"))?;

    if resp.protocol_version != COMPAT_PROTOCOL_VERSION {
        return Err(format!(
            "stale `dc-compat` response: protocol_version={}, expected={COMPAT_PROTOCOL_VERSION}",
            resp.protocol_version
        ));
    }
    if resp.manifest_digest != COMPAT_MANIFEST_DIGEST {
        return Err(format!(
            "stale `dc-compat` response: manifest_digest={:?}, expected={COMPAT_MANIFEST_DIGEST:?}",
            resp.manifest_digest
        ));
    }
    resp.results
        .into_iter()
        .next()
        .ok_or_else(|| format!("`dc-compat check` returned no result for `{name}`"))
}

/// Formats structured expected vs reported schema diagnostics for UI/doctor output.
pub(crate) fn format_diagnostics(res: &CompatBinaryResult) -> String {
    let mut parts = Vec::new();
    if !res.detail.is_empty() {
        parts.push(res.detail.clone());
    }
    for m in &res.mismatches {
        parts.push(format!(
            "{}: expected={}, reported={}",
            m.field, m.expected, m.reported
        ));
    }
    if !res.missing_fields.is_empty() {
        parts.push(format!(
            "missing required field(s): {}",
            res.missing_fields.join(", ")
        ));
    }
    if !res.remediation.is_empty() {
        parts.push(format!("remediation: {}", res.remediation));
    }
    if parts.is_empty() {
        format!("{} status={}", res.name, res.status)
    } else {
        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[cfg(unix)]
    fn write_stub(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
        let mut perms = std::fs::metadata(&path).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod");
        path
    }

    #[cfg(unix)]
    #[test]
    fn refuses_stale_compat_verifier_manifest_digest() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "gitpulse-compat-stale-verifier-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let stub = write_stub(
            &dir,
            "dc-compat",
            &format!(
                "printf '%s\\n' '{{\"ok\":true,\"id\":\"dc-compat\",\"component\":\"dc-compat\",\"version\":\"0.2.4\",\"protocol_version\":{COMPAT_PROTOCOL_VERSION},\"manifest_digest\":\"0000000000000000000000000000000000000000000000000000000000000000\"}}'"
            ),
        );
        unsafe { std::env::set_var(ENV_COMPAT_BINARY, &stub) };
        let err = verify_binary("devmap", "/tmp/devmap").expect_err("stale verifier must fail");
        unsafe { std::env::remove_var(ENV_COMPAT_BINARY) };
        let _ = std::fs::remove_dir_all(&dir);

        assert!(err.contains("stale `dc-compat` verifier"), "{err}");
        assert!(err.contains(COMPAT_MANIFEST_DIGEST), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_stale_devmap_and_mixed_schema_dcstore_via_shared_verifier() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "gitpulse-compat-stale-companions-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let stub = write_stub(
            &dir,
            "dc-compat",
            &format!(
                r#"if [ "$1" = "--version" ]; then
  printf '%s\n' '{{"ok":true,"id":"dc-compat","component":"dc-compat","version":"0.2.5","protocol_version":{COMPAT_PROTOCOL_VERSION},"manifest_digest":"{COMPAT_MANIFEST_DIGEST}"}}'
  exit 0
fi
req=$(cat)
case "$req" in
  *'"name":"devmap"'*)
    printf '%s\n' '{{"ok":false,"protocol_version":{COMPAT_PROTOCOL_VERSION},"manifest_digest":"{COMPAT_MANIFEST_DIGEST}","verifier_version":"0.2.5","results":[{{"name":"devmap","path":"/tmp/devmap","ok":false,"status":"mixed_schema","expected":{{"expected_schema_version":45,"csr_graph_version":2,"resolution_reuse_epoch":"33"}},"reported":{{"expected_schema_version":45,"csr_graph_version":1}},"mismatches":[{{"field":"csr_graph_version","expected":2,"reported":1}}],"missing_fields":["resolution_reuse_epoch"],"detail":"devmap incompatible: csr_graph_version reported 1 (expected 2)","remediation":"Rebuild devmap."}}]}}'
    ;;
  *'"name":"dcstore"'*)
    printf '%s\n' '{{"ok":false,"protocol_version":{COMPAT_PROTOCOL_VERSION},"manifest_digest":"{COMPAT_MANIFEST_DIGEST}","verifier_version":"0.2.5","results":[{{"name":"dcstore","path":"/tmp/dcstore","ok":false,"status":"mixed_schema","expected":{{"schema_version":11,"workbench_schema":19}},"reported":{{"schema_version":10,"workbench_schema":19}},"mismatches":[{{"field":"schema_version","expected":11,"reported":10}}],"missing_fields":[],"detail":"dcstore incompatible: schema_version reported 10 (expected 11)","remediation":"Rebuild dcstore."}}]}}'
    ;;
esac"#
            ),
        );

        unsafe { std::env::set_var(ENV_COMPAT_BINARY, &stub) };
        let devmap_res = verify_binary("devmap", "/tmp/devmap").expect("compat response");
        let dcstore_res = verify_binary("dcstore", "/tmp/dcstore").expect("compat response");
        unsafe { std::env::remove_var(ENV_COMPAT_BINARY) };
        let _ = std::fs::remove_dir_all(&dir);

        assert!(!devmap_res.ok);
        assert_eq!(devmap_res.status, "mixed_schema");
        let devmap_diag = format_diagnostics(&devmap_res);
        assert!(
            devmap_diag.contains("csr_graph_version: expected=2, reported=1"),
            "{devmap_diag}"
        );
        assert!(
            devmap_diag.contains("resolution_reuse_epoch"),
            "{devmap_diag}"
        );

        assert!(!dcstore_res.ok);
        assert_eq!(dcstore_res.status, "mixed_schema");
        let dcstore_diag = format_diagnostics(&dcstore_res);
        assert!(
            dcstore_diag.contains("schema_version: expected=11, reported=10"),
            "{dcstore_diag}"
        );
    }

    #[test]
    fn compat_manifest_digest_matches_shared_contracts_v1_json() {
        use sha2::{Digest, Sha256};

        let contracts_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../packages/shared-contracts");
        let v1_bytes = std::fs::read(contracts_dir.join("schema-versions/v1.json"))
            .expect("read packages/shared-contracts/schema-versions/v1.json");
        let actual_sha256: String = Sha256::digest(&v1_bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(COMPAT_MANIFEST_DIGEST, actual_sha256);

        let manifest: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(contracts_dir.join("manifest.json"))
                .expect("read packages/shared-contracts/manifest.json"),
        )
        .expect("parse manifest.json");
        assert_eq!(
            manifest["files"]["schema-versions/v1.json"].as_str(),
            Some(COMPAT_MANIFEST_DIGEST)
        );
    }
}
