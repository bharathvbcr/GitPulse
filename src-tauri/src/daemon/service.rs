//! OS user service manager for the Waylode headless routine daemon.
//!
//! Manages:
//! - macOS `launchd` LaunchAgent (`~/Library/LaunchAgents/dev.vbcr.waylode.routines.plist`)
//! - Linux `systemd --user` service + wake timer (`~/.config/systemd/user/waylode-routines.service`
//!   and `waylode-routines.timer`)
//!
//! All generated unit files include an explicit Waylode ownership marker so
//! foreign user units are never overwritten or deleted.

use super::protocol::RoutineServiceStatus;
use super::scheduler::ROUTINE_DAEMON_LOCK_FILE;
use crate::daemon_lock;
use std::io::Read;
use std::path::Path;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::path::PathBuf;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::Duration;

/// macOS `launchd` LaunchAgent label.
pub const LAUNCHD_LABEL: &str = "dev.vbcr.waylode.routines";
/// macOS `launchd` plist filename inside `~/Library/LaunchAgents/`.
pub const LAUNCHD_PLIST_FILENAME: &str = "dev.vbcr.waylode.routines.plist";
/// Ownership marker embedded in the macOS LaunchAgent plist.
pub const LAUNCHD_OWNER_MARKER: &str = "<!-- Waylode routines daemon v1 -->";

/// Linux `systemd --user` service unit name.
pub const SYSTEMD_SERVICE_NAME: &str = "waylode-routines.service";
/// Linux `systemd --user` wake timer unit name.
pub const SYSTEMD_TIMER_NAME: &str = "waylode-routines.timer";
/// Ownership marker embedded in the Linux systemd units.
pub const SYSTEMD_OWNER_MARKER: &str = "# Waylode routines daemon v1";

const MAX_UNIT_BYTES: u64 = 16 * 1024;

/// Builds the macOS `launchd` property list XML for the background routine daemon.
pub fn launchd_plist_document(executable: &str, profile_dir: Option<&Path>) -> String {
    let exe_escaped = xml_escape(executable);
    let mut args = format!(
        "<string>{exe_escaped}</string><string>daemon</string><string>--scheduler</string>"
    );
    if let Some(dir) = profile_dir {
        let dir_escaped = xml_escape(&dir.to_string_lossy());
        args.push_str(&format!(
            "<string>--profile</string><string>{dir_escaped}</string>"
        ));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         {LAUNCHD_OWNER_MARKER}\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{LAUNCHD_LABEL}</string>\n\
         <key>ProgramArguments</key><array>{args}</array>\n\
         <key>KeepAlive</key><true/>\n\
         <key>RunAtLoad</key><true/>\n\
         <key>StartInterval</key><integer>60</integer>\n\
         <key>ProcessType</key><string>Background</string>\n\
         <key>EnvironmentVariables</key><dict>\n\
         <key>GIT_TERMINAL_PROMPT</key><string>0</string>\n\
         <key>GCM_INTERACTIVE</key><string>never</string>\n\
         <key>GH_PROMPT_DISABLED</key><string>1</string>\n\
         </dict>\n\
         </dict></plist>\n"
    )
}

