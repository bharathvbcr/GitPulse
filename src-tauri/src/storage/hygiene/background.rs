// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Optional per-user native OS scheduler registration across macOS (`launchd`),
//! Linux (`systemd --user`), and Windows (Task Scheduler via `schtasks`).
//!
//! No shell wrappers, privileged jobs, UAC elevation, or keep-alive daemons.
//! Registration is a host concern; DevCouncil's policy stays portable.
use crate::ipc_error::CommandError;
use std::path::Path;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Shared executable validation & XML escaping
// ---------------------------------------------------------------------------

/// Validates common security properties for any scheduled executable:
/// UTF-8, absolute path, bounded length, no control characters, no symlinks
/// along any path component, and a regular file on disk.
#[cfg(any(target_os = "linux", target_os = "windows", test))]
fn validate_executable_common(path: &Path) -> Result<&str, CommandError> {
    let text = path.to_str().ok_or("Application path is not UTF-8")?;
    if !path.is_absolute() || text.len() > 4096 || text.chars().any(char::is_control) {
        return Err("Application executable path must be a valid absolute path".into());
    }
    super::tree::no_symlinks(path)?;
    if !std::fs::metadata(path)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("Application executable is not a regular file".into());
    }
    Ok(text)
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Checks that no existing ancestor of `dir` is a symlink, creates `dir`, and
/// verifies `dir` itself has no symlinks.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
fn ensure_safe_dir(dir: &Path) -> Result<(), CommandError> {
    for ancestor in dir.ancestors() {
        if ancestor.try_exists().map_err(|e| e.to_string())? {
            super::tree::no_symlinks(ancestor)?;
            break;
        }
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    super::tree::no_symlinks(dir)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// macOS launchd backend
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "macos", test))]
const LABEL: &str = "dev.vbcr.waylode.hygiene";
/// Labels before the Waylode rename. An agent still registered under either
/// would start the cleaner beside the new one, so both are retired when the
/// new agent is written, and on every disable.
#[cfg(any(target_os = "macos", test))]
const LEGACY_LABELS: [&str; 2] = ["dev.vbcr.gitpulse.hygiene", "com.gitpulse.hygiene"];
#[cfg(any(target_os = "macos", test))]
const OWNER: &str = "<!-- Waylode repository hygiene v1 -->";
#[cfg(any(target_os = "macos", test))]
const LEGACY_OWNER: &str = "<!-- GitPulse repository hygiene v1 -->";

/// Explicit opt-in for scheduling a standalone macOS CLI binary outside an
/// installed `.app` bundle.
#[cfg(any(target_os = "macos", test))]
const MACOS_STANDALONE_OPT_IN_ENV: &str = "WAYLODE_ALLOW_STANDALONE_SCHEDULER";

#[cfg(any(target_os = "macos", test))]
fn macos_standalone_opt_in() -> bool {
    std::env::var_os(MACOS_STANDALONE_OPT_IN_ENV)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

#[cfg(any(target_os = "macos", test))]
fn validate_macos_executable(path: &Path, allow_standalone: bool) -> Result<&str, CommandError> {
    let text = path.to_str().ok_or("Application path is not UTF-8")?;
    let in_app_bundle = path.parent().is_some_and(|p| p.ends_with("Contents/MacOS"))
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .is_some_and(|p| p.extension().is_some_and(|e| e == "app"));
    if !path.is_absolute()
        || text.len() > 4096
        || text.chars().any(char::is_control)
        || (!allow_standalone && !in_app_bundle)
    {
        return Err("Closed-app scheduling requires an installed macOS application bundle".into());
    }
    super::tree::no_symlinks(path)?;
    if !std::fs::metadata(path)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("Application executable is not a regular file".into());
    }
    Ok(text)
}

#[cfg(any(target_os = "macos", test))]
fn app_executable(path: &Path) -> Result<&str, CommandError> {
    validate_macos_executable(path, macos_standalone_opt_in())
}

#[cfg(any(target_os = "macos", test))]
fn plist(executable: &str) -> String {
    let escaped = xml_escape(executable);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{OWNER}\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{LABEL}</string>\n<key>ProgramArguments</key><array><string>{escaped}</string><string>--cleaner-due</string></array>\n<key>StartInterval</key><integer>60</integer>\n<key>RunAtLoad</key><true/>\n<key>ProcessType</key><string>Background</string>\n</dict></plist>\n"
    )
}

#[cfg(any(target_os = "macos", test))]
fn owned(path: &Path) -> Result<bool, CommandError> {
    owned_as(path, LABEL)
}

#[cfg(any(target_os = "macos", test))]
fn owned_as(path: &Path, label: &str) -> Result<bool, CommandError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string().into()),
        Ok(meta) => {
            if !meta.is_file() || meta.len() > 16384 {
                return Err("LaunchAgent is not a bounded regular file".into());
            }
            super::tree::no_symlinks(path)?;
            use std::io::Read;
            let mut text = String::new();
            std::fs::File::open(path)
                .map_err(|e| e.to_string())?
                .take(16385)
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            let has_owner = text.contains(OWNER) || text.contains(LEGACY_OWNER);
            if text.len() > 16384
                || !has_owner
                || !text.contains(&format!("<string>{label}</string>"))
            {
                return Err("Existing LaunchAgent is not owned by Waylode; preserved it".into());
            }
            Ok(true)
        }
    }
}

#[cfg(target_os = "macos")]
fn location() -> Result<PathBuf, CommandError> {
    location_of(LABEL)
}

