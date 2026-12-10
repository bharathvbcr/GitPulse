//! Bounded, read-only Tailscale peer status reader (`tailscale status --json`).
//!
//! Never modifies Tailscale state and never bypasses Tailscale ACLs: peer
//! discovery returns read-only metadata so the user can select a host to
//! onboard through the standard `runner::ssh` zero-TOFU pipeline. If the
//! `tailscale` CLI is absent, not running, or times out, discovery falls back
//! cleanly with `available = false` and an empty peer list.

use super::{apply_no_window, validate_host_alias};
use crate::engine::process::{find_external_tool_with, run_bounded_capped};
use serde::Deserialize;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Maximum time to wait for `tailscale status --json` before falling back.
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum bytes read from `tailscale status --json` stdout (1 MiB).
pub const MAX_STATUS_BYTES: usize = 1024 * 1024;

/// Maximum peers returned from a single status snapshot.
pub const MAX_PEERS: usize = 200;

/// Read-only metadata for one Tailscale peer discovered from `tailscale status --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscalePeer {
    /// Validated SSH destination / runner alias (trimmed MagicDNS name, else IPv4, else hostname).
    pub alias: String,
    /// Short Tailscale hostname (e.g. `mini`).
    pub hostname: String,
    /// Trimmed MagicDNS FQDN without trailing dot, when present.
    pub dns_name: Option<String>,
    /// Assigned Tailscale IPs (IPv4 / IPv6).
    pub tailscale_ips: Vec<String>,
    /// Reported OS string (e.g. `linux`, `macOS`), when present.
    pub os: Option<String>,
    /// Whether Tailscale currently reports the peer online.
    pub online: bool,
}

/// Result of a bounded, read-only `tailscale status --json` read.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TailscaleStatus {
    pub available: bool,
    pub note: Option<String>,
    pub peers: Vec<TailscalePeer>,
}

/// Discovers the local `tailscale` CLI binary across macOS, Linux, and Windows.
pub fn discover_tailscale_binary() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let defaults = default_tailscale_candidates();
    discover_tailscale_binary_with(path_var.as_deref(), home.as_deref(), &defaults)
}

fn default_tailscale_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"),
            PathBuf::from("/opt/homebrew/bin/tailscale"),
            PathBuf::from("/usr/local/bin/tailscale"),
            PathBuf::from("/usr/bin/tailscale"),
        ]
    }
    #[cfg(target_os = "windows")]
    {
        vec![PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe")]
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        vec![
            PathBuf::from("/usr/bin/tailscale"),
            PathBuf::from("/usr/local/bin/tailscale"),
        ]
    }
}

/// Injectable variant of [`discover_tailscale_binary`] for deterministic tests.
pub fn discover_tailscale_binary_with(
    path_var: Option<&OsStr>,
    home: Option<&OsStr>,
    default_candidates: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(found) = find_external_tool_with("tailscale", path_var, home)
        .map(PathBuf::from)
        .filter(|path| path.is_file())
    {
        return Some(found);
    }
    default_candidates
        .iter()
        .find(|candidate| candidate.is_file())
        .cloned()
}

/// Runs `tailscale status --json` with strict timeout and output caps.
/// Never fails the caller: returns `available = false` with an informative note
/// when Tailscale is absent, stopped, or unreachable.
pub fn read_status() -> TailscaleStatus {
    let Some(binary) = discover_tailscale_binary() else {
        return TailscaleStatus {
            available: false,
            note: Some("Tailscale CLI not found; showing SSH config hosts only.".into()),
            peers: Vec::new(),
        };
    };
    read_status_from_binary(&binary)
}

