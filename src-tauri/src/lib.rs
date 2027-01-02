// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// The headless build (`--no-default-features`) compiles the whole library but not the
// desktop shell that calls much of it, so a lot is unreachable there by design.
#![cfg_attr(not(feature = "gui"), allow(dead_code, unused_imports))]
#[cfg(test)]
mod adv_b2073_tests;
// Unix only: it writes `#!/bin/sh` wrappers and sets `PermissionsExt` modes.
#[cfg(all(test, unix))]
mod adv_w3gb2_tests;
// macOS only: the QoS classes and the `ps -o pri` band readings it asserts are
// Darwin's, and `pools::current_thread_qos` exists only there.
pub mod acp;
#[cfg(all(test, target_os = "macos"))]
mod adv_w3l2_tests;
#[cfg(all(test, target_os = "macos"))]
mod adv_w4b_tests;
pub mod agent_connect;
pub mod agent_env;
mod agent_mailbox;
pub mod agent_start;
pub mod ai;
pub mod alerts;
pub mod analyzer;
pub mod asset;
pub mod browser;
pub mod build_cache;
pub mod campaigns;
pub mod ci_local;
pub mod cli;
pub mod codeintel;
#[cfg(feature = "gui")]
pub mod commands;
pub mod core_extension;
pub use waylode_core_lib;
pub(crate) mod coverage_toolchain;
pub mod cred_broker;
pub mod daemon;
pub mod daemon_lock;
pub(crate) mod deadline;
// Both builds: `waylode-mcp` sends these calls and is built without the app. The
// host that acts on them, `mavi::delegate`, is `gui`-only.
pub mod delegation;
#[cfg(feature = "gui")]
pub mod desktop;
#[cfg(not(feature = "gui"))]
#[path = "desktop_headless.rs"]
pub mod desktop;
pub mod devmap;
pub mod diff;
pub mod docs;
pub mod engine;
pub mod enterprise_console;
pub mod enterprise_install;
pub mod enterprise_policy;
pub mod enterprise_status;
pub mod env_compat;
pub mod firebase;
mod fs_entry;
pub mod github;
pub mod grants;
pub mod graph;
pub mod harness;
pub mod headless_credentials;
pub mod hooks;
#[cfg(feature = "gui")]
pub mod host_platform;
pub mod path_layout;
pub mod plugin_bundle;
// Both builds: `ledger::transcript_fts` checkpoints its WAL through
// `trim_sqlite_connection`. The hibernate pass itself is `gui`-only.
pub mod idle_trim;
pub mod ingest;
pub mod insights;
pub mod ipc_error;
pub mod isolation;
pub mod keybindings;
pub mod lappi;
#[cfg(feature = "gui")]
pub(crate) mod launch_guard;
pub mod leak_scan;
pub mod ledger;
pub mod limits;
pub mod listeners;
#[cfg(unix)]
pub mod local_socket;
pub mod logging;
pub mod lru_map;
pub mod markdown;
#[cfg(feature = "gui")]
pub mod mavi;
pub mod mcp;
// Declarative mods are a desktop customization surface: the watcher emits to the
// Tauri webview, and every caller is the desktop shell. Headless builds have no
// Tauri in the graph (spec 004 T-25).
#[cfg(feature = "gui")]
pub mod mods;
#[cfg(feature = "gui")]
pub mod native_rendering;
pub mod ndjson;
pub mod ops;
pub mod output;
pub mod palette;
mod pools;
pub mod portable_repo_id;
pub mod preflight_policy;
pub mod workspace_pack;
// Linux only: the group-of-one rule it exercises is applied there only, and it
// reads /etc/passwd and /etc/group. Its oracle's own tests run on every unix.
#[cfg(all(test, unix))]
mod private_group_live_tests;
pub mod procguard;
pub mod remote;
pub mod repo_records_store;
pub mod repository_trust;
pub(crate) mod rt;
pub mod runner;
pub(crate) mod secitem;
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) mod secret_tool;
pub mod secrets;
pub mod settings_folder;
pub mod singleflight;
pub mod stack;
pub mod startup;
pub mod storage;
pub mod supervisor;
pub mod syntax;
pub mod sysload;
pub mod task_source;
pub mod tasks;
pub mod teardown;
pub mod terminal;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) mod tls;
pub mod tool_capability;
pub mod tool_config;
pub mod tool_install;
// The CLI grant path exists only where there is no desktop to grant: the
// headless build ships it, and the desktop build compiles it for its tests
// alone, so the shipped app carries no second way to grant trust.
#[cfg(any(test, not(feature = "gui")))]
pub mod trust_cli;
pub mod updates;
pub mod watcher;
pub(crate) mod win_private;
pub mod work_snapshot;
pub mod workbench;
pub mod workspace;
pub mod workspace_registry;

// Declarative VS Code extensions share mods' safe mode, folder and audience.
#[cfg(feature = "gui")]
pub mod vscode_ext;

#[cfg(feature = "gui")]
use commands::*;
#[cfg(feature = "gui")]
use desktop::shell::{cmd_open_worktree_path, cmd_reveal_worktree_path};
#[cfg(feature = "gui")]
use desktop::{
    cmd_exit_app, cmd_exit_request_answer, cmd_idle_memory_status, cmd_main_hibernate,
    cmd_main_ready, cmd_resolve_git_root, cmd_set_exit_guard_ready, cmd_set_recent_menu,
    cmd_take_pending_open, cmd_webview_idle_hint,
};
#[cfg(feature = "gui")]
use logging::crash::{
    cmd_crash_report_bundle, cmd_crash_report_comment, cmd_crash_report_pending,
    cmd_crash_report_post, cmd_crash_report_preflight, cmd_crash_report_resolve,
    cmd_crash_safe_mode_clear, cmd_crash_safe_mode_status,
};
#[cfg(feature = "gui")]
use logging::{
    cmd_diagnostic_log_files, cmd_diagnostic_log_forward, cmd_diagnostic_log_tail,
    cmd_diagnostic_persisted_log, cmd_diagnostic_reveal_logs, cmd_diagnostic_set_detailed,
};

/// The application's Tauri context, generated once.
///
/// `generate_context!` embeds the bundle metadata (including Info.plist on
/// macOS) at each expansion site, so calling it in both `run` and the IPC
/// bridge tests made the linker warn about a duplicate `__EMBED_INFO_PLIST`
/// symbol. Generating it here lets the tests build a webview with the app's
/// real capabilities from the same source `run` uses.
#[cfg(feature = "gui")]
pub fn context<R: tauri::Runtime>() -> tauri::Context<R> {
    tauri::generate_context!()
}

#[cfg(feature = "gui")]
struct HostLoadPulseGate {
    last_pulse: std::sync::Mutex<Option<sysload::HostLoadPulse>>,
    /// The last pulse sent to the page, and when.
    last_emitted: std::sync::Mutex<Option<(sysload::HostLoadPulse, std::time::Instant)>>,
    suppressed: std::sync::atomic::AtomicBool,
}

/// Who would hear a `host-load-pulse` now.
#[cfg(feature = "gui")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PulseAudience {
    /// The main window is on screen: every change is delivered, and a steady
    /// reading again after [`sysload::PULSE_RESEND_AFTER`].
    OnScreen,
    /// The window is hidden or minimized but its WebView lives. Nobody reads
    /// the meters, yet the page's idle shedder frees memory on a pressure
    /// change in exactly this state, so those still go out.
    Hidden,
    /// The WebView is hibernated or absent: nothing is listening.
    Asleep,
}

#[cfg(feature = "gui")]
impl HostLoadPulseGate {
    fn new() -> Self {
        Self {
            last_pulse: std::sync::Mutex::new(None),
            last_emitted: std::sync::Mutex::new(None),
            suppressed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn on_tick<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>, pulse: sysload::HostLoadPulse) {
        self.deliver(
            app,
            pulse,
            host_load_pulse_audience(app),
            std::time::Instant::now(),
        );
    }

    fn deliver<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        pulse: sysload::HostLoadPulse,
        audience: PulseAudience,
        now: std::time::Instant,
    ) {
        use std::sync::atomic::Ordering;
        use tauri::Emitter as _;

        harness::steward::notify_pulse(&pulse);
        *self
            .last_pulse
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pulse);

        // Hidden counts as suppressed even when this pulse goes out: the ones
        // after it may not, and showing the window catches up on them.
        self.suppressed
            .store(audience != PulseAudience::OnScreen, Ordering::Release);
        let should_emit = {
            let mut guard = self
                .last_emitted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let wanted = match audience {
                PulseAudience::OnScreen => sysload::should_send_pulse(
                    guard.as_ref().map(|(last, _)| last),
                    &pulse,
                    guard
                        .as_ref()
                        .map(|(_, sent)| now.saturating_duration_since(*sent)),
                ),
                PulseAudience::Hidden => guard
                    .as_ref()
                    .is_none_or(|(last, _)| last.pressure != pulse.pressure),
                PulseAudience::Asleep => false,
            };
            if wanted {
                *guard = Some((pulse, now));
            }
            wanted
        };
        if should_emit {
            if let Err(error) = app.emit("host-load-pulse", pulse) {
                log::debug!(target: "host_load", "pulse not delivered: {error}");
            }
        }
    }

    fn emit_catchup<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>) -> bool {
        use std::sync::atomic::Ordering;
        use tauri::Emitter as _;

        if host_load_pulse_audience(app) != PulseAudience::OnScreen {
            return false;
        }
        if !self.suppressed.swap(false, Ordering::AcqRel) {
            return false;
        }
        let pulse = *self
            .last_pulse
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pulse) = pulse else {
            return false;
        };
        *self
            .last_emitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((pulse, std::time::Instant::now()));
        if let Err(error) = app.emit("host-load-pulse", pulse) {
            log::debug!(target: "host_load", "catch-up pulse not delivered: {error}");
            return false;
        }
        true
    }
}

