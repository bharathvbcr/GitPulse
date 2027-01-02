// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode doctor [--fix] [--json]` diagnostics and safe remediation.

use crate::engine::process::{capture_command, is_executable_file};
use crate::isolation::landlock::{probe_landlock_abi, process_runs_as_root, ERR_LANDLOCK_AS_ROOT};
use crate::isolation::policy::EgressMode;
use crate::procguard::sandbox::{
    probe_sandbox_support, probe_sandbox_support_for_egress, SandboxSupport,
};
use crate::tool_install::release::{SidecarVerifyingKey, PRODUCTION_SIDECAR_VERIFYING_KEYS};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::SystemTime;
use std::time::{Duration, UNIX_EPOCH};

pub const REQUIRED_BINARIES: [&str; 8] = [
    "devmap",
    "manvi",
    "dcstore",
    "dcverify",
    "dcgrep",
    "waylode-mcp",
    "waylode-hook",
    "waylode-worktree",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BinaryCheck {
    pub id: String,
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub mtime_epoch_secs: Option<u64>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StaleProcessCheck {
    pub pid: u32,
    pub binary_id: String,
    pub binary_path: String,
    pub command: String,
    pub started_epoch_secs: u64,
    pub binary_mtime_epoch_secs: u64,
    pub killed: bool,
    pub fix_detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpDuplicateCheck {
    pub host: String,
    pub config_path: String,
    pub status: String, // "ok" | "missing_env" | "fixed" | "malformed"
    pub detail: String,
}

/// Whether this build can check signed `devmap` and `manvi` downloads. A fact
/// about the build, not a fault of the machine, so it does not affect `ok`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HelperDownloads {
    pub can_check_signatures: bool,
    pub key_ids: Vec<String>,
    pub detail: String,
}

/// Readiness of the Linux native Landlock + seccomp fallback when `bwrap` is
/// unavailable (for `Open` and `DenyAll` egress modes only).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LandlockFallbackStatus {
    pub available: bool,
    pub landlock_abi: Option<u32>,
    pub running_as_root: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub install_method: String,
    pub fix_requested: bool,
    pub binaries: Vec<BinaryCheck>,
    pub helper_downloads: HelperDownloads,
    pub stale_processes: Vec<StaleProcessCheck>,
    pub mcp_duplicates: Vec<McpDuplicateCheck>,
    pub sandbox: SandboxSupport,
    pub allowlist_sandbox: SandboxSupport,
    pub landlock_fallback: LandlockFallbackStatus,
    pub fixes_applied: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn probe_landlock_fallback() -> LandlockFallbackStatus {
    probe_landlock_fallback_with(
        std::env::consts::OS,
        probe_landlock_abi(),
        process_runs_as_root(),
    )
}

pub fn probe_landlock_fallback_with(
    os: &str,
    landlock_abi: Option<u32>,
    running_as_root: bool,
) -> LandlockFallbackStatus {
    if os != "linux" {
        return LandlockFallbackStatus {
            available: false,
            landlock_abi: None,
            running_as_root: false,
            detail: format!("Landlock fallback is Linux-only (current OS: {os})"),
        };
    }
    if running_as_root {
        return LandlockFallbackStatus {
            available: false,
            landlock_abi,
            running_as_root: true,
            detail: ERR_LANDLOCK_AS_ROOT.to_owned(),
        };
    }
    match landlock_abi.filter(|v| *v >= 1) {
        Some(abi) => LandlockFallbackStatus {
            available: true,
            landlock_abi: Some(abi),
            running_as_root: false,
            detail: format!(
                "Linux Landlock ABI v{abi} + seccomp fallback ready for non-root Open/DenyAll modes (Allowlist still requires bwrap + pasta)"
            ),
        },
        None => LandlockFallbackStatus {
            available: false,
            landlock_abi: None,
            running_as_root: false,
            detail: "Linux Landlock LSM unavailable on this kernel".to_owned(),
        },
    }
}

#[cfg(unix)]
fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn file_mtime_epoch_secs(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn locate_companion_binary(name: &str) -> Result<Option<PathBuf>, String> {
    let explicit_envs: &[&str] = match name {
        "waylode-worktree" => &["WAYLODE_WORKTREE_BIN"],
        _ => &[],
    };
    match crate::tool_install::companion::resolve_companion(
        crate::tool_install::companion::CompanionQuery {
            bin_name: name,
            explicit_envs,
            managed: None,
        },
    ) {
        Ok(resolved) => Ok(Some(PathBuf::from(resolved.path))),
        Err(crate::tool_install::companion::CompanionResolveError::NotFound { .. }) => Ok(None),
        Err(err) => Err(err.into_message()),
    }
}

fn check_companion_binary(name: &str, version_args: &[&str]) -> BinaryCheck {
    let path = match locate_companion_binary(name) {
        Ok(Some(path)) => path,
        Ok(None) => {
            return BinaryCheck {
                id: name.to_string(),
                installed: false,
                path: None,
                version: None,
                mtime_epoch_secs: None,
                reason: Some(format!("`{name}` was not found beside waylode or on PATH")),
            };
        }
        Err(reason) => {
            return BinaryCheck {
                id: name.to_string(),
                installed: false,
                path: None,
                version: None,
                mtime_epoch_secs: None,
                reason: Some(reason),
            };
        }
    };
    let path_str = path.to_string_lossy().into_owned();
    let mtime = file_mtime_epoch_secs(&path);

    if version_args.is_empty() {
        let executable = is_executable_file(&path);
        return BinaryCheck {
            id: name.to_string(),
            installed: executable,
            path: Some(path_str),
            version: None,
            mtime_epoch_secs: mtime,
            reason: (!executable).then(|| format!("`{name}` is not executable")),
        };
    }

    match capture_command(&path_str, version_args, None, Duration::from_secs(3), &[]) {
        Ok(out) if out.success => {
            let line = out
                .stdout_text()
                .lines()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim().to_string());
            BinaryCheck {
                id: name.to_string(),
                installed: true,
                path: Some(path_str),
                version: line,
                mtime_epoch_secs: mtime,
                reason: None,
            }
        }
        Ok(out) => BinaryCheck {
            id: name.to_string(),
            installed: false,
            path: Some(path_str),
            version: None,
            mtime_epoch_secs: mtime,
            reason: Some(format!("exited with status {}", out.status_code)),
        },
        Err(err) => BinaryCheck {
            id: name.to_string(),
            installed: false,
            path: Some(path_str),
            version: None,
            mtime_epoch_secs: mtime,
            reason: Some(err.into_message()),
        },
    }
}

/// Verifies that the static Linux `manvi-proxy-bridge` binary is present and
/// executable either at `MANVI_PROXY_BRIDGE_BINARY` / `MANVI_PROXY_BRIDGE_BIN`
/// (failing closed if set to a relative, missing, or non-executable path),
/// beside the resolved `manvi` binary, or in a validated absolute
/// `WAYLODE_BIN_DIR`.
#[cfg(any(target_os = "linux", test))]
fn check_manvi_proxy_bridge(manvi_path: Option<&str>) -> BinaryCheck {
    use crate::tool_install::companion::{resolve_manvi_proxy_bridge, ProxyBridgeResolveError};

    match resolve_manvi_proxy_bridge(manvi_path) {
        Ok(resolved) => {
            let mtime = file_mtime_epoch_secs(Path::new(&resolved.path));
            BinaryCheck {
                id: "manvi-proxy-bridge".to_string(),
                installed: true,
                path: Some(resolved.path),
                version: None,
                mtime_epoch_secs: mtime,
                reason: None,
            }
        }
        Err(ProxyBridgeResolveError::InvalidExplicitEnv(err)) => BinaryCheck {
            id: "manvi-proxy-bridge".to_string(),
            installed: false,
            path: None,
            version: None,
            mtime_epoch_secs: None,
            reason: Some(err.into_message()),
        },
        Err(ProxyBridgeResolveError::NotExecutable { path }) => {
            let mtime = file_mtime_epoch_secs(Path::new(&path));
            BinaryCheck {
                id: "manvi-proxy-bridge".to_string(),
                installed: false,
                path: Some(path),
                version: None,
                mtime_epoch_secs: mtime,
                reason: Some("`manvi-proxy-bridge` is not executable".to_string()),
            }
        }
        Err(ProxyBridgeResolveError::NotFound { searched_dir }) => {
            let reason = match (manvi_path, searched_dir) {
                (None, _) => {
                    "`manvi-proxy-bridge` was not found beside `manvi` (`manvi` is not installed); set MANVI_PROXY_BRIDGE_BINARY or install the Linux suite".to_string()
                }
                (Some(manvi), dir) => {
                    let searched = dir.unwrap_or_else(|| manvi.to_string());
                    format!(
                        "`manvi-proxy-bridge` was not found beside `manvi` in {searched}; set MANVI_PROXY_BRIDGE_BINARY or install the Linux suite"
                    )
                }
            };
            BinaryCheck {
                id: "manvi-proxy-bridge".to_string(),
                installed: false,
                path: None,
                version: None,
                mtime_epoch_secs: None,
                reason: Some(reason),
            }
        }
    }
}

fn collect_binary_checks() -> Vec<BinaryCheck> {
    let suite = crate::tool_install::components::suite_status();
    let mut checks = Vec::with_capacity(REQUIRED_BINARIES.len() + 1);

    for id in ["devmap", "manvi", "dcstore", "dcverify", "dcgrep"] {
        if let Some(comp) = suite.components.iter().find(|c| c.id == id) {
            let version = match &comp.version {
                crate::tool_install::components::VersionReading::Reported { version } => {
                    Some(version.clone())
                }
                crate::tool_install::components::VersionReading::NotExposed { detail } => {
                    Some(detail.clone())
                }
                crate::tool_install::components::VersionReading::Unavailable { .. } => None,
            };
            let mtime = comp
                .path
                .as_deref()
                .and_then(|p| file_mtime_epoch_secs(Path::new(p)));
            checks.push(BinaryCheck {
                id: id.to_string(),
                installed: comp.installed,
                path: comp.path.clone(),
                version,
                mtime_epoch_secs: mtime,
                reason: comp.reason.clone(),
            });
        } else {
            checks.push(check_companion_binary(id, &["--version"]));
        }
    }

    #[cfg(target_os = "linux")]
    {
        let manvi_path = checks
            .iter()
            .find(|b| b.id == "manvi")
            .and_then(|b| b.path.as_deref());
        checks.push(check_manvi_proxy_bridge(manvi_path));
    }

    checks.push(check_companion_binary("waylode-mcp", &["--version"]));
    checks.push(check_companion_binary("waylode-hook", &[]));
    checks.push(check_companion_binary("waylode-worktree", &["--version"]));
    checks
}

/// Parses `ps` `etime=` (`MM:SS`, `HH:MM:SS`, or `DD-HH:MM:SS`) into seconds.
#[cfg(any(unix, test))]
pub fn parse_ps_etime_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (days, hms) = match s.split_once('-') {
        Some((d, rest)) => (d.parse::<u64>().ok()?, rest),
        None => (0, s),
    };
    let parts: Vec<u64> = hms
        .split(':')
        .map(|p| p.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let secs = match parts.as_slice() {
        [m, sec] => m.saturating_mul(60).saturating_add(*sec),
        [h, m, sec] => h
            .saturating_mul(3_600)
            .saturating_add(m.saturating_mul(60))
            .saturating_add(*sec),
        _ => return None,
    };
    Some(days.saturating_mul(86_400).saturating_add(secs))
}

#[cfg(any(unix, test))]
fn command_matches_mcp_target(cmd: &str, binary_id: &str) -> bool {
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    let Some(first) = tokens.first() else {
        return false;
    };
    let base = Path::new(first)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first);
    match binary_id {
        "waylode-mcp" => base == "waylode-mcp" || base == "gitpulse-mcp",
        "devmap" => {
            (base == "devmap" || base == "devmap-cli") && tokens.get(1).copied() == Some("mcp")
        }
        _ => false,
    }
}

/// Parses `ps -ax -o pid=,etime=,args=` output and returns processes whose
/// start time predates the installed binary's mtime (with a 2-second grace).
#[cfg(any(unix, test))]
pub fn detect_stale_processes(
    ps_output: &str,
    now_epoch_secs: u64,
    targets: &[(&str, &str, u64)],
    self_pid: u32,
) -> Vec<StaleProcessCheck> {
    let mut stale = Vec::new();
    for line in ps_output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut iter = trimmed.split_whitespace();
        let Some(pid_str) = iter.next() else {
            continue;
        };
        let Some(etime_str) = iter.next() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid <= 1 || pid == self_pid {
            continue;
        }
        let Some(elapsed) = parse_ps_etime_secs(etime_str) else {
            continue;
        };
        let Some(etime_idx) = trimmed.find(etime_str) else {
            continue;
        };
        let cmd = trimmed[etime_idx + etime_str.len()..].trim();
        if cmd.is_empty() {
            continue;
        }
        let started_epoch_secs = now_epoch_secs.saturating_sub(elapsed);
        for (binary_id, binary_path, mtime_epoch_secs) in targets {
            if command_matches_mcp_target(cmd, binary_id)
                && started_epoch_secs.saturating_add(2) < *mtime_epoch_secs
            {
                stale.push(StaleProcessCheck {
                    pid,
                    binary_id: (*binary_id).to_string(),
                    binary_path: (*binary_path).to_string(),
                    command: cmd.to_string(),
                    started_epoch_secs,
                    binary_mtime_epoch_secs: *mtime_epoch_secs,
                    killed: false,
                    fix_detail: None,
                });
                break;
            }
        }
    }
    stale
}

