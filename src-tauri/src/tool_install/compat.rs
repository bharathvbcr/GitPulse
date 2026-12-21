// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Embedded manifest-driven binary compatibility verifier for Waylode (GitPulse).
//!
//! Embeds `packages/shared-contracts/schema-versions/v1.json` at compile time
//! and verifies companion binaries (`devmap`, `dcstore`, `dcverify`, `dcgrep`,
//! `devcouncil`, `manvi-desktop`, `bank`) directly in-process inside a fresh
//! neutral temporary directory with bounded timeouts and output caps — no
//! external `dc-compat` binary on `PATH` is required.
//!
//! When `DC_COMPAT_BINARY` is explicitly set in the environment, delegates to
//! that binary after fail-closed protocol version and manifest digest checks.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::process;

/// Embedded canonical schema-version manifest synced from DevCouncil.
pub const EMBEDDED_MANIFEST_JSON: &str =
    include_str!("../../../packages/shared-contracts/schema-versions/v1.json");

/// Pinned `dc-compat` JSON-on-stdio wire protocol version.
pub const COMPAT_PROTOCOL_VERSION: u32 = 1;

/// Pinned SHA-256 hex digest of `packages/shared-contracts/schema-versions/v1.json`,
/// derived at compile time by `build.rs` to stay synchronized with `dc-compat`.
pub const COMPAT_MANIFEST_DIGEST: &str = env!("WAYLODE_COMPAT_MANIFEST_DIGEST");

/// Pinned DevCouncil commit SHA for `dc-compat`, derived at compile time from
/// `sidecar-pins.json` by `build.rs`.
pub const DC_COMPAT_PIN_REV: &str = env!("WAYLODE_DC_COMPAT_REV");

/// Optional environment variable pointing directly at an external `dc-compat` binary.
pub const ENV_COMPAT_BINARY: &str = "DC_COMPAT_BINARY";

/// Required File Explorer capability flags for `dcgrep`.
const REQUIRED_DCGREP_CAPABILITIES: &[&str] = &[
    "fixed_strings",
    "include_hidden",
    "preserve_whitespace",
    "include_oversized",
    "include_symlinks",
    "precompose_unicode",
    "include_devcouncil",
    "ignore_dot_ignore",
    "include_git_tracked",
];

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_VERSION_BYTES: usize = 64 * 1024;
const MAX_CHECK_BYTES: usize = 256 * 1024;
const MAX_PROBE_OUTPUT_BYTES: usize = 512 * 1024;

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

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

/// One schema or capability mismatch reported by compatibility verification.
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

/// Parsed schema expectations from the embedded `schema-versions/v1.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ManifestSchemas {
    devmap_store_current: i64,
    devmap_store_min_reader: i64,
    devmap_extraction: String,
    devmap_code_graph: i64,
    devmap_resolution_reuse_epoch: String,
    devmap_stack_lease_format: i64,
    devmap_host_contract: i64,
    devmap_csr_graph: i64,
    dc_store_schema: i64,
    dc_store_workbench: i64,
    dc_verify_schema: i64,
    dc_verify_evidence_schema: i64,
    dc_grep_schema: i64,
    devcouncil_protocol: i64,
    manvi_desktop_protocol: i64,
    jarvis_bank_schema: i64,
}

impl ManifestSchemas {
    fn embedded() -> Result<Self, String> {
        Self::from_json_str(EMBEDDED_MANIFEST_JSON)
    }

