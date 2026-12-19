// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! LaunchAgent backstop (`dev.vbcr.waylode.awake.plist`) and atomic crash/expiry
//! recovery transaction (`--awake-backstop`).
//!
//! # Responsibilities
//! 1. Manage the per-user LaunchAgent `~/Library/LaunchAgents/dev.vbcr.waylode.awake.plist`
//!    reusing `desktop::launch_agent` and `storage::hygiene::background` invariants:
//!    - `ProgramArguments`: `[<exe>, "--awake-backstop"]`
//!    - `StartInterval`: `60`
//!    - `RunAtLoad`: `true`
//!    - `ProcessType`: `Background`
//!    - Ownership marker: `<!-- Waylode awake backstop v1 -->`
//! 2. Execute [`run_backstop_transaction`] on `--awake-backstop` wakeups:
//!    - Acquire [`RecoveryLockHandle`] (`flock(2)`), returning exit code `75`
//!      (`EX_TEMPFAIL`) immediately if busy.
//!    - Load `session.json` via [`super::store::load_state`].
//!    - Trigger recovery when `force`, `corrupt`, `expired` (deadline elapsed,
//!      boot session changed, or owner process dead), `live battery < battery_end_floor`,
//!      or `live thermal == Thermal::Critical`.
//!    - Atomically restore `disablesleep 0`, `lowpowermode 0`, verified `SIGCONT`
//!      via `procguard::signal::signal_process`, and `NSAppSleepDisabled`
//!      CFPreferences overrides, then clear or quarantine `session.json`.

use super::app_nap::{restore_app_nap_overrides, AppNapPreferencing, PlatformAppNapPrefs};
use super::freezer::send_verified_sigcont;
use super::lock::{LockError, RecoveryLockHandle};
use super::model::{AwakeSession, FrozenProcess};
use super::sleep_guard::{SleepGuardError, SleepGuarding};
use super::store::{
    awake_dir, clear_state, load_state, quarantine_unreadable_session, save_state, StoreError,
};
use crate::desktop::launch_agent::Registration;
use crate::ipc_error::CommandError;
use crate::sysload::{HostSample, Power, Reading, Sensor, Thermal};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// LaunchAgent label for the Keep Awake backstop.
pub const LABEL: &str = "dev.vbcr.waylode.awake";

/// LaunchAgent plist filename inside `~/Library/LaunchAgents/`.
pub const PLIST_FILENAME: &str = "dev.vbcr.waylode.awake.plist";

/// Ownership marker comment embedded in the plist.
pub const OWNER: &str = "<!-- Waylode awake backstop v1 -->";

/// CLI argument passed to the app executable by `launchd`.
pub const BACKSTOP_ARG: &str = "--awake-backstop";

/// Exit codes returned by `--awake-backstop`.
pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILED: i32 = 1;
/// BSD `EX_TEMPFAIL`: recovery lock is held by a live session or in-flight command.
pub const EXIT_LOCK_BUSY: i32 = 75;

#[cfg(any(target_os = "macos", test))]
const MAX_PLIST_BYTES: u64 = 16 * 1024;

/// Status of the LaunchAgent backstop registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackstopAgentStatus {
    pub installed: bool,
    pub current: bool,
}

#[cfg(target_os = "macos")]
fn app_executable(path: &Path) -> Result<&str, CommandError> {
    let text = path.to_str().ok_or("Application path is not UTF-8")?;
    if !path.is_absolute()
        || text.len() > 4096
        || text.chars().any(char::is_control)
        || crate::desktop::launch_agent::is_translocated(path)
        || !path.parent().is_some_and(|p| p.ends_with("Contents/MacOS"))
        || !path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .is_some_and(|p| p.extension().is_some_and(|e| e == "app"))
    {
        return Err(
            "Keep Awake backstop LaunchAgent requires an installed macOS application bundle".into(),
        );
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

/// Builds the `launchd` property list XML for `dev.vbcr.waylode.awake.plist`.
pub fn plist_document(executable: &str) -> String {
    let escaped = executable
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;");
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         {OWNER}\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{LABEL}</string>\n\
         <key>ProgramArguments</key><array><string>{escaped}</string><string>{BACKSTOP_ARG}</string></array>\n\
         <key>StartInterval</key><integer>60</integer>\n\
         <key>RunAtLoad</key><true/>\n\
         <key>ProcessType</key><string>Background</string>\n\
         </dict></plist>\n"
    )
}

#[cfg(any(target_os = "macos", test))]
fn owned(path: &Path) -> Result<bool, CommandError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string().into()),
        Ok(meta) => {
            if !meta.is_file() || meta.len() > MAX_PLIST_BYTES {
                return Err("Keep Awake LaunchAgent is not a bounded regular file".into());
            }
            crate::storage::hygiene::tree::no_symlinks(path)?;
            use std::io::Read;
            let mut text = String::new();
            std::fs::File::open(path)
                .map_err(|e| e.to_string())?
                .take(MAX_PLIST_BYTES + 1)
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            if text.len() as u64 > MAX_PLIST_BYTES
                || !text.contains(OWNER)
                || !text.contains(&format!("<string>{LABEL}</string>"))
            {
                return Err(
                    "Existing LaunchAgent is not owned by Waylode Keep Awake; preserved it".into(),
                );
            }
            Ok(true)
        }
    }
}