#[cfg(target_os = "macos")]
fn location_of(label: &str) -> Result<PathBuf, CommandError> {
    let home = std::env::var_os("HOME").ok_or("Home directory unavailable")?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Err("Home directory must be absolute".into());
    }
    super::tree::no_symlinks(&home)?;
    Ok(home
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist")))
}

/// Stops and removes the agent registered under `legacy_label`, if Waylode/GitPulse
/// wrote it. Returns whether there was one. Same rules as [`configure_at`]:
/// a file that is not ours is preserved.
#[cfg(any(target_os = "macos", test))]
fn retire_legacy_at(
    path: &Path,
    legacy_label: &str,
    domain: &str,
    mut launch: impl FnMut(&[&str]) -> Result<bool, CommandError>,
) -> Result<bool, CommandError> {
    // A file at the old name that we did not write (or cannot read) is not
    // ours to stop or remove, and is no reason to fail the new agent.
    if !owned_as(path, legacy_label).unwrap_or(false) {
        return Ok(false);
    }
    let target = format!("{domain}/{legacy_label}");
    if launch(&["print", &target])? && !launch(&["bootout", &target])? {
        return Err("The pre-rename LaunchAgent could not be stopped".into());
    }
    if !owned_as(path, legacy_label)? {
        return Err("The pre-rename LaunchAgent changed during removal".into());
    }
    std::fs::remove_file(path).map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(target_os = "macos")]
fn launchctl(args: &[&str]) -> Result<bool, CommandError> {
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

/// Re-registers the cleaner when its LaunchAgent starts something other than
/// the running app (moved, translocated, replaced), and says why when it does
/// not. Returns what it found. An absent agent is left absent: registering is
/// the user's choice in Settings.
#[cfg(target_os = "macos")]
pub fn refresh_if_stale() -> Result<crate::desktop::launch_agent::Registration, CommandError> {
    use crate::desktop::launch_agent::{inspect, is_translocated, Registration};
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    // An agent from before the rename means the user turned closed-app
    // cleaning on: write the new one first, then retire the old ones, so a
    // failure leaves the cleaner running and never off.
    let has_legacy = LEGACY_LABELS
        .iter()
        .any(|legacy| location_of(legacy).is_ok_and(|p| owned_as(&p, legacy).unwrap_or(false)));
    if has_legacy {
        if is_translocated(&current) {
            return Err("the pre-rename cleaner LaunchAgent is still registered, but this copy runs from a translocated path; move Waylode to Applications and reopen it".into());
        }
        configure(true)?;
        return Ok(Registration::Current);
    }
    let path = location()?;
    if !owned(&path)? {
        return Ok(Registration::Absent);
    }
    let found = inspect(&path, &current)?;
    if let Registration::Stale { registered } = &found {
        if is_translocated(&current) {
            return Err(format!(
                "the cleaner LaunchAgent starts {registered:?}, but this copy runs from a translocated path; move Waylode to Applications and reopen it"
            ).into());
        }
        configure(true).map_err(|error| {
            format!("the cleaner LaunchAgent starts {registered:?} and could not be re-registered: {error}", error = error.message())
        })?;
    }
    Ok(found)
}

#[cfg(any(target_os = "macos", test))]
fn configure_at(
    path: &Path,
    document: Option<&str>,
    domain: &str,
    mut launch: impl FnMut(&[&str]) -> Result<bool, CommandError>,
) -> Result<(), CommandError> {
    let exists = owned(path)?;
    if !exists && document.is_none() {
        return Ok(());
    }
    let parent = path.parent().ok_or("Missing LaunchAgent directory")?;
    ensure_safe_dir(parent)?;
    let target = format!("{domain}/{LABEL}");
    if launch(&["print", &target])? {
        if !exists {
            return Err("A foreign service uses the cleaner label; preserved it".into());
        }
        if !launch(&["bootout", &target])? {
            return Err("LaunchAgent could not be stopped".into());
        }
    }
    if let Some(document) = document {
        devmap_query::write_atomic(path, document.as_bytes()).map_err(|e| e.to_string())?;
        if !launch(&[
            "bootstrap",
            domain,
            path.to_str().ok_or("Invalid LaunchAgent path")?,
        ])? {
            return Err("LaunchAgent could not be loaded".into());
        }
    } else {
        // Authority is already disabled in the saved policy before reaching here.
        if !owned(path)? {
            return Err("LaunchAgent changed during removal".into());
        }
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Linux systemd --user backend
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "linux", test))]
const SYSTEMD_SERVICE_NAME: &str = "waylode-hygiene.service";
#[cfg(any(target_os = "linux", test))]
const SYSTEMD_TIMER_NAME: &str = "waylode-hygiene.timer";
#[cfg(any(target_os = "linux", test))]
const SYSTEMD_OWNER: &str = "# Waylode repository hygiene v1";
#[cfg(any(target_os = "linux", test))]
const SYSTEMD_LEGACY_OWNER: &str = "# GitPulse repository hygiene v1";

#[cfg(any(target_os = "linux", test))]
fn validate_linux_executable(path: &Path) -> Result<&str, CommandError> {
    validate_executable_common(path)
}