    fn from_json_str(raw: &str) -> Result<Self, String> {
        let doc: Value =
            serde_json::from_str(raw).map_err(|e| format!("invalid manifest JSON: {e}"))?;
        let req_i64 = |group: &str, key: &str| -> Result<i64, String> {
            doc.get(group)
                .and_then(|g| g.get(key))
                .and_then(Value::as_i64)
                .ok_or_else(|| format!("manifest missing integer {group}.{key}"))
        };
        let req_str_or_int = |group: &str, key: &str| -> Result<String, String> {
            let v = doc
                .get(group)
                .and_then(|g| g.get(key))
                .ok_or_else(|| format!("manifest missing {group}.{key}"))?;
            if let Some(s) = v.as_str() {
                return Ok(s.to_string());
            }
            if let Some(n) = v.as_i64() {
                return Ok(n.to_string());
            }
            Err(format!("manifest {group}.{key} must be string or integer"))
        };

        Ok(Self {
            devmap_store_current: req_i64("devmap_store", "current_schema_version")?,
            devmap_store_min_reader: req_i64("devmap_store", "min_reader_schema_version")?,
            devmap_extraction: req_str_or_int("devmap_formats", "extraction_schema_version")?,
            devmap_code_graph: req_i64("devmap_formats", "code_graph_schema_version")?,
            devmap_resolution_reuse_epoch: req_str_or_int(
                "devmap_formats",
                "resolution_reuse_epoch",
            )?,
            devmap_stack_lease_format: req_i64("devmap_formats", "stack_lease_format")?,
            devmap_host_contract: req_i64("devmap_formats", "host_contract_version")?,
            devmap_csr_graph: req_i64("devmap_formats", "csr_graph_version")?,
            dc_store_schema: req_i64("dc_store", "schema_version")?,
            dc_store_workbench: req_i64("dc_store", "workbench_schema")?,
            dc_verify_schema: req_i64("dc_verify", "schema_version")?,
            dc_verify_evidence_schema: req_i64("dc_verify", "evidence_schema_version")?,
            dc_grep_schema: req_i64("dc_grep", "schema_version")?,
            devcouncil_protocol: req_i64("devcouncil", "protocol_version")?,
            manvi_desktop_protocol: req_i64("manvi_desktop", "protocol_version")?,
            jarvis_bank_schema: req_i64("jarvis_bank", "schema_version")?,
        })
    }
}

struct NeutralTempDir {
    path: PathBuf,
}