fn check_and_fix_stale_processes(binaries: &[BinaryCheck], fix: bool) -> Vec<StaleProcessCheck> {
    #[cfg(not(unix))]
    {
        let _ = (binaries, fix);
        Vec::new()
    }
    #[cfg(unix)]
    {
        let mut targets: Vec<(&str, &str, u64)> = Vec::new();
        for id in ["waylode-mcp", "devmap"] {
            if let Some(bin) = binaries.iter().find(|b| b.id == id && b.installed) {
                if let (Some(path), Some(mtime)) = (bin.path.as_deref(), bin.mtime_epoch_secs) {
                    targets.push((id, path, mtime));
                }
            }
        }
        if targets.is_empty() {
            return Vec::new();
        }
        let Ok(out) = capture_command(
            "ps",
            &["-ax", "-o", "pid=,etime=,args="],
            None,
            Duration::from_secs(5),
            &[("LC_ALL", "C")],
        ) else {
            return Vec::new();
        };
        if !out.success {
            return Vec::new();
        }
        let now = current_epoch_secs();
        let mut stale =
            detect_stale_processes(&out.stdout_text(), now, &targets, std::process::id());
        if fix {
            for proc_entry in &mut stale {
                match crate::procguard::terminate_process(proc_entry.pid, "waylode doctor --fix") {
                    Ok(()) => {
                        proc_entry.killed = true;
                        proc_entry.fix_detail = Some(format!(
                            "sent SIGTERM to stale {} process {}",
                            proc_entry.binary_id, proc_entry.pid
                        ));
                    }
                    Err(err) => {
                        proc_entry.fix_detail = Some(format!(
                            "failed to send SIGTERM to PID {}: {err}",
                            proc_entry.pid
                        ));
                    }
                }
            }
        }
        stale
    }
}