/// Escapes an executable path for a systemd `ExecStart=` command token without
/// invoking any shell interpreter. Follows `systemd.syntax(7)` quoting and
/// specifier/environment-variable escaping rules (`\`, `"`, `%`, `$`).
#[cfg(any(target_os = "linux", test))]
fn systemd_escape_exec_arg(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(any(target_os = "linux", test))]
fn systemd_service_unit(executable: &str) -> String {
    let escaped = systemd_escape_exec_arg(executable);
    format!(
        "{SYSTEMD_OWNER}\n[Unit]\nDescription=Waylode repository hygiene runner\n\n[Service]\nType=oneshot\nExecStart={escaped} --cleaner-due\n"
    )
}

#[cfg(any(target_os = "linux", test))]
fn systemd_timer_unit() -> String {
    format!(
        "{SYSTEMD_OWNER}\n[Unit]\nDescription=Waylode repository hygiene timer\n\n[Timer]\nOnBootSec=60s\nOnUnitActiveSec=60s\nAccuracySec=15s\nUnit={SYSTEMD_SERVICE_NAME}\n\n[Install]\nWantedBy=timers.target\n"
    )
}

#[cfg(any(target_os = "linux", test))]
fn systemd_unit_owned(path: &Path) -> Result<bool, CommandError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string().into()),
        Ok(meta) => {
            if !meta.is_file() || meta.len() > 16384 {
                return Err("systemd unit is not a bounded regular file".into());
            }
            super::tree::no_symlinks(path)?;
            use std::io::Read;
            let mut text = String::new();
            std::fs::File::open(path)
                .map_err(|e| e.to_string())?
                .take(16385)
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            let has_owner = text.contains(SYSTEMD_OWNER) || text.contains(SYSTEMD_LEGACY_OWNER);
            if text.len() > 16384 || !has_owner {
                return Err("Existing systemd unit is not owned by Waylode; preserved it".into());
            }
            Ok(true)
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn configure_systemd_at(
    unit_dir: &Path,
    executable: Option<&str>,
    mut systemctl: impl FnMut(&[&str]) -> Result<bool, CommandError>,
) -> Result<(), CommandError> {
    let service_path = unit_dir.join(SYSTEMD_SERVICE_NAME);
    let timer_path = unit_dir.join(SYSTEMD_TIMER_NAME);

    // Verify ownership of both unit files before touching anything or invoking
    // systemctl so user-authored units are never overwritten or stopped.
    let service_owned = systemd_unit_owned(&service_path)?;
    let timer_owned = systemd_unit_owned(&timer_path)?;

    if let Some(exe) = executable {
        ensure_safe_dir(unit_dir)?;
        let service_doc = systemd_service_unit(exe);
        let timer_doc = systemd_timer_unit();
        devmap_query::write_atomic(&service_path, service_doc.as_bytes())
            .map_err(|e| e.to_string())?;
        devmap_query::write_atomic(&timer_path, timer_doc.as_bytes()).map_err(|e| e.to_string())?;
        if !systemctl(&["--user", "daemon-reload"])? {
            return Err("systemctl --user daemon-reload failed".into());
        }
        if !systemctl(&["--user", "enable", "--now", SYSTEMD_TIMER_NAME])? {
            return Err("systemctl --user enable --now failed".into());
        }
    } else {
        if !service_owned && !timer_owned {
            return Ok(());
        }
        let _ = systemctl(&["--user", "disable", "--now", SYSTEMD_TIMER_NAME])?;
        if timer_owned {
            if !systemd_unit_owned(&timer_path)? {
                return Err("systemd timer unit changed during removal".into());
            }
            std::fs::remove_file(&timer_path).map_err(|e| e.to_string())?;
        }
        if service_owned {
            if !systemd_unit_owned(&service_path)? {
                return Err("systemd service unit changed during removal".into());
            }
            std::fs::remove_file(&service_path).map_err(|e| e.to_string())?;
        }
        if !systemctl(&["--user", "daemon-reload"])? {
            return Err("systemctl --user daemon-reload failed".into());
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn linux_support_diagnostic(
    exe: &Path,
    probe: impl FnOnce() -> Result<(), CommandError>,
) -> Result<(), CommandError> {
    validate_linux_executable(exe)?;
    probe()
}

#[cfg(test)]
fn linux_supported_with(exe: &Path, probe: impl FnOnce() -> Result<(), CommandError>) -> bool {
    linux_support_diagnostic(exe, probe).is_ok()
}

#[cfg(target_os = "linux")]
fn systemd_user_dir() -> Result<PathBuf, CommandError> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        let xdg = PathBuf::from(xdg);
        if xdg.is_absolute() {
            super::tree::no_symlinks(&xdg)?;
            return Ok(xdg.join("systemd/user"));
        }
    }
    let home = std::env::var_os("HOME").ok_or("Home directory unavailable")?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Err("Home directory must be absolute".into());
    }
    super::tree::no_symlinks(&home)?;
    Ok(home.join(".config/systemd/user"))
}

#[cfg(target_os = "linux")]
fn systemctl_user(args: &[&str]) -> Result<bool, CommandError> {
    let output = crate::engine::process::capture_command(
        "systemctl",
        args,
        None,
        std::time::Duration::from_secs(5),
        &[],
    )
    .map_err(|e| {
        format!(
            "Closed-app scheduling on Linux requires systemd --user, but systemctl could not be invoked: {}",
            e.message()
        )
    })?;
    if output.success {
        return Ok(true);
    }
    let stderr = output.stderr_text();
    if args.contains(&"disable")
        && (stderr.contains("does not exist")
            || stderr.contains("not loaded")
            || stderr.contains("No such file"))
    {
        return Ok(false);
    }
    Err(format!(
        "systemctl --user failed: {}",
        stderr.chars().take(1024).collect::<String>()
    )
    .into())
}

#[cfg(target_os = "linux")]
fn systemd_user_probe() -> Result<(), CommandError> {
    let output = crate::engine::process::capture_command(
        "systemctl",
        &["--user", "show-environment"],
        None,
        std::time::Duration::from_secs(5),
        &[],
    )
    .map_err(|e| {
        format!(
            "Closed-app scheduling on Linux requires systemd --user, but systemctl is unavailable: {}",
            e.message()
        )
    })?;
    if output.success {
        return Ok(());
    }
    let detail = output
        .stderr_text()
        .trim()
        .chars()
        .take(512)
        .collect::<String>();
    if detail.is_empty() {
        Err("Closed-app scheduling on Linux requires an active systemd --user session".into())
    } else {
        Err(format!(
            "Closed-app scheduling on Linux requires an active systemd --user session ({detail})"
        )
        .into())
    }
}

// ---------------------------------------------------------------------------
// Windows Task Scheduler backend
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "windows", test))]
const WINDOWS_TASK_NAME: &str = "WaylodeHygiene";
#[cfg(any(target_os = "windows", test))]
const WINDOWS_OWNER: &str = "<!-- Waylode repository hygiene v1 -->";
#[cfg(any(target_os = "windows", test))]
const WINDOWS_LEGACY_OWNER: &str = "<!-- GitPulse repository hygiene v1 -->";
#[cfg(any(target_os = "windows", test))]
const WINDOWS_OWNER_DESCRIPTION: &str = "Waylode repository hygiene v1";
#[cfg(any(target_os = "windows", test))]
const WINDOWS_LEGACY_OWNER_DESCRIPTION: &str = "GitPulse repository hygiene v1";

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone)]
struct SchtasksOutput {
    found: bool,
    success: bool,
    stdout: String,
    stderr: String,
}

