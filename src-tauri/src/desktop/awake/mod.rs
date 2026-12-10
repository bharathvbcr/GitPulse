//! macOS lid-closed Keep Awake orchestration (`AwakeManager`), monitor loop,
//! startup reconciliation, and cross-platform clean shutdown hooks.

pub mod app_nap;
pub mod audio;
pub mod backstop;
pub mod browser_throttle;
#[cfg(feature = "gui")]
pub mod commands;
pub mod display;
pub mod docker;
pub mod floors;
pub mod freezer;
pub mod hotspot;
pub mod lid;
pub mod lock;
pub mod model;
pub mod screen_lock;
pub mod setup;
pub mod sleep_guard;
pub mod store;

use self::app_nap::{apply_app_nap_overrides, restore_app_nap_overrides, PlatformAppNapPrefs};
use self::audio::{
    dismiss_waiting_device, mute_default_output, restore_connected_outputs, waiting_devices_dto,
    AudioControlling, AudioListenerGuard, PlatformAudioControl,
};
use self::browser_throttle::{
    relaunch_browser_default, scan_throttled_browsers, PlatformBrowserControl,
};
use self::display::{
    BrightnessSampler, DisplayDimming, PlatformDisplayDimmer, PlatformKeyboardBacklight,
};
use self::docker::{default_docker_socket_path, DockerDecision, DockerRule, LiveDockerProbe};
use self::floors::{FloorInput, FloorRules, LpmCause};
use self::freezer::{Freezing, PlatformFreezer};
use self::hotspot::{
    append_handoff_log, connect_hotspot_in_process, default_logs_dir, discover_wifi_interface,
    probe_wifi_status, try_restore_primary_wifi, validate_ssid, FailoverAction, FailoverMachine,
    HotspotSecretStore, PlatformHotspotSecretStore, WifiStatus,
};
use self::lid::{LidReading, LidStateMachine, LidTransition, LID_DEBOUNCE};
use self::lock::{LockError, RecoveryLockHandle};
use self::model::{
    AwakeConfig, AwakeRuntimeState, AwakeSession, AwakeSessionMode, AwakeSnapshot, AwakeSummary,
    AwakeTier, EndOutcome, EndReason, RunningAppInfo, SavedAudioOutput, SudoersSetupInfo,
    UnfinishedCommandRecord, MAX_DURATION_SECS, MIN_DURATION_SECS, SESSION_SCHEMA_VERSION,
};
use self::screen_lock::{lock_if_enabled, PlatformScreenLocker};
use self::setup::{build_sudoers_setup_info, probe_sudoers_status};
use self::sleep_guard::{
    is_foreign_sleep_disabled, PmsetCommand, ScreenAssertionKind, ScreenAwake, SleepGuardError,
    SleepGuarding,
};
#[cfg(target_os = "macos")]
use self::sleep_guard::{MacAssertionBackend, PmsetSleepGuard};
#[cfg(not(target_os = "macos"))]
use self::sleep_guard::{NoopAssertionBackend, NoopSleepGuard};
use self::store::{
    awake_dir, clear_state, load_state, quarantine_unreadable_session, save_state, StoreError,
};

use crate::sysload::{OsSensor, Sensor};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MONITOR_TICK: Duration = Duration::from_secs(2);
const IDLE_TICK: Duration = Duration::from_secs(15);
const IDLE_AUTO_AGENTS_TICK: Duration = Duration::from_secs(5);
const SUDOERS_CACHE_TTL: Duration = Duration::from_secs(60);
const PRIMARY_WIFI_RETRY_INTERVAL: Duration = Duration::from_secs(30);

static SESSION_ACTIVE: AtomicBool = AtomicBool::new(false);
static GLOBAL_MANAGER: OnceLock<Arc<AwakeManager>> = OnceLock::new();

/// Lock-free active-session flag queried every tick by `sysload::sampler`.
pub fn is_session_active() -> bool {
    SESSION_ACTIVE.load(Ordering::Acquire)
}

/// Returns the process-wide `AwakeManager` singleton.
pub fn global() -> Arc<AwakeManager> {
    GLOBAL_MANAGER
        .get_or_init(|| {
            let config_dir = crate::tool_config::default_config_dir()
                .unwrap_or_else(|| std::env::temp_dir().join("waylode-awake"));
            Arc::new(AwakeManager::new(config_dir))
        })
        .clone()
}

/// Registers the `AwakeManager` singleton, bundle ID, and summary sink
/// synchronously on the caller's thread, then spawns a supervised background
/// worker to refresh any stale LaunchAgent backstop, reconcile leftover
/// `session.json` state, start the monitor loop, and publish the initial summary.
#[cfg(feature = "gui")]
pub fn init_and_start<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Arc<AwakeManager> {
    let manager = global();
    manager.set_own_bundle_id(app.config().identifier.clone());

    let app_for_summary = app.clone();
    manager.set_summary_sink(Arc::new(move |summary| {
        let handle = app_for_summary.clone();
        let _ = app_for_summary.run_on_main_thread(move || {
            let _ = crate::desktop::set_awake_summary(&handle, summary);
        });
    }));

    let worker_manager = Arc::clone(&manager);
    if let Err(error) = crate::supervisor::spawn_once(
        "awake-startup",
        "keep awake startup",
        move || {
            if let Err(err) = backstop::refresh_if_stale() {
                log::warn!(target: "awake", "backstop LaunchAgent refresh warning: {}", err.message());
                worker_manager.push_warning(err.message().to_string());
            }

            worker_manager.reconcile_on_startup();
            worker_manager.ensure_monitor_started();
            worker_manager.publish_summary();
        },
    ) {
        log::warn!(target: "awake", "keep awake startup worker did not start: {error}");
    }

    manager
}

/// Whether an active Keep Awake session, in-flight startup reconciliation, or
/// persisted dirty journal requires cleanup before the app may quit.
pub fn needs_quit_cleanup() -> bool {
    let mgr = global();
    is_session_active() || mgr.is_reconciling() || mgr.has_persisted_dirty_state()
}

/// Ends any active Keep Awake session before app quit proceeds.
///
/// Returns `true` when it is safe to exit (`EndOutcome::lets_quit_go()`), or
/// `false` if hardware cleanup is incomplete or a privileged `pmset` child is
/// still running without an armed LaunchAgent backstop.
pub fn prepare_for_quit() -> bool {
    if !needs_quit_cleanup() {
        return true;
    }
    let outcome = global().end_for_quit();
    outcome.lets_quit_go()
}

/// Stops the monitor thread and restores any remaining awake state during teardown.
pub fn shutdown() {
    global().shutdown_manager();
}

type SummarySink = Arc<dyn Fn(Option<AwakeSummary>) + Send + Sync>;

struct AwakeInner {
    config_dir: PathBuf,
    own_bundle_id: Option<String>,
    summary_sink: Option<SummarySink>,
    session: Option<AwakeSession>,
    lid_machine: LidStateMachine,
    floors: FloorRules,
    brightness: BrightnessSampler,
    failover: FailoverMachine,
    wifi_interface: Option<String>,
    #[cfg(target_os = "macos")]
    screen_awake: Option<ScreenAwake<MacAssertionBackend>>,
    #[cfg(not(target_os = "macos"))]
    screen_awake: Option<ScreenAwake<NoopAssertionBackend>>,
    active_lpm_cause: Option<LpmCause>,
    next_audio_save_id: u64,
    audio_listener: Option<AudioListenerGuard>,
    #[cfg(target_os = "macos")]
    display_watcher: Option<lid::mac::DisplayReconfigWatcher>,
    #[cfg(target_os = "macos")]
    root_domain_watcher: Option<lid::mac::RootDomainInterestWatcher>,
    auto_idle_since: Option<Instant>,
    auto_start_suppressed_until_idle: bool,
    lid_actions_applied: bool,
    cached_sudoers_installed: Option<(bool, Instant)>,
    last_primary_ssid: Option<String>,
    last_primary_probe_at: Option<Instant>,
    waiting_audio_devices: Vec<SavedAudioOutput>,
    last_sample: Option<crate::sysload::HostSample>,
    last_lid_reading: Option<LidReading>,
    last_end_reason: Option<EndReason>,
    last_end_outcome: Option<EndOutcome>,
    last_error: Option<String>,
    warnings: Vec<String>,
    last_published_summary: Option<Option<AwakeSummary>>,
    monitor_started: bool,
    foreign_sleep_checked: bool,
}

impl AwakeInner {
    fn new(config_dir: PathBuf) -> Self {
        Self {
            config_dir,
            own_bundle_id: None,
            summary_sink: None,
            session: None,
            lid_machine: LidStateMachine::new(LidReading::Open, LID_DEBOUNCE),
            floors: FloorRules::default(),
            brightness: BrightnessSampler::new(),
            failover: FailoverMachine::new(),
            wifi_interface: None,
            screen_awake: None,
            active_lpm_cause: None,
            next_audio_save_id: 0,
            audio_listener: None,
            #[cfg(target_os = "macos")]
            display_watcher: None,
            #[cfg(target_os = "macos")]
            root_domain_watcher: None,
            auto_idle_since: None,
            auto_start_suppressed_until_idle: false,
            lid_actions_applied: false,
            cached_sudoers_installed: None,
            last_primary_ssid: None,
            last_primary_probe_at: None,
            waiting_audio_devices: Vec::new(),
            last_sample: None,
            last_lid_reading: None,
            last_end_reason: None,
            last_end_outcome: None,
            last_error: None,
            warnings: Vec::new(),
            last_published_summary: None,
            monitor_started: false,
            foreign_sleep_checked: false,
        }
    }
}

struct ReconcileGuard<'a>(&'a AtomicBool);