#[cfg(feature = "gui")]
fn host_load_pulse_gate() -> &'static HostLoadPulseGate {
    static GATE: std::sync::OnceLock<HostLoadPulseGate> = std::sync::OnceLock::new();
    GATE.get_or_init(HostLoadPulseGate::new)
}

#[cfg(feature = "gui")]
fn host_load_pulse_audience<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> PulseAudience {
    use tauri::Manager as _;

    if sysload::sampler::is_app_hibernated() {
        return PulseAudience::Asleep;
    }
    if app
        .try_state::<desktop::DesktopState>()
        .is_some_and(|desktop| desktop.hibernation.is_hibernated_or_absent())
    {
        return PulseAudience::Asleep;
    }
    if let Some(window) = app.get_webview_window("main") {
        if window.is_visible().is_ok_and(|visible| !visible)
            || window.is_minimized().is_ok_and(|minimized| minimized)
        {
            return PulseAudience::Hidden;
        }
    }
    PulseAudience::OnScreen
}

/// Emits one immediate catch-up `host-load-pulse` if pulses were suppressed
/// while the app was hibernated or the main window was hidden/minimized and
/// the window is now visible.
#[cfg(feature = "gui")]
pub(crate) fn emit_catchup_host_load_pulse<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    host_load_pulse_gate().emit_catchup(app)
}

/// Emits [`engine::land_queue::LAND_QUEUE_TRAIN_EVENT`] updates from the
/// global [`engine::land_queue::LandQueueRegistry`] onto the Tauri event bus.
#[cfg(feature = "gui")]
struct TauriTrainEventSink<R: tauri::Runtime> {
    app: tauri::AppHandle<R>,
}

#[cfg(feature = "gui")]
impl<R: tauri::Runtime> engine::land_queue::TrainEventSink for TauriTrainEventSink<R> {
    fn emit(&self, event: engine::land_queue::LandQueueTrainEvent) {
        use tauri::Emitter as _;
        if let Err(error) = self
            .app
            .emit(engine::land_queue::LAND_QUEUE_TRAIN_EVENT, event)
        {
            log::debug!(target: "land_queue", "land-queue-train-event not delivered: {error}");
        }
    }
}

/// Attaches the desktop Tauri event sink to the global Land Queue registry.
#[cfg(feature = "gui")]
fn attach_land_queue_event_sink<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let receiver = std::sync::Arc::new(TauriTrainEventSink { app: app.clone() });
    match engine::land_queue::QueuedTrainEventSink::new(receiver) {
        Ok(sink) => {
            engine::land_queue::global_land_queue().set_event_sink(Some(std::sync::Arc::new(sink)))
        }
        Err(error) => log::error!(
            target: "land_queue",
            "live merge-train events are off, because their thread did not start: {error}"
        ),
    }
}

/// Builds the app's host-load sampler options wired to stored `tool_config`
/// settings. Kept as a helper so the end-to-end host-load wiring guard drives
/// the exact same closures [`start_host_load_sampler`] hands to
/// [`sysload::start_app`].
pub(crate) fn host_load_sampler_options(dir: std::path::PathBuf) -> sysload::SamplerOptions {
    let mut options = sysload::SamplerOptions::new(dir);
    options.enabled = Box::new(|| tool_config::host_load_settings().enabled);
    options.govern_launches = Box::new(|| tool_config::host_load_settings().govern_launches);
    options.profile_choice = Box::new(|| tool_config::host_load_settings().profile);
    options.thresholds = Box::new(|| tool_config::host_load_settings().thresholds);
    options
}

/// Starts the app's host-load sampler, emitting each tick's pulse as
/// `host-load-pulse` when the main window is visible and not hibernated. A
/// platform with no sensor, or no config directory, logs why and runs without
/// one; Health then reports the sensor dead.
#[cfg(feature = "gui")]
fn start_host_load_sampler<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let Some(dir) = path_layout::state_dir() else {
        log::warn!(target: "host_load", "no per-user config directory; the host-load sampler is not running");
        return;
    };
    let mut options = host_load_sampler_options(dir);
    let emitter = app.clone();
    options.on_tick = Some(Box::new(move |pulse| {
        host_load_pulse_gate().on_tick(&emitter, pulse);
    }));
    let wake_app = app.clone();
    sysload::sampler::set_unhibernate_hook(Some(std::sync::Arc::new(move || {
        emit_catchup_host_load_pulse(&wake_app);
    })));
    match sysload::start_app(options) {
        // Runs for the life of the process; the handle is not needed to stop
        // it, because the process exiting is what stops it.
        Ok(handle) => std::mem::forget(handle),
        Err(error) => log::warn!(target: "host_load", "host-load sampler not started: {error}"),
    }
}

/// Makes the `cargo` and `go` links an agent's PATH starts with
/// (`sysload::lease::bin_dir`), each only when that tool is installed, pointing
/// at the `waylode-hook` beside this executable. A failure is logged and shown
/// by Health ("not gated"); the builds then run unleased, never blocked.
///
/// Waits for `login_path`, the login-shell `PATH` probe: before it answers, a
/// tool that only the person's profile knows looks as if it was not installed,
/// and its link would be taken from sessions that outlived the last app run.
#[cfg(feature = "gui")]
#[cfg(unix)]
fn install_lease_links(login_path: Option<std::thread::JoinHandle<()>>) {
    if let Some(probe) = login_path {
        // It ends by itself, within seconds, and a panic in it is recorded.
        let _ = probe.join();
    }
    let Some(config) = path_layout::state_dir() else {
        log::warn!(target: "leases", "no per-user config directory; build leases have no links");
        return;
    };
    let hook = std::env::current_exe()
        .map_err(|error| format!("cannot locate this executable: {error}"))
        .and_then(|exe| sysload::lease::hook_beside(&exe));
    let hook = match hook {
        Ok(hook) => hook,
        Err(why) => {
            log::warn!(target: "leases", "build lease links not installed: {why}");
            return;
        }
    };
    if let Err(error) =
        sysload::lease::ensure_links(&config, &hook, &sysload::lease::installed_path())
    {
        log::warn!(target: "leases", "build lease links not installed: {error}");
    }
    // Links for more programs are made as an agent is launched; ones left from
    // when that was on would still be found by a session already on the folder.
    if !tool_config::lease_shell_shim_enabled() {
        sysload::lease::sync_extra_links(&sysload::lease::bin_dir(&config), None, false);
    }
    if let Err(error) = hooks::git_wrapper::ensure_link(&config, &hook) {
        log::warn!(target: "provenance", "git wrapper link not installed: {error}");
    }
    if let Err(error) = hooks::shell_gate::ensure_link(&config, &hook) {
        log::warn!(target: "workbench", "shell gate link not installed: {error}");
    }
}

/// Brings the GitPulse profile over before anything opens the Waylode one, asks
/// when that did not work, and says once what was left behind. `Err` when the
/// app must not start.
#[cfg(feature = "gui")]
fn carry_over_profile(identifier: &str) -> Result<(), String> {
    tool_config::migrate_profile_dir(Some(identifier), ask_about_profile_migration)?;
    if let Some(notice) =
        path_layout::config_dir().and_then(|profile| tool_config::take_migration_notice(&profile))
    {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Info)
            .set_title("Waylode — Your GitPulse Folder Was Left as It Is")
            .set_description(&notice)
            .show();
    }
    Ok(())
}

#[cfg(feature = "gui")]
fn ask_about_profile_migration(
    problem: &tool_config::MigrationProblem,
) -> tool_config::MigrationAnswer {
    use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
    let question = problem.question();
    let [yes, no, quit] = question.choices;
    let result = MessageDialog::new()
        .set_level(MessageLevel::Warning)
        .set_title(question.title)
        .set_description(&question.message)
        .set_buttons(MessageButtons::YesNoCancelCustom(
            yes.0.into(),
            no.0.into(),
            quit.0.into(),
        ))
        .show();
    match result {
        MessageDialogResult::Yes => yes.1,
        MessageDialogResult::No => no.1,
        MessageDialogResult::Custom(label) if label == yes.0 => yes.1,
        MessageDialogResult::Custom(label) if label == no.0 => no.1,
        _ => quit.1,
    }
}

#[cfg(feature = "gui")]
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    run_with_extension(&core_extension::PrimaryEditionExtension);
}