#[cfg(any(target_os = "windows", test))]
fn validate_windows_executable(path: &Path) -> Result<&str, CommandError> {
    validate_executable_common(path)
}

/// Generates an unprivileged per-user Windows Task Scheduler 1.2 XML definition
/// that invokes `executable` directly with `--cleaner-due` every 1 minute.
/// Never invokes `cmd.exe`, PowerShell, or elevated privileges.
#[cfg(any(target_os = "windows", test))]
fn windows_task_xml(executable: &str) -> String {
    let escaped = xml_escape(executable);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
{WINDOWS_OWNER}\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
  <RegistrationInfo>\n\
    <Author>Waylode</Author>\n\
    <Description>{WINDOWS_OWNER_DESCRIPTION}</Description>\n\
  </RegistrationInfo>\n\
  <Triggers>\n\
    <LogonTrigger>\n\
      <Enabled>true</Enabled>\n\
      <Repetition>\n\
        <Interval>PT1M</Interval>\n\
        <StopAtDurationEnd>false</StopAtDurationEnd>\n\
      </Repetition>\n\
    </LogonTrigger>\n\
  </Triggers>\n\
  <Principals>\n\
    <Principal id=\"Author\">\n\
      <LogonType>InteractiveToken</LogonType>\n\
      <RunLevel>LeastPrivilege</RunLevel>\n\
    </Principal>\n\
  </Principals>\n\
  <Settings>\n\
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
    <ExecutionTimeLimit>PT15M</ExecutionTimeLimit>\n\
    <Enabled>true</Enabled>\n\
    <Hidden>true</Hidden>\n\
  </Settings>\n\
  <Actions Context=\"Author\">\n\
    <Exec>\n\
      <Command>{escaped}</Command>\n\
      <Arguments>--cleaner-due</Arguments>\n\
    </Exec>\n\
  </Actions>\n\
</Task>\n"
    )
}

#[cfg(any(target_os = "windows", test))]
fn windows_task_owned(xml: &str) -> bool {
    xml.contains(WINDOWS_OWNER)
        || xml.contains(WINDOWS_LEGACY_OWNER)
        || xml.contains(WINDOWS_OWNER_DESCRIPTION)
        || xml.contains(WINDOWS_LEGACY_OWNER_DESCRIPTION)
}

