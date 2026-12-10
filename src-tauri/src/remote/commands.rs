//! Minimal Tauri IPC commands for the Desktop Settings -> Agents remote-control
//! status card (`cmd_remote_status`, `cmd_remote_toggle_daemon`).
//!
//! All provisioning, QR pairing, revocation, and PTY consent management live in
//! `wayloded relay <init|pair|revoke|grant-pty>` CLI subcommands. Desktop only
//! reads status and starts/stops `wayloded --relay`.

use crate::ipc_error::CommandError;
use crate::remote::cli::load_paired_devices;
use crate::remote::config::{
    probe_keychain_status, relay_running, KeychainStatus, RemoteControlConfig,
    DEFAULT_CLOUD_RELAY_URL,
};
use crate::remote::control_socket::{
    send_control_request, RelayControlRequest, RelayControlResponse,
};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Compact remote-control status payload returned to Desktop Settings -> Agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteStatusDto {
    pub tier: String,
    pub remote_control_enabled: bool,
    pub relay_url: String,
    pub host_device_id: Option<String>,
    pub daemon_running: bool,
    pub daemon_pid: Option<u32>,
    pub tunnel_connected: bool,
    pub active_mobile_sessions: usize,
    pub paired_devices_count: usize,
    pub revocation_version: u64,
    pub revocation_stale: bool,
    pub active_pty_leases: usize,
    pub pty_input_entitled: bool,
    pub keychain_status: KeychainStatus,
    pub last_error: Option<String>,
    pub can_toggle: bool,
}

/// Computes the compact remote-control status for `config_dir` without blocking.
pub fn remote_status_for_dir(config_dir: &Path) -> Result<RemoteStatusDto, String> {
    let cfg = RemoteControlConfig::load_from_dir(config_dir)?;
    let lock_dir = config_dir.join("wayloded");
    let lock_owner = relay_running(&lock_dir).ok().flatten();
    let persisted_paired_count = load_paired_devices(config_dir)
        .map(|v| v.len())
        .unwrap_or(0);
    let relay_url = cfg
        .relay_url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CLOUD_RELAY_URL.to_string());

    if let Ok(RelayControlResponse::Status(live)) =
        send_control_request(config_dir, &RelayControlRequest::Status)
    {
        return Ok(RemoteStatusDto {
            tier: live.tier,
            remote_control_enabled: cfg.remote_control_enabled,
            relay_url: live.relay_url,
            host_device_id: Some(live.host_device_id),
            daemon_running: true,
            daemon_pid: Some(live.daemon_pid),
            tunnel_connected: live.tunnel_connected,
            active_mobile_sessions: live.active_mobile_sessions,
            paired_devices_count: live.paired_devices_count.max(persisted_paired_count),
            revocation_version: live.revocation_version,
            revocation_stale: live.revocation_stale,
            active_pty_leases: live.active_pty_leases,
            pty_input_entitled: live.pty_input_entitled,
            keychain_status: live.keychain_status,
            last_error: live.last_error,
            can_toggle: true,
        });
    }

    let keychain_status = probe_keychain_status(&cfg.keychain_access_group);
    let daemon_running = lock_owner.is_some();
    let daemon_pid = lock_owner.and_then(|o| o.pid);
    let can_toggle = daemon_running || cfg.tier.allows_remote_control();

    Ok(RemoteStatusDto {
        tier: cfg.tier.as_str().to_string(),
        remote_control_enabled: cfg.remote_control_enabled,
        relay_url,
        host_device_id: cfg.host_device_id,
        daemon_running,
        daemon_pid,
        tunnel_connected: false,
        active_mobile_sessions: 0,
        paired_devices_count: persisted_paired_count,
        revocation_version: 0,
        revocation_stale: true,
        active_pty_leases: 0,
        pty_input_entitled: cfg.pty_input_entitled,
        keychain_status,
        last_error: None,
        can_toggle,
    })
}

fn resolve_wayloded_binary() -> Result<PathBuf, String> {
    let exe_name = if cfg!(windows) {
        "wayloded.exe"
    } else {
        "wayloded"
    };
    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent() {
            let sibling = dir.join(exe_name);
            if sibling.is_file() {
                return Ok(sibling);
            }
        }
    }
    crate::engine::process::find_external_tool("wayloded")
        .map(PathBuf::from)
        .ok_or_else(|| {
            "wayloded binary not found beside Waylode or on PATH; install or build wayloded first"
                .to_string()
        })
}

/// Starts or stops `wayloded --relay` for `config_dir` and persists `remote_control_enabled`.
pub fn toggle_relay_daemon_for_dir(
    config_dir: &Path,
    enable: bool,
) -> Result<RemoteStatusDto, String> {
    let mut cfg = RemoteControlConfig::load_from_dir(config_dir)?;
    let lock_dir = config_dir.join("wayloded");

    if !enable {
        if send_control_request(config_dir, &RelayControlRequest::Shutdown).is_err() {
            if let Ok(Some(owner)) = relay_running(&lock_dir) {
                if let Some(pid) = owner.pid {
                    let _ = crate::procguard::terminate_process(pid, "wayloded --relay");
                }
            }
        }
        cfg.remote_control_enabled = false;
        cfg.save_to_dir(config_dir)?;
        return remote_status_for_dir(config_dir);
    }

    if !cfg.tier.allows_remote_control() {
        return Err(
            "Remote control requires Pro, Team, or Enterprise tier. Run `wayloded relay init --tier pro` first."
                .into(),
        );
    }

    cfg.remote_control_enabled = true;
    cfg.save_to_dir(config_dir)?;

    let already_running = relay_running(&lock_dir).ok().flatten().is_some();
    if !already_running {
        let bin = resolve_wayloded_binary()?;
        let args = vec![
            OsString::from("--relay"),
            OsString::from("--config-dir"),
            config_dir.as_os_str().to_os_string(),
        ];
        crate::procguard::spawn_detached(&bin, &args)
            .map_err(|e| format!("failed to start wayloded --relay: {e}"))?;
    }

    remote_status_for_dir(config_dir)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_status() -> Result<RemoteStatusDto, CommandError> {
    let config_dir = crate::storage::paths::app_config_dir()
        .ok_or_else(|| CommandError::from("application config directory unavailable"))?;
    remote_status_for_dir(&config_dir).map_err(CommandError::from)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_toggle_daemon(enable: bool) -> Result<RemoteStatusDto, CommandError> {
    let config_dir = crate::storage::paths::app_config_dir()
        .ok_or_else(|| CommandError::from("application config directory unavailable"))?;
    toggle_relay_daemon_for_dir(&config_dir, enable).map_err(CommandError::from)
}
