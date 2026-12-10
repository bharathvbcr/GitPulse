//! Whether a per-user LaunchAgent or login autostart entry still points at
//! the executable that is running, plus cross-platform migration of legacy
//! `"GitPulse"` login autostart registrations.
//!
//! Waylode registers two agents on macOS: the hygiene cleaner (`StartInterval`
//! 60, `RunAtLoad`) and the launch-at-login entry (`~/Library/LaunchAgents/Waylode.plist`).
//! Windows uses `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Waylode`,
//! and Linux uses `~/.config/autostart/Waylode.desktop`.

use crate::ipc_error::CommandError;
use std::path::Path;
#[cfg(not(target_os = "windows"))]
use std::path::PathBuf;

/// The most a plist or desktop entry is read for: the entries are a few hundred bytes.
const MAX_PLIST: u64 = 16 * 1024;
/// Legacy autostart entry names. `tauri-plugin-autostart` defaults to
/// `package_info().name` (lowercase `"gitpulse"`), while manual or older setups
/// used product-name casing (`"GitPulse"`). On case-sensitive filesystems both
/// must be checked.
const LEGACY_AUTOSTART_NAMES: [&str; 2] = ["GitPulse", "gitpulse"];
#[cfg(any(target_os = "windows", test))]
const WIN_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(any(target_os = "windows", test))]
const WIN_STARTUP_APPROVED_KEY: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registration {
    /// No agent is installed.
    Absent,
    /// The agent starts the running executable.
    Current,
    /// The agent starts something else: a moved, removed or older app.
    Stale { registered: String },
}

