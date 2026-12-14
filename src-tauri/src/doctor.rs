//! Shared Waylode environment & agent diagnostics (`waylode doctor` and GUI).
//!
//! Owns `DoctorReport`, companion binary checks, agent CLI checks (consulting
//! `tools.json` overrides before extended GUI PATH lookup), stale MCP process
//! checks, duplicate MCP registration checks, and OS sandbox probing so the
//! CLI and desktop Diagnostics modal report identical results.

use crate::engine::process::{
    capture_command, effective_gui_path_string, find_external_tool_with, is_executable_file,
    refresh_login_shell_path_cache,
};
use crate::procguard::sandbox::{probe_sandbox_support, SandboxSupport};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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

pub const AGENT_CLI_BINARIES: [&str; 5] = ["claude", "manvi", "codex", "grok", "agy"];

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub fix_requested: bool,
    pub binaries: Vec<BinaryCheck>,
    pub agent_clis: Vec<BinaryCheck>,
    pub effective_path: String,
    pub agent_binary_paths: BTreeMap<String, String>,
    pub stale_processes: Vec<StaleProcessCheck>,
    pub mcp_duplicates: Vec<McpDuplicateCheck>,
    pub sandbox: SandboxSupport,
    pub fixes_applied: Vec<String>,
    pub warnings: Vec<String>,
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