/// Injectable variant of [`read_status`] that executes a specific `tailscale` binary.
pub fn read_status_from_binary(binary: &Path) -> TailscaleStatus {
    if !binary.is_file() {
        return TailscaleStatus {
            available: false,
            note: Some("Tailscale CLI not found; showing SSH config hosts only.".into()),
            peers: Vec::new(),
        };
    }
    let mut cmd = Command::new(binary);
    cmd.args(["status", "--json"]);
    apply_no_window(&mut cmd);

    let out = match run_bounded_capped(cmd, "tailscale", STATUS_TIMEOUT, None, MAX_STATUS_BYTES) {
        Ok(out) => out,
        Err(_) => {
            return TailscaleStatus {
                available: false,
                note: Some(
                    "Tailscale status did not respond in time; showing SSH config hosts only."
                        .into(),
                ),
                peers: Vec::new(),
            };
        }
    };
    if out.incomplete.is_some() {
        return TailscaleStatus {
            available: false,
            note: Some(
                "Tailscale status output exceeded the safety limit; showing SSH config hosts only."
                    .into(),
            ),
            peers: Vec::new(),
        };
    }
    if out.status_code != 0 {
        return TailscaleStatus {
            available: false,
            note: Some("Tailscale is not running; showing SSH config hosts only.".into()),
            peers: Vec::new(),
        };
    }
    parse_status_json(&out.stdout)
}

#[derive(Debug, Deserialize)]
struct RawTailscaleStatus {
    #[serde(rename = "BackendState")]
    backend_state: Option<String>,
    #[serde(rename = "Peer")]
    peer: Option<HashMap<String, RawTailscalePeer>>,
}

#[derive(Debug, Deserialize)]
struct RawTailscalePeer {
    #[serde(rename = "HostName")]
    host_name: Option<String>,
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "TailscaleIPs")]
    tailscale_ips: Option<Vec<String>>,
    #[serde(rename = "OS")]
    os: Option<String>,
    #[serde(rename = "Online")]
    online: Option<bool>,
}

/// Parses `tailscale status --json` output into validated, deterministically sorted peers.
pub fn parse_status_json(bytes: &[u8]) -> TailscaleStatus {
    let parsed: RawTailscaleStatus = match serde_json::from_slice(bytes) {
        Ok(parsed) => parsed,
        Err(_) => {
            return TailscaleStatus {
                available: false,
                note: Some(
                    "Tailscale status returned unreadable output; showing SSH config hosts only."
                        .into(),
                ),
                peers: Vec::new(),
            };
        }
    };

    if let Some(state) = parsed.backend_state.as_deref() {
        if !state.eq_ignore_ascii_case("running") {
            return TailscaleStatus {
                available: false,
                note: Some(format!(
                    "Tailscale is {state}; showing SSH config hosts only."
                )),
                peers: Vec::new(),
            };
        }
    }

    let mut peers: Vec<TailscalePeer> = parsed
        .peer
        .unwrap_or_default()
        .into_values()
        .filter_map(raw_peer_to_peer)
        .collect();

    // Online peers first, then deterministic alphabetical order by hostname and alias.
    peers.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| {
                a.hostname
                    .to_ascii_lowercase()
                    .cmp(&b.hostname.to_ascii_lowercase())
            })
            .then_with(|| a.alias.cmp(&b.alias))
    });
    peers.dedup_by(|a, b| a.alias == b.alias);
    if peers.len() > MAX_PEERS {
        peers.truncate(MAX_PEERS);
    }

    TailscaleStatus {
        available: true,
        note: None,
        peers,
    }
}

fn clean_dns_name(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty())
}

