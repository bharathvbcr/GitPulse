//! Read-only Tailscale peer discovery adapter.
//!
//! Runs `tailscale status --json` directly from fixed system paths (never
//! through a shell, never trusting untrusted `PATH` entries) with bounded
//! wall-clock timeout and stdout size caps. Every discovered hostname is
//! validated with [`super::valid_ssh_destination`] before being returned.
//!
//! Tailscale ACLs are never bypassed: this adapter only reads local peer
//! metadata, and actual SSH sessions always connect through `runner::ssh`
//! under Tailscale's own ACL policy and Waylode's strict zero-TOFU host-key
//! verification.

use super::{apply_no_window, valid_ssh_destination};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Maximum wall-clock duration allowed for `tailscale status --json`.
pub const TAILSCALE_STATUS_TIMEOUT: Duration = Duration::from_secs(3);

/// Maximum stdout bytes read from `tailscale status --json` (2 MiB).
pub const MAX_TAILSCALE_OUTPUT_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum peers returned from a single Tailscale discovery pass.
pub const MAX_TAILSCALE_PEERS: usize = 200;

/// Fixed system paths checked for the `tailscale` CLI on macOS.
#[cfg(target_os = "macos")]
const FIXED_TAILSCALE_PATHS: &[&str] = &[
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    "/usr/local/bin/tailscale",
    "/opt/homebrew/bin/tailscale",
];

/// Fixed system paths checked for the `tailscale` CLI on Linux and other Unixes.
#[cfg(all(unix, not(target_os = "macos")))]
const FIXED_TAILSCALE_PATHS: &[&str] = &[
    "/usr/bin/tailscale",
    "/usr/local/bin/tailscale",
    "/snap/bin/tailscale",
];

/// Fixed system paths checked for the `tailscale` CLI on Windows.
#[cfg(windows)]
const FIXED_TAILSCALE_PATHS: &[&str] = &[r"C:\Program Files\Tailscale\tailscale.exe"];

/// A single peer discovered via `tailscale status --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscalePeer {
    /// Preferred SSH destination: MagicDNS name (trailing `.` stripped) if
    /// valid, otherwise the first valid Tailscale IP. Guaranteed to pass
    /// [`valid_ssh_destination`].
    pub host: String,
    /// MagicDNS name without trailing `.`, if present and valid.
    pub dns_name: Option<String>,
    /// Validated Tailscale IP addresses reported for the peer.
    pub tailscale_ips: Vec<String>,
    /// Short hostname from the peer record (for display labels).
    pub host_name: String,
    /// Peer OS reported by Tailscale (e.g. `"linux"`, `"macOS"`), if present.
    pub os: Option<String>,
    /// Whether the peer is currently online.
    pub online: bool,
    /// Whether the peer advertises Tailscale SSH capability (`sshHostKeys` or
    /// SSH capability entry).
    pub ssh_capable: bool,
}

/// Outcome of a read-only Tailscale peer discovery pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleDiscovery {
    /// True when the `tailscale` CLI ran and reported a running tailnet.
    pub available: bool,
    /// Validated peer candidates (online first, then sorted by `host`).
    pub peers: Vec<TailscalePeer>,
    /// Non-blocking status note when Tailscale is missing, stopped, timed out,
    /// or returned an error.
    pub status_note: Option<String>,
}

/// Discovers reachable Tailscale peers using the platform's fixed system
/// `tailscale` paths and [`TAILSCALE_STATUS_TIMEOUT`].
pub fn discover_tailscale_peers() -> TailscaleDiscovery {
    let candidates: Vec<PathBuf> = FIXED_TAILSCALE_PATHS.iter().map(PathBuf::from).collect();
    discover_tailscale_peers_with(&candidates, TAILSCALE_STATUS_TIMEOUT)
}

/// Injectable variant of [`discover_tailscale_peers`] for deterministic tests.
pub fn discover_tailscale_peers_with(
    candidates: &[PathBuf],
    timeout: Duration,
) -> TailscaleDiscovery {
    let Some(binary) = find_tailscale_binary(candidates) else {
        return TailscaleDiscovery {
            available: false,
            peers: Vec::new(),
            status_note: Some("Tailscale CLI not found in standard system paths.".to_string()),
        };
    };

    let raw = match run_tailscale_status(&binary, timeout) {
        Ok(text) => text,
        Err(note) => {
            return TailscaleDiscovery {
                available: false,
                peers: Vec::new(),
                status_note: Some(note),
            };
        }
    };

    match parse_status_json(&raw) {
        Ok(discovery) => discovery,
        Err(note) => TailscaleDiscovery {
            available: false,
            peers: Vec::new(),
            status_note: Some(note),
        },
    }
}