#[cfg(target_os = "macos")]
fn plist_location() -> Result<PathBuf, CommandError> {
    let home = std::env::var_os("HOME").ok_or("Home directory unavailable")?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Err("Home directory must be absolute".into());
    }
    crate::storage::hygiene::tree::no_symlinks(&home)?;
    Ok(home.join("Library/LaunchAgents").join(PLIST_FILENAME))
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
    if args.first() == Some(&"print") && output.stderr_text().contains("Could not find service") {
        return Ok(false);
    }
    Err(format!(
        "launchctl failed: {}",
        output.stderr_text().chars().take(1024).collect::<String>()
    )
    .into())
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
    for ancestor in parent.ancestors() {
        if ancestor.try_exists().map_err(|e| e.to_string())? {
            crate::storage::hygiene::tree::no_symlinks(ancestor)?;
            break;
        }
    }
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    crate::storage::hygiene::tree::no_symlinks(parent)?;

    let target = format!("{domain}/{LABEL}");
    if launch(&["print", &target])? {
        if !exists {
            return Err(
                "A foreign service uses the Keep Awake backstop label; preserved it".into(),
            );
        }
        if !launch(&["bootout", &target])? {
            return Err("Keep Awake backstop LaunchAgent could not be stopped".into());
        }
    }
    if let Some(document) = document {
        devmap_query::write_atomic(path, document.as_bytes()).map_err(|e| e.to_string())?;
        if !launch(&[
            "bootstrap",
            domain,
            path.to_str().ok_or("Invalid LaunchAgent path")?,
        ])? {
            return Err("Keep Awake backstop LaunchAgent could not be loaded".into());
        }
    } else {
        if !owned(path)? {
            return Err("Keep Awake backstop LaunchAgent changed during removal".into());
        }
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Whether the running executable is eligible to register the macOS LaunchAgent backstop.
pub fn supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        std::env::current_exe().is_ok_and(|p| app_executable(&p).is_ok())
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Inspects whether the LaunchAgent backstop is installed and points at the current executable.
pub fn status() -> BackstopAgentStatus {
    #[cfg(target_os = "macos")]
    {
        let Ok(path) = plist_location() else {
            return BackstopAgentStatus::default();
        };
        let Ok(is_ours) = owned(&path) else {
            return BackstopAgentStatus {
                installed: path.exists(),
                current: false,
            };
        };
        if !is_ours {
            return BackstopAgentStatus::default();
        }
        let current = std::env::current_exe()
            .ok()
            .and_then(|exe| crate::desktop::launch_agent::inspect(&path, &exe).ok())
            == Some(Registration::Current);
        BackstopAgentStatus {
            installed: true,
            current,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        BackstopAgentStatus::default()
    }
}

/// Installs/loads (`enable = true`) or unloads/removes (`enable = false`) the LaunchAgent backstop.
pub fn configure(enable: bool) -> Result<(), CommandError> {
    #[cfg(target_os = "macos")]
    {
        let path = plist_location()?;
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let document = if enable {
            Some(plist_document(app_executable(&executable)?))
        } else {
            None
        };
        // SAFETY: `geteuid` has no preconditions.
        let domain = format!("gui/{}", unsafe { libc::geteuid() });
        configure_at(&path, document.as_deref(), &domain, launchctl)
    }
    #[cfg(not(target_os = "macos"))]
    {
        if enable {
            Err("Keep Awake LaunchAgent backstop is supported only on macOS.".into())
        } else {
            Ok(())
        }
    }
}

/// Refreshes an already-installed backstop LaunchAgent if the app moved on disk.
#[cfg(target_os = "macos")]
pub fn refresh_if_stale() -> Result<Registration, CommandError> {
    let path = plist_location()?;
    if !owned(&path)? {
        return Ok(Registration::Absent);
    }
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    let found = crate::desktop::launch_agent::inspect(&path, &current)?;
    if let Registration::Stale { registered } = &found {
        if crate::desktop::launch_agent::is_translocated(&current) {
            return Err(format!(
                "the Keep Awake backstop LaunchAgent starts {registered:?}, but this copy runs from a translocated path; move Waylode to Applications and reopen it"
            )
            .into());
        }
        configure(true).map_err(|error| {
            format!(
                "the Keep Awake backstop LaunchAgent starts {registered:?} and could not be re-registered: {}",
                error.message()
            )
        })?;
    }
    Ok(found)
}

#[cfg(not(target_os = "macos"))]
pub fn refresh_if_stale() -> Result<Registration, CommandError> {
    Ok(Registration::Absent)
}

// ============================================================================
// Backstop recovery transaction
// ============================================================================

/// High-level outcome of [`run_backstop_transaction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackstopOutcome {
    /// No armed session and no force flag — nothing to do.
    Idle,
    /// Session is still valid, owner alive, and battery/thermal within floors.
    ActiveHealthy,
    /// Recovery lock held by active session or in-flight command (`exit 75`).
    LockBusy,
    /// Backstop triggered and restored all recorded state cleanly.
    Recovered,
    /// Backstop triggered, quarantined corrupt `session.json`, and restored power state.
    RecoveredFromCorrupt,
    /// Backstop triggered, but at least one restoration step failed and remains armed.
    PartialFailure,
    /// Lock or store unsafe/unreadable before recovery could run.
    Failed(String),
}

/// Detailed report produced by [`run_backstop_transaction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackstopReport {
    pub outcome: BackstopOutcome,
    pub trigger: Option<BackstopTrigger>,
    pub exit_code: i32,
    pub restored_sleep: bool,
    pub restored_low_power: bool,
    pub thawed_pids: Vec<i32>,
    pub restored_app_nap: usize,
    pub quarantined_path: Option<PathBuf>,
    pub errors: Vec<String>,
}