/// The executable a LaunchAgent plist starts: the first `<string>` of its
/// `ProgramArguments` array, with XML entities undone.
pub fn registered_executable(document: &str) -> Option<String> {
    let after_key = &document[document.find("<key>ProgramArguments</key>")?..];
    let array = &after_key[after_key.find("<array>")? + "<array>".len()..];
    let array = &array[..array.find("</array>")?];
    let start = array.find("<string>")? + "<string>".len();
    let end = array[start..].find("</string>")? + start;
    Some(
        array[start..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// Whether `path` lies under Gatekeeper's randomised read-only copy of a
/// quarantined app. Registering it would point an agent at a path that
/// disappears when the app quits.
pub fn is_translocated(path: &Path) -> bool {
    path.components()
        .any(|part| part.as_os_str() == "AppTranslocation")
}

/// Whether `path` lies inside a Linux AppImage ephemeral FUSE mount
/// (`/tmp/.mount_*`), which disappears when the AppImage exits.
pub fn is_appimage_mount(path: &Path) -> bool {
    path.components().any(|part| {
        part.as_os_str()
            .to_str()
            .is_some_and(|segment| segment.starts_with(".mount_"))
    })
}

/// Whether `path` lies inside an ephemeral OS mount (macOS App Translocation or
/// Linux AppImage `/tmp/.mount_*`) that disappears on quit.
pub fn is_ephemeral_mount(path: &Path) -> bool {
    is_translocated(path) || is_appimage_mount(path)
}

/// Resolves the stable Linux executable path for autostart comparison: prefers
/// `$APPIMAGE` when non-empty (so AppImage launches compare against the stable
/// `.AppImage` file rather than ephemeral `/tmp/.mount_.../usr/bin/waylode`).
#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
pub fn effective_linux_executable(
    current_exe: &Path,
    appimage_env: Option<&std::ffi::OsStr>,
) -> std::path::PathBuf {
    match appimage_env.filter(|v| !v.is_empty()) {
        Some(path) => std::path::PathBuf::from(path),
        None => current_exe.to_path_buf(),
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Classifies the plist at `plist` (`None` when it does not exist) against the
/// executable that is running.
pub fn classify(document: Option<&str>, current: &Path) -> Registration {
    let Some(document) = document else {
        return Registration::Absent;
    };
    match registered_executable(document) {
        Some(registered) if same_file(Path::new(&registered), current) => Registration::Current,
        Some(registered) => Registration::Stale { registered },
        // A plist this cannot read an executable from starts nothing known.
        None => Registration::Stale {
            registered: String::new(),
        },
    }
}

// Read by the macOS and XDG migrations; Windows migrates through the registry.
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn read_bounded_regular_file(path: &Path) -> Result<Option<String>, String> {
    use std::io::Read;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > MAX_PLIST {
        return Ok(Some(String::new()));
    }
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut text = String::new();
    file.take(MAX_PLIST + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(Some(text))
}

/// [`classify`] for the file at `plist`. A file larger than [`MAX_PLIST`] is
/// reported as stale rather than read.
pub fn inspect(plist: &Path, current: &Path) -> Result<Registration, String> {
    use std::io::Read;
    let file = match std::fs::File::open(plist) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Registration::Absent)
        }
        Err(error) => return Err(format!("{}: {error}", plist.display())),
    };
    let mut text = String::new();
    file.take(MAX_PLIST + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("{}: {error}", plist.display()))?;
    if text.len() as u64 > MAX_PLIST {
        return Ok(Registration::Stale {
            registered: String::new(),
        });
    }
    Ok(classify(Some(&text), current))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartMigration {
    /// No legacy GitPulse autostart entry was found.
    Absent,
    /// Migrated enabled state (when target was absent) and removed legacy entry.
    MigratedAndRemoved,
    /// Target already existed, or the user had disabled the legacy entry in the
    /// OS startup settings (launchd `Disabled`, XDG `Hidden`/`X-GNOME-Autostart-enabled`,
    /// Windows `StartupApproved`); removed the legacy entry without enabling
    /// Waylode autostart.
    RemovedLeftover,
    /// Legacy entry belonged to something unrelated; left untouched.
    IgnoredForeign,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn looks_like_legacy_plist(doc: &str) -> bool {
    doc.contains("<string>GitPulse</string>") || doc.to_ascii_lowercase().contains("gitpulse")
}

#[cfg(any(target_os = "macos", test))]
fn is_plist_disabled(doc: &str) -> bool {
    let Some(idx) = doc.find("<key>Disabled</key>") else {
        return false;
    };
    let rest = doc[idx + "<key>Disabled</key>".len()..].trim_start();
    rest.starts_with("<true/>") || rest.starts_with("<true />")
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn looks_like_legacy_desktop(doc: &str) -> bool {
    doc.contains("Name=GitPulse") || doc.to_ascii_lowercase().contains("gitpulse")
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn is_desktop_disabled(doc: &str) -> bool {
    for line in doc.lines().map(str::trim) {
        if let Some(val) = line.strip_prefix("Hidden=") {
            if val.trim().eq_ignore_ascii_case("true") {
                return true;
            }
        }
        if let Some(val) = line.strip_prefix("X-GNOME-Autostart-enabled=") {
            if val.trim().eq_ignore_ascii_case("false") {
                return true;
            }
        }
    }
    false
}

/// Parses `reg.exe query HKCU\...\StartupApproved\Run /v <name>` output.
/// Windows marks a startup entry disabled in Task Manager / Settings with an
/// odd leading byte (`03`, `01`, ...), whereas even (`02`, `00`) is enabled.
#[cfg(any(target_os = "windows", test))]
pub fn is_windows_startup_approved_disabled(stdout: &str) -> bool {
    let Some(hex) = stdout.lines().find_map(|line| {
        let (_, rhs) = line.split_once("REG_BINARY")?;
        let trimmed = rhs.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    }) else {
        return false;
    };
    let first_two: String = hex
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(2)
        .collect();
    if first_two.len() < 2 {
        return false;
    }
    u8::from_str_radix(&first_two, 16).is_ok_and(|byte| (byte & 1) == 1)
}

#[cfg(any(not(target_os = "windows"), test))]
fn target_exists_any_case(dir: &Path, new_name: &str, ext: &str) -> bool {
    let exact = dir.join(format!("{new_name}.{ext}"));
    if exact.exists() {
        return true;
    }
    let lower = new_name.to_ascii_lowercase();
    lower != new_name && dir.join(format!("{lower}.{ext}")).exists()
}

/// Extracts the executable path from an XDG `.desktop` file's `Exec=` line.
#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
pub fn registered_desktop_executable(document: &str) -> Option<String> {
    let raw = document
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("Exec="))?
        .trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == '"' {
                break;
            } else {
                out.push(c);
            }
        }
        return (!out.is_empty()).then_some(out);
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        let end = rest.find('\'').unwrap_or(rest.len());
        let out = &rest[..end];
        return (!out.is_empty()).then_some(out.to_string());
    }
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else if c.is_whitespace() {
            break;
        } else {
            out.push(c);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Parses the executable path from `reg.exe query HKCU\...\Run /v <name>` output.
#[cfg(any(target_os = "windows", test))]
pub fn parse_windows_run_executable(stdout: &str) -> Option<String> {
    let value = stdout.lines().find_map(|line| {
        let (_, rhs) = line.split_once("REG_SZ")?;
        let trimmed = rhs.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    })?;
    if let Some(rest) = value.strip_prefix('"') {
        let end = rest.find('"').unwrap_or(rest.len());
        let out = rest[..end].trim();
        return (!out.is_empty()).then_some(out.to_string());
    }
    // Unquoted value: split at the first whitespace before flags (e.g. ` --background`).
    let exe = value
        .split_once(" --")
        .map(|(head, _)| head.trim())
        .unwrap_or_else(|| value.split_whitespace().next().unwrap_or(""));
    (!exe.is_empty()).then_some(exe.to_string())
}

/// Migrates macOS `~/Library/LaunchAgents/{GitPulse,gitpulse}.plist` -> `{name}.plist`.
#[cfg(any(target_os = "macos", test))]
pub fn migrate_macos_autostart_in(
    launch_agents_dir: &Path,
    new_name: &str,
    current_exe: &Path,
    mut enable: impl FnMut() -> Result<(), String>,
    mut bootout: impl FnMut(&Path) -> Result<(), String>,
) -> Result<AutostartMigration, String> {
    let mut outcome = AutostartMigration::Absent;
    let mut seen_canonical: Vec<std::path::PathBuf> = Vec::new();
    for legacy_name in LEGACY_AUTOSTART_NAMES {
        let legacy_plist = launch_agents_dir.join(format!("{legacy_name}.plist"));
        let Some(doc) = read_bounded_regular_file(&legacy_plist)? else {
            continue;
        };
        if let Ok(canon) = legacy_plist.canonicalize() {
            if seen_canonical.contains(&canon) {
                continue;
            }
            seen_canonical.push(canon);
        }
        if doc.is_empty() || !looks_like_legacy_plist(&doc) {
            if outcome == AutostartMigration::Absent {
                outcome = AutostartMigration::IgnoredForeign;
            }
            continue;
        }
        let disabled = is_plist_disabled(&doc);
        let step_outcome = if !disabled
            && !target_exists_any_case(launch_agents_dir, new_name, "plist")
        {
            if is_translocated(current_exe) {
                return Err("the legacy launch-at-login agent exists, but this copy runs from a translocated path".into());
            }
            enable()?;
            AutostartMigration::MigratedAndRemoved
        } else {
            AutostartMigration::RemovedLeftover
        };
        // Propagate bootout errors BEFORE removing the plist so launchd is not
        // left running an unowned job with no file on disk to unload later.
        bootout(&legacy_plist)?;
        std::fs::remove_file(&legacy_plist)
            .map_err(|e| format!("failed to remove {}: {e}", legacy_plist.display()))?;
        if outcome != AutostartMigration::MigratedAndRemoved {
            outcome = step_outcome;
        }
    }
    Ok(outcome)
}

/// Migrates Linux `~/.config/autostart/{GitPulse,gitpulse}.desktop` -> `{name}.desktop`.
#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
pub fn migrate_linux_autostart_in(
    autostart_dir: &Path,
    new_name: &str,
    mut enable: impl FnMut() -> Result<(), String>,
) -> Result<AutostartMigration, String> {
    let mut outcome = AutostartMigration::Absent;
    let mut seen_canonical: Vec<std::path::PathBuf> = Vec::new();
    for legacy_name in LEGACY_AUTOSTART_NAMES {
        let legacy_desktop = autostart_dir.join(format!("{legacy_name}.desktop"));
        let Some(doc) = read_bounded_regular_file(&legacy_desktop)? else {
            continue;
        };
        if let Ok(canon) = legacy_desktop.canonicalize() {
            if seen_canonical.contains(&canon) {
                continue;
            }
            seen_canonical.push(canon);
        }
        if doc.is_empty() || !looks_like_legacy_desktop(&doc) {
            if outcome == AutostartMigration::Absent {
                outcome = AutostartMigration::IgnoredForeign;
            }
            continue;
        }
        let disabled = is_desktop_disabled(&doc);
        let step_outcome =
            if !disabled && !target_exists_any_case(autostart_dir, new_name, "desktop") {
                enable()?;
                AutostartMigration::MigratedAndRemoved
            } else {
                AutostartMigration::RemovedLeftover
            };
        std::fs::remove_file(&legacy_desktop)
            .map_err(|e| format!("failed to remove {}: {e}", legacy_desktop.display()))?;
        if outcome != AutostartMigration::MigratedAndRemoved {
            outcome = step_outcome;
        }
    }
    Ok(outcome)
}

/// Refreshes a stale Linux XDG `.desktop` autostart entry when its `Exec=` path
/// no longer points to `current_exe`. Never creates an entry that does not exist,
/// never re-enables a disabled entry, and never registers an ephemeral AppImage
/// `/tmp/.mount_*` path.
#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
pub fn refresh_linux_autostart_in(
    autostart_dir: &Path,
    name: &str,
    current_exe: &Path,
    mut enable: impl FnMut() -> Result<(), String>,
) -> Result<Registration, String> {
    let lower = name.to_ascii_lowercase();
    let candidates: Vec<std::path::PathBuf> = if lower != name {
        vec![
            autostart_dir.join(format!("{name}.desktop")),
            autostart_dir.join(format!("{lower}.desktop")),
        ]
    } else {
        vec![autostart_dir.join(format!("{name}.desktop"))]
    };
    let mut found = None;
    for candidate in candidates {
        if let Some(doc) = read_bounded_regular_file(&candidate)? {
            found = Some(doc);
            break;
        }
    }
    let Some(doc) = found else {
        return Ok(Registration::Absent);
    };
    if is_desktop_disabled(&doc) {
        return Ok(Registration::Absent);
    }
    let refresh = |registered: String, enable: &mut dyn FnMut() -> Result<(), String>| {
        if is_appimage_mount(current_exe) {
            return Err(format!(
                "the XDG autostart entry starts {registered:?}, but this copy runs from an ephemeral AppImage mount without APPIMAGE set"
            ));
        }
        enable()?;
        Ok(Registration::Stale { registered })
    };
    match registered_desktop_executable(&doc) {
        Some(registered) if same_file(Path::new(&registered), current_exe) => {
            Ok(Registration::Current)
        }
        Some(registered) => refresh(registered, &mut enable),
        None => refresh(String::new(), &mut enable),
    }
}

/// Migrates Windows `HKCU\...\Run\{GitPulse,gitpulse}` -> `{new_name}` via `reg.exe` runner.
/// Respects disabled entries recorded in `StartupApproved\Run` (odd leading byte)
/// by cleaning up the legacy keys without re-enabling autostart.
#[cfg(any(target_os = "windows", test))]
pub fn migrate_windows_autostart_with(
    new_name: &str,
    mut enable: impl FnMut() -> Result<(), String>,
    mut reg_stdout: impl FnMut(&[&str]) -> Result<Option<String>, String>,
) -> Result<AutostartMigration, String> {
    let mut outcome = AutostartMigration::Absent;
    for legacy_name in LEGACY_AUTOSTART_NAMES {
        let legacy_present = reg_stdout(&["query", WIN_RUN_KEY, "/v", legacy_name])?.is_some();
        if !legacy_present {
            continue;
        }
        let target_present = reg_stdout(&["query", WIN_RUN_KEY, "/v", new_name])?.is_some();
        let legacy_disabled = reg_stdout(&["query", WIN_STARTUP_APPROVED_KEY, "/v", legacy_name])?
            .as_deref()
            .is_some_and(is_windows_startup_approved_disabled);
        let step_outcome = if !target_present && !legacy_disabled {
            enable()?;
            AutostartMigration::MigratedAndRemoved
        } else {
            AutostartMigration::RemovedLeftover
        };
        if reg_stdout(&["delete", WIN_RUN_KEY, "/v", legacy_name, "/f"])?.is_none() {
            return Err(format!(
                "could not delete legacy {WIN_RUN_KEY}\\{legacy_name}"
            ));
        }
        let _ = reg_stdout(&["delete", WIN_STARTUP_APPROVED_KEY, "/v", legacy_name, "/f"]);
        if outcome != AutostartMigration::MigratedAndRemoved {
            outcome = step_outcome;
        }
    }
    Ok(outcome)
}

/// Refreshes a stale Windows `HKCU\...\Run\{name}` entry when its registered
/// executable no longer matches `current_exe`.
#[cfg(any(target_os = "windows", test))]
pub fn refresh_windows_autostart_with(
    name: &str,
    current_exe: &Path,
    mut enable: impl FnMut() -> Result<(), String>,
    mut query_stdout: impl FnMut(&[&str]) -> Result<Option<String>, String>,
) -> Result<Registration, String> {
    let Some(stdout) = query_stdout(&["query", WIN_RUN_KEY, "/v", name])? else {
        return Ok(Registration::Absent);
    };
    match parse_windows_run_executable(&stdout) {
        Some(registered)
            if same_file(Path::new(&registered), current_exe)
                || registered.eq_ignore_ascii_case(&current_exe.to_string_lossy()) =>
        {
            Ok(Registration::Current)
        }
        Some(registered) => {
            enable()?;
            Ok(Registration::Stale { registered })
        }
        None => {
            enable()?;
            Ok(Registration::Stale {
                registered: String::new(),
            })
        }
    }
}

#[cfg(target_os = "macos")]
fn bootout_legacy_plist(plist: &Path) -> Result<(), String> {
    // SAFETY: geteuid has no pointers or side effects.
    let domain = format!("gui/{}", unsafe { libc::geteuid() });
    let Some(path_str) = plist.to_str() else {
        return Err(format!(
            "legacy plist path is not valid UTF-8: {}",
            plist.display()
        ));
    };
    let output = crate::engine::process::capture_command(
        "/bin/launchctl",
        &["bootout", &domain, path_str],
        None,
        std::time::Duration::from_secs(5),
        &[],
    )
    .map_err(|e| {
        format!(
            "launchctl bootout failed for {}: {}",
            plist.display(),
            e.message()
        )
    })?;
    if output.success {
        return Ok(());
    }
    let stderr = output.stderr_text();
    let stdout = output.stdout_text();
    let combined = format!("{stderr} {stdout}");
    let lower = combined.to_ascii_lowercase();
    // launchctl returns exit 3 (ESRCH) or 5 (EIO) / "Could not find service"
    // when the plist exists on disk but is not currently loaded in launchd.
    if matches!(output.status_code, 3 | 5)
        || lower.contains("could not find service")
        || lower.contains("no such process")
    {
        return Ok(());
    }
    Err(format!(
        "launchctl bootout failed for {}: {}",
        plist.display(),
        combined.trim()
    ))
}

#[cfg(target_os = "windows")]
fn run_reg_stdout(args: &[&str]) -> Result<Option<String>, String> {
    let output = crate::engine::process::capture_command(
        "reg.exe",
        args,
        None,
        std::time::Duration::from_secs(5),
        &[],
    )
    .map_err(|e| e.message().to_string())?;
    if output.success {
        Ok(Some(output.stdout_text()))
    } else {
        Ok(None)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn xdg_autostart_dir() -> Option<PathBuf> {
    crate::env_compat::xdg_base(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
        ".config",
    )
    .map(|base| base.join("autostart"))
}

/// Migrates any legacy `"GitPulse"` / `"gitpulse"` login autostart registration
/// on the current OS and refreshes a stale login autostart executable path.
pub fn migrate_and_refresh_autostart(name: &str, mut enable: impl FnMut() -> Result<(), String>) {
    #[cfg(target_os = "macos")]
    {
        if let (Some(home), Ok(current)) = (
            std::env::var_os("HOME").map(PathBuf::from),
            std::env::current_exe(),
        ) {
            let dir = home.join("Library/LaunchAgents");
            match migrate_macos_autostart_in(
                &dir,
                name,
                &current,
                &mut enable,
                bootout_legacy_plist,
            ) {
                Ok(AutostartMigration::MigratedAndRemoved) => {
                    log::info!(target: "setup", "migrated legacy GitPulse login autostart to {name}");
                }
                Ok(AutostartMigration::RemovedLeftover) => {
                    log::info!(target: "setup", "removed leftover GitPulse login autostart entry");
                }
                Ok(_) => {}
                Err(error) => {
                    log::warn!(target: "setup", "legacy login autostart migration: {error}");
                }
            }
        }
        refresh_autostart(name, enable);
    }
    #[cfg(target_os = "windows")]
    {
        match migrate_windows_autostart_with(name, &mut enable, run_reg_stdout) {
            Ok(AutostartMigration::MigratedAndRemoved) => {
                log::info!(target: "setup", "migrated legacy GitPulse Windows Run autostart to {name}");
            }
            Ok(AutostartMigration::RemovedLeftover) => {
                log::info!(target: "setup", "removed leftover or disabled GitPulse Windows Run autostart entry without re-enabling {name}");
            }
            Ok(_) => {}
            Err(error) => {
                log::warn!(target: "setup", "legacy Windows autostart migration: {error}");
            }
        }
        if let Ok(current) = std::env::current_exe() {
            match refresh_windows_autostart_with(name, &current, &mut enable, run_reg_stdout) {
                Ok(Registration::Stale { registered }) => {
                    log::warn!(target: "setup", "the Windows Run autostart entry started {registered:?}; it now starts this app");
                }
                Ok(_) => {}
                Err(error) => {
                    log::warn!(target: "setup", "Windows autostart refresh: {error}");
                }
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(dir) = xdg_autostart_dir() {
            match migrate_linux_autostart_in(&dir, name, &mut enable) {
                Ok(AutostartMigration::MigratedAndRemoved) => {
                    log::info!(target: "setup", "migrated legacy GitPulse XDG autostart to {name}");
                }
                Ok(AutostartMigration::RemovedLeftover) => {
                    log::info!(target: "setup", "removed leftover GitPulse XDG autostart entry");
                }
                Ok(_) => {}
                Err(error) => {
                    log::warn!(target: "setup", "legacy XDG autostart migration: {error}");
                }
            }
            if let Ok(raw_current) = std::env::current_exe() {
                let current = effective_linux_executable(
                    &raw_current,
                    std::env::var_os("APPIMAGE").as_deref(),
                );
                match refresh_linux_autostart_in(&dir, name, &current, &mut enable) {
                    Ok(Registration::Stale { registered }) => {
                        log::warn!(target: "setup", "the XDG autostart entry started {registered:?}; it now starts this app");
                    }
                    Ok(_) => {}
                    Err(error) => {
                        log::warn!(target: "setup", "XDG autostart refresh: {error}");
                    }
                }
            }
        }
    }
}

/// Checks both `{name}.plist` and `{lower}.plist` (deduplicated via canonical
/// path) in `launch_agents_dir`, refreshing a stale enabled plist to `current`.
#[cfg(any(target_os = "macos", test))]
pub fn refresh_macos_autostart_in(
    launch_agents_dir: &Path,
    name: &str,
    current: &Path,
    mut enable: impl FnMut() -> Result<(), String>,
) -> Result<Registration, String> {
    let lower = name.to_ascii_lowercase();
    let candidates: Vec<std::path::PathBuf> = if lower != name {
        vec![
            launch_agents_dir.join(format!("{name}.plist")),
            launch_agents_dir.join(format!("{lower}.plist")),
        ]
    } else {
        vec![launch_agents_dir.join(format!("{name}.plist"))]
    };
    let mut seen_canonical: Vec<std::path::PathBuf> = Vec::new();
    let mut saw_current = false;
    for plist in candidates {
        let Some(doc) = read_bounded_regular_file(&plist)? else {
            continue;
        };
        if let Ok(canon) = plist.canonicalize() {
            if seen_canonical.contains(&canon) {
                continue;
            }
            seen_canonical.push(canon);
        }
        if is_plist_disabled(&doc) {
            continue;
        }
        let reg = if doc.is_empty() {
            Registration::Stale {
                registered: String::new(),
            }
        } else {
            classify(Some(&doc), current)
        };
        match reg {
            Registration::Stale { registered } => {
                if is_translocated(current) {
                    return Err(format!(
                        "the launch-at-login agent starts {registered:?}, but this copy runs from a translocated path; move Waylode to Applications and reopen it"
                    ));
                }
                enable()?;
                return Ok(Registration::Stale { registered });
            }
            Registration::Current => {
                saw_current = true;
            }
            Registration::Absent => {}
        }
    }
    Ok(if saw_current {
        Registration::Current
    } else {
        Registration::Absent
    })
}

/// Re-registers the launch-at-login agent `~/Library/LaunchAgents/{name}.plist`
/// (or lowercase `{lower}.plist`) when it starts something other than the
/// running app. `enable` is the plugin's own registration, which rewrites the
/// plist from `current_exe`. Never registers a translocated path, and never
/// creates an agent the user did not ask for.
#[cfg(target_os = "macos")]
pub fn refresh_autostart(name: &str, enable: impl FnOnce() -> Result<(), String>) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let dir = home.join("Library/LaunchAgents");
    let current = match std::env::current_exe() {
        Ok(current) => current,
        Err(error) => {
            log::warn!(target: "setup", "launch-at-login check: {error}");
            return;
        }
    };
    let mut enable = Some(enable);
    match refresh_macos_autostart_in(&dir, name, &current, || {
        enable
            .take()
            .ok_or_else(|| "autostart enable already invoked".to_string())?()
    }) {
        Ok(Registration::Stale { registered }) => {
            log::warn!(target: "setup", "the launch-at-login agent started {registered:?}; it now starts this app");
        }
        Ok(_) => {}
        Err(error) => log::warn!(target: "setup", "launch-at-login check: {error}"),
    }
}

/// Feature-specific error strings for a managed macOS LaunchAgent.
///
/// Each background feature (Keep Awake backstop, closed-app repository hygiene)
/// surfaces distinct user-facing and IPC error messages so callers can tell
/// which agent failed without duplicating lifecycle logic.
#[derive(Debug, Clone, Copy)]
pub struct AgentMessages {
    /// Returned when the running executable is not inside a valid `.app` bundle.
    pub requires_app_bundle: &'static str,
    /// Returned when an existing plist is not a regular file or exceeds [`MAX_PLIST`].
    pub not_bounded_regular_file: &'static str,
    /// Returned when an existing plist does not carry a recognized ownership marker and label.
    pub foreign_plist: &'static str,
    /// Returned when `launchctl print` finds a loaded job without an owned plist on disk.
    pub foreign_service: &'static str,
    /// Returned when `launchctl bootout` returns `Ok(false)`.
    pub stop_failed: &'static str,
    /// Returned when `launchctl bootstrap` returns `Ok(false)`.
    pub load_failed: &'static str,
    /// Returned when ownership re-verification fails immediately before deleting the plist.
    pub changed_during_removal: &'static str,
    /// Returned by [`configure`] when `enable` is `true` on non-macOS targets.
    pub macos_only: &'static str,
    /// Agent phrase interpolated into [`refresh_if_stale`] error messages
    /// (for example `"the cleaner LaunchAgent"`).
    pub refresh_subject: &'static str,
    /// Returned by [`refresh_if_stale`] when a legacy pre-rename agent exists
    /// and the current app is running from an App Translocation path.
    pub legacy_translocated: &'static str,
}

/// Static descriptor for a Waylode-managed per-user macOS LaunchAgent.
///
/// Parameterizes plist rendering, bounded ownership verification, legacy label
/// retirement, and `launchctl` lifecycle operations inside this module so
/// security checks and error handling stay consistent across agents.
#[derive(Debug, Clone, Copy)]
pub struct ManagedAgentSpec {
    /// Reverse-DNS `Label` written into the plist and used as `<label>.plist`.
    pub label: &'static str,
    /// Pre-rename labels retired on every `configure` and migrated on `refresh_if_stale`.
    pub legacy_labels: &'static [&'static str],
    /// XML comment marker written into newly generated plists to prove ownership.
    pub owner_marker: &'static str,
    /// Additional pre-rename XML comment markers still accepted as owned.
    pub legacy_owner_markers: &'static [&'static str],
    /// Headless CLI flag appended after the executable in `ProgramArguments`.
    pub cli_arg: &'static str,
    /// Whether [`app_executable`] rejects Gatekeeper App Translocation paths.
    pub reject_translocated_in_executable: bool,
    /// Feature-specific error strings surfaced by lifecycle operations.
    pub messages: AgentMessages,
}

/// Builds the `launchd` property list XML for `spec` targeting `executable`.
///
/// Escapes XML metacharacters in `executable` so bundle paths containing `&`,
/// quotes, or angle brackets produce a valid plist without shell expansion.
pub fn plist_document(spec: &ManagedAgentSpec, executable: &str) -> String {
    let escaped = executable
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;");
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         {owner}\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{label}</string>\n\
         <key>ProgramArguments</key><array><string>{escaped}</string><string>{cli_arg}</string></array>\n\
         <key>StartInterval</key><integer>60</integer>\n\
         <key>RunAtLoad</key><true/>\n\
         <key>ProcessType</key><string>Background</string>\n\
         </dict></plist>\n",
        owner = spec.owner_marker,
        label = spec.label,
        cli_arg = spec.cli_arg,
    )
}

/// Validates that `path` is a regular, symlink-free executable inside an
/// installed `.app/Contents/MacOS/` bundle suitable for `spec`.
#[cfg(any(target_os = "macos", test))]
pub fn app_executable<'a>(
    spec: &ManagedAgentSpec,
    path: &'a Path,
) -> Result<&'a str, CommandError> {
    let text = path.to_str().ok_or("Application path is not UTF-8")?;
    if !path.is_absolute()
        || text.len() > 4096
        || text.chars().any(char::is_control)
        || (spec.reject_translocated_in_executable && is_translocated(path))
        || !path.parent().is_some_and(|p| p.ends_with("Contents/MacOS"))
        || !path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .is_some_and(|p| p.extension().is_some_and(|e| e == "app"))
    {
        return Err(spec.messages.requires_app_bundle.into());
    }
    crate::storage::hygiene::tree::no_symlinks(path)?;
    if !std::fs::metadata(path)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("Application executable is not a regular file".into());
    }
    Ok(text)
}

/// Verifies whether `path` is a bounded, symlink-free regular plist owned by
/// `spec` and registered under `label`. Returns `Ok(false)` when absent and an
/// error when foreign, oversized, or symlinked so third-party files are never
/// overwritten or deleted.
#[cfg(any(target_os = "macos", test))]
pub fn owned_as(spec: &ManagedAgentSpec, path: &Path, label: &str) -> Result<bool, CommandError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string().into()),
        Ok(meta) => {
            if !meta.is_file() || meta.len() > MAX_PLIST {
                return Err(spec.messages.not_bounded_regular_file.into());
            }
            crate::storage::hygiene::tree::no_symlinks(path)?;
            use std::io::Read;
            let mut text = String::new();
            std::fs::File::open(path)
                .map_err(|e| e.to_string())?
                .take(MAX_PLIST + 1)
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            let has_owner = text.contains(spec.owner_marker)
                || spec
                    .legacy_owner_markers
                    .iter()
                    .any(|marker| text.contains(marker));
            if text.len() as u64 > MAX_PLIST
                || !has_owner
                || !text.contains(&format!("<string>{label}</string>"))
            {
                return Err(spec.messages.foreign_plist.into());
            }
            Ok(true)
        }
    }
}