fn find_tailscale_binary(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.is_file()).cloned()
}

/// Executes `<binary> status --json` directly (no shell) with bounded timeout
/// and bounded stdout size.
fn run_tailscale_status(binary: &Path, timeout: Duration) -> Result<String, String> {
    let mut cmd = Command::new(binary);
    cmd.args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("Could not run tailscale status ({}).", err.kind()))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Tailscale status produced no stdout handle.".to_string())?;
    let mut stderr = child.stderr.take();

    // Drain stdout on a worker thread with a strict byte cap so the child
    // never blocks on a full pipe while we enforce the wall-clock deadline.
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let res = stdout
            .by_ref()
            .take(MAX_TAILSCALE_OUTPUT_BYTES + 1)
            .read_to_end(&mut buf);
        res.map(|_| buf)
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(exit)) => break exit,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("Timed out waiting for tailscale status.".to_string());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "Failed waiting for tailscale status ({}).",
                    err.kind()
                ));
            }
        }
    };

    let buf = match reader.join() {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err)) => return Err(format!("Failed reading tailscale status ({}).", err.kind())),
        Err(_) => return Err("Failed reading tailscale status output.".to_string()),
    };

    if (buf.len() as u64) > MAX_TAILSCALE_OUTPUT_BYTES {
        return Err("Tailscale status output exceeded the 2 MiB safety limit.".to_string());
    }

    if !status.success() {
        let mut err_buf = Vec::new();
        if let Some(ref mut se) = stderr {
            let _ = se.take(512).read_to_end(&mut err_buf);
        }
        let detail = String::from_utf8_lossy(&err_buf)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if detail.is_empty() {
            return Err("Tailscale is stopped or not logged in.".to_string());
        }
        return Err(format!("Tailscale is unavailable: {detail}"));
    }

    String::from_utf8(buf).map_err(|_| "Tailscale status output was not valid UTF-8.".to_string())
}

#[derive(Debug, Deserialize)]
struct RawTailscaleStatus {
    #[serde(rename = "BackendState", default)]
    backend_state: Option<String>,
    #[serde(rename = "Peer", default)]
    peer: Option<BTreeMap<String, RawTailscalePeer>>,
}

#[derive(Debug, Deserialize)]
struct RawTailscalePeer {
    #[serde(rename = "HostName", default)]
    host_name: String,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "OS", default)]
    os: Option<String>,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Vec<String>,
    #[serde(rename = "Online", default)]
    online: bool,
    #[serde(rename = "sshHostKeys", default)]
    ssh_host_keys: Vec<String>,
    #[serde(rename = "Capabilities", default)]
    capabilities: Vec<String>,
}