impl BackstopReport {
    fn busy() -> Self {
        Self {
            outcome: BackstopOutcome::LockBusy,
            trigger: None,
            exit_code: EXIT_LOCK_BUSY,
            restored_sleep: false,
            restored_low_power: false,
            thawed_pids: Vec::new(),
            restored_app_nap: 0,
            quarantined_path: None,
            errors: vec!["Recovery lock is currently held by another process".into()],
        }
    }

    fn failed(msg: String) -> Self {
        Self {
            outcome: BackstopOutcome::Failed(msg.clone()),
            trigger: None,
            exit_code: EXIT_FAILED,
            restored_sleep: false,
            restored_low_power: false,
            thawed_pids: Vec::new(),
            restored_app_nap: 0,
            quarantined_path: None,
            errors: vec![msg],
        }
    }
}

/// Reason the backstop transaction decided to recover a live session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackstopTrigger {
    Force,
    CorruptJournal,
    BootSessionChanged,
    Expired,
    OwnerDead,
    BatteryFloor,
    ThermalCritical,
}

impl BackstopTrigger {
    /// Whether recovering for this reason while the lid is closed should put
    /// the machine to sleep (`IOPMSleepSystem`) once `disablesleep 0` succeeds.
    pub const fn sleeps_closed_lid(self) -> bool {
        matches!(
            self,
            Self::Expired | Self::OwnerDead | Self::BatteryFloor | Self::ThermalCritical
        )
    }
}

/// Evaluates whether a loaded [`AwakeSession`] requires immediate backstop recovery.
pub fn evaluate_session_trigger(
    session: &AwakeSession,
    now_unix_ms: u64,
    current_boot_session: &str,
    owner_alive: &dyn Fn(u32, u64) -> bool,
    sample: &HostSample,
    battery_end_floor: u8,
    force: bool,
) -> Option<BackstopTrigger> {
    if force {
        return Some(BackstopTrigger::Force);
    }
    if session.boot_session != current_boot_session {
        return Some(BackstopTrigger::BootSessionChanged);
    }
    if session
        .expires_at_unix_ms
        .is_some_and(|exp| now_unix_ms >= exp)
    {
        return Some(BackstopTrigger::Expired);
    }
    if session.owner_pid == 0 || !owner_alive(session.owner_pid, session.owner_started_at_us) {
        return Some(BackstopTrigger::OwnerDead);
    }

    let on_battery = !matches!(sample.power, Reading::Value(Power::Ac))
        && !matches!(sample.battery_charging, Reading::Value(true));
    if sample.battery_present != Reading::Value(false) && on_battery {
        if let Reading::Value(pct) = sample.battery_pct {
            if pct <= battery_end_floor {
                return Some(BackstopTrigger::BatteryFloor);
            }
        }
    }

    if matches!(sample.thermal, Reading::Value(Thermal::Critical)) {
        return Some(BackstopTrigger::ThermalCritical);
    }

    None
}