impl NeutralTempDir {
    fn create() -> Result<Self, String> {
        let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("dc-compat-probe-{pid}-{seq}"));
        std::fs::create_dir_all(&path)
            .map_err(|e| format!("failed to create neutral temp dir {}: {e}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for NeutralTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Returns whether a component id is verified through the embedded manifest verifier.
pub(crate) fn is_managed_by_compat(id: &str) -> bool {
    matches!(
        id,
        "devmap" | "dcstore" | "dcverify" | "dcgrep" | "devcouncil"
    )
}

/// Embedded manifest-driven compatibility verification is always available
/// without requiring an external `dc-compat` binary on `PATH`.
pub fn is_available() -> bool {
    true
}

fn explicit_compat_binary_override() -> Option<String> {
    std::env::var(ENV_COMPAT_BINARY)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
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

fn verify_binary_via_external(
    compat_bin: &str,
    name: &str,
    path: &str,
) -> Result<CompatBinaryResult, String> {
    verify_compat_verifier(compat_bin)?;

    let req = CompatCheckRequest {
        protocol_version: COMPAT_PROTOCOL_VERSION,
        timeout_ms: CHECK_TIMEOUT.as_millis() as u64,
        binaries: vec![CompatBinaryTarget { name, path }],
    };
    let payload =
        serde_json::to_vec(&req).map_err(|e| format!("serialize dc-compat request: {e}"))?;

    let mut cmd = Command::new(compat_bin);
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

/// Verifies one companion binary against the embedded `schema-versions/v1.json`
/// manifest directly (without requiring `dc-compat` on `PATH`), or through an
/// explicitly configured `DC_COMPAT_BINARY` override if set.
pub fn verify_binary(name: &str, path: &str) -> Result<CompatBinaryResult, String> {
    if let Some(compat_bin) = explicit_compat_binary_override() {
        return verify_binary_via_external(&compat_bin, name, path);
    }
    verify_binary_embedded(name, path)
}

fn canonical_binary_kind(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "devmap" | "devmap-cli" => Some("devmap"),
        "dcstore" | "dc-store" => Some("dcstore"),
        "dcverify" | "dc-verify" | "verifier" => Some("dcverify"),
        "dcgrep" | "dc-grep" => Some("dcgrep"),
        "devcouncil" | "host" => Some("devcouncil"),
        "manvi-desktop" | "broker" => Some("manvi-desktop"),
        "bank" | "jarvis-bank" | "bank-demo" => Some("bank"),
        _ => None,
    }
}

fn expected_map_for(kind: &str, m: &ManifestSchemas) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    match kind {
        "devmap" => {
            map.insert(
                "expected_schema_version".into(),
                json!(m.devmap_store_current),
            );
            map.insert(
                "code_graph_schema_version".into(),
                json!(m.devmap_code_graph),
            );
            map.insert("csr_graph_version".into(), json!(m.devmap_csr_graph));
            map.insert(
                "extraction_schema_version".into(),
                json!(m.devmap_extraction),
            );
            map.insert(
                "resolution_reuse_epoch".into(),
                json!(m.devmap_resolution_reuse_epoch),
            );
            map.insert(
                "host_contract_version".into(),
                json!(m.devmap_host_contract),
            );
        }
        "dcstore" => {
            map.insert("schema_version".into(), json!(m.dc_store_schema));
            map.insert("workbench_schema".into(), json!(m.dc_store_workbench));
        }
        "dcverify" => {
            map.insert("schema_version".into(), json!(m.dc_verify_schema));
            map.insert(
                "evidence_schema_versions".into(),
                json!([m.dc_verify_evidence_schema]),
            );
        }
        "dcgrep" => {
            map.insert("schema_version".into(), json!(m.dc_grep_schema));
            for cap in REQUIRED_DCGREP_CAPABILITIES {
                map.insert(format!("capabilities.{cap}"), json!(true));
            }
        }
        "devcouncil" => {
            map.insert("protocol_version".into(), json!(m.devcouncil_protocol));
        }
        "manvi-desktop" => {
            map.insert("protocol_version".into(), json!(m.manvi_desktop_protocol));
        }
        "bank" => {
            map.insert("schema_version".into(), json!(m.jarvis_bank_schema));
        }
        _ => {}
    }
    map
}

fn remediation_for(kind: &str) -> String {
    match kind {
        "devmap" | "dcstore" | "dcverify" | "dcgrep" | "devcouncil" => {
            format!("Rebuild or reinstall `{kind}` from the matching DevCouncil release.")
        }
        "manvi-desktop" => {
            "Rebuild `manvi-desktop` from the matching Manvi release (`go run ./cmd/dev build` in Jarvis or `cargo build -p manvi-desktop` in Manvi).".to_string()
        }
        "bank" => {
            "Rebuild `jarvis-bank` from the matching Jarvis release (`go run ./cmd/dev build`).".to_string()
        }
        _ => "Rebuild or reinstall the companion binary.".to_string(),
    }
}

fn unavailable_result(
    name: &str,
    path: &str,
    expected: BTreeMap<String, Value>,
    detail: String,
    remediation: String,
) -> CompatBinaryResult {
    CompatBinaryResult {
        name: name.to_string(),
        path: path.to_string(),
        ok: false,
        status: "unavailable".into(),
        version: None,
        expected,
        reported: BTreeMap::new(),
        mismatches: Vec::new(),
        missing_fields: Vec::new(),
        detail,
        remediation,
    }
}

fn identity_mismatch_result(
    name: &str,
    path: &str,
    expected: BTreeMap<String, Value>,
    reported_id: String,
    remediation: String,
) -> CompatBinaryResult {
    CompatBinaryResult {
        name: name.to_string(),
        path: path.to_string(),
        ok: false,
        status: "identity_mismatch".into(),
        version: None,
        expected,
        reported: BTreeMap::new(),
        mismatches: Vec::new(),
        missing_fields: Vec::new(),
        detail: format!("{name} reported unexpected component identity {reported_id:?}"),
        remediation,
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_checks(
    name: &str,
    path: &str,
    kind: &str,
    version: Option<String>,
    expected: BTreeMap<String, Value>,
    reported: BTreeMap<String, Value>,
    mismatches: Vec<CompatFieldMismatch>,
    missing_fields: Vec<String>,
    matched_count: usize,
) -> CompatBinaryResult {
    if mismatches.is_empty() && missing_fields.is_empty() {
        return CompatBinaryResult {
            name: name.to_string(),
            path: path.to_string(),
            ok: true,
            status: "compatible".into(),
            version,
            expected,
            reported,
            mismatches,
            missing_fields,
            detail: format!("{kind} compatibility verified against manifest"),
            remediation: String::new(),
        };
    }

    let status = if !mismatches.is_empty() && matched_count > 0 {
        "mixed_schema"
    } else if !mismatches.is_empty() {
        "stale"
    } else if matched_count > 0 {
        "mixed_schema"
    } else {
        "missing_fields"
    };

    let mut parts = Vec::new();
    for m in &mismatches {
        parts.push(format!(
            "{} reported {} (expected {})",
            m.field, m.reported, m.expected
        ));
    }
    if !missing_fields.is_empty() {
        parts.push(format!(
            "missing required field(s): {}",
            missing_fields.join(", ")
        ));
    }

    CompatBinaryResult {
        name: name.to_string(),
        path: path.to_string(),
        ok: false,
        status: status.into(),
        version,
        expected,
        reported,
        mismatches,
        missing_fields,
        detail: format!("{kind} incompatible: {}", parts.join("; ")),
        remediation: remediation_for(kind),
    }
}

fn check_identity(obj: &serde_json::Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    let keys = ["id", "component", "store", "verifier", "searcher"];
    let mut found = Vec::new();
    for key in keys {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            found.push(s);
        }
    }
    if found.is_empty() {
        return Ok(());
    }
    let matched = found.iter().any(|reported| {
        let rep = reported.trim().to_ascii_lowercase();
        allowed.iter().any(|a| rep == *a)
    });
    if matched {
        Ok(())
    } else {
        Err(found[0].to_string())
    }
}

fn extract_string_or_int(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    val.as_i64().map(|n| n.to_string())
}

fn run_json_probe(bin: &str, args: &[&str], neutral_dir: &Path) -> Result<Value, String> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    cmd.current_dir(neutral_dir);
    let label = format!("{bin} {}", args.join(" "));
    let run = process::run_bounded_capped(cmd, &label, PROBE_TIMEOUT, None, MAX_PROBE_OUTPUT_BYTES)
        .and_then(|r| r.require_complete(&label))
        .map_err(|e| format!("`{label}` failed: {}", e.into_message()))?;

    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            return Err(format!("`{label}` exited with non-zero status"));
        }
        return Err(format!(
            "`{label}` failed: {}",
            detail.chars().take(240).collect::<String>()
        ));
    }

    let stdout_text = String::from_utf8_lossy(&run.stdout);
    let trimmed = stdout_text.trim();
    if trimmed.is_empty() {
        return Err(format!("`{label}` produced empty stdout"));
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Ok(v);
    }
    if let Some(last) = trimmed.lines().last() {
        if let Ok(v) = serde_json::from_str::<Value>(last.trim()) {
            return Ok(v);
        }
    }
    Err(format!("`{label}` did not emit valid JSON"))
}

fn verify_binary_embedded(name: &str, path: &str) -> Result<CompatBinaryResult, String> {
    let manifest = ManifestSchemas::embedded()?;
    let Some(kind) = canonical_binary_kind(name) else {
        return Ok(CompatBinaryResult {
            name: name.to_string(),
            path: path.to_string(),
            ok: false,
            status: "unavailable".into(),
            version: None,
            expected: BTreeMap::new(),
            reported: BTreeMap::new(),
            mismatches: Vec::new(),
            missing_fields: Vec::new(),
            detail: format!("unknown companion binary type {name:?}"),
            remediation: "Pass a supported companion binary name (devmap, dcstore, dcverify, dcgrep, devcouncil, manvi-desktop, bank).".into(),
        });
    };

    if path.trim().is_empty() {
        return Ok(unavailable_result(
            name,
            path,
            expected_map_for(kind, &manifest),
            format!("no binary path supplied for {name}"),
            remediation_for(kind),
        ));
    }

    let temp_dir = NeutralTempDir::create()?;
    let res = match kind {
        "devmap" => check_devmap(name, path, &manifest, temp_dir.path()),
        "dcstore" => check_dcstore(name, path, &manifest, temp_dir.path()),
        "dcverify" => check_dcverify(name, path, &manifest, temp_dir.path()),
        "dcgrep" => check_dcgrep(name, path, &manifest, temp_dir.path()),
        "devcouncil" => check_devcouncil(name, path, &manifest, temp_dir.path()),
        "manvi-desktop" => check_manvi_desktop(name, path, &manifest, temp_dir.path()),
        "bank" => check_bank(name, path, &manifest, temp_dir.path()),
        _ => unreachable!(),
    };
    Ok(res)
}

fn check_devmap(
    name: &str,
    path: &str,
    manifest: &ManifestSchemas,
    neutral_dir: &Path,
) -> CompatBinaryResult {
    let expected = expected_map_for("devmap", manifest);
    let doc = match run_json_probe(path, &["doctor", "--json"], neutral_dir) {
        Ok(v) => v,
        Err(err) => {
            return unavailable_result(name, path, expected, err, remediation_for("devmap"))
        }
    };

    let version = doc
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut reported = BTreeMap::new();
    let mut mismatches = Vec::new();
    let mut missing_fields = Vec::new();
    let mut matched = 0usize;

    // Forward shared-contracts handshake metadata if reported by devmap doctor --json.
    for key in ["contract_package_version", "contract_manifest_digest"] {
        if let Some(s) = doc
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            reported.insert(key.into(), json!(s));
        }
    }

