#![cfg(unix)]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use waylode_lib::tool_install::components::suite_status;
use waylode_lib::tool_install::{verify_connected, ExternalTool};

fn write_stub(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write stub");
    let mut perms = std::fs::metadata(&path).expect("stat stub").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod stub");
    path
}

struct EnvRestore {
    saved: Vec<(String, Option<std::ffi::OsString>)>,
}

impl EnvRestore {
    fn new(keys: &[&str]) -> Self {
        let saved = keys
            .iter()
            .map(|k| ((*k).to_string(), std::env::var_os(k)))
            .collect();
        Self { saved }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (k, v) in &self.saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
}

#[test]
fn devmap_verify_connected_enforces_all_five_canonical_schema_fields() {
    let _guard = EnvRestore::new(&[
        "WAYLODE_DEVMAP_BIN",
        "GITPULSE_DEVMAP_BIN",
        "DC_COMPAT_BINARY",
    ]);
    std::env::remove_var("DC_COMPAT_BINARY");
    let tmp = tempfile::tempdir().expect("tempdir");

    let valid_json = serde_json::json!({
        "expected_schema_version": devmap_store::CURRENT_SCHEMA_VERSION,
        "code_graph_schema_version": 2,
        "csr_graph_version": devmap_store::csr::DC_GRAPH_VERSION,
        "extraction_schema_version": devmap_extract::cache::EXTRACTION_SCHEMA_VERSION,
        "resolution_reuse_epoch": devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH,
    })
    .to_string();
    let valid = write_stub(
        tmp.path(),
        "devmap-valid",
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"doctor\" ]; then\n  printf '%s\\n' '{valid_json}'\n  exit 0\nfi\nexit 1\n"
        ),
    );
    std::env::set_var("WAYLODE_DEVMAP_BIN", &valid);
    std::env::remove_var("GITPULSE_DEVMAP_BIN");
    let report = verify_connected(ExternalTool::Devmap);
    assert!(
        report.ok,
        "valid devmap should pass verify_connected: {:?}",
        report
    );

    let legacy = write_stub(
        tmp.path(),
        "devmap-legacy",
        r#"#!/bin/sh
if [ "$1" = "doctor" ]; then
  printf '%s\n' '{"expected_schema_version":45,"code_graph_schema_version":2}'
  exit 0
fi
exit 1
"#,
    );
    std::env::set_var("WAYLODE_DEVMAP_BIN", &legacy);
    let report = verify_connected(ExternalTool::Devmap);
    assert!(
        !report.ok,
        "legacy devmap omitting CSR/extraction/epoch must fail: {:?}",
        report
    );
    assert!(
        report.detail.contains("csr_graph_version"),
        "expected csr_graph_version diagnostic: {}",
        report.detail
    );

    let mixed_json = serde_json::json!({
        "expected_schema_version": devmap_store::CURRENT_SCHEMA_VERSION,
        "code_graph_schema_version": 2,
        "csr_graph_version": devmap_store::csr::DC_GRAPH_VERSION,
        "extraction_schema_version": "0",
        "resolution_reuse_epoch": devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH,
    })
    .to_string();
    let mixed = write_stub(
        tmp.path(),
        "devmap-mixed",
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"doctor\" ]; then\n  printf '%s\\n' '{mixed_json}'\n  exit 0\nfi\nexit 1\n"
        ),
    );
    std::env::set_var("WAYLODE_DEVMAP_BIN", &mixed);
    let report = verify_connected(ExternalTool::Devmap);
    assert!(
        !report.ok,
        "mixed-schema devmap must fail verify_connected: {:?}",
        report
    );
    assert!(
        report.detail.contains("extraction_schema_version"),
        "expected extraction_schema_version diagnostic: {}",
        report.detail
    );
}

