//! Non-prompting OS permission diagnostics, bundle trust status, and System
//! Settings deep links.
//!
//! All probes avoid macOS TCC-protected folders (`~/Desktop`, `~/Documents`,
//! `~/Downloads`) so opening Privacy & Permissions never triggers unsolicited
//! system consent dialogs.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::launch_agent::{self, Registration};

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
    pub os: String,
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
    #[cfg(target_os = "windows")]
    {
        (
            SigningKind::Unknown,
            "Windows Authenticode and NTFS ownership are managed by Windows.".into(),
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        (
            SigningKind::Unknown,
            "Code signing and folder access are managed by your Linux desktop environment.".into(),
        )
    }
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

#[cfg(any(target_os = "windows", test))]
fn extract_windows_run_exe(command_line: &str) -> Option<PathBuf> {
    let trimmed = command_line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let exe = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split_once('"')?.0
    } else {
        trimmed.split_whitespace().next()?
    };
    (!exe.is_empty()).then(|| PathBuf::from(exe))
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn classify_windows_run_value(registered: &str, current_exe: &Path) -> Registration {
    let Some(exe) = extract_windows_run_exe(registered) else {
        return Registration::Stale {
            registered: registered.trim().to_string(),
        };
    };
    if same_existing_file(&exe, current_exe)
        || exe
            .to_string_lossy()
            .eq_ignore_ascii_case(&current_exe.to_string_lossy())
    {
        Registration::Current
    } else {
        Registration::Stale {
            registered: exe.to_string_lossy().into_owned(),
        }
    }
}

#[cfg(target_os = "windows")]
fn probe_login_items() -> (PermissionStatus, Option<String>) {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_EXPAND_SZ, REG_SZ,
    };

    let Ok(current_exe) = std::env::current_exe() else {
        return (
            PermissionStatus::Off,
            Some("Could not resolve current executable path for startup check.".into()),
        );
    };

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    // SAFETY: subkey is NUL-terminated and KEY_READ is non-interactive read-only access.
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS || hkey.is_null() {
        return (
            PermissionStatus::Off,
            Some("No Windows startup registry entry is currently registered.".into()),
        );
    }

    let read_value = |name: &str| -> Option<String> {
        let wide_name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut kind: u32 = 0;
        let mut bytes_len: u32 = 0;
        // SAFETY: querying value type and required byte length from open read-only HKEY.
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                wide_name.as_ptr(),
                std::ptr::null(),
                &mut kind,
                std::ptr::null_mut(),
                &mut bytes_len,
            )
        };
        if q1 != ERROR_SUCCESS || bytes_len == 0 || (kind != REG_SZ && kind != REG_EXPAND_SZ) {
            return None;
        }
        let mut buf = vec![0u8; bytes_len as usize];
        // SAFETY: buf has capacity bytes_len for RegQueryValueExW.
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                wide_name.as_ptr(),
                std::ptr::null(),
                &mut kind,
                buf.as_mut_ptr(),
                &mut bytes_len,
            )
        };
        if q2 != ERROR_SUCCESS {
            return None;
        }
        let units: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        Some(String::from_utf16_lossy(&units[..end]))
    };

    let mut active = Vec::new();
    let mut stale = Vec::new();
    for (name, legacy) in [
        ("Waylode", false),
        ("waylode", false),
        ("GitPulse", true),
        ("gitpulse", true),
    ] {
        let Some(val) = read_value(name) else {
            continue;
        };
        if legacy {
            stale.push(format!("Legacy startup entry ({name}) points to {val}"));
            continue;
        }
        match classify_windows_run_value(&val, &current_exe) {
            Registration::Current => active.push(format!("Startup ({name})")),
            Registration::Stale { registered } => {
                stale.push(format!("Startup ({name}) points to {registered}"));
            }
            Registration::Absent => {}
        }
    }

    // SAFETY: hkey was opened by RegOpenKeyExW.
    unsafe {
        RegCloseKey(hkey);
    }

    if !stale.is_empty() {
        (PermissionStatus::Stale, Some(stale.join("; ")))
    } else if !active.is_empty() {
        (
            PermissionStatus::Active,
            Some(format!("Active: {}", active.join(", "))),
        )
    } else {
        (
            PermissionStatus::Off,
            Some("Waylode is not set to launch at Windows login.".into()),
        )
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_desktop_autostart(contents: &str) -> (bool, Option<PathBuf>) {
    let mut hidden = false;
    let mut gnome_disabled = false;
    let mut exec_exe: Option<PathBuf> = None;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(val) = line.strip_prefix("Hidden=") {
            if val.trim().eq_ignore_ascii_case("true") {
                hidden = true;
            }
        } else if let Some(val) = line.strip_prefix("X-GNOME-Autostart-enabled=") {
            if val.trim().eq_ignore_ascii_case("false") {
                gnome_disabled = true;
            }
        } else if let Some(val) = line.strip_prefix("Exec=") {
            let trimmed = val.trim();
            let token = if let Some(rest) = trimmed.strip_prefix('"') {
                rest.split_once('"').map(|(a, _)| a).unwrap_or(rest)
            } else {
                trimmed.split_whitespace().next().unwrap_or("")
            };
            if !token.is_empty() {
                exec_exe = Some(PathBuf::from(token));
            }
        }
    }
    (!hidden && !gnome_disabled, exec_exe)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn probe_linux_autostart_in(
    autostart_dir: &Path,
    current_exe: &Path,
) -> (PermissionStatus, Option<String>) {
    let mut active = Vec::new();
    let mut stale = Vec::new();
    for (file_name, legacy) in [
        ("waylode.desktop", false),
        ("Waylode.desktop", false),
        ("gitpulse.desktop", true),
        ("GitPulse.desktop", true),
    ] {
        let path = autostart_dir.join(file_name);
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        let (enabled, exec_exe) = parse_desktop_autostart(&contents);
        if !enabled {
            continue;
        }
        if legacy {
            stale.push(format!(
                "Legacy autostart entry ({file_name}) is unmigrated"
            ));
            continue;
        }
        match exec_exe {
            Some(exe) if same_existing_file(&exe, current_exe) || exe == current_exe => {
                active.push(format!("XDG autostart ({file_name})"));
            }
            Some(exe) => {
                stale.push(format!(
                    "XDG autostart ({file_name}) points to {}",
                    exe.display()
                ));
            }
            None => {
                stale.push(format!("XDG autostart ({file_name}) has no Exec= command"));
            }
        }
    }

    if !stale.is_empty() {
        (PermissionStatus::Stale, Some(stale.join("; ")))
    } else if !active.is_empty() {
        (
            PermissionStatus::Active,
            Some(format!("Active: {}", active.join(", "))),
        )
    } else {
        (
            PermissionStatus::Off,
            Some("No XDG autostart desktop entry is currently enabled.".into()),
        )
    }
}

#[cfg(target_os = "linux")]
fn probe_login_items() -> (PermissionStatus, Option<String>) {
    let Ok(current_exe) = std::env::current_exe() else {
        return (
            PermissionStatus::Off,
            Some("Could not resolve current executable path for autostart check.".into()),
        );
    };
    let autostart_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|cfg| cfg.join("autostart"));
    let Some(dir) = autostart_dir else {
        return (
            PermissionStatus::Off,
            Some("No XDG autostart directory is configured.".into()),
        );
    };
    probe_linux_autostart_in(&dir, &current_exe)
}