/// Executes the atomic Keep Awake backstop transaction with injectable OS seams.
#[allow(clippy::too_many_arguments)]
pub fn run_backstop_transaction_with(
    config_dir: &Path,
    battery_end_floor: u8,
    force: bool,
    now_unix_ms: u64,
    current_boot_session: &str,
    owner_alive: &dyn Fn(u32, u64) -> bool,
    sample_host: &dyn Fn() -> HostSample,
    sleep_guard: &dyn SleepGuarding,
    app_nap_prefs: &dyn AppNapPreferencing,
    signal_fn: &dyn Fn(i32, u64, i32, &str) -> std::io::Result<()>,
) -> BackstopReport {
    let lock = match RecoveryLockHandle::try_acquire(config_dir) {
        Ok(handle) => handle,
        Err(LockError::Busy) => return BackstopReport::busy(),
        Err(err) => return BackstopReport::failed(err.to_string()),
    };

    let dir = awake_dir(config_dir);
    let (mut session_opt, corrupt) = match load_state(&dir) {
        Ok(sess) => (sess, false),
        Err(StoreError::Corrupt(why)) => {
            log::warn!(target: "awake", "backstop detected corrupt session.json: {why}");
            (None, true)
        }
        Err(err) => return BackstopReport::failed(err.to_string()),
    };

    if !corrupt && session_opt.is_none() && !force {
        return BackstopReport {
            outcome: BackstopOutcome::Idle,
            trigger: None,
            exit_code: EXIT_OK,
            restored_sleep: false,
            restored_low_power: false,
            thawed_pids: Vec::new(),
            restored_app_nap: 0,
            quarantined_path: None,
            errors: Vec::new(),
        };
    }

    let trigger = if corrupt {
        Some(BackstopTrigger::CorruptJournal)
    } else if let Some(ref session) = session_opt {
        let sample = sample_host();
        let Some(trig) = evaluate_session_trigger(
            session,
            now_unix_ms,
            current_boot_session,
            owner_alive,
            &sample,
            battery_end_floor,
            force,
        ) else {
            return BackstopReport {
                outcome: BackstopOutcome::ActiveHealthy,
                trigger: None,
                exit_code: EXIT_OK,
                restored_sleep: false,
                restored_low_power: false,
                thawed_pids: Vec::new(),
                restored_app_nap: 0,
                quarantined_path: None,
                errors: Vec::new(),
            };
        };
        Some(trig)
    } else {
        Some(BackstopTrigger::Force)
    };

    let mut report = BackstopReport {
        outcome: BackstopOutcome::Recovered,
        trigger,
        exit_code: EXIT_OK,
        restored_sleep: false,
        restored_low_power: false,
        thawed_pids: Vec::new(),
        restored_app_nap: 0,
        quarantined_path: None,
        errors: Vec::new(),
    };

    // 1. Restore pmset `disablesleep 0` & `lowpowermode 0` while holding RecoveryLockHandle.
    //    Wait on `corrupt` only for sleep restoration; never steal user-owned LPM unless recorded.
    let need_restore_sleep = corrupt
        || force
        || session_opt
            .as_ref()
            .is_some_and(|s| s.runtime.sleep_disabled_by_us);
    let need_restore_lpm = session_opt.as_ref().is_some_and(|s| {
        s.runtime.low_power_set_by_us
            && s.runtime.low_power_boot_session.as_deref() == Some(current_boot_session)
    });

    if let Some(ref mut sess) = session_opt {
        if sess.runtime.low_power_set_by_us
            && sess.runtime.low_power_boot_session.as_deref() != Some(current_boot_session)
        {
            // Boot session changed: prior-boot LPM ownership must not keep session.json dirty forever.
            sess.runtime.low_power_set_by_us = false;
            sess.runtime.low_power_boot_session = None;
        }
    }

    if need_restore_sleep {
        let should_run = if (force && session_opt.is_none()) || corrupt {
            match sleep_guard.probe_status() {
                Ok(st) => st.sleep_disabled == Some(true),
                Err(_) => true,
            }
        } else {
            true
        };
        if should_run {
            match sleep_guard.restore_sleep(&lock) {
                Ok(()) => {
                    report.restored_sleep = true;
                    if let Some(ref mut sess) = session_opt {
                        sess.runtime.sleep_disabled_by_us = false;
                    }
                }
                Err(SleepGuardError::Unsupported) => {}
                Err(err) => report.errors.push(format!("restore disablesleep 0: {err}")),
            }
        }
    }

    if need_restore_lpm {
        match sleep_guard.set_low_power_mode(false, &lock) {
            Ok(()) => {
                report.restored_low_power = true;
                if let Some(ref mut sess) = session_opt {
                    sess.runtime.low_power_set_by_us = false;
                    sess.runtime.low_power_boot_session = None;
                }
            }
            Err(SleepGuardError::Unsupported) => {}
            Err(err) => report.errors.push(format!("restore lowpowermode 0: {err}")),
        }
    }

    // 2. Restore frozen processes via verified `procguard::signal::signal_process` (SIGCONT)
    //    and `NSAppSleepDisabled` overrides.
    if let Some(ref mut sess) = session_opt {
        let mut remaining_frozen: Vec<FrozenProcess> = Vec::new();
        for entry in sess.runtime.frozen_processes.iter().rev() {
            match send_verified_sigcont(entry, current_boot_session, signal_fn) {
                Ok(true) => report.thawed_pids.push(entry.pid),
                Ok(false) => {}
                Err(err) => {
                    report.errors.push(err);
                    remaining_frozen.push(entry.clone());
                }
            }
        }
        remaining_frozen.reverse();
        sess.runtime.frozen_processes = remaining_frozen;
        sess.runtime.docker_frozen = sess
            .runtime
            .frozen_processes
            .iter()
            .any(|p| p.bundle_id.as_deref() == Some(super::docker::DOCKER_BUNDLE_ID));

        let before_app_nap = sess.runtime.app_nap_overrides.len();
        let app_nap_warnings =
            restore_app_nap_overrides(app_nap_prefs, &mut sess.runtime.app_nap_overrides);
        report.restored_app_nap =
            before_app_nap.saturating_sub(sess.runtime.app_nap_overrides.len());
        report.errors.extend(app_nap_warnings);

        // Display/keyboard brightness and audio are cleared from the journal once
        // the session ends in the backstop (the interactive app is gone).
        sess.runtime.saved_display_brightness = None;
        sess.runtime.saved_keyboard_brightness = None;
        sess.runtime.saved_audio_outputs.clear();
        sess.unfinished_command = None;
        sess.last_updated_unix_ms = now_unix_ms;
    }

    // 3. Finalize session.json atomically. On corrupt journal, quarantine ONLY if
    //    all power restorations succeeded so a failed `restore disablesleep 0` is
    //    retried on the next 60 s backstop tick.
    if corrupt {
        if report.errors.is_empty() {
            match quarantine_unreadable_session(&dir) {
                Ok(path) => report.quarantined_path = path,
                Err(err) => report
                    .errors
                    .push(format!("quarantine session.json: {err}")),
            }
        }
        report.outcome = if report.errors.is_empty() {
            BackstopOutcome::RecoveredFromCorrupt
        } else {
            report.exit_code = EXIT_FAILED;
            BackstopOutcome::PartialFailure
        };
    } else if let Some(sess) = session_opt {
        let still_dirty = sess.runtime.sleep_disabled_by_us
            || sess.runtime.low_power_set_by_us
            || !sess.runtime.frozen_processes.is_empty()
            || !sess.runtime.app_nap_overrides.is_empty();

        if !still_dirty && report.errors.is_empty() {
            if let Err(err) = clear_state(&dir) {
                report.errors.push(format!("clear session.json: {err}"));
                report.outcome = BackstopOutcome::PartialFailure;
                report.exit_code = EXIT_FAILED;
            }
        } else {
            if let Err(err) = save_state(&dir, &sess) {
                report
                    .errors
                    .push(format!("save partial session.json: {err}"));
            }
            report.outcome = BackstopOutcome::PartialFailure;
            report.exit_code = EXIT_FAILED;
        }
    } else if !report.errors.is_empty() {
        report.outcome = BackstopOutcome::PartialFailure;
        report.exit_code = EXIT_FAILED;
    }

    drop(lock);
    report
}

