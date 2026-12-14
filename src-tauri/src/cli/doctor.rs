//! `waylode doctor [--fix] [--json]` diagnostics and safe remediation.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::SystemTime;
use std::time::{Duration, UNIX_EPOCH};
use waylode_lib::engine::process::{capture_command, find_external_tool_with};
use waylode_lib::procguard::sandbox::{probe_sandbox_support, SandboxSupport};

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub fix_requested: bool,
    pub binaries: Vec<BinaryCheck>,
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

fn collect_binary_checks() -> Vec<BinaryCheck> {
    let suite = waylode_lib::tool_install::components::suite_status();
    let mut checks = Vec::with_capacity(REQUIRED_BINARIES.len());

    for id in ["devmap", "manvi", "dcstore", "dcverify", "dcgrep"] {
        if let Some(comp) = suite.components.iter().find(|c| c.id == id) {
            let version = match &comp.version {
                waylode_lib::tool_install::components::VersionReading::Reported { version } => {
                    Some(version.clone())
                }
                waylode_lib::tool_install::components::VersionReading::NotExposed { detail } => {
                    Some(detail.clone())
                }
                waylode_lib::tool_install::components::VersionReading::Unavailable { .. } => None,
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
                match waylode_lib::procguard::terminate_process(
                    proc_entry.pid,
                    "waylode doctor --fix",
                ) {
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

/// Checks known host MCP configurations for duplicate DevMap exposure
/// (`WAYLODE_MCP_NO_DEVMAP=1` missing when `devmap` is co-installed) across
/// Cursor, Antigravity, Claude, Codex, and OpenCode.
pub fn inspect_and_fix_mcp_configs(
    home: &Path,
    devmap_binary_installed: bool,
    fix: bool,
) -> Vec<McpDuplicateCheck> {
    let json_candidates: [(&str, PathBuf, &str, &str); 8] = [
        (
            "cursor",
            home.join(".cursor").join("mcp.json"),
            "mcpServers",
            "env",
        ),
        (
            "antigravity:global",
            home.join(".gemini").join("config").join("mcp_config.json"),
            "mcpServers",
            "env",
        ),
        (
            "antigravity:plugin-mcp-config",
            home.join(".gemini")
                .join("config")
                .join("plugins")
                .join("waylode")
                .join("mcp_config.json"),
            "mcpServers",
            "env",
        ),
        (
            "antigravity:plugin-mcp",
            home.join(".gemini")
                .join("config")
                .join("plugins")
                .join("waylode")
                .join("mcp.json"),
            "mcpServers",
            "env",
        ),
        (
            "claude:global",
            home.join(".claude.json"),
            "mcpServers",
            "env",
        ),
        (
            "claude:settings",
            home.join(".claude").join("settings.json"),
            "mcpServers",
            "env",
        ),
        (
            "opencode:config",
            home.join(".config").join("opencode").join("opencode.json"),
            "mcp",
            "environment",
        ),
        (
            "opencode:home",
            home.join(".opencode.json"),
            "mcp",
            "environment",
        ),
    ];

    let codex_path = home.join(".codex").join("config.toml");

    let mut parsed_configs: Vec<(&str, PathBuf, &str, &str, serde_json::Value)> = Vec::new();
    let mut results = Vec::new();
    let mut any_config_has_devmap = false;

    for (host, path, default_servers_key, default_env_key) in json_candidates {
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
        let (servers_key, env_key) = if val
            .get(default_servers_key)
            .and_then(|s| s.as_object())
            .is_some()
        {
            (default_servers_key, default_env_key)
        } else if val.get("mcpServers").and_then(|s| s.as_object()).is_some() {
            ("mcpServers", "env")
        } else {
            (default_servers_key, default_env_key)
        };
        if val
            .get(servers_key)
            .and_then(|s| s.as_object())
            .is_some_and(json_servers_have_devmap)
        {
            any_config_has_devmap = true;
        }
        parsed_configs.push((host, path, servers_key, env_key, val));
    }

    let codex_raw = if codex_path.is_file() {
        match std::fs::read_to_string(&codex_path) {
            Ok(raw) => {
                if codex_toml_has_devmap(&raw) {
                    any_config_has_devmap = true;
                }
                Some(raw)
            }
            Err(e) => {
                results.push(McpDuplicateCheck {
                    host: "codex".to_string(),
                    config_path: codex_path.to_string_lossy().into_owned(),
                    status: "malformed".into(),
                    detail: format!("could not read {}: {e}", codex_path.display()),
                });
                None
            }
        }
    } else {
        None
    };

    let devmap_coinstalled = devmap_binary_installed || any_config_has_devmap;
    if !devmap_coinstalled {
        return results;
    }

    for (host, path, servers_key, env_key, mut root) in parsed_configs {
        let Some(servers) = root.get_mut(servers_key).and_then(|s| s.as_object_mut()) else {
            continue;
        };
        let mut missing_names = Vec::new();
        let mut has_waylode = false;
        for name in ["waylode", "gitpulse"] {
            if let Some(entry) = servers.get(name) {
                has_waylode = true;
                let has_env = json_server_has_no_devmap_env(entry)
                    || entry
                        .get(env_key)
                        .and_then(|e| e.as_object())
                        .and_then(|e| e.get("WAYLODE_MCP_NO_DEVMAP"))
                        .and_then(|v| v.as_str())
                        == Some("1");
                if !has_env {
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
                        let target_env_key = if entry_obj.contains_key("environment") {
                            "environment"
                        } else if entry_obj.contains_key("env") {
                            "env"
                        } else {
                            env_key
                        };
                        let env_val = entry_obj
                            .entry(target_env_key)
                            .or_insert_with(|| serde_json::json!({}));
                        if let Some(env_obj) = env_val.as_object_mut() {
                            env_obj.insert("WAYLODE_MCP_NO_DEVMAP".into(), serde_json::json!("1"));
                        } else {
                            failed = Some(format!("{name}.{target_env_key} is not a JSON object"));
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

    if let Some(raw) = codex_raw {
        if let Some(check) = inspect_and_fix_codex_toml(&codex_path, &raw, fix) {
            results.push(check);
        }
    }

    results
}

fn codex_toml_section_name(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.starts_with('[') && !trimmed.starts_with("[[") {
        let end = trimmed.find(']')?;
        Some(trimmed[1..end].trim())
    } else {
        None
    }
}

fn codex_toml_has_devmap(raw: &str) -> bool {
    raw.lines().any(|line| {
        codex_toml_section_name(line)
            .is_some_and(|sec| sec == "mcp_servers.devmap" || sec == "mcp_servers.\"devmap\"")
    })
}

fn codex_toml_server_names(raw: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    for name in ["waylode", "gitpulse"] {
        let plain = format!("mcp_servers.{name}");
        let quoted = format!("mcp_servers.\"{name}\"");
        if raw.lines().any(|line| {
            codex_toml_section_name(line).is_some_and(|sec| sec == plain || sec == quoted)
        }) {
            found.push(name);
        }
    }
    found
}

fn codex_toml_server_has_no_devmap(raw: &str, name: &str) -> bool {
    let server_sec = format!("mcp_servers.{name}");
    let env_sec = format!("mcp_servers.{name}.env");
    let mut current: Option<String> = None;
    for line in raw.lines() {
        if let Some(sec) = codex_toml_section_name(line) {
            current = Some(sec.replace('"', ""));
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        match current.as_deref() {
            Some(sec) if sec == env_sec => {
                if let Some((k, v)) = trimmed.split_once('=') {
                    let key = k.trim().trim_matches('"');
                    let val = v.split('#').next().unwrap_or("").trim().trim_matches('"');
                    if key == "WAYLODE_MCP_NO_DEVMAP" && val == "1" {
                        return true;
                    }
                }
            }
            Some(sec)
                if sec == server_sec
                    && trimmed.starts_with("env")
                    && trimmed.contains("WAYLODE_MCP_NO_DEVMAP")
                    && (trimmed.contains("\"1\"") || trimmed.contains("'1'")) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn write_text_atomic(path: &Path, content: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("codex"),
        std::process::id()
    ));
    std::fs::write(&tmp, content.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("failed to replace {}: {e}", path.display())
    })
}

fn inspect_and_fix_codex_toml(path: &Path, raw: &str, fix: bool) -> Option<McpDuplicateCheck> {
    let present = codex_toml_server_names(raw);
    if present.is_empty() {
        return None;
    }
    let missing: Vec<&str> = present
        .into_iter()
        .filter(|name| !codex_toml_server_has_no_devmap(raw, name))
        .collect();
    if missing.is_empty() {
        return Some(McpDuplicateCheck {
            host: "codex".to_string(),
            config_path: path.to_string_lossy().into_owned(),
            status: "ok".into(),
            detail: "WAYLODE_MCP_NO_DEVMAP=1 is already configured".into(),
        });
    }
    if !fix {
        return Some(McpDuplicateCheck {
            host: "codex".to_string(),
            config_path: path.to_string_lossy().into_owned(),
            status: "missing_env".into(),
            detail: format!(
                "co-installed devmap detected; {} missing WAYLODE_MCP_NO_DEVMAP=1 (run `waylode doctor --fix`)",
                missing.join(", ")
            ),
        });
    }

    let mut updated = raw.to_string();
    if !updated.ends_with('\n') {
        updated.push('\n');
    }
    for name in &missing {
        let env_header = format!("[mcp_servers.{name}.env]");
        if let Some(pos) = updated.find(&env_header) {
            let insert_at = updated[pos..]
                .find('\n')
                .map(|off| pos + off + 1)
                .unwrap_or(updated.len());
            updated.insert_str(insert_at, "WAYLODE_MCP_NO_DEVMAP = \"1\"\n");
        } else {
            updated.push_str(&format!(
                "\n[mcp_servers.{name}.env]\nWAYLODE_MCP_NO_DEVMAP = \"1\"\n"
            ));
        }
    }
    match write_text_atomic(path, &updated) {
        Ok(()) => Some(McpDuplicateCheck {
            host: "codex".to_string(),
            config_path: path.to_string_lossy().into_owned(),
            status: "fixed".into(),
            detail: format!("set WAYLODE_MCP_NO_DEVMAP=1 on {}", missing.join(", ")),
        }),
        Err(e) => Some(McpDuplicateCheck {
            host: "codex".to_string(),
            config_path: path.to_string_lossy().into_owned(),
            status: "missing_env".into(),
            detail: e,
        }),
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
        fix_requested: fix,
        binaries,
        stale_processes,
        mcp_duplicates,
        sandbox,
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
    fn doctor_json_report_contains_all_required_binaries_and_sandbox_fields() {
        let report = build_doctor_report(false);
        let ids: Vec<&str> = report.binaries.iter().map(|b| b.id.as_str()).collect();
        for required in REQUIRED_BINARIES {
            assert!(ids.contains(&required), "missing {required} in {ids:?}");
        }
        let val = serde_json::to_value(&report).expect("serialize DoctorReport");
        assert!(val["binaries"].is_array());
        assert!(val["stale_processes"].is_array());
        assert!(val["mcp_duplicates"].is_array());
        assert!(val["sandbox"]["backend"].is_string());
    }

    #[test]
    fn doctor_verifies_and_fixes_no_devmap_across_all_five_hosts() {
        let home = tempfile::tempdir().unwrap();
        // 1. Cursor
        let cursor = home.path().join(".cursor/mcp.json");
        std::fs::create_dir_all(cursor.parent().unwrap()).unwrap();
        std::fs::write(
            &cursor,
            r#"{"mcpServers":{"waylode":{"command":"/bin/waylode-mcp"},"devmap":{"command":"devmap","args":["mcp"]}}}"#,
        )
        .unwrap();
        // 2. Antigravity
        let agy = home.path().join(".gemini/config/mcp_config.json");
        std::fs::create_dir_all(agy.parent().unwrap()).unwrap();
        std::fs::write(
            &agy,
            r#"{"mcpServers":{"waylode":{"command":"/bin/waylode-mcp"}}}"#,
        )
        .unwrap();
        // 3. Claude
        let claude = home.path().join(".claude.json");
        std::fs::write(
            &claude,
            r#"{"mcpServers":{"waylode":{"command":"/bin/waylode-mcp"}}}"#,
        )
        .unwrap();
        // 4. Codex
        let codex = home.path().join(".codex/config.toml");
        std::fs::create_dir_all(codex.parent().unwrap()).unwrap();
        std::fs::write(
            &codex,
            "[mcp_servers.waylode]\ncommand = \"/bin/waylode-mcp\"\n\n[mcp_servers.devmap]\ncommand = \"devmap\"\nargs = [\"mcp\"]\n",
        )
        .unwrap();
        // 5. OpenCode
        let opencode = home.path().join(".config/opencode/opencode.json");
        std::fs::create_dir_all(opencode.parent().unwrap()).unwrap();
        std::fs::write(
            &opencode,
            r#"{"mcp":{"waylode":{"type":"local","command":["/bin/waylode-mcp"]}}}"#,
        )
        .unwrap();

        let initial = inspect_and_fix_mcp_configs(home.path(), true, false);
        assert_eq!(
            initial.len(),
            5,
            "expected all 5 hosts checked: {initial:?}"
        );
        for check in &initial {
            assert_eq!(check.status, "missing_env", "host {}", check.host);
        }

        let fixed = inspect_and_fix_mcp_configs(home.path(), true, true);
        assert_eq!(fixed.len(), 5);
        for check in &fixed {
            assert_eq!(check.status, "fixed", "host {}", check.host);
        }

        let opencode_after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&opencode).unwrap()).unwrap();
        assert_eq!(
            opencode_after["mcp"]["waylode"]["environment"]["WAYLODE_MCP_NO_DEVMAP"],
            "1"
        );
        let codex_after = std::fs::read_to_string(&codex).unwrap();
        assert!(codex_after.contains("[mcp_servers.waylode.env]"));
        assert!(codex_after.contains("WAYLODE_MCP_NO_DEVMAP = \"1\""));

        let recheck = inspect_and_fix_mcp_configs(home.path(), true, false);
        assert_eq!(recheck.len(), 5);
        for check in &recheck {
            assert_eq!(check.status, "ok", "host {}", check.host);
        }
    }
}
