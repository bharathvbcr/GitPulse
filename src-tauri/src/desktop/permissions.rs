//! Non-prompting OS permission diagnostics, bundle trust status, and System
//! Settings deep links.
//!
//! All probes avoid macOS TCC-protected folders (`~/Desktop`, `~/Documents`,
//! `~/Downloads`) so opening Privacy & Permissions never triggers unsolicited
//! system consent dialogs.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::launch_agent::{self, Registration};
use crate::host_capabilities::{
    self, BundleTrustProbe, HostCapabilityCheck, NativeNotificationProbe,
    HOST_CAPABILITIES_SCHEMA_VERSION,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigningKind {
    DeveloperId,
    AppleDevelopment,
    Adhoc,
    Unsigned,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionStatus {
    Granted,
    Provisional,
    OnDemand,
    NotDetermined,
    NotGranted,
    Denied,
    Active,
    Stale,
    Off,
    Unavailable,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemSettingsPane {
    Privacy,
    FilesAndFolders,
    FullDiskAccess,
    Automation,
    Notifications,
    LoginItems,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppBundleTrustInfo {
    pub is_bundled: bool,
    pub bundle_id: Option<String>,
    pub executable_path: String,
    pub in_applications: bool,
    pub translocated: bool,
    pub signing_kind: SigningKind,
    pub signing_detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPermissionEntry {
    pub id: String,
    pub title: String,
    pub required: bool,
    pub status: PermissionStatus,
    pub summary: String,
    pub why_needed: String,
    pub settings_path: Option<String>,
    pub settings_pane: Option<SystemSettingsPane>,
    pub can_request_in_app: bool,
    pub requires_relaunch: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeverRequestedPermission {
    pub id: String,
    pub label: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPermissionsSnapshot {
    pub schema_version: u32,
    pub os: String,
    pub os_label: String,
    pub capabilities: Vec<HostCapabilityCheck>,
    pub bundle: AppBundleTrustInfo,
    pub permissions: Vec<SystemPermissionEntry>,
    pub never_requested: Vec<NeverRequestedPermission>,
}

/// Returns the `.app` bundle root when `exe` sits inside `*.app/Contents/MacOS/`.
pub(crate) fn app_bundle_root(exe: &Path) -> Option<&Path> {
    if !exe.parent().is_some_and(|p| p.ends_with("Contents/MacOS")) {
        return None;
    }
    exe.parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|app| app.extension().is_some_and(|ext| ext == "app"))
}

/// Pure lexical check whether `exe` resides under `/Applications` or `$HOME/Applications`.
pub(crate) fn is_in_applications(exe: &Path, home: Option<&Path>) -> bool {
    exe.starts_with("/Applications")
        || home.is_some_and(|h| exe.starts_with(h.join("Applications")))
}

/// Extracts `CFBundleIdentifier` from an XML `Info.plist` string without invoking external tools.
fn extract_plist_bundle_id(plist: &str) -> Option<String> {
    let key = "<key>CFBundleIdentifier</key>";
    let after_key = plist.split_once(key)?.1;
    let after_open = after_key.split_once("<string>")?.1;
    let value = after_open.split_once("</string>")?.0.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn read_bundle_id(bundle_root: &Path, fallback: &str) -> Option<String> {
    use std::io::Read;
    const MAX_INFO_PLIST: u64 = 64 * 1024;
    let plist_path = bundle_root.join("Contents").join("Info.plist");
    if let Ok(file) = std::fs::File::open(plist_path) {
        let mut text = String::new();
        if file.take(MAX_INFO_PLIST).read_to_string(&mut text).is_ok() {
            if let Some(id) = extract_plist_bundle_id(&text) {
                return Some(id);
            }
        }
    }
    let trimmed = fallback.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Parses `/usr/bin/codesign -dv --verbose=2` stderr output into a `SigningKind`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_codesign_stderr(stderr: &str, exited_zero: bool) -> SigningKind {
    if stderr.contains("Authority=Developer ID Application") {
        SigningKind::DeveloperId
    } else if stderr.contains("Authority=Apple Development") {
        SigningKind::AppleDevelopment
    } else if stderr.contains("Signature=adhoc") {
        SigningKind::Adhoc
    } else if stderr.contains("code object is not signed") || !exited_zero {
        SigningKind::Unsigned
    } else {
        SigningKind::Unknown
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn signing_detail_for(kind: SigningKind) -> String {
    match kind {
        SigningKind::DeveloperId => {
            "Signed with Developer ID Application. macOS preserves granted privacy permissions across app updates and rebuilds.".into()
        }
        SigningKind::AppleDevelopment => {
            "Signed with Apple Development. macOS preserves privacy permissions for this development signing identity across rebuilds on this Mac.".into()
        }
        SigningKind::Adhoc => {
            "Ad-hoc signed build. macOS binds privacy grants to the exact binary signature, so updating or rebuilding may require re-granting permissions.".into()
        }
        SigningKind::Unsigned => {
            "Not code-signed. macOS cannot reliably preserve privacy grants across launches or updates.".into()
        }
        SigningKind::Unknown => {
            "Code-signing identity could not be classified. macOS may ask to re-confirm privacy permissions after updates.".into()
        }
    }
}

#[cfg(target_os = "macos")]
fn probe_codesign(target: &Path) -> (SigningKind, String) {
    let Some(target_str) = target.to_str() else {
        return (
            SigningKind::Unknown,
            "Executable path is not valid UTF-8 for codesign inspection.".into(),
        );
    };
    match crate::engine::process::capture_command(
        "/usr/bin/codesign",
        &["-dv", "--verbose=2", target_str],
        None,
        std::time::Duration::from_secs(5),
        &[],
    ) {
        Ok(output) => {
            let kind = parse_codesign_stderr(&output.stderr_text(), output.success);
            (kind, signing_detail_for(kind))
        }
        Err(error) => (
            SigningKind::Unknown,
            format!(
                "Could not inspect code signature ({}). macOS may re-prompt after updates if the signature changes.",
                error.message()
            ),
        ),
    }
}

#[cfg(not(target_os = "macos"))]
fn probe_codesign(_target: &Path) -> (SigningKind, String) {
    (
        SigningKind::Unknown,
        "macOS code-signing checks are only applicable on macOS.".into(),
    )
}

fn probe_bundle<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> AppBundleTrustInfo {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    let executable_path = exe
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bundle_root = exe.as_deref().and_then(app_bundle_root);
    let is_bundled = bundle_root.is_some();
    let bundle_id = bundle_root.and_then(|root| read_bundle_id(root, &app.config().identifier));
    let in_applications = exe
        .as_deref()
        .is_some_and(|p| is_in_applications(p, home.as_deref()));
    let translocated = exe.as_deref().is_some_and(launch_agent::is_translocated);
    let (signing_kind, signing_detail) = match bundle_root.or(exe.as_deref()) {
        Some(target) => probe_codesign(target),
        None => (
            SigningKind::Unknown,
            "Could not locate the running executable for code-signature inspection.".into(),
        ),
    };
    AppBundleTrustInfo {
        is_bundled,
        bundle_id,
        executable_path,
        in_applications,
        translocated,
        signing_kind,
        signing_detail,
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn map_notification_status(available: bool, auth: &str) -> PermissionStatus {
    if !available {
        return PermissionStatus::Unavailable;
    }
    match auth {
        "authorized" => PermissionStatus::Granted,
        "provisional" => PermissionStatus::Provisional,
        "not_determined" => PermissionStatus::NotDetermined,
        "denied" => PermissionStatus::Denied,
        "unavailable" => PermissionStatus::Unavailable,
        _ => PermissionStatus::Unknown,
    }
}

#[cfg(target_os = "macos")]
fn probe_notifications<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> (PermissionStatus, Option<String>) {
    use tauri::Manager as _;
    let Some(wb) = app.try_state::<crate::workbench::WorkbenchState>() else {
        return (
            PermissionStatus::Unavailable,
            Some("Notification status is unavailable before workbench initialization.".into()),
        );
    };
    match wb.request("notifications.native.status", "{}") {
        Ok(value) => {
            let available = value["available"].as_bool().unwrap_or(false);
            let auth = value["authorization"].as_str().unwrap_or("unavailable");
            let status = map_notification_status(available, auth);
            let detail = value["error"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    (status == PermissionStatus::Unavailable).then(|| {
                        "macOS Notification Center requires running from a bundled Waylode.app."
                            .into()
                    })
                });
            (status, detail)
        }
        Err(error) => (PermissionStatus::Unavailable, Some(error.message)),
    }
}

#[cfg(not(target_os = "macos"))]
fn probe_notifications<R: tauri::Runtime>(
    _app: &tauri::AppHandle<R>,
) -> (PermissionStatus, Option<String>) {
    (PermissionStatus::Unavailable, None)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn probe_full_disk_access_at(tcc_db: &Path) -> PermissionStatus {
    match std::fs::File::open(tcc_db) {
        Ok(_) => PermissionStatus::Granted,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            PermissionStatus::NotGranted
        }
        Err(_) => PermissionStatus::Unknown,
    }
}

#[cfg(target_os = "macos")]
fn probe_full_disk_access() -> PermissionStatus {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return PermissionStatus::Unknown;
    };
    probe_full_disk_access_at(
        &home
            .join("Library")
            .join("Application Support")
            .join("com.apple.TCC")
            .join("TCC.db"),
    )
}

#[cfg(not(target_os = "macos"))]
fn probe_full_disk_access() -> PermissionStatus {
    PermissionStatus::Unavailable
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn same_existing_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn probe_login_items_in(
    launch_agents_dir: &Path,
    current_exe: &Path,
) -> (PermissionStatus, Option<String>) {
    let mut active = Vec::new();
    let mut stale = Vec::new();
    let mut errors = Vec::new();

    // `tauri-plugin-autostart` defaults to `package_info().name` (`waylode.plist`),
    // while older or manual registrations may use product casing (`Waylode.plist`).
    // Deduplicate via canonical path so case-insensitive APFS does not double-report.
    let waylode_upper = launch_agents_dir.join("Waylode.plist");
    let waylode_lower = launch_agents_dir.join("waylode.plist");
    let mut current_agents: Vec<(PathBuf, &str)> =
        vec![(waylode_upper.clone(), "Launch at login (Waylode.plist)")];
    if waylode_lower.exists() && !same_existing_file(&waylode_upper, &waylode_lower) {
        current_agents.push((waylode_lower, "Launch at login (waylode.plist)"));
    }
    current_agents.push((
        launch_agents_dir.join("dev.vbcr.waylode.hygiene.plist"),
        "Hygiene cleaner (dev.vbcr.waylode.hygiene.plist)",
    ));

    for (path, label) in current_agents {
        match launch_agent::inspect(&path, current_exe) {
            Ok(Registration::Current) => active.push(label.to_string()),
            Ok(Registration::Stale { registered }) => {
                if registered.is_empty() {
                    stale.push(format!("{label} points to an unreadable executable"));
                } else {
                    stale.push(format!("{label} points to {registered}"));
                }
            }
            Ok(Registration::Absent) => {}
            Err(error) => errors.push(format!("{label}: {error}")),
        }
    }

    // Surface any unmigrated legacy GitPulse LaunchAgents as Stale so users can
    // see and clean them up from Privacy & Permissions.
    let legacy_upper = launch_agents_dir.join("GitPulse.plist");
    let legacy_lower = launch_agents_dir.join("gitpulse.plist");
    let mut legacy_agents: Vec<(PathBuf, &str)> =
        vec![(legacy_upper.clone(), "Legacy login item (GitPulse.plist)")];
    if legacy_lower.exists() && !same_existing_file(&legacy_upper, &legacy_lower) {
        legacy_agents.push((legacy_lower, "Legacy login item (gitpulse.plist)"));
    }
    legacy_agents.push((
        launch_agents_dir.join("dev.vbcr.gitpulse.hygiene.plist"),
        "Legacy hygiene cleaner (dev.vbcr.gitpulse.hygiene.plist)",
    ));
    legacy_agents.push((
        launch_agents_dir.join("com.gitpulse.hygiene.plist"),
        "Legacy hygiene cleaner (com.gitpulse.hygiene.plist)",
    ));

    for (path, label) in legacy_agents {
        match launch_agent::inspect(&path, current_exe) {
            Ok(Registration::Absent) => {}
            Ok(Registration::Current) => {
                stale.push(format!(
                    "{label} is unmigrated and should be replaced by Waylode"
                ));
            }
            Ok(Registration::Stale { registered }) => {
                if registered.is_empty() {
                    stale.push(format!("{label} is unmigrated"));
                } else {
                    stale.push(format!("{label} is unmigrated and points to {registered}"));
                }
            }
            Err(error) => errors.push(format!("{label}: {error}")),
        }
    }

    let mut parts = Vec::new();
    if !active.is_empty() {
        parts.push(format!("Active: {}", active.join(", ")));
    }
    if !stale.is_empty() {
        parts.push(format!("Stale: {}", stale.join("; ")));
    }
    if !errors.is_empty() {
        parts.push(format!("Check failed: {}", errors.join("; ")));
    }

    let status = if !stale.is_empty() {
        PermissionStatus::Stale
    } else if !active.is_empty() {
        PermissionStatus::Active
    } else {
        PermissionStatus::Off
    };
    let detail = if parts.is_empty() {
        Some("No LaunchAgents are currently registered.".into())
    } else {
        Some(parts.join(". "))
    };
    (status, detail)
}

#[cfg(target_os = "macos")]
fn probe_login_items() -> (PermissionStatus, Option<String>) {
    let (Some(home), Ok(current_exe)) = (
        std::env::var_os("HOME").map(PathBuf::from),
        std::env::current_exe(),
    ) else {
        return (
            PermissionStatus::Unknown,
            Some("Could not resolve home directory or current executable.".into()),
        );
    };
    probe_login_items_in(&home.join("Library").join("LaunchAgents"), &current_exe)
}

#[cfg(not(target_os = "macos"))]
fn probe_login_items() -> (PermissionStatus, Option<String>) {
    (PermissionStatus::Unavailable, None)
}

fn build_permissions_entries<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Vec<SystemPermissionEntry> {
    let is_macos = cfg!(target_os = "macos");

    let files_status = if is_macos {
        PermissionStatus::OnDemand
    } else {
        PermissionStatus::Unavailable
    };

    let (notif_status, notif_detail) = probe_notifications(app);
    let notif_summary = match notif_status {
        PermissionStatus::Granted => "Notifications are allowed for Waylode.".into(),
        PermissionStatus::Provisional => {
            "Provisional notifications are delivered quietly to Notification Center.".into()
        }
        PermissionStatus::NotDetermined => {
            "Not requested yet. You can allow banners in-app or in System Settings.".into()
        }
        PermissionStatus::Denied => {
            "Notifications are currently turned off in System Settings.".into()
        }
        PermissionStatus::Unavailable => {
            "Native macOS notifications are unavailable in this environment.".into()
        }
        _ => "Notification permission status could not be determined.".into(),
    };

    let fda_status = probe_full_disk_access();
    let fda_summary = match fda_status {
        PermissionStatus::Granted => {
            "Granted. Waylode can read protected folders without per-folder prompts.".into()
        }
        PermissionStatus::NotGranted => {
            "Not granted (optional). Standard Files & Folders access is enough for most repositories.".into()
        }
        PermissionStatus::Unavailable => {
            "Full Disk Access is only applicable on macOS.".into()
        }
        _ => "Full Disk Access status could not be determined.".into(),
    };

    let automation_status = if is_macos {
        PermissionStatus::OnDemand
    } else {
        PermissionStatus::Unavailable
    };

    let (login_status, login_detail) = probe_login_items();
    let login_summary = match login_status {
        PermissionStatus::Active => {
            "Background LaunchAgent registration matches this Waylode executable.".into()
        }
        PermissionStatus::Stale => {
            "A LaunchAgent points to an older or moved Waylode copy; reopen from /Applications or re-save settings.".into()
        }
        PermissionStatus::Off => "No background LaunchAgents are enabled.".into(),
        PermissionStatus::Unavailable => {
            "macOS LaunchAgent inspection is only applicable on macOS.".into()
        }
        _ => "LaunchAgent status could not be determined.".into(),
    };

    vec![
        SystemPermissionEntry {
            id: "files_and_folders".into(),
            title: "Files & Folders".into(),
            required: true,
            status: files_status,
            summary: if is_macos {
                "Granted on demand when you open a repository in Desktop, Documents, or Downloads.".into()
            } else {
                "Managed by your operating system's standard user file permissions.".into()
            },
            why_needed: "Waylode reads repository status, diffs, and history inside folders you explicitly open on Desktop, Documents, or Downloads.".into(),
            settings_path: is_macos
                .then(|| "System Settings → Privacy & Security → Files and Folders".into()),
            settings_pane: is_macos.then_some(SystemSettingsPane::FilesAndFolders),
            can_request_in_app: false,
            requires_relaunch: false,
            detail: is_macos.then(|| {
                "Waylode never probes Desktop, Documents, or Downloads in the background.".into()
            }),
        },
        SystemPermissionEntry {
            id: "notifications".into(),
            title: "Notifications".into(),
            required: false,
            status: notif_status,
            summary: notif_summary,
            why_needed: "Delivers optional banners when an agent asks for input, a build finishes, or a task update arrives while Waylode is in the background.".into(),
            settings_path: is_macos.then(|| "System Settings → Notifications → Waylode".into()),
            settings_pane: is_macos.then_some(SystemSettingsPane::Notifications),
            can_request_in_app: notif_status == PermissionStatus::NotDetermined,
            requires_relaunch: false,
            detail: notif_detail,
        },
        SystemPermissionEntry {
            id: "full_disk_access".into(),
            title: "Full Disk Access".into(),
            required: false,
            status: fda_status,
            summary: fda_summary,
            why_needed: "Optional. Only needed if you work in macOS-protected directories or want one permission toggle to cover Desktop, Documents, and Downloads without per-folder prompts.".into(),
            settings_path: is_macos
                .then(|| "System Settings → Privacy & Security → Full Disk Access".into()),
            settings_pane: is_macos.then_some(SystemSettingsPane::FullDiskAccess),
            can_request_in_app: false,
            requires_relaunch: true,
            detail: is_macos.then(|| {
                "Toggling Full Disk Access in System Settings requires relaunching Waylode.".into()
            }),
        },
        SystemPermissionEntry {
            id: "automation".into(),
            title: "Automation".into(),
            required: false,
            status: automation_status,
            summary: if is_macos {
                "Requested by macOS only if external scripts or agents send Apple Events to Waylode.".into()
            } else {
                "Apple Events automation is only applicable on macOS.".into()
            },
            why_needed: "Applies only if external scripts or agents send Apple Events (for example, via osascript) to Waylode; normal Git and agent workflows do not use Apple Events.".into(),
            settings_path: is_macos
                .then(|| "System Settings → Privacy & Security → Automation".into()),
            settings_pane: is_macos.then_some(SystemSettingsPane::Automation),
            can_request_in_app: false,
            requires_relaunch: false,
            detail: None,
        },
        SystemPermissionEntry {
            id: "login_items".into(),
            title: "Login Items & Background Agents".into(),
            required: false,
            status: login_status,
            summary: login_summary,
            why_needed: "Optional LaunchAgents for starting Waylode at login and running scheduled workspace cache hygiene while the window is closed.".into(),
            settings_path: is_macos
                .then(|| "System Settings → General → Login Items & Extensions".into()),
            settings_pane: is_macos.then_some(SystemSettingsPane::LoginItems),
            can_request_in_app: false,
            requires_relaunch: false,
            detail: login_detail,
        },
    ]
}

fn never_requested_entries() -> Vec<NeverRequestedPermission> {
    vec![
        NeverRequestedPermission {
            id: "camera".into(),
            label: "Camera".into(),
            reason: "Waylode has no video capture features and never includes NSCameraUsageDescription.".into(),
        },
        NeverRequestedPermission {
            id: "microphone".into(),
            label: "Microphone".into(),
            reason: "Waylode never listens to or records audio and never includes NSMicrophoneUsageDescription.".into(),
        },
        NeverRequestedPermission {
            id: "screen_recording".into(),
            label: "Screen Recording".into(),
            reason: "Waylode never captures your screen or inspects other applications' windows.".into(),
        },
        NeverRequestedPermission {
            id: "accessibility".into(),
            label: "Accessibility / Input Monitoring".into(),
            reason: "Waylode never monitors global keystrokes or drives other apps via Accessibility.".into(),
        },
        NeverRequestedPermission {
            id: "personal_data".into(),
            label: "Contacts, Calendar & Photos".into(),
            reason: "Waylode never reads personal Apple databases outside the repositories you open.".into(),
        },
        NeverRequestedPermission {
            id: "telemetry".into(),
            label: "Remote Telemetry & Analytics".into(),
            reason: "Waylode runs locally without third-party analytics SDKs or background usage telemetry.".into(),
        },
    ]
}

/// Validates and maps a settings pane key to its macOS System Settings deep-link URI.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn system_settings_uri(pane: &str) -> Result<&'static str, String> {
    match pane {
        "privacy" => Ok("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension"),
        "files_and_folders" => Ok(
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_FilesAndFolders",
        ),
        "full_disk_access" => {
            Ok("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles")
        }
        "automation" => {
            Ok("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Automation")
        }
        "notifications" => Ok("x-apple.systempreferences:com.apple.Notifications-Settings.extension"),
        "login_items" => Ok("x-apple.systempreferences:com.apple.LoginItems-Settings.extension"),
        other => Err(format!("Unsupported System Settings pane: {other}")),
    }
}

fn build_host_capability_checks<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    bundle: &AppBundleTrustInfo,
) -> Vec<HostCapabilityCheck> {
    let host = host_capabilities::current();
    let home = host_capabilities::current_home_dir();

    let (notif_status, notif_detail) = probe_notifications(app);
    let notif_auth = match notif_status {
        PermissionStatus::Granted => "authorized",
        PermissionStatus::Provisional => "provisional",
        PermissionStatus::NotDetermined => "not_determined",
        PermissionStatus::Denied => "denied",
        PermissionStatus::Unavailable => "unavailable",
        _ => "unknown",
    };
    let notif_probe = NativeNotificationProbe {
        available: notif_status != PermissionStatus::Unavailable,
        authorization: notif_auth,
        error: notif_detail.as_deref(),
    };

    let signing_label = match bundle.signing_kind {
        SigningKind::DeveloperId => "Developer ID",
        SigningKind::AppleDevelopment => "Apple Development",
        SigningKind::Adhoc => "Ad-hoc signed",
        SigningKind::Unsigned => "Unsigned",
        SigningKind::Unknown => "Unknown signature",
    };
    let bundle_probe = BundleTrustProbe {
        is_bundled: bundle.is_bundled,
        in_applications: bundle.in_applications,
        translocated: bundle.translocated,
        signing_kind_label: signing_label,
        signing_detail: &bundle.signing_detail,
        is_weak_signing: matches!(bundle.signing_kind, SigningKind::Adhoc | SigningKind::Unsigned),
    };

    host.collect_capability_checks(home.as_deref(), Some(notif_probe), Some(bundle_probe))
}

pub(crate) fn system_permissions_status<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> SystemPermissionsSnapshot {
    let host = host_capabilities::current();
    let bundle = probe_bundle(app);
    let capabilities = build_host_capability_checks(app, &bundle);
    SystemPermissionsSnapshot {
        schema_version: HOST_CAPABILITIES_SCHEMA_VERSION,
        os: host.os_id().to_string(),
        os_label: host.os_label().to_string(),
        capabilities,
        bundle,
        permissions: build_permissions_entries(app),
        never_requested: never_requested_entries(),
    }
}

#[tauri::command(async)]
pub fn cmd_system_permissions_status<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> SystemPermissionsSnapshot {
    system_permissions_status(&app)
}

#[tauri::command(async)]
pub fn cmd_open_system_settings_pane(pane: String) -> Result<(), String> {
    host_capabilities::current().open_system_settings(&pane)
}

#[tauri::command(async)]
pub fn cmd_run_host_capability_action<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    action_id: String,
) -> Result<SystemPermissionsSnapshot, String> {
    let host = host_capabilities::current();
    if let Some(pane) = action_id.strip_prefix("open_system_settings:") {
        host.open_system_settings(pane)?;
    } else {
        match action_id.as_str() {
            "add_to_user_path" => {
                let home = host_capabilities::current_home_dir()
                    .ok_or_else(|| "Could not resolve user home directory.".to_string())?;
                let bin_dir = host.cli_bin_dir(&home);
                host.register_cli_bin_on_user_path(&bin_dir)?;
            }
            "remove_from_user_path" => {
                let home = host_capabilities::current_home_dir()
                    .ok_or_else(|| "Could not resolve user home directory.".to_string())?;
                let bin_dir = host.cli_bin_dir(&home);
                host.unregister_cli_bin_from_user_path(&bin_dir)?;
            }
            "install_cli_links" => {
                let outcome = crate::agent_connect::apply_for_this_app();
                if let Some(failed) = outcome.results.iter().find(|r| !r.ok) {
                    return Err(failed.message.clone());
                }
            }
            other => {
                return Err(format!("Unsupported host capability action: {other}"));
            }
        }
    }
    Ok(system_permissions_status(&app))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_pane_allowlist_maps_known_and_rejects_unknown() {
        assert_eq!(
            system_settings_uri("privacy").unwrap(),
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension"
        );
        assert_eq!(
            system_settings_uri("files_and_folders").unwrap(),
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_FilesAndFolders"
        );
        assert_eq!(
            system_settings_uri("full_disk_access").unwrap(),
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles"
        );
        assert_eq!(
            system_settings_uri("automation").unwrap(),
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Automation"
        );
        assert_eq!(
            system_settings_uri("notifications").unwrap(),
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension"
        );
        assert_eq!(
            system_settings_uri("login_items").unwrap(),
            "x-apple.systempreferences:com.apple.LoginItems-Settings.extension"
        );

        for bad in [
            "",
            "camera",
            "microphone",
            "https://example.com",
            "files_and_folders;rm -rf /",
            "Privacy_AllFiles",
        ] {
            assert!(
                system_settings_uri(bad).is_err(),
                "{bad:?} must be rejected by the allowlist"
            );
        }
    }

    #[test]
    fn codesign_stderr_classification_handles_all_variants() {
        assert_eq!(
            parse_codesign_stderr(
                "Executable=/Applications/Waylode.app/Contents/MacOS/waylode\n\
                 Identifier=dev.vbcr.waylode\n\
                 Authority=Developer ID Application: Acme Corp (TEAM123)\n\
                 Authority=Developer ID Certification Authority\n",
                true
            ),
            SigningKind::DeveloperId
        );
        assert_eq!(
            parse_codesign_stderr(
                "Authority=Apple Development: dev@example.com (ABC123)\n",
                true
            ),
            SigningKind::AppleDevelopment
        );
        assert_eq!(
            parse_codesign_stderr(
                "Executable=/Applications/Waylode.app/Contents/MacOS/waylode\n\
                 Signature=adhoc\n",
                true
            ),
            SigningKind::Adhoc
        );
        assert_eq!(
            parse_codesign_stderr("/tmp/waylode: code object is not signed at all\n", false),
            SigningKind::Unsigned
        );
        assert_eq!(
            parse_codesign_stderr("unexpected codesign failure", false),
            SigningKind::Unsigned
        );
        assert_eq!(
            parse_codesign_stderr("Identifier=dev.vbcr.waylode\nTeamIdentifier=XYZ", true),
            SigningKind::Unknown
        );
    }

    #[test]
    fn protected_folder_lexical_classification_matches_shared_classifier() {
        let home = Path::new("/Users/alice");
        assert_eq!(
            crate::repository_trust::classify_protected_folder(
                Path::new("/Users/alice/Desktop/repo"),
                Some(home)
            )
            .as_deref(),
            Some("Desktop")
        );
        assert_eq!(
            crate::repository_trust::classify_protected_folder(
                Path::new("/Users/alice/Documents/work/repo"),
                Some(home)
            )
            .as_deref(),
            Some("Documents")
        );
        assert_eq!(
            crate::repository_trust::classify_protected_folder(
                Path::new("/Users/alice/Downloads/repo"),
                Some(home)
            )
            .as_deref(),
            Some("Downloads")
        );
        assert_eq!(
            crate::repository_trust::classify_protected_folder(
                Path::new("/Users/alice/DesktopExtra/repo"),
                Some(home)
            ),
            None
        );
        assert_eq!(
            crate::repository_trust::classify_protected_folder(
                Path::new("/Users/alice/Code/repo"),
                Some(home)
            ),
            None
        );
        assert_eq!(
            crate::repository_trust::classify_protected_folder(
                Path::new("/Users/alice/Desktop/repo"),
                None
            ),
            None
        );
    }

    #[test]
    fn bundle_and_applications_probes_parse_paths_and_plist_cleanly() {
        let home = Path::new("/Users/alice");
        assert!(is_in_applications(
            Path::new("/Applications/Waylode.app/Contents/MacOS/waylode"),
            Some(home)
        ));
        assert!(is_in_applications(
            Path::new("/Users/alice/Applications/Waylode.app/Contents/MacOS/waylode"),
            Some(home)
        ));
        assert!(!is_in_applications(
            Path::new("/Users/alice/Downloads/Waylode.app/Contents/MacOS/waylode"),
            Some(home)
        ));

        assert_eq!(
            app_bundle_root(Path::new(
                "/Applications/Waylode.app/Contents/MacOS/waylode"
            )),
            Some(Path::new("/Applications/Waylode.app"))
        );
        assert_eq!(
            app_bundle_root(Path::new("/Users/alice/target/debug/waylode")),
            None
        );

        let plist = r#"
            <dict>
              <key>CFBundleName</key>
              <string>Waylode</string>
              <key>CFBundleIdentifier</key>
              <string>dev.vbcr.waylode</string>
            </dict>
        "#;
        assert_eq!(
            extract_plist_bundle_id(plist).as_deref(),
            Some("dev.vbcr.waylode")
        );
    }

    #[test]
    fn notification_status_mapping_and_login_items_probe_behave_honestly() {
        assert_eq!(
            map_notification_status(false, "authorized"),
            PermissionStatus::Unavailable
        );
        assert_eq!(
            map_notification_status(true, "authorized"),
            PermissionStatus::Granted
        );
        assert_eq!(
            map_notification_status(true, "provisional"),
            PermissionStatus::Provisional
        );
        assert_eq!(
            map_notification_status(true, "not_determined"),
            PermissionStatus::NotDetermined
        );
        assert_eq!(
            map_notification_status(true, "denied"),
            PermissionStatus::Denied
        );
        assert_eq!(
            map_notification_status(true, "unavailable"),
            PermissionStatus::Unavailable
        );
        assert_eq!(
            map_notification_status(true, "something_else"),
            PermissionStatus::Unknown
        );

        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("waylode");
        std::fs::write(&exe, b"bin").unwrap();
        let agents_dir = dir.path().join("LaunchAgents");
        std::fs::create_dir_all(&agents_dir).unwrap();

        let (status, detail) = probe_login_items_in(&agents_dir, &exe);
        assert_eq!(status, PermissionStatus::Off);
        assert!(detail.unwrap().contains("No LaunchAgents"));

        let plist_doc = format!(
            "<plist><dict><key>ProgramArguments</key><array><string>{}</string></array></dict></plist>",
            exe.display()
        );
        std::fs::write(agents_dir.join("Waylode.plist"), plist_doc).unwrap();
        let (status, detail) = probe_login_items_in(&agents_dir, &exe);
        assert_eq!(status, PermissionStatus::Active);
        assert!(detail.unwrap().contains("Waylode.plist"));

        std::fs::write(
            agents_dir.join("dev.vbcr.waylode.hygiene.plist"),
            "<plist><dict><key>ProgramArguments</key><array><string>/old/waylode</string></array></dict></plist>",
        )
        .unwrap();
        let (status, detail) = probe_login_items_in(&agents_dir, &exe);
        assert_eq!(status, PermissionStatus::Stale);
        assert!(detail.unwrap().contains("dev.vbcr.waylode.hygiene.plist"));

        // Lowercase package-name plist (`waylode.plist`) and unmigrated legacy
        // GitPulse plists are both detected honestly.
        let dir2 = tempfile::tempdir().unwrap();
        let agents2 = dir2.path().join("LaunchAgents");
        std::fs::create_dir_all(&agents2).unwrap();
        std::fs::write(
            agents2.join("waylode.plist"),
            format!(
                "<plist><dict><key>ProgramArguments</key><array><string>{}</string></array></dict></plist>",
                exe.display()
            ),
        )
        .unwrap();
        let (status, detail) = probe_login_items_in(&agents2, &exe);
        assert_eq!(status, PermissionStatus::Active);
        assert!(detail.unwrap().contains("Launch at login"));

        std::fs::write(
            agents2.join("gitpulse.plist"),
            "<plist><dict><key>ProgramArguments</key><array><string>/Applications/GitPulse.app/Contents/MacOS/gitpulse</string></array></dict></plist>",
        )
        .unwrap();
        let (status, detail) = probe_login_items_in(&agents2, &exe);
        assert_eq!(status, PermissionStatus::Stale);
        assert!(detail
            .unwrap()
            .to_ascii_lowercase()
            .contains("gitpulse.plist"));
    }

    #[test]
    fn snapshot_serializes_with_expected_wire_spellings() {
        let app = tauri::test::mock_builder()
            .manage(crate::desktop::DesktopState::default())
            .build(crate::context())
            .unwrap();
        let snapshot = system_permissions_status(app.handle());
        let json = serde_json::to_value(&snapshot).unwrap();

        assert_eq!(json["os"], std::env::consts::OS);
        assert!(json["bundle"]["signing_kind"].is_string());
        assert!(json["bundle"]["signing_detail"].is_string());

        let perms = json["permissions"].as_array().unwrap();
        let ids: Vec<&str> = perms.iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            vec![
                "files_and_folders",
                "notifications",
                "full_disk_access",
                "automation",
                "login_items",
            ]
        );
        assert_eq!(perms[0]["required"], true);
        if cfg!(target_os = "macos") {
            assert_eq!(perms[0]["status"], "on_demand");
            assert_eq!(perms[0]["settings_pane"], "files_and_folders");
            assert_eq!(perms[3]["status"], "on_demand");
            assert_eq!(perms[3]["settings_pane"], "automation");
        } else {
            assert_eq!(perms[0]["status"], "unavailable");
        }

        let never = json["never_requested"].as_array().unwrap();
        assert_eq!(never.len(), 6);
        assert_eq!(never[0]["id"], "camera");
    }
}