    let int_checks: &[(&str, i64)] = &[
        ("expected_schema_version", manifest.devmap_store_current),
        ("code_graph_schema_version", manifest.devmap_code_graph),
        ("csr_graph_version", manifest.devmap_csr_graph),
        ("host_contract_version", manifest.devmap_host_contract),
    ];

    for &(field, want) in int_checks {
        match doc.get(field).and_then(Value::as_i64) {
            Some(actual) => {
                reported.insert(field.into(), json!(actual));
                if actual == want {
                    matched += 1;
                } else {
                    mismatches.push(CompatFieldMismatch {
                        field: field.into(),
                        expected: json!(want),
                        reported: json!(actual),
                    });
                }
            }
            None => missing_fields.push(field.into()),
        }
    }

    let str_checks: &[(&str, &str)] = &[
        ("extraction_schema_version", &manifest.devmap_extraction),
        (
            "resolution_reuse_epoch",
            &manifest.devmap_resolution_reuse_epoch,
        ),
    ];

    for &(field, want) in str_checks {
        match doc.get(field).and_then(extract_string_or_int) {
            Some(actual) => {
                reported.insert(field.into(), json!(actual));
                if actual == want {
                    matched += 1;
                } else {
                    mismatches.push(CompatFieldMismatch {
                        field: field.into(),
                        expected: json!(want),
                        reported: json!(actual),
                    });
                }
            }
            None => missing_fields.push(field.into()),
        }
    }