/// Builds the Linux `systemd --user` service unit for the persistent routine scheduler.
pub fn systemd_service_document(executable: &str, profile_dir: Option<&Path>) -> String {
    let mut exec = format!("{} daemon --scheduler", systemd_escape_arg(executable));
    if let Some(dir) = profile_dir {
        exec.push_str(&format!(
            " --profile {}",
            systemd_escape_arg(&dir.to_string_lossy())
        ));
    }
    format!(
        "{SYSTEMD_OWNER_MARKER}\n\
         [Unit]\n\
         Description=Waylode Headless Routine Scheduler Daemon\n\
         After=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec}\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         Environment=GIT_TERMINAL_PROMPT=0\n\
         Environment=GCM_INTERACTIVE=never\n\
         Environment=GH_PROMPT_DISABLED=1\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

/// Builds the Linux `systemd --user` wake timer unit that ensures the scheduler
/// wakes promptly after suspend/boot and triggers missed ticks.
pub fn systemd_timer_document() -> String {
    format!(
        "{SYSTEMD_OWNER_MARKER}\n\
         [Unit]\n\
         Description=Waylode Routine Scheduler Wake Timer\n\
         \n\
         [Timer]\n\
         OnBootSec=1min\n\
         OnUnitActiveSec=1min\n\
         Persistent=true\n\
         Unit={SYSTEMD_SERVICE_NAME}\n\
         \n\
         [Install]\n\
         WantedBy=timers.target\n"
    )
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn systemd_escape_arg(raw: &str) -> String {
    if raw
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | ':'))
    {
        raw.to_string()
    } else {
        let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    }
}

/// Inspects live OS service registration and daemon lock ownership.
pub fn inspect_service_status(profile_dir: &Path) -> RoutineServiceStatus {
    let lock_owner = daemon_lock::running_named(profile_dir, ROUTINE_DAEMON_LOCK_FILE)
        .ok()
        .flatten();
    let lock_held = lock_owner.is_some();
    let pid = lock_owner.as_ref().and_then(|o| o.pid);
    let version = lock_owner.and_then(|o| o.version);

    #[cfg(target_os = "macos")]
    {
        let unit_path = macos_plist_path().ok();
        let installed = unit_path
            .as_deref()
            .is_some_and(|p| verify_owned_file(p, LAUNCHD_OWNER_MARKER).unwrap_or(false));
        let running = lock_held || (installed && launchctl_service_loaded());
        RoutineServiceStatus {
            platform: "macos".to_string(),
            manager: "launchd".to_string(),
            installed,
            running,
            pid,
            version,
            unit_path: unit_path.map(|p| p.to_string_lossy().into_owned()),
            lock_held,
            note: if installed {
                None
            } else {
                Some(
                    "Install the launchd user agent to run routines while Waylode is closed."
                        .into(),
                )
            },
        }
    }

    #[cfg(target_os = "linux")]
    {
        let unit_path = linux_systemd_dir()
            .ok()
            .map(|d| d.join(SYSTEMD_SERVICE_NAME));
        let installed = unit_path
            .as_deref()
            .is_some_and(|p| verify_owned_file(p, SYSTEMD_OWNER_MARKER).unwrap_or(false));
        let running = lock_held || (installed && systemctl_is_active());
        RoutineServiceStatus {
            platform: "linux".to_string(),
            manager: "systemd-user".to_string(),
            installed,
            running,
            pid,
            version,
            unit_path: unit_path.map(|p| p.to_string_lossy().into_owned()),
            lock_held,
            note: if installed {
                None
            } else {
                Some(
                    "Install the systemd --user service and wake timer for headless routine runs."
                        .into(),
                )
            },
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        RoutineServiceStatus {
            platform: std::env::consts::OS.to_string(),
            manager: "unsupported".to_string(),
            installed: false,
            running: lock_held,
            pid,
            version,
            unit_path: None,
            lock_held,
            note: Some("OS background wake timers are supported on macOS (launchd) and Linux (systemd --user).".into()),
        }
    }
}

/// Installs (and enables/starts) the OS background service for the current executable.
pub fn install_service(profile_dir: &Path) -> Result<RoutineServiceStatus, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to resolve current waylode executable: {e}"))?;
    let exe_str = exe
        .to_str()
        .ok_or_else(|| "waylode executable path is not valid UTF-8".to_string())?;

    #[cfg(target_os = "macos")]
    {
        let plist = macos_plist_path()?;
        install_launchd_at(
            &plist,
            exe_str,
            Some(profile_dir),
            &macos_gui_domain(),
            run_launchctl,
        )?;
        Ok(inspect_service_status(profile_dir))
    }

    #[cfg(target_os = "linux")]
    {
        let dir = linux_systemd_dir()?;
        install_systemd_at(&dir, exe_str, Some(profile_dir), run_systemctl)?;
        Ok(inspect_service_status(profile_dir))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (exe_str, profile_dir);
        Err("OS background routine service installation is supported on macOS and Linux.".into())
    }
}

/// Starts an already-installed background routine service (installing it first if absent).
pub fn start_service(profile_dir: &Path) -> Result<RoutineServiceStatus, String> {
    let current = inspect_service_status(profile_dir);
    if !current.installed {
        return install_service(profile_dir);
    }

    #[cfg(target_os = "macos")]
    {
        let plist = macos_plist_path()?;
        let domain = macos_gui_domain();
        let target = format!("{domain}/{LAUNCHD_LABEL}");
        if !run_launchctl(&["print", &target])? {
            let plist_s = plist.to_string_lossy().into_owned();
            run_launchctl(&["bootstrap", &domain, &plist_s])?;
        }
        let _ = run_launchctl(&["kickstart", "-k", &target]);
        Ok(inspect_service_status(profile_dir))
    }

    #[cfg(target_os = "linux")]
    {
        run_systemctl(&["--user", "start", SYSTEMD_SERVICE_NAME])?;
        let _ = run_systemctl(&["--user", "start", SYSTEMD_TIMER_NAME]);
        Ok(inspect_service_status(profile_dir))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err("OS background routine service is supported on macOS and Linux.".into())
    }
}

/// Stops the background routine service without deleting routine definitions.
pub fn stop_service(profile_dir: &Path) -> Result<RoutineServiceStatus, String> {
    #[cfg(target_os = "macos")]
    {
        let domain = macos_gui_domain();
        let target = format!("{domain}/{LAUNCHD_LABEL}");
        let _ = run_launchctl(&["bootout", &target]);
        Ok(inspect_service_status(profile_dir))
    }

    #[cfg(target_os = "linux")]
    {
        let _ = run_systemctl(&["--user", "stop", SYSTEMD_TIMER_NAME]);
        let _ = run_systemctl(&["--user", "stop", SYSTEMD_SERVICE_NAME]);
        Ok(inspect_service_status(profile_dir))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = profile_dir;
        Err("OS background routine service is supported on macOS and Linux.".into())
    }
}

/// Verifies that an existing unit file is a bounded regular file owned by Waylode.
/// Returns `Ok(false)` when absent, `Ok(true)` when owned, and `Err` when foreign.
pub fn verify_owned_file(path: &Path, marker: &str) -> Result<bool, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("cannot stat {}: {e}", path.display())),
    };
    if !meta.is_file() || meta.len() > MAX_UNIT_BYTES {
        return Err(format!(
            "refusing to overwrite non-regular or oversized unit file {}",
            path.display()
        ));
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?
        .take(MAX_UNIT_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if text.len() as u64 > MAX_UNIT_BYTES || !text.contains(marker) {
        return Err(format!(
            "existing unit file {} is not owned by Waylode; preserved it",
            path.display()
        ));
    }
    Ok(true)
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn install_launchd_at(
    plist_path: &Path,
    executable: &str,
    profile_dir: Option<&Path>,
    domain: &str,
    mut launchctl: impl FnMut(&[&str]) -> Result<bool, String>,
) -> Result<(), String> {
    let _ = verify_owned_file(plist_path, LAUNCHD_OWNER_MARKER)?;
    if let Some(parent) = plist_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create LaunchAgents dir {}: {e}",
                parent.display()
            )
        })?;
    }
    let doc = launchd_plist_document(executable, profile_dir);
    std::fs::write(plist_path, doc.as_bytes())
        .map_err(|e| format!("failed to write plist {}: {e}", plist_path.display()))?;

    let target = format!("{domain}/{LAUNCHD_LABEL}");
    if launchctl(&["print", &target])? {
        let _ = launchctl(&["bootout", &target]);
    }
    let plist_s = plist_path.to_string_lossy().into_owned();
    launchctl(&["bootstrap", domain, &plist_s])?;
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn install_systemd_at(
    unit_dir: &Path,
    executable: &str,
    profile_dir: Option<&Path>,
    mut systemctl: impl FnMut(&[&str]) -> Result<bool, String>,
) -> Result<(), String> {
    let service_path = unit_dir.join(SYSTEMD_SERVICE_NAME);
    let timer_path = unit_dir.join(SYSTEMD_TIMER_NAME);
    let _ = verify_owned_file(&service_path, SYSTEMD_OWNER_MARKER)?;
    let _ = verify_owned_file(&timer_path, SYSTEMD_OWNER_MARKER)?;

    std::fs::create_dir_all(unit_dir).map_err(|e| {
        format!(
            "failed to create systemd user dir {}: {e}",
            unit_dir.display()
        )
    })?;
    std::fs::write(
        &service_path,
        systemd_service_document(executable, profile_dir).as_bytes(),
    )
    .map_err(|e| format!("failed to write {}: {e}", service_path.display()))?;
    std::fs::write(&timer_path, systemd_timer_document().as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", timer_path.display()))?;

    systemctl(&["--user", "daemon-reload"])?;
    systemctl(&["--user", "enable", "--now", SYSTEMD_SERVICE_NAME])?;
    systemctl(&["--user", "enable", "--now", SYSTEMD_TIMER_NAME])?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_plist_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or_else(|| "HOME directory unavailable".to_string())?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Err("HOME directory must be absolute".into());
    }
    Ok(home
        .join("Library/LaunchAgents")
        .join(LAUNCHD_PLIST_FILENAME))
}