/// Runs the live backstop recovery transaction against `config_dir`.
pub fn run_backstop_transaction(
    config_dir: &Path,
    battery_end_floor: u8,
    force: bool,
) -> BackstopReport {
    let now_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let boot_session = current_boot_session_string();
    let owner_alive = |pid: u32, started_us: u64| -> bool {
        crate::sysload::process_start_us(pid).is_some_and(|live| live == started_us)
    };
    let sample_host = || {
        let mut sensor = crate::sysload::OsSensor::new(config_dir);
        sensor.sample()
    };

    #[cfg(target_os = "macos")]
    let sleep_guard = super::sleep_guard::PmsetSleepGuard::default();
    #[cfg(not(target_os = "macos"))]
    let sleep_guard = super::sleep_guard::NoopSleepGuard;

    let app_nap_prefs = PlatformAppNapPrefs::default();

    #[cfg(unix)]
    let signal_fn = |pid: i32, started_us: u64, signo: i32, who: &str| -> std::io::Result<()> {
        let start_of = |p: i32| {
            u32::try_from(p)
                .ok()
                .and_then(crate::sysload::process_start_us)
        };
        crate::procguard::signal::signal_process(pid, started_us, &start_of, signo, who)
    };
    #[cfg(not(unix))]
    let signal_fn = |_pid: i32, _started_us: u64, _signo: i32, _who: &str| -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "signals are unsupported on this platform",
        ))
    };

    let report = run_backstop_transaction_with(
        config_dir,
        battery_end_floor,
        force,
        now_unix_ms,
        &boot_session,
        &owner_alive,
        &sample_host,
        &sleep_guard,
        &app_nap_prefs,
        &signal_fn,
    );
    // Only the macOS closed-lid follow-up below adds to the report.
    #[cfg(target_os = "macos")]
    let mut report = report;
    #[cfg(target_os = "macos")]
    if report.outcome == BackstopOutcome::Recovered
        && report.restored_sleep
        && report
            .trigger
            .is_some_and(BackstopTrigger::sleeps_closed_lid)
        && super::lid::mac::read_lid_state() == Some(super::model::LidReading::Closed)
    {
        if let Err(err) = super::lid::mac::ClosedLidSleep::sleep_with_retry() {
            report.errors.push(err);
        }
    }
    report
}

/// CLI entrypoint for `waylode --awake-backstop [--force]`, returning process exit code.
pub fn run_backstop_cli(force: bool) -> i32 {
    let Some(config_dir) = crate::path_layout::state_dir() else {
        return EXIT_FAILED;
    };
    let floor = crate::tool_config::awake_settings_in(&config_dir).battery_end_floor;
    let report = run_backstop_transaction(&config_dir, floor, force);
    if !report.errors.is_empty() {
        log::warn!(
            target: "awake",
            "backstop transaction finished ({:?}, code={}): {}",
            report.outcome,
            report.exit_code,
            report.errors.join("; ")
        );
    }
    report.exit_code
}