#[cfg(all(
    not(target_os = "macos"),
    not(target_os = "windows"),
    not(target_os = "linux")
))]
fn probe_login_items() -> (PermissionStatus, Option<String>) {
    (PermissionStatus::Off, None)
}

#[cfg(target_os = "macos")]
fn build_permissions_entries<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Vec<SystemPermissionEntry> {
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
            status: PermissionStatus::OnDemand,
            summary: "Granted on demand when you open a repository in Desktop, Documents, or Downloads.".into(),
            why_needed: "Waylode reads repository status, diffs, and history inside folders you explicitly open on Desktop, Documents, or Downloads.".into(),
            settings_path: Some("System Settings → Privacy & Security → Files and Folders".into()),
            settings_pane: Some(SystemSettingsPane::FilesAndFolders),
            can_request_in_app: false,
            requires_relaunch: false,
            detail: Some("Waylode never probes Desktop, Documents, or Downloads in the background.".into()),
        },
        SystemPermissionEntry {
            id: "notifications".into(),
            title: "Notifications".into(),
            required: false,
            status: notif_status,
            summary: notif_summary,
            why_needed: "Delivers optional banners when an agent asks for input, a build finishes, or a task update arrives while Waylode is in the background.".into(),
            settings_path: Some("System Settings → Notifications → Waylode".into()),
            settings_pane: Some(SystemSettingsPane::Notifications),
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
            settings_path: Some("System Settings → Privacy & Security → Full Disk Access".into()),
            settings_pane: Some(SystemSettingsPane::FullDiskAccess),
            can_request_in_app: false,
            requires_relaunch: true,
            detail: Some("Toggling Full Disk Access in System Settings requires relaunching Waylode.".into()),
        },
        SystemPermissionEntry {
            id: "automation".into(),
            title: "Automation".into(),
            required: false,
            status: PermissionStatus::OnDemand,
            summary: "Requested by macOS only if external scripts or agents send Apple Events to Waylode.".into(),
            why_needed: "Applies only if external scripts or agents send Apple Events (for example, via osascript) to Waylode; normal Git and agent workflows do not use Apple Events.".into(),
            settings_path: Some("System Settings → Privacy & Security → Automation".into()),
            settings_pane: Some(SystemSettingsPane::Automation),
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
            settings_path: Some("System Settings → General → Login Items & Extensions".into()),
            settings_pane: Some(SystemSettingsPane::LoginItems),
            can_request_in_app: false,
            requires_relaunch: false,
            detail: login_detail,
        },
    ]
}