    finalize_checks(
        name,
        path,
        "devmap",
        version,
        expected,
        reported,
        mismatches,
        missing_fields,
        matched,
    )
}

fn check_dcstore(
    name: &str,
    path: &str,
    manifest: &ManifestSchemas,
    neutral_dir: &Path,
) -> CompatBinaryResult {
    let expected = expected_map_for("dcstore", manifest);
    let doc = match run_json_probe(path, &["--version"], neutral_dir) {
        Ok(v) => v,
        Err(err) => {
            return unavailable_result(name, path, expected, err, remediation_for("dcstore"))
        }
    };
    let Some(obj) = doc.as_object() else {
        return unavailable_result(
            name,
            path,
            expected,
            "dcstore --version did not return a JSON object".into(),
            remediation_for("dcstore"),
        );
    };
    if let Err(bad_id) = check_identity(obj, &["dcstore", "dc-store"]) {
        return identity_mismatch_result(name, path, expected, bad_id, remediation_for("dcstore"));
    }

    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut reported = BTreeMap::new();
    let mut mismatches = Vec::new();
    let mut missing_fields = Vec::new();
    let mut matched = 0usize;

    for &(field, want) in &[
        ("schema_version", manifest.dc_store_schema),
        ("workbench_schema", manifest.dc_store_workbench),
    ] {
        match obj.get(field).and_then(Value::as_i64) {
            Some(actual) => {
                reported.insert(field.into(), json!(actual));
                if actual == want {
                    matched += 1;
                } else {
                    mismatches.push(CompatFieldMismatch {
                        field: field.into(),
                        expected: json!(want),
                        reported: json!(actual),
                    });
                }
            }
            None => missing_fields.push(field.into()),
        }
    }

    finalize_checks(
        name,
        path,
        "dcstore",
        version,
        expected,
        reported,
        mismatches,
        missing_fields,
        matched,
    )
}

fn check_dcverify(
    name: &str,
    path: &str,
    manifest: &ManifestSchemas,
    neutral_dir: &Path,
) -> CompatBinaryResult {
    let expected = expected_map_for("dcverify", manifest);
    let doc = match run_json_probe(path, &["health"], neutral_dir) {
        Ok(v) => v,
        Err(err) => {
            return unavailable_result(name, path, expected, err, remediation_for("dcverify"))
        }
    };
    let Some(obj) = doc.as_object() else {
        return unavailable_result(
            name,
            path,
            expected,
            "dcverify health did not return a JSON object".into(),
            remediation_for("dcverify"),
        );
    };
    if obj.get("ok").and_then(Value::as_bool) != Some(true) {
        return unavailable_result(
            name,
            path,
            expected,
            "dcverify health reported ok != true".into(),
            remediation_for("dcverify"),
        );
    }
    if let Err(bad_id) = check_identity(obj, &["dcverify", "dc-verify"]) {
        return identity_mismatch_result(name, path, expected, bad_id, remediation_for("dcverify"));
    }

    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut reported = BTreeMap::new();
    let mut mismatches = Vec::new();
    let mut missing_fields = Vec::new();
    let mut matched = 0usize;

    match obj.get("schema_version").and_then(Value::as_i64) {
        Some(actual) => {
            reported.insert("schema_version".into(), json!(actual));
            if actual == manifest.dc_verify_schema {
                matched += 1;
            } else {
                mismatches.push(CompatFieldMismatch {
                    field: "schema_version".into(),
                    expected: json!(manifest.dc_verify_schema),
                    reported: json!(actual),
                });
            }
        }
        None => missing_fields.push("schema_version".into()),
    }

    match obj
        .get("evidence_schema_versions")
        .and_then(Value::as_array)
    {
        Some(arr) => {
            let nums: Vec<i64> = arr.iter().filter_map(Value::as_i64).collect();
            reported.insert("evidence_schema_versions".into(), json!(nums));
            if nums.contains(&manifest.dc_verify_evidence_schema) {
                matched += 1;
            } else {
                mismatches.push(CompatFieldMismatch {
                    field: "evidence_schema_versions".into(),
                    expected: json!([manifest.dc_verify_evidence_schema]),
                    reported: json!(nums),
                });
            }
        }
        None => missing_fields.push("evidence_schema_versions".into()),
    }

    finalize_checks(
        name,
        path,
        "dcverify",
        version,
        expected,
        reported,
        mismatches,
        missing_fields,
        matched,
    )
}