fn json_servers_have_devmap(servers: &serde_json::Map<String, serde_json::Value>) -> bool {
    servers.iter().any(|(name, server)| {
        name == "devmap"
            || server
                .get("command")
                .and_then(|c| c.as_str())
                .and_then(|c| Path::new(c).file_name())
                .is_some_and(|f| f == "devmap" || f == "devmap.exe")
    })
}

fn json_server_has_no_devmap_env(server: &serde_json::Value) -> bool {
    server
        .get("env")
        .and_then(|e| e.as_object())
        .and_then(|e| e.get("WAYLODE_MCP_NO_DEVMAP"))
        .and_then(|v| v.as_str())
        == Some("1")
}

fn write_json_atomic(path: &Path, root: &serde_json::Value) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    let mut rendered = serde_json::to_string_pretty(root)
        .map_err(|e| format!("failed to serialize {}: {e}", path.display()))?;
    rendered.push('\n');
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("mcp"),
        std::process::id()
    ));
    std::fs::write(&tmp, rendered.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("failed to replace {}: {e}", path.display())
    })
}

/// Checks known host MCP JSON configurations for duplicate DevMap exposure
/// (`WAYLODE_MCP_NO_DEVMAP=1` missing when `devmap` is co-installed).
pub fn inspect_and_fix_mcp_configs(
    home: &Path,
    devmap_binary_installed: bool,
    fix: bool,
) -> Vec<McpDuplicateCheck> {
    let candidates = [
        ("cursor", home.join(".cursor").join("mcp.json")),
        (
            "antigravity:global",
            home.join(".gemini").join("config").join("mcp_config.json"),
        ),
        (
            "antigravity:plugin-mcp-config",
            home.join(".gemini")
                .join("config")
                .join("plugins")
                .join("waylode")
                .join("mcp_config.json"),
        ),
        (
            "antigravity:plugin-mcp",
            home.join(".gemini")
                .join("config")
                .join("plugins")
                .join("waylode")
                .join("mcp.json"),
        ),
        ("claude:global", home.join(".claude.json")),
        (
            "claude:settings",
            home.join(".claude").join("settings.json"),
        ),
    ];

    let mut parsed_configs: Vec<(&str, PathBuf, serde_json::Value)> = Vec::new();
    let mut results = Vec::new();
    let mut any_config_has_devmap = false;

    for (host, path) in candidates {
        if !path.is_file() {
            continue;
        }
        let raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                results.push(McpDuplicateCheck {
                    host: host.to_string(),
                    config_path: path.to_string_lossy().into_owned(),
                    status: "malformed".into(),
                    detail: format!("could not read {}: {e}", path.display()),
                });
                continue;
            }
        };
        if raw.trim().is_empty() {
            continue;
        }
        let val = match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(v) if v.is_object() => v,
            Ok(_) => {
                results.push(McpDuplicateCheck {
                    host: host.to_string(),
                    config_path: path.to_string_lossy().into_owned(),
                    status: "malformed".into(),
                    detail: format!("{} must be a JSON object", path.display()),
                });
                continue;
            }
            Err(e) => {
                results.push(McpDuplicateCheck {
                    host: host.to_string(),
                    config_path: path.to_string_lossy().into_owned(),
                    status: "malformed".into(),
                    detail: format!("{} is invalid JSON: {e}", path.display()),
                });
                continue;
            }
        };
        if val
            .get("mcpServers")
            .and_then(|s| s.as_object())
            .is_some_and(json_servers_have_devmap)
        {
            any_config_has_devmap = true;
        }
        parsed_configs.push((host, path, val));
    }

    let devmap_coinstalled = devmap_binary_installed || any_config_has_devmap;
    if !devmap_coinstalled {
        return results;
    }

    for (host, path, mut root) in parsed_configs {
        let Some(servers) = root.get_mut("mcpServers").and_then(|s| s.as_object_mut()) else {
            continue;
        };
        let mut missing_names = Vec::new();
        let mut has_waylode = false;
        for name in ["waylode", "gitpulse"] {
            if let Some(entry) = servers.get(name) {
                has_waylode = true;
                if !json_server_has_no_devmap_env(entry) {
                    missing_names.push(name.to_string());
                }
            }
        }
        if !has_waylode {
            continue;
        }
        if missing_names.is_empty() {
            results.push(McpDuplicateCheck {
                host: host.to_string(),
                config_path: path.to_string_lossy().into_owned(),
                status: "ok".into(),
                detail: "WAYLODE_MCP_NO_DEVMAP=1 is already configured".into(),
            });
            continue;
        }

        if fix {
            let mut failed: Option<String> = None;
            for name in &missing_names {
                if let Some(entry) = servers.get_mut(name) {
                    if let Some(entry_obj) = entry.as_object_mut() {
                        let env_val = entry_obj
                            .entry("env")
                            .or_insert_with(|| serde_json::json!({}));
                        if let Some(env_obj) = env_val.as_object_mut() {
                            env_obj.insert("WAYLODE_MCP_NO_DEVMAP".into(), serde_json::json!("1"));
                        } else {
                            failed = Some(format!("{name}.env is not a JSON object"));
                            break;
                        }
                    } else {
                        failed = Some(format!("{name} entry is not a JSON object"));
                        break;
                    }
                }
            }
            match failed {
                Some(reason) => results.push(McpDuplicateCheck {
                    host: host.to_string(),
                    config_path: path.to_string_lossy().into_owned(),
                    status: "malformed".into(),
                    detail: reason,
                }),
                None => match write_json_atomic(&path, &root) {
                    Ok(()) => results.push(McpDuplicateCheck {
                        host: host.to_string(),
                        config_path: path.to_string_lossy().into_owned(),
                        status: "fixed".into(),
                        detail: format!(
                            "set WAYLODE_MCP_NO_DEVMAP=1 on {}",
                            missing_names.join(", ")
                        ),
                    }),
                    Err(e) => results.push(McpDuplicateCheck {
                        host: host.to_string(),
                        config_path: path.to_string_lossy().into_owned(),
                        status: "missing_env".into(),
                        detail: e,
                    }),
                },
            }
        } else {
            results.push(McpDuplicateCheck {
                host: host.to_string(),
                config_path: path.to_string_lossy().into_owned(),
                status: "missing_env".into(),
                detail: format!(
                    "co-installed devmap detected; {} missing WAYLODE_MCP_NO_DEVMAP=1 (run `waylode doctor --fix`)",
                    missing_names.join(", ")
                ),
            });
        }
    }

    results
}