#[cfg(target_os = "macos")]
fn macos_gui_domain() -> String {
    // SAFETY: `getuid` has no preconditions and always succeeds.
    let uid = unsafe { libc::getuid() };
    format!("gui/{uid}")
}

#[cfg(target_os = "macos")]
fn launchctl_service_loaded() -> bool {
    let target = format!("{}/{LAUNCHD_LABEL}", macos_gui_domain());
    run_launchctl(&["print", &target]).unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn run_launchctl(args: &[&str]) -> Result<bool, String> {
    let output = crate::engine::process::capture_command(
        "/bin/launchctl",
        args,
        None,
        Duration::from_secs(5),
        &[],
    )
    .map_err(|e| e.into_message())?;
    if output.success {
        return Ok(true);
    }
    if args.first() == Some(&"print") && output.stderr_text().contains("Could not find service") {
        return Ok(false);
    }
    Err(format!(
        "launchctl {:?} failed: {}",
        args,
        output.stderr_text().trim()
    ))
}

#[cfg(target_os = "linux")]
fn linux_systemd_dir() -> Result<PathBuf, String> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return Ok(base.join("systemd/user"));
        }
    }
    let home = std::env::var_os("HOME").ok_or_else(|| "HOME directory unavailable".to_string())?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Err("HOME directory must be absolute".into());
    }
    Ok(home.join(".config/systemd/user"))
}