#[cfg(any(target_os = "windows", test))]
fn configure_windows_at(
    temp_dir: &Path,
    executable: Option<&str>,
    mut schtasks: impl FnMut(&[&str]) -> Result<SchtasksOutput, CommandError>,
) -> Result<(), CommandError> {
    let query = schtasks(&["/Query", "/TN", WINDOWS_TASK_NAME, "/XML"])?;
    if query.found && !windows_task_owned(&query.stdout) {
        return Err("Existing scheduled task is not owned by Waylode; preserved it".into());
    }

    if let Some(exe) = executable {
        ensure_safe_dir(temp_dir)?;
        let xml_path = temp_dir.join("waylode-hygiene-task.xml");
        let xml = windows_task_xml(exe);
        devmap_query::write_atomic(&xml_path, xml.as_bytes()).map_err(|e| e.to_string())?;
        let xml_path_str = xml_path
            .to_str()
            .ok_or("Invalid temporary task XML path")?
            .to_string();
        let result = schtasks(&[
            "/Create",
            "/TN",
            WINDOWS_TASK_NAME,
            "/XML",
            &xml_path_str,
            "/F",
        ]);
        let _ = std::fs::remove_file(&xml_path);
        let output = result?;
        if !output.success {
            return Err(format!(
                "schtasks /Create failed: {}",
                output.stderr.chars().take(1024).collect::<String>()
            )
            .into());
        }
    } else {
        if !query.found {
            return Ok(());
        }
        let output = schtasks(&["/Delete", "/TN", WINDOWS_TASK_NAME, "/F"])?;
        if !output.success {
            return Err(format!(
                "schtasks /Delete failed: {}",
                output.stderr.chars().take(1024).collect::<String>()
            )
            .into());
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn run_schtasks(args: &[&str]) -> Result<SchtasksOutput, CommandError> {
    let output = crate::engine::process::capture_command(
        "schtasks.exe",
        args,
        None,
        std::time::Duration::from_secs(10),
        &[],
    )
    .map_err(|e| {
        format!(
            "Closed-app scheduling on Windows requires Task Scheduler (schtasks.exe): {}",
            e.message()
        )
    })?;
    let stdout = output.stdout_text();
    let stderr = output.stderr_text();
    if args.first() == Some(&"/Query") && !output.success {
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("cannot find the file")
            || lower.contains("cannot find the path")
            || lower.contains("does not exist")
        {
            return Ok(SchtasksOutput {
                found: false,
                success: false,
                stdout,
                stderr,
            });
        }
        return Err(format!(
            "schtasks /Query failed: {}",
            stderr.chars().take(1024).collect::<String>()
        )
        .into());
    }
    Ok(SchtasksOutput {
        found: output.success,
        success: output.success,
        stdout,
        stderr,
    })
}

#[cfg(target_os = "windows")]
fn windows_schtasks_probe() -> Result<(), CommandError> {
    let output = crate::engine::process::capture_command(
        "schtasks.exe",
        &["/?"],
        None,
        std::time::Duration::from_secs(5),
        &[],
    )
    .map_err(|e| {
        format!(
            "Closed-app scheduling on Windows requires Task Scheduler (schtasks.exe): {}",
            e.message()
        )
    })?;
    if output.success {
        Ok(())
    } else {
        Err("Closed-app scheduling on Windows requires Task Scheduler (schtasks.exe)".into())
    }
}

#[cfg(target_os = "windows")]
fn windows_temp_dir() -> Result<PathBuf, CommandError> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    if !base.is_absolute() {
        return Err("Windows local application directory must be absolute".into());
    }
    super::tree::no_symlinks(&base)?;
    Ok(base.join("Waylode").join("scheduler-tmp"))
}

// ---------------------------------------------------------------------------
// Platform-dispatched public interface
// ---------------------------------------------------------------------------

/// Returns whether native per-user closed-app scheduling is available on this
/// host (macOS `launchd`, Linux `systemd --user`, or Windows Task Scheduler).
pub fn supported() -> bool {
    support_check().is_ok()
}

/// Human-readable reason closed-app scheduling is currently unavailable on this
/// host, or an empty fallback when supported.
pub fn unsupported_reason() -> String {
    match support_check() {
        Ok(()) => String::new(),
        Err(err) => err.into_message(),
    }
}

fn support_check() -> Result<(), CommandError> {
    #[cfg(target_os = "macos")]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        app_executable(&exe).map(|_| ())
    }
    #[cfg(target_os = "linux")]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        linux_support_diagnostic(&exe, systemd_user_probe)
    }
    #[cfg(target_os = "windows")]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        validate_windows_executable(&exe)?;
        windows_schtasks_probe()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err("Closed-app scheduling is unavailable on this platform".into())
    }
}