/// Resolves `~/Library/LaunchAgents/<label>.plist` after verifying `$HOME` is
/// absolute and contains no symlinks.
#[cfg(target_os = "macos")]
pub fn plist_location(label: &str) -> Result<PathBuf, CommandError> {
    let home = std::env::var_os("HOME").ok_or("Home directory unavailable")?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Err("Home directory must be absolute".into());
    }
    crate::storage::hygiene::tree::no_symlinks(&home)?;
    Ok(home
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist")))
}

/// Runs `/bin/launchctl` with a 5-second timeout, treating `"Could not find service"`
/// on `print` as `Ok(false)` while surfacing all other failures as errors.
#[cfg(target_os = "macos")]
pub fn launchctl(args: &[&str]) -> Result<bool, CommandError> {
    let output = crate::engine::process::capture_command(
        "/bin/launchctl",
        args,
        None,
        std::time::Duration::from_secs(5),
        &[],
    )?;
    if output.success {
        return Ok(true);
    }
    // launchctl identifies an absent service explicitly. Other failures
    // (permissions, invalid GUI domain, timeout) remain errors.
    if args.first() == Some(&"print") && output.stderr_text().contains("Could not find service") {
        return Ok(false);
    }
    Err(format!(
        "launchctl failed: {}",
        output.stderr_text().chars().take(1024).collect::<String>()
    )
    .into())
}