#[test]
fn suite_status_enforces_dcstore_dcverify_dcgrep_and_devcouncil_handshakes() {
    let _guard = EnvRestore::new(&[
        "PATH",
        "DC_COMPAT_BINARY",
        "WAYLODE_DCSTORE_BIN",
        "WAYLODE_DCVERIFY_BIN",
        "WAYLODE_DCGREP_BIN",
        "WAYLODE_DEVCOUNCIL_BIN",
    ]);
    for key in [
        "DC_COMPAT_BINARY",
        "WAYLODE_DCSTORE_BIN",
        "WAYLODE_DCVERIFY_BIN",
        "WAYLODE_DCGREP_BIN",
        "WAYLODE_DEVCOUNCIL_BIN",
    ] {
        std::env::remove_var(key);
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let orig_path = std::env::var_os("PATH").unwrap_or_default();
    let mut joined = std::ffi::OsString::from(tmp.path().as_os_str());
    joined.push(":");
    joined.push(&orig_path);
    std::env::set_var("PATH", &joined);

    // 1. All four healthy
    write_stub(
        tmp.path(),
        "dcstore",
        r#"#!/bin/sh
printf '%s\n' '{"ok":true,"id":"dcstore","component":"dc-store","version":"0.2.5","schema_version":11,"workbench_schema":19}'
"#,
    );
    write_stub(
        tmp.path(),
        "dcverify",
        r#"#!/bin/sh
if [ "$1" = "health" ]; then
  printf '%s\n' '{"ok":true,"id":"dcverify","component":"dc-verify","version":"0.2.5","verifier":"dc-verify","schema_version":2,"evidence_schema_versions":[1]}'
  exit 0
fi
exit 1
"#,
    );
    write_stub(
        tmp.path(),
        "dcgrep",
        r#"#!/bin/sh
if [ "$1" = "health" ]; then
  printf '%s\n' '{"ok":true,"id":"dcgrep","component":"dc-grep","version":"0.2.5","searcher":"dc-grep","schema_version":1,"capabilities":{"fixed_strings":true,"include_hidden":true,"preserve_whitespace":true,"include_oversized":true,"include_symlinks":true,"precompose_unicode":true,"include_devcouncil":true,"ignore_dot_ignore":true,"include_git_tracked":true}}'
  exit 0
fi
exit 1
"#,
    );
    write_stub(
        tmp.path(),
        "devcouncil",
        r#"#!/bin/sh
if [ "$1" = "--version" ] && [ "$2" = "--json" ]; then
  printf '%s\n' '{"ok":true,"id":"host","component":"devcouncil","version":"0.2.5","protocol_version":1}'
  exit 0
fi
exit 1
"#,
    );

    let healthy = suite_status();
    for id in ["dcstore", "dcverify", "dcgrep", "devcouncil"] {
        let c = healthy
            .components
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("missing component {id}"));
        assert!(
            c.installed,
            "expected {id} to be installed/healthy: {:?}",
            c
        );
    }

    // 2. Break all four with stale/mixed schema versions
    write_stub(
        tmp.path(),
        "dcstore",
        r#"#!/bin/sh
printf '%s\n' '{"ok":true,"id":"dcstore","component":"dc-store","version":"0.2.5","schema_version":10,"workbench_schema":19}'
"#,
    );
    write_stub(
        tmp.path(),
        "dcverify",
        r#"#!/bin/sh
if [ "$1" = "health" ]; then
  printf '%s\n' '{"ok":true,"id":"dcverify","component":"dc-verify","version":"0.2.5","verifier":"dc-verify","schema_version":2,"evidence_schema_versions":[99]}'
  exit 0
fi
exit 1
"#,
    );
    write_stub(
        tmp.path(),
        "dcgrep",
        r#"#!/bin/sh
if [ "$1" = "health" ]; then
  printf '%s\n' '{"ok":true,"id":"dcgrep","component":"dc-grep","version":"0.2.5","searcher":"dc-grep","schema_version":1,"capabilities":{"fixed_strings":true,"include_hidden":true,"preserve_whitespace":true,"include_oversized":true,"include_symlinks":true,"precompose_unicode":true,"include_devcouncil":true,"ignore_dot_ignore":true,"include_git_tracked":false}}'
  exit 0
fi
exit 1
"#,
    );
    write_stub(
        tmp.path(),
        "devcouncil",
        r#"#!/bin/sh
if [ "$1" = "--version" ] && [ "$2" = "--json" ]; then
  printf '%s\n' '{"ok":true,"id":"host","component":"devcouncil","version":"0.2.5","protocol_version":2}'
  exit 0
fi
exit 1
"#,
    );

    let broken = suite_status();
    for id in ["dcstore", "dcverify", "dcgrep", "devcouncil"] {
        let c = broken
            .components
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("missing component {id}"));
        assert!(
            !c.installed,
            "expected stale/mixed {id} to be rejected: {:?}",
            c
        );
        assert!(
            c.reason.as_deref().is_some_and(|r| !r.is_empty()),
            "expected diagnostic reason for rejected {id}: {:?}",
            c
        );
    }
}