impl<'a> ReconcileGuard<'a> {
    fn enter(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for ReconcileGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Process-wide coordinator for Keep Awake sessions, safety floors, and hardware recovery.
pub struct AwakeManager {
    /// Serializes session lifecycle mutations (`reconcile_on_startup`, `start`,
    /// `end` / `end_for_quit`). Always acquired before `inner`.
    lifecycle_lock: Mutex<()>,
    inner: Mutex<AwakeInner>,
    wake_lock: Mutex<u64>,
    wake_cvar: Condvar,
    shutdown_flag: AtomicBool,
    audio_reconnect_pending: AtomicBool,
    reconcile_in_flight: AtomicBool,
    startup_reconciled: AtomicBool,
}

impl AwakeManager {
    pub fn new(config_dir: PathBuf) -> Self {
        Self {
            lifecycle_lock: Mutex::new(()),
            inner: Mutex::new(AwakeInner::new(config_dir)),
            wake_lock: Mutex::new(0),
            wake_cvar: Condvar::new(),
            shutdown_flag: AtomicBool::new(false),
            audio_reconnect_pending: AtomicBool::new(false),
            reconcile_in_flight: AtomicBool::new(false),
            startup_reconciled: AtomicBool::new(false),
        }
    }

    fn lock_lifecycle(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lifecycle_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_reconciling(&self) -> bool {
        self.reconcile_in_flight.load(Ordering::Acquire)
    }

    fn cached_sudoers_installed(&self) -> bool {
        if let Some((cached, at)) = self.lock_inner().cached_sudoers_installed {
            if at.elapsed() < SUDOERS_CACHE_TTL {
                return cached;
            }
        }
        let fresh = probe_sudoers_status().installed;
        self.lock_inner().cached_sudoers_installed = Some((fresh, Instant::now()));
        fresh
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, AwakeInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify_monitor(&self) {
        let mut gen = self
            .wake_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *gen = gen.wrapping_add(1);
        self.wake_cvar.notify_all();
    }

    fn set_own_bundle_id(&self, id: String) {
        self.lock_inner().own_bundle_id = Some(id);
    }

    fn set_summary_sink(&self, sink: SummarySink) {
        self.lock_inner().summary_sink = Some(sink);
    }

    fn push_warning(&self, msg: String) {
        let mut inner = self.lock_inner();
        push_unique_warning(&mut inner.warnings, msg);
    }

    pub fn has_persisted_dirty_state(&self) -> bool {
        let dir = { self.lock_inner().config_dir.clone() };
        match load_state(&awake_dir(&dir)) {
            Ok(Some(sess)) => sess.is_dirty(),
            Ok(None) => false,
            Err(_) => true,
        }
    }

    fn ensure_monitor_started(self: &Arc<Self>) {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut inner = self.lock_inner();
        if inner.monitor_started || self.shutdown_flag.load(Ordering::Acquire) {
            return;
        }
        inner.monitor_started = true;
        drop(inner);

        // Supervised: a panicking tick is recorded in Diagnostics and the loop,
        // which rebuilds its sensor from the config on entry, starts again.
        let manager = Arc::clone(self);
        let spawned = crate::supervisor::spawn_service("waylode-awake-monitor", move || {
            Arc::clone(&manager).monitor_loop()
        });
        if let Err(err) = spawned {
            log::error!(target: "awake", "failed to spawn awake monitor thread: {err}");
            self.lock_inner().monitor_started = false;
        }
    }

    /// Reconciles leftover `session.json` state from a crash/reboot.
    ///
    /// Fast-paths without acquiring the recovery flock or spawning `pmset`
    /// subprocesses when no `session.json` file exists on disk.
    pub fn reconcile_on_startup(&self) {
        let sleep_guard = platform_sleep_guard();
        self.reconcile_on_startup_with(&sleep_guard);
    }

    fn reconcile_on_startup_with(&self, sleep_guard: &dyn SleepGuarding) {
        let _reconcile_guard = ReconcileGuard::enter(&self.reconcile_in_flight);
        let _lifecycle = self.lock_lifecycle();
        self.reconcile_on_startup_locked(sleep_guard);
    }

    fn reconcile_on_startup_locked(&self, sleep_guard: &dyn SleepGuarding) {
        let config_dir = {
            let inner = self.lock_inner();
            if inner.session.is_some() {
                self.startup_reconciled.store(true, Ordering::Release);
                return;
            }
            inner.config_dir.clone()
        };
        let dir = awake_dir(&config_dir);

        // Fast path: when no `session.json` exists, skip both the recovery
        // flock and `pmset` probes. Foreign `SleepDisabled` state is checked
        // lazily when Keep Awake starts or when status is inspected.
        if let Err(err) = std::fs::symlink_metadata(store::session_path(&dir)) {
            if err.kind() == std::io::ErrorKind::NotFound {
                SESSION_ACTIVE.store(false, Ordering::Release);
                self.startup_reconciled.store(true, Ordering::Release);
                return;
            }
        }

        let lock = match RecoveryLockHandle::acquire_blocking(&config_dir) {
            Ok(lock) => lock,
            Err(err) => {
                let mut inner = self.lock_inner();
                inner.last_error = Some(format!("Startup recovery lock failed: {err}"));
                self.startup_reconciled.store(true, Ordering::Release);
                return;
            }
        };

        let current_boot = current_boot_session();

        match load_state(&dir) {
            Ok(None) => {
                drop(lock);
                SESSION_ACTIVE.store(false, Ordering::Release);
            }
            Ok(Some(mut sess)) => {
                let mut warnings = Vec::new();
                let should_recover = sess.is_dirty()
                    || sess.owner_pid != std::process::id()
                    || sess.boot_session != current_boot
                    || sess
                        .expires_at_unix_ms
                        .is_some_and(|exp| now_unix_ms() >= exp);

                if should_recover {
                    let mut disconnected_audio = Vec::new();
                    let outcome = Self::restore_session_hardware(
                        &mut sess,
                        &current_boot,
                        sleep_guard,
                        &lock,
                        &mut warnings,
                        &mut disconnected_audio,
                    );
                    if sess.runtime.saved_display_brightness.is_some()
                        || sess.runtime.saved_keyboard_brightness.is_some()
                    {
                        if sess.boot_session == current_boot
                            && read_current_lid() == Some(LidReading::Open)
                        {
                            let display = PlatformDisplayDimmer::default();
                            let keyboard = PlatformKeyboardBacklight::default();
                            let bo = {
                                let mut inner = self.lock_inner();
                                inner.brightness.saved_display =
                                    sess.runtime.saved_display_brightness;
                                inner.brightness.saved_keyboard =
                                    sess.runtime.saved_keyboard_brightness;
                                inner.brightness.restore_on_wake(
                                    Instant::now(),
                                    &display,
                                    &keyboard,
                                )
                            };
                            warnings.extend(bo.warnings);
                        }
                        sess.runtime.saved_display_brightness = None;
                        sess.runtime.saved_keyboard_brightness = None;
                    }
                    if outcome.lets_quit_go() && !sess.is_dirty() {
                        if let Err(err) = clear_state(&dir) {
                            warnings.push(format!("Could not clear recovered session.json: {err}"));
                        }
                    } else if let Err(err) = save_state(&dir, &sess) {
                        warnings.push(format!("Could not save partial recovery journal: {err}"));
                    }
                    drop(lock);
                    SESSION_ACTIVE.store(false, Ordering::Release);
                    let mut inner = self.lock_inner();
                    inner.waiting_audio_devices.extend(disconnected_audio);
                    inner.last_end_reason = Some(EndReason::Backstop);
                    inner.last_end_outcome = Some(outcome);
                    for w in warnings {
                        push_unique_warning(&mut inner.warnings, w);
                    }
                } else {
                    drop(lock);
                }
            }
            Err(StoreError::Corrupt(msg)) => {
                let mut warnings = vec![format!("Unreadable awake session.json: {msg}")];
                let mut restore_ok = true;
                if let Ok(live) = sleep_guard.probe_status() {
                    if live.sleep_disabled == Some(true) {
                        if let Err(err) = sleep_guard.restore_sleep(&lock) {
                            warnings.push(format!("Could not restore pmset disablesleep: {err}"));
                            restore_ok = false;
                        }
                    }
                }
                if restore_ok {
                    if let Err(err) = quarantine_unreadable_session(&dir) {
                        warnings.push(format!("Could not quarantine corrupt session.json: {err}"));
                    }
                }
                drop(lock);
                SESSION_ACTIVE.store(false, Ordering::Release);
                let mut inner = self.lock_inner();
                inner.last_end_outcome = Some(if restore_ok {
                    EndOutcome::JournalUnreadable
                } else {
                    EndOutcome::SessionRetained
                });
                inner.last_error = Some(msg);
                for w in warnings {
                    push_unique_warning(&mut inner.warnings, w);
                }
            }
            Err(err) => {
                drop(lock);
                SESSION_ACTIVE.store(false, Ordering::Release);
                let mut inner = self.lock_inner();
                inner.last_error = Some(format!("Startup awake state check failed: {err}"));
            }
        }
        self.startup_reconciled.store(true, Ordering::Release);
    }

    pub fn status(&self) -> Result<AwakeSnapshot, String> {
        let config_dir = { self.lock_inner().config_dir.clone() };
        let sample = sample_host(&config_dir);
        let lid_reading = read_current_lid();
        {
            let mut inner = self.lock_inner();
            inner.last_sample = Some(sample);
            if lid_reading.is_some() {
                inner.last_lid_reading = lid_reading;
            }
        }
        Ok(self.build_snapshot())
    }

    pub fn setup_info(&self) -> SudoersSetupInfo {
        let live = platform_sleep_guard().probe_status().unwrap_or_default();
        let mut inner = self.lock_inner();
        let info = build_sudoers_setup_info(
            live,
            inner.session.as_ref(),
            backstop_plist_path().as_deref(),
            std::env::current_exe().ok().as_deref(),
        );
        inner.cached_sudoers_installed = Some((info.installed, Instant::now()));
        info
    }

    pub fn running_apps(&self) -> Result<Vec<RunningAppInfo>, String> {
        let config = crate::tool_config::awake_settings();
        let own_bundle_id = { self.lock_inner().own_bundle_id.clone() };
        PlatformFreezer::default().list_running_apps(&config, own_bundle_id.as_deref())
    }

    pub fn save_settings(&self, config: AwakeConfig) -> Result<AwakeConfig, String> {
        let saved = crate::tool_config::save_awake_settings(config)?;
        self.notify_monitor();
        self.publish_summary();
        Ok(saved)
    }

    pub fn start(
        self: &Arc<Self>,
        duration_secs: Option<u64>,
        auto_agents: Option<bool>,
        screen_awake: Option<bool>,
    ) -> Result<AwakeSnapshot, String> {
        if !cfg!(target_os = "macos") {
            return Err("Lid-closed Keep Awake is only supported on macOS.".into());
        }

        let _lifecycle = self.lock_lifecycle();
        self.ensure_monitor_started();

        // If `start()` was invoked before the background startup worker ran
        // reconciliation, recover any leftover crash journal first so it is
        // never clobbered or lost.
        if !self.startup_reconciled.load(Ordering::Acquire) && self.lock_inner().session.is_none() {
            let sleep_guard = platform_sleep_guard();
            self.reconcile_on_startup_locked(&sleep_guard);
        }

        // Replace any running session cleanly first.
        if self.lock_inner().session.is_some() {
            let outcome = self.end_locked(EndReason::User);
            if !outcome.lets_quit_go() {
                return Err(
                    "Could not replace the existing Keep Awake session cleanly; recovery is still pending."
                        .into(),
                );
            }
        }

        let config = crate::tool_config::awake_settings();
        let use_auto = auto_agents.unwrap_or(config.auto_agents_enabled);
        let keep_screen = screen_awake.unwrap_or(config.keep_screen_awake);
        let dur_secs = if use_auto {
            duration_secs.unwrap_or(config.auto_agents_max_secs)
        } else {
            duration_secs.unwrap_or(config.default_duration_secs)
        }
        .clamp(MIN_DURATION_SECS, MAX_DURATION_SECS);

        let mode = if use_auto {
            AwakeSessionMode::AutoAgents {
                max_cap_secs: dur_secs,
                idle_grace_secs: config.auto_agents_grace_secs,
            }
        } else {
            AwakeSessionMode::Timed
        };

        let now_ms = now_unix_ms();
        let expires_ms = now_ms.saturating_add(dur_secs.saturating_mul(1000));
        let (owner_pid, owner_started_at_us) = current_pid_and_start();
        let boot_session = current_boot_session();

        let config_dir = { self.lock_inner().config_dir.clone() };
        let dir = awake_dir(&config_dir);

        let sudoers = probe_sudoers_status();
        self.lock_inner().cached_sudoers_installed = Some((sudoers.installed, Instant::now()));
        let sleep_guard = platform_sleep_guard();
        let mut start_warnings = Vec::new();
        let mut tier = AwakeTier::UnprivilegedAssertion;
        let mut session = AwakeSession {
            version: SESSION_SCHEMA_VERSION,
            session_id: format!("awake-{now_ms}-{owner_pid}"),
            mode,
            tier,
            started_at_unix_ms: now_ms,
            expires_at_unix_ms: Some(expires_ms),
            boot_session: boot_session.clone(),
            owner_pid,
            owner_started_at_us,
            screen_awake: keep_screen,
            runtime: AwakeRuntimeState::default(),
            unfinished_command: None,
            last_updated_unix_ms: now_ms,
        };

        let lock = RecoveryLockHandle::acquire_blocking(&config_dir)
            .map_err(|err| format!("Could not acquire Keep Awake recovery lock: {err}"))?;

        if let Ok(Some(prior)) = load_state(&dir) {
            if let Some(ref uc) = prior.unfinished_command {
                if uc.pid != 0
                    && uc.boot_session == boot_session
                    && crate::sysload::process_start_us(uc.pid).is_some()
                {
                    drop(lock);
                    return Err(format!(
                        "Cannot start Keep Awake while prior privileged pmset command (PID {}) is still running.",
                        uc.pid
                    ));
                }
            }
        }

        // Lazily check foreign `SleepDisabled` state when Keep Awake starts
        // rather than spawning `pmset` on every idle app launch.
        if !self.lock_inner().foreign_sleep_checked {
            let foreign = sleep_guard
                .probe_status()
                .ok()
                .is_some_and(|live| is_foreign_sleep_disabled(live, None));
            self.lock_inner().foreign_sleep_checked = true;
            if foreign {
                start_warnings.push(
                    "SleepDisabled is already set to 1 outside Waylode; Waylode will not overwrite foreign sleep configuration."
                        .to_string(),
                );
            }
        }

        if sudoers.installed {
            if backstop::supported() && !backstop::status().current {
                if let Err(err) = backstop::configure(true) {
                    start_warnings.push(format!(
                        "Could not arm LaunchAgent backstop: {}",
                        err.message()
                    ));
                }
            }

            let args: Vec<String> = PmsetCommand::DisableSleep
                .args()
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            session.tier = AwakeTier::LidClosedPmset;
            session.unfinished_command = Some(UnfinishedCommandRecord {
                action: PmsetCommand::DisableSleep.action_name().to_string(),
                command: "/usr/bin/pmset".to_string(),
                args,
                pid: 0,
                started_at_unix_ms: now_ms,
                boot_session: boot_session.clone(),
            });
            save_state(&dir, &session)
                .map_err(|e| format!("Failed to journal awake session: {e}"))?;

            match sleep_guard.disable_sleep(&lock) {
                Ok(()) => {
                    tier = AwakeTier::LidClosedPmset;
                    session.tier = tier;
                    session.unfinished_command = None;
                    session.runtime.sleep_disabled_by_us = true;
                    session.last_updated_unix_ms = now_unix_ms();
                    save_state(&dir, &session)
                        .map_err(|e| format!("Failed to persist awake session: {e}"))?;
                }
                Err(SleepGuardError::PrivilegedCommandRunning { pid }) => {
                    if let Some(ref mut uc) = session.unfinished_command {
                        uc.pid = pid;
                    }
                    session.runtime.sleep_disabled_by_us = true;
                    session.last_updated_unix_ms = now_unix_ms();
                    let _ = save_state(&dir, &session);
                    drop(lock);
                    let msg = format!(
                        "Privileged pmset command (PID {pid}) is still running; session retained for recovery."
                    );
                    let mut inner = self.lock_inner();
                    inner.last_end_reason = Some(EndReason::StartFailed);
                    inner.last_end_outcome = Some(EndOutcome::PrivilegedCommandRunning { pid });
                    inner.last_error = Some(msg.clone());
                    return Err(msg);
                }
                Err(err) => {
                    let need_restore = sleep_guard
                        .probe_status()
                        .ok()
                        .is_some_and(|st| st.sleep_disabled == Some(true));
                    if need_restore {
                        match sleep_guard.restore_sleep(&lock) {
                            Ok(()) => {
                                session.unfinished_command = None;
                                session.tier = AwakeTier::UnprivilegedAssertion;
                                session.runtime.sleep_disabled_by_us = false;
                                let _ = clear_state(&dir);
                                start_warnings.push(format!(
                                    "pmset disablesleep failed ({err}); restored system sleep and continuing with unprivileged power assertion (lid-open only)."
                                ));
                            }
                            Err(SleepGuardError::PrivilegedCommandRunning { pid }) => {
                                if let Some(ref mut uc) = session.unfinished_command {
                                    uc.action =
                                        PmsetCommand::RestoreSleep.action_name().to_string();
                                    uc.pid = pid;
                                }
                                session.runtime.sleep_disabled_by_us = true;
                                session.last_updated_unix_ms = now_unix_ms();
                                let _ = save_state(&dir, &session);
                                drop(lock);
                                return Err(format!(
                                    "pmset start failed and restore command (PID {pid}) is still running."
                                ));
                            }
                            Err(restore_err) => {
                                session.runtime.sleep_disabled_by_us = true;
                                session.last_updated_unix_ms = now_unix_ms();
                                let _ = save_state(&dir, &session);
                                drop(lock);
                                return Err(format!(
                                    "pmset disablesleep failed ({err}) and cleanup restore also failed ({restore_err}); journal retained."
                                ));
                            }
                        }
                    } else {
                        session.unfinished_command = None;
                        session.tier = AwakeTier::UnprivilegedAssertion;
                        session.runtime.sleep_disabled_by_us = false;
                        let _ = clear_state(&dir);
                        start_warnings.push(format!(
                            "pmset disablesleep failed ({err}); continuing with unprivileged power assertion (lid-open only)."
                        ));
                    }
                }
            }
        }

        let mut assertion = platform_screen_awake();
        let kind = if keep_screen {
            ScreenAssertionKind::DisplaySleep
        } else {
            ScreenAssertionKind::SystemSleep
        };
        if let Err(err) = assertion.acquire(kind, dur_secs) {
            if tier == AwakeTier::UnprivilegedAssertion {
                let _ = clear_state(&dir);
                drop(lock);
                return Err(format!("Could not acquire macOS sleep assertion: {err}"));
            }
            start_warnings.push(format!("Could not acquire IOKit power assertion: {err}"));
        }

        if config.disable_app_nap_for_agents && !config.agent_list.is_empty() {
            let app_nap_prefs = PlatformAppNapPrefs::default();
            let dir_for_journal = dir.clone();
            let mut session_for_journal = session.clone();
            let mut persist_journal = |overrides: &[model::AppNapOverride]| -> Result<(), String> {
                session_for_journal.runtime.app_nap_overrides = overrides.to_vec();
                session_for_journal.last_updated_unix_ms = now_unix_ms();
                save_state(&dir_for_journal, &session_for_journal).map_err(|e| e.to_string())
            };
            match apply_app_nap_overrides(
                &app_nap_prefs,
                &config.agent_list,
                &mut session.runtime.app_nap_overrides,
                &mut persist_journal,
            ) {
                Ok(app_nap_warnings) => start_warnings.extend(app_nap_warnings),
                Err(err) => start_warnings.push(err),
            }
        }

        if tier == AwakeTier::UnprivilegedAssertion {
            session.last_updated_unix_ms = now_unix_ms();
            if let Err(err) = save_state(&dir, &session) {
                start_warnings.push(format!("Could not save session.json: {err}"));
            }
        }
        drop(lock);

        // Install hardware listeners for audio reconnect & display reconfiguration.
        let mgr_audio = Arc::clone(self);
        let audio_guard = PlatformAudioControl::default()
            .start_device_listener(Box::new(move || mgr_audio.on_audio_devices_changed()))
            .ok();

        #[cfg(target_os = "macos")]
        let display_watcher = {
            let mgr_disp = Arc::clone(self);
            lid::mac::DisplayReconfigWatcher::register(Arc::new(move || mgr_disp.notify_monitor()))
                .ok()
        };
        #[cfg(target_os = "macos")]
        let root_domain_watcher = {
            let mgr_lid = Arc::clone(self);
            lid::mac::RootDomainInterestWatcher::register(Arc::new(move || {
                mgr_lid.notify_monitor()
            }))
            .ok()
        };

        let initial_lid = read_current_lid().unwrap_or(LidReading::Open);
        {
            let mut inner = self.lock_inner();
            inner.session = Some(session);
            inner.screen_awake = Some(assertion);
            inner.lid_machine = LidStateMachine::new(initial_lid, LID_DEBOUNCE);
            inner.floors.reset();
            inner.active_lpm_cause = None;
            inner.auto_idle_since = None;
            inner.auto_start_suppressed_until_idle = false;
            inner.lid_actions_applied = false;
            inner.audio_listener = audio_guard;
            #[cfg(target_os = "macos")]
            {
                inner.display_watcher = display_watcher;
                inner.root_domain_watcher = root_domain_watcher;
            }
            inner.last_lid_reading = Some(initial_lid);
            inner.last_end_reason = None;
            inner.last_end_outcome = None;
            inner.last_error = None;
            inner.warnings = start_warnings;
        }

        SESSION_ACTIVE.store(true, Ordering::Release);
        self.notify_monitor();
        self.publish_summary();
        self.status()
    }

    pub fn extend(&self, add_secs: u64) -> Result<AwakeSnapshot, String> {
        let add_secs = add_secs.clamp(MIN_DURATION_SECS, MAX_DURATION_SECS);
        let now_ms = now_unix_ms();
        let max_expires = now_ms.saturating_add(MAX_DURATION_SECS.saturating_mul(1000));

        let (config_dir, new_remaining, sess_clone) = {
            let mut guard = self.lock_inner();
            let inner = &mut *guard;
            let Some(ref mut sess) = inner.session else {
                return Err("No Keep Awake session is currently active.".into());
            };
            let current_exp = sess.expires_at_unix_ms.unwrap_or(now_ms).max(now_ms);
            let next_exp = current_exp
                .saturating_add(add_secs.saturating_mul(1000))
                .min(max_expires);
            sess.expires_at_unix_ms = Some(next_exp);
            sess.last_updated_unix_ms = now_ms;
            let rem = next_exp.saturating_sub(now_ms).div_ceil(1000).max(1);
            if let Some(ref mut assertion) = inner.screen_awake {
                if let Err(err) = assertion.renew(rem) {
                    push_unique_warning(
                        &mut inner.warnings,
                        format!("Could not renew IOKit power assertion: {err}"),
                    );
                }
            }
            (inner.config_dir.clone(), rem, sess.clone())
        };

        let _ = new_remaining;
        if let Ok(_lock) = RecoveryLockHandle::acquire_blocking(&config_dir) {
            if let Err(err) = save_state(&awake_dir(&config_dir), &sess_clone) {
                self.push_warning(format!("Could not persist extended session.json: {err}"));
            }
        }

        self.notify_monitor();
        self.publish_summary();
        self.status()
    }

    pub fn end_from_user(&self) -> Result<AwakeSnapshot, String> {
        let outcome = self.end(EndReason::User);
        if !outcome.lets_quit_go() && !matches!(outcome, EndOutcome::Restored) {
            self.push_warning(format!("Keep Awake ended with status {outcome:?}"));
        }
        self.status()
    }

    pub fn end_for_quit(&self) -> EndOutcome {
        self.end(EndReason::Quit)
    }

    pub fn end(&self, reason: EndReason) -> EndOutcome {
        let _lifecycle = self.lock_lifecycle();
        self.end_locked(reason)
    }

    fn end_locked(&self, reason: EndReason) -> EndOutcome {
        let (config_dir, sess_opt, was_dimmed) = {
            let mut inner = self.lock_inner();
            let sess = inner.session.take();
            let was_dimmed = inner.brightness.dimmed_by_us;
            inner.audio_listener = None;
            #[cfg(target_os = "macos")]
            {
                inner.display_watcher = None;
                inner.root_domain_watcher = None;
            }
            if let Some(mut assertion) = inner.screen_awake.take() {
                let _ = assertion.release();
            }
            if matches!(
                reason,
                EndReason::User
                    | EndReason::BatteryFloor
                    | EndReason::BatteryUnreadable
                    | EndReason::ThermalCritical
                    | EndReason::ThermalSeriousSustained
            ) {
                inner.auto_start_suppressed_until_idle = true;
            }
            inner.active_lpm_cause = None;
            inner.auto_idle_since = None;
            inner.lid_actions_applied = false;
            inner.floors.reset();
            inner.failover.reset();
            inner.last_primary_probe_at = None;
            (inner.config_dir.clone(), sess, was_dimmed)
        };

        let dir = awake_dir(&config_dir);
        let mut sess = match sess_opt {
            Some(s) => s,
            None => match load_state(&dir) {
                Ok(Some(disk_sess)) => disk_sess,
                _ => {
                    SESSION_ACTIVE.store(false, Ordering::Release);
                    self.publish_summary();
                    return EndOutcome::Restored;
                }
            },
        };

        let lock = match RecoveryLockHandle::acquire_blocking(&config_dir) {
            Ok(lock) => lock,
            Err(LockError::Busy) => {
                let mut inner = self.lock_inner();
                inner.session = Some(sess);
                inner.last_end_reason = Some(reason);
                inner.last_end_outcome = Some(EndOutcome::Locked);
                return EndOutcome::Locked;
            }
            Err(err) => {
                let mut inner = self.lock_inner();
                inner.session = Some(sess);
                inner.last_end_reason = Some(reason);
                inner.last_end_outcome = Some(EndOutcome::SessionRetained);
                inner.last_error = Some(format!("Recovery lock error: {err}"));
                return EndOutcome::SessionRetained;
            }
        };

        let mut warnings = Vec::new();
        let mut disconnected_audio = Vec::new();
        let current_boot = current_boot_session();
        let sleep_guard = platform_sleep_guard();

        let outcome = Self::restore_session_hardware(
            &mut sess,
            &current_boot,
            &sleep_guard,
            &lock,
            &mut warnings,
            &mut disconnected_audio,
        );

        let live_lid_now = read_current_lid();
        let lid_open_now = matches!(live_lid_now, Some(LidReading::Open) | None);
        let brightness_outcome = {
            let mut inner = self.lock_inner();
            if (was_dimmed || inner.brightness.dimmed_by_us) && lid_open_now {
                let display = PlatformDisplayDimmer::default();
                let keyboard = PlatformKeyboardBacklight::default();
                Some(
                    inner
                        .brightness
                        .restore_on_wake(Instant::now(), &display, &keyboard),
                )
            } else {
                inner.brightness.dimmed_by_us = false;
                inner.brightness.saved_display = None;
                inner.brightness.saved_keyboard = None;
                None
            }
        };
        if let Some(bo) = brightness_outcome {
            warnings.extend(bo.warnings);
        }
        sess.runtime.saved_display_brightness = None;
        sess.runtime.saved_keyboard_brightness = None;

        let sleep_restored = !sess.runtime.sleep_disabled_by_us;
        if outcome.lets_quit_go() && !sess.is_dirty() {
            if let Err(err) = clear_state(&dir) {
                warnings.push(format!("Could not remove session.json: {err}"));
            }
        } else if let Err(err) = save_state(&dir, &sess) {
            warnings.push(format!("Could not save session.json: {err}"));
        }
        drop(lock);

        SESSION_ACTIVE.store(false, Ordering::Release);
        {
            let mut inner = self.lock_inner();
            inner.waiting_audio_devices.extend(disconnected_audio);
            inner.last_end_reason = Some(reason);
            inner.last_end_outcome = Some(outcome);
            for w in warnings {
                push_unique_warning(&mut inner.warnings, w);
            }
            if !outcome.lets_quit_go() {
                inner.last_error = Some(format!("Session end incomplete ({outcome:?})"));
            }
        }

        self.notify_monitor();
        self.publish_summary();

        if sleep_restored
            && reason.sleeps_closed_lid()
            && read_current_lid() == Some(LidReading::Closed)
        {
            if let Err(err) = trigger_closed_lid_sleep() {
                log::warn!(target: "awake", "{err}");
                self.push_warning(err);
            }
        }

        outcome
    }

    pub fn relaunch_browser(&self, pid: i32, bundle_id: &str) -> Result<AwakeSnapshot, String> {
        let ctrl = PlatformBrowserControl::default();
        let expected_started_at_us = scan_throttled_browsers(&ctrl)
            .into_iter()
            .find(|b| b.pid == pid && b.bundle_id == bundle_id)
            .map(|b| b.started_at_us)
            .or_else(|| u32::try_from(pid).ok().and_then(crate::sysload::process_start_us))
            .ok_or_else(|| {
                format!("Browser {bundle_id} (pid {pid}) is no longer running or start time is unavailable")
            })?;
        relaunch_browser_default(&ctrl, bundle_id, pid, expected_started_at_us)?;
        self.status()
    }

    pub fn dismiss_audio_device(&self, save_id: u64) -> Result<AwakeSnapshot, String> {
        let config_dir = { self.lock_inner().config_dir.clone() };
        let lock = RecoveryLockHandle::acquire_blocking(&config_dir)
            .map_err(|e| format!("Could not acquire Keep Awake recovery lock: {e}"))?;
        let mut removed = false;
        let mut session_to_save: Option<(PathBuf, AwakeSession)> = None;
        {
            let mut inner = self.lock_inner();
            if dismiss_waiting_device(&mut inner.waiting_audio_devices, save_id) {
                removed = true;
            }
            let dir = awake_dir(&inner.config_dir);
            if let Some(ref mut sess) = inner.session {
                if dismiss_waiting_device(&mut sess.runtime.saved_audio_outputs, save_id) {
                    removed = true;
                    sess.last_updated_unix_ms = now_unix_ms();
                    session_to_save = Some((dir, sess.clone()));
                }
            }
        }
        if let Some((dir, sess)) = session_to_save {
            if let Err(err) = save_state(&dir, &sess) {
                self.push_warning(format!("Could not persist dismissed audio device: {err}"));
            }
        }
        drop(lock);
        if !removed {
            return Err(format!("No waiting audio device with save_id {save_id}"));
        }
        self.status()
    }

    pub fn save_hotspot_secret(&self, ssid: &str, password: &str) -> Result<(), String> {
        let ssid = validate_ssid(ssid)?;
        if password.is_empty() || password.len() > 256 || password.chars().any(char::is_control) {
            return Err(
                "Hotspot password must be 1..=256 characters with no control characters.".into(),
            );
        }
        PlatformHotspotSecretStore::default().save_secret(ssid, password)
    }

    pub fn delete_hotspot_secret(&self, ssid: &str) -> Result<(), String> {
        let ssid = validate_ssid(ssid)?;
        PlatformHotspotSecretStore::default().delete_secret(ssid)
    }

    pub fn shutdown_manager(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        if is_session_active() || self.has_persisted_dirty_state() {
            let _ = self.end(EndReason::Quit);
        }
        self.notify_monitor();
    }

    fn on_audio_devices_changed(&self) {
        // Defer CoreAudio enumeration and disk writes to the monitor thread rather
        // than running inside the CoreAudio HAL notification callback.
        self.audio_reconnect_pending.store(true, Ordering::Release);
        self.notify_monitor();
    }

    fn restore_reconnected_audio(&self) {
        let audio = PlatformAudioControl::default();
        if !audio.is_supported() {
            return;
        }
        let (config_dir, has_waiting_idle, can_restore_session) = {
            let inner = self.lock_inner();
            let has_waiting_idle = !inner.waiting_audio_devices.is_empty();
            let lid_closed =
                inner.lid_actions_applied || inner.lid_machine.stable() == LidReading::Closed;
            let has_session_audio = inner
                .session
                .as_ref()
                .is_some_and(|s| !s.runtime.saved_audio_outputs.is_empty());
            (
                inner.config_dir.clone(),
                has_waiting_idle,
                has_session_audio && !lid_closed,
            )
        };
        if !has_waiting_idle && !can_restore_session {
            return;
        }

        if has_waiting_idle {
            let mut inner = self.lock_inner();
            if let Err(err) = restore_connected_outputs(&audio, &mut inner.waiting_audio_devices) {
                push_unique_warning(&mut inner.warnings, err);
            }
        }
        if !can_restore_session {
            return;
        }

        let Ok(lock) = RecoveryLockHandle::try_acquire(&config_dir) else {
            return;
        };
        let session_to_save = {
            let mut inner = self.lock_inner();
            let lid_closed =
                inner.lid_actions_applied || inner.lid_machine.stable() == LidReading::Closed;
            let mut audio_err: Option<String> = None;
            let saved = if lid_closed {
                None
            } else if let Some(ref mut sess) = inner.session {
                if !sess.runtime.saved_audio_outputs.is_empty() {
                    let before = sess.runtime.saved_audio_outputs.len();
                    if let Err(err) =
                        restore_connected_outputs(&audio, &mut sess.runtime.saved_audio_outputs)
                    {
                        audio_err = Some(err);
                    }
                    if sess.runtime.saved_audio_outputs.len() != before {
                        sess.last_updated_unix_ms = now_unix_ms();
                        Some((awake_dir(&config_dir), sess.clone()))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(err) = audio_err {
                push_unique_warning(&mut inner.warnings, err);
            }
            saved
        };
        if let Some((dir, sess)) = session_to_save {
            let _ = save_state(&dir, &sess);
        }
        drop(lock);
    }

    fn restore_session_hardware(
        sess: &mut AwakeSession,
        current_boot: &str,
        sleep_guard: &dyn SleepGuarding,
        lock: &RecoveryLockHandle,
        warnings: &mut Vec<String>,
        disconnected_audio: &mut Vec<SavedAudioOutput>,
    ) -> EndOutcome {
        let mut stuck_pid: Option<(u32, PmsetCommand)> = None;

        if sess.runtime.sleep_disabled_by_us {
            match sleep_guard.restore_sleep(lock) {
                Ok(()) | Err(SleepGuardError::Unsupported) => {
                    sess.runtime.sleep_disabled_by_us = false;
                }
                Err(SleepGuardError::PrivilegedCommandRunning { pid }) => {
                    stuck_pid.get_or_insert((pid, PmsetCommand::RestoreSleep));
                    warnings.push(format!(
                        "Privileged pmset restore_sleep (PID {pid}) is still running."
                    ));
                }
                Err(err) => {
                    warnings.push(format!("Could not restore pmset disablesleep: {err}"));
                }
            }
        }

        if sess.runtime.low_power_set_by_us {
            if sess.runtime.low_power_boot_session.as_deref() != Some(current_boot) {
                sess.runtime.low_power_set_by_us = false;
                sess.runtime.low_power_boot_session = None;
            } else {
                match sleep_guard.set_low_power_mode(false, lock) {
                    Ok(()) | Err(SleepGuardError::Unsupported) => {
                        sess.runtime.low_power_set_by_us = false;
                        sess.runtime.low_power_boot_session = None;
                    }
                    Err(SleepGuardError::PrivilegedCommandRunning { pid }) => {
                        stuck_pid.get_or_insert((pid, PmsetCommand::DisableLowPower));
                        warnings.push(format!(
                            "Privileged pmset disable_low_power (PID {pid}) is still running."
                        ));
                    }
                    Err(err) => {
                        warnings.push(format!("Could not restore pmset lowpowermode: {err}"));
                    }
                }
            }
        }

        if !sess.runtime.frozen_processes.is_empty() {
            let freezer = PlatformFreezer::default();
            let (still_frozen, thaw_errs) =
                freezer.thaw_processes(&sess.runtime.frozen_processes, current_boot);
            sess.runtime.frozen_processes = still_frozen;
            sess.runtime.docker_frozen = sess
                .runtime
                .frozen_processes
                .iter()
                .any(|p| p.bundle_id.as_deref() == Some(docker::DOCKER_BUNDLE_ID));
            warnings.extend(thaw_errs);
        } else {
            sess.runtime.docker_frozen = false;
        }

        if !sess.runtime.app_nap_overrides.is_empty() {
            let prefs = PlatformAppNapPrefs::default();
            let app_nap_warnings =
                restore_app_nap_overrides(&prefs, &mut sess.runtime.app_nap_overrides);
            warnings.extend(app_nap_warnings);
        }

        if !sess.runtime.saved_audio_outputs.is_empty() {
            let audio = PlatformAudioControl::default();
            match restore_connected_outputs(&audio, &mut sess.runtime.saved_audio_outputs) {
                Ok(audio_warnings) => warnings.extend(audio_warnings),
                Err(err) => warnings.push(format!("Audio restore error: {err}")),
            }
            if !sess.runtime.saved_audio_outputs.is_empty() {
                disconnected_audio.append(&mut sess.runtime.saved_audio_outputs);
            }
        }

        sess.last_updated_unix_ms = now_unix_ms();

        if let Some((pid, cmd)) = stuck_pid {
            sess.unfinished_command = Some(UnfinishedCommandRecord {
                action: cmd.action_name().to_string(),
                command: "/usr/bin/pmset".to_string(),
                args: cmd.args().iter().map(|s| (*s).to_string()).collect(),
                pid,
                started_at_unix_ms: now_unix_ms(),
                boot_session: current_boot.to_string(),
            });
            return EndOutcome::PrivilegedCommandRunning { pid };
        }

        sess.unfinished_command = None;

        if sess.runtime.sleep_disabled_by_us
            || sess.runtime.low_power_set_by_us
            || !sess.runtime.frozen_processes.is_empty()
            || !sess.runtime.app_nap_overrides.is_empty()
        {
            EndOutcome::Incomplete {
                agent_armed: backstop::status().installed,
            }
        } else {
            EndOutcome::Restored
        }
    }

    fn monitor_loop(self: Arc<Self>) {
        let config_dir = { self.lock_inner().config_dir.clone() };
        let mut sensor = OsSensor::new(&config_dir);
        while !self.shutdown_flag.load(Ordering::Acquire) {
            if self.audio_reconnect_pending.swap(false, Ordering::AcqRel) {
                self.restore_reconnected_audio();
            }
            let active = self.lock_inner().session.is_some();
            if active {
                self.monitor_tick(&mut sensor);
            } else {
                self.idle_tick();
            }

            let still_active = self.lock_inner().session.is_some();
            let timeout = if still_active {
                MONITOR_TICK
            } else if crate::tool_config::awake_settings().auto_agents_enabled {
                IDLE_AUTO_AGENTS_TICK
            } else {
                IDLE_TICK
            };
            let guard = self
                .wake_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let _ = self.wake_cvar.wait_timeout(guard, timeout);
        }
    }

    fn idle_tick(self: &Arc<Self>) {
        self.restore_reconnected_audio();
        let display = PlatformDisplayDimmer::default();
        let keyboard = PlatformKeyboardBacklight::default();
        let outcome = {
            let mut inner = self.lock_inner();
            inner
                .brightness
                .reassert_if_due(Instant::now(), &display, &keyboard)
        };
        if let Some(o) = outcome {
            for w in o.warnings {
                self.push_warning(w);
            }
        }

        let config = crate::tool_config::awake_settings();
        if config.auto_agents_enabled && cfg!(target_os = "macos") {
            let config_dir = { self.lock_inner().config_dir.clone() };
            let busy = crate::sysload::sampler::active_agent_work_present(&config_dir);
            let should_start = {
                let mut inner = self.lock_inner();
                if !busy {
                    inner.auto_start_suppressed_until_idle = false;
                    false
                } else {
                    !inner.auto_start_suppressed_until_idle && inner.session.is_none()
                }
            };
            if should_start {
                if let Err(err) = self.start(None, Some(true), None) {
                    self.push_warning(format!("Auto-awake start failed: {err}"));
                }
            }
        }
    }

    fn monitor_tick(&self, sensor: &mut OsSensor) {
        let config = crate::tool_config::awake_settings();
        let config_dir = { self.lock_inner().config_dir.clone() };
        let sample = sensor.sample();
        let raw_lid = read_current_lid();
        let now = Instant::now();
        let now_ms = now_unix_ms();

        self.restore_reconnected_audio();

        // 1. Check brightness reassert & sample open-lid baseline.
        let display = PlatformDisplayDimmer::default();
        let keyboard = PlatformKeyboardBacklight::default();
        let reassert_outcome = {
            let mut inner = self.lock_inner();
            inner.last_sample = Some(sample);
            if let Some(r) = raw_lid {
                inner.last_lid_reading = Some(r);
            }
            let r_eff = raw_lid.unwrap_or(LidReading::Open);
            if r_eff == LidReading::Open {
                inner
                    .brightness
                    .sample_open_lid(now, true, &display, &keyboard);
            }
            inner.brightness.reassert_if_due(now, &display, &keyboard)
        };
        if let Some(ro) = reassert_outcome {
            for w in ro.warnings {
                self.push_warning(w);
            }
        }

        // 2. Check timer expiration & AutoAgents idle termination.
        let (expired, auto_mode_info) = {
            let inner = self.lock_inner();
            let Some(ref sess) = inner.session else {
                return;
            };
            let expired = sess.expires_at_unix_ms.is_some_and(|exp| now_ms >= exp);
            (expired, sess.mode)
        };
        if expired {
            let _ = self.end(EndReason::Timer);
            return;
        }

        if let AwakeSessionMode::AutoAgents {
            idle_grace_secs, ..
        } = auto_mode_info
        {
            let busy = crate::sysload::sampler::active_agent_work_present(&config_dir);
            let mut inner = self.lock_inner();
            if busy {
                inner.auto_idle_since = None;
            } else {
                let since = *inner.auto_idle_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= Duration::from_secs(idle_grace_secs) {
                    drop(inner);
                    let _ = self.end(EndReason::AgentsIdle);
                    return;
                }
            }
        }

        // 3. Evaluate debounced lid transitions.
        let (transition, stable_lid) = {
            let mut inner = self.lock_inner();
            let reading = raw_lid.unwrap_or(LidReading::Open);
            let t = inner.lid_machine.observe(now, reading);
            (t, inner.lid_machine.stable())
        };
        if let Some(t) = transition {
            match t {
                LidTransition::Closed { at_desk: false } => {
                    self.apply_lid_closed_actions(&config, now, true);
                }
                LidTransition::ClosedByDisplayLoss => {
                    self.apply_lid_closed_actions(&config, now, false);
                }
                LidTransition::ClosedDisplaysUnknown => {
                    self.push_warning(
                        "Lid closed while display list is unavailable; skipping lid-close freeze/dim until displays are readable."
                            .to_string(),
                    );
                }
                LidTransition::Closed { at_desk: true } | LidTransition::DockedWhileClosed => {
                    self.undo_lid_closed_actions(now, false);
                }
                LidTransition::Opened => {
                    self.undo_lid_closed_actions(now, true);
                }
            }
        }

        // 4. Evaluate battery & thermal floors + LPM priority (`Thermal > Battery > Lid`).
        let decision = {
            let mut inner = self.lock_inner();
            inner.floors.evaluate(
                FloorInput {
                    now,
                    lid: stable_lid,
                    power: sample.power,
                    battery_present: sample.battery_present,
                    battery_pct: sample.battery_pct,
                    battery_charging: sample.battery_charging,
                    thermal: sample.thermal,
                },
                &config,
            )
        };
        if let Some(reason) = decision.end_reason {
            let _ = self.end(reason);
            return;
        }

        self.sync_low_power_mode(decision.desired_lpm, stable_lid == LidReading::Open);

        // 5. Evaluate Wi-Fi hotspot failover if enabled.
        self.tick_hotspot(&config, now);

        // 6. Publish compact summary if changed.
        self.publish_summary();
    }

    fn apply_lid_closed_actions(
        &self,
        config: &AwakeConfig,
        _now: Instant,
        allow_display_dim: bool,
    ) {
        let (already_applied, tier, config_dir, own_bundle_id, mut next_save_id, existing_frozen) = {
            let inner = self.lock_inner();
            let Some(ref sess) = inner.session else {
                return;
            };
            (
                inner.lid_actions_applied,
                sess.tier,
                inner.config_dir.clone(),
                inner.own_bundle_id.clone(),
                inner.next_audio_save_id,
                sess.runtime.frozen_processes.clone(),
            )
        };
        if already_applied || tier != AwakeTier::LidClosedPmset {
            return;
        }

        let Ok(lock) = RecoveryLockHandle::acquire_blocking(&config_dir) else {
            self.push_warning("Could not acquire recovery lock for lid-close actions.".into());
            return;
        };
        let dir = awake_dir(&config_dir);

        let display = PlatformDisplayDimmer::default();
        let keyboard = PlatformKeyboardBacklight::default();
        let locker = PlatformScreenLocker::default();
        let audio = PlatformAudioControl::default();
        let freezer = PlatformFreezer::default();
        let current_boot = current_boot_session();

        let mut warnings = Vec::new();

        // 1. Journal & dim display/keyboard brightness (built-in display only when allowed & online).
        if config.darken_display_on_lid_close {
            let noop_disp = display::NoopDisplayDimmer;
            let disp_ref: &dyn display::DisplayDimming =
                if allow_display_dim && display.has_builtin_display() {
                    &display
                } else {
                    &noop_disp
                };
            let outcome = {
                let mut inner = self.lock_inner();
                inner.brightness.dim_on_lid_close(disp_ref, &keyboard)
            };
            warnings.extend(outcome.warnings);
            if outcome.saved_display_brightness.is_some()
                || outcome.saved_keyboard_brightness.is_some()
            {
                let pre_save = {
                    let mut inner = self.lock_inner();
                    if let Some(ref mut sess) = inner.session {
                        if outcome.saved_display_brightness.is_some() {
                            sess.runtime.saved_display_brightness =
                                outcome.saved_display_brightness;
                        }
                        if outcome.saved_keyboard_brightness.is_some() {
                            sess.runtime.saved_keyboard_brightness =
                                outcome.saved_keyboard_brightness;
                        }
                        sess.last_updated_unix_ms = now_unix_ms();
                        Some(sess.clone())
                    } else {
                        None
                    }
                };
                if let Some(sess) = pre_save {
                    let _ = save_state(&dir, &sess);
                }
            }
        }

        if config.lock_screen_on_lid_close {
            if let Err(err) = lock_if_enabled(true, &locker) {
                warnings.push(format!("Could not lock screen on lid close: {err}"));
            }
        }

        // 2. Mute active CoreAudio output & immediately journal saved audio state.
        if config.mute_on_lid_close {
            let mut newly_saved_audio = Vec::new();
            match mute_default_output(&audio, &mut newly_saved_audio, &mut next_save_id) {
                Ok(w) => warnings.extend(w),
                Err(err) => warnings.push(format!("Could not mute output on lid close: {err}")),
            }
            if !newly_saved_audio.is_empty() {
                let pre_save = {
                    let mut inner = self.lock_inner();
                    inner.next_audio_save_id = next_save_id;
                    if let Some(ref mut sess) = inner.session {
                        sess.runtime.saved_audio_outputs.extend(newly_saved_audio);
                        sess.last_updated_unix_ms = now_unix_ms();
                        Some(sess.clone())
                    } else {
                        None
                    }
                };
                if let Some(sess) = pre_save {
                    let _ = save_state(&dir, &sess);
                }
            }
        }

        // 3. Journal EACH PID into session.json BEFORE sending SIGSTOP.
        let mut journal_before_stop = |entry: &model::FrozenProcess| -> Result<(), String> {
            let sess_snapshot = {
                let mut inner = self.lock_inner();
                let Some(ref mut sess) = inner.session else {
                    return Err("session ended before freeze".into());
                };
                if !sess
                    .runtime
                    .frozen_processes
                    .iter()
                    .any(|p| p.pid == entry.pid && p.started_at_us == entry.started_at_us)
                {
                    sess.runtime.frozen_processes.push(entry.clone());
                }
                if entry.bundle_id.as_deref() == Some(docker::DOCKER_BUNDLE_ID) {
                    sess.runtime.docker_frozen = true;
                }
                sess.last_updated_unix_ms = now_unix_ms();
                sess.clone()
            };
            save_state(&dir, &sess_snapshot).map_err(|e| e.to_string())
        };

        let newly_frozen = match freezer.freeze_candidates_journaled(
            config,
            &config_dir,
            own_bundle_id.as_deref(),
            &current_boot,
            &existing_frozen,
            &mut journal_before_stop,
        ) {
            Ok(list) => list,
            Err(err) => {
                warnings.push(format!("App freezer scan error: {err}"));
                Vec::new()
            }
        };

        let mut docker_frozen_procs = Vec::new();
        if config.docker_rule {
            if let Some(sock) = default_docker_socket_path() {
                let probe = LiveDockerProbe;
                let rule = DockerRule::new(&probe, sock);
                let is_cancelled =
                    || self.shutdown_flag.load(Ordering::Acquire) || !is_session_active();
                if rule.evaluate_with_double_check(&is_cancelled) == DockerDecision::FreezeAllowed {
                    let mut combined = existing_frozen.clone();
                    combined.extend(newly_frozen.iter().cloned());
                    match freezer.freeze_docker_processes_journaled(
                        &config_dir,
                        &current_boot,
                        &combined,
                        &mut journal_before_stop,
                    ) {
                        Ok(docker_procs) => {
                            docker_frozen_procs = docker_procs;
                        }
                        Err(err) => warnings.push(format!("Docker freeze error: {err}")),
                    }
                }
            }
        }

        // Reconcile frozen_processes with actually stopped PIDs so skipped SIGSTOPs
        // don't stay in the journal unnecessarily, then persist final state while
        // still holding RecoveryLockHandle.
        let mut confirmed = existing_frozen;
        confirmed.extend(newly_frozen);
        confirmed.extend(docker_frozen_procs);

        let sess_to_save = {
            let mut inner = self.lock_inner();
            inner.next_audio_save_id = next_save_id;
            inner.lid_actions_applied = true;
            for w in warnings {
                push_unique_warning(&mut inner.warnings, w);
            }
            if let Some(ref mut sess) = inner.session {
                sess.runtime.frozen_processes = confirmed;
                sess.runtime.docker_frozen = sess
                    .runtime
                    .frozen_processes
                    .iter()
                    .any(|p| p.bundle_id.as_deref() == Some(docker::DOCKER_BUNDLE_ID));
                sess.last_updated_unix_ms = now_unix_ms();
                Some(sess.clone())
            } else {
                None
            }
        };

        if let Some(sess) = sess_to_save {
            if let Err(err) = save_state(&dir, &sess) {
                self.push_warning(format!(
                    "Could not save awake session after lid close: {err}"
                ));
            }
        }
        drop(lock);
    }

    fn undo_lid_closed_actions(&self, now: Instant, allow_brightness_restore: bool) {
        let (config_dir, frozen_to_thaw, mut audio_to_restore, was_applied) = {
            let mut inner = self.lock_inner();
            let was_applied = inner.lid_actions_applied;
            inner.lid_actions_applied = false;
            let (frozen, audio) = match inner.session {
                Some(ref mut sess) => (
                    std::mem::take(&mut sess.runtime.frozen_processes),
                    std::mem::take(&mut sess.runtime.saved_audio_outputs),
                ),
                None => (Vec::new(), Vec::new()),
            };
            (inner.config_dir.clone(), frozen, audio, was_applied)
        };

        if !was_applied && frozen_to_thaw.is_empty() && audio_to_restore.is_empty() {
            return;
        }

        let lock = RecoveryLockHandle::acquire_blocking(&config_dir).ok();
        let display = PlatformDisplayDimmer::default();
        let keyboard = PlatformKeyboardBacklight::default();
        let brightness_outcome = if allow_brightness_restore {
            let mut inner = self.lock_inner();
            if inner.brightness.dimmed_by_us {
                Some(inner.brightness.restore_on_wake(now, &display, &keyboard))
            } else {
                None
            }
        } else {
            // DockedWhileClosed / ClosedAtDesk: internal display remains shut, so clear
            // dimmed state without touching the offline built-in panel or external displays.
            let mut inner = self.lock_inner();
            inner.brightness.dimmed_by_us = false;
            inner.brightness.saved_display = None;
            inner.brightness.saved_keyboard = None;
            None
        };

        let freezer = PlatformFreezer::default();
        let current_boot = current_boot_session();
        let (still_frozen, thaw_errs) = if !frozen_to_thaw.is_empty() {
            freezer.thaw_processes(&frozen_to_thaw, &current_boot)
        } else {
            (Vec::new(), Vec::new())
        };

        let mut warnings = Vec::new();
        if let Some(bo) = brightness_outcome {
            warnings.extend(bo.warnings);
        }
        warnings.extend(thaw_errs);

        if !audio_to_restore.is_empty() {
            let audio = PlatformAudioControl::default();
            match restore_connected_outputs(&audio, &mut audio_to_restore) {
                Ok(w) => warnings.extend(w),
                Err(err) => warnings.push(format!("Audio restore on wake error: {err}")),
            }
        }

        let sess_to_save = {
            let mut inner = self.lock_inner();
            for w in warnings {
                push_unique_warning(&mut inner.warnings, w);
            }
            if let Some(ref mut sess) = inner.session {
                sess.runtime.saved_display_brightness = None;
                sess.runtime.saved_keyboard_brightness = None;
                sess.runtime.frozen_processes = still_frozen;
                sess.runtime.docker_frozen = sess
                    .runtime
                    .frozen_processes
                    .iter()
                    .any(|p| p.bundle_id.as_deref() == Some(docker::DOCKER_BUNDLE_ID));
                sess.runtime.saved_audio_outputs = audio_to_restore;
                sess.last_updated_unix_ms = now_unix_ms();
                Some(sess.clone())
            } else {
                inner.waiting_audio_devices.extend(audio_to_restore);
                None
            }
        };

        if let Some(sess) = sess_to_save {
            let _ = save_state(&awake_dir(&config_dir), &sess);
        }
        drop(lock);
    }

    fn sync_low_power_mode(&self, desired: Option<LpmCause>, lid_open: bool) {
        let (config_dir, current_cause, tier, need_enable, need_disable) = {
            let mut inner = self.lock_inner();
            let Some(ref sess) = inner.session else {
                return;
            };
            let current = inner.active_lpm_cause;
            let tier = sess.tier;
            let need_enable = current.is_none() && desired.is_some();
            let need_disable = current.is_some() && desired.is_none();
            if need_enable {
                let display = PlatformDisplayDimmer::default();
                let keyboard = PlatformKeyboardBacklight::default();
                inner
                    .brightness
                    .capture_pre_lpm(lid_open, &display, &keyboard);
            }
            if desired != current {
                inner.active_lpm_cause = desired;
            }
            (
                inner.config_dir.clone(),
                current,
                tier,
                need_enable,
                need_disable,
            )
        };
        let _ = current_cause;
        if (!need_enable && !need_disable) || tier != AwakeTier::LidClosedPmset {
            return;
        }

        let Ok(lock) = RecoveryLockHandle::try_acquire(&config_dir) else {
            return;
        };
        let sleep_guard = platform_sleep_guard();
        let dir = awake_dir(&config_dir);

        if need_enable {
            // Respect user-owned Low Power Mode / High Power Mode (powermode 2):
            // only take LPM ownership when battery Low Power Mode is confirmed off.
            match sleep_guard.probe_status() {
                Ok(live) if live.low_power_mode == Some(false) => {
                    // Journal-before-mutate: persist low_power_set_by_us BEFORE calling pmset.
                    let boot = current_boot_session();
                    let pre_save = {
                        let mut inner = self.lock_inner();
                        inner.session.as_mut().map(|sess| {
                            sess.runtime.low_power_set_by_us = true;
                            sess.runtime.low_power_boot_session = Some(boot.clone());
                            sess.last_updated_unix_ms = now_unix_ms();
                            sess.clone()
                        })
                    };
                    if let Some(sess) = pre_save {
                        if let Err(err) = save_state(&dir, &sess) {
                            let mut inner = self.lock_inner();
                            if let Some(ref mut s) = inner.session {
                                s.runtime.low_power_set_by_us = false;
                                s.runtime.low_power_boot_session = None;
                            }
                            inner.active_lpm_cause = None;
                            push_unique_warning(
                                &mut inner.warnings,
                                format!("Could not journal Low Power Mode state: {err}"),
                            );
                            return;
                        }
                    }

                    match sleep_guard.set_low_power_mode(true, &lock) {
                        Ok(()) => {}
                        Err(SleepGuardError::PrivilegedCommandRunning { pid }) => {
                            let sess_save = {
                                let mut inner = self.lock_inner();
                                push_unique_warning(
                                    &mut inner.warnings,
                                    format!(
                                        "Low Power Mode pmset command (PID {pid}) still running"
                                    ),
                                );
                                inner.session.as_mut().map(|sess| {
                                    sess.unfinished_command = Some(UnfinishedCommandRecord {
                                        action: PmsetCommand::EnableLowPower
                                            .action_name()
                                            .to_string(),
                                        command: "/usr/bin/pmset".to_string(),
                                        args: PmsetCommand::EnableLowPower
                                            .args()
                                            .iter()
                                            .map(|s| (*s).to_string())
                                            .collect(),
                                        pid,
                                        started_at_unix_ms: now_unix_ms(),
                                        boot_session: boot,
                                    });
                                    sess.clone()
                                })
                            };
                            if let Some(sess) = sess_save {
                                let _ = save_state(&dir, &sess);
                            }
                        }
                        Err(err) => {
                            let rollback = {
                                let mut inner = self.lock_inner();
                                inner.active_lpm_cause = None;
                                if !matches!(err, SleepGuardError::Unsupported) {
                                    push_unique_warning(
                                        &mut inner.warnings,
                                        format!("Could not enable Low Power Mode: {err}"),
                                    );
                                }
                                inner.session.as_mut().map(|sess| {
                                    sess.runtime.low_power_set_by_us = false;
                                    sess.runtime.low_power_boot_session = None;
                                    sess.last_updated_unix_ms = now_unix_ms();
                                    sess.clone()
                                })
                            };
                            if let Some(sess) = rollback {
                                let _ = save_state(&dir, &sess);
                            }
                        }
                    }
                }
                Ok(live) if live.low_power_mode == Some(true) => {
                    // User already enabled Low Power Mode: do not steal ownership.
                }
                Ok(_) => {
                    self.push_warning(
                        "High Power Mode or custom power profile active; leaving Low Power Mode untouched."
                            .to_string(),
                    );
                }
                Err(err) if !matches!(err, SleepGuardError::Unsupported) => {
                    self.push_warning(format!(
                        "Could not read Battery Low Power Mode before lid-close toggle: {err}"
                    ));
                }
                Err(_) => {}
            }
            drop(lock);
            return;
        }

        // Disabling LPM: only restore off if Waylode actually turned it on.
        let we_own_lpm = {
            let inner = self.lock_inner();
            inner
                .session
                .as_ref()
                .is_some_and(|s| s.runtime.low_power_set_by_us)
        };
        if !we_own_lpm {
            drop(lock);
            return;
        }

        match sleep_guard.set_low_power_mode(false, &lock) {
            Ok(()) | Err(SleepGuardError::Unsupported) => {
                let sess_to_save = {
                    let mut inner = self.lock_inner();
                    inner.session.as_mut().map(|sess| {
                        sess.runtime.low_power_set_by_us = false;
                        sess.runtime.low_power_boot_session = None;
                        sess.last_updated_unix_ms = now_unix_ms();
                        sess.clone()
                    })
                };
                if let Some(sess) = sess_to_save {
                    let _ = save_state(&dir, &sess);
                }
            }
            Err(SleepGuardError::PrivilegedCommandRunning { pid }) => {
                let boot = current_boot_session();
                let sess_to_save = {
                    let mut inner = self.lock_inner();
                    inner.active_lpm_cause = desired;
                    push_unique_warning(
                        &mut inner.warnings,
                        format!("Low Power Mode restore command (PID {pid}) still running"),
                    );
                    inner.session.as_mut().map(|sess| {
                        sess.unfinished_command = Some(UnfinishedCommandRecord {
                            action: PmsetCommand::DisableLowPower.action_name().to_string(),
                            command: "/usr/bin/pmset".to_string(),
                            args: PmsetCommand::DisableLowPower
                                .args()
                                .iter()
                                .map(|s| (*s).to_string())
                                .collect(),
                            pid,
                            started_at_unix_ms: now_unix_ms(),
                            boot_session: boot,
                        });
                        sess.clone()
                    })
                };
                if let Some(sess) = sess_to_save {
                    let _ = save_state(&dir, &sess);
                }
            }
            Err(err) => {
                let mut inner = self.lock_inner();
                inner.active_lpm_cause = desired;
                push_unique_warning(
                    &mut inner.warnings,
                    format!("Could not disable Low Power Mode: {err}"),
                );
            }
        }
        drop(lock);
    }

    fn tick_hotspot(&self, config: &AwakeConfig, now: Instant) {
        let hotspot_ssid = config.hotspot_ssid.trim().to_string();
        let enabled = config.hotspot_enabled && !hotspot_ssid.is_empty();
        let (iface_opt, on_hotspot, last_primary, last_probe) = {
            let mut inner = self.lock_inner();
            if enabled && inner.wifi_interface.is_none() {
                inner.wifi_interface = discover_wifi_interface().ok();
            }
            (
                inner.wifi_interface.clone(),
                inner.failover.is_on_hotspot(),
                inner.last_primary_ssid.clone(),
                inner.last_primary_probe_at,
            )
        };

        let mut primary_up = true;
        if enabled {
            if let Some(iface) = iface_opt.as_deref() {
                match probe_wifi_status(iface, &hotspot_ssid, on_hotspot) {
                    WifiStatus::PrimaryConnected { ssid } => {
                        if let Some(s) = ssid {
                            self.lock_inner().last_primary_ssid = Some(s);
                        }
                        primary_up = true;
                    }
                    WifiStatus::Disconnected => {
                        primary_up = false;
                    }
                    WifiStatus::OnHotspot => {
                        let due = last_probe.is_none_or(|t| {
                            now.saturating_duration_since(t) >= PRIMARY_WIFI_RETRY_INTERVAL
                        });
                        if due {
                            if let Some(ref primary_ssid) = last_primary {
                                self.lock_inner().last_primary_probe_at = Some(now);
                                match try_restore_primary_wifi(iface, primary_ssid) {
                                    Ok(true) => {
                                        primary_up = true;
                                    }
                                    Ok(false) => {
                                        primary_up = false;
                                    }
                                    Err(err) => {
                                        self.lock_inner().failover.last_error = Some(err);
                                        primary_up = false;
                                    }
                                }
                            } else {
                                primary_up = false;
                            }
                        } else {
                            primary_up = false;
                        }
                    }
                    WifiStatus::Unavailable(err) => {
                        self.lock_inner().failover.last_error = Some(err);
                        return;
                    }
                }
            }
        }

        let action = {
            let mut inner = self.lock_inner();
            inner.failover.tick(now, enabled, primary_up)
        };

        match action {
            FailoverAction::None => {}
            FailoverAction::AttemptConnect => {
                let res = match PlatformHotspotSecretStore::default().read_secret(&hotspot_ssid) {
                    Ok(Some(pw)) => connect_hotspot_in_process(&hotspot_ssid, &pw),
                    Ok(None) => Err(format!(
                        "No Keychain password stored for hotspot SSID {hotspot_ssid:?}"
                    )),
                    Err(err) => Err(err),
                };
                let log_line = {
                    let mut inner = self.lock_inner();
                    inner
                        .failover
                        .record_connect_result(now, &hotspot_ssid, res)
                };
                if let (Some(line), Some(logs_dir)) = (log_line, default_logs_dir()) {
                    let _ = append_handoff_log(&logs_dir, &line);
                }
            }
            FailoverAction::RestorePrimary { gap_duration } => {
                if let Some(logs_dir) = default_logs_dir() {
                    let _ = append_handoff_log(
                        &logs_dir,
                        &format!("HANDOFF_RESTORED gap_ms={}", gap_duration.as_millis()),
                    );
                }
            }
        }
    }

    fn build_snapshot(&self) -> AwakeSnapshot {
        let config = crate::tool_config::awake_settings();
        let live = platform_sleep_guard().probe_status().ok();
        let throttled_browsers = scan_throttled_browsers(&PlatformBrowserControl::default());
        let backstop_status = backstop::status();
        let live_lid = read_current_lid();

        let mut inner = self.lock_inner();
        let live_or_default = live.unwrap_or_default();
        let sudoers = build_sudoers_setup_info(
            live_or_default,
            inner.session.as_ref(),
            backstop_plist_path().as_deref(),
            std::env::current_exe().ok().as_deref(),
        );
        inner.cached_sudoers_installed = Some((sudoers.installed, Instant::now()));
        let foreign_sleep_disabled =
            is_foreign_sleep_disabled(live_or_default, inner.session.as_ref());

        let (
            active,
            tier,
            session_id,
            mode,
            started_at_unix_ms,
            expires_at_unix_ms,
            remaining_secs,
            screen_awake,
            frozen_count,
            docker_frozen,
            mut waiting_audio_devices,
        ) = match inner.session {
            Some(ref s) => {
                let rem = remaining_secs_for(s, now_unix_ms());
                (
                    true,
                    s.tier,
                    Some(s.session_id.clone()),
                    Some(s.mode),
                    Some(s.started_at_unix_ms),
                    s.expires_at_unix_ms,
                    rem,
                    s.screen_awake,
                    s.runtime.frozen_processes.len(),
                    s.runtime.docker_frozen,
                    waiting_devices_dto(&s.runtime.saved_audio_outputs),
                )
            }
            None => (
                false,
                if sudoers.installed {
                    AwakeTier::LidClosedPmset
                } else {
                    AwakeTier::UnprivilegedAssertion
                },
                None,
                None,
                None,
                None,
                None,
                config.keep_screen_awake,
                0,
                false,
                Vec::new(),
            ),
        };
        waiting_audio_devices.extend(waiting_devices_dto(&inner.waiting_audio_devices));

        let sample = inner.last_sample.unwrap_or_default();
        AwakeSnapshot {
            supported: cfg!(target_os = "macos"),
            active,
            tier,
            session_id,
            mode,
            started_at_unix_ms,
            expires_at_unix_ms,
            remaining_secs,
            screen_awake,
            lid_state: live_lid.or(inner.last_lid_reading),
            battery_pct: sample.battery_pct.value(),
            battery_charging: sample.battery_charging.value(),
            battery_present: sample.battery_present.value(),
            instant_watts: sample.instant_watts.value(),
            thermal_state: sample.thermal.value(),
            low_power_mode: live.and_then(|l| l.low_power_mode),
            sleep_disabled: live.and_then(|l| l.sleep_disabled),
            foreign_sleep_disabled,
            display_darkened: inner.brightness.dimmed_by_us,
            display_restore_refused: inner.brightness.display_restore_refused,
            keyboard_restore_refused: inner.brightness.keyboard_restore_refused,
            frozen_count,
            docker_frozen,
            waiting_audio_devices,
            throttled_browsers,
            sudoers,
            backstop_armed: backstop_status.installed,
            hotspot_active: inner.failover.is_on_hotspot(),
            hotspot_last_error: inner.failover.last_error.clone(),
            last_end_reason: inner.last_end_reason,
            last_end_outcome: inner.last_end_outcome,
            last_error: inner.last_error.clone(),
            warnings: inner.warnings.clone(),
        }
    }

    fn build_summary(&self) -> Option<AwakeSummary> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let config = crate::tool_config::awake_settings();
        let sudoers_installed = self.cached_sudoers_installed();
        let inner = self.lock_inner();
        let sample = inner.last_sample.unwrap_or_default();
        let warning = inner
            .last_error
            .clone()
            .or_else(|| inner.warnings.first().cloned())
            .or_else(|| inner.failover.last_error.clone());

        let summary = match inner.session {
            Some(ref s) => {
                let remaining_secs = remaining_secs_for(s, now_unix_ms());
                let tray_countdown = if config.show_countdown_in_tray {
                    remaining_secs.map(format_countdown_short)
                } else {
                    None
                };
                AwakeSummary {
                    supported: true,
                    active: true,
                    tier: s.tier,
                    mode: Some(s.mode),
                    remaining_secs,
                    expires_at_unix_ms: s.expires_at_unix_ms,
                    screen_awake: s.screen_awake,
                    lid_closed_armed: s.tier == AwakeTier::LidClosedPmset,
                    battery_pct: sample.battery_pct.value(),
                    thermal_state: sample.thermal.value(),
                    warning,
                    tray_countdown,
                }
            }
            None => AwakeSummary {
                supported: true,
                active: false,
                tier: if sudoers_installed {
                    AwakeTier::LidClosedPmset
                } else {
                    AwakeTier::UnprivilegedAssertion
                },
                mode: None,
                remaining_secs: None,
                expires_at_unix_ms: None,
                screen_awake: config.keep_screen_awake,
                lid_closed_armed: sudoers_installed,
                battery_pct: sample.battery_pct.value(),
                thermal_state: sample.thermal.value(),
                warning,
                tray_countdown: None,
            },
        };
        Some(summary)
    }

    fn publish_summary(&self) {
        let summary = self.build_summary();
        let sink = {
            let mut inner = self.lock_inner();
            if inner.last_published_summary.as_ref() == Some(&summary) {
                return;
            }
            inner.last_published_summary = Some(summary.clone());
            inner.summary_sink.clone()
        };
        if let Some(sink) = sink {
            sink(summary);
        }
    }
}

/// Returns live Keep Awake snapshot as JSON for secondary mailbox callers (`AwakeStatus`).
pub fn mailbox_status_json() -> Result<serde_json::Value, String> {
    let snap = global().status()?;
    serde_json::to_value(snap).map_err(|e| format!("Failed to serialize awake status: {e}"))
}

/// Applies a Keep Awake session mutation (`start` | `extend` | `end`) for mailbox callers.
pub fn mailbox_session_action(
    action: &str,
    duration_secs: Option<u64>,
    auto_agents: Option<bool>,
    screen_awake: Option<bool>,
) -> Result<serde_json::Value, String> {
    let snap = match action {
        "start" => global().start(duration_secs, auto_agents, screen_awake)?,
        "extend" => global().extend(duration_secs.unwrap_or(1800))?,
        "end" => global().end_from_user()?,
        other => return Err(format!("Unknown awake session action: {other}")),
    };
    serde_json::to_value(snap).map_err(|e| format!("Failed to serialize awake snapshot: {e}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSessionCli {
    action: String,
    duration_secs: Option<u64>,
    auto_agents: Option<bool>,
    screen_awake: Option<bool>,
}

fn parse_session_cli_args(args: &[std::ffi::OsString]) -> Result<ParsedSessionCli, i32> {
    let mut iter = args.iter().filter_map(|a| a.to_str());
    let Some(action) = iter.next() else {
        eprintln!("Usage: waylode --session <start|extend|end|status> [<secs>] [--duration <secs>] [--auto-agents] [--screen-awake]");
        return Err(2);
    };

    let mut duration_secs: Option<u64> = None;
    let mut auto_agents: Option<bool> = None;
    let mut screen_awake: Option<bool> = None;

    while let Some(arg) = iter.next() {
        match arg {
            "--duration" => {
                let Some(val) = iter.next() else {
                    eprintln!("--duration requires an integer value in seconds");
                    return Err(2);
                };
                match val.parse::<u64>() {
                    Ok(v) if (MIN_DURATION_SECS..=MAX_DURATION_SECS).contains(&v) => {
                        duration_secs = Some(v);
                    }
                    _ => {
                        eprintln!(
                            "Invalid --duration value {val:?} (expected {MIN_DURATION_SECS}..={MAX_DURATION_SECS} seconds)"
                        );
                        return Err(2);
                    }
                }
            }
            "--auto-agents" => auto_agents = Some(true),
            "--screen-awake" => screen_awake = Some(true),
            "--json" => {}
            other
                if matches!(action, "start" | "extend")
                    && duration_secs.is_none()
                    && !other.is_empty()
                    && other.chars().all(|c| c.is_ascii_digit()) =>
            {
                match other.parse::<u64>() {
                    Ok(v) if (MIN_DURATION_SECS..=MAX_DURATION_SECS).contains(&v) => {
                        duration_secs = Some(v);
                    }
                    _ => {
                        eprintln!(
                            "Invalid {action} duration {other:?} (expected {MIN_DURATION_SECS}..={MAX_DURATION_SECS} seconds)"
                        );
                        return Err(2);
                    }
                }
            }
            other => {
                eprintln!("Unknown --session option: {other}");
                return Err(2);
            }
        }
    }

    if !matches!(action, "start" | "extend" | "end" | "status") {
        eprintln!(
            "Unknown --session subcommand {action:?} (expected start, extend, end, or status)"
        );
        return Err(2);
    }

    Ok(ParsedSessionCli {
        action: action.to_string(),
        duration_secs,
        auto_agents,
        screen_awake,
    })
}

/// Headless CLI handler for `waylode --session <start|extend|end|status> ...`.
pub fn run_session_cli(args: &[std::ffi::OsString]) -> i32 {
    let parsed = match parse_session_cli_args(args) {
        Ok(p) => p,
        Err(code) => return code,
    };
    let action = parsed.action.as_str();

    // Only a running macOS app takes the session request; elsewhere the CLI
    // answers from disk below.
    #[cfg(target_os = "macos")]
    {
        let duration_secs = parsed.duration_secs;
        let auto_agents = parsed.auto_agents;
        let screen_awake = parsed.screen_awake;
        if let Some(dir) = crate::tool_config::default_config_dir() {
            if let Some(owner) = crate::desktop::instance::reach_owner(&dir, Duration::from_secs(2))
            {
                let req_id = format!("cli-awake-{}", now_unix_ms());
                let res = match action {
                    "status" => owner.awake_status(
                        &crate::desktop::instance::Request::AwakeStatus { id: req_id },
                        Duration::from_secs(5),
                    ),
                    _ => owner.awake_session(
                        &crate::desktop::instance::Request::AwakeSession {
                            id: req_id,
                            action: action.to_string(),
                            duration_secs,
                            auto_agents,
                            screen_awake,
                        },
                        Duration::from_secs(25),
                    ),
                };
                match res {
                    Ok(value) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
                        );
                        return 0;
                    }
                    Err(err) => {
                        eprintln!("Keep Awake {action} failed: {err}");
                        return 1;
                    }
                }
            }
        }
    }

    match action {
        "status" => {
            let snap = status_from_disk();
            println!(
                "{}",
                serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".into())
            );
            0
        }
        "end" => backstop::run_backstop_cli(true),
        _ => {
            eprintln!("Waylode desktop app is not running; start Waylode before invoking `--session {action}`.");
            1
        }
    }
}

/// Reads persisted `session.json` status when no live GUI instance is running (`waylode --session status`).
pub fn status_from_disk() -> AwakeSnapshot {
    let Some(config_dir) = crate::tool_config::default_config_dir() else {
        return AwakeSnapshot::default();
    };
    let dir = awake_dir(&config_dir);
    let session = load_state(&dir).ok().flatten();
    let sample = sample_host(&config_dir);
    let live = platform_sleep_guard().probe_status().ok();
    let live_or_default = live.unwrap_or_default();
    let sudoers = build_sudoers_setup_info(
        live_or_default,
        session.as_ref(),
        backstop_plist_path().as_deref(),
        std::env::current_exe().ok().as_deref(),
    );
    let now_ms = now_unix_ms();
    match session {
        Some(s) => AwakeSnapshot {
            supported: cfg!(target_os = "macos"),
            active: true,
            tier: s.tier,
            session_id: Some(s.session_id.clone()),
            mode: Some(s.mode),
            started_at_unix_ms: Some(s.started_at_unix_ms),
            expires_at_unix_ms: s.expires_at_unix_ms,
            remaining_secs: remaining_secs_for(&s, now_ms),
            screen_awake: s.screen_awake,
            lid_state: read_current_lid(),
            battery_pct: sample.battery_pct.value(),
            battery_charging: sample.battery_charging.value(),
            battery_present: sample.battery_present.value(),
            instant_watts: sample.instant_watts.value(),
            thermal_state: sample.thermal.value(),
            low_power_mode: live.and_then(|l| l.low_power_mode),
            sleep_disabled: live.and_then(|l| l.sleep_disabled),
            foreign_sleep_disabled: is_foreign_sleep_disabled(live_or_default, Some(&s)),
            frozen_count: s.runtime.frozen_processes.len(),
            docker_frozen: s.runtime.docker_frozen,
            waiting_audio_devices: waiting_devices_dto(&s.runtime.saved_audio_outputs),
            sudoers,
            backstop_armed: backstop::status().installed,
            ..AwakeSnapshot::default()
        },
        None => AwakeSnapshot {
            supported: cfg!(target_os = "macos"),
            tier: if sudoers.installed {
                AwakeTier::LidClosedPmset
            } else {
                AwakeTier::UnprivilegedAssertion
            },
            lid_state: read_current_lid(),
            battery_pct: sample.battery_pct.value(),
            battery_charging: sample.battery_charging.value(),
            battery_present: sample.battery_present.value(),
            instant_watts: sample.instant_watts.value(),
            thermal_state: sample.thermal.value(),
            low_power_mode: live.and_then(|l| l.low_power_mode),
            sleep_disabled: live.and_then(|l| l.sleep_disabled),
            foreign_sleep_disabled: is_foreign_sleep_disabled(live_or_default, None),
            sudoers,
            backstop_armed: backstop::status().installed,
            ..AwakeSnapshot::default()
        },
    }
}

/// Formats seconds into a compact menu-bar countdown (`"45m"`, `"1h 12m"`, `"30s"`).
pub fn format_countdown_short(secs: u64) -> String {
    if secs < 60 {
        return format!("{secs}s");
    }
    let total_mins = secs.div_ceil(60);
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    if hours == 0 {
        format!("{mins}m")
    } else if mins == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {mins}m")
    }
}

fn remaining_secs_for(session: &AwakeSession, now_ms: u64) -> Option<u64> {
    session
        .expires_at_unix_ms
        .map(|exp| exp.saturating_sub(now_ms).div_ceil(1000))
}

fn push_unique_warning(warnings: &mut Vec<String>, msg: String) {
    if !msg.is_empty() && !warnings.iter().any(|w| w == &msg) {
        if warnings.len() >= 16 {
            warnings.remove(0);
        }
        warnings.push(msg);
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn current_pid_and_start() -> (u32, u64) {
    let pid = std::process::id();
    let start = crate::sysload::process_start_us(pid).unwrap_or(0);
    (pid, start)
}

fn current_boot_session() -> String {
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

fn backstop_plist_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| {
            PathBuf::from(h)
                .join("Library/LaunchAgents")
                .join(backstop::PLIST_FILENAME)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn sample_host(config_dir: &Path) -> crate::sysload::HostSample {
    let mut sensor = OsSensor::new(config_dir);
    sensor.sample()
}

#[cfg(target_os = "macos")]
fn platform_sleep_guard() -> PmsetSleepGuard {
    PmsetSleepGuard::default()
}

#[cfg(not(target_os = "macos"))]
fn platform_sleep_guard() -> NoopSleepGuard {
    NoopSleepGuard
}

#[cfg(target_os = "macos")]
fn platform_screen_awake() -> ScreenAwake<MacAssertionBackend> {
    ScreenAwake::<MacAssertionBackend>::live()
}

#[cfg(not(target_os = "macos"))]
fn platform_screen_awake() -> ScreenAwake<NoopAssertionBackend> {
    ScreenAwake::<NoopAssertionBackend>::noop()
}

#[cfg(target_os = "macos")]
fn read_current_lid() -> Option<LidReading> {
    lid::mac::read_lid_state()
}

#[cfg(not(target_os = "macos"))]
fn read_current_lid() -> Option<LidReading> {
    lid::read_lid_state()
}

#[cfg(target_os = "macos")]
fn trigger_closed_lid_sleep() -> Result<(), String> {
    lid::mac::ClosedLidSleep::sleep_with_retry()
}

#[cfg(not(target_os = "macos"))]
fn trigger_closed_lid_sleep() -> Result<(), String> {
    lid::ClosedLidSleep::sleep_with_retry()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn session_cli_accepts_positional_and_flag_durations_for_start_and_extend() {
        let args = vec![OsString::from("start"), OsString::from("7200")];
        let parsed = parse_session_cli_args(&args).unwrap();
        assert_eq!(parsed.action, "start");
        assert_eq!(parsed.duration_secs, Some(7200));

        let extend = vec![OsString::from("extend"), OsString::from("1800")];
        let parsed_ext = parse_session_cli_args(&extend).unwrap();
        assert_eq!(parsed_ext.action, "extend");
        assert_eq!(parsed_ext.duration_secs, Some(1800));

        let auto = vec![
            OsString::from("start"),
            OsString::from("--auto-agents"),
            OsString::from("--screen-awake"),
        ];
        let parsed_auto = parse_session_cli_args(&auto).unwrap();
        assert_eq!(parsed_auto.auto_agents, Some(true));
        assert_eq!(parsed_auto.screen_awake, Some(true));
    }

    #[test]
    fn reconcile_on_startup_recovers_clean_session_without_sleeping() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AwakeManager::new(dir.path().to_path_buf());
        let sess = AwakeSession {
            session_id: "stale-1".into(),
            boot_session: "prior-boot".into(),
            ..AwakeSession::default()
        };
        save_state(&awake_dir(dir.path()), &sess).unwrap();
        assert_eq!(
            load_state(&awake_dir(dir.path())).unwrap().as_ref(),
            Some(&sess),
            "the journal round-trips"
        );

        mgr.reconcile_on_startup();
        // The recovery lock is a Unix flock (lock.rs); elsewhere it is
        // Unsupported, so start() never writes a journal there and startup
        // recovery leaves any journal it finds untouched and says why.
        #[cfg(not(unix))]
        {
            assert_eq!(load_state(&awake_dir(dir.path())).unwrap(), Some(sess));
            let inner = mgr.lock_inner();
            assert_eq!(inner.last_end_outcome, None);
            assert!(
                inner
                    .last_error
                    .as_deref()
                    .is_some_and(|err| err.starts_with("Startup recovery lock failed")),
                "{:?}",
                inner.last_error
            );
        }
        #[cfg(unix)]
        {
            assert_eq!(load_state(&awake_dir(dir.path())).unwrap(), None);
            assert_eq!(
                mgr.lock_inner().last_end_outcome,
                Some(EndOutcome::Restored)
            );
        }
    }

    struct CountingSleepGuard {
        probe_calls: std::sync::atomic::AtomicUsize,
        restore_calls: std::sync::atomic::AtomicUsize,
    }

    impl CountingSleepGuard {
        fn new() -> Self {
            Self {
                probe_calls: std::sync::atomic::AtomicUsize::new(0),
                restore_calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }
    }

    impl SleepGuarding for CountingSleepGuard {
        fn probe_status(&self) -> Result<sleep_guard::PmsetLiveStatus, SleepGuardError> {
            self.probe_calls.fetch_add(1, Ordering::SeqCst);
            Ok(sleep_guard::PmsetLiveStatus::default())
        }

        fn run_command(
            &self,
            cmd: PmsetCommand,
            _lock: &RecoveryLockHandle,
        ) -> Result<(), SleepGuardError> {
            if matches!(cmd, PmsetCommand::RestoreSleep) {
                self.restore_calls.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }
    }

    #[test]
    fn reconcile_on_startup_fast_paths_without_pmset_when_no_session_exists() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AwakeManager::new(dir.path().to_path_buf());
        let guard = CountingSleepGuard::new();

        mgr.reconcile_on_startup_with(&guard);

        assert_eq!(
            guard.probe_calls.load(Ordering::SeqCst),
            0,
            "idle startup must not spawn pmset probes when session.json is absent"
        );
        assert_eq!(guard.restore_calls.load(Ordering::SeqCst), 0);
        assert!(mgr.startup_reconciled.load(Ordering::Acquire));
        assert!(!mgr.is_reconciling());
    }

    #[cfg(unix)]
    #[test]
    fn reconcile_on_startup_serializes_with_end_for_quit_during_dirty_recovery() {
        use std::sync::mpsc;

        struct BlockingRestoreGuard {
            entered_tx: Mutex<Option<mpsc::Sender<()>>>,
            release_rx: Mutex<Option<mpsc::Receiver<()>>>,
            restore_calls: std::sync::atomic::AtomicUsize,
        }

        impl SleepGuarding for BlockingRestoreGuard {
            fn probe_status(&self) -> Result<sleep_guard::PmsetLiveStatus, SleepGuardError> {
                Ok(sleep_guard::PmsetLiveStatus::default())
            }

            fn run_command(
                &self,
                cmd: PmsetCommand,
                _lock: &RecoveryLockHandle,
            ) -> Result<(), SleepGuardError> {
                if matches!(cmd, PmsetCommand::RestoreSleep) {
                    self.restore_calls.fetch_add(1, Ordering::SeqCst);
                    if let Some(tx) = self.entered_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = self.release_rx.lock().unwrap().take() {
                        let _ = rx.recv();
                    }
                }
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(AwakeManager::new(dir.path().to_path_buf()));
        let mut sess = AwakeSession {
            session_id: "dirty-crash-1".into(),
            boot_session: "prior-boot".into(),
            ..AwakeSession::default()
        };
        sess.runtime.sleep_disabled_by_us = true;
        save_state(&awake_dir(dir.path()), &sess).unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let guard = Arc::new(BlockingRestoreGuard {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            restore_calls: std::sync::atomic::AtomicUsize::new(0),
        });

        let mgr_reconcile = Arc::clone(&mgr);
        let guard_reconcile = Arc::clone(&guard);
        let reconcile_thread = std::thread::spawn(move || {
            mgr_reconcile.reconcile_on_startup_with(guard_reconcile.as_ref());
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("reconcile must enter restore_sleep");
        assert!(
            mgr.is_reconciling(),
            "is_reconciling must be true while startup recovery is in flight"
        );

        let (quit_tx, quit_rx) = mpsc::channel();
        let mgr_quit = Arc::clone(&mgr);
        let quit_thread = std::thread::spawn(move || {
            let outcome = mgr_quit.end_for_quit();
            let _ = quit_tx.send(outcome);
        });

        // `end_for_quit` must block behind `lifecycle_lock` until recovery finishes.
        assert!(
            quit_rx.recv_timeout(Duration::from_millis(150)).is_err(),
            "end_for_quit must wait for in-flight startup reconciliation"
        );

        release_tx.send(()).unwrap();
        reconcile_thread.join().unwrap();
        let quit_outcome = quit_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("end_for_quit must complete after reconciliation finishes");
        quit_thread.join().unwrap();

        assert_eq!(quit_outcome, EndOutcome::Restored);
        assert_eq!(guard.restore_calls.load(Ordering::SeqCst), 1);
        assert_eq!(load_state(&awake_dir(dir.path())).unwrap(), None);
        assert!(!mgr.is_reconciling());
        assert!(mgr.startup_reconciled.load(Ordering::Acquire));
    }
}