/// What this build can say about signed helper downloads, for the doctor and for
/// the diagnostics a person attaches to a report.
pub fn helper_downloads() -> HelperDownloads {
    helper_downloads_with(PRODUCTION_SIDECAR_VERIFYING_KEYS)
}

fn helper_downloads_with(keys: &[SidecarVerifyingKey]) -> HelperDownloads {
    let key_ids: Vec<String> = keys.iter().map(|key| key.id.to_string()).collect();
    let build = if key_ids.is_empty() {
        "this version of Waylode cannot check signed devmap and manvi downloads, so it does not offer them"
            .to_string()
    } else {
        format!(
            "signed devmap and manvi downloads are checked before they are installed (key {})",
            key_ids.join(", ")
        )
    };
    HelperDownloads {
        can_check_signatures: !key_ids.is_empty(),
        key_ids,
        detail: format!(
            "{build}; helpers that are already installed were not checked for a signature"
        ),
    }
}

pub fn build_doctor_report(fix: bool) -> DoctorReport {
    let binaries = collect_binary_checks();
    let stale_processes = check_and_fix_stale_processes(&binaries, fix);
    let devmap_installed = binaries.iter().any(|b| b.id == "devmap" && b.installed);
    let mcp_duplicates = match home_dir() {
        Some(home) => inspect_and_fix_mcp_configs(&home, devmap_installed, fix),
        None => Vec::new(),
    };
    let sandbox = probe_sandbox_support();
    let allowlist_sandbox = probe_sandbox_support_for_egress(EgressMode::Allowlist);
    let landlock_fallback = probe_landlock_fallback();

    let mut fixes_applied = Vec::new();
    for s in &stale_processes {
        if s.killed {
            if let Some(detail) = &s.fix_detail {
                fixes_applied.push(detail.clone());
            }
        }
    }
    for d in &mcp_duplicates {
        if d.status == "fixed" {
            fixes_applied.push(format!("{}: {}", d.config_path, d.detail));
        }
    }

    let mut warnings = Vec::new();
    for b in &binaries {
        if !b.installed {
            warnings.push(format!(
                "missing binary `{}`: {}",
                b.id,
                b.reason.as_deref().unwrap_or("not found")
            ));
        }
    }
    if !sandbox.available {
        warnings.push(sandbox.detail.clone());
    }
    if sandbox.available && !allowlist_sandbox.available {
        warnings.push(format!(
            "allowlist egress sandbox unavailable: {}",
            allowlist_sandbox.detail
        ));
    }
    if !sandbox.available && landlock_fallback.running_as_root {
        warnings.push(landlock_fallback.detail.clone());
    }
    for s in &stale_processes {
        if !s.killed {
            warnings.push(format!(
                "stale `{}` PID {} older than binary mtime",
                s.binary_id, s.pid
            ));
        }
    }
    for d in &mcp_duplicates {
        if d.status == "missing_env" || d.status == "malformed" {
            warnings.push(format!(
                "MCP config {} ({}): {}",
                d.host, d.status, d.detail
            ));
        }
    }

    let unresolved_stale = stale_processes.iter().any(|s| !s.killed);
    let unresolved_dups = mcp_duplicates
        .iter()
        .any(|d| d.status == "missing_env" || d.status == "malformed");
    let all_binaries_installed = binaries.iter().all(|b| b.installed);
    let ok = all_binaries_installed && sandbox.available && !unresolved_stale && !unresolved_dups;

    DoctorReport {
        ok,
        install_method: crate::desktop::updater::detect_install_method().to_string(),
        fix_requested: fix,
        binaries,
        helper_downloads: helper_downloads(),
        stale_processes,
        mcp_duplicates,
        sandbox,
        allowlist_sandbox,
        landlock_fallback,
        fixes_applied,
        warnings,
    }
}

