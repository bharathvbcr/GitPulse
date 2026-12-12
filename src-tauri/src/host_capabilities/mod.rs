//! Unified cross-platform host capability service.
//!
//! Centralizes OS-specific onboarding and runtime probes behind a single
//! compile-time checked [`HostCapabilities`] trait implemented for macOS,
//! Windows, and Linux with zero `cfg(not(unix))` or `cfg(not(target_os = "macos"))`
//! stub fallbacks.

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(unix)]
pub(crate) mod unix_common;
#[cfg(target_os = "windows")]
pub mod windows;

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// Wire schema version for the declarative host capability checklist.
pub const HOST_CAPABILITIES_SCHEMA_VERSION: u32 = 1;

/// Strict upper bound for all OS probes (`security`, `secret-tool`, D-Bus,
/// and Win32 broadcast calls) so onboarding never blocks startup.
#[allow(dead_code)]
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum secret payload accepted from OS credential stores.
pub(crate) const MAX_SECRET_BYTES: usize = 8192;

/// Declarative status for a single row in the Step 7 Host Capabilities checklist.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStatus {
    Ready,
    ActionNeeded,
    Optional,
}

/// One platform-applicable capability row rendered in onboarding Step 7.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCapabilityCheck {
    pub id: String,
    pub title: String,
    pub status: CapabilityStatus,
    pub summary: String,
    pub code_snippet: Option<String>,
    pub action_id: Option<String>,
    pub action_label: Option<String>,
    pub detail: Option<String>,
}

/// Inspection state for an agent CLI binary target (`waylode-mcp`, `waylode-hook`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliBinaryState {
    Done,
    Todo,
    Blocked,
}

/// Result of inspecting an agent CLI binary destination before installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliBinaryInspection {
    pub state: CliBinaryState,
    pub detail: String,
    pub commands: Vec<String>,
}

/// Outcome of an opt-in user `PATH` registration request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRegistrationOutcome {
    pub added: bool,
    pub already_present: bool,
    pub detail: String,
}

/// Live native notification probe forwarded from the desktop shell when available.
#[derive(Clone, Copy, Debug)]
pub struct NativeNotificationProbe<'a> {
    pub available: bool,
    pub authorization: &'a str,
    pub error: Option<&'a str>,
}

/// Live macOS app-bundle signing/location probe forwarded from `desktop::permissions`.
#[derive(Clone, Copy, Debug)]
pub struct BundleTrustProbe<'a> {
    pub is_bundled: bool,
    pub in_applications: bool,
    pub translocated: bool,
    pub signing_kind_label: &'a str,
    pub signing_detail: &'a str,
    pub is_weak_signing: bool,
}

/// Unified platform contract implemented for macOS, Windows, and Linux.
pub trait HostCapabilities: Send + Sync {
    /// Target OS identifier (`"macos"`, `"windows"`, `"linux"`).
    fn os_id(&self) -> &'static str;

    /// Human-readable OS display label (`"macOS"`, `"Windows"`, `"Linux"`).
    fn os_label(&self) -> &'static str;

    /// Fail-closed ownership & write-privacy check for inert repository admission.
    fn verify_private_ownership(&self, path: &Path, what: &str) -> Result<(), String>;

    /// Directory where Waylode links or installs its agent CLI binaries.
    fn cli_bin_dir(&self, home: &Path) -> PathBuf;

    /// Display string for the CLI bin directory shown in onboarding guidance.
    fn cli_bin_display_dir(&self) -> &'static str;

    /// Inspects whether `dest` is already installed/linked to `source`, needs
    /// installation/upgrade, or is blocked by an unmanaged file/symlink.
    fn inspect_cli_binary(&self, dest: &Path, source: &Path) -> CliBinaryInspection;

    /// Installs or atomically upgrades `dest` from `source`.
    fn install_cli_binary(&self, dest: &Path, source: &Path) -> Result<(), String>;

    /// Whether `bin_dir` is currently present on the user's `PATH`.
    fn is_cli_bin_on_user_path(&self, bin_dir: &Path) -> bool;

    /// Opt-in registration of `bin_dir` onto the user's `PATH` (Windows
    /// `HKCU\Environment`; non-destructive on Unix).
    fn register_cli_bin_on_user_path(&self, bin_dir: &Path)
        -> Result<PathRegistrationOutcome, String>;

    /// Reverses [`Self::register_cli_bin_on_user_path`] without admin privileges.
    fn unregister_cli_bin_from_user_path(&self, bin_dir: &Path) -> Result<bool, String>;