fn check_dcgrep(
    name: &str,
    path: &str,
    manifest: &ManifestSchemas,
    neutral_dir: &Path,
) -> CompatBinaryResult {
    let expected = expected_map_for("dcgrep", manifest);
    let doc = match run_json_probe(path, &["health"], neutral_dir) {
        Ok(v) => v,
        Err(err) => {
            return unavailable_result(name, path, expected, err, remediation_for("dcgrep"))
        }
    };
    let Some(obj) = doc.as_object() else {
        return unavailable_result(
            name,
            path,
            expected,
            "dcgrep health did not return a JSON object".into(),
            remediation_for("dcgrep"),
        );
    };
    if obj.get("ok").and_then(Value::as_bool) != Some(true) {
        return unavailable_result(
            name,
            path,
            expected,
            "dcgrep health reported ok != true".into(),
            remediation_for("dcgrep"),
        );
    }
    if let Err(bad_id) = check_identity(obj, &["dcgrep", "dc-grep"]) {
        return identity_mismatch_result(name, path, expected, bad_id, remediation_for("dcgrep"));
    }

    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut reported = BTreeMap::new();
    let mut mismatches = Vec::new();
    let mut missing_fields = Vec::new();
    let mut matched = 0usize;

    match obj.get("schema_version").and_then(Value::as_i64) {
        Some(actual) => {
            reported.insert("schema_version".into(), json!(actual));
            if actual == manifest.dc_grep_schema {
                matched += 1;
            } else {
                mismatches.push(CompatFieldMismatch {
                    field: "schema_version".into(),
                    expected: json!(manifest.dc_grep_schema),
                    reported: json!(actual),
                });
            }
        }
        None => missing_fields.push("schema_version".into()),
    }

    match obj.get("capabilities").and_then(Value::as_object) {
        Some(caps) => {
            for &cap in REQUIRED_DCGREP_CAPABILITIES {
                let field = format!("capabilities.{cap}");
                match caps.get(cap).and_then(Value::as_bool) {
                    Some(true) => {
                        reported.insert(field, json!(true));
                        matched += 1;
                    }
                    Some(false) => {
                        reported.insert(field.clone(), json!(false));
                        mismatches.push(CompatFieldMismatch {
                            field,
                            expected: json!(true),
                            reported: json!(false),
                        });
                    }
                    None => missing_fields.push(field),
                }
            }
        }
        None => {
            missing_fields.push("capabilities".into());
        }
    }

    finalize_checks(
        name,
        path,
        "dcgrep",
        version,
        expected,
        reported,
        mismatches,
        missing_fields,
        matched,
    )
}

fn check_devcouncil(
    name: &str,
    path: &str,
    manifest: &ManifestSchemas,
    neutral_dir: &Path,
) -> CompatBinaryResult {
    let expected = expected_map_for("devcouncil", manifest);
    let doc = match run_json_probe(path, &["version", "--json"], neutral_dir) {
        Ok(v) => v,
        Err(err) => {
            return unavailable_result(name, path, expected, err, remediation_for("devcouncil"))
        }
    };
    let Some(obj) = doc.as_object() else {
        return unavailable_result(
            name,
            path,
            expected,
            "devcouncil version --json did not return a JSON object".into(),
            remediation_for("devcouncil"),
        );
    };
    if obj.get("ok").and_then(Value::as_bool) != Some(true) {
        return unavailable_result(
            name,
            path,
            expected,
            "devcouncil version --json reported ok != true".into(),
            remediation_for("devcouncil"),
        );
    }
    if let Err(bad_id) = check_identity(obj, &["host", "devcouncil"]) {
        return identity_mismatch_result(
            name,
            path,
            expected,
            bad_id,
            remediation_for("devcouncil"),
        );
    }

    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let mut reported = BTreeMap::new();
    let mut mismatches = Vec::new();
    let mut missing_fields = Vec::new();
    let mut matched = 0usize;

    if version.is_none() {
        missing_fields.push("version".into());
    }

    match obj.get("protocol_version").and_then(Value::as_i64) {
        Some(actual) => {
            reported.insert("protocol_version".into(), json!(actual));
            if actual == manifest.devcouncil_protocol {
                matched += 1;
            } else {
                mismatches.push(CompatFieldMismatch {
                    field: "protocol_version".into(),
                    expected: json!(manifest.devcouncil_protocol),
                    reported: json!(actual),
                });
            }
        }
        None => missing_fields.push("protocol_version".into()),
    }

    finalize_checks(
        name,
        path,
        "devcouncil",
        version,
        expected,
        reported,
        mismatches,
        missing_fields,
        matched,
    )
}