#[cfg(feature = "gui")]
pub fn run_with_extension<E: core_extension::DesktopExtensionHook>(extension: &E) {
    // First: tauri builds its default async runtime on the first use of any
    // `async_runtime` function, after which this cannot replace it.
    let pool_notes = [pools::install_async_runtime(), pools::install_rayon_pool()];
    // Only the app keeps branch churn on disk; agent servers, hooks and test
    // processes, which never reach `run()`, keep it in memory.
    engine::churn_store::persist_in_this_process();
    // The app alone owns the saved Claude API key: the headless binaries and
    // test processes never reach `run()`, so `Keychain::system()` refuses them.
    harness::claude_key::declare_key_owner();
    logging::init();
    // The app is one of the two processes that prune the log directory.
    #[cfg(not(test))]
    logging::start_log_pruner();
    for note in pool_notes.into_iter().flatten() {
        log::warn!(target: "setup", "{note}");
    }
    #[cfg(not(test))]
    logging::install_panic_hook();

    // Before anything else is built. LaunchServices starts a second copy of
    // Waylode whenever it prefers another bundle of the same identifier —
    // which is what a banner click does once the running copy's bundle was
    // rebuilt or deleted. That launch hands its request to the running one and
    // leaves here, without a window, watchers or a code-intelligence build.
    #[cfg(target_os = "macos")]
    if let desktop::launch::Launch::Exit = desktop::launch::establish() {
        return;
    }
    // From here a panic is this app's own: record it for the next launch, even
    // in plugin setup, profile migration or window creation, which all run
    // before `begin_session` below.
    #[cfg(not(test))]
    logging::crash::arm_early();
    // Carry over legacy GitPulse/ -> Waylode/ profile data ONLY after
    // single-instance ownership is established and gated to the shipped bundle
    // identifier so `tauri dev` / unbundled binaries never touch real user data.
    // If it cannot be brought over, never boot into an empty `Waylode/` profile
    // unless the person chose that.
    #[cfg(target_os = "macos")]
    if let Err(reason) = carry_over_profile(desktop::identity_migration::SHIPPED_IDENTIFIER) {
        log::error!(target: "setup", "not starting: {reason}");
        desktop::launch::shutdown();
        return;
    }
    // Before anything opens a descriptor. A GUI launch inherits launchd's soft
    // limit of 256, which this app exhausts on a busy workspace -- and past it
    // every git spawn fails with EMFILE until restart. Reported either way, so
    // a limit we could not raise is visible in the log rather than assumed.
    let limits = limits::raise_open_file_limit();
    if limits.is_sufficient() {
        log::info!(target: "setup", "{}", limits.describe());
    } else {
        log::warn!(target: "setup", "{}", limits.describe());
    }
    // Logging out, a `kill` from a terminal or a supervisor's stop arrives as a
    // signal (Cmd-Q does not: it ends the event loop and reaches the same
    // teardown through `RunEvent::Exit`, below), and a signal's default action ends this process and leaves whatever git
    // commands the UI had in flight running against the user's repository.
    let signals = procguard::install_signal_handlers();
    signals.log_setup();
    // The same logoff or force-kill that skips the signal sweep (the desktop
    // app has no console, so on Windows it gets only `WM_ENDSESSION`, which
    // ends it with `process::exit`) must not leave its children running. Each
    // owned child is held in a job of its own by `procguard::spawn`; this only
    // puts in the log whether that can work here.
    procguard::containment().log_setup();
    let builder = tauri::Builder::default();
    let builder = extension.configure_builder(builder);
    // Registered before every other plugin, as this one requires: it decides
    // whether this process is the app or a message to the app, and nothing
    // should have started initialising by the time it answers that. macOS
    // answers the same question with `desktop::launch` above, which also
    // carries banner responses and Apple-event opens the plugin cannot see.
    #[cfg(not(target_os = "macos"))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
        desktop::handle_second_instance(app, &argv, &cwd);
    }));
    // Replaces Tauri's silent, unbounded reload of a crashed page.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let builder = builder.on_web_content_process_terminate(desktop::webcrash::on_terminated);
    builder
        .plugin(desktop::navigation_guard())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--background"]),
        ))
        .manage(crate::watcher::WatcherState::default())
        .manage(desktop::DesktopState::default())
        .manage(workbench::WorkbenchState::default())
        .manage(mavi::MaviState::default())
        .manage(mods::ModsState::empty())
        .manage(keybindings::KeybindingsState::load_default())
        .setup(|app| {
            use tauri::Manager as _;
            // On Windows/Linux, `tauri_plugin_single_instance` establishes
            // single-instance ownership before `setup` runs. Migrate legacy
            // profile data here (gated on the shipped bundle identifier) before
            // WebView migration or any store writes into `Waylode/`.
            #[cfg(not(target_os = "macos"))]
            if let Err(reason) = carry_over_profile(&app.config().identifier) {
                log::error!(target: "setup", "not starting: {reason}");
                return Err(std::io::Error::other(reason).into());
            }
            // Migrate WebView origin data before `"main"` is created on all 3 OSes.
            // On macOS `launch::establish` already ran this for bundled launches;
            // running here too covers Windows and Linux after single-instance
            // ownership has been established.
            desktop::identity_migration::run_pre_webview(&app.config().identifier);
            // Registered after profile migration so `SessionLedger::for_app()`
            // opens the migrated `terminal-sessions.v1.jsonl` rather than
            // caching an empty ledger from before migration.
            app.manage(crate::terminal::TerminalSessions::from_settings());
            // This launch owns the app now: read how the last one ended, then
            // mark this one as running (cleared by `teardown::run`).
            logging::crash::begin_session();
            // A signal exit stops what procguard does not own; the normal exit
            // reaches the same teardown from `RunEvent::Exit`.
            {
                let terminals = app.state::<terminal::TerminalSessions>().inner().clone();
                let threads = app.state::<mavi::MaviState>().inner().clone();
                procguard::set_shutdown_hook(move || {
                    teardown::run(&terminals, || {
                        mavi::session::begin_host_ends(&threads, mavi::session::HOST_QUIT_LIMIT)
                    })
                });
            }
            // Before any terminal is reconnected or agent hook runs: a hook in
            // another process treats a person's mailbox message as theirs only
            // when this broker verifies the app issued it.
            #[cfg(unix)]
            if let Err(error) = alerts::approval_broker::start_desktop_broker() {
                log::warn!(target: "alerts", "the approval broker did not start; messages sent to agents will be delivered as unverified: {error}");
            }
            // The cleaner and launch-at-login agents each record one fixed
            // executable path, rewritten only on a Settings save. Compare them
            // with the running app so a moved, translocated or older copy is
            // not started every minute, and migrate any legacy "GitPulse"
            // login autostart entry on all 3 OSes.
            {
                use tauri_plugin_autostart::ManagerExt as _;
                let handle = app.handle().clone();
                let name = app.package_info().name.clone();
                if let Err(error) = crate::supervisor::spawn_once(
                    "launch-agent-check",
                    "launch agent check",
                    move || {
                        #[cfg(target_os = "macos")]
                        match storage::hygiene::background::refresh_if_stale() {
                            Ok(desktop::launch_agent::Registration::Stale { registered }) => {
                                log::warn!(target: "setup", "the cleaner LaunchAgent started {registered:?}; it now starts this app");
                            }
                            Ok(_) => {}
                            Err(error) => log::warn!(target: "setup", "cleaner LaunchAgent check: {error}", error = error.message()),
                        }
                        desktop::launch_agent::migrate_and_refresh_autostart(&name, || {
                            handle.autolaunch().enable().map_err(|e| e.to_string())
                        });
                    },
                ) {
                    log::warn!(target: "setup", "launch agent check did not start: {error}");
                }
            }
            // Installed before anything can mutate, so the first guarded action
            // of the session is announced like every one after it.
            crate::ledger::set_app_handle(app.handle().clone());
            // Long-lived GUI process: enable per-repo async WAL write batching.
            crate::ledger::enable_write_batching();
            workbench::notifications::install(app.handle());
            // Tasks other processes file (an agent over MCP) reach the board
            // without waiting for the window to lose and regain focus.
            workbench::external_changes::install(app.handle());
            // Threads an agent delegates run in this app, whether or not a page
            // has asked for them yet.
            {
                use tauri::Manager as _;
                mavi::delegate::attach(app.handle(), &app.state::<mavi::MaviState>());
            }
            // An agent's `done` is held in review until Manvi verifies it;
            // this starts that verification and settles the card.
            {
                use tauri::Manager as _;
                let changed = app.handle().clone();
                workbench::verification_driver::install(
                    app.state::<workbench::WorkbenchState>().inner().clone(),
                    move || {
                        use tauri::Emitter as _;
                        if let Err(error) = changed.emit(
                            "workbench-changed",
                            serde_json::json!({"sequence": null, "source": "external"}),
                        ) {
                            log::warn!("could not announce waiting verifications: {error}");
                        }
                    },
                );
                // CI results on an agent's branch reach its task and the
                // inbox; delivery is the notification coordinator above. Those
                // on a Mavi thread's branch are a notification, once turned on.
                workbench::ci_watch::install(
                    app.state::<workbench::WorkbenchState>().inner().clone(),
                    std::sync::Arc::new(app.state::<mavi::MaviState>().inner().clone()),
                );
            }
            // A crash or force-quit leaves its task runs holding their
            // checkouts with no owner left to end them. Release the ones whose
            // processes are provably gone, off the startup path.
            {
                use tauri::Manager as _;
                // The user's terminal session limit, before any window can
                // open a session. A file this cannot read keeps the default.
                let terminals = app.state::<terminal::TerminalSessions>().inner().clone();
                terminals.apply_stored_limit();
                let state = app.state::<workbench::WorkbenchState>().inner().clone();
                state.attach_terminals(terminals.clone());
                // Sessions a terminal host kept from an earlier app report
                // here, and a task run among them is observed again.
                terminals.bind_app(app.handle());
                #[cfg(unix)]
                {
                    let (handle, runs) = (app.handle().clone(), state.clone());
                    terminals.set_adopter(std::sync::Arc::new(move |run_id: &str| {
                        workbench::terminal_run::adopted_observer(&handle, &runs, run_id)
                    }));
                }
                log::info!(target: "terminal", "terminal sessions are held {}", match terminals.backend() {
                    "host" => "by the terminal host and survive a quit",
                    _ => "in the app",
                });
                if terminals.backend() != "host" {
                    let lost = terminals.reconcile_session_ledger();
                    if lost > 0 {
                        log::info!(target: "terminal", "marked {lost} previously running terminal session(s) as lost on launch");
                    }
                    // Always: the ledger opened unreconciled, and a window
                    // that read it before now would otherwise keep saying so.
                    terminals.session_ledger().emit_view(app.handle());
                }
                let ledger_app = app.handle().clone();
                // Safe mode (a crash loop) leaves what an earlier session held
                // alone: the terminal host is not reconnected, so no earlier run
                // is adopted or released, until the person starts normally.
                let restore_runs = !logging::crash::safe_mode();
                if !restore_runs {
                    log::warn!(target: "terminal", "safe mode: the terminal host is not reconnected and earlier task runs are left alone");
                }
                if restore_runs {
                if let Err(error) = supervisor::spawn_once(
                    "task-run-reconcile",
                    "task run reconcile",
                    move || {
                        // First: what the host holds is adopted and what ended
                        // while no app was there is recorded, so no run whose
                        // agent is still alive in the host is released, and an
                        // agent that finished gets its real exit. A host that
                        // cannot be reached answers every run as held.
                        if let Err(error) = terminals.connect_host() {
                            log::error!(target: "terminal", "the terminal host could not be reached at startup; its runs are left alone: {error}");
                        }
                        if terminals.backend() == "host" {
                            terminals.reconcile_session_ledger();
                            // Always, whether it completed or not: the ledger
                            // opened unreconciled, so a window that read it
                            // before now shows "could not check" until it is
                            // told otherwise, and a failed reconcile must say so.
                            terminals.session_ledger().emit_view(&ledger_app);
                        }
                        match state.reconcile_stale_runs() {
                        Ok(0) => {}
                        Ok(released) => {
                            log::info!(target: "workbench", "released {released} task run(s) left behind by an earlier session");
                        }
                        Err(error) => {
                            log::warn!(target: "workbench", "task run reconciliation failed: {}: {}", error.code, error.message);
                        }
                    }
                    })
                {
                    log::warn!(target: "workbench", "task run reconciliation did not start: {error}");
                }
                }
            }
            // The status item and the banner for a build the relief
            // supervisor paused. Native and read-only: it works when the web
            // view is gone, and the supervisor itself is not started here.
            if let Some(pressure) = desktop::pressure::start(app.handle()) {
                use tauri::Manager as _;
                app.manage(pressure);
            }
            {
                use tauri::Manager as _;
                let awake = desktop::awake::init_and_start(app.handle());
                app.manage(awake);
            }
            {
                use tauri::Manager as _;
                harness::steward::install(
                    app.handle(),
                    app.state::<workbench::WorkbenchState>().inner().clone(),
                    app.state::<watcher::WatcherState>().inner().clone(),
                );
                // The tab watches, and watches the app keeps on the worktrees
                // its insights and collision answers read, may vouch that a
                // worktree is unchanged so its status is not read again.
                watcher::scan_watch::install(app.state::<watcher::WatcherState>().inner());
                // While the spend caps stop agents, the usage they are judged
                // on is read here, whatever the windows are doing.
                insights::spend_refresh::install(
                    app.handle().clone(),
                    app.state::<workbench::WorkbenchState>().inner().clone(),
                    app.state::<watcher::WatcherState>().inner().clone(),
                    app.state::<terminal::TerminalSessions>().inner().clone(),
                    app.state::<mavi::MaviState>().inner().clone(),
                );
            }
            // Off the setup path: it runs the user's shell profile.
            #[cfg(unix)]
            let login_path = engine::process::start_login_shell_path_probe();
            // Also off the setup path: making the links waits for that answer,
            // then runs the hook beside this executable to ask whether it is a
            // lease wrapper, bounded at two seconds a probe.
            #[cfg(unix)]
            if let Err(error) =
                supervisor::spawn_once("lease-links", "build lease links", move || {
                    install_lease_links(login_path)
                })
            {
                log::warn!(target: "leases", "build lease links not installed: could not start: {error}");
            }
            crate::tool_install::set_app_handle(app.handle().clone());
            crate::devmap::set_build_progress_handle(app.handle().clone());
            if let Err(e) = desktop::install_menu(app.handle()) {
                log::error!(target: "setup", "menu installation failed: {e}");
                return Err(e.into());
            }
            // Cmd-Q, Dock → Quit and a Quit Apple event reach the exit guard
            // only through this; without it AppKit terminates unasked.
            #[cfg(target_os = "macos")]
            if let Err(error) = desktop::terminate::install(app.handle()) {
                log::error!(target: "setup", "quit guard not installed; AppKit quits bypass it: {error}");
            }
            // Arm the in-memory trust migration barrier before the WebView can
            // issue any trust read, hook, MCP call, or terminal spawn; the actual
            // migration runs on a background thread right after window creation.
            repository_trust::begin_async_migration();
            // Build `"main"` lazily on `--background` when the persisted tray
            // hint confirms the status icon is enabled, so login launches use
            // 0 MB WebView RAM until revealed. When `--background` is absent or
            // the persisted hint confirms the status icon is disabled (or tray
            // setup fails), show `"main"` immediately so the app is never
            // stranded without a window or status icon. When tray visibility is
            // unknown on `--background`, build `"main"` hidden until
            // `menuStateStore` projects `showStatusIcon`.
            {
                let is_background = std::env::args_os().any(|arg| arg == "--background");
                let tray_hint = desktop::hibernate::read_boot_tray_hint();
                match desktop::hibernate::resolve_background_boot_mode(is_background, tray_hint) {
                    desktop::hibernate::BackgroundBootMode::ShowMain => {
                        if let Err(error) = desktop::hibernate::build_main_window_with_visibility(
                            app.handle(),
                            false,
                            true,
                        ) {
                            log::error!(target: "setup", "main window creation failed: {error}");
                        }
                    }
                    desktop::hibernate::BackgroundBootMode::LazyTray {
                        hide_dock_when_closed,
                    } => {
                        if let Err(error) = desktop::apply_background_boot_tray(
                            app.handle(),
                            true,
                            hide_dock_when_closed,
                        ) {
                            log::warn!(
                                target: "setup",
                                "lazy background tray setup failed; building main window: {error}"
                            );
                            if let Err(build_err) =
                                desktop::hibernate::build_main_window_with_visibility(
                                    app.handle(),
                                    false,
                                    true,
                                )
                            {
                                log::error!(
                                    target: "setup",
                                    "main window creation failed: {build_err}"
                                );
                            }
                        }
                    }
                    desktop::hibernate::BackgroundBootMode::HiddenUntilMenuSync => {
                        if let Err(error) = desktop::hibernate::build_main_window_with_visibility(
                            app.handle(),
                            false,
                            false,
                        ) {
                            log::error!(target: "setup", "main window creation failed: {error}");
                        }
                        workbench::external_changes::note_main_window_on_screen(false);
                        #[cfg(target_os = "macos")]
                        {
                            let _ = app
                                .handle()
                                .set_activation_policy(tauri::ActivationPolicy::Accessory);
                        }
                    }
                }
            }
            // Spawn non-window-blocking disk and background service tasks
            // (trust migration, mod load & watcher, Antigravity plugin sync,
            // bridge migration handoff, alerts + hook bridge, host-load
            // sampler, keybindings watcher, cleaner scheduler, and idle
            // runtime resource reaper) off the pre-WebView critical path.
            // The host-load sampler is wired here and nowhere else so only the
            // app process ever samples (`tests/host_load_sampler_scope.rs`).
            {
                let sampler_app = app.handle().clone();
                startup::spawn_post_webview_tasks(app.handle(), move || {
                    start_host_load_sampler(&sampler_app);
                });
            }
            // Retries stops that could not reach their runner, which the panel
            // promises. Only the app does this, never a headless binary.
            if let Err(error) = crate::runner::start_tick() {
                log::warn!(target: "runner", "the remote session kill switch did not start: {error}");
                supervisor::note_degraded("runner kill switch", &error.to_string());
            }
            // The cold-start half of the same request the single-instance hook
            // answers for a warm one. macOS delivers it as `RunEvent::Opened`
            // instead, so reading argv there would open the repository twice.
            #[cfg(not(target_os = "macos"))]
            {
                let argv: Vec<String> = std::env::args().collect();
                if let Some(path) = desktop::repository_arg(&argv) {
                    desktop::queue_and_emit_open(app.handle(), std::path::Path::new(path));
                }
            }
            // Bridge migration receipt handoff (`~/.config/waylode/migration-state.json`)
            // runs off the setup thread inside `startup::spawn_post_webview_tasks`.
            // Last, so a request another launch sent while this one started is
            // answered after the `--background` hide above rather than undone
            // by it, and after the notification worker it may need exists.
            #[cfg(target_os = "macos")]
            desktop::launch::attach(app.handle());
            attach_land_queue_event_sink(app.handle());
            #[cfg(not(target_os = "macos"))]
            {
                if let Some(dir) = path_layout::runtime_dir() {
                    // Without the mailbox no agent reaches this app, so every
                    // way of not getting it is said, never passed over.
                    match desktop::instance::claim(&dir, desktop::instance::CLAIM_DEADLINE) {
                        desktop::instance::Claim::Primary(primary) => {
                            if let Some(error) = primary.mailbox_error() {
                                log::error!(target: "desktop", "agents cannot reach this app: {error}");
                            }
                            let orchestrate_app = app.handle().clone();
                            primary.attach_terminal_orchestrate(std::sync::Arc::new(move |call| {
                                use tauri::Manager as _;
                                let terminals =
                                    orchestrate_app.state::<crate::terminal::TerminalSessions>();
                                let ui = crate::terminal::orchestrate::AppOrchestrateUiSink::new(
                                    orchestrate_app.clone(),
                                );
                                crate::terminal::orchestrate::execute(&terminals, &ui, call)
                            }));
                            primary.attach_mavi_orchestrate(mavi::delegate::mailbox_sink(
                                app.handle(),
                            ));
                            let deliver_app = app.handle().clone();
                            primary.attach_agent_deliver(std::sync::Arc::new(move |request| {
                                desktop::serve_agent_deliver(&deliver_app, request)
                            }));
                            let _ = DESKTOP_INSTANCE_PRIMARY.set(primary);
                        }
                        desktop::instance::Claim::Secondary(other) => {
                            log::warn!(
                                target: "desktop",
                                "process {} already answers for this profile; agents reach that one",
                                other.owner_pid()
                            );
                        }
                        desktop::instance::Claim::Blocked { pid, reason } => {
                            log::error!(
                                target: "desktop",
                                "agents cannot reach this app: its mailbox is held by another process (recorded pid {pid:?}): {reason}"
                            );
                        }
                        desktop::instance::Claim::Unavailable(reason) => {
                            log::error!(target: "desktop", "agents cannot reach this app: {reason}");
                        }
                    }
                }
            }
            Ok(())
        })
        .on_menu_event(|app, event| {
            desktop::handle_menu_event(app, event.id().as_ref());
        })
        .on_window_event(|window, event| {
            desktop::handle_window_event(window, event);
        })
        // A reload replaces the page that acknowledged terminal output while
        // the processes it started keep running here. Detached before the new
        // page's script runs, so nothing it spawns is caught up in it.
        .on_page_load(desktop::handle_page_load)
        .invoke_handler(tauri::generate_handler![
            mavi::cmd_mavi_start,
            mavi::cmd_mavi_manvi_status,
            mavi::cmd_mavi_send,
            mavi::cmd_mavi_steer,
            mavi::cmd_mavi_pick_files,
            mavi::cmd_mavi_inspect_attachments,
            mavi::cmd_mavi_answer,
            mavi::cmd_mavi_revoke_rule,
            mavi::cmd_mavi_clear_rules,
            mavi::cmd_mavi_interrupt,
            mavi::cmd_mavi_schedule_resume,
            mavi::cmd_mavi_cancel_resume,
            mavi::cmd_mavi_set_mode,
            mavi::cmd_mavi_set_model,
            mavi::cmd_mavi_set_effort,
            mavi::cmd_mavi_stop,
            mavi::cmd_mavi_reconnect,
            mavi::delegate::cmd_mavi_delegate,
            mavi::delegate::cmd_mavi_delegate_options,
            mavi::delegate::cmd_mavi_delegations,
            mavi::delegate::cmd_mavi_delegation_message,
            mavi::delegate::cmd_mavi_delegation_stop,
            mavi::delegate::cmd_mavi_delegation_deliver,
            mavi::delegate::cmd_mavi_delegations_forget,
            mavi::cmd_mavi_list,
            mavi::cmd_mavi_events,
            mavi::cmd_mavi_history,
            mavi::cmd_mavi_search_messages,
            mavi::cmd_mavi_file_diff,
            mavi::cmd_mavi_list_remote_files,
            mavi::cmd_mavi_read_remote_file,
            mavi::cmd_mavi_ssh_hosts,
            mavi::cmd_mavi_ssh_probe,
            mavi::cmd_mavi_conversation_check,
            mavi::cmd_mavi_list_commands,
            mavi::cmd_mavi_mcp_action,
            mavi::cmd_mavi_mcp_context,
            mavi::cmd_mavi_summarize,
            mavi::cmd_mavi_discover_sessions,
            mavi::cmd_mavi_search_sessions,
            mavi::cmd_mavi_delete_session_index,
            commands::cmd_workbench_request,
            workbench::cmd_workbench_register_repository,
            workbench::cmd_workbench_relink_repository,
            workbench::cmd_workbench_launch_terminal,
            workbench::cmd_inbox_decompose_task,
            host_platform::cmd_host_platform,
            native_rendering::cmd_native_rendering_apply,
            browser::commands::cmd_browser_open,
            browser::commands::cmd_browser_set_bounds,
            browser::commands::cmd_browser_set_visible,
            browser::commands::cmd_browser_navigate,
            browser::commands::cmd_browser_go,
            browser::commands::cmd_browser_close,
            browser::commands::cmd_browser_snapshot,
            browser::commands::cmd_browser_snapshot_preview,
            browser::commands::cmd_browser_inspect_point,
            browser::commands::cmd_browser_discover_local_servers,
            browser::commands::cmd_browser_settings,
            browser::commands::cmd_browser_settings_save,
            cmd_pick_folder,
            cmd_list_branches,
            cmd_branch_stats,
            cmd_get_status,
            cmd_get_commit_graph,
            cmd_get_commit_graph_slice,
            cmd_cancel_read,
            cmd_get_file_diff,
            cmd_get_commit_diff,
            cmd_get_commit_file_diff,
            cmd_get_range_diff,
            cmd_get_range_files,
            cmd_get_compare_diff,
            cmd_get_compare_files,
            cmd_get_commit_notes,
            cmd_set_commit_note,
            cmd_remove_commit_note,
            cmd_get_commit_bodies,
            cmd_get_commit_files,
            cmd_get_commit_details,
            cmd_verify_commit_signature,
            cmd_verify_tag_signature,
            cmd_get_head_id,
            cmd_get_file_content,
            cmd_get_file_blob,
            cmd_write_file_content,
            cmd_create_file,
            cmd_syntax_highlight,
            cmd_stage_file,
            cmd_change_index,
            cmd_list_index_flagged_files,
            cmd_set_index_flag,
            cmd_unstage_file,
            cmd_intent_to_add,
            cmd_set_executable_mode,
            cmd_stage_selective_patch,
            cmd_unstage_selective_patch,
            cmd_discard_selective_patch,
            cmd_undo_selective_discard,
            cmd_commit,
            cmd_commit_template,
            cmd_quick_commit,
            cmd_checkout_branch,
            cmd_checkout_detached,
            cmd_create_branch,
            cmd_create_orphan_branch,
            cmd_delete_branch,
            cmd_rename_branch,
            cmd_set_upstream,
            cmd_force_move_branch,
            cmd_deadbranch_scan,
            cmd_deadbranch_clean,
            cmd_deadbranch_list_backups,
            cmd_deadbranch_restore,
            cmd_clone_repo,
            cmd_cancel_clone,
            cmd_default_clone_dir,
            cmd_preview_clone_destination,
            cmd_init_repo,
            cmd_conflict_snapshot,
            cmd_save_conflict,
            cmd_auto_resolve_conflict,
            cmd_auto_resolve_all_conflicts,
            cmd_save_export,
            cmd_export_archive,
            cmd_preview_conflict,
            cmd_get_mergetool_config,
            cmd_launch_mergetool,
            cmd_bulk_resolve_conflicts,
            cmd_list_conflict_proposals,
            cmd_load_conflict_proposal,
            cmd_build_resolved_proposal_tree,
            cmd_land_resolved_proposal,
            cmd_detect_language,
            cmd_get_file_blame,
            cmd_get_file_history,
            cmd_list_repo_files,
            cmd_palette_warm,
            cmd_palette_files,
            cmd_resolve_path_target,
            cmd_list_folder_files,
            cmd_get_folder_file_blob,
            cmd_allow_folder_edits,
            cmd_write_folder_file,
            cmd_get_file_preview,
            cmd_check_language_guards,
            cmd_inspect_asset,
            cmd_read_asset_bytes,
            cmd_read_asset_texture,
            cmd_read_asset_model,
            cmd_list_rebase_commits,
            cmd_rebase_interactive,
            cmd_get_stack_hierarchy,
            cmd_list_tags,
            cmd_get_reflog,
            cmd_list_turn_checkpoints,
            cmd_diff_turn_checkpoint,
            cmd_restore_turn_checkpoint,
            cmd_reset_preview,
            cmd_search_content,
            cmd_get_language_stats,
            cmd_get_pulse_report,
            cmd_get_knowledge_report,
            cmd_get_dora_report,
            cmd_record_pulse_snapshot,
            cmd_get_pulse_snapshots,
            cmd_scan_coverage,
            cmd_get_file_coverage,
            cmd_scan_deps_health,
            cmd_scan_secrets,
            cmd_storage_scan,
            cmd_storage_stale_worktrees,
            cmd_commit_graph_write_plan,
            cmd_commit_graph_write,
            cmd_commit_graph_write_cancel,
            cmd_tuning_plan,
            cmd_tuning_apply,
            cmd_tuning_apply_cancel,
            cmd_cache_inventory,
            cmd_cleaner_state,
            cmd_cleaner_save,
            cmd_cleaner_scan,
            cmd_cleaner_run,
            cmd_cleaner_cancel,
            cmd_hygiene_prepare,
            cmd_hygiene_cancel,
            cmd_hygiene_execute,
            cmd_branch_cleanup_plan,
            cmd_tag_cleanup_plan,
            cmd_review_outgoing_commits,
            cmd_fetch,
            cmd_fetch_prune_tags_preview,
            cmd_auto_fetch,
            cmd_pull,
            cmd_pull_rebase_config,
            cmd_list_repo_config,
            cmd_set_repo_config,
            cmd_unset_repo_config,
            cmd_read_git_exclude,
            cmd_write_git_exclude,
            cmd_sparse_checkout_status,
            cmd_sparse_checkout_set,
            cmd_sparse_checkout_add,
            cmd_sparse_checkout_disable,
            cmd_git_preflight,
            cmd_cancel_git_hooks,
            cmd_git_identity,
            cmd_set_git_identity,
            cmd_push,
            cmd_push_destination,
            cmd_merge_branch,
            cmd_restack,
            cmd_plan_restack,
            cmd_restack_unavailable,
            cmd_stash_save,
            cmd_repo_operation,
            cmd_note_tab_activated,
            cmd_last_fetch_at,
            cmd_repo_operation_action,
            cmd_stash_list,
            cmd_stash_show,
            cmd_stash_files,
            cmd_stash_file_diff,
            cmd_stash_action,
            cmd_stash_clear,
            cmd_stash_backups,
            cmd_stash_bring_back,
            cmd_cherry_pick,
            cmd_revert,
            cmd_bisect_start,
            cmd_reset,
            cmd_list_remotes,
            cmd_remote_change,
            cmd_list_submodules,
            cmd_submodule_change,
            cmd_discard_changes,
            cmd_preview_discard,
            cmd_discard_changes_batch,
            cmd_add_to_gitignore,
            cmd_restore_file_from_commit,
            cmd_github_context,
            cmd_github_runs,
            cmd_github_dependabot_alerts,
            cmd_github_author_avatars,
            cmd_github_code_scanning_alerts,
            cmd_github_create_issue,
            cmd_github_write_target,
            cmd_github_checkout_pr,
            cmd_github_open_pr_worktree,
            cmd_github_pr_view,
            cmd_github_issue_texts,
            cmd_github_pr_page,
            cmd_github_pr_search,
            cmd_github_review_requests,
            cmd_github_pr_create_check,
            cmd_github_pr_templates,
            cmd_github_pr_fill_from_commits,
            cmd_github_generate_pr_draft,
            cmd_github_cross_repo_inbox,
            cmd_github_pr_diff,
            cmd_github_manvi_review,
            cmd_github_manvi_review_branch,
            cmd_github_pr_files,
            cmd_github_pr_file_diff,
            cmd_github_pr_commits,
            cmd_github_pr_compare,
            cmd_github_pr_file_content,
            cmd_github_pr_check_annotations,
            cmd_github_pr_check_logs,
            cmd_github_run_failed_jobs,
            cmd_github_pr_preflight,
            cmd_github_pr_order,
            cmd_github_pr_sync_refs,
            cmd_github_pr_cluster,
            cmd_github_pr_plan_dry_run,
            cmd_github_pr_execute_plan,
            cmd_github_pr_timeline,
            cmd_github_pr_threads,
            cmd_github_pr_viewed_files,
            cmd_github_pr_action,
            cmd_github_workflows,
            cmd_firebase_status,
            cmd_firebase_backends,
            cmd_firebase_rollouts,
            cmd_firebase_create_rollout,
            cmd_github_trigger_workflow,
            cmd_github_rerun_run,
            cmd_github_cancel_run,
            cmd_github_set_default_remote,
            cmd_ci_local,
            cmd_watch_repo,
            cmd_unwatch_repo,
            cmd_resolve_repo,
            cmd_resolve_repo_paths_batch,
            cmd_repository_trust,
            cmd_grant_repository_trust,
            cmd_revoke_repository_trust,
            repository_trust::cmd_list_trusted_repositories,
            cmd_inspect_trusted_folder,
            cmd_grant_trusted_folder,
            cmd_list_trusted_folders,
            cmd_revoke_trusted_folder,
            cmd_adopt_ledger,
            cmd_list_worktrees,
            cmd_add_worktree,
            cmd_preview_worktree_hooks,
            cmd_approve_worktree_hooks,
            cmd_remove_worktree,
            cmd_lock_worktree,
            cmd_unlock_worktree,
            cmd_prune_worktree,
            cmd_move_worktree,
            cmd_worktree_repair_preview,
            cmd_repair_worktree,
            cmd_worktree_merge_teardown,
            cmd_worktree_merge_batch,
            cmd_worktree_merge_queue_plan,
            cmd_land_queue_status,
            cmd_post_land_restacks,
            cmd_undo_post_land_restack,
            cmd_acknowledge_post_land_restack,
            cmd_set_post_land_restack,
            cmd_set_auto_resolve_conflicts,
            cmd_worktree_cow_sync,
            cmd_worktree_routes,
            cmd_worktree_ai_summary,
            cmd_inbox_read,
            cmd_inbox_post,
            cmd_inbox_answer,
            cmd_worktree_send_message,
            cmd_inbox_withdraw,
            cmd_agent_peers,
            cmd_agent_handoff,
            cmd_claim_transfer,
            cmd_create_tag,
            cmd_delete_tag,
            cmd_push_tag,
            cmd_delete_remote_tag,
            cmd_publish_release,
            cmd_list_op_snapshots,
            cmd_latest_op_snapshot,
            cmd_undo_op_snapshot,
            cmd_harness_status,
            cmd_harness_reconnect,
            cmd_claude_key_status,
            cmd_claude_key_save,
            cmd_claude_key_delete,
            cmd_policy_dry_run,
            cmd_create_capability_grant,
            cmd_revoke_capability_grant,
            cmd_list_capability_grants,
            cmd_spend_summary,
            cmd_spend_breakers_get,
            cmd_spend_breakers_save,
            cmd_ai_status,
            cmd_manvi_use,
            cmd_manvi_steward_status,
            cmd_manvi_steward_save,
            cmd_manvi_steward_set_repo,
            cmd_manvi_steward_run_now,
            cmd_apple_intelligence_status,
            cmd_apple_intelligence_draft,
            cmd_ai_generate_commit_message,
            cmd_ai_explain_commit,
            cmd_ai_suggest_branch_name,
            cmd_ai_fix_health,
            cmd_ai_coverage_report,
            cmd_ai_review,
            cmd_terminal_spawn,
            cmd_terminal_write,
            cmd_terminal_deliver_peer,
            cmd_peer_inbox_pending,
            cmd_peer_set_auto_wake,
            cmd_terminal_ack,
            cmd_terminal_save_clipboard_image,
            cmd_terminal_clipboard_files,
            cmd_terminal_read_agent_artifact,
            cmd_terminal_resize,
            cmd_terminal_set_split_child_grid,
            cmd_terminal_publish_split_groups,
            cmd_terminal_kill,
            cmd_mavi_close_thread_children,
            cmd_terminal_incidents,
            cmd_terminal_legacy_hosts,
            cmd_terminal_legacy_kill,
            cmd_terminal_legacy_transcript,
            cmd_terminal_conversations,
            cmd_terminal_session_ledger,
            cmd_terminal_session_ledger_dismiss,
            cmd_terminal_session_ledger_reopen_check,
            cmd_terminal_set_title,
            cmd_terminal_grant_to_parent,
            cmd_terminal_backend,
            cmd_terminal_context,
            cmd_terminal_listening_ports,
            cmd_terminal_local_hostnames,
            cmd_terminal_sessions,
            cmd_terminal_transcript,
            cmd_terminal_attach,
            cmd_terminal_detach,
            cmd_terminal_run,
            cmd_terminal_console_context,
            cmd_terminal_policy_preview,
            cmd_manvi_run_action,
            cmd_boot_snapshot,
            cmd_take_pending_open,
            cmd_set_recent_menu,
            desktop::cmd_set_menu_state,
            desktop::accessibility::cmd_get_accessibility_display,
            desktop::permissions::cmd_system_permissions_status,
            desktop::permissions::cmd_open_system_settings_pane,
            desktop::popover::cmd_get_status_state,
            desktop::popover::cmd_status_action,
            desktop::popover::cmd_resize_status,
            desktop::popout::cmd_open_popout_window,
            cmd_resolve_git_root,
            cmd_open_worktree_path,
            cmd_reveal_worktree_path,
            desktop::editor::cmd_open_in_editor,
            desktop::shell::cmd_reveal_repository,
            cmd_set_exit_guard_ready,
            cmd_exit_app,
            cmd_exit_request_answer,
            cmd_webview_idle_hint,
            cmd_main_hibernate,
            cmd_main_ready,
            cmd_idle_memory_status,
            cmd_idle_memory_settings,
            cmd_idle_memory_settings_save,
            cmd_diagnostic_log_tail,
            cmd_diagnostic_persisted_log,
            cmd_diagnostic_log_files,
            cmd_diagnostic_log_forward,
            cmd_diagnostic_set_detailed,
            cmd_diagnostic_reveal_logs,
            cmd_crash_report_pending,
            cmd_crash_report_resolve,
            cmd_crash_report_post,
            cmd_crash_report_comment,
            cmd_crash_report_preflight,
            cmd_crash_report_bundle,
            cmd_crash_safe_mode_status,
            cmd_crash_safe_mode_clear,
            cmd_ledger_tail,
            cmd_ledger_sync,
            cmd_task_view,
            cmd_task_scopes,
            cmd_set_task_planned_symbols,
            cmd_bind_worktree_task,
            cmd_unbind_worktree_task,
            cmd_worktree_task,
            cmd_work_snapshot,
            cmd_catch_up,
            cmd_grants_view,
            cmd_provenance_freshness,
            cmd_provenance_freshness_batch,
            cmd_local_scan,
            cmd_codeintel_status,
            cmd_codeintel_search,
            cmd_codeintel_symbols_for_file,
            cmd_codeintel_dead_symbols,
            cmd_codeintel_suspects,
            cmd_codeintel_neighbors,
            cmd_codeintel_impact_layered_many,
            cmd_codeintel_impact_at_rung,
            cmd_codeintel_cancel,
            cmd_devmap_build,
            cmd_devmap_refresh,
            cmd_devmap_maybe_refresh,
            cmd_devmap_status,
            cmd_devmap_preview_many,
            cmd_devmap_repo_map,
            cmd_devmap_viz,
            cmd_devmap_map_preview,
            cmd_workspace_list,
            cmd_workspace_sync,
            cmd_devcouncil_init,
            cmd_devcouncil_suite_status,
            cmd_devmap_integration_preview,
            cmd_devmap_integration_survey,
            cmd_devmap_integration_apply,
            cmd_workspace_search,
            cmd_workspace_link_candidates,
            cmd_insights_snapshot,
            cmd_collision_risk,
            cmd_launch_preflight,
            cmd_plan_wave_batch,
            cmd_fleet_snapshot,
            cmd_fleet_record_metrics,
            cmd_markdown_render,
            cmd_docs_refresh,
            cmd_docs_search,
            cmd_docs_broken_links,
            cmd_docs_backlinks,
            cmd_docs_graph,
            cmd_move_path,
            cmd_delete_path,
            cmd_mcp_info,
            cmd_agent_connect_plan,
            cmd_agent_connect_apply,
            cmd_plugin_bundle_plan,
            cmd_plugin_bundle_apply,
            cmd_external_tools_status,
            cmd_external_tool_install,
            cmd_external_tool_install_cancel,
            cmd_external_tool_uninstall,
            cmd_external_tool_set_disabled,
            cmd_tool_config_get,
            cmd_tool_config_save,
            cmd_turn_checkpoint_settings,
            cmd_turn_checkpoint_settings_save,
            cmd_turn_checkpoint_mavi_save,
            cmd_claim_guard_settings,
            cmd_claim_guard_settings_save,
            cmd_compiler_cache_status,
            cmd_compiler_cache_set_enabled,
            cmd_compiler_cache_clear,
            cmd_agent_defaults,
            cmd_agent_defaults_save,
            cmd_agent_models,
            cmd_session_alerts,
            cmd_session_alerts_save,
            cmd_session_alerts_visible,
            cmd_session_attention_standing,
            cmd_session_attention_answered,
            cmd_lappi_settings,
            cmd_lappi_settings_save,
            cmd_lappi_pr_triage,
            cmd_lappi_pr_triage_batch,
            cmd_host_load_status,
            cmd_host_load_history,
            cmd_host_relief_status,
            cmd_host_relief_request_resume,
            cmd_host_relief_request_terminate,
            cmd_host_relief_request_pause,
            cmd_host_load_leases,
            cmd_host_load_idle,
            cmd_host_load_park,
            cmd_host_load_terminate_orphan,
            cmd_host_load_admit_anyway,
            cmd_host_load_settings,
            cmd_host_load_settings_save,
            cmd_attempt_review,
            cmd_attempt_review_record,
            cmd_attempt_ai_review,
            cmd_attempt_ai_review_start,
            cmd_attempt_ai_review_settings_save,
            cmd_review_gate_save,
            cmd_features,
            cmd_features_save,
            cmd_auto_verify_status,
            cmd_auto_verify_save,
            cmd_verify_status_enabled,
            cmd_verify_status_save,
            cmd_verify_status_post,
            cmd_tool_ladder,
            cmd_tool_preflight,
            cmd_runtime_deps_preflight,
            cmd_runtime_dep_install_run,
            cmd_runtime_dep_install_cancel,
            cmd_tool_verify,
            cmd_onboarding_clone_source,
            cmd_tool_capability_refresh,
            cmd_check_app_update,
            cmd_updater_channel_status,
            cmd_updater_set_channel,
            cmd_updater_check,
            cmd_updater_download_and_stage,
            cmd_updater_readiness,
            cmd_updater_apply,
            cmd_updater_rollback,
            cmd_mods_list,
            cmd_mods_install,
            cmd_mods_set_enabled,
            cmd_mods_uninstall,
            cmd_mods_approve_consent,
            cmd_mods_safe_mode,
            cmd_vscode_extensions_list,
            cmd_vscode_extensions_install,
            cmd_vscode_extensions_set_enabled,
            cmd_vscode_extensions_uninstall,
            cmd_config_export,
            cmd_config_import,
            cmd_settings_folder_status,
            cmd_settings_folder_choose,
            cmd_settings_folder_stop,
            cmd_settings_folder_commit,
            cmd_keybindings_read,
            cmd_keybindings_write,
            cmd_keybindings_validate,
            supervisor::cmd_degraded_subsystems,
            daemon_lock::cmd_daemon_status,
            // Wave-2 Primary endpoints activated in Wave-3 (22)
            cmd_forge_discover,
            cmd_forge_load_context,
            cmd_forge_post_note,
            cmd_tracker_import_linear,
            cmd_tracker_import_jira,
            cmd_integration_token_status,
            cmd_integration_token_save,
            cmd_integration_token_delete,
            cmd_runner_status,
            cmd_runner_list,
            cmd_runner_add,
            cmd_runner_probe,
            cmd_runner_signin,
            cmd_runner_signin_end,
            cmd_runner_rename,
            cmd_runner_remove,
            cmd_runner_approval_list,
            cmd_runner_approval_grant,
            cmd_runner_approval_revoke,
            cmd_runner_approval_set_mac_signin,
            cmd_runner_mac_signin_token_save,
            cmd_runner_mac_signin_token_remove,
            cmd_runner_start,
            cmd_runner_reconnect,
            cmd_runner_sessions,
            cmd_runner_stop,
            cmd_runner_bring_back,
            cmd_runner_quarantine_list,
            cmd_runner_quarantine_review,
            cmd_runner_quarantine_accept,
            cmd_runner_quarantine_reject,
            cmd_runner_cleanup,
            cmd_provision_status,
            cmd_provision_budget_set,
            cmd_provision_create,
            cmd_provision_teardown,
            cmd_get_cloud_vms_config,
            cmd_save_cloud_vms_config,
            // Wave-3 endpoints (12)
            tool_config::cmd_custom_launchers_list,
            tool_config::cmd_custom_launchers_save,
            engine::best_of_n::cmd_best_of_n_list,
            commands::cmd_best_of_n_start,
            commands::cmd_best_of_n_promote,
            engine::best_of_n::cmd_best_of_n_verify,
            engine::best_of_n::cmd_best_of_n_compare,
            commands::cmd_best_of_n_cancel,
            campaigns::commands::cmd_campaign_list,
            campaigns::commands::cmd_campaign_create,
            commands::cmd_campaign_start,
            campaigns::commands::cmd_campaign_cancel,
            commands::cmd_campaign_land,
            campaigns::commands::cmd_campaign_export_replay,
            ledger::transcript_fts::cmd_transcript_fts_search,
            mcp::inspector::cmd_mcp_inspector_recent,
            workspace::importers::cmd_workspace_import_preview,
            workspace::importers::cmd_workspace_import_apply,
            desktop::diagnostics::cmd_export_diagnostics_bundle,
            cmd_isolation_probe_backends,
            cmd_isolation_audit_devcontainer,
            cmd_isolation_get_policy,
            cmd_isolation_set_policy,
            cmd_isolation_signing_settings,
            cmd_isolation_enforce_floor,
            cmd_isolation_reconcile_lanes,
            cmd_isolation_egress_log,
            cmd_isolation_signing_log,
            cmd_enterprise_policy_status,
            cmd_enterprise_console_open,
            desktop::awake::commands::cmd_awake_status,
            desktop::awake::commands::cmd_awake_start,
            desktop::awake::commands::cmd_awake_extend,
            desktop::awake::commands::cmd_awake_end,
            desktop::awake::commands::cmd_awake_settings_get,
            desktop::awake::commands::cmd_awake_settings_save,
            desktop::awake::commands::cmd_awake_setup_commands,
            desktop::awake::commands::cmd_awake_relaunch_browser,
            desktop::awake::commands::cmd_awake_dismiss_audio_device,
            desktop::awake::commands::cmd_awake_hotspot_secret_save,
            desktop::awake::commands::cmd_awake_hotspot_secret_delete,
            desktop::awake::commands::cmd_awake_running_apps,
            cmd_lfs_read_object_preview,
            cmd_lfs_pull,
            cmd_lfs_status,
            cmd_lfs_track,
            cmd_lfs_untrack,
            cmd_lfs_list_locks,
            cmd_lfs_lock,
            cmd_lfs_unlock,
        ])
        .build(context())
        .expect("error while building Waylode")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                use tauri::Manager;
                #[cfg(not(target_os = "macos"))]
                if let Some(primary) = DESKTOP_INSTANCE_PRIMARY.get() {
                    primary.shutdown();
                }
                if let Some(reaper) = app.try_state::<idle_trim::RuntimeResourceReaper>() {
                    reaper.stop();
                }
                let _ = devmap::serve::clear_mcp_client_pool();
                #[cfg(unix)]
                alerts::approval_broker::shutdown_desktop_broker();
                teardown::run(&app.state::<terminal::TerminalSessions>(), || {
                    mavi::session::begin_host_ends(
                        &app.state::<mavi::MaviState>(),
                        mavi::session::HOST_QUIT_LIMIT,
                    )
                });
                // No campaign starts another agent from here on.
                campaigns::shared_campaign_runner().shut_down();
                // No Mavi agent outlives the app that shows it.
                mavi::stop_all(&app.state::<mavi::MaviState>());
            }
            desktop::handle_run_event(app, &event);
        });
}