/// Installs (`document = Some(_)`) or removes (`document = None`) the managed
/// LaunchAgent at `path` within `domain`, preserving foreign files and foreign
/// loaded services without invoking destructive actions.
#[cfg(any(target_os = "macos", test))]
pub fn configure_at(
    spec: &ManagedAgentSpec,
    path: &Path,
    document: Option<&str>,
    domain: &str,
    mut launch: impl FnMut(&[&str]) -> Result<bool, CommandError>,
) -> Result<(), CommandError> {
    let exists = owned_as(spec, path, spec.label)?;
    if !exists && document.is_none() {
        return Ok(());
    }
    let parent = path.parent().ok_or("Missing LaunchAgent directory")?;
    for ancestor in parent.ancestors() {
        if ancestor.try_exists().map_err(|e| e.to_string())? {
            crate::storage::hygiene::tree::no_symlinks(ancestor)?;
            break;
        }
    }
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    crate::storage::hygiene::tree::no_symlinks(parent)?;

    let target = format!("{domain}/{}", spec.label);
    if launch(&["print", &target])? {
        if !exists {
            return Err(spec.messages.foreign_service.into());
        }
        if !launch(&["bootout", &target])? {
            return Err(spec.messages.stop_failed.into());
        }
    }
    if let Some(document) = document {
        devmap_query::write_atomic(path, document.as_bytes()).map_err(|e| e.to_string())?;
        if !launch(&[
            "bootstrap",
            domain,
            path.to_str().ok_or("Invalid LaunchAgent path")?,
        ])? {
            return Err(spec.messages.load_failed.into());
        }
    } else {
        if !owned_as(spec, path, spec.label)? {
            return Err(spec.messages.changed_during_removal.into());
        }
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Stops and removes the pre-rename agent registered under `legacy_label` if
/// owned by `spec`. Returns whether a legacy agent was retired, leaving any
/// foreign file untouched.
#[cfg(any(target_os = "macos", test))]
pub fn retire_legacy_at(
    spec: &ManagedAgentSpec,
    path: &Path,
    legacy_label: &str,
    domain: &str,
    mut launch: impl FnMut(&[&str]) -> Result<bool, CommandError>,
) -> Result<bool, CommandError> {
    // A file at the old name that we did not write (or cannot read) is not
    // ours to stop or remove, and is no reason to fail the new agent.
    if !owned_as(spec, path, legacy_label).unwrap_or(false) {
        return Ok(false);
    }
    let target = format!("{domain}/{legacy_label}");
    if launch(&["print", &target])? && !launch(&["bootout", &target])? {
        return Err("The pre-rename LaunchAgent could not be stopped".into());
    }
    if !owned_as(spec, path, legacy_label)? {
        return Err("The pre-rename LaunchAgent changed during removal".into());
    }
    std::fs::remove_file(path).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Whether the running executable is eligible to register `spec` on macOS.
pub fn supported(spec: &ManagedAgentSpec) -> bool {
    #[cfg(target_os = "macos")]
    {
        std::env::current_exe().is_ok_and(|p| app_executable(spec, &p).is_ok())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = spec;
        false
    }
}

/// Installs/loads (`enable = true`) or unloads/removes (`enable = false`) the
/// LaunchAgent described by `spec`, retiring any configured `legacy_labels`.
pub fn configure(spec: &ManagedAgentSpec, enable: bool) -> Result<(), CommandError> {
    #[cfg(target_os = "macos")]
    {
        let path = plist_location(spec.label)?;
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let document = if enable {
            Some(plist_document(spec, app_executable(spec, &executable)?))
        } else {
            None
        };
        // SAFETY: `geteuid` has no preconditions or side effects.
        let domain = format!("gui/{}", unsafe { libc::geteuid() });
        configure_at(spec, &path, document.as_deref(), &domain, launchctl)?;
        for legacy in spec.legacy_labels {
            retire_legacy_at(spec, &plist_location(legacy)?, legacy, &domain, launchctl)?;
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        if enable {
            Err(spec.messages.macos_only.into())
        } else {
            Ok(())
        }
    }
}

/// Refreshes an already-installed managed LaunchAgent when it points at a
/// different executable (or migrates any pre-rename legacy agent first).
/// Never creates an agent that was not previously installed, and refuses to
/// register a Gatekeeper App Translocation path.
pub fn refresh_if_stale(spec: &ManagedAgentSpec) -> Result<Registration, CommandError> {
    #[cfg(target_os = "macos")]
    {
        if !spec.legacy_labels.is_empty() {
            let has_legacy = spec.legacy_labels.iter().any(|legacy| {
                plist_location(legacy).is_ok_and(|p| owned_as(spec, &p, legacy).unwrap_or(false))
            });
            if has_legacy {
                let current = std::env::current_exe().map_err(|e| e.to_string())?;
                if is_translocated(&current) {
                    return Err(spec.messages.legacy_translocated.into());
                }
                configure(spec, true)?;
                return Ok(Registration::Current);
            }
        }
        let path = plist_location(spec.label)?;
        if !owned_as(spec, &path, spec.label)? {
            return Ok(Registration::Absent);
        }
        let current = std::env::current_exe().map_err(|e| e.to_string())?;
        let found = inspect(&path, &current)?;
        if let Registration::Stale { registered } = &found {
            if is_translocated(&current) {
                return Err(format!(
                    "{} starts {registered:?}, but this copy runs from a translocated path; move Waylode to Applications and reopen it",
                    spec.messages.refresh_subject
                )
                .into());
            }
            configure(spec, true).map_err(|error| {
                format!(
                    "{} starts {registered:?} and could not be re-registered: {}",
                    spec.messages.refresh_subject,
                    error.message()
                )
            })?;
        }
        Ok(found)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = spec;
        Ok(Registration::Absent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `path` as a quoted `Exec=` argument. Inside quotes the Desktop Entry
    /// spec reserves the double quote, backtick, dollar sign and backslash, so
    /// each is backslash-escaped, as `registered_desktop_executable` reads it
    /// back. A Windows test host's paths are full of backslashes.
    fn desktop_exec_arg(path: &Path) -> String {
        let mut quoted = String::from('"');
        for c in path.display().to_string().chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('"');
        quoted
    }

    fn plist(executable: &str) -> String {
        format!("<plist><dict><key>Label</key><string>x</string>\n<key>ProgramArguments</key><array><string>{executable}</string><string>--background</string></array></dict></plist>")
    }

    #[test]
    fn the_registered_executable_is_the_first_program_argument() {
        assert_eq!(
            registered_executable(&plist(
                "/Applications/Git &amp; Pulse.app/Contents/MacOS/gitpulse"
            ))
            .as_deref(),
            Some("/Applications/Git & Pulse.app/Contents/MacOS/gitpulse")
        );
        assert_eq!(registered_executable("<plist/>"), None);
    }

    #[test]
    fn a_stale_path_is_detected_and_a_current_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("waylode");
        std::fs::write(&current, b"x").unwrap();
        let agent = dir.path().join("agent.plist");

        assert_eq!(inspect(&agent, &current).unwrap(), Registration::Absent);

        std::fs::write(&agent, plist(current.to_str().unwrap())).unwrap();
        assert_eq!(inspect(&agent, &current).unwrap(), Registration::Current);

        // The app moved: the agent still names the old location.
        let old = dir.path().join("Old.app/Contents/MacOS/waylode");
        std::fs::write(&agent, plist(old.to_str().unwrap())).unwrap();
        assert_eq!(
            inspect(&agent, &current).unwrap(),
            Registration::Stale {
                registered: old.display().to_string()
            }
        );

        // Another install that does exist is still not the running one.
        let other = dir.path().join("other");
        std::fs::write(&other, b"y").unwrap();
        std::fs::write(&agent, plist(other.to_str().unwrap())).unwrap();
        assert!(matches!(
            inspect(&agent, &current).unwrap(),
            Registration::Stale { .. }
        ));

        std::fs::write(&agent, "not a plist").unwrap();
        assert!(matches!(
            inspect(&agent, &current).unwrap(),
            Registration::Stale { .. }
        ));
        std::fs::write(&agent, "x".repeat(MAX_PLIST as usize + 1)).unwrap();
        assert!(matches!(
            inspect(&agent, &current).unwrap(),
            Registration::Stale { .. }
        ));
    }

    #[test]
    fn a_translocated_path_is_never_registered() {
        assert!(is_translocated(Path::new(
            "/private/var/folders/x/AppTranslocation/ABC/d/Waylode.app/Contents/MacOS/waylode"
        )));
        assert!(!is_translocated(Path::new(
            "/Applications/Waylode.app/Contents/MacOS/waylode"
        )));
    }

    #[test]
    fn macos_legacy_autostart_plist_migrates_and_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("waylode");
        std::fs::write(&current, b"exe").unwrap();
        let legacy = dir.path().join("GitPulse.plist");
        std::fs::write(
            &legacy,
            "<plist><dict><key>Label</key><string>GitPulse</string><key>ProgramArguments</key><array><string>/Applications/GitPulse.app/Contents/MacOS/gitpulse</string></array></dict></plist>",
        )
        .unwrap();

        let mut enabled = false;
        let mut booted_out = false;
        let outcome = migrate_macos_autostart_in(
            dir.path(),
            "Waylode",
            &current,
            || {
                enabled = true;
                std::fs::write(dir.path().join("Waylode.plist"), "<plist/>").unwrap();
                Ok(())
            },
            |_| {
                booted_out = true;
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(outcome, AutostartMigration::MigratedAndRemoved);
        assert!(enabled);
        assert!(booted_out);
        assert!(!legacy.exists());
        assert!(dir.path().join("Waylode.plist").exists());

        // Second run is a no-op.
        assert_eq!(
            migrate_macos_autostart_in(
                dir.path(),
                "Waylode",
                &current,
                || panic!("already migrated"),
                |_| panic!("already removed"),
            )
            .unwrap(),
            AutostartMigration::Absent
        );
    }

    #[test]
    fn linux_legacy_autostart_desktop_migrates_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("GitPulse.desktop");
        std::fs::write(
            &legacy,
            "[Desktop Entry]\nType=Application\nName=GitPulse\nExec=/usr/bin/gitpulse --background\n",
        )
        .unwrap();

        let mut enabled = false;
        let outcome = migrate_linux_autostart_in(dir.path(), "Waylode", || {
            enabled = true;
            std::fs::write(
                dir.path().join("Waylode.desktop"),
                "[Desktop Entry]\nName=Waylode\n",
            )
            .unwrap();
            Ok(())
        })
        .unwrap();

        assert_eq!(outcome, AutostartMigration::MigratedAndRemoved);
        assert!(enabled);
        assert!(!legacy.exists());
        assert!(dir.path().join("Waylode.desktop").exists());
    }

    #[test]
    fn windows_legacy_run_value_migrates_and_deletes_old_key() {
        use std::collections::BTreeSet;

        let mut run_values = BTreeSet::from(["GitPulse".to_string()]);
        let mut approved = BTreeSet::from(["GitPulse".to_string()]);
        let mut enabled = false;

        let outcome = migrate_windows_autostart_with(
            "Waylode",
            || {
                enabled = true;
                Ok(())
            },
            |args| match args {
                ["query", key, "/v", val] if *key == WIN_RUN_KEY => {
                    Ok(run_values.contains(*val).then(|| "REG_SZ    x".to_string()))
                }
                ["query", key, "/v", val] if *key == WIN_STARTUP_APPROVED_KEY => Ok(approved
                    .contains(*val)
                    .then(|| "    GitPulse    REG_BINARY    020000000000000000000000".to_string())),
                ["delete", key, "/v", val, "/f"] if *key == WIN_RUN_KEY => {
                    Ok(run_values.remove(*val).then(String::new))
                }
                ["delete", key, "/v", val, "/f"] if *key == WIN_STARTUP_APPROVED_KEY => {
                    Ok(approved.remove(*val).then(String::new))
                }
                other => panic!("unexpected reg args: {other:?}"),
            },
        )
        .unwrap();

        assert_eq!(outcome, AutostartMigration::MigratedAndRemoved);
        assert!(enabled);
        assert!(!run_values.contains("GitPulse"));
        assert!(!approved.contains("GitPulse"));
    }

    #[test]
    fn macos_and_linux_migrations_handle_lowercase_package_names_and_bootout_errors() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("waylode");
        std::fs::write(&current, b"exe").unwrap();

        // Lowercase package-name plist (`gitpulse.plist`) is detected on
        // case-sensitive filesystems, and bootout failure preserves the plist.
        let legacy_plist = dir.path().join("gitpulse.plist");
        std::fs::write(
            &legacy_plist,
            "<plist><dict><key>Label</key><string>gitpulse</string><key>ProgramArguments</key><array><string>/Applications/GitPulse.app/Contents/MacOS/gitpulse</string></array></dict></plist>",
        )
        .unwrap();
        let err = migrate_macos_autostart_in(
            dir.path(),
            "waylode",
            &current,
            || {
                std::fs::write(dir.path().join("waylode.plist"), "<plist/>").unwrap();
                Ok(())
            },
            |_| Err("launchctl permission denied".into()),
        )
        .unwrap_err();
        assert!(err.contains("permission denied"));
        assert!(
            legacy_plist.exists(),
            "legacy plist must stay on disk if bootout failed"
        );

        // Retrying after bootout succeeds removes the leftover legacy plist.
        let outcome = migrate_macos_autostart_in(
            dir.path(),
            "waylode",
            &current,
            || panic!("target already exists"),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(outcome, AutostartMigration::RemovedLeftover);
        assert!(!legacy_plist.exists());

        // Linux lowercase `gitpulse.desktop` migrates and stale Exec= refreshes.
        let xdg = tempfile::tempdir().unwrap();
        let legacy_desktop = xdg.path().join("gitpulse.desktop");
        std::fs::write(
            &legacy_desktop,
            "[Desktop Entry]\nType=Application\nName=gitpulse\nExec=/opt/old/gitpulse --background\n",
        )
        .unwrap();
        let mut enabled = false;
        let outcome = migrate_linux_autostart_in(xdg.path(), "waylode", || {
            enabled = true;
            std::fs::write(
                xdg.path().join("waylode.desktop"),
                "[Desktop Entry]\nName=waylode\nExec=\"/old/waylode\" --background\n",
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(outcome, AutostartMigration::MigratedAndRemoved);
        assert!(enabled);
        assert!(!legacy_desktop.exists());

        let mut refreshed = false;
        let reg = refresh_linux_autostart_in(xdg.path(), "waylode", &current, || {
            refreshed = true;
            std::fs::write(
                xdg.path().join("waylode.desktop"),
                format!(
                    "[Desktop Entry]\nName=waylode\nExec={} --background\n",
                    desktop_exec_arg(&current)
                ),
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        assert!(matches!(reg, Registration::Stale { .. }));
        assert!(refreshed);
        let reg_after = refresh_linux_autostart_in(xdg.path(), "waylode", &current, || {
            panic!("already current")
        })
        .unwrap();
        assert_eq!(reg_after, Registration::Current);
    }

    #[test]
    fn windows_refresh_and_lowercase_legacy_run_value_work() {
        use std::collections::BTreeSet;

        let mut run_values = BTreeSet::from(["gitpulse".to_string()]);
        let mut enabled = false;
        let outcome = migrate_windows_autostart_with(
            "waylode",
            || {
                enabled = true;
                Ok(())
            },
            |args| match args {
                ["query", key, "/v", val] if *key == WIN_RUN_KEY => {
                    Ok(run_values.contains(*val).then(|| "REG_SZ    x".to_string()))
                }
                ["query", key, "/v", _] if *key == WIN_STARTUP_APPROVED_KEY => Ok(None),
                ["delete", key, "/v", val, "/f"] if *key == WIN_RUN_KEY => {
                    Ok(run_values.remove(*val).then(String::new))
                }
                ["delete", key, "/v", _, "/f"] if *key == WIN_STARTUP_APPROVED_KEY => Ok(None),
                other => panic!("unexpected reg args: {other:?}"),
            },
        )
        .unwrap();
        assert_eq!(outcome, AutostartMigration::MigratedAndRemoved);
        assert!(enabled);
        assert!(run_values.is_empty());

        let mut refreshed = false;
        let current = Path::new(r"C:\Program Files\Waylode\waylode.exe");
        let stale_stdout = "HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\r\n    waylode    REG_SZ    \"C:\\Users\\a\\AppData\\Local\\Waylode\\waylode.exe\" --background\r\n";
        let reg = refresh_windows_autostart_with(
            "waylode",
            current,
            || {
                refreshed = true;
                Ok(())
            },
            |_| Ok(Some(stale_stdout.to_string())),
        )
        .unwrap();
        assert!(matches!(reg, Registration::Stale { .. }));
        assert!(refreshed);

        let current_stdout = "HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\r\n    waylode    REG_SZ    \"C:\\Program Files\\Waylode\\waylode.exe\" --background\r\n";
        let reg2 = refresh_windows_autostart_with(
            "waylode",
            current,
            || panic!("already current"),
            |_| Ok(Some(current_stdout.to_string())),
        )
        .unwrap();
        assert_eq!(reg2, Registration::Current);
    }

    #[test]
    fn disabled_legacy_autostart_entries_are_cleaned_without_reenabling() {
        // macOS: `<key>Disabled</key><true/>` cleans legacy plist without calling enable().
        let mac_dir = tempfile::tempdir().unwrap();
        let current = mac_dir.path().join("waylode");
        std::fs::write(&current, b"exe").unwrap();
        let legacy_plist = mac_dir.path().join("GitPulse.plist");
        std::fs::write(
            &legacy_plist,
            "<plist><dict><key>Label</key><string>GitPulse</string><key>Disabled</key><true/><key>ProgramArguments</key><array><string>/Applications/GitPulse.app/Contents/MacOS/gitpulse</string></array></dict></plist>",
        )
        .unwrap();
        let mut booted_out = false;
        let outcome = migrate_macos_autostart_in(
            mac_dir.path(),
            "Waylode",
            &current,
            || panic!("must not re-enable disabled macOS legacy plist"),
            |_| {
                booted_out = true;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(outcome, AutostartMigration::RemovedLeftover);
        assert!(booted_out);
        assert!(!legacy_plist.exists());

        // Linux: Hidden=true and X-GNOME-Autostart-enabled=false clean without enable().
        for marker in ["Hidden=true", "X-GNOME-Autostart-enabled=false"] {
            let xdg = tempfile::tempdir().unwrap();
            let legacy = xdg.path().join("GitPulse.desktop");
            std::fs::write(
                &legacy,
                format!(
                    "[Desktop Entry]\nType=Application\nName=GitPulse\nExec=/usr/bin/gitpulse\n{marker}\n"
                ),
            )
            .unwrap();
            let outcome = migrate_linux_autostart_in(xdg.path(), "Waylode", || {
                panic!("must not re-enable disabled Linux legacy desktop ({marker})")
            })
            .unwrap();
            assert_eq!(outcome, AutostartMigration::RemovedLeftover);
            assert!(!legacy.exists());
        }

        // Windows: StartupApproved\Run odd leading byte (`03...`) cleans without enable().
        use std::collections::BTreeSet;
        let mut run_values = BTreeSet::from(["GitPulse".to_string()]);
        let mut approved = BTreeSet::from(["GitPulse".to_string()]);
        let outcome = migrate_windows_autostart_with(
            "Waylode",
            || panic!("must not re-enable disabled Windows StartupApproved entry"),
            |args| match args {
                ["query", key, "/v", val] if *key == WIN_RUN_KEY => {
                    Ok(run_values.contains(*val).then(|| "REG_SZ    x".to_string()))
                }
                ["query", key, "/v", val] if *key == WIN_STARTUP_APPROVED_KEY => Ok(approved
                    .contains(*val)
                    .then(|| "    GitPulse    REG_BINARY    030000001234567800000000".to_string())),
                ["delete", key, "/v", val, "/f"] if *key == WIN_RUN_KEY => {
                    Ok(run_values.remove(*val).then(String::new))
                }
                ["delete", key, "/v", val, "/f"] if *key == WIN_STARTUP_APPROVED_KEY => {
                    Ok(approved.remove(*val).then(String::new))
                }
                other => panic!("unexpected reg args: {other:?}"),
            },
        )
        .unwrap();
        assert_eq!(outcome, AutostartMigration::RemovedLeftover);
        assert!(run_values.is_empty());
        assert!(approved.is_empty());
        assert!(is_windows_startup_approved_disabled(
            "    GitPulse    REG_BINARY    030000000000000000000000"
        ));
        assert!(!is_windows_startup_approved_disabled(
            "    GitPulse    REG_BINARY    020000000000000000000000"
        ));
    }

    #[test]
    fn macos_refresh_checks_lowercase_plist_and_linux_handles_appimage_paths() {
        // macOS refresh inspects lowercase `waylode.plist` when invoked with `"Waylode"`.
        let mac_dir = tempfile::tempdir().unwrap();
        let current = mac_dir.path().join("waylode");
        std::fs::write(&current, b"exe").unwrap();
        let lower_plist = mac_dir.path().join("waylode.plist");
        std::fs::write(&lower_plist, plist("/Old.app/Contents/MacOS/waylode")).unwrap();
        let mut refreshed = false;
        let reg = refresh_macos_autostart_in(mac_dir.path(), "Waylode", &current, || {
            refreshed = true;
            std::fs::write(&lower_plist, plist(current.to_str().unwrap())).unwrap();
            Ok(())
        })
        .unwrap();
        assert!(matches!(reg, Registration::Stale { .. }));
        assert!(refreshed);
        assert_eq!(
            refresh_macos_autostart_in(mac_dir.path(), "Waylode", &current, || {
                panic!("already current")
            })
            .unwrap(),
            Registration::Current
        );

        // AppImage helpers: ephemeral mount detection & $APPIMAGE override.
        let mount_exe = Path::new("/tmp/.mount_WaylodAbC123/usr/bin/waylode");
        assert!(is_appimage_mount(mount_exe));
        assert!(is_ephemeral_mount(mount_exe));
        assert!(!is_appimage_mount(Path::new("/usr/bin/waylode")));

        let xdg = tempfile::tempdir().unwrap();
        let appimage_file = xdg.path().join("Waylode.AppImage");
        std::fs::write(&appimage_file, b"img").unwrap();
        let effective = effective_linux_executable(mount_exe, Some(appimage_file.as_os_str()));
        assert_eq!(effective, appimage_file);

        // When Exec= already matches $APPIMAGE, refresh treats it as Current.
        std::fs::write(
            xdg.path().join("Waylode.desktop"),
            format!(
                "[Desktop Entry]\nName=Waylode\nExec={} --background\n",
                desktop_exec_arg(&appimage_file)
            ),
        )
        .unwrap();
        assert_eq!(
            refresh_linux_autostart_in(xdg.path(), "Waylode", &effective, || {
                panic!("AppImage Exec= already matches $APPIMAGE")
            })
            .unwrap(),
            Registration::Current
        );

        // Without $APPIMAGE, refreshing a stale desktop entry against `/tmp/.mount_*` fails closed.
        let err = refresh_linux_autostart_in(xdg.path(), "Waylode", mount_exe, || {
            panic!("must not write ephemeral AppImage mount into Exec=")
        })
        .unwrap_err();
        assert!(err.contains("AppImage"), "{err}");
    }

    /// Ported from the Primary train's StartupApproved tests onto the
    /// `Option<String>` reg runner: a Task-Manager-disabled legacy entry is
    /// cleaned up and never re-enabled.
    #[test]
    fn windows_task_manager_disabled_autostart_is_preserved_not_re_enabled() {
        use std::collections::BTreeSet;

        let mut run_values = BTreeSet::from(["GitPulse".to_string()]);
        let mut approved = BTreeSet::from(["GitPulse".to_string()]);
        let mut enabled = false;
        let disabled_stdout = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run\r\n    GitPulse    REG_BINARY    030000001122334455667788\r\n";

        let outcome = migrate_windows_autostart_with(
            "Waylode",
            || {
                enabled = true;
                Ok(())
            },
            |args| match args {
                ["query", key, "/v", val] if *key == WIN_RUN_KEY => {
                    Ok(run_values.contains(*val).then(|| "REG_SZ    x".to_string()))
                }
                ["query", key, "/v", val] if *key == WIN_STARTUP_APPROVED_KEY => {
                    Ok(approved.contains(*val).then(|| disabled_stdout.to_string()))
                }
                ["delete", key, "/v", val, "/f"] if *key == WIN_RUN_KEY => {
                    Ok(run_values.remove(*val).then(String::new))
                }
                ["delete", key, "/v", val, "/f"] if *key == WIN_STARTUP_APPROVED_KEY => {
                    Ok(approved.remove(*val).then(String::new))
                }
                other => panic!("unexpected reg args: {other:?}"),
            },
        )
        .unwrap();

        assert_eq!(outcome, AutostartMigration::RemovedLeftover);
        assert!(
            !enabled,
            "Task-Manager-disabled autostart must stay disabled"
        );
        assert!(!run_values.contains("GitPulse"));
        assert!(!approved.contains("GitPulse"));
    }

    #[test]
    fn windows_startup_approved_enabled_byte_still_migrates() {
        use std::collections::BTreeSet;

        let mut run_values = BTreeSet::from(["GitPulse".to_string()]);
        let mut approved = BTreeSet::from(["GitPulse".to_string()]);
        let mut enabled = false;
        let enabled_stdout = "    GitPulse    REG_BINARY    020000000000000000000000\n";

        let outcome = migrate_windows_autostart_with(
            "Waylode",
            || {
                enabled = true;
                Ok(())
            },
            |args| match args {
                ["query", key, "/v", val] if *key == WIN_RUN_KEY => {
                    Ok(run_values.contains(*val).then(|| "REG_SZ    x".to_string()))
                }
                ["query", key, "/v", val] if *key == WIN_STARTUP_APPROVED_KEY => {
                    Ok(approved.contains(*val).then(|| enabled_stdout.to_string()))
                }
                ["delete", key, "/v", val, "/f"] if *key == WIN_RUN_KEY => {
                    Ok(run_values.remove(*val).then(String::new))
                }
                ["delete", key, "/v", val, "/f"] if *key == WIN_STARTUP_APPROVED_KEY => {
                    Ok(approved.remove(*val).then(String::new))
                }
                other => panic!("unexpected reg args: {other:?}"),
            },
        )
        .unwrap();

        assert_eq!(outcome, AutostartMigration::MigratedAndRemoved);
        assert!(enabled);
        assert!(!run_values.contains("GitPulse"));
        assert!(!approved.contains("GitPulse"));
    }

    #[test]
    fn parse_startup_approved_binary_flags() {
        for (stdout, disabled) in [
            (
                "    GitPulse    REG_BINARY    03000000AABBCCDDEEFF0011\r\n",
                true,
            ),
            (
                "    GitPulse    REG_BINARY    07000000AABBCCDDEEFF0011\r\n",
                true,
            ),
            (
                "    GitPulse    REG_BINARY    020000000000000000000000\r\n",
                false,
            ),
            (
                "    GitPulse    REG_BINARY    060000000000000000000000\r\n",
                false,
            ),
            ("", false),
        ] {
            assert_eq!(
                is_windows_startup_approved_disabled(stdout),
                disabled,
                "{stdout:?}"
            );
        }
    }

    const TEST_MESSAGES: AgentMessages = AgentMessages {
        requires_app_bundle: "Test agent requires an installed macOS application bundle",
        not_bounded_regular_file: "Test LaunchAgent is not a bounded regular file",
        foreign_plist: "Existing LaunchAgent is not owned by Test; preserved it",
        foreign_service: "A foreign service uses the test label; preserved it",
        stop_failed: "Test LaunchAgent could not be stopped",
        load_failed: "Test LaunchAgent could not be loaded",
        changed_during_removal: "Test LaunchAgent changed during removal",
        macos_only: "Test agent is supported only on macOS",
        refresh_subject: "the test LaunchAgent",
        legacy_translocated: "the pre-rename test LaunchAgent is still registered, but this copy runs from a translocated path; move Waylode to Applications and reopen it",
    };

    const TEST_SPEC: ManagedAgentSpec = ManagedAgentSpec {
        label: "dev.vbcr.waylode.test",
        legacy_labels: &["dev.vbcr.gitpulse.test"],
        owner_marker: "<!-- Waylode test agent v1 -->",
        legacy_owner_markers: &["<!-- GitPulse test agent v1 -->"],
        cli_arg: "--test-agent",
        reject_translocated_in_executable: true,
        messages: TEST_MESSAGES,
    };

    #[test]
    fn managed_agent_plist_document_escapes_xml_and_embeds_spec_fields() {
        let xml = plist_document(
            &TEST_SPEC,
            "/Applications/A & <B> \"C\" 'D'.app/Contents/MacOS/waylode",
        );
        assert!(xml.contains(TEST_SPEC.owner_marker));
        assert!(xml.contains("<key>Label</key><string>dev.vbcr.waylode.test</string>"));
        assert!(xml.contains("A &amp; &lt;B&gt; &quot;C&quot; &apos;D&apos;"));
        assert!(xml.contains("<string>--test-agent</string>"));
        assert!(xml.contains("<key>StartInterval</key><integer>60</integer>"));
        assert!(xml.contains("<key>RunAtLoad</key><true/>"));
        assert!(xml.contains("<key>ProcessType</key><string>Background</string>"));
        assert!(!xml.contains("KeepAlive"));
    }

    #[test]
    fn managed_agent_owned_as_checks_bounds_markers_and_labels() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        let path = root.join("agent.plist");

        assert!(!owned_as(&TEST_SPEC, &path, TEST_SPEC.label).unwrap());

        std::fs::write(
            &path,
            plist_document(
                &TEST_SPEC,
                "/Applications/Waylode.app/Contents/MacOS/waylode",
            ),
        )
        .unwrap();
        assert!(owned_as(&TEST_SPEC, &path, TEST_SPEC.label).unwrap());
        assert_eq!(
            owned_as(&TEST_SPEC, &path, "other.label")
                .unwrap_err()
                .message(),
            TEST_SPEC.messages.foreign_plist
        );

        let legacy_doc = plist_document(
            &TEST_SPEC,
            "/Applications/Waylode.app/Contents/MacOS/waylode",
        )
        .replace(TEST_SPEC.owner_marker, TEST_SPEC.legacy_owner_markers[0])
        .replace(TEST_SPEC.label, TEST_SPEC.legacy_labels[0]);
        std::fs::write(&path, legacy_doc).unwrap();
        assert!(owned_as(&TEST_SPEC, &path, TEST_SPEC.legacy_labels[0]).unwrap());

        std::fs::write(&path, "foreign").unwrap();
        assert_eq!(
            owned_as(&TEST_SPEC, &path, TEST_SPEC.label)
                .unwrap_err()
                .message(),
            TEST_SPEC.messages.foreign_plist
        );

        std::fs::write(&path, "x".repeat(MAX_PLIST as usize + 1)).unwrap();
        assert_eq!(
            owned_as(&TEST_SPEC, &path, TEST_SPEC.label)
                .unwrap_err()
                .message(),
            TEST_SPEC.messages.not_bounded_regular_file
        );

        #[cfg(unix)]
        {
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(root.join("target"), &path).unwrap();
            assert_eq!(
                owned_as(&TEST_SPEC, &path, TEST_SPEC.label)
                    .unwrap_err()
                    .message(),
                TEST_SPEC.messages.not_bounded_regular_file
            );
        }
    }

    #[test]
    fn managed_agent_configure_at_enforces_side_effect_order_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        let path = root.join("LaunchAgents/dev.vbcr.waylode.test.plist");
        let doc = plist_document(
            &TEST_SPEC,
            "/Applications/Waylode.app/Contents/MacOS/waylode",
        );

        // Foreign loaded service when plist is absent is rejected before writing.
        assert_eq!(
            configure_at(&TEST_SPEC, &path, Some(&doc), "gui/1", |_| Ok(true))
                .unwrap_err()
                .message(),
            TEST_SPEC.messages.foreign_service
        );
        assert!(!path.exists());

        // Fresh install: print -> bootstrap.
        let mut calls = Vec::new();
        configure_at(&TEST_SPEC, &path, Some(&doc), "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(args[0] != "print")
        })
        .unwrap();
        assert_eq!(calls, ["print", "bootstrap"]);
        assert!(owned_as(&TEST_SPEC, &path, TEST_SPEC.label).unwrap());

        // Update while loaded: print -> bootout -> bootstrap.
        calls.clear();
        configure_at(&TEST_SPEC, &path, Some(&doc), "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(true)
        })
        .unwrap();
        assert_eq!(calls, ["print", "bootout", "bootstrap"]);

        // Bootout returning Ok(false) surfaces stop_failed.
        assert_eq!(
            configure_at(&TEST_SPEC, &path, Some(&doc), "gui/1", |args| {
                Ok(args[0] != "bootout")
            })
            .unwrap_err()
            .message(),
            TEST_SPEC.messages.stop_failed
        );

        // Bootstrap returning Ok(false) surfaces load_failed.
        assert_eq!(
            configure_at(&TEST_SPEC, &path, Some(&doc), "gui/1", |args| {
                Ok(args[0] != "bootstrap")
            })
            .unwrap_err()
            .message(),
            TEST_SPEC.messages.load_failed
        );

        // Uninstall: print -> bootout -> remove.
        calls.clear();
        configure_at(&TEST_SPEC, &path, None, "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(true)
        })
        .unwrap();
        assert_eq!(calls, ["print", "bootout"]);
        assert!(!path.exists());

        // Uninstall when already absent is a no-op without invoking launchctl.
        configure_at(&TEST_SPEC, &path, None, "gui/1", |_| {
            panic!("already absent")
        })
        .unwrap();
    }

    #[test]
    fn managed_agent_retire_legacy_at_stops_and_removes_owned_legacy_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = TEST_SPEC.legacy_labels[0];
        let legacy_doc = plist_document(&TEST_SPEC, "app")
            .replace(TEST_SPEC.owner_marker, TEST_SPEC.legacy_owner_markers[0])
            .replace(TEST_SPEC.label, legacy_label);

        std::fs::write(&path, "foreign").unwrap();
        assert!(
            !retire_legacy_at(&TEST_SPEC, &path, legacy_label, "gui/1", |_| {
                panic!("foreign file must not invoke launchctl")
            })
            .unwrap()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "foreign");

        std::fs::write(&path, &legacy_doc).unwrap();
        assert_eq!(
            retire_legacy_at(&TEST_SPEC, &path, legacy_label, "gui/1", |args| {
                Ok(args[0] != "bootout")
            })
            .unwrap_err()
            .message(),
            "The pre-rename LaunchAgent could not be stopped"
        );
        assert!(path.exists());

        let mut calls = Vec::new();
        assert!(
            retire_legacy_at(&TEST_SPEC, &path, legacy_label, "gui/1", |args| {
                calls.push(args.join(" "));
                Ok(true)
            })
            .unwrap()
        );
        assert_eq!(
            calls,
            [
                format!("print gui/1/{legacy_label}"),
                format!("bootout gui/1/{legacy_label}"),
            ]
        );
        assert!(!path.exists());
    }

    #[test]
    fn managed_agent_app_executable_respects_reject_translocated_flag() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(dir.path()).unwrap();

        let installed = root.join("Waylode.app/Contents/MacOS/waylode");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, b"bin").unwrap();

        let translocated = root.join("AppTranslocation/ABC/d/Waylode.app/Contents/MacOS/waylode");
        std::fs::create_dir_all(translocated.parent().unwrap()).unwrap();
        std::fs::write(&translocated, b"bin").unwrap();

        let reject_spec = ManagedAgentSpec {
            reject_translocated_in_executable: true,
            ..TEST_SPEC
        };
        let allow_spec = ManagedAgentSpec {
            reject_translocated_in_executable: false,
            ..TEST_SPEC
        };

        assert_eq!(
            app_executable(&reject_spec, &installed).unwrap(),
            installed.to_str().unwrap()
        );
        assert_eq!(
            app_executable(&allow_spec, &installed).unwrap(),
            installed.to_str().unwrap()
        );

        assert_eq!(
            app_executable(&reject_spec, &translocated)
                .unwrap_err()
                .message(),
            TEST_SPEC.messages.requires_app_bundle
        );
        assert_eq!(
            app_executable(&allow_spec, &translocated).unwrap(),
            translocated.to_str().unwrap()
        );

        assert_eq!(
            app_executable(&reject_spec, Path::new("/tmp/waylode"))
                .unwrap_err()
                .message(),
            TEST_SPEC.messages.requires_app_bundle
        );
        assert_eq!(
            app_executable(&allow_spec, Path::new("/tmp/waylode"))
                .unwrap_err()
                .message(),
            TEST_SPEC.messages.requires_app_bundle
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn managed_agent_configure_returns_macos_only_message_on_non_macos() {
        assert_eq!(
            configure(&TEST_SPEC, true).unwrap_err().message(),
            TEST_SPEC.messages.macos_only
        );
        assert!(configure(&TEST_SPEC, false).is_ok());
    }
}