fn check_manvi_desktop(
    name: &str,
    path: &str,
    manifest: &ManifestSchemas,
    neutral_dir: &Path,
) -> CompatBinaryResult {
    let expected = expected_map_for("manvi-desktop", manifest);
    let doc = match run_json_probe(path, &["--version"], neutral_dir) {
        Ok(v) => v,
        Err(err) => {
            return unavailable_result(name, path, expected, err, remediation_for("manvi-desktop"))
        }
    };
    let Some(obj) = doc.as_object() else {
        return unavailable_result(
            name,
            path,
            expected,
            "manvi-desktop --version did not return a JSON object".into(),
            remediation_for("manvi-desktop"),
        );
    };
    if obj.get("ok").and_then(Value::as_bool) != Some(true) {
        return unavailable_result(
            name,
            path,
            expected,
            "manvi-desktop --version reported ok != true".into(),
            remediation_for("manvi-desktop"),
        );
    }
    if let Err(bad_id) = check_identity(obj, &["manvi-desktop", "broker"]) {
        return identity_mismatch_result(
            name,
            path,
            expected,
            bad_id,
            remediation_for("manvi-desktop"),
        );
    }

    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let mut reported = BTreeMap::new();
    let mut mismatches = Vec::new();
    let mut missing_fields = Vec::new();
    let mut matched = 0usize;

    if version.is_none() {
        missing_fields.push("version".into());
    }

    match obj.get("protocol_version").and_then(Value::as_i64) {
        Some(actual) => {
            reported.insert("protocol_version".into(), json!(actual));
            if actual == manifest.manvi_desktop_protocol {
                matched += 1;
            } else {
                mismatches.push(CompatFieldMismatch {
                    field: "protocol_version".into(),
                    expected: json!(manifest.manvi_desktop_protocol),
                    reported: json!(actual),
                });
            }
        }
        None => missing_fields.push("protocol_version".into()),
    }

    finalize_checks(
        name,
        path,
        "manvi-desktop",
        version,
        expected,
        reported,
        mismatches,
        missing_fields,
        matched,
    )
}