#[cfg(all(feature = "gui", not(target_os = "macos")))]
static DESKTOP_INSTANCE_PRIMARY: std::sync::OnceLock<desktop::instance::Primary> =
    std::sync::OnceLock::new();

#[cfg(all(test, feature = "gui"))]
mod host_load_pulse_tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    };
    use tauri::Listener as _;

    fn hibernation_test_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn sample_pulse() -> sysload::HostLoadPulse {
        sysload::pulse_of(&sysload::status())
    }

    #[test]
    fn host_load_pulse_is_suppressed_while_hibernated_and_catches_up_on_unhibernate() {
        let _guard = hibernation_test_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                sysload::sampler::set_unhibernate_hook(None);
                sysload::sampler::set_app_hibernated(false);
            }
        }
        let _reset = ResetGuard;

        let app = tauri::test::mock_builder()
            .build(context())
            .expect("mock app");
        let received = Arc::new(AtomicUsize::new(0));
        let counter = received.clone();
        app.listen("host-load-pulse", move |_event| {
            counter.fetch_add(1, Ordering::SeqCst);
        });

        let gate = Arc::new(HostLoadPulseGate::new());
        let wake_gate = gate.clone();
        let wake_app = app.handle().clone();
        sysload::sampler::set_unhibernate_hook(Some(Arc::new(move || {
            wake_gate.emit_catchup(&wake_app);
        })));

        // Active (non-hibernated): tick emits normally.
        sysload::sampler::set_app_hibernated(false);
        gate.on_tick(app.handle(), sample_pulse());
        assert_eq!(received.load(Ordering::SeqCst), 1);

        // Hibernated: ticks must not emit host-load-pulse to webviews.
        sysload::sampler::set_app_hibernated(true);
        gate.on_tick(app.handle(), sample_pulse());
        gate.on_tick(app.handle(), sample_pulse());
        assert_eq!(
            received.load(Ordering::SeqCst),
            1,
            "hibernated ticks must suppress host-load-pulse IPC emission"
        );

        // Un-hibernating emits exactly one immediate catch-up pulse.
        sysload::sampler::set_app_hibernated(false);
        assert_eq!(
            received.load(Ordering::SeqCst),
            2,
            "set_app_hibernated(false) must emit one immediate catch-up host-load-pulse"
        );

        // Calling catch-up again without another suppressed tick is a no-op.
        assert!(!gate.emit_catchup(app.handle()));
        assert_eq!(received.load(Ordering::SeqCst), 2);
    }

    /// The page's idle shedder acts on critical pressure while the window is
    /// hidden, so that change is delivered then; the meters' own are not.
    #[test]
    fn a_hidden_window_still_hears_of_a_pressure_change() {
        let app = tauri::test::mock_builder()
            .build(context())
            .expect("mock app");
        let received = Arc::new(AtomicUsize::new(0));
        let counter = received.clone();
        app.listen("host-load-pulse", move |_event| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let gate = HostLoadPulseGate::new();
        let send = |pulse, audience| {
            gate.deliver(app.handle(), pulse, audience, std::time::Instant::now());
            received.load(Ordering::SeqCst)
        };
        let mut pulse = sample_pulse();
        pulse.pressure = sysload::PressureInput::Normal;
        assert_eq!(send(pulse, PulseAudience::OnScreen), 1);

        pulse.cpu_pct = Some(97.0);
        assert_eq!(send(pulse, PulseAudience::Hidden), 1, "a meter moved");
        pulse.pressure = sysload::PressureInput::Critical;
        assert_eq!(send(pulse, PulseAudience::Hidden), 2, "pressure rose");
        assert_eq!(send(pulse, PulseAudience::Hidden), 2, "said once");

        pulse.pressure = sysload::PressureInput::Normal;
        assert_eq!(send(pulse, PulseAudience::Asleep), 2, "nobody listens");
        assert!(gate.suppressed.load(Ordering::SeqCst));
    }

    /// A steady host still sends a window on screen something: the page takes a
    /// long silence for a sensor that stopped.
    #[test]
    fn identical_pulses_are_sent_again_only_on_screen_and_only_after_the_limit() {
        let app = tauri::test::mock_builder()
            .build(context())
            .expect("mock app");
        let received = Arc::new(AtomicUsize::new(0));
        let counter = received.clone();
        app.listen("host-load-pulse", move |_event| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let gate = HostLoadPulseGate::new();
        let pulse = sample_pulse();
        let start = std::time::Instant::now();
        let limit = sysload::PULSE_RESEND_AFTER;
        let just = std::time::Duration::from_millis(1);
        let send = |pulse, audience, after| {
            gate.deliver(app.handle(), pulse, audience, start + after);
            received.load(Ordering::SeqCst)
        };
        let on = PulseAudience::OnScreen;

        assert_eq!(send(pulse, on, std::time::Duration::ZERO), 1);
        assert_eq!(send(pulse, on, limit - just), 1, "not yet");
        assert_eq!(send(pulse, on, limit), 2, "the limit has passed");
        assert_eq!(
            send(pulse, on, limit * 2 - just),
            2,
            "counted from the last sent"
        );
        assert_eq!(send(pulse, on, limit * 2), 3);

        let mut changed = pulse;
        changed.enabled = !changed.enabled;
        assert_eq!(
            send(changed, on, limit * 2 + just),
            4,
            "a change goes at once"
        );

        assert_eq!(send(changed, PulseAudience::Hidden, limit * 10), 4);
        assert_eq!(send(changed, PulseAudience::Asleep, limit * 20), 4);
    }
}

#[cfg(all(test, feature = "gui"))]
mod train_event_tests {
    use super::*;
    use std::sync::{mpsc, Mutex};
    use std::time::Duration;
    use tauri::Listener as _;

    /// What the app attaches is the queue: sending comes back while the window's
    /// listener is still stuck in the event, and the event does arrive.
    #[test]
    fn the_app_attaches_a_queue_in_front_of_its_window() {
        const REPO: &str = "/attach-land-queue-event-sink-test";
        let app = tauri::test::mock_builder().build(context()).unwrap();
        let (release, go_on) = mpsc::channel::<()>();
        let (seen, events) = mpsc::channel();
        let go_on = Mutex::new(go_on);
        app.listen(engine::land_queue::LAND_QUEUE_TRAIN_EVENT, move |event| {
            // Another test may use the shared queue meanwhile.
            if !event.payload().contains(REPO) {
                return;
            }
            let _ = go_on.lock().unwrap().recv_timeout(Duration::from_secs(30));
            let _ = seen.send(event.payload().to_string());
        });
        attach_land_queue_event_sink(app.handle());
        let queue = engine::land_queue::global_land_queue();
        queue.send_event(engine::land_queue::LandQueueTrainEvent {
            repo_path: REPO.to_string(),
            repo_key: format!("{REPO}/.git"),
            target_branch: "main".to_string(),
            transition: "idle".to_string(),
            active: false,
            effective_depth: 1,
            configured_depth: 1,
            governor_clamp_reason: None,
            speculative_train_hits: 0,
            train_invalidations: 0,
            bisection_steps: 0,
            tree_verify_cache_hits: 0,
            cas_attempts: 0,
            slots: Vec::new(),
            timestamp_ms: 1,
        });
        let early = events.try_recv();
        release.send(()).unwrap();
        let arrived = events.recv_timeout(Duration::from_secs(30));
        queue.set_event_sink(None);
        assert!(early.is_err(), "the sender waited for the listener");
        assert!(arrived.unwrap().contains(REPO));
    }
}
