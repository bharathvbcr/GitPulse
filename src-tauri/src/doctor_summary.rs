//! Shared diagnostics and target-scoped, natively confirmed doctor remediation.
//!
//! This module stays free of `gui` crates (`tauri`, `rfd`) so the headless
//! binaries (`wayloded`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd`) keep
//! building with `--no-default-features`. Desktop IPC handlers pass
//! `&crate::desktop::confirm::native` into [`apply_doctor_fix_plan_confirmed`]
//! so webview script can neither fabricate approval nor widen the approved
//! target set.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::SystemTime;
use std::time::{Duration, UNIX_EPOCH};

use crate::engine::process::{capture_command, find_external_tool_with};
use crate::procguard::sandbox::{probe_sandbox_support, SandboxSupport};

/// Companion binaries inspected by Waylode Doctor.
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
    /// One of `"ok"`, `"missing_env"`, `"fixed"`, or `"malformed"`.
    pub status: String,
    pub detail: String,
}

/// Read-only environment health summary displayed in the Welcome Launchpad and
/// refreshed after confirmed remediation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaylodeDoctorSummary {
    pub ok: bool,
    pub binaries: Vec<BinaryCheck>,
    pub stale_processes: Vec<StaleProcessCheck>,
    pub mcp_duplicates: Vec<McpDuplicateCheck>,
    pub sandbox: SandboxSupport,
    pub warnings: Vec<String>,
    pub missing_binaries: Vec<String>,
    pub fixable_count: usize,
}

/// Exact stale MCP process target bound into a remediation plan.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct DoctorStaleProcessTarget {
    pub pid: u32,
    pub binary_id: String,
    pub binary_path: String,
    pub command: String,
    pub started_epoch_secs: u64,
    pub binary_mtime_epoch_secs: u64,
}

/// Exact MCP host configuration file target bound into a remediation plan.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct DoctorMcpConfigTarget {
    pub host: String,
    pub config_path: String,
    pub server_names: Vec<String>,
    pub detail: String,
}

/// Backend-computed remediation plan bound by exact targets and a SHA-256 digest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DoctorFixPlan {
    pub digest: String,
    pub stale_processes: Vec<DoctorStaleProcessTarget>,
    pub mcp_configs: Vec<DoctorMcpConfigTarget>,
}

/// Outcome returned after native confirmation and target-scoped remediation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorFixApplyResult {
    pub applied: Vec<String>,
    pub summary: WaylodeDoctorSummary,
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
    let path_str = path.to_string_lossy().into_owned();
    let mtime = file_mtime_epoch_secs(&path);

    if version_args.is_empty() {
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(&path)
                .is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        };
        #[cfg(not(unix))]
        let executable = path.is_file();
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