fn check_bank(
    name: &str,
    path: &str,
    manifest: &ManifestSchemas,
    neutral_dir: &Path,
) -> CompatBinaryResult {
    let expected = expected_map_for("bank", manifest);
    let doc = match run_json_probe(path, &["--version"], neutral_dir) {
        Ok(v) => v,
        Err(err) => return unavailable_result(name, path, expected, err, remediation_for("bank")),
    };
    let Some(obj) = doc.as_object() else {
        return unavailable_result(
            name,
            path,
            expected,
            "bank --version did not return a JSON object".into(),
            remediation_for("bank"),
        );
    };
    if obj.get("ok").and_then(Value::as_bool) != Some(true) {
        return unavailable_result(
            name,
            path,
            expected,
            "bank --version reported ok != true".into(),
            remediation_for("bank"),
        );
    }
    if let Err(bad_id) = check_identity(obj, &["bank", "jarvis-bank", "bank-demo"]) {
        return identity_mismatch_result(name, path, expected, bad_id, remediation_for("bank"));
    }

    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let mut reported = BTreeMap::new();
    let mut mismatches = Vec::new();
    let mut missing_fields = Vec::new();
    let mut matched = 0usize;

    if version.is_none() {
        missing_fields.push("version".into());
    }

    match obj.get("schema_version").and_then(Value::as_i64) {
        Some(actual) => {
            reported.insert("schema_version".into(), json!(actual));
            if actual == manifest.jarvis_bank_schema {
                matched += 1;
            } else {
                mismatches.push(CompatFieldMismatch {
                    field: "schema_version".into(),
                    expected: json!(manifest.jarvis_bank_schema),
                    reported: json!(actual),
                });
            }
        }
        None => missing_fields.push("schema_version".into()),
    }

    finalize_checks(
        name,
        path,
        "bank",
        version,
        expected,
        reported,
        mismatches,
        missing_fields,
        matched,
    )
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

    #[cfg(unix)]
    #[test]
    fn golden_vectors_match_embedded_verifier_without_dc_compat() {
        #[derive(Deserialize)]
        struct GoldenFile {
            vectors: Vec<GoldenVector>,
        }
        #[derive(Deserialize)]
        struct GoldenVector {
            id: String,
            binary: String,
            exit_code: i32,
            stdout: String,
            stderr: String,
            expect_ok: bool,
            expect_status: String,
            expect_mismatch_fields: Vec<String>,
            expect_missing_fields: Vec<String>,
        }

        let _guard = ENV_LOCK.lock().unwrap();
        unsafe { std::env::remove_var(ENV_COMPAT_BINARY) };

        let vectors_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../protocols/schema-versions/compat-golden-vectors.json");
        let raw = std::fs::read_to_string(&vectors_path).expect("read compat-golden-vectors.json");
        let golden: GoldenFile =
            serde_json::from_str(&raw).expect("parse compat-golden-vectors.json");
        assert!(
            !golden.vectors.is_empty(),
            "golden vectors must not be empty"
        );

        let dir =
            std::env::temp_dir().join(format!("gitpulse-compat-golden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        for v in &golden.vectors {
            let out_file = dir.join(format!("{}.stdout", v.id));
            let err_file = dir.join(format!("{}.stderr", v.id));
            std::fs::write(&out_file, &v.stdout).unwrap();
            std::fs::write(&err_file, &v.stderr).unwrap();
            let stub = write_stub(
                &dir,
                &v.id,
                &format!(
                    "/bin/cat '{}'\n/bin/cat '{}' >&2\nexit {}",
                    out_file.display(),
                    err_file.display(),
                    v.exit_code
                ),
            );
            let res =
                verify_binary(&v.binary, &stub.display().to_string()).expect("embedded check");
            assert_eq!(res.ok, v.expect_ok, "vector {}: {res:?}", v.id);
            assert_eq!(res.status, v.expect_status, "vector {}: {res:?}", v.id);

            let mut got_mismatches: Vec<String> =
                res.mismatches.iter().map(|m| m.field.clone()).collect();
            got_mismatches.sort();
            let mut want_mismatches = v.expect_mismatch_fields.clone();
            want_mismatches.sort();
            assert_eq!(got_mismatches, want_mismatches, "vector {}: {res:?}", v.id);

            let mut got_missing = res.missing_fields.clone();
            got_missing.sort();
            let mut want_missing = v.expect_missing_fields.clone();
            want_missing.sort();
            assert_eq!(got_missing, want_missing, "vector {}: {res:?}", v.id);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn live_companion_binaries_verify_without_dc_compat() {
        let _guard = ENV_LOCK.lock().unwrap();
        unsafe { std::env::remove_var(ENV_COMPAT_BINARY) };

        let devmap_bin = std::env::var("WAYLODE_LIVE_DEVMAP_BIN").ok().or_else(|| {
            let cand = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../DevCouncil/rust/target/debug/devmap");
            cand.exists().then(|| cand.display().to_string())
        });
        let dcstore_bin = std::env::var("WAYLODE_LIVE_DCSTORE_BIN").ok().or_else(|| {
            let cand = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../DevCouncil/rust/target/debug/dcstore");
            cand.exists().then(|| cand.display().to_string())
        });

        if devmap_bin.is_none() && dcstore_bin.is_none() {
            return;
        }

        if let Some(bin) = devmap_bin {
            let res = verify_binary("devmap", &bin).expect("verify live devmap");
            assert!(res.ok, "live devmap failed embedded compat: {res:?}");
            assert_eq!(res.status, "compatible");
            assert_eq!(
                res.reported
                    .get("contract_package_version")
                    .and_then(Value::as_str),
                Some(env!("WAYLODE_CONTRACT_PACKAGE_VERSION"))
            );
            assert_eq!(
                res.reported
                    .get("contract_manifest_digest")
                    .and_then(Value::as_str),
                Some(env!("WAYLODE_CONTRACT_MANIFEST_DIGEST"))
            );
        }

        if let Some(bin) = dcstore_bin {
            let res = verify_binary("dcstore", &bin).expect("verify live dcstore");
            assert!(res.ok, "live dcstore failed embedded compat: {res:?}");
            assert_eq!(res.status, "compatible");
        }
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