fn current_boot_session_string() -> String {
    #[cfg(target_os = "macos")]
    {
        let mut buf = [0u8; 128];
        let mut size = buf.len();
        // SAFETY: `buf` is a live buffer of `size` bytes.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 {
            if let Ok(cstr) = std::ffi::CStr::from_bytes_until_nul(&buf[..size.min(buf.len())]) {
                return cstr.to_string_lossy().into_owned();
            }
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    // The fakes and the recovery tests that use them are Unix-only.
    #[cfg(unix)]
    use crate::desktop::awake::app_nap::ExistingAppSleepPref;
    #[cfg(unix)]
    use crate::desktop::awake::model::{AppNapOverride, AwakeRuntimeState, AwakeTier};
    #[cfg(unix)]
    use crate::desktop::awake::sleep_guard::{PmsetCommand, PmsetLiveStatus};
    #[cfg(target_os = "macos")]
    use crate::procguard::LockedSpawn;
    #[cfg(unix)]
    use std::sync::Mutex;

    #[cfg(unix)]
    struct FakeSleepGuard {
        status: Mutex<PmsetLiveStatus>,
        cmds: Mutex<Vec<PmsetCommand>>,
        fail_restore: bool,
    }

    #[cfg(unix)]
    impl FakeSleepGuard {
        fn new(sleep_disabled: bool, low_power_mode: bool) -> Self {
            Self {
                status: Mutex::new(PmsetLiveStatus {
                    sleep_disabled: Some(sleep_disabled),
                    low_power_mode: Some(low_power_mode),
                }),
                cmds: Mutex::new(Vec::new()),
                fail_restore: false,
            }
        }
    }

    #[cfg(unix)]
    impl SleepGuarding for FakeSleepGuard {
        fn probe_status(&self) -> Result<PmsetLiveStatus, SleepGuardError> {
            Ok(*self.status.lock().unwrap())
        }

        fn run_command(
            &self,
            cmd: PmsetCommand,
            _lock: &RecoveryLockHandle,
        ) -> Result<(), SleepGuardError> {
            if self.fail_restore {
                return Err(SleepGuardError::CommandFailed {
                    code: Some(1),
                    stderr: "simulated pmset failure".into(),
                });
            }
            self.cmds.lock().unwrap().push(cmd);
            let mut st = self.status.lock().unwrap();
            match cmd {
                PmsetCommand::DisableSleep => st.sleep_disabled = Some(true),
                PmsetCommand::RestoreSleep => st.sleep_disabled = Some(false),
                PmsetCommand::EnableLowPower => st.low_power_mode = Some(true),
                PmsetCommand::DisableLowPower => st.low_power_mode = Some(false),
            }
            Ok(())
        }
    }

    #[cfg(unix)]
    struct FakeAppNap {
        writes: Mutex<Vec<(String, Option<bool>)>>,
    }

    #[cfg(unix)]
    impl FakeAppNap {
        fn new() -> Self {
            Self {
                writes: Mutex::new(Vec::new()),
            }
        }
    }

    #[cfg(unix)]
    impl AppNapPreferencing for FakeAppNap {
        fn is_supported(&self) -> bool {
            true
        }

        fn read_app_sleep_disabled(
            &self,
            _bundle_id: &str,
        ) -> Result<ExistingAppSleepPref, String> {
            Ok(ExistingAppSleepPref::Absent)
        }

        fn write_app_sleep_disabled(
            &self,
            bundle_id: &str,
            value: Option<bool>,
        ) -> Result<(), String> {
            self.writes
                .lock()
                .unwrap()
                .push((bundle_id.to_string(), value));
            Ok(())
        }
    }

    #[cfg(unix)]
    fn healthy_sample() -> HostSample {
        HostSample {
            power: Reading::Value(Power::Battery),
            battery_present: Reading::Value(true),
            battery_pct: Reading::Value(75),
            battery_charging: Reading::Value(false),
            thermal: Reading::Value(Thermal::Nominal),
            ..HostSample::default()
        }
    }

    #[cfg(unix)]
    fn armed_session() -> AwakeSession {
        AwakeSession {
            session_id: "sess-1".into(),
            tier: AwakeTier::LidClosedPmset,
            started_at_unix_ms: 1_000,
            expires_at_unix_ms: Some(100_000),
            boot_session: "boot-1".into(),
            owner_pid: 4242,
            owner_started_at_us: 99_000,
            runtime: AwakeRuntimeState {
                sleep_disabled_by_us: true,
                low_power_set_by_us: true,
                low_power_boot_session: Some("boot-1".into()),
                frozen_processes: vec![FrozenProcess {
                    pid: 888,
                    started_at_us: 77_000,
                    boot_session: "boot-1".into(),
                    bundle_id: Some("com.hnc.Discord".into()),
                }],
                docker_frozen: false,
                app_nap_overrides: vec![AppNapOverride {
                    bundle_id: "com.anthropic.claudefordesktop".into(),
                    prior_value: None,
                }],
                ..AwakeRuntimeState::default()
            },
            ..AwakeSession::default()
        }
    }

    #[test]
    fn plist_matches_launch_agent_invariants_and_escapes_xml() {
        let xml = plist_document("/Applications/Waylode & Co.app/Contents/MacOS/waylode");
        assert!(xml.contains(OWNER));
        assert!(xml.contains("<string>dev.vbcr.waylode.awake</string>"));
        assert!(xml.contains("<string>--awake-backstop</string>"));
        assert!(xml.contains("<key>StartInterval</key><integer>60</integer>"));
        assert!(xml.contains("<key>RunAtLoad</key><true/>"));
        assert!(xml.contains("<key>ProcessType</key><string>Background</string>"));
        assert!(xml.contains("Waylode &amp; Co.app"));
        assert!(!xml.contains("KeepAlive"));

        #[cfg(target_os = "macos")]
        {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), &xml).unwrap();
            assert!(std::process::Command::new("/usr/bin/plutil")
                .arg("-lint")
                .arg(file.path())
                .status_locked()
                .unwrap()
                .success());
        }
    }

    #[test]
    fn configure_at_preserves_foreign_and_registers_owned_plist() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        let path = root.join("LaunchAgents").join(PLIST_FILENAME);
        let mut calls = Vec::new();
        configure_at(&path, Some(&plist_document("app")), "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(args[0] != "print")
        })
        .unwrap();
        assert_eq!(calls, ["print", "bootstrap"]);
        assert!(owned(&path).unwrap());

        // Uninstall removes the plist cleanly.
        let mut remove_calls = Vec::new();
        configure_at(&path, None, "gui/1", |args| {
            remove_calls.push(args[0].to_string());
            Ok(true)
        })
        .unwrap();
        assert_eq!(remove_calls, ["print", "bootout"]);
        assert!(!path.exists());

        let foreign = root.join("LaunchAgents").join("foreign.plist");
        std::fs::write(&foreign, "foreign").unwrap();
        assert!(owned(&foreign).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn backstop_returns_exit_75_when_recovery_lock_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let held = RecoveryLockHandle::try_acquire(dir.path()).unwrap();
        let guard = FakeSleepGuard::new(true, true);
        let app_nap = FakeAppNap::new();

        let report = run_backstop_transaction_with(
            dir.path(),
            10,
            false,
            5_000,
            "boot-1",
            &|_, _| true,
            &healthy_sample,
            &guard,
            &app_nap,
            &|_, _, _, _| Ok(()),
        );
        assert_eq!(report.outcome, BackstopOutcome::LockBusy);
        assert_eq!(report.exit_code, EXIT_LOCK_BUSY);
        assert!(guard.cmds.lock().unwrap().is_empty());
        drop(held);
    }

    /// One backstop pass, run again for as long as it finds the recovery lock
    /// busy, which is what exit 75 asks of whoever ran it.
    ///
    /// Nothing in these tests holds the lock between two passes. The suite's
    /// other tests start children all the time, though, and a child carries a
    /// copy of every descriptor this process has open from its `fork` to its
    /// `exec`. A `flock` belongs to the open file, not to the descriptor, so
    /// a pass that let the lock go while such a child existed left it held
    /// until that child's `exec`, and the next pass answered `LockBusy` (once
    /// on the 8-thread Linux run). A lock that stays busy still fails: the
    /// wait is bounded, and the report returned is then the busy one.
    #[cfg(unix)]
    fn settled(pass: impl Fn() -> BackstopReport) -> BackstopReport {
        let mut report = pass();
        crate::test_support::wait_until(std::time::Duration::from_secs(10), || {
            if report.outcome == BackstopOutcome::LockBusy {
                report = pass();
            }
            report.outcome != BackstopOutcome::LockBusy
        });
        report
    }

    #[cfg(unix)]
    #[test]
    fn backstop_leaves_healthy_live_session_untouched_and_recovers_expired_or_critical() {
        let dir = tempfile::tempdir().unwrap();
        let adir = awake_dir(dir.path());
        save_state(&adir, &armed_session()).unwrap();

        let guard = FakeSleepGuard::new(true, true);
        let app_nap = FakeAppNap::new();
        let signalled = Mutex::new(Vec::<(i32, i32)>::new());

        // Healthy & active: untouched.
        let healthy = settled(|| {
            run_backstop_transaction_with(
                dir.path(),
                10,
                false,
                50_000,
                "boot-1",
                &|pid, start| pid == 4242 && start == 99_000,
                &healthy_sample,
                &guard,
                &app_nap,
                &|pid, _, sig, _| {
                    signalled.lock().unwrap().push((pid, sig));
                    Ok(())
                },
            )
        });
        assert_eq!(healthy.outcome, BackstopOutcome::ActiveHealthy);
        assert_eq!(healthy.exit_code, EXIT_OK);
        assert!(load_state(&adir).unwrap().is_some());

        // Expired -> atomic restoration of disablesleep 0, lowpowermode 0, SIGCONT, NSAppSleepDisabled.
        let expired = settled(|| {
            run_backstop_transaction_with(
                dir.path(),
                10,
                false,
                100_000,
                "boot-1",
                &|pid, start| pid == 4242 && start == 99_000,
                &healthy_sample,
                &guard,
                &app_nap,
                &|pid, _, sig, _| {
                    signalled.lock().unwrap().push((pid, sig));
                    Ok(())
                },
            )
        });
        assert_eq!(expired.outcome, BackstopOutcome::Recovered);
        assert_eq!(expired.exit_code, EXIT_OK);
        assert!(expired.restored_sleep);
        assert!(expired.restored_low_power);
        assert_eq!(expired.thawed_pids, vec![888]);
        assert_eq!(expired.restored_app_nap, 1);
        assert_eq!(
            *guard.cmds.lock().unwrap(),
            vec![PmsetCommand::RestoreSleep, PmsetCommand::DisableLowPower]
        );
        assert_eq!(*signalled.lock().unwrap(), vec![(888, libc::SIGCONT)]);
        assert_eq!(
            *app_nap.writes.lock().unwrap(),
            vec![("com.anthropic.claudefordesktop".to_string(), None)]
        );
        assert_eq!(load_state(&adir).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn backstop_triggers_on_battery_floor_thermal_critical_and_corrupt_journal() {
        let dir = tempfile::tempdir().unwrap();
        let adir = awake_dir(dir.path());

        // 1. Live battery < battery_end_floor (9 < 10)
        save_state(&adir, &armed_session()).unwrap();
        let guard = FakeSleepGuard::new(true, true);
        let app_nap = FakeAppNap::new();
        let r_bat = settled(|| {
            run_backstop_transaction_with(
                dir.path(),
                10,
                false,
                50_000,
                "boot-1",
                &|_, _| true,
                &|| HostSample {
                    battery_pct: Reading::Value(9),
                    ..healthy_sample()
                },
                &guard,
                &app_nap,
                &|_, _, _, _| Ok(()),
            )
        });
        assert_eq!(r_bat.outcome, BackstopOutcome::Recovered);

        // 2. Live thermal == Critical
        save_state(&adir, &armed_session()).unwrap();
        let r_therm = settled(|| {
            run_backstop_transaction_with(
                dir.path(),
                10,
                false,
                50_000,
                "boot-1",
                &|_, _| true,
                &|| HostSample {
                    thermal: Reading::Value(Thermal::Critical),
                    ..healthy_sample()
                },
                &guard,
                &app_nap,
                &|_, _, _, _| Ok(()),
            )
        });
        assert_eq!(r_therm.outcome, BackstopOutcome::Recovered);

        // 3. Corrupt journal -> quarantined ONLY when disablesleep 0 succeeds; does not touch user LPM
        super::super::store::write_atomic(&super::super::store::session_path(&adir), b"{corrupt")
            .unwrap();
        let guard3 = FakeSleepGuard::new(true, true);
        let r_corrupt = settled(|| {
            run_backstop_transaction_with(
                dir.path(),
                10,
                false,
                50_000,
                "boot-1",
                &|_, _| true,
                &healthy_sample,
                &guard3,
                &app_nap,
                &|_, _, _, _| Ok(()),
            )
        });
        assert_eq!(r_corrupt.outcome, BackstopOutcome::RecoveredFromCorrupt);
        assert_eq!(r_corrupt.exit_code, EXIT_OK);
        assert!(r_corrupt.restored_sleep);
        assert!(!r_corrupt.restored_low_power);
        assert!(r_corrupt.quarantined_path.is_some());
        assert_eq!(load_state(&adir).unwrap(), None);

        // 3b. Corrupt journal when restore fails stays un-quarantined so next tick retries.
        super::super::store::write_atomic(&super::super::store::session_path(&adir), b"{corrupt2")
            .unwrap();
        let mut fail_corrupt_guard = FakeSleepGuard::new(true, false);
        fail_corrupt_guard.fail_restore = true;
        let r_corrupt_fail = settled(|| {
            run_backstop_transaction_with(
                dir.path(),
                10,
                false,
                50_000,
                "boot-1",
                &|_, _| true,
                &healthy_sample,
                &fail_corrupt_guard,
                &app_nap,
                &|_, _, _, _| Ok(()),
            )
        });
        assert_eq!(r_corrupt_fail.outcome, BackstopOutcome::PartialFailure);
        assert_eq!(r_corrupt_fail.exit_code, EXIT_FAILED);
        assert!(r_corrupt_fail.quarantined_path.is_none());
        assert!(super::super::store::session_path(&adir).exists());
        let _ = clear_state(&adir);

        // 4. Exact battery_pct == battery_end_floor (10 <= 10) triggers recovery.
        save_state(&adir, &armed_session()).unwrap();
        let guard_eq = FakeSleepGuard::new(true, false);
        let r_eq = settled(|| {
            run_backstop_transaction_with(
                dir.path(),
                10,
                false,
                50_000,
                "boot-1",
                &|pid, start| pid == 4242 && start == 99_000,
                &|| HostSample {
                    battery_pct: Reading::Value(10),
                    ..healthy_sample()
                },
                &guard_eq,
                &app_nap,
                &|_, _, _, _| Ok(()),
            )
        });
        assert_eq!(r_eq.outcome, BackstopOutcome::Recovered);
        assert_eq!(r_eq.trigger, Some(BackstopTrigger::BatteryFloor));

        // 5. Post-reboot BootSessionChanged clears prior-boot LPM ownership without looping PartialFailure.
        save_state(&adir, &armed_session()).unwrap();
        let guard_reboot = FakeSleepGuard::new(true, true);
        let r_reboot = settled(|| {
            run_backstop_transaction_with(
                dir.path(),
                10,
                false,
                50_000,
                "boot-2-after-reboot",
                &|_, _| false,
                &healthy_sample,
                &guard_reboot,
                &app_nap,
                &|_, _, _, _| Ok(()),
            )
        });
        assert_eq!(r_reboot.outcome, BackstopOutcome::Recovered);
        assert_eq!(r_reboot.exit_code, EXIT_OK);
        assert!(r_reboot.restored_sleep);
        assert!(!r_reboot.restored_low_power);
        assert_eq!(
            *guard_reboot.cmds.lock().unwrap(),
            vec![PmsetCommand::RestoreSleep]
        );
        assert_eq!(load_state(&adir).unwrap(), None);

        // 6. Force with no session restores pmset if SleepDisabled == 1.
        let guard4 = FakeSleepGuard::new(true, false);
        let r_force = settled(|| {
            run_backstop_transaction_with(
                dir.path(),
                10,
                true,
                50_000,
                "boot-1",
                &|_, _| true,
                &healthy_sample,
                &guard4,
                &app_nap,
                &|_, _, _, _| Ok(()),
            )
        });
        assert_eq!(r_force.outcome, BackstopOutcome::Recovered);
        assert!(r_force.restored_sleep);
        assert!(!r_force.restored_low_power);
    }

    #[cfg(unix)]
    #[test]
    fn backstop_keeps_dirty_session_on_partial_failure() {
        let dir = tempfile::tempdir().unwrap();
        let adir = awake_dir(dir.path());
        save_state(&adir, &armed_session()).unwrap();

        let mut guard = FakeSleepGuard::new(true, true);
        guard.fail_restore = true;
        let app_nap = FakeAppNap::new();

        let report = run_backstop_transaction_with(
            dir.path(),
            10,
            true,
            50_000,
            "boot-1",
            &|_, _| true,
            &healthy_sample,
            &guard,
            &app_nap,
            &|_, _, _, _| Ok(()),
        );
        assert_eq!(report.outcome, BackstopOutcome::PartialFailure);
        assert_eq!(report.exit_code, EXIT_FAILED);
        // Session remains persisted with sleep_disabled_by_us still true so next tick retries!
        let remaining = load_state(&adir).unwrap().unwrap();
        assert!(remaining.runtime.sleep_disabled_by_us);
        assert!(remaining.runtime.frozen_processes.is_empty());
    }
}