#[cfg(target_os = "linux")]
fn systemctl_is_active() -> bool {
    run_systemctl(&["--user", "is-active", "--quiet", SYSTEMD_SERVICE_NAME]).unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn run_systemctl(args: &[&str]) -> Result<bool, String> {
    let output = crate::engine::process::capture_command(
        "systemctl",
        args,
        None,
        Duration::from_secs(5),
        &[],
    )
    .map_err(|e| e.into_message())?;
    if output.success {
        return Ok(true);
    }
    if args.contains(&"is-active") {
        return Ok(false);
    }
    Err(format!(
        "systemctl {:?} failed: {}",
        args,
        output.stderr_text().trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_xml_escaped_launchd_plist_and_preserves_foreign_files() {
        let doc = launchd_plist_document(
            "/Applications/Waylode & Co.app/Contents/MacOS/waylode",
            Some(Path::new("/Users/dev/Library/Application Support/Waylode")),
        );
        assert!(doc.contains(LAUNCHD_OWNER_MARKER));
        assert!(doc.contains("<string>dev.vbcr.waylode.routines</string>"));
        assert!(doc.contains("Waylode &amp; Co.app"));
        assert!(doc.contains("<string>--scheduler</string>"));
        assert!(doc.contains("<key>GIT_TERMINAL_PROMPT</key><string>0</string>"));

        let dir = tempfile::tempdir().unwrap();
        let plist = dir.path().join("LaunchAgents").join(LAUNCHD_PLIST_FILENAME);
        let mut calls: Vec<Vec<String>> = Vec::new();
        install_launchd_at(&plist, "/usr/local/bin/waylode", None, "gui/501", |args| {
            calls.push(args.iter().map(|s| (*s).to_string()).collect());
            Ok(args.first() != Some(&"print"))
        })
        .unwrap();
        assert!(plist.exists());
        assert_eq!(calls[0], vec!["print", "gui/501/dev.vbcr.waylode.routines"]);
        assert_eq!(calls[1][0], "bootstrap");

        // Foreign plist must be refused and preserved untouched.
        std::fs::write(
            &plist,
            "<plist><dict><key>Label</key><string>foreign</string></dict></plist>",
        )
        .unwrap();
        let err = install_launchd_at(&plist, "/usr/local/bin/waylode", None, "gui/501", |_| {
            Ok(true)
        })
        .unwrap_err();
        assert!(err.contains("not owned by Waylode"), "{err}");
    }

    #[test]
    fn generates_systemd_user_units_and_runs_lifecycle_commands() {
        let dir = tempfile::tempdir().unwrap();
        let mut calls: Vec<Vec<String>> = Vec::new();
        install_systemd_at(
            dir.path(),
            "/opt/waylode/bin/waylode",
            Some(Path::new("/home/dev/.config/Waylode")),
            |args| {
                calls.push(args.iter().map(|s| (*s).to_string()).collect());
                Ok(true)
            },
        )
        .unwrap();

        let svc = std::fs::read_to_string(dir.path().join(SYSTEMD_SERVICE_NAME)).unwrap();
        let timer = std::fs::read_to_string(dir.path().join(SYSTEMD_TIMER_NAME)).unwrap();
        assert!(svc.contains(SYSTEMD_OWNER_MARKER));
        assert!(svc.contains("ExecStart=/opt/waylode/bin/waylode daemon --scheduler --profile /home/dev/.config/Waylode"));
        assert!(svc.contains("Environment=GIT_TERMINAL_PROMPT=0"));
        assert!(timer.contains("Persistent=true"));
        assert!(timer.contains("Unit=waylode-routines.service"));
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0], vec!["--user", "daemon-reload"]);
        assert_eq!(
            calls[1],
            vec!["--user", "enable", "--now", SYSTEMD_SERVICE_NAME]
        );
        assert_eq!(
            calls[2],
            vec!["--user", "enable", "--now", SYSTEMD_TIMER_NAME]
        );
    }
}