    /// Non-interactive credential lookup from the OS secret store.
    fn read_secret(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, String>;

    /// Opens an allowlisted OS Settings pane (Notifications, Privacy, Login Items, etc.).
    fn open_system_settings(&self, pane: &str) -> Result<(), String>;

    /// Collects only the platform-applicable capability checks for Step 7.
    fn collect_capability_checks(
        &self,
        home: Option<&Path>,
        native_notif: Option<NativeNotificationProbe<'_>>,
        bundle: Option<BundleTrustProbe<'_>>,
    ) -> Vec<HostCapabilityCheck>;
}

/// Returns the active platform's [`HostCapabilities`] implementation.
pub fn current() -> &'static dyn HostCapabilities {
    #[cfg(target_os = "macos")]
    {
        &macos::MacOsCapabilities
    }
    #[cfg(target_os = "windows")]
    {
        &windows::WindowsCapabilities
    }
    #[cfg(target_os = "linux")]
    {
        &linux::LinuxCapabilities
    }
}

/// Resolves the current user's home directory from environment variables.
pub(crate) fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

/// Validates that a keychain/secret field is non-empty, bounded, and free of control chars.
pub(crate) fn validate_secret_field(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 256 || value.chars().any(|c| c.is_control() || c == '\0') {
        return Err("Invalid keychain field".to_string());
    }
    Ok(())
}

/// SHA-256 hex digest of a file's contents (used for managed binary verification).
#[cfg(any(target_os = "windows", test))]
pub(crate) fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Manifest stored beside managed Windows CLI binaries so Waylode can distinguish
/// its own previous installations (upgradable atomically) from user-placed files.
#[cfg(any(target_os = "windows", test))]
pub(crate) const MANAGED_MANIFEST_NAME: &str = ".waylode-managed.json";

#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ManagedBinaryManifest {
    /// Map of lowercased binary filename -> SHA-256 hex digest last installed by Waylode.
    pub binaries: std::collections::BTreeMap<String, String>,
}

#[cfg(any(target_os = "windows", test))]
impl ManagedBinaryManifest {
    pub(crate) fn path_in(bin_dir: &Path) -> PathBuf {
        bin_dir.join(MANAGED_MANIFEST_NAME)
    }

    pub(crate) fn load(bin_dir: &Path) -> Self {
        let path = Self::path_in(bin_dir);
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    pub(crate) fn save(&self, bin_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(bin_dir)
            .map_err(|e| format!("could not create {}: {e}", bin_dir.display()))?;
        let path = Self::path_in(bin_dir);
        let tmp = bin_dir.join(format!(
            ".waylode-managed.{}.tmp",
            std::process::id()
        ));
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("could not serialize managed binary manifest: {e}"))?;
        std::fs::write(&tmp, json)
            .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
        if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("could not commit {}: {e}", path.display()));
        }
        Ok(())
    }

    pub(crate) fn is_managed(&self, file_name: &str, current_hash: &str) -> bool {
        self.binaries
            .get(&file_name.to_ascii_lowercase())
            .is_some_and(|recorded| recorded.eq_ignore_ascii_case(current_hash))
    }

    pub(crate) fn record(&mut self, file_name: &str, hash: String) {
        self.binaries.insert(file_name.to_ascii_lowercase(), hash);
    }
}

/// Pure semicolon-delimited Windows `PATH` helpers (tested on all platforms).
#[cfg(any(target_os = "windows", test))]
pub(crate) mod windows_path_ops {
    fn normalize_win_entry(entry: &str) -> String {
        entry
            .trim()
            .trim_matches('"')
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase()
    }

    /// Returns `true` when `dir` is already present in semicolon-separated `path_value`.
    pub(crate) fn contains_entry(path_value: &str, dir: &str) -> bool {
        let needle = normalize_win_entry(dir);
        if needle.is_empty() {
            return false;
        }
        path_value
            .split(';')
            .any(|segment| normalize_win_entry(segment) == needle)
    }

    /// Appends `dir` to `path_value` if not already present. Returns `(new_value, added)`.
    pub(crate) fn add_entry(path_value: &str, dir: &str) -> (String, bool) {
        let cleaned = dir.trim().trim_matches('"');
        if cleaned.is_empty() || contains_entry(path_value, cleaned) {
            return (path_value.to_string(), false);
        }
        let trimmed = path_value.trim_end_matches(';');
        let updated = if trimmed.is_empty() {
            cleaned.to_string()
        } else {
            format!("{trimmed};{cleaned}")
        };
        (updated, true)
    }

    /// Removes all matching occurrences of `dir` from `path_value`. Returns `(new_value, removed)`.
    pub(crate) fn remove_entry(path_value: &str, dir: &str) -> (String, bool) {
        let needle = normalize_win_entry(dir);
        if needle.is_empty() {
            return (path_value.to_string(), false);
        }
        let mut kept = Vec::new();
        let mut removed = false;
        for segment in path_value.split(';') {
            let trimmed = segment.trim();
            if trimmed.is_empty() {
                continue;
            }
            if normalize_win_entry(trimmed) == needle {
                removed = true;
            } else {
                kept.push(trimmed);
            }
        }
        (kept.join(";"), removed)
    }
}