fn locate_companion_binary(name: &str) -> Option<PathBuf> {
    if name == "waylode-worktree" {
        if let Some(explicit) = std::env::var_os("WAYLODE_WORKTREE_BIN").filter(|v| !v.is_empty()) {
            let p = PathBuf::from(explicit);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(&exe_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    if let Some(home) = home_dir() {
        for dir in [
            home.join(".local").join("bin"),
            home.join(".cargo").join("bin"),
        ] {
            let cand = dir.join(&exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    find_external_tool_with(name, path_var.as_deref(), home.as_deref()).map(PathBuf::from)
}

fn probe_binary_at_path(name: &str, path: &Path, version_args: &[&str]) -> BinaryCheck {
    let path_str = path.to_string_lossy().into_owned();
    let mtime = file_mtime_epoch_secs(path);

    if version_args.is_empty() {
        let executable = is_executable_file(path);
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

fn check_companion_binary(name: &str, version_args: &[&str]) -> BinaryCheck {
    let Some(path) = locate_companion_binary(name) else {
        return BinaryCheck {
            id: name.to_string(),
            installed: false,
            path: None,
            version: None,
            mtime_epoch_secs: None,
            reason: Some(format!("`{name}` was not found beside waylode or on PATH")),
        };
    };
    probe_binary_at_path(name, &path, version_args)
}

fn collect_binary_checks() -> Vec<BinaryCheck> {
    let suite = crate::tool_install::components::suite_status();
    let mut checks = Vec::with_capacity(REQUIRED_BINARIES.len());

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

    checks.push(check_companion_binary("waylode-mcp", &["--version"]));
    checks.push(check_companion_binary("waylode-hook", &[]));
    checks.push(check_companion_binary("waylode-worktree", &["--version"]));
    checks
}

fn check_agent_cli(name: &str, overrides: &BTreeMap<String, String>) -> BinaryCheck {
    if let Some(raw_override) = overrides.get(name) {
        if let Err(err) = crate::tool_config::validate_agent_binary_path(name, raw_override) {
            return BinaryCheck {
                id: name.to_string(),
                installed: false,
                path: Some(raw_override.clone()),
                version: None,
                mtime_epoch_secs: file_mtime_epoch_secs(Path::new(raw_override)),
                reason: Some(format!("configured override invalid: {err}")),
            };
        }
        return probe_binary_at_path(name, Path::new(raw_override), &["--version"]);
    }

    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let Some(found) = find_external_tool_with(name, path_var.as_deref(), home.as_deref()) else {
        return BinaryCheck {
            id: name.to_string(),
            installed: false,
            path: None,
            version: None,
            mtime_epoch_secs: None,
            reason: Some(format!(
                "`{name}` was not found on the effective GUI PATH (set a custom path override in Diagnostics if installed elsewhere)"
            )),
        };
    };
    probe_binary_at_path(name, Path::new(&found), &["--version"])
}

fn collect_agent_cli_checks(overrides: &BTreeMap<String, String>) -> Vec<BinaryCheck> {
    AGENT_CLI_BINARIES
        .iter()
        .map(|id| check_agent_cli(id, overrides))
        .collect()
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

pub fn build_doctor_report(fix: bool) -> DoctorReport {
    build_doctor_report_with_options(fix, false)
}

pub fn build_doctor_report_with_options(fix: bool, refresh_path: bool) -> DoctorReport {
    if refresh_path {
        let _ = refresh_login_shell_path_cache();
    }
    let effective_path = effective_gui_path_string();
    let agent_binary_paths = crate::tool_config::agent_binary_paths();
    let binaries = collect_binary_checks();
    let agent_clis = collect_agent_cli_checks(&agent_binary_paths);
    let stale_processes = check_and_fix_stale_processes(&binaries, fix);
    let devmap_installed = binaries.iter().any(|b| b.id == "devmap" && b.installed);
    let mcp_duplicates = match home_dir() {
        Some(home) => inspect_and_fix_mcp_configs(&home, devmap_installed, fix),
        None => Vec::new(),
    };
    let sandbox = probe_sandbox_support();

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
    for a in &agent_clis {
        if !a.installed {
            warnings.push(format!(
                "optional agent CLI `{}` not found: {}",
                a.id,
                a.reason.as_deref().unwrap_or("not found")
            ));
        }
    }
    if !sandbox.available {
        warnings.push(sandbox.detail.clone());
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
    // Missing optional agent CLIs are reported as informational warnings and
    // never mark core Waylode health failed.
    let ok = all_binaries_installed && sandbox.available && !unresolved_stale && !unresolved_dups;

    DoctorReport {
        ok,
        fix_requested: fix,
        binaries,
        agent_clis,
        effective_path,
        agent_binary_paths,
        stale_processes,
        mcp_duplicates,
        sandbox,
        fixes_applied,
        warnings,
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
    fn doctor_json_report_contains_required_binaries_agent_clis_and_sandbox_fields() {
        let report = build_doctor_report(false);
        let ids: Vec<&str> = report.binaries.iter().map(|b| b.id.as_str()).collect();
        for required in REQUIRED_BINARIES {
            assert!(ids.contains(&required), "missing {required} in {ids:?}");
        }
        let agent_ids: Vec<&str> = report.agent_clis.iter().map(|b| b.id.as_str()).collect();
        for agent in AGENT_CLI_BINARIES {
            assert!(
                agent_ids.contains(&agent),
                "missing agent CLI {agent} in {agent_ids:?}"
            );
        }
        let val = serde_json::to_value(&report).expect("serialize DoctorReport");
        assert!(val["binaries"].is_array());
        assert!(val["agent_clis"].is_array());
        assert!(val["effective_path"].is_string());
        assert!(val["agent_binary_paths"].is_object());
        assert!(val["stale_processes"].is_array());
        assert!(val["mcp_duplicates"].is_array());
        assert!(val["sandbox"]["backend"].is_string());
    }

    #[test]
    fn login_shell_path_parser_extracts_absolute_deduped_dirs() {
        let raw = if cfg!(windows) {
            "Welcome banner\n__WAYLODE_PATH_START__C:\\Tools\\bin;relative\\dir;C:\\Tools\\bin;C:\\Users\\dev\\.bun\\bin__WAYLODE_PATH_END__\ntrailing"
        } else {
            "Welcome banner\n__WAYLODE_PATH_START__/opt/nvm/bin:./relative:/opt/nvm/bin:/usr/local/bin:__WAYLODE_PATH_END__\ntrailing"
        };
        let dirs = crate::engine::process::parse_login_shell_path_output(raw);
        assert_eq!(dirs.len(), 2);
        assert!(dirs.iter().all(|d| d.is_absolute()));
    }

    #[test]
    fn path_env_key_preserves_windows_casing_when_folding() {
        let vars = vec![("HOME", "/tmp"), ("Path", "C:\\Windows")];
        assert_eq!(
            crate::engine::process::path_env_key_from_vars(vars.clone(), true),
            std::ffi::OsString::from("Path")
        );
        assert_eq!(
            crate::engine::process::path_env_key_from_vars(vars, false),
            std::ffi::OsString::from("PATH")
        );
    }

    #[test]
    fn agent_binary_path_validation_rejects_relative_and_non_executable_files() {
        let dir = tempfile::tempdir().unwrap();
        let non_exec = dir.path().join("claude-non-exec");
        std::fs::write(&non_exec, "#!/bin/sh\necho 1.0.0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        }

        // Relative path must be rejected.
        assert!(crate::tool_config::validate_agent_binary_path("claude", "./claude").is_err());
        // Unknown agent ID must be rejected.
        assert!(
            crate::tool_config::validate_agent_binary_path("unknown", "/usr/bin/true").is_err()
        );
        // Missing file must be rejected.
        let missing = dir.path().join("does-not-exist");
        assert!(crate::tool_config::validate_agent_binary_path(
            "claude",
            &missing.to_string_lossy()
        )
        .is_err());
        // Non-executable file on Unix must be rejected.
        #[cfg(unix)]
        assert!(crate::tool_config::validate_agent_binary_path(
            "claude",
            &non_exec.to_string_lossy()
        )
        .is_err());

        // Executable file must be accepted and probed by check_agent_cli.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let exec_bin = dir.path().join("claude-ok");
            std::fs::write(&exec_bin, "#!/bin/sh\necho 'claude 9.9.9'\n").unwrap();
            std::fs::set_permissions(&exec_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            let valid = crate::tool_config::validate_agent_binary_path(
                "claude",
                &exec_bin.to_string_lossy(),
            )
            .expect("executable override must pass");
            let mut overrides = BTreeMap::new();
            overrides.insert("claude".to_string(), valid.clone());
            let check = check_agent_cli("claude", &overrides);
            assert!(check.installed);
            assert_eq!(check.path.as_deref(), Some(valid.as_str()));
            assert_eq!(check.version.as_deref(), Some("claude 9.9.9"));
        }
    }
}
