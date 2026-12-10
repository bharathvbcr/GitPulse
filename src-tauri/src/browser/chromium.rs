//! Local Chromium / Chrome / Edge binary detection and `procguard`-managed
//! headless sidecar process lifecycle.
//!
//! # Security & isolation invariants
//!
//! - **No bundled browser**: detects locally installed Chrome, Chromium, Edge,
//!   or Brave binaries (plus optional `WAYLODE_CHROMIUM_PATH` override) and
//!   returns actionable per-OS setup guidance if none is found.
//! - **Loopback-only debugging**: always passes `--remote-debugging-address=127.0.0.1`
//!   and `--remote-debugging-port=0` (ephemeral OS-assigned port).
//! - **Isolated profile**: every session gets a fresh temporary `--user-data-dir`
//!   with owner-only `0700` permissions on Unix, removed on teardown.
//! - **Zero orphaned processes**: spawned strictly through
//!   [`crate::procguard::spawn`] with [`crate::procguard::Ownership::Owned`]
//!   (Unix process group + `killpg`, Windows kill-on-close Job Object).

use crate::procguard::{self, Ownership, Registration};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Environment variable allowing a user or test harness to specify an explicit
/// Chromium / Chrome / Edge executable path.
pub const CHROMIUM_PATH_ENV: &str = "WAYLODE_CHROMIUM_PATH";

/// Maximum time to wait for Chromium to print its loopback DevTools WebSocket URL.
const DEVTOOLS_READY_TIMEOUT: Duration = Duration::from_secs(15);

/// Detected local Chromium-family browser binary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChromiumBinary {
    pub path: PathBuf,
    pub flavor: String,
}

/// Availability and setup guidance reported to the Design Studio UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChromiumStatus {
    pub available: bool,
    pub binary_path: Option<String>,
    pub flavor: Option<String>,
    pub setup_guidance: Option<String>,
}

/// Actionable setup guidance when no local Chromium-family browser is installed.
pub fn setup_guidance_message() -> String {
    #[cfg(target_os = "macos")]
    let os_hint = "Install Google Chrome, Chromium, or Microsoft Edge into /Applications, or set WAYLODE_CHROMIUM_PATH to the browser executable.";
    #[cfg(target_os = "windows")]
    let os_hint = "Install Google Chrome, Microsoft Edge, or Chromium, or set WAYLODE_CHROMIUM_PATH to chrome.exe / msedge.exe.";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let os_hint = "Install google-chrome, chromium, chromium-browser, or microsoft-edge via your package manager, or set WAYLODE_CHROMIUM_PATH to the browser executable.";
    format!(
        "No local Chromium-based browser was found. Waylode Design Studio drives a locally installed browser over loopback CDP and does not bundle Chromium. {os_hint}"
    )
}

/// Returns the current Design Studio Chromium availability status.
pub fn detect_status() -> ChromiumStatus {
    match detect_chromium_binary() {
        Some(bin) => ChromiumStatus {
            available: true,
            binary_path: Some(bin.path.to_string_lossy().into_owned()),
            flavor: Some(bin.flavor),
            setup_guidance: None,
        },
        None => ChromiumStatus {
            available: false,
            binary_path: None,
            flavor: None,
            setup_guidance: Some(setup_guidance_message()),
        },
    }
}

/// Detects a locally installed Chrome, Chromium, Edge, or Brave executable.
pub fn detect_chromium_binary() -> Option<ChromiumBinary> {
    if let Ok(raw) = std::env::var(CHROMIUM_PATH_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if is_executable_file(&path) {
                return Some(ChromiumBinary {
                    flavor: flavor_from_path(&path),
                    path,
                });
            }
        }
    }

    for (candidate, flavor) in candidate_paths() {
        if is_executable_file(&candidate) {
            return Some(ChromiumBinary {
                path: candidate,
                flavor: flavor.to_owned(),
            });
        }
    }

    for (name, flavor) in path_binary_names() {
        if let Some(found) = find_in_path(name) {
            return Some(ChromiumBinary {
                path: found,
                flavor: (*flavor).to_owned(),
            });
        }
    }

    None
}