/// Maps a Windows Settings pane key to an allowlisted `ms-settings:` URI.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_settings_uri(pane: &str) -> Result<&'static str, String> {
    match pane {
        "notifications" => Ok("ms-settings:notifications"),
        "privacy" | "files_and_folders" | "full_disk_access" => Ok("ms-settings:privacy"),
        "login_items" => Ok("ms-settings:startupapps"),
        "automation" => Ok("ms-settings:privacy"),
        other => Err(format!("Unsupported Windows Settings pane: {other}")),
    }
}

/// Pure parser for `dbus-send` / `gdbus` `ListNames` output checking for
/// `org.freedesktop.Notifications`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn dbus_output_has_notifications(stdout: &str) -> bool {
    stdout.contains("org.freedesktop.Notifications")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_path_ops_add_detect_and_remove_idempotently() {
        let dir = r"C:\Users\dev\AppData\Local\Waylode\bin";
        assert!(!windows_path_ops::contains_entry(
            r"C:\Windows\System32;C:\Program Files\Git\cmd",
            dir
        ));

        let (added_path, added) = windows_path_ops::add_entry(
            r"C:\Windows\System32;C:\Program Files\Git\cmd;",
            dir,
        );
        assert!(added);
        assert_eq!(
            added_path,
            r"C:\Windows\System32;C:\Program Files\Git\cmd;C:\Users\dev\AppData\Local\Waylode\bin"
        );
        assert!(windows_path_ops::contains_entry(&added_path, dir));
        // Case-insensitive & trailing backslash match
        assert!(windows_path_ops::contains_entry(
            &added_path,
            r"c:\users\dev\appdata\local\waylode\bin\"
        ));

        // Idempotent second add
        let (again, added_again) = windows_path_ops::add_entry(&added_path, dir);
        assert!(!added_again);
        assert_eq!(again, added_path);

        // Reversible remove
        let (reverted, removed) = windows_path_ops::remove_entry(&added_path, dir);
        assert!(removed);
        assert_eq!(reverted, r"C:\Windows\System32;C:\Program Files\Git\cmd");
        assert!(!windows_path_ops::contains_entry(&reverted, dir));
    }

    #[test]
    fn managed_binary_manifest_roundtrips_and_detects_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("waylode-mcp.exe");
        std::fs::write(&file, b"v1-binary").unwrap();
        let h1 = sha256_file(&file).unwrap();

        let mut manifest = ManagedBinaryManifest::load(dir.path());
        assert!(!manifest.is_managed("waylode-mcp.exe", &h1));

        manifest.record("waylode-mcp.exe", h1.clone());
        manifest.save(dir.path()).unwrap();

        let reloaded = ManagedBinaryManifest::load(dir.path());
        assert!(reloaded.is_managed("Waylode-MCP.exe", &h1));

        // Foreign file with different contents is not considered managed.
        std::fs::write(&file, b"foreign-binary").unwrap();
        let h2 = sha256_file(&file).unwrap();
        assert!(!reloaded.is_managed("waylode-mcp.exe", &h2));
    }

    #[test]
    fn windows_settings_uri_allowlist_maps_known_and_rejects_unknown() {
        assert_eq!(
            windows_settings_uri("notifications").unwrap(),
            "ms-settings:notifications"
        );
        assert_eq!(
            windows_settings_uri("login_items").unwrap(),
            "ms-settings:startupapps"
        );
        assert_eq!(
            windows_settings_uri("privacy").unwrap(),
            "ms-settings:privacy"
        );
        assert!(windows_settings_uri("https://evil.example").is_err());
        assert!(windows_settings_uri("notifications;calc.exe").is_err());
    }

    #[test]
    fn dbus_notifications_parser_detects_service_name() {
        assert!(dbus_output_has_notifications(
            "   string \"org.freedesktop.DBus\"\n   string \"org.freedesktop.Notifications\"\n"
        ));
        assert!(!dbus_output_has_notifications(
            "   string \"org.freedesktop.DBus\"\n"
        ));
    }

    #[test]
    fn current_host_capabilities_reports_os_and_checks() {
        let host = current();
        assert_eq!(host.os_id(), std::env::consts::OS);
        assert!(!host.os_label().is_empty());
        let checks = host.collect_capability_checks(None, None, None);
        assert!(
            checks.len() >= 3,
            "every platform must report live capability checks"
        );
        assert!(
            checks.iter().any(|c| c.id == "inert_admission"),
            "inert_admission must be present in checklist"
        );
    }
}