pub fn run(fix: bool, json: bool) -> i32 {
    let report = build_doctor_report(fix);
    if json {
        let rendered = serde_json::to_string_pretty(&report)
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{rendered}");
    } else {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(
            out,
            "Waylode Doctor ({})",
            if report.ok { "healthy" } else { "issues found" }
        );
        let _ = writeln!(out, "Install Method: {}", report.install_method);
        let _ = writeln!(out, "\nBinaries:");
        for b in &report.binaries {
            let status = if b.installed { "OK" } else { "MISSING" };
            let detail = b
                .path
                .as_deref()
                .or(b.reason.as_deref())
                .unwrap_or("unavailable");
            let ver = b
                .version
                .as_deref()
                .map(|v| format!(" [{v}]"))
                .unwrap_or_default();
            let _ = writeln!(out, "  [{status:<7}] {:<17} {detail}{ver}", b.id);
        }
        let _ = writeln!(
            out,
            "\nSigned Helper Downloads: {} ({})",
            if report.helper_downloads.can_check_signatures {
                "CAN BE CHECKED"
            } else {
                "NOT OFFERED"
            },
            report.helper_downloads.detail
        );
        let _ = writeln!(
            out,
            "\nOS Sandbox: {} ({})",
            if report.sandbox.available {
                "OK"
            } else {
                "UNAVAILABLE"
            },
            report.sandbox.detail
        );
        let _ = writeln!(
            out,
            "Allowlist Egress Sandbox: {} ({})",
            if report.allowlist_sandbox.available {
                "OK"
            } else {
                "UNAVAILABLE"
            },
            report.allowlist_sandbox.detail
        );
        let landlock_label = if report.landlock_fallback.available {
            "READY"
        } else if report.landlock_fallback.running_as_root {
            "REFUSED (root)"
        } else {
            "UNAVAILABLE"
        };
        let _ = writeln!(
            out,
            "Landlock Fallback: {landlock_label} ({})",
            report.landlock_fallback.detail
        );
        let _ = writeln!(
            out,
            "\nStale MCP Processes: {}",
            report.stale_processes.len()
        );
        for s in &report.stale_processes {
            let _ = writeln!(
                out,
                "  PID {} ({}) — {}",
                s.pid,
                s.binary_id,
                if s.killed {
                    s.fix_detail.as_deref().unwrap_or("killed")
                } else {
                    "stale (run `waylode doctor --fix` to SIGTERM)"
                }
            );
        }
        if !report.mcp_duplicates.is_empty() {
            let _ = writeln!(out, "\nMCP Registration Checks:");
            for d in &report.mcp_duplicates {
                let _ = writeln!(
                    out,
                    "  [{}] {} ({}): {}",
                    d.status, d.host, d.config_path, d.detail
                );
            }
        }
        if !report.fixes_applied.is_empty() {
            let _ = writeln!(out, "\nFixes Applied:");
            for f in &report.fixes_applied {
                let _ = writeln!(out, "  - {f}");
            }
        }
    }
    if report.ok {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ps_elapsed_times() {
        assert_eq!(parse_ps_etime_secs("08:55"), Some(8 * 60 + 55));
        assert_eq!(parse_ps_etime_secs("01:02:03"), Some(3600 + 120 + 3));
        assert_eq!(
            parse_ps_etime_secs("03-06:31:21"),
            Some(3 * 86_400 + 6 * 3600 + 31 * 60 + 21)
        );
        assert_eq!(parse_ps_etime_secs("invalid"), None);
    }

    #[test]
    fn detect_stale_mcp_processes_identifies_older_pids_and_ignores_fresh_ones() {
        let now = 1_700_010_000u64;
        let bin_mtime = now - 600; // rebuilt 10 minutes ago
        let ps = "\
  101       30:00 /usr/local/bin/waylode-mcp
  102       02:00 /usr/local/bin/waylode-mcp
  103 01-00:00:00 /Users/dev/.cargo/bin/devmap mcp
  104       30:00 /Users/dev/.cargo/bin/devmap status
  105       30:00 /usr/bin/python3 -m http.server
";
        let targets = [
            ("waylode-mcp", "/usr/local/bin/waylode-mcp", bin_mtime),
            ("devmap", "/Users/dev/.cargo/bin/devmap", bin_mtime),
        ];
        let stale = detect_stale_processes(ps, now, &targets, 9999);
        assert_eq!(stale.len(), 2);
        assert_eq!(stale[0].pid, 101);
        assert_eq!(stale[0].binary_id, "waylode-mcp");
        assert_eq!(stale[1].pid, 103);
        assert_eq!(stale[1].binary_id, "devmap");
    }

    #[test]
    fn detect_and_fix_duplicate_mcp_registrations_sets_waylode_mcp_no_devmap() {
        let home = tempfile::tempdir().unwrap();
        let cursor_dir = home.path().join(".cursor");
        std::fs::create_dir_all(&cursor_dir).unwrap();
        let cursor_json = cursor_dir.join("mcp.json");
        std::fs::write(
            &cursor_json,
            r#"{
  "mcpServers": {
    "devmap": { "command": "/usr/local/bin/devmap", "args": ["mcp"] },
    "waylode": { "command": "/usr/local/bin/waylode-mcp", "args": [], "env": { "EXISTING": "yes" } }
  }
}"#,
        )
        .unwrap();

        let detected = inspect_and_fix_mcp_configs(home.path(), true, false);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].status, "missing_env");

        let fixed = inspect_and_fix_mcp_configs(home.path(), true, true);
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].status, "fixed");

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cursor_json).unwrap()).unwrap();
        assert_eq!(
            after["mcpServers"]["waylode"]["env"]["WAYLODE_MCP_NO_DEVMAP"],
            "1"
        );
        assert_eq!(after["mcpServers"]["waylode"]["env"]["EXISTING"], "yes");

        let recheck = inspect_and_fix_mcp_configs(home.path(), true, false);
        assert_eq!(recheck.len(), 1);
        assert_eq!(recheck[0].status, "ok");
    }

    #[test]
    fn helper_downloads_never_claim_that_an_installed_binary_was_checked() {
        let without = helper_downloads_with(&[]);
        assert!(!without.can_check_signatures);
        assert!(without.detail.contains("cannot check signed"));
        let with = helper_downloads_with(&[SidecarVerifyingKey {
            id: "2027-a",
            bytes: [7; 32],
        }]);
        assert!(with.can_check_signatures);
        assert_eq!(with.key_ids, ["2027-a"]);
        assert!(!with.detail.contains("cannot check"));
        for report in [without, with] {
            assert!(report.detail.contains("were not checked for a signature"));
        }
    }

    #[test]
    fn doctor_json_report_contains_all_required_binaries_and_sandbox_fields() {
        let report = build_doctor_report(false);
        let ids: Vec<&str> = report.binaries.iter().map(|b| b.id.as_str()).collect();
        for required in REQUIRED_BINARIES {
            assert!(ids.contains(&required), "missing {required} in {ids:?}");
        }
        #[cfg(target_os = "linux")]
        assert!(
            ids.contains(&"manvi-proxy-bridge"),
            "missing manvi-proxy-bridge on Linux in {ids:?}"
        );
        let val = serde_json::to_value(&report).expect("serialize DoctorReport");
        assert!(val["binaries"].is_array());
        assert!(val["helper_downloads"]["can_check_signatures"].is_boolean());
        assert!(val["stale_processes"].is_array());
        assert!(val["mcp_duplicates"].is_array());
        assert!(val["sandbox"]["backend"].is_string());
        assert!(val["allowlist_sandbox"]["backend"].is_string());
        assert!(val["allowlist_sandbox"]["available"].is_boolean());
        assert!(val["landlock_fallback"]["available"].is_boolean());
        assert!(val["landlock_fallback"]["running_as_root"].is_boolean());
        assert!(val["landlock_fallback"]["detail"].is_string());
    }

    #[test]
    fn probe_landlock_fallback_reports_root_refusal_non_root_abi_and_non_linux() {
        let root_status = probe_landlock_fallback_with("linux", Some(3), true);
        assert!(!root_status.available);
        assert!(root_status.running_as_root);
        assert_eq!(root_status.landlock_abi, Some(3));
        assert_eq!(root_status.detail, ERR_LANDLOCK_AS_ROOT);

        let non_root = probe_landlock_fallback_with("linux", Some(4), false);
        assert!(non_root.available);
        assert!(!non_root.running_as_root);
        assert_eq!(non_root.landlock_abi, Some(4));
        assert!(non_root.detail.contains("ABI v4"), "{}", non_root.detail);

        let no_lsm = probe_landlock_fallback_with("linux", None, false);
        assert!(!no_lsm.available);
        assert!(!no_lsm.running_as_root);

        let macos = probe_landlock_fallback_with("macos", Some(4), true);
        assert!(!macos.available);
        assert!(!macos.running_as_root);
        assert!(macos.detail.contains("Linux-only"), "{}", macos.detail);
    }

    #[test]
    fn check_manvi_proxy_bridge_verifies_sibling_and_fail_closed_env_override() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().expect("tempdir");
        let suite_dir = tmp.path().join("suite-bin");
        std::fs::create_dir_all(&suite_dir).expect("mkdir");
        let manvi_bin = suite_dir.join("manvi");
        std::fs::write(&manvi_bin, "#!/bin/sh\nexit 0\n").expect("write manvi");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&manvi_bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&manvi_bin, perms).unwrap();
        }
        let manvi_str = manvi_bin.to_string_lossy().into_owned();

        // Missing beside manvi -> flagged as not installed and recommends MANVI_PROXY_BRIDGE_BINARY.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("MANVI_PROXY_BRIDGE_BIN")
                .remove("MANVI_PROXY_BRIDGE_BINARY")
                .remove("WAYLODE_BIN_DIR");
            let missing = check_manvi_proxy_bridge(Some(&manvi_str));
            assert!(!missing.installed);
            let reason = missing.reason.as_deref().unwrap_or("");
            assert!(reason.contains("manvi-proxy-bridge"), "{reason}");
            assert!(reason.contains("MANVI_PROXY_BRIDGE_BINARY"), "{reason}");
        }

        // Present and executable beside manvi -> installed.
        let bridge_bin = suite_dir.join("manvi-proxy-bridge");
        std::fs::write(&bridge_bin, "#!/bin/sh\nexit 0\n").expect("write bridge");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&bridge_bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&bridge_bin, perms).unwrap();
        }
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("MANVI_PROXY_BRIDGE_BIN")
                .remove("MANVI_PROXY_BRIDGE_BINARY")
                .remove("WAYLODE_BIN_DIR");
            let found = check_manvi_proxy_bridge(Some(&manvi_str));
            assert!(found.installed, "{found:?}");
            assert_eq!(
                found.path.as_deref(),
                Some(bridge_bin.to_string_lossy().as_ref())
            );
        }

        // Invalid MANVI_PROXY_BRIDGE_BIN must fail closed even when sibling exists.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("MANVI_PROXY_BRIDGE_BINARY")
                .set("MANVI_PROXY_BRIDGE_BIN", "/no/such/manvi-proxy-bridge");
            let invalid = check_manvi_proxy_bridge(Some(&manvi_str));
            assert!(!invalid.installed);
            assert!(invalid.path.is_none());
            assert!(invalid
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("MANVI_PROXY_BRIDGE_BIN"));
        }

        // Valid MANVI_PROXY_BRIDGE_BIN overrides sibling when canonical is unset.
        let override_bin = tmp.path().join("override-bridge");
        std::fs::write(&override_bin, "#!/bin/sh\nexit 0\n").expect("write override");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&override_bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&override_bin, perms).unwrap();
        }
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("MANVI_PROXY_BRIDGE_BINARY")
                .set("MANVI_PROXY_BRIDGE_BIN", &override_bin);
            let ok = check_manvi_proxy_bridge(Some(&manvi_str));
            assert!(ok.installed, "{ok:?}");
            assert_eq!(
                ok.path.as_deref(),
                Some(override_bin.to_string_lossy().as_ref())
            );
        }

        // Invalid MANVI_PROXY_BRIDGE_BINARY must fail closed even when MANVI_PROXY_BRIDGE_BIN is valid.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .set("MANVI_PROXY_BRIDGE_BINARY", "/no/such/canonical-bridge")
                .set("MANVI_PROXY_BRIDGE_BIN", &override_bin);
            let invalid = check_manvi_proxy_bridge(Some(&manvi_str));
            assert!(!invalid.installed);
            assert!(invalid.path.is_none());
            assert!(invalid
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("MANVI_PROXY_BRIDGE_BINARY"));
        }

        // Valid MANVI_PROXY_BRIDGE_BINARY takes precedence over MANVI_PROXY_BRIDGE_BIN.
        let canonical_bin = tmp.path().join("canonical-bridge");
        std::fs::write(&canonical_bin, "#!/bin/sh\nexit 0\n").expect("write canonical");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&canonical_bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&canonical_bin, perms).unwrap();
        }
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .set("MANVI_PROXY_BRIDGE_BINARY", &canonical_bin)
                .set("MANVI_PROXY_BRIDGE_BIN", &override_bin);
            let ok = check_manvi_proxy_bridge(Some(&manvi_str));
            assert!(ok.installed, "{ok:?}");
            assert_eq!(
                ok.path.as_deref(),
                Some(canonical_bin.to_string_lossy().as_ref())
            );
        }
    }
}