fn flavor_from_path(path: &Path) -> String {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.contains("edge") || lower.contains("msedge") {
        "Microsoft Edge".into()
    } else if lower.contains("brave") {
        "Brave".into()
    } else if lower.contains("chromium") {
        "Chromium".into()
    } else {
        "Google Chrome".into()
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_in_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn candidate_paths() -> Vec<(PathBuf, &'static str)> {
    #[cfg(target_os = "macos")]
    {
        let mut paths = vec![
            (
                PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
                "Google Chrome",
            ),
            (
                PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
                "Chromium",
            ),
            (
                PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
                "Microsoft Edge",
            ),
            (
                PathBuf::from("/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"),
                "Brave",
            ),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            paths.push((
                home.join("Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
                "Google Chrome",
            ));
            paths.push((
                home.join("Applications/Chromium.app/Contents/MacOS/Chromium"),
                "Chromium",
            ));
        }
        paths
    }
    #[cfg(target_os = "windows")]
    {
        let mut paths = Vec::new();
        for env_key in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
            if let Some(base) = std::env::var_os(env_key) {
                let base = PathBuf::from(base);
                paths.push((
                    base.join(r"Google\Chrome\Application\chrome.exe"),
                    "Google Chrome",
                ));
                paths.push((
                    base.join(r"Microsoft\Edge\Application\msedge.exe"),
                    "Microsoft Edge",
                ));
                paths.push((
                    base.join(r"Chromium\Application\chrome.exe"),
                    "Chromium",
                ));
                paths.push((
                    base.join(r"BraveSoftware\Brave-Browser\Application\brave.exe"),
                    "Brave",
                ));
            }
        }
        paths
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        vec![
            (PathBuf::from("/usr/bin/google-chrome"), "Google Chrome"),
            (
                PathBuf::from("/usr/bin/google-chrome-stable"),
                "Google Chrome",
            ),
            (PathBuf::from("/usr/bin/chromium"), "Chromium"),
            (PathBuf::from("/usr/bin/chromium-browser"), "Chromium"),
            (PathBuf::from("/snap/bin/chromium"), "Chromium"),
            (PathBuf::from("/usr/bin/microsoft-edge"), "Microsoft Edge"),
            (
                PathBuf::from("/usr/bin/microsoft-edge-stable"),
                "Microsoft Edge",
            ),
            (PathBuf::from("/usr/bin/brave-browser"), "Brave"),
        ]
    }
}

fn path_binary_names() -> &'static [(&'static str, &'static str)] {
    #[cfg(target_os = "windows")]
    {
        &[
            ("chrome.exe", "Google Chrome"),
            ("msedge.exe", "Microsoft Edge"),
            ("chromium.exe", "Chromium"),
            ("brave.exe", "Brave"),
        ]
    }
    #[cfg(not(target_os = "windows"))]
    {
        &[
            ("google-chrome", "Google Chrome"),
            ("google-chrome-stable", "Google Chrome"),
            ("chromium", "Chromium"),
            ("chromium-browser", "Chromium"),
            ("microsoft-edge", "Microsoft Edge"),
            ("microsoft-edge-stable", "Microsoft Edge"),
            ("brave-browser", "Brave"),
        ]
    }
}

/// Creates a unique, isolated temporary profile directory for one Chromium sidecar.
fn create_isolated_user_data_dir(session_id: &str) -> Result<PathBuf, String> {
    let mut nonce_bytes = [0u8; 8];
    getrandom::fill(&mut nonce_bytes)
        .map_err(|e| format!("could not generate Chromium profile nonce: {e}"))?;
    let nonce = u64::from_le_bytes(nonce_bytes);
    let safe_id: String = session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    let dir = std::env::temp_dir().join(format!("waylode-cdp-{safe_id}-{nonce:016x}"));
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("could not create temporary Chromium profile directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// Extracts a loopback DevTools WebSocket URL from a Chromium stderr line.
pub(crate) fn parse_devtools_ws_line(line: &str) -> Option<String> {
    let marker = "DevTools listening on ";
    let idx = line.find(marker)?;
    let raw = line[idx + marker.len()..].trim();
    let parsed = url::Url::parse(raw).ok()?;
    if parsed.scheme() != "ws" {
        return None;
    }
    if parsed.host_str() != Some("127.0.0.1") {
        return None;
    }
    if parsed.port().is_none() {
        return None;
    }
    Some(parsed.to_string())
}

/// A running headless Chromium sidecar owned by `procguard`.
pub struct ChromiumProcess {
    child: Child,
    registration: Registration,
    user_data_dir: PathBuf,
    ws_url: String,
    port: u16,
    stopped: bool,
}

impl ChromiumProcess {
    /// Launches a local Chromium sidecar strictly bound to `127.0.0.1` on an
    /// ephemeral port with an isolated temporary user data directory.
    pub fn launch(session_id: &str) -> Result<Self, String> {
        let binary = detect_chromium_binary().ok_or_else(setup_guidance_message)?;
        Self::launch_with_binary(session_id, &binary.path)
    }

    /// Launches a specific Chromium executable path under `procguard`.
    pub fn launch_with_binary(session_id: &str, binary_path: &Path) -> Result<Self, String> {
        let user_data_dir = create_isolated_user_data_dir(session_id)?;
        let mut cmd = Command::new(binary_path);
        // Run from the isolated temp directory (outside any untrusted repo) so
        // `procguard`'s repository-trust command check admits the launch cleanly.
        cmd.current_dir(&user_data_dir)
            .arg("--headless=new")
            .arg("--remote-debugging-address=127.0.0.1")
            .arg("--remote-debugging-port=0")
            .arg(format!("--user-data-dir={}", user_data_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-background-networking")
            .arg("--disable-component-update")
            .arg("--disable-sync")
            .arg("--disable-extensions")
            .arg("--disable-default-apps")
            .arg("--disable-background-timer-throttling")
            .arg("--disable-renderer-backgrounding")
            .arg("--mute-audio")
            .arg("--window-size=1280,800")
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        if std::env::var_os("WAYLODE_CHROMIUM_NO_SANDBOX").is_some() {
            cmd.arg("--no-sandbox");
        }

        let label = format!("chromium-cdp-{session_id}");
        let (mut child, registration) = procguard::spawn(&mut cmd, &label, Ownership::Owned)
            .map_err(|e| {
                let _ = std::fs::remove_dir_all(&user_data_dir);
                format!("failed to spawn local Chromium sidecar: {e}")
            })?;

        let stderr = match child.stderr.take() {
            Some(pipe) => pipe,
            None => {
                let _ = registration.ask_then_stop_and_reap(&mut child);
                let _ = std::fs::remove_dir_all(&user_data_dir);
                return Err("Chromium sidecar stderr pipe was unavailable".into());
            }
        };

        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        std::thread::Builder::new()
            .name(format!("cdp-stderr-{session_id}"))
            .spawn(move || {
                let reader = BufReader::new(stderr);
                let mut sent = false;
                let mut recent = Vec::new();
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    if !sent {
                        if let Some(ws_url) = parse_devtools_ws_line(&line) {
                            let _ = tx.send(Ok(ws_url));
                            sent = true;
                            continue;
                        }
                        if recent.len() < 8 {
                            recent.push(line);
                        }
                    }
                }
                if !sent {
                    let detail = if recent.is_empty() {
                        "Chromium exited before publishing a DevTools WebSocket URL".to_owned()
                    } else {
                        format!(
                            "Chromium exited before publishing a DevTools WebSocket URL: {}",
                            recent.join(" | ")
                        )
                    };
                    let _ = tx.send(Err(detail));
                }
            })
            .map_err(|e| {
                let _ = registration.ask_then_stop_and_reap(&mut child);
                let _ = std::fs::remove_dir_all(&user_data_dir);
                format!("failed to start Chromium stderr reader thread: {e}")
            })?;

        let deadline = Instant::now() + DEVTOOLS_READY_TIMEOUT;
        let ws_url = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let _ = registration.ask_then_stop_and_reap(&mut child);
                let _ = std::fs::remove_dir_all(&user_data_dir);
                return Err(
                    "timed out waiting for local Chromium DevTools endpoint on 127.0.0.1".into(),
                );
            }
            match rx.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(Ok(url)) => break url,
                Ok(Err(err)) => {
                    let _ = registration.ask_then_stop_and_reap(&mut child);
                    let _ = std::fs::remove_dir_all(&user_data_dir);
                    return Err(err);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = registration.ask_then_stop_and_reap(&mut child);
                    let _ = std::fs::remove_dir_all(&user_data_dir);
                    return Err("Chromium stderr closed before DevTools became ready".into());
                }
            }
        };

        let parsed = url::Url::parse(&ws_url)
            .map_err(|e| format!("invalid DevTools WebSocket URL {ws_url:?}: {e}"))?;
        let port = parsed
            .port()
            .ok_or_else(|| format!("DevTools WebSocket URL {ws_url:?} had no port"))?;

        Ok(Self {
            child,
            registration,
            user_data_dir,
            ws_url,
            port,
            stopped: false,
        })
    }

    /// The browser-level DevTools WebSocket URL on `127.0.0.1:<ephemeral_port>`.
    pub fn browser_ws_url(&self) -> &str {
        &self.ws_url
    }

    /// The ephemeral loopback debugging port on `127.0.0.1`.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The OS process ID of the Chromium root process.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The isolated temporary user data directory.
    pub fn user_data_dir(&self) -> &Path {
        &self.user_data_dir
    }

    /// Gracefully stops and reaps the Chromium process group / Job Object via
    /// `procguard` and removes the isolated temporary user data directory.
    pub fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        let _ = self.registration.ask_then_stop_and_reap(&mut self.child);
        let _ = std::fs::remove_dir_all(&self.user_data_dir);
    }
}

impl Drop for ChromiumProcess {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_loopback_devtools_ws_urls() {
        assert_eq!(
            parse_devtools_ws_line(
                "DevTools listening on ws://127.0.0.1:41234/devtools/browser/abc-123"
            ),
            Some("ws://127.0.0.1:41234/devtools/browser/abc-123".into())
        );
        assert_eq!(
            parse_devtools_ws_line(
                "DevTools listening on ws://0.0.0.0:41234/devtools/browser/abc-123"
            ),
            None
        );
        assert_eq!(
            parse_devtools_ws_line(
                "DevTools listening on ws://example.com:9222/devtools/browser/abc-123"
            ),
            None
        );
        assert_eq!(parse_devtools_ws_line("random log output"), None);
    }

    #[test]
    fn setup_guidance_names_env_override_and_no_bundling() {
        let msg = setup_guidance_message();
        assert!(msg.contains("WAYLODE_CHROMIUM_PATH"), "{msg}");
        assert!(msg.contains("does not bundle Chromium"), "{msg}");
    }
}