/// Collects installation checks for all required companion binaries.
pub fn collect_binary_checks() -> Vec<BinaryCheck> {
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

/// Detects running MCP processes older than their installed binary on disk.
pub fn detect_live_stale_processes(binaries: &[BinaryCheck]) -> Vec<StaleProcessCheck> {
    #[cfg(not(unix))]
    {
        let _ = binaries;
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
        detect_stale_processes(&out.stdout_text(), now, &targets, std::process::id())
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

fn mcp_config_candidates(home: &Path) -> [(&'static str, PathBuf); 6] {
    [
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
    ]
}

/// Inspects known host MCP JSON configurations for duplicate DevMap exposure
/// (`WAYLODE_MCP_NO_DEVMAP=1` missing when `devmap` is co-installed) without
/// mutating any file, returning both the diagnostic checks and the exact
/// fixable targets.
pub fn inspect_mcp_configs(
    home: &Path,
    devmap_binary_installed: bool,
) -> (Vec<McpDuplicateCheck>, Vec<DoctorMcpConfigTarget>) {
    let mut parsed_configs: Vec<(&str, PathBuf, serde_json::Value)> = Vec::new();
    let mut results = Vec::new();
    let mut targets = Vec::new();
    let mut any_config_has_devmap = false;

    for (host, path) in mcp_config_candidates(home) {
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
        return (results, targets);
    }

    for (host, path, root) in parsed_configs {
        let Some(servers) = root.get("mcpServers").and_then(|s| s.as_object()) else {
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
        let path_str = path.to_string_lossy().into_owned();
        if missing_names.is_empty() {
            results.push(McpDuplicateCheck {
                host: host.to_string(),
                config_path: path_str,
                status: "ok".into(),
                detail: "WAYLODE_MCP_NO_DEVMAP=1 is already configured".into(),
            });
            continue;
        }
        let detail = format!(
            "co-installed devmap detected; {} missing WAYLODE_MCP_NO_DEVMAP=1",
            missing_names.join(", ")
        );
        results.push(McpDuplicateCheck {
            host: host.to_string(),
            config_path: path_str.clone(),
            status: "missing_env".into(),
            detail: detail.clone(),
        });
        targets.push(DoctorMcpConfigTarget {
            host: host.to_string(),
            config_path: path_str,
            server_names: missing_names,
            detail,
        });
    }

    (results, targets)
}

/// Applies `WAYLODE_MCP_NO_DEVMAP=1` strictly to the named `server_names` in
/// the single MCP config file `target.config_path`.
pub fn apply_mcp_config_target(target: &DoctorMcpConfigTarget) -> Result<String, String> {
    let path = Path::new(&target.config_path);
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let mut root: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("{} is invalid JSON: {e}", path.display()))?;
    let servers = root
        .get_mut("mcpServers")
        .and_then(|s| s.as_object_mut())
        .ok_or_else(|| format!("{} has no mcpServers object", path.display()))?;

    for name in &target.server_names {
        let entry = servers
            .get_mut(name)
            .ok_or_else(|| format!("{} no longer defines server `{name}`", path.display()))?;
        let entry_obj = entry
            .as_object_mut()
            .ok_or_else(|| format!("{name} entry in {} is not a JSON object", path.display()))?;
        let env_val = entry_obj
            .entry("env")
            .or_insert_with(|| serde_json::json!({}));
        let env_obj = env_val
            .as_object_mut()
            .ok_or_else(|| format!("{name}.env in {} is not a JSON object", path.display()))?;
        env_obj.insert("WAYLODE_MCP_NO_DEVMAP".into(), serde_json::json!("1"));
    }

    write_json_atomic(path, &root)?;
    Ok(format!(
        "{}: set WAYLODE_MCP_NO_DEVMAP=1 on {}",
        target.config_path,
        target.server_names.join(", ")
    ))
}

/// Computes a deterministic SHA-256 hex digest over the canonical target list.
pub fn compute_plan_digest(
    stale_processes: &[DoctorStaleProcessTarget],
    mcp_configs: &[DoctorMcpConfigTarget],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"waylode-doctor-fix-plan-v1\n");
    for proc_target in stale_processes {
        hasher.update(b"proc:");
        hasher.update(proc_target.pid.to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(proc_target.binary_id.as_bytes());
        hasher.update(b"|");
        hasher.update(proc_target.binary_path.as_bytes());
        hasher.update(b"|");
        hasher.update(proc_target.started_epoch_secs.to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(proc_target.binary_mtime_epoch_secs.to_string().as_bytes());
        hasher.update(b"\n");
    }
    for cfg in mcp_configs {
        hasher.update(b"mcp:");
        hasher.update(cfg.host.as_bytes());
        hasher.update(b"|");
        hasher.update(cfg.config_path.as_bytes());
        hasher.update(b"|");
        hasher.update(cfg.server_names.join(",").as_bytes());
        hasher.update(b"\n");
    }
    let bytes = hasher.finalize();
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Builds a canonical [`DoctorFixPlan`] from concrete target lists.
pub fn assemble_fix_plan(
    mut stale_processes: Vec<DoctorStaleProcessTarget>,
    mut mcp_configs: Vec<DoctorMcpConfigTarget>,
) -> DoctorFixPlan {
    stale_processes.sort();
    for cfg in &mut mcp_configs {
        cfg.server_names.sort();
    }
    mcp_configs.sort();
    let digest = compute_plan_digest(&stale_processes, &mcp_configs);
    DoctorFixPlan {
        digest,
        stale_processes,
        mcp_configs,
    }
}

/// Builds a read-only [`WaylodeDoctorSummary`] for the desktop UI.
pub fn build_doctor_summary() -> WaylodeDoctorSummary {
    let binaries = collect_binary_checks();
    let stale_processes = detect_live_stale_processes(&binaries);
    let devmap_installed = binaries.iter().any(|b| b.id == "devmap" && b.installed);
    let (mcp_duplicates, mcp_targets) = match home_dir() {
        Some(home) => inspect_mcp_configs(&home, devmap_installed),
        None => (Vec::new(), Vec::new()),
    };
    let sandbox = probe_sandbox_support();

    let mut missing_binaries = Vec::new();
    let mut warnings = Vec::new();
    for b in &binaries {
        if !b.installed {
            missing_binaries.push(b.id.clone());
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
    let fixable_count = stale_processes.len() + mcp_targets.len();

    WaylodeDoctorSummary {
        ok,
        binaries,
        stale_processes,
        mcp_duplicates,
        sandbox,
        warnings,
        missing_binaries,
        fixable_count,
    }
}

/// Builds a fresh, read-only [`DoctorFixPlan`] naming every stale MCP process
/// and MCP host config file currently eligible for remediation.
pub fn build_doctor_fix_plan() -> DoctorFixPlan {
    let binaries = collect_binary_checks();
    let stale_processes: Vec<DoctorStaleProcessTarget> = detect_live_stale_processes(&binaries)
        .into_iter()
        .map(|s| DoctorStaleProcessTarget {
            pid: s.pid,
            binary_id: s.binary_id,
            binary_path: s.binary_path,
            command: s.command,
            started_epoch_secs: s.started_epoch_secs,
            binary_mtime_epoch_secs: s.binary_mtime_epoch_secs,
        })
        .collect();
    let devmap_installed = binaries.iter().any(|b| b.id == "devmap" && b.installed);
    let (_checks, mcp_configs) = match home_dir() {
        Some(home) => inspect_mcp_configs(&home, devmap_installed),
        None => (Vec::new(), Vec::new()),
    };
    assemble_fix_plan(stale_processes, mcp_configs)
}

/// Formats the native OS confirmation prompt listing every exact repair target.
pub fn format_confirmation_prompt(plan: &DoctorFixPlan) -> String {
    let mut lines = Vec::new();
    lines.push("Waylode Doctor will apply the following exact fixes:".to_string());
    if !plan.stale_processes.is_empty() {
        lines.push(String::new());
        lines.push("Send SIGTERM to stale MCP processes:".to_string());
        for proc_target in &plan.stale_processes {
            lines.push(format!(
                "  - PID {} ({}) — {}",
                proc_target.pid, proc_target.binary_id, proc_target.binary_path
            ));
        }
    }
    if !plan.mcp_configs.is_empty() {
        lines.push(String::new());
        lines.push("Set WAYLODE_MCP_NO_DEVMAP=1 in MCP config files:".to_string());
        for cfg in &plan.mcp_configs {
            lines.push(format!(
                "  - {} ({}) [servers: {}]",
                cfg.host,
                cfg.config_path,
                cfg.server_names.join(", ")
            ));
        }
    }
    lines.push(String::new());
    lines.push("Only these listed targets will be modified. Continue?".to_string());
    lines.join("\n")
}

/// Core target-bound remediation runner with injectable dependencies for tests.
pub fn apply_doctor_fix_plan_with<FLive, FKill, FFixMcp, FSummary>(
    requested: &DoctorFixPlan,
    live_plan_fn: FLive,
    mut kill_fn: FKill,
    mut fix_mcp_fn: FFixMcp,
    summary_fn: FSummary,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<DoctorFixApplyResult, String>
where
    FLive: Fn() -> DoctorFixPlan,
    FKill: FnMut(&DoctorStaleProcessTarget) -> Result<String, String>,
    FFixMcp: FnMut(&DoctorMcpConfigTarget) -> Result<String, String>,
    FSummary: FnOnce() -> WaylodeDoctorSummary,
{
    if requested.stale_processes.is_empty() && requested.mcp_configs.is_empty() {
        return Err("No doctor fixes are present in this plan.".to_string());
    }

    let live_before = live_plan_fn();
    let expected_digest =
        compute_plan_digest(&live_before.stale_processes, &live_before.mcp_configs);
    if requested.digest != live_before.digest
        || requested.digest != expected_digest
        || requested.stale_processes != live_before.stale_processes
        || requested.mcp_configs != live_before.mcp_configs
    {
        return Err(
            "Doctor remediation plan is stale or mismatched. Refresh the plan and review the updated targets before applying."
                .to_string(),
        );
    }

    let prompt = format_confirmation_prompt(&live_before);
    if !confirm("Apply Waylode Doctor fixes?", &prompt) {
        return Err("Doctor remediation was cancelled.".to_string());
    }

    // Re-verify live targets after the modal returns so nothing changed while
    // the user was reading the dialog.
    let live_after = live_plan_fn();
    if live_after.digest != live_before.digest
        || live_after.stale_processes != live_before.stale_processes
        || live_after.mcp_configs != live_before.mcp_configs
    {
        return Err(
            "Environment changed while waiting for confirmation. Refresh the plan and review the updated targets."
                .to_string(),
        );
    }

    let mut applied = Vec::new();
    let mut errors = Vec::new();

    for proc_target in &live_after.stale_processes {
        match kill_fn(proc_target) {
            Ok(detail) => applied.push(detail),
            Err(err) => errors.push(err),
        }
    }

    for cfg_target in &live_after.mcp_configs {
        match fix_mcp_fn(cfg_target) {
            Ok(detail) => applied.push(detail),
            Err(err) => errors.push(err),
        }
    }

    if !errors.is_empty() {
        return Err(format!("Some doctor fixes failed: {}", errors.join("; ")));
    }

    Ok(DoctorFixApplyResult {
        applied,
        summary: summary_fn(),
    })
}

/// Validates a previewed [`DoctorFixPlan`] against live state, requests native
/// OS confirmation naming every target, applies only those approved targets,
/// and returns a refreshed [`WaylodeDoctorSummary`].
pub fn apply_doctor_fix_plan_confirmed(
    requested: &DoctorFixPlan,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<DoctorFixApplyResult, String> {
    apply_doctor_fix_plan_with(
        requested,
        build_doctor_fix_plan,
        |proc_target| {
            crate::procguard::terminate_process(proc_target.pid, "waylode doctor confirmed fix")
                .map(|()| {
                    format!(
                        "sent SIGTERM to stale {} process {}",
                        proc_target.binary_id, proc_target.pid
                    )
                })
                .map_err(|err| {
                    format!(
                        "failed to send SIGTERM to PID {} ({}): {err}",
                        proc_target.pid, proc_target.binary_id
                    )
                })
        },
        apply_mcp_config_target,
        build_doctor_summary,
        confirm,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn sample_summary() -> WaylodeDoctorSummary {
        WaylodeDoctorSummary {
            ok: true,
            binaries: Vec::new(),
            stale_processes: Vec::new(),
            mcp_duplicates: Vec::new(),
            sandbox: SandboxSupport {
                available: true,
                backend: crate::procguard::sandbox::SandboxBackend::Unsupported,
                executable: None,
                detail: "test sandbox".to_string(),
            },
            warnings: Vec::new(),
            missing_binaries: Vec::new(),
            fixable_count: 0,
        }
    }

    fn sample_plan() -> DoctorFixPlan {
        assemble_fix_plan(
            vec![DoctorStaleProcessTarget {
                pid: 4242,
                binary_id: "waylode-mcp".to_string(),
                binary_path: "/usr/local/bin/waylode-mcp".to_string(),
                command: "/usr/local/bin/waylode-mcp".to_string(),
                started_epoch_secs: 1_700_000_000,
                binary_mtime_epoch_secs: 1_700_000_600,
            }],
            vec![DoctorMcpConfigTarget {
                host: "cursor".to_string(),
                config_path: "/tmp/example/.cursor/mcp.json".to_string(),
                server_names: vec!["waylode".to_string()],
                detail: "co-installed devmap detected; waylode missing WAYLODE_MCP_NO_DEVMAP=1"
                    .to_string(),
            }],
        )
    }

    #[test]
    fn refuses_empty_plan_without_asking() {
        let empty = assemble_fix_plan(Vec::new(), Vec::new());
        let asked = Cell::new(false);
        let result = apply_doctor_fix_plan_with(
            &empty,
            || empty.clone(),
            |_| unreachable!("must not terminate processes"),
            |_| unreachable!("must not edit files"),
            sample_summary,
            &|_, _| {
                asked.set(true);
                true
            },
        );
        assert!(result.is_err());
        assert!(!asked.get());
    }

    #[test]
    fn refuses_stale_or_mismatched_plan_before_confirm_and_without_mutating() {
        let previewed = sample_plan();
        let mut drifted = previewed.clone();
        drifted.stale_processes[0].pid = 9999;
        drifted.digest = compute_plan_digest(&drifted.stale_processes, &drifted.mcp_configs);

        let asked = Cell::new(false);
        let mutated = Cell::new(false);
        let result = apply_doctor_fix_plan_with(
            &previewed,
            || drifted.clone(),
            |_| {
                mutated.set(true);
                Ok(String::new())
            },
            |_| {
                mutated.set(true);
                Ok(String::new())
            },
            sample_summary,
            &|_, _| {
                asked.set(true);
                true
            },
        );

        let err = result.expect_err("mismatched plan must be rejected");
        assert!(err.contains("stale or mismatched"));
        assert!(
            !asked.get(),
            "must reject before opening native confirmation"
        );
        assert!(!mutated.get(), "must not mutate processes or files");
    }

    #[test]
    fn declined_native_confirmation_mutates_nothing() {
        let plan = sample_plan();
        let prompt_seen = std::cell::RefCell::new(String::new());
        let mutated = Cell::new(false);

        let result = apply_doctor_fix_plan_with(
            &plan,
            || plan.clone(),
            |_| {
                mutated.set(true);
                Ok(String::new())
            },
            |_| {
                mutated.set(true);
                Ok(String::new())
            },
            sample_summary,
            &|_title, body| {
                *prompt_seen.borrow_mut() = body.to_string();
                false
            },
        );

        let err = result.expect_err("declined confirmation must fail");
        assert!(err.contains("cancelled"));
        assert!(!mutated.get());
        let prompt = prompt_seen.borrow();
        assert!(prompt.contains("4242"));
        assert!(prompt.contains("/usr/local/bin/waylode-mcp"));
        assert!(prompt.contains("/tmp/example/.cursor/mcp.json"));
    }

    #[test]
    fn approved_plan_applies_exact_targets_only_and_updates_mcp_config_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let cursor_dir = dir.path().join(".cursor");
        std::fs::create_dir_all(&cursor_dir).unwrap();
        let mcp_path = cursor_dir.join("mcp.json");
        std::fs::write(
            &mcp_path,
            serde_json::json!({
                "mcpServers": {
                    "devmap": { "command": "devmap", "args": ["mcp"] },
                    "waylode": { "command": "waylode-mcp" },
                    "other": { "command": "other-mcp" }
                }
            })
            .to_string(),
        )
        .unwrap();

        let (checks, mcp_targets) = inspect_mcp_configs(dir.path(), true);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, "missing_env");
        assert_eq!(mcp_targets.len(), 1);

        let plan = assemble_fix_plan(
            vec![DoctorStaleProcessTarget {
                pid: 4242,
                binary_id: "waylode-mcp".to_string(),
                binary_path: "/usr/local/bin/waylode-mcp".to_string(),
                command: "/usr/local/bin/waylode-mcp".to_string(),
                started_epoch_secs: 1_700_000_000,
                binary_mtime_epoch_secs: 1_700_000_600,
            }],
            mcp_targets,
        );

        let mut killed_pids = Vec::new();
        let outcome = apply_doctor_fix_plan_with(
            &plan,
            || plan.clone(),
            |proc_target| {
                killed_pids.push(proc_target.pid);
                Ok(format!("sent SIGTERM to {}", proc_target.pid))
            },
            apply_mcp_config_target,
            sample_summary,
            &|title, body| {
                assert_eq!(title, "Apply Waylode Doctor fixes?");
                assert!(body.contains("4242"));
                assert!(body.contains(&mcp_path.to_string_lossy().into_owned()));
                true
            },
        )
        .expect("approved plan should succeed");

        assert_eq!(killed_pids, vec![4242]);
        assert_eq!(outcome.applied.len(), 2);

        let updated: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
        assert_eq!(
            updated["mcpServers"]["waylode"]["env"]["WAYLODE_MCP_NO_DEVMAP"],
            serde_json::json!("1")
        );
        assert!(
            updated["mcpServers"]["other"].get("env").is_none(),
            "unlisted MCP servers must not be modified"
        );
    }
}