#[cfg(target_os = "windows")]
fn build_permissions_entries<R: tauri::Runtime>(
    _app: &tauri::AppHandle<R>,
) -> Vec<SystemPermissionEntry> {
    let (login_status, login_detail) = probe_login_items();
    let login_summary = match login_status {
        PermissionStatus::Active => {
            "Windows startup registry entry matches this Waylode executable.".into()
        }
        PermissionStatus::Stale => {
            "A Windows startup entry points to an older or moved executable; re-save Open at login in Settings.".into()
        }
        _ => "Launch at login is off. Enable it anytime in Settings or Windows Startup Apps.".into(),
    };

    vec![
        SystemPermissionEntry {
            id: "files_and_folders".into(),
            title: "NTFS Folder Access".into(),
            required: true,
            status: PermissionStatus::Granted,
            summary: "Plain repositories owned by your account on NTFS open safely without extra prompts.".into(),
            why_needed: "Waylode reads repository status, diffs, and history inside folders your Windows account can read and write.".into(),
            settings_path: None,
            settings_pane: None,
            can_request_in_app: false,
            requires_relaunch: false,
            detail: Some("Managed by Windows account permissions and NTFS ACLs.".into()),
        },
        SystemPermissionEntry {
            id: "notifications".into(),
            title: "Notifications".into(),
            required: false,
            status: PermissionStatus::OnDemand,
            summary: "Manage desktop banners and focus preferences in Windows Settings.".into(),
            why_needed: "Controls desktop notification delivery while activity also appears in Waylode's in-app inbox.".into(),
            settings_path: Some("Windows Settings → System → Notifications".into()),
            settings_pane: Some(SystemSettingsPane::Notifications),
            can_request_in_app: false,
            requires_relaunch: false,
            detail: None,
        },
        SystemPermissionEntry {
            id: "login_items".into(),
            title: "Startup Apps".into(),
            required: false,
            status: login_status,
            summary: login_summary,
            why_needed: "Optional per-user Windows startup entry to launch Waylode when you sign in.".into(),
            settings_path: Some("Windows Settings → Apps → Startup".into()),
            settings_pane: Some(SystemSettingsPane::LoginItems),
            can_request_in_app: false,
            requires_relaunch: false,
            detail: login_detail,
        },
    ]
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn build_permissions_entries<R: tauri::Runtime>(
    _app: &tauri::AppHandle<R>,
) -> Vec<SystemPermissionEntry> {
    let (login_status, login_detail) = probe_login_items();
    let login_summary = match login_status {
        PermissionStatus::Active => {
            "XDG autostart entry matches this Waylode executable.".into()
        }
        PermissionStatus::Stale => {
            "An XDG autostart entry points to an older or moved executable; re-save Open at login in Settings.".into()
        }
        _ => "Autostart at login is off. Enable it anytime in Settings.".into(),
    };

    vec![
        SystemPermissionEntry {
            id: "files_and_folders".into(),
            title: "Account Folder Access".into(),
            required: true,
            status: PermissionStatus::Granted,
            summary: "Managed by your Linux user filesystem ownership and permissions.".into(),
            why_needed: "Waylode reads repository status, diffs, and history inside folders your Linux account can access.".into(),
            settings_path: None,
            settings_pane: None,
            can_request_in_app: false,
            requires_relaunch: false,
            detail: None,
        },
        SystemPermissionEntry {
            id: "notifications".into(),
            title: "In-App Notifications".into(),
            required: false,
            status: PermissionStatus::Active,
            summary: "Activity alerts appear in Waylode's in-app inbox without extra OS permission prompts.".into(),
            why_needed: "Surfaces agent asks, build completions, and task updates inside Waylode.".into(),
            settings_path: None,
            settings_pane: None,
            can_request_in_app: false,
            requires_relaunch: false,
            detail: None,
        },
        SystemPermissionEntry {
            id: "login_items".into(),
            title: "Autostart at Login".into(),
            required: false,
            status: login_status,
            summary: login_summary,
            why_needed: "Optional XDG autostart desktop entry (~/.config/autostart) for launching Waylode at login.".into(),
            settings_path: None,
            settings_pane: None,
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

/// Validates and maps a settings pane key to its OS Settings deep-link URI.
pub(crate) fn system_settings_uri_for_os(os: &str, pane: &str) -> Result<&'static str, String> {
    match os {
        "macos" => match pane {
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
        },
        "windows" => match pane {
            "notifications" => Ok("ms-settings:notifications"),
            "login_items" => Ok("ms-settings:startupapps"),
            "privacy" => Ok("ms-settings:privacy"),
            "files_and_folders" => Ok("ms-settings:privacy-broadfilesystemaccess"),
            other => Err(format!("Unsupported Windows Settings pane: {other}")),
        },
        _ => Err("System Settings deep links are only available on macOS and Windows.".into()),
    }
}

/// Validates and maps a settings pane key to its macOS System Settings deep-link URI.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn system_settings_uri(pane: &str) -> Result<&'static str, String> {
    system_settings_uri_for_os("macos", pane)
}

pub(crate) fn system_permissions_status<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> SystemPermissionsSnapshot {
    SystemPermissionsSnapshot {
        os: std::env::consts::OS.to_string(),
        bundle: probe_bundle(app),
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
    let uri = system_settings_uri_for_os(std::env::consts::OS, &pane)?;
    #[cfg(target_os = "macos")]
    {
        let output = crate::engine::process::capture_command(
            "/usr/bin/open",
            &[uri],
            None,
            std::time::Duration::from_secs(5),
            &[],
        )
        .map_err(|e| e.message().to_string())?;
        if output.success {
            Ok(())
        } else {
            let err = output.stderr_text();
            let detail = err.trim();
            if detail.is_empty() {
                Err(format!("Could not open System Settings pane ({pane})."))
            } else {
                Err(format!(
                    "Could not open System Settings pane ({pane}): {detail}"
                ))
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        let output = crate::engine::process::capture_command(
            "explorer.exe",
            &[uri],
            None,
            std::time::Duration::from_secs(5),
            &[],
        )
        .map_err(|e| e.message().to_string())?;
        if output.success {
            Ok(())
        } else {
            let err = output.stderr_text();
            let detail = err.trim();
            if detail.is_empty() {
                Err(format!("Could not open Windows Settings pane ({pane})."))
            } else {
                Err(format!(
                    "Could not open Windows Settings pane ({pane}): {detail}"
                ))
            }
        }
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let _ = uri;
        Err("System Settings deep links are only available on macOS and Windows.".into())
    }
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
        if cfg!(target_os = "macos") {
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
            assert_eq!(perms[0]["status"], "on_demand");
            assert_eq!(perms[0]["settings_pane"], "files_and_folders");
            assert_eq!(perms[3]["status"], "on_demand");
            assert_eq!(perms[3]["settings_pane"], "automation");
        } else {
            assert_eq!(
                ids,
                vec!["files_and_folders", "notifications", "login_items"]
            );
            assert_eq!(perms[0]["required"], true);
            assert_eq!(perms[0]["status"], "granted");
            for perm in perms {
                assert_ne!(perm["status"], "unknown");
                assert_ne!(perm["status"], "unavailable");
            }
        }

        let never = json["never_requested"].as_array().unwrap();
        assert_eq!(never.len(), 6);
        assert_eq!(never[0]["id"], "camera");
    }

    #[test]
    fn windows_settings_uris_and_run_classification_work() {
        assert_eq!(
            system_settings_uri_for_os("windows", "notifications").unwrap(),
            "ms-settings:notifications"
        );
        assert_eq!(
            system_settings_uri_for_os("windows", "login_items").unwrap(),
            "ms-settings:startupapps"
        );
        assert!(system_settings_uri_for_os("windows", "full_disk_access").is_err());
        assert!(system_settings_uri_for_os("linux", "notifications").is_err());

        let exe = Path::new(r"C:\Program Files\Waylode\waylode.exe");
        assert_eq!(
            classify_windows_run_value(
                r#""C:\Program Files\Waylode\waylode.exe" --minimized"#,
                exe
            ),
            Registration::Current
        );
        assert!(matches!(
            classify_windows_run_value(r#""C:\Old\waylode.exe""#, exe),
            Registration::Stale { .. }
        ));
    }

    #[test]
    fn linux_xdg_autostart_probe_detects_active_stale_and_off() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("waylode");
        std::fs::write(&exe, b"bin").unwrap();
        let autostart = dir.path().join("autostart");
        std::fs::create_dir_all(&autostart).unwrap();

        let (status, _) = probe_linux_autostart_in(&autostart, &exe);
        assert_eq!(status, PermissionStatus::Off);

        std::fs::write(
            autostart.join("waylode.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nExec={} --minimized\n",
                exe.display()
            ),
        )
        .unwrap();
        let (status, detail) = probe_linux_autostart_in(&autostart, &exe);
        assert_eq!(status, PermissionStatus::Active);
        assert!(detail.unwrap().contains("waylode.desktop"));

        std::fs::write(
            autostart.join("waylode.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nHidden=true\nExec={}\n",
                exe.display()
            ),
        )
        .unwrap();
        let (status, _) = probe_linux_autostart_in(&autostart, &exe);
        assert_eq!(status, PermissionStatus::Off);

        std::fs::write(
            autostart.join("waylode.desktop"),
            "[Desktop Entry]\nType=Application\nExec=/old/path/waylode\n",
        )
        .unwrap();
        let (status, _) = probe_linux_autostart_in(&autostart, &exe);
        assert_eq!(status, PermissionStatus::Stale);
    }
}