fn raw_peer_to_peer(raw: RawTailscalePeer) -> Option<TailscalePeer> {
    let dns_name = clean_dns_name(raw.dns_name);
    let tailscale_ips: Vec<String> = raw
        .tailscale_ips
        .unwrap_or_default()
        .into_iter()
        .map(|ip| ip.trim().to_string())
        .filter(|ip| !ip.is_empty() && ip.len() <= 64)
        .collect();
    let hostname = raw
        .host_name
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .or_else(|| {
            dns_name
                .as_deref()
                .and_then(|d| d.split('.').next())
                .map(str::to_string)
        })
        .or_else(|| tailscale_ips.first().cloned())?;

    // Choose a runner-safe SSH alias: MagicDNS name if valid, else IPv4, else hostname.
    let alias = dns_name
        .as_deref()
        .filter(|d| validate_host_alias(d).is_ok())
        .map(str::to_string)
        .or_else(|| {
            tailscale_ips
                .iter()
                .find(|ip| !ip.contains(':') && validate_host_alias(ip).is_ok())
                .cloned()
        })
        .or_else(|| {
            validate_host_alias(&hostname)
                .ok()
                .map(|()| hostname.clone())
        })?;

    let os = raw
        .os
        .map(|o| o.trim().to_string())
        .filter(|o| !o.is_empty() && o.len() <= 32);

    Some(TailscalePeer {
        alias,
        hostname,
        dns_name,
        tailscale_ips,
        os,
        online: raw.online.unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_peers_trims_dns_dot_and_sorts_online_first() {
        let json = br#"{
            "BackendState": "Running",
            "Peer": {
                "nodekey:b": {
                    "HostName": "offline-box",
                    "DNSName": "offline-box.tail123.ts.net.",
                    "TailscaleIPs": ["100.64.0.10"],
                    "OS": "linux",
                    "Online": false
                },
                "nodekey:a": {
                    "HostName": "mini",
                    "DNSName": "mini.tail123.ts.net.",
                    "TailscaleIPs": ["100.64.0.2", "fd7a:115c::2"],
                    "OS": "macOS",
                    "Online": true
                },
                "nodekey:c": {
                    "HostName": "build-gpu",
                    "DNSName": "build-gpu.tail123.ts.net.",
                    "TailscaleIPs": ["100.64.0.5"],
                    "OS": "linux",
                    "Online": true
                }
            }
        }"#;

        let status = parse_status_json(json);
        assert!(status.available);
        assert!(status.note.is_none());
        assert_eq!(status.peers.len(), 3);
        assert_eq!(status.peers[0].hostname, "build-gpu");
        assert_eq!(status.peers[0].alias, "build-gpu.tail123.ts.net");
        assert!(status.peers[0].online);
        assert_eq!(status.peers[1].hostname, "mini");
        assert_eq!(status.peers[1].alias, "mini.tail123.ts.net");
        assert_eq!(status.peers[2].hostname, "offline-box");
        assert!(!status.peers[2].online);
    }

    #[test]
    fn non_running_backend_state_falls_back_cleanly() {
        let json = br#"{"BackendState": "Stopped", "Peer": {}}"#;
        let status = parse_status_json(json);
        assert!(!status.available);
        assert!(status.peers.is_empty());
        assert!(status.note.as_deref().unwrap().contains("Stopped"));
    }

    #[test]
    fn invalid_json_or_missing_binary_falls_back_cleanly() {
        let bad = parse_status_json(b"not-json");
        assert!(!bad.available);
        assert!(bad.peers.is_empty());

        let missing = read_status_from_binary(Path::new("/nonexistent/tailscale-bin"));
        assert!(!missing.available);
        assert!(missing.peers.is_empty());
    }

    #[test]
    fn skips_invalid_peer_names_and_falls_back_to_ipv4_when_dns_is_overlong() {
        let long_dns = format!("{}.tailnet.ts.net.", "a".repeat(70));
        let json = serde_json::json!({
            "BackendState": "Running",
            "Peer": {
                "nodekey:evil": {
                    "HostName": "-oProxyCommand=evil",
                    "DNSName": "-evil.ts.net.",
                    "TailscaleIPs": [],
                    "Online": true
                },
                "nodekey:long": {
                    "HostName": "long-host",
                    "DNSName": long_dns,
                    "TailscaleIPs": ["100.64.0.99"],
                    "Online": true
                }
            }
        });
        let status = parse_status_json(json.to_string().as_bytes());
        assert!(status.available);
        assert_eq!(status.peers.len(), 1);
        assert_eq!(status.peers[0].alias, "100.64.0.99");
        assert_eq!(status.peers[0].hostname, "long-host");
    }
}