/// Parses `tailscale status --json` output into a validated [`TailscaleDiscovery`].
pub fn parse_status_json(raw: &str) -> Result<TailscaleDiscovery, String> {
    let parsed: RawTailscaleStatus = serde_json::from_str(raw)
        .map_err(|_| "Could not parse tailscale status JSON.".to_string())?;

    if let Some(state) = parsed.backend_state.as_deref() {
        if !state.is_empty() && !state.eq_ignore_ascii_case("Running") {
            return Ok(TailscaleDiscovery {
                available: false,
                peers: Vec::new(),
                status_note: Some(format!("Tailscale is not running (state: {state}).")),
            });
        }
    }

    let mut peers: Vec<TailscalePeer> = Vec::new();
    for raw_peer in parsed.peer.unwrap_or_default().into_values() {
        let dns_name = raw_peer.dns_name.trim().trim_end_matches('.').to_string();
        let valid_dns = if !dns_name.is_empty() && valid_ssh_destination(&dns_name) {
            Some(dns_name)
        } else {
            None
        };

        let tailscale_ips: Vec<String> = raw_peer
            .tailscale_ips
            .into_iter()
            .map(|ip| ip.trim().to_string())
            .filter(|ip| !ip.is_empty() && ip.len() <= 64 && !ip.chars().any(char::is_control))
            .collect();

        let preferred_host = valid_dns.clone().or_else(|| {
            tailscale_ips
                .iter()
                .find(|ip| valid_ssh_destination(ip))
                .cloned()
        });

        let Some(host) = preferred_host else {
            continue;
        };

        let host_name = {
            let trimmed = raw_peer.host_name.trim();
            if !trimmed.is_empty() && trimmed.len() <= 80 && !trimmed.chars().any(char::is_control)
            {
                trimmed.to_string()
            } else {
                host.split('.').next().unwrap_or(&host).to_string()
            }
        };

        let os = raw_peer
            .os
            .map(|o| o.trim().to_string())
            .filter(|o| !o.is_empty() && o.len() <= 32 && !o.chars().any(char::is_control));

        let ssh_capable = !raw_peer.ssh_host_keys.is_empty()
            || raw_peer
                .capabilities
                .iter()
                .any(|c| c.to_ascii_lowercase().contains("ssh"));

        peers.push(TailscalePeer {
            host,
            dns_name: valid_dns,
            tailscale_ips,
            host_name,
            os,
            online: raw_peer.online,
            ssh_capable,
        });
    }

    // Online peers first, then deterministic alphabetical order by destination.
    peers.sort_by(|a, b| b.online.cmp(&a.online).then_with(|| a.host.cmp(&b.host)));
    peers.truncate(MAX_TAILSCALE_PEERS);

    Ok(TailscaleDiscovery {
        available: true,
        peers,
        status_note: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_running_tailscale_status_and_sorts_online_first() {
        let json = r#"{
            "BackendState": "Running",
            "Peer": {
                "node-b": {
                    "HostName": "office-box",
                    "DNSName": "office-box.tail1234.ts.net.",
                    "OS": "linux",
                    "TailscaleIPs": ["100.64.0.2", "fd7a:115c:a1e0::2"],
                    "Online": false,
                    "sshHostKeys": []
                },
                "node-a": {
                    "HostName": "mac-mini",
                    "DNSName": "mac-mini.tail1234.ts.net.",
                    "OS": "macOS",
                    "TailscaleIPs": ["100.64.0.1"],
                    "Online": true,
                    "sshHostKeys": ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMock"]
                },
                "node-ip-only": {
                    "HostName": "nas",
                    "DNSName": "",
                    "TailscaleIPs": ["100.64.0.9"],
                    "Online": true
                },
                "node-invalid": {
                    "HostName": "evil",
                    "DNSName": "-oProxyCommand=bad",
                    "TailscaleIPs": ["bad host;id"],
                    "Online": true
                }
            }
        }"#;

        let result = parse_status_json(json).expect("valid json");
        assert!(result.available);
        assert_eq!(result.status_note, None);
        assert_eq!(result.peers.len(), 3);

        // Online peers sorted by host come first
        assert_eq!(result.peers[0].host, "100.64.0.9");
        assert_eq!(result.peers[0].host_name, "nas");
        assert_eq!(result.peers[0].dns_name, None);
        assert!(result.peers[0].online);
        assert!(!result.peers[0].ssh_capable);

        assert_eq!(result.peers[1].host, "mac-mini.tail1234.ts.net");
        assert_eq!(
            result.peers[1].dns_name.as_deref(),
            Some("mac-mini.tail1234.ts.net")
        );
        assert_eq!(result.peers[1].os.as_deref(), Some("macOS"));
        assert!(result.peers[1].online);
        assert!(result.peers[1].ssh_capable);

        // Offline peer last
        assert_eq!(result.peers[2].host, "office-box.tail1234.ts.net");
        assert!(!result.peers[2].online);
        assert!(!result.peers[2].ssh_capable);
    }

    #[test]
    fn stopped_tailscale_returns_unavailable_with_status_note() {
        let json = r#"{"BackendState": "Stopped", "Peer": {}}"#;
        let result = parse_status_json(json).expect("valid json");
        assert!(!result.available);
        assert!(result.peers.is_empty());
        assert!(result
            .status_note
            .as_deref()
            .unwrap_or("")
            .contains("Stopped"));
    }

    #[test]
    fn missing_binary_degrades_gracefully() {
        let result = discover_tailscale_peers_with(
            &[PathBuf::from("/nonexistent/waylode-test-tailscale")],
            Duration::from_millis(200),
        );
        assert!(!result.available);
        assert!(result.peers.is_empty());
        assert!(result.status_note.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills_hung_tailscale_and_degrades_gracefully() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("tailscale");
        std::fs::write(&script, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let result = discover_tailscale_peers_with(&[script], Duration::from_millis(120));
        assert!(!result.available);
        assert!(result.peers.is_empty());
        assert!(result
            .status_note
            .as_deref()
            .unwrap_or("")
            .contains("Timed out"));
    }

    #[cfg(unix)]
    #[test]
    fn executes_fake_tailscale_binary_without_shell() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("tailscale");
        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"BackendState\":\"Running\",\"Peer\":{\"k\":{\"HostName\":\"mini\",\"DNSName\":\"mini.ts.net.\",\"TailscaleIPs\":[\"100.64.0.5\"],\"Online\":true,\"sshHostKeys\":[\"ssh-ed25519 AAAA\"]}}}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let result = discover_tailscale_peers_with(&[script], Duration::from_secs(2));
        assert!(result.available);
        assert_eq!(result.peers.len(), 1);
        assert_eq!(result.peers[0].host, "mini.ts.net");
        assert!(result.peers[0].ssh_capable);
    }
}
