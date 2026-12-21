#![cfg(unix)]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use waylode_lib::cli::doctor::build_doctor_report;
use waylode_lib::devmap::cli::resolve_binary_uncached as resolve_devmap_uncached;
use waylode_lib::harness::sidecar::{
    resolve_binary_absence as resolve_manvi_absence,
    resolve_binary_uncached as resolve_manvi_uncached,
};
use waylode_lib::tool_install::companion::{
    resolve_companion, waylode_bin_dir, CompanionQuery, CompanionSource, WAYLODE_BIN_DIR_ENV,
};
use waylode_lib::tool_install::components::suite_status;
use waylode_lib::tool_install::ExternalTool;

fn write_exec(dir: &Path, name: &str, body: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("mkdir");
    let path = dir.join(name);
    fs::write(&path, body).expect("write stub");
    let mut perms = fs::metadata(&path).expect("stat").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod 0755");
    path
}

fn write_non_exec(dir: &Path, name: &str, body: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("mkdir");
    let path = dir.join(name);
    fs::write(&path, body).expect("write non-exec stub");
    let mut perms = fs::metadata(&path).expect("stat").permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&path, perms).expect("chmod 0644");
    path
}

#[test]
fn relocated_waylode_bin_dir_resolves_all_companions_and_agrees_with_doctor() {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let tmp = tempfile::tempdir().expect("tempdir");
    let suite_bin = tmp.path().join("opt-waylode-bin");
    let cfg_file = tmp.path().join("cfg").join("tools.json");
    fs::create_dir_all(cfg_file.parent().unwrap()).expect("mkdir cfg");
    fs::write(&cfg_file, "{}").expect("write tools.json");

    let devmap_bin = write_exec(&suite_bin, "devmap", "#!/bin/sh\necho 'devmap 0.9.9'\n");
    let manvi_bin = write_exec(&suite_bin, "manvi", "#!/bin/sh\necho 'manvi 0.9.9'\n");
    let dcstore_bin = write_exec(
        &suite_bin,
        "dcstore",
        "#!/bin/sh\necho '{\"ok\":true,\"version\":\"0.9.9\"}'\n",
    );
    let dcverify_bin = write_exec(
        &suite_bin,
        "dcverify",
        "#!/bin/sh\necho '{\"ok\":true,\"version\":\"0.9.9\"}'\n",
    );
    let dcgrep_bin = write_exec(
        &suite_bin,
        "dcgrep",
        "#!/bin/sh\necho '{\"ok\":true,\"searcher\":\"dc-grep\",\"schema_version\":1}'\n",
    );
    let devcouncil_bin = write_exec(
        &suite_bin,
        "devcouncil",
        "#!/bin/sh\necho '{\"version\":\"0.9.9\",\"protocol_version\":1}'\n",
    );
    let mcp_bin = write_exec(
        &suite_bin,
        "waylode-mcp",
        "#!/bin/sh\necho 'waylode-mcp 0.9.9'\n",
    );
    let hook_bin = write_exec(&suite_bin, "waylode-hook", "#!/bin/sh\nexit 0\n");
    let wt_bin = write_exec(
        &suite_bin,
        "waylode-worktree",
        "#!/bin/sh\necho 'waylode-worktree 0.9.9'\n",
    );

    let _env = common::env::bind_env(&serial)
        .remove("WAYLODE_DEVMAP_BIN")
        .remove("GITPULSE_DEVMAP_BIN")
        .remove("WAYLODE_MANVI_BIN")
        .remove("GITPULSE_MANVI_BIN")
        .remove("WAYLODE_DCGREP_BIN")
        .remove("GITPULSE_DCGREP_BIN")
        .remove("WAYLODE_WORKTREE_BIN")
        .remove("MANVI_STORE_BINARY")
        .remove("MANVI_VERIFY_BINARY")
        .remove("MANVI_GREP_BINARY")
        .remove("MANVI_PROXY_BRIDGE_BIN")
        .remove("MANVI_PROXY_BRIDGE_BINARY")
        .set(waylode_lib::tool_config::TOOL_CONFIG_ENV, &cfg_file)
        .set(WAYLODE_BIN_DIR_ENV, &suite_bin)
        .set("PATH", "")
        .invalidating(waylode_lib::tool_config::invalidate_cache);

    // Runtime locators all resolve from the relocated WAYLODE_BIN_DIR without PATH.
    assert_eq!(
        resolve_devmap_uncached().expect("devmap").path,
        devmap_bin.to_string_lossy()
    );
    assert_eq!(
        resolve_manvi_uncached().as_deref(),
        Some(manvi_bin.to_string_lossy().as_ref())
    );
    let suite = suite_status();
    let suite_path = |id: &str| {
        suite
            .components
            .iter()
            .find(|c| c.id == id)
            .and_then(|c| c.path.clone())
    };
    assert_eq!(
        suite_path("devmap").as_deref(),
        Some(devmap_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        suite_path("manvi").as_deref(),
        Some(manvi_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        suite_path("dcstore").as_deref(),
        Some(dcstore_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        suite_path("dcverify").as_deref(),
        Some(dcverify_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        suite_path("dcgrep").as_deref(),
        Some(dcgrep_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        suite_path("devcouncil").as_deref(),
        Some(devcouncil_bin.to_string_lossy().as_ref())
    );

    // wl doctor agrees on every binary path and flags missing manvi-proxy-bridge on Linux.
    let report_missing_bridge = build_doctor_report(false);
    let doctor_bin = |id: &str| {
        report_missing_bridge
            .binaries
            .iter()
            .find(|b| b.id == id)
            .cloned()
    };
    assert_eq!(
        doctor_bin("devmap").and_then(|b| b.path).as_deref(),
        Some(devmap_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        doctor_bin("manvi").and_then(|b| b.path).as_deref(),
        Some(manvi_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        doctor_bin("dcstore").and_then(|b| b.path).as_deref(),
        Some(dcstore_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        doctor_bin("dcverify").and_then(|b| b.path).as_deref(),
        Some(dcverify_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        doctor_bin("dcgrep").and_then(|b| b.path).as_deref(),
        Some(dcgrep_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        doctor_bin("waylode-mcp").and_then(|b| b.path).as_deref(),
        Some(mcp_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        doctor_bin("waylode-hook").and_then(|b| b.path).as_deref(),
        Some(hook_bin.to_string_lossy().as_ref())
    );
    assert_eq!(
        doctor_bin("waylode-worktree")
            .and_then(|b| b.path)
            .as_deref(),
        Some(wt_bin.to_string_lossy().as_ref())
    );

    #[cfg(target_os = "linux")]
    {
        let missing_bridge = doctor_bin("manvi-proxy-bridge").expect("linux bridge check");
        assert!(
            !missing_bridge.installed,
            "missing manvi-proxy-bridge must be flagged on Linux"
        );

        // Place executable manvi-proxy-bridge beside manvi and re-check.
        let bridge_bin = write_exec(&suite_bin, "manvi-proxy-bridge", "#!/bin/sh\nexit 0\n");
        let report_with_bridge = build_doctor_report(false);
        let found_bridge = report_with_bridge
            .binaries
            .iter()
            .find(|b| b.id == "manvi-proxy-bridge")
            .expect("linux bridge check");
        assert!(found_bridge.installed, "{found_bridge:?}");
        assert_eq!(
            found_bridge.path.as_deref(),
            Some(bridge_bin.to_string_lossy().as_ref())
        );
    }
}

#[test]
fn explicit_overrides_fail_closed_and_relative_waylode_bin_dir_is_rejected() {
    let serial = common::env::env_serial();
    let tmp = tempfile::tempdir().expect("tempdir");
    let fallback_bin = tmp.path().join("fallback-bin");
    let _fallback_devmap = write_exec(&fallback_bin, "devmap", "#!/bin/sh\nexit 0\n");
    let _fallback_manvi = write_exec(&fallback_bin, "manvi", "#!/bin/sh\nexit 0\n");
    let non_exec_devmap = write_non_exec(tmp.path(), "devmap-noexec", "#!/bin/sh\nexit 0\n");
    let non_exec_manvi = write_non_exec(tmp.path(), "manvi-noexec", "#!/bin/sh\nexit 0\n");

    // Non-executable explicit WAYLODE_DEVMAP_BIN fails closed instead of falling back.
    {
        let _env = common::env::bind_env(&serial)
            .set("WAYLODE_DEVMAP_BIN", &non_exec_devmap)
            .set(WAYLODE_BIN_DIR_ENV, &fallback_bin);
        let err = resolve_devmap_uncached().expect_err("non-exec WAYLODE_DEVMAP_BIN must fail");
        assert!(err.contains("WAYLODE_DEVMAP_BIN"), "{err}");
        assert!(err.contains("not executable"), "{err}");
    }

    // Non-executable explicit WAYLODE_MANVI_BIN fails closed instead of falling back.
    {
        let _env = common::env::bind_env(&serial)
            .set("WAYLODE_MANVI_BIN", &non_exec_manvi)
            .set(WAYLODE_BIN_DIR_ENV, &fallback_bin);
        assert_eq!(resolve_manvi_uncached(), None);
        let absence = resolve_manvi_absence();
        assert!(absence.contains("WAYLODE_MANVI_BIN"), "{absence}");
        assert!(absence.contains("not executable"), "{absence}");
    }

    // Relative WAYLODE_BIN_DIR is rejected safely.
    {
        let _env = common::env::bind_env(&serial).set(WAYLODE_BIN_DIR_ENV, "./relative-bin");
        assert_eq!(waylode_bin_dir(), None);
    }
}

#[test]
fn read_only_tool_config_mount_performs_zero_directory_creation() {
    let serial = common::env::env_serial();
    let tmp = tempfile::tempdir().expect("tempdir");
    let ro_cfg_dir = tmp.path().join("readonly-cfg");
    fs::create_dir_all(&ro_cfg_dir).expect("mkdir ro_cfg_dir");
    let cfg_file = ro_cfg_dir.join("tools.json");
    fs::write(&cfg_file, "{}").expect("write tools.json");

    let mut ro_perms = fs::metadata(&ro_cfg_dir).expect("stat").permissions();
    ro_perms.set_mode(0o555);
    fs::set_permissions(&ro_cfg_dir, ro_perms).expect("chmod 0555");

    let relocated = tmp.path().join("relocated-bin");
    let relocated_devmap = write_exec(&relocated, "devmap", "#!/bin/sh\nexit 0\n");
    let relocated_manvi = write_exec(&relocated, "manvi", "#!/bin/sh\nexit 0\n");

    {
        let _env = common::env::bind_env(&serial)
            .remove("WAYLODE_DEVMAP_BIN")
            .remove("GITPULSE_DEVMAP_BIN")
            .remove("WAYLODE_MANVI_BIN")
            .remove("GITPULSE_MANVI_BIN")
            .set(waylode_lib::tool_config::TOOL_CONFIG_ENV, &cfg_file)
            .set(WAYLODE_BIN_DIR_ENV, &relocated)
            .set("PATH", "")
            .invalidating(waylode_lib::tool_config::invalidate_cache);

        let devmap = resolve_devmap_uncached().expect("devmap lookup on ro config");
        assert_eq!(devmap.path, relocated_devmap.to_string_lossy());
        let manvi = resolve_manvi_uncached().expect("manvi lookup on ro config");
        assert_eq!(manvi, relocated_manvi.to_string_lossy());
        let comp = resolve_companion(CompanionQuery {
            bin_name: "devmap",
            explicit_envs: &["WAYLODE_DEVMAP_BIN", "GITPULSE_DEVMAP_BIN"],
            managed: Some(ExternalTool::Devmap),
        })
        .expect("companion lookup on ro config");
        assert_eq!(comp.source, CompanionSource::WaylodeBinDir);
        assert!(
            !ro_cfg_dir.join("bin").exists(),
            "read-only discovery must never create bin/ under GITPULSE_TOOL_CONFIG"
        );
    }

    let mut rw_perms = fs::metadata(&ro_cfg_dir).expect("stat").permissions();
    rw_perms.set_mode(0o755);
    fs::set_permissions(&ro_cfg_dir, rw_perms).expect("restore 0755");
}