/// Registers (`enable = true`) or unregisters (`enable = false`) the per-user
/// OS timer that wakes the validated executable with `--cleaner-due`.
pub fn configure(enable: bool) -> Result<(), CommandError> {
    #[cfg(target_os = "macos")]
    {
        let path = location()?;
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let document = if enable {
            Some(plist(app_executable(&executable)?))
        } else {
            None
        };
        // SAFETY: geteuid has no pointers or side effects.
        let domain = format!("gui/{}", unsafe { libc::geteuid() });
        configure_at(&path, document.as_deref(), &domain, launchctl)?;
        // Enabling or disabling both end with no agent under old labels:
        // two agents would run the cleaner twice, and a disabled cleaner must
        // not survive as an old one.
        for legacy in LEGACY_LABELS {
            retire_legacy_at(&location_of(legacy)?, legacy, &domain, launchctl)?;
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let unit_dir = systemd_user_dir()?;
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe_text = if enable {
            systemd_user_probe()?;
            Some(validate_linux_executable(&executable)?.to_string())
        } else {
            None
        };
        configure_systemd_at(&unit_dir, exe_text.as_deref(), systemctl_user)
    }
    #[cfg(target_os = "windows")]
    {
        let temp_dir = windows_temp_dir()?;
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe_text = if enable {
            windows_schtasks_probe()?;
            Some(validate_windows_executable(&executable)?.to_string())
        } else {
            None
        };
        configure_windows_at(&temp_dir, exe_text.as_deref(), run_schtasks)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        if enable {
            Err("Closed-app scheduling is unavailable on this platform".into())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only the macOS-only lint below spawns.
    #[cfg(target_os = "macos")]
    use crate::procguard::LockedSpawn;

    #[test]
    fn plist_escapes_paths_and_uses_only_explicit_headless_arguments() {
        let xml = plist("/Applications/A & <B> \"C\" 'D'.app/Contents/MacOS/gitpulse");
        assert!(xml.contains("A &amp; &lt;B&gt; &quot;C&quot; &apos;D&apos;"));
        assert!(xml.contains("<string>--cleaner-due</string>"));
        assert!(!xml.contains("/bin/sh"));
        assert!(!xml.contains("KeepAlive"));
        #[cfg(target_os = "macos")]
        {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), xml).unwrap();
            assert!(std::process::Command::new("/usr/bin/plutil")
                .arg("-lint")
                .arg(file.path())
                .status_locked()
                .unwrap()
                .success());
        }
    }

    #[test]
    fn foreign_symlink_and_oversized_jobs_are_preserved_without_launchctl() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("job.plist");
        for text in ["foreign".to_string(), "x".repeat(16385)] {
            std::fs::write(&path, &text).unwrap();
            assert!(
                configure_at(&path, Some(&plist("app")), "gui/1", |_| panic!(
                    "foreign job"
                ))
                .is_err()
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        #[cfg(unix)]
        {
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(root.join("precious"), &path).unwrap();
            assert!(owned(&path).is_err());
        }
    }

    #[test]
    fn registration_and_disable_use_owned_path_and_propagate_failures() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("jobs/job.plist");
        let mut calls = vec![];
        configure_at(&path, Some(&plist("app")), "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(args[0] != "print")
        })
        .unwrap();
        assert_eq!(calls, ["print", "bootstrap"]);
        assert!(owned(&path).unwrap());
        assert!(configure_at(&path, Some(&plist("new")), "gui/1", |_| Err(
            "launchctl unavailable".into()
        ))
        .is_err());
        calls.clear();
        configure_at(&path, None, "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(true)
        })
        .unwrap();
        assert_eq!(calls, ["print", "bootout"]);
        assert!(!path.exists());
        configure_at(&path, None, "gui/1", |_| panic!("already absent")).unwrap();
    }

    /// A plist GitPulse/Waylode wrote under a pre-rename label (optionally
    /// carrying the legacy `<!-- GitPulse repository hygiene v1 -->` header).
    fn legacy_plist(executable: &str, legacy_label: &str, legacy_owner: bool) -> String {
        let mut doc = plist(executable).replace(LABEL, legacy_label);
        if legacy_owner {
            doc = doc.replace(OWNER, LEGACY_OWNER);
        }
        doc
    }

    #[test]
    fn the_label_is_in_the_vbcr_namespace_and_both_old_ones_are_retired() {
        assert_eq!(LABEL, "dev.vbcr.waylode.hygiene");
        assert_eq!(
            LEGACY_LABELS,
            ["dev.vbcr.gitpulse.hygiene", "com.gitpulse.hygiene"]
        );
        assert!(plist("app").contains(&format!("<string>{LABEL}</string>")));
    }

    #[test]
    fn owned_as_accepts_both_waylode_and_legacy_gitpulse_owner_comments() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let p1 = root.join("v1.plist");
        let p2 = root.join("v2.plist");
        let p3 = root.join("v3.plist");
        std::fs::write(&p1, legacy_plist("app", "com.gitpulse.hygiene", true)).unwrap();
        std::fs::write(&p2, legacy_plist("app", "dev.vbcr.gitpulse.hygiene", true)).unwrap();
        std::fs::write(&p3, plist("app")).unwrap();
        assert!(owned_as(&p1, "com.gitpulse.hygiene").unwrap());
        assert!(owned_as(&p2, "dev.vbcr.gitpulse.hygiene").unwrap());
        assert!(owned_as(&p3, LABEL).unwrap());
    }

    #[test]
    fn a_loaded_pre_rename_agent_is_stopped_and_removed() {
        for (legacy_label, legacy_owner) in [
            ("dev.vbcr.gitpulse.hygiene", true),
            ("com.gitpulse.hygiene", true),
            ("dev.vbcr.gitpulse.hygiene", false),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
            let path = root.join("old.plist");
            std::fs::write(&path, legacy_plist("app", legacy_label, legacy_owner)).unwrap();
            let mut calls = vec![];
            let retired = retire_legacy_at(&path, legacy_label, "gui/1", |args| {
                calls.push(args.join(" "));
                Ok(true)
            })
            .unwrap();
            assert!(retired);
            assert_eq!(
                calls,
                [
                    format!("print gui/1/{legacy_label}"),
                    format!("bootout gui/1/{legacy_label}")
                ]
            );
            assert!(!path.exists());
            // Idempotent: nothing left to retire, and launchctl is not asked.
            assert!(
                !retire_legacy_at(&path, legacy_label, "gui/1", |_| panic!("already gone"))
                    .unwrap()
            );
        }
    }

    #[test]
    fn an_unloaded_pre_rename_agent_is_just_removed() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = LEGACY_LABELS[0];
        std::fs::write(&path, legacy_plist("app", legacy_label, true)).unwrap();
        let mut calls = vec![];
        assert!(retire_legacy_at(&path, legacy_label, "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(false)
        })
        .unwrap());
        assert_eq!(calls, ["print"]);
        assert!(!path.exists());
    }

    #[test]
    fn a_pre_rename_agent_that_cannot_be_stopped_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = LEGACY_LABELS[0];
        std::fs::write(&path, legacy_plist("app", legacy_label, true)).unwrap();
        // `launchctl bootout` failing surfaces as an error, as in `configure`.
        assert!(retire_legacy_at(&path, legacy_label, "gui/1", |args| {
            if args[0] == "bootout" {
                Err("launchctl failed".into())
            } else {
                Ok(true)
            }
        })
        .is_err());
        assert!(path.exists(), "a running agent must keep its plist");
    }

    #[test]
    fn a_file_at_the_old_name_that_is_not_gitpulses_is_left_alone() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = LEGACY_LABELS[0];
        std::fs::write(&path, "foreign").unwrap();
        assert!(
            !retire_legacy_at(&path, legacy_label, "gui/1", |_| panic!("foreign job")).unwrap()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "foreign");
        // The new agent's own label is not the old one's.
        std::fs::write(&path, plist("app")).unwrap();
        assert!(!retire_legacy_at(&path, legacy_label, "gui/1", |_| panic!(
            "not the old label"
        ))
        .unwrap());
    }

    #[test]
    fn debug_executables_and_foreign_loaded_labels_cannot_be_scheduled() {
        assert!(app_executable(Path::new("/tmp/gitpulse")).is_err());
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("job.plist");
        assert!(
            configure_at(&path, Some(&plist("app")), "gui/1", |_| Ok(true))
                .unwrap_err()
                .contains("foreign")
        );
        assert!(!path.exists());
    }

    #[test]
    fn macos_standalone_cli_opt_in_allows_verified_regular_file_only() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let bin = root.join("waylode-cli");
        std::fs::write(&bin, b"binary").unwrap();

        assert!(validate_macos_executable(&bin, false).is_err());
        assert_eq!(
            validate_macos_executable(&bin, true).unwrap(),
            bin.to_str().unwrap()
        );

        #[cfg(unix)]
        {
            let link = root.join("waylode-link");
            std::os::unix::fs::symlink(&bin, &link).unwrap();
            assert!(validate_macos_executable(&link, true).is_err());
        }
    }

    // -----------------------------------------------------------------------
    // Linux systemd --user tests
    // -----------------------------------------------------------------------

    #[test]
    fn linux_systemd_units_contain_owner_marker_escape_paths_without_shell_and_invoke_systemctl_in_order(
    ) {
        let exe = "/opt/Waylode \"Alpha\" 100% $HOME/bin\\waylode";
        let service = systemd_service_unit(exe);
        let timer = systemd_timer_unit();

        assert!(service.contains(SYSTEMD_OWNER));
        assert!(timer.contains(SYSTEMD_OWNER));
        assert!(
            service.contains(
                r#"ExecStart="/opt/Waylode \"Alpha\" 100%% $$HOME/bin\\waylode" --cleaner-due"#
            ),
            "unexpected ExecStart in service unit:\n{service}"
        );
        assert!(!service.contains("/bin/sh"));
        assert!(!service.contains("bash"));
        assert!(timer.contains("OnUnitActiveSec=60s"));
        assert!(timer.contains("Unit=waylode-hygiene.service"));

        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let unit_dir = root.join("systemd/user");

        // Enable: writes units atomically, then daemon-reload, then enable --now.
        let mut calls = vec![];
        configure_systemd_at(&unit_dir, Some("/usr/local/bin/waylode"), |args| {
            calls.push(args.join(" "));
            Ok(true)
        })
        .unwrap();
        assert_eq!(
            calls,
            [
                "--user daemon-reload",
                "--user enable --now waylode-hygiene.timer"
            ]
        );
        assert!(systemd_unit_owned(&unit_dir.join(SYSTEMD_SERVICE_NAME)).unwrap());
        assert!(systemd_unit_owned(&unit_dir.join(SYSTEMD_TIMER_NAME)).unwrap());

        // Disable: disable --now, remove owned units, then daemon-reload.
        calls.clear();
        configure_systemd_at(&unit_dir, None, |args| {
            calls.push(args.join(" "));
            Ok(true)
        })
        .unwrap();
        assert_eq!(
            calls,
            [
                "--user disable --now waylode-hygiene.timer",
                "--user daemon-reload"
            ]
        );
        assert!(!unit_dir.join(SYSTEMD_SERVICE_NAME).exists());
        assert!(!unit_dir.join(SYSTEMD_TIMER_NAME).exists());

        // Idempotent disable when absent: never calls systemctl.
        configure_systemd_at(&unit_dir, None, |_| panic!("already absent")).unwrap();
    }

    #[test]
    fn linux_systemd_preserves_foreign_units_and_rejects_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let unit_dir = root.join("systemd/user");
        std::fs::create_dir_all(&unit_dir).unwrap();

        let service_path = unit_dir.join(SYSTEMD_SERVICE_NAME);
        let foreign = "[Unit]\nDescription=User custom service\n";
        std::fs::write(&service_path, foreign).unwrap();

        let err = configure_systemd_at(&unit_dir, Some("/usr/local/bin/waylode"), |_| {
            panic!("foreign unit must not invoke systemctl")
        })
        .unwrap_err();
        assert!(err.contains("not owned by Waylode"), "{err:?}");
        assert_eq!(std::fs::read_to_string(&service_path).unwrap(), foreign);

        // Disable must also preserve foreign units without calling systemctl.
        assert!(configure_systemd_at(&unit_dir, None, |_| {
            panic!("foreign unit must not invoke systemctl on disable")
        })
        .is_err());
        assert_eq!(std::fs::read_to_string(&service_path).unwrap(), foreign);

        #[cfg(unix)]
        {
            std::fs::remove_file(&service_path).unwrap();
            std::os::unix::fs::symlink(root.join("precious"), &service_path).unwrap();
            assert!(systemd_unit_owned(&service_path).is_err());
        }
    }

    #[test]
    fn linux_supported_returns_true_when_executable_and_systemd_available_and_diagnostics_when_absent(
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let exe = root.join("waylode");
        std::fs::write(&exe, b"elf").unwrap();

        assert!(linux_supported_with(&exe, || Ok(())));

        let absent_probe = || {
            Err(CommandError::from(
                "Closed-app scheduling on Linux requires an active systemd --user session (Failed to connect to bus)",
            ))
        };
        assert!(!linux_supported_with(&exe, absent_probe));
        let err = linux_support_diagnostic(&exe, absent_probe).unwrap_err();
        assert!(
            err.contains("systemd --user"),
            "expected clear diagnostic error when systemd --user is absent, got: {err:?}"
        );

        #[cfg(unix)]
        {
            let link = root.join("waylode-symlink");
            std::os::unix::fs::symlink(&exe, &link).unwrap();
            assert!(!linux_supported_with(&link, || Ok(())));
        }
    }

    // -----------------------------------------------------------------------
    // Windows Task Scheduler tests
    // -----------------------------------------------------------------------

    #[test]
    fn windows_task_xml_contains_owner_marker_and_invokes_cleaner_due_without_shell() {
        let exe = r"C:\Program Files\Waylode & Friends\waylode.exe";
        let xml = windows_task_xml(exe);

        assert!(xml.contains(WINDOWS_OWNER));
        assert!(xml.contains(WINDOWS_OWNER_DESCRIPTION));
        assert!(windows_task_owned(&xml));
        assert!(
            xml.contains(r"<Command>C:\Program Files\Waylode &amp; Friends\waylode.exe</Command>")
        );
        assert!(xml.contains("<Arguments>--cleaner-due</Arguments>"));
        assert!(xml.contains("<Interval>PT1M</Interval>"));
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(!xml.to_ascii_lowercase().contains("cmd.exe"));
        assert!(!xml.to_ascii_lowercase().contains("powershell"));
        assert!(!xml.contains("HighestAvailable"));

        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let bin = root.join("waylode.exe");
        std::fs::write(&bin, b"pe").unwrap();
        assert_eq!(
            validate_windows_executable(&bin).unwrap(),
            bin.to_str().unwrap()
        );
        assert!(validate_windows_executable(Path::new("relative/waylode.exe")).is_err());
    }

    #[test]
    fn windows_schtasks_registration_deletion_and_foreign_task_preservation() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let work_dir = root.join("win-tmp");

        // Register when no existing task is present.
        let mut calls = vec![];
        let mut captured_xml = String::new();
        configure_windows_at(&work_dir, Some(r"C:\Apps\waylode.exe"), |args| {
            calls.push(args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
            if args[0] == "/Query" {
                Ok(SchtasksOutput {
                    found: false,
                    success: false,
                    stdout: String::new(),
                    stderr: "ERROR: The system cannot find the file specified.".into(),
                })
            } else {
                // Verify the temporary XML file exists during /Create.
                let xml_idx = args.iter().position(|a| *a == "/XML").unwrap() + 1;
                captured_xml = std::fs::read_to_string(args[xml_idx]).unwrap();
                Ok(SchtasksOutput {
                    found: true,
                    success: true,
                    stdout: "SUCCESS".into(),
                    stderr: String::new(),
                })
            }
        })
        .unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], ["/Query", "/TN", WINDOWS_TASK_NAME, "/XML"]);
        assert_eq!(calls[1][0], "/Create");
        assert_eq!(calls[1][1], "/TN");
        assert_eq!(calls[1][2], WINDOWS_TASK_NAME);
        assert_eq!(calls[1][3], "/XML");
        assert_eq!(calls[1][5], "/F");
        assert!(windows_task_owned(&captured_xml));
        assert!(captured_xml.contains("<Arguments>--cleaner-due</Arguments>"));
        // Temp XML file must be cleaned up after /Create.
        assert!(!work_dir.join("waylode-hygiene-task.xml").exists());

        // Foreign existing task must be preserved without /Create or /Delete.
        let err = configure_windows_at(&work_dir, Some(r"C:\Apps\waylode.exe"), |args| {
            assert_eq!(args[0], "/Query", "must not mutate foreign task");
            Ok(SchtasksOutput {
                found: true,
                success: true,
                stdout: "<Task><RegistrationInfo><Description>User task</Description></RegistrationInfo></Task>".into(),
                stderr: String::new(),
            })
        })
        .unwrap_err();
        assert!(err.contains("not owned by Waylode"), "{err:?}");

        // Delete an owned task cleanly.
        calls.clear();
        configure_windows_at(&work_dir, None, |args| {
            calls.push(args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
            if args[0] == "/Query" {
                Ok(SchtasksOutput {
                    found: true,
                    success: true,
                    stdout: windows_task_xml(r"C:\Apps\waylode.exe"),
                    stderr: String::new(),
                })
            } else {
                Ok(SchtasksOutput {
                    found: true,
                    success: true,
                    stdout: "SUCCESS".into(),
                    stderr: String::new(),
                })
            }
        })
        .unwrap();
        assert_eq!(
            calls,
            vec![
                vec!["/Query", "/TN", WINDOWS_TASK_NAME, "/XML"],
                vec!["/Delete", "/TN", WINDOWS_TASK_NAME, "/F"],
            ]
        );

        // Idempotent disable when task is absent.
        calls.clear();
        configure_windows_at(&work_dir, None, |args| {
            calls.push(args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
            Ok(SchtasksOutput {
                found: false,
                success: false,
                stdout: String::new(),
                stderr: "not found".into(),
            })
        })
        .unwrap();
        assert_eq!(
            calls,
            vec![vec!["/Query", "/TN", WINDOWS_TASK_NAME, "/XML"]]
        );
    }
}
