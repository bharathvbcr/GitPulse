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
pub mod ai;
pub mod alerts;
pub mod analyzer;
pub(crate) mod atomic_file;
pub mod browser;
pub mod campaigns;
pub mod ci_local;
pub mod codeintel;
#[cfg(feature = "gui")]
pub mod commands;
pub(crate) mod coverage_toolchain;
pub mod daemon;
pub mod daemon_lock;
pub(crate) mod deadline;
#[cfg(feature = "gui")]
pub mod desktop;
#[cfg(not(feature = "gui"))]
#[path = "desktop_headless.rs"]
pub mod desktop;
pub mod devmap;
pub mod diff;
#[cfg(feature = "gui")]
pub mod docs;
pub mod engine;
pub mod env_compat;
pub mod env_parity;
pub mod firebase;
mod fs_entry;
pub mod github;
pub mod grants;
pub mod graph;
pub mod harness;
pub mod hooks;
#[cfg(feature = "gui")]
pub mod host_platform;
// Both builds: `ledger::transcript_fts` checkpoints its WAL through
// `trim_sqlite_connection`. The hibernate pass itself is `gui`-only.
pub mod idle_trim;
pub mod ingest;
pub mod insights;
pub mod ipc_error;
pub mod isolation;
pub mod lappi;
pub mod leak_scan;
pub mod lease_clock;
pub mod ledger;
pub mod limits;
pub mod listeners;
#[cfg(unix)]
pub mod local_socket;
pub mod logging;
pub mod lru_map;
#[cfg(target_os = "macos")]
pub(crate) mod macos_cf;
#[cfg(feature = "gui")]
pub mod markdown;
#[cfg(feature = "gui")]
pub mod mavi;
/// The headless build hosts no Mavi threads (the chat surface, its sessions and
/// `MaviState` are desktop-only), but `wayloded` still answers the
/// `mavi.file_diff` and `mavi.fingerprint` control-plane RPCs a desktop's
/// remote thread asks of it. Those need only the SSH path rules and the
/// worktree diff and fingerprint readers, which use no Tauri, so the headless
/// build compiles just those two files from `src/mavi/`.
#[cfg(not(feature = "gui"))]
pub mod mavi {
    pub mod ssh;
    pub(crate) mod worktree;
}
pub mod mcp;
// Declarative mods are a desktop customization surface: the watcher emits to the
// Tauri webview, and every caller is the desktop shell. Headless builds have no
// Tauri in the graph (spec 004 T-25).
#[cfg(feature = "gui")]
pub mod mods;
#[cfg(feature = "gui")]
pub mod native_rendering;
pub mod ndjson;
pub mod offline;
pub mod ops;
pub mod output;
mod pools;
// Linux only: the group-of-one rule it exercises is applied there only, and it
// reads /etc/passwd and /etc/group. Its oracle's own tests run on every unix.
#[cfg(all(test, unix))]
mod private_group_live_tests;
pub mod procguard;
pub mod remote;
pub mod remote_image;
pub mod repository_trust;
pub(crate) mod rt;
pub mod runner;
pub(crate) mod secitem;
pub mod secret_bundles;
pub mod secrets;
pub mod singleflight;
pub mod stack;
pub mod storage;
pub mod supervisor;
#[cfg(feature = "gui")]
pub mod syntax;
pub mod sysload;
pub mod tasks;
pub mod teardown;
pub mod terminal;
#[cfg(test)]
pub(crate) mod test_support;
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
pub mod workbench;
pub mod workspace;
pub mod workspace_registry;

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

/// Verdict summary key used to suppress redundant `host-load-pulse` IPC when
/// the main window is hidden or hibernated.
#[cfg(feature = "gui")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PulseEmitKey {
    enabled: bool,
    pressure: sysload::PressureInput,
    admit: bool,
    shed_background: bool,
    shed_reactive: bool,
    binding: Option<sysload::Binding>,
    notice: bool,
    overridden: bool,
}

#[cfg(feature = "gui")]
impl PulseEmitKey {
    fn of(pulse: &sysload::HostLoadPulse) -> Self {
        Self {
            enabled: pulse.enabled,
            pressure: pulse.pressure,
            admit: pulse.governor.admit,
            shed_background: pulse.governor.shed_background,
            shed_reactive: pulse.governor.shed_reactive,
            binding: pulse.governor.binding,
            notice: pulse.governor.notice,
            overridden: pulse.governor.overridden,
        }
    }
}

/// Returns whether `host-load-pulse` should be emitted to the WebView.
/// Always emits while visible; while hidden or hibernated, emits only on a
/// refusal notice or a verdict change.
#[cfg(feature = "gui")]
fn should_emit_host_load_pulse(
    hidden_or_hibernated: bool,
    last: &mut Option<PulseEmitKey>,
    pulse: &sysload::HostLoadPulse,
) -> bool {
    let key = PulseEmitKey::of(pulse);
    if !hidden_or_hibernated {
        *last = Some(key);
        return true;
    }
    if pulse.governor.notice || *last != Some(key) {
        *last = Some(key);
        return true;
    }
    false
}

/// Starts the app's host-load sampler, emitting each tick's pulse as
/// `host-load-pulse`. A platform with no sensor, or no config directory,
/// logs why and runs without one; Health then reports the sensor dead.
#[cfg(feature = "gui")]
fn start_host_load_sampler<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Emitter as _;
    let Some(dir) = tool_config::default_config_dir() else {
        log::warn!(target: "host_load", "no per-user config directory; the host-load sampler is not running");
        return;
    };
    let mut options = sysload::SamplerOptions::new(dir);
    options.enabled = Box::new(|| tool_config::host_load_settings().enabled);
    options.govern_launches = Box::new(|| tool_config::host_load_settings().govern_launches);
    options.profile_choice = Box::new(|| tool_config::host_load_settings().profile);
    options.thresholds = Box::new(|| tool_config::host_load_settings().thresholds);
    let emitter = app.clone();
    let last_emitted = std::sync::Mutex::new(None);
    options.on_tick = Some(Box::new(move |pulse| {
        harness::steward::notify_pulse(&pulse);
        let hidden_or_hibernated = sysload::is_main_window_hidden_or_hibernated();
        let should_emit = {
            let mut guard = last_emitted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            should_emit_host_load_pulse(hidden_or_hibernated, &mut guard, &pulse)
        };
        if should_emit {
            if let Err(error) = emitter.emit("host-load-pulse", pulse) {
                log::debug!(target: "host_load", "pulse not delivered: {error}");
            }
        }
    }));
    let queue_emitter = app.clone();
    sysload::launch_queue::set_on_change(Some(std::sync::Arc::new(move || {
        let pulse = sysload::pulse_of(&sysload::status());
        if let Err(error) = queue_emitter.emit("host-load-pulse", pulse) {
            log::debug!(target: "host_load", "queue pulse not delivered: {error}");
        }
    })));
    match sysload::start_app(options) {
        // Runs for the life of the process; the handle is not needed to stop
        // it, because the process exiting is what stops it.
        Ok(handle) => std::mem::forget(handle),
        Err(error) => log::warn!(target: "host_load", "host-load sampler not started: {error}"),
    }
}

/// Makes the `cargo` and `go` links an agent's PATH starts with
/// (`sysload::lease::bin_dir`), pointing at the `waylode-hook` beside this
/// executable. A failure is logged and shown by Health ("not gated"); the
/// builds then run unleased, never blocked.
#[cfg(feature = "gui")]
#[cfg(unix)]
fn install_lease_links() {
    let Some(config) = tool_config::default_config_dir() else {
        log::warn!(target: "leases", "no per-user config directory; build leases have no links");
        return;
    };
    let hook = std::env::current_exe().ok().and_then(|exe| {
        let dir = exe.parent()?;
        let primary = dir.join("waylode-hook");
        if primary.exists() {
            Some(primary)
        } else {
            let legacy = dir.join("gitpulse-hook");
            if legacy.exists() {
                Some(legacy)
            } else {
                Some(primary)
            }
        }
    });
    let Some(hook) = hook else {
        log::warn!(target: "leases", "cannot locate waylode-hook; build leases have no links");
        return;
    };
    if desktop::launch_agent::is_ephemeral_mount(&hook) {
        let kind = if desktop::launch_agent::is_appimage_mount(&hook) {
            "a Linux AppImage temporary mount; install a package (.deb/.rpm) or standalone binaries for persistent build lease links"
        } else {
            "a macOS App Translocation path; move Waylode.app into /Applications and reopen it"
        };
        log::warn!(
            target: "leases",
            "skipping build lease links: {} runs from {kind}",
            hook.display()
        );
        return;
    }
    if let Err(error) = sysload::lease::ensure_links(&config, &hook) {
        log::warn!(target: "leases", "build lease links not installed: {error}");
    }
}

/// Makes the `pkill`, `killall`, `git`, `rm`, `chmod`, and `chown` links in
/// `<config>/guard-bin`, pointing at the `waylode-hook` beside this executable.
/// Non-Claude agent PTYs (`codex`, `agy`, `grok`) prepend this directory to
/// `PATH` so high-risk commands pass through Signal Guard and Manvi's command
/// gate before `exec`.
#[cfg(feature = "gui")]
#[cfg(unix)]
fn install_guard_links() {
    let Some(config) = tool_config::default_config_dir() else {
        log::warn!(target: "hooks", "no per-user config directory; command-guard shim has no links");
        return;
    };
    let hook = std::env::current_exe().ok().and_then(|exe| {
        let dir = exe.parent()?;
        let primary = dir.join("waylode-hook");
        if primary.exists() {
            Some(primary)
        } else {
            let legacy = dir.join("gitpulse-hook");
            if legacy.exists() {
                Some(legacy)
            } else {
                Some(primary)
            }
        }
    });
    let Some(hook) = hook else {
        log::warn!(target: "hooks", "cannot locate waylode-hook; command-guard shim has no links");
        return;
    };
    if desktop::launch_agent::is_ephemeral_mount(&hook) {
        let kind = if desktop::launch_agent::is_appimage_mount(&hook) {
            "a Linux AppImage temporary mount; install a package (.deb/.rpm) or standalone binaries for persistent command-guard shim links"
        } else {
            "a macOS App Translocation path; move Waylode.app into /Applications and reopen it"
        };
        log::warn!(
            target: "hooks",
            "skipping command-guard shim links: {} runs from {kind}",
            hook.display()
        );
        return;
    }
    if let Err(error) = hooks::guard_shim::ensure_links(&config, &hook) {
        log::warn!(target: "hooks", "command-guard shim links not installed: {error}");
    }
}

#[cfg(feature = "gui")]
fn prompt_blocked_profile_migration(reason: &str) -> bool {
    use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
    let message = format!(
        "Waylode cannot carry over your existing GitPulse profile while a legacy GitPulse process is still running ({reason}).\n\nClose GitPulse (including any running GitPulse terminal host or background daemon), then choose Retry — or Quit so Waylode does not create an empty profile."
    );
    let result = MessageDialog::new()
        .set_level(MessageLevel::Warning)
        .set_title("Waylode — Finish Closing GitPulse")
        .set_description(&message)
        .set_buttons(MessageButtons::OkCancelCustom(
            "Retry".to_string(),
            "Quit".to_string(),
        ))
        .show();
    matches!(result, MessageDialogResult::Ok | MessageDialogResult::Yes)
        || matches!(result, MessageDialogResult::Custom(ref label) if label == "Retry")
}
#[cfg(feature = "gui")]
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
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
    #[cfg(target_os = "linux")]
    desktop::linux_graphics::log_startup_decision();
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
    // If a live legacy process blocks migration, never boot into an empty
    // `Waylode/` profile (which would cause permanent `TargetAlreadyExists`
    // lockout on later launches).
    #[cfg(target_os = "macos")]
    if let Err(reason) = tool_config::migrate_profile_dir(
        Some(desktop::identity_migration::SHIPPED_IDENTIFIER),
        prompt_blocked_profile_migration,
    ) {
        log::error!(
            target: "setup",
            "aborting startup to prevent empty-profile migration lockout: {reason}"
        );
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
        .manage({
            let watcher_state = crate::watcher::WatcherState::default();
            crate::watcher::lifecycle::register(&watcher_state);
            watcher_state
        })
        .manage(crate::engine::patch_session::PatchSessionStore::default())
        .manage(desktop::DesktopState::default())
        .manage(workbench::WorkbenchState::default())
        .manage(singleflight::IpcSingleFlight::default())
        .manage(mavi::MaviState::default())
        .manage(mods::ModsState::load_default())
        .manage(crate::github::diff_cache::PrDiffIndexCache::default())
        .setup(|app| {
            use tauri::Manager as _;
            // On Windows/Linux, `tauri_plugin_single_instance` establishes
            // single-instance ownership before `setup` runs. Migrate legacy
            // profile data here (gated on the shipped bundle identifier) before
            // WebView migration or any store writes into `Waylode/`.
            #[cfg(not(target_os = "macos"))]
            if let Err(reason) = tool_config::migrate_profile_dir(
                Some(&app.config().identifier),
                prompt_blocked_profile_migration,
            ) {
                log::error!(
                    target: "setup",
                    "aborting startup to prevent empty-profile migration lockout: {reason}"
                );
                return Err(std::io::Error::other(format!(
                    "profile migration blocked by live GitPulse process: {reason}"
                ))
                .into());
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
                procguard::set_shutdown_hook(move || teardown::run(&terminals));
            }
            // Run synchronously after single-instance ownership is established
            // and before hooks/MCP/terminals open, so filename migration never
            // races live readers or revocations. Dual-read still finds any
            // record past the cap, so a failure never blocks startup.
            match repository_trust::persistent_root() {
                Ok(root) => {
                    if let Err(error) = repository_trust::migrate_store(&root) {
                        log::warn!(target: "trust", "repository trust migration failed: {error}", error = error.message());
                    }
                }
                Err(error) => {
                    log::warn!(target: "trust", "repository trust migration skipped: {error}", error = error.message());
                }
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
            workbench::notifications::install(app.handle());
            // Tasks other processes file (an agent over MCP) reach the board
            // without waiting for the window to lose and regain focus.
            workbench::external_changes::install(app.handle());
            // An agent's `done` is held in review until Manvi verifies it;
            // this starts that verification and settles the card.
            {
                use tauri::Manager as _;
                workbench::verification_driver::install(
                    app.state::<workbench::WorkbenchState>().inner().clone(),
                );
                // CI results on an agent's branch reach its task and the
                // inbox; delivery is the notification coordinator above.
                workbench::ci_watch::install(
                    app.state::<workbench::WorkbenchState>().inner().clone(),
                );
                // Recurring cron and GitHub-triggered workbench routines run
                // through the same host-owned trust and RateGovernor gates.
                workbench::routine_scheduler::install(
                    app.state::<workbench::WorkbenchState>().inner().clone(),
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
            // Start the desktop approval broker before any hooks or session
            // notifications run so `gitpulse-hook` can verify HumanConfirmed
            // and SystemSteward mailbox issuances fail-closed.
            #[cfg(unix)]
            match alerts::approval_broker::start_default_broker() {
                Ok(true) => {}
                Ok(false) => {
                    log::info!(
                        target: "alerts",
                        "approval broker socket already owned by another control-plane host"
                    );
                }
                Err(error) => {
                    log::warn!(
                        target: "alerts",
                        "approval broker socket did not start: {error}"
                    );
                }
            }
            // Session notifications share the notification centre installed
            // above, so they start after it — but unconditionally, because a
            // centre that failed to install is a fault the status readout has
            // to be able to report rather than a reason to have no worker.
            alerts::start(workbench::notifications::session_host(app.handle()));
            {
                use tauri::{Emitter as _, Manager as _};
                let emit_app = app.handle().clone();
                workbench::resume_scheduler::ResumeScheduler::shared().set_emitter(
                    std::sync::Arc::new(move |event, payload| {
                        let _ = emit_app.emit(event, payload);
                    }),
                );
                let term_state = app.state::<terminal::TerminalSessions>().inner().clone();
                workbench::resume_scheduler::ResumeScheduler::shared().set_terminal_handler(
                    std::sync::Arc::new(move |info, _permit| {
                        // The hook `error` (StopFailure) that schedules this
                        // usually arrives while the agent TUI still holds the
                        // terminal foreground, so a relaunch command typed
                        // now would land as a prompt to the agent. Ask what
                        // holds the foreground first: the agent gets a plain
                        // continuation prompt, a bare shell gets the resume
                        // command (only for a well-formed session id), and
                        // anything else (an editor, a pager, unknown) gets
                        // nothing.
                        let fg = match terminal::foreground_fast(&term_state, &info.session_id) {
                            Ok(fg) => fg.process,
                            Err(err) => {
                                log::warn!(
                                    target: "terminal",
                                    "rate-limit auto-resume skipped for {}: {err}",
                                    info.session_id
                                );
                                return;
                            }
                        };
                        let Some(process) = fg.as_deref().map(str::trim).filter(|p| !p.is_empty())
                        else {
                            log::warn!(
                                target: "terminal",
                                "rate-limit auto-resume skipped for {}: foreground process unknown",
                                info.session_id
                            );
                            return;
                        };
                        let stem = process.trim_start_matches('-').to_ascii_lowercase();
                        let is_shell = matches!(
                            stem.as_str(),
                            "zsh" | "bash" | "sh" | "fish" | "dash" | "csh" | "tcsh" | "ksh"
                                | "nu" | "pwsh" | "powershell" | "powershell.exe" | "cmd"
                                | "cmd.exe"
                        );
                        let safe_sid = info.provider_session_id.as_deref().filter(|sid| {
                            !sid.is_empty()
                                && sid
                                    .chars()
                                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                        });
                        let cmd = if is_shell {
                            match (info.provider.as_str(), safe_sid) {
                                ("claude", Some(sid)) => format!("claude --resume {sid}\r"),
                                ("codex", Some(sid)) => format!("codex resume {sid}\r"),
                                _ => {
                                    log::info!(
                                        target: "terminal",
                                        "rate-limit auto-resume skipped for {}: agent exited and no resumable session id",
                                        info.session_id
                                    );
                                    return;
                                }
                            }
                        } else if terminal::is_interactive_shell_or_editor(process) {
                            log::info!(
                                target: "terminal",
                                "rate-limit auto-resume skipped for {}: '{process}' holds the foreground",
                                info.session_id
                            );
                            return;
                        } else {
                            "Continue from where you left off.\r".to_owned()
                        };
                        if let Err(err) =
                            terminal::write_to_session(&term_state, &info.session_id, &cmd)
                        {
                            log::warn!(
                                target: "terminal",
                                "rate-limit auto-resume write failed for {}: {err}",
                                info.session_id
                            );
                        }
                    }),
                );
            }
            // The host-load sampler: here and nowhere else, so only the app
            // process ever samples (`tests/host_load_sampler_scope.rs` pins
            // that). A second GitPulse beside this one loses the snapshot's
            // writer election and reads instead.
            start_host_load_sampler(app.handle());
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
                // Single shared low-frequency liveness sweeper (5-minute cadence
                // while visible, blocked with no timer while hidden).
                watcher::install_liveness_sweeper(
                    app.state::<watcher::WatcherState>().inner().clone(),
                );
            }
            // Off the setup path: making the links runs the hook beside this
            // executable to ask whether it is a lease wrapper, bounded at two
            // seconds a probe, which startup must not wait for.
            #[cfg(unix)]
            if let Err(error) =
                supervisor::spawn_once("lease-links", "build lease links", install_lease_links)
            {
                log::warn!(target: "leases", "build lease links not installed: could not start: {error}");
            }
            #[cfg(unix)]
            if let Err(error) = supervisor::spawn_once(
                "guard-links",
                "command guard shim links",
                install_guard_links,
            ) {
                log::warn!(target: "hooks", "command-guard shim links not installed: could not start: {error}");
            }
            alerts::bridge::apply(tool_config::session_alerts().hook_bridge);
            workbench::agy_plugin::apply_from_settings();
            if !mods::is_safe_mode() {
                if let Ok(root) = mods::mods_root_dir() {
                    use tauri::Manager as _;
                    let mods_state = app.state::<mods::ModsState>();
                    if let Ok(w) = mods::watcher::ModWatcher::start(
                        app.handle().clone(),
                        &root,
                        std::sync::Arc::clone(&mods_state.registry),
                    ) {
                        let mut guard = mods_state
                            .watcher
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        *guard = Some(w);
                    }
                }
            }
            crate::tool_install::set_app_handle(app.handle().clone());
            crate::browser::set_app_handle(app.handle().clone());
            crate::devmap::set_build_progress_handle(app.handle().clone());
            if let Err(error) = storage::hygiene::global::start_scheduler() {
                log::error!("Cleaner scheduler failed to start: {error}", error = error.message());
            }
            if let Err(error) = runner::start_tick() {
                log::error!(target: "runner", "Runner heartbeat & kill-switch tick failed to start: {error}");
                supervisor::note_degraded(
                    "runner kill switch",
                    &format!("runner tick failed to start: {error}"),
                );
            }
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
                        sysload::set_main_window_visible(false);
                        sysload::set_main_window_focused(false);
                        #[cfg(target_os = "macos")]
                        {
                            let _ = app
                                .handle()
                                .set_activation_policy(tauri::ActivationPolicy::Accessory);
                        }
                    }
                }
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
            // Last, so a request another launch sent while this one started is
            // answered after the `--background` hide above rather than undone
            // by it, and after the notification worker it may need exists.
            #[cfg(target_os = "macos")]
            desktop::launch::attach(app.handle());
            Ok(())
        })
        .on_menu_event(|app, event| {
            desktop::handle_menu_event(app, event.id().as_ref());
        })
        .on_window_event(|window, event| {
            if window.label() == "main" {
                match event {
                    tauri::WindowEvent::Focused(focused) => {
                        sysload::set_main_window_focused(*focused);
                        if *focused {
                            sysload::set_main_window_visible(true);
                        }
                    }
                    tauri::WindowEvent::Destroyed => {
                        sysload::set_main_window_visible(false);
                        sysload::set_main_window_focused(false);
                    }
                    _ => {}
                }
            }
            desktop::handle_window_event(window, event);
        })
        // A reload replaces the page that acknowledged terminal output while
        // the processes it started keep running here. Detached before the new
        // page's script runs, so nothing it spawns is caught up in it.
        .on_page_load(desktop::handle_page_load)
        .invoke_handler(tauri::generate_handler![
            mavi::cmd_mavi_start,
            mavi::cmd_mavi_harnesses,
            mavi::cmd_mavi_send,
            mavi::cmd_mavi_pick_files,
            mavi::cmd_mavi_inspect_attachments,
            mavi::cmd_mavi_answer,
            mavi::cmd_mavi_interrupt,
            mavi::cmd_mavi_steer,
            mavi::cmd_mavi_set_mode,
            mavi::cmd_mavi_set_model,
            mavi::cmd_mavi_set_effort,
            mavi::cmd_mavi_stop,
            mavi::cmd_mavi_rate_limit_resume,
            mavi::cmd_mavi_rate_limit_cancel,
            mavi::cmd_mavi_rate_limit_set_auto_resume,
            mavi::cmd_mavi_list,
            mavi::cmd_mavi_events,
            mavi::cmd_mavi_history,
            mavi::cmd_mavi_file_diff,
            mavi::cmd_mavi_turn_file_content,
            mavi::cmd_mavi_revert_hunk,
            mavi::cmd_mavi_ssh_hosts,
            mavi::cmd_mavi_ssh_probe,
            mavi::cmd_mavi_backends,
            mavi::cmd_mavi_conversation_check,
            mavi::cmd_mavi_summarize,
            mavi::cmd_mavi_cached_events,
            mavi::cmd_mavi_forget_cache,
            workbench::cmd_workbench_request,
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
            browser::commands::cmd_browser_apply_edit_batch,
            browser::commands::cmd_browser_reset_edits,
            browser::commands::cmd_browser_save_edit_manifest,
            browser::commands::cmd_browser_discover_local_servers,
            cmd_pick_folder,
            cmd_count_branches,
            cmd_list_branches,
            cmd_branch_stats,
            cmd_get_status,
            cmd_get_commit_graph,
            cmd_cancel_read,
            cmd_get_file_diff,
            cmd_get_commit_diff,
            cmd_get_commit_file_diff,
            cmd_get_compare_diff,
            cmd_get_compare_files,
            cmd_get_commit_notes,
            cmd_get_commit_bodies,
            cmd_get_commit_files,
            cmd_get_commit_details,
            cmd_verify_commit_signature,
            cmd_get_commit_signing_config,
            cmd_get_head_id,
            cmd_get_file_content,
            cmd_get_file_blob,
            cmd_write_file_content,
            cmd_create_file,
            cmd_create_dir,
            cmd_syntax_highlight,
            cmd_stage_file,
            cmd_change_index,
            cmd_unstage_file,
            cmd_stage_selective_patch,
            cmd_unstage_selective_patch,
            cmd_discard_selective_patch,
            cmd_commit,
            cmd_quick_commit,
            cmd_checkout_branch,
            cmd_checkout_detached,
            cmd_create_branch,
            cmd_delete_branch,
            cmd_rename_branch,
            cmd_deadbranch_scan,
            cmd_deadbranch_clean,
            cmd_deadbranch_list_backups,
            cmd_deadbranch_restore,
            cmd_clone_repo,
            cmd_cancel_clone,
            cmd_conflict_snapshot,
            cmd_save_conflict,
            cmd_save_export,
            cmd_patch_preview_export,
            cmd_patch_export_folder,
            cmd_patch_open_session,
            cmd_patch_close_session,
            cmd_patch_apply_session,
            cmd_preview_conflict,
            cmd_load_conflict_proposal,
            cmd_build_resolved_proposal_tree,
            cmd_detect_language,
            cmd_get_file_blame,
            cmd_investigate_file_history,
            cmd_investigate_line_history,
            cmd_investigate_pickaxe,
            cmd_list_repo_files,
            cmd_get_tree_window,
            cmd_toggle_tree_dir,
            cmd_query_workspace_files,
            cmd_evict_workspace_tree,
            cmd_open_document,
            cmd_get_document_lines,
            cmd_search_document,
            cmd_close_document,
            cmd_resolve_path_target,
            cmd_list_folder_files,
            cmd_get_folder_file_blob,
            cmd_rebase_interactive,
            cmd_cancel_rebase,
            cmd_rebase_plan_commits,
            cmd_get_stack_hierarchy,
            cmd_list_tags,
            cmd_get_reflog,
            cmd_get_reflog_page,
            cmd_list_turn_checkpoints,
            cmd_list_turn_checkpoint_files,
            cmd_diff_turn_checkpoint,
            cmd_preview_turn_checkpoint_restore,
            cmd_diff_turn_checkpoint_file,
            cmd_restore_turn_checkpoint,
            cmd_turn_checkpoint_settings,
            cmd_turn_checkpoint_settings_save,
            cmd_restore_turn_checkpoint_files,
            cmd_non_standard_ref_inventory,
            cmd_reset_preview,
            cmd_search_content,
            cmd_replace_content,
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
            cmd_scan_env_parity,
            cmd_reveal_env_value,
            cmd_update_env_entry,
            cmd_sync_missing_env_keys,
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
            cmd_auto_fetch,
            cmd_pull,
            cmd_pull_rebase_config,
            cmd_git_preflight,
            cmd_cancel_git_hooks,
            cmd_git_identity,
            cmd_set_git_identity,
            cmd_push,
            cmd_merge_branch,
            cmd_restack,
            cmd_stash_save,
            cmd_repo_operation,
            cmd_bisect_start,
            cmd_bisect_mark,
            cmd_bisect_run,
            cmd_bisect_replay,
            cmd_bisect_reset,
            cmd_note_tab_activated,
            cmd_last_fetch_at,
            cmd_repo_operation_action,
            cmd_stash_list,
            cmd_stash_show,
            cmd_stash_action,
            cmd_cherry_pick,
            cmd_revert,
            cmd_reset,
            cmd_list_remotes,
            cmd_remote_change,
            cmd_list_submodules,
            cmd_submodule_change,
            cmd_discard_changes,
            cmd_remote_context,
            cmd_github_list_repos,
            cmd_github_runs,
            cmd_github_prs_page,
            cmd_github_issues_page,
            cmd_github_releases_page,
            cmd_github_workflows_page,
            cmd_github_runs_page,
            cmd_github_dependabot_alerts,
            cmd_github_dependabot_alerts_page,
            cmd_github_author_avatars,
            cmd_github_code_scanning_alerts,
            cmd_github_code_scanning_alerts_page,
            cmd_github_create_issue,
            cmd_github_checkout_pr,
            cmd_github_open_pr_worktree,
            cmd_github_pr_view,
            cmd_github_pr_diff,
            cmd_github_pr_review_threads,
            cmd_github_pr_thread_action,
            cmd_github_pr_files,
            cmd_github_pr_file_patch,
            cmd_github_pr_review_state,
            cmd_github_pr_review_mutation,
            cmd_github_pr_commit_diff,
            cmd_github_pr_timeline,
            cmd_github_pr_action,
            cmd_forge_pr_action,
            cmd_forge_pr_body,
            cmd_github_workflows,
            cmd_github_run_jobs,
            cmd_github_job_log,
            cmd_firebase_status,
            cmd_firebase_backends,
            cmd_firebase_rollouts,
            cmd_firebase_create_rollout,
            cmd_github_trigger_workflow,
            cmd_github_rerun_run,
            cmd_github_cancel_run,
            cmd_github_set_default_remote,
            cmd_github_run_failed_log,
            cmd_ci_local,
            cmd_watch_repo,
            cmd_unwatch_repo,
            cmd_resolve_repo,
            cmd_resolve_repos_batch,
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
            cmd_detect_competitor_hooks,
            cmd_import_competitor_hooks,
            cmd_save_worktree_hooks,
            cmd_read_worktree_include,
            cmd_save_worktree_include,
            cmd_run_worktree_action,
            cmd_remove_worktree,
            cmd_lock_worktree,
            cmd_unlock_worktree,
            cmd_prune_worktree,
            cmd_worktree_merge_teardown,
            cmd_worktree_merge_batch,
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
            cmd_publish_release,
            cmd_list_op_snapshots,
            cmd_undo_op_snapshot,
            cmd_harness_status,
            cmd_harness_reconnect,
            cmd_claude_key_status,
            cmd_claude_key_save,
            cmd_claude_key_delete,
            cmd_policy_dry_run,
            cmd_active_policy_bundle,
            cmd_create_capability_grant,
            cmd_revoke_capability_grant,
            cmd_list_capability_grants,
            cmd_audit_export_generate,
            cmd_spend_summary,
            cmd_run_spend_summary,
            cmd_spend_breakers_save,
            cmd_spend_breaker_waive,
            cmd_spend_breaker_revoke_waiver,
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
            cmd_ai_pre_review,
            cmd_terminal_spawn,
            cmd_terminal_write,
            cmd_terminal_write_reference,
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
            cmd_terminal_listening_ports_batch,
            cmd_terminal_local_hostnames,
            cmd_rate_limit_resumes_list,
            cmd_rate_limit_resume_cancel,
            cmd_rate_limit_resume_now,
            cmd_terminal_sessions,
            cmd_terminal_supervision_replay,
            cmd_terminal_transcript,
            cmd_terminal_attach,
            cmd_terminal_detach,
            cmd_terminal_save_snapshot,
            cmd_terminal_load_snapshot,
            cmd_terminal_delete_snapshot,
            cmd_terminal_run,
            cmd_terminal_console_context,
            cmd_terminal_policy_preview,
            cmd_manvi_run_action,
            cmd_manvi_cancel_action,
            cmd_take_pending_open,
            cmd_set_recent_menu,
            desktop::cmd_set_menu_state,
            desktop::accessibility::cmd_get_accessibility_display,
            desktop::permissions::cmd_system_permissions_status,
            desktop::permissions::cmd_open_system_settings_pane,
            desktop::popover::cmd_get_status_state,
            desktop::popover::cmd_status_action,
            desktop::popover::cmd_resize_status,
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
            cmd_ledger_status,
            cmd_task_view,
            cmd_task_scopes,
            cmd_bind_worktree_task,
            cmd_unbind_worktree_task,
            cmd_worktree_task,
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
            cmd_fleet_snapshot,
            cmd_fleet_record_metrics,
            cmd_markdown_render,
            cmd_read_markdown_media,
            cmd_docs_refresh,
            cmd_docs_status,
            cmd_docs_search,
            cmd_docs_broken_links,
            cmd_docs_backlinks,
            cmd_docs_graph,
            cmd_docs_rename,
            cmd_move_path,
            cmd_delete_path,
            cmd_mcp_info,
            cmd_agent_connect_plan,
            cmd_agent_connect_apply,
            cmd_agent_connect_resolve_conflict,
            cmd_external_tools_status,
            cmd_external_tool_install,
            cmd_external_tool_install_cancel,
            cmd_external_tool_uninstall,
            cmd_external_tool_set_disabled,
            cmd_tool_config_get,
            cmd_tool_config_save,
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
            cmd_host_load_status,
            cmd_host_relief_status,
            cmd_host_relief_request_resume,
            cmd_host_relief_request_terminate,
            cmd_host_relief_request_pause,
            cmd_host_load_leases,
            cmd_host_load_cancel_launch,
            cmd_host_load_idle,
            cmd_host_load_park,
            cmd_host_load_terminate_orphan,
            cmd_host_load_admit_anyway,
            cmd_host_load_cancel_queued_launch,
            cmd_host_load_settings,
            cmd_host_load_settings_save,
            cmd_attempt_review,
            cmd_attempt_review_record,
            cmd_review_gate_save,
            cmd_turn_checkpoint_policy,
            cmd_turn_checkpoint_policy_save,
            cmd_features,
            cmd_features_save,
            cmd_verify_status_enabled,
            cmd_verify_status_save,
            cmd_verify_status_post,
            cmd_tool_ladder,
            cmd_tool_preflight,
            cmd_tool_verify,
            cmd_onboarding_clone_source,
            cmd_tool_capability_refresh,
            cmd_check_app_update,
            cmd_get_offline_mode,
            cmd_set_offline_mode,
            cmd_fetch_remote_image,
            cmd_mods_list,
            cmd_mods_install,
            cmd_mods_set_enabled,
            cmd_mods_uninstall,
            cmd_mods_approve_consent,
            cmd_mods_safe_mode,
            cmd_config_export,
            cmd_config_import,
            supervisor::cmd_degraded_subsystems,
            daemon_lock::cmd_daemon_status,
            desktop::wayloded::cmd_wayloded_supervise,
            desktop::wayloded::cmd_wayloded_status,
            // Multi-forge account & keychain management
            cmd_forge_accounts_list,
            cmd_forge_account_save,
            cmd_forge_account_test,
            cmd_forge_account_revoke,
            cmd_forge_account_remove,
            cmd_tracker_import_linear,
            cmd_tracker_import_jira,
            cmd_tracker_save_token,
            cmd_runner_status,
            cmd_runner_list,
            cmd_runner_discover_hosts,
            cmd_runner_preflight_alias,
            cmd_runner_add,
            cmd_runner_probe,
            cmd_runner_remove,
            cmd_runner_approval_list,
            cmd_runner_approval_grant,
            cmd_runner_approval_revoke,
            cmd_runner_approval_set_mac_signin,
            cmd_runner_mac_signin_token_save,
            cmd_runner_mac_signin_token_remove,
            cmd_runner_check_target,
            cmd_runner_start,
            cmd_runner_reconnect,
            cmd_runner_sessions,
            cmd_runner_machine_statuses,
            cmd_runner_stop,
            cmd_runner_bring_back,
            cmd_runner_sync_incremental,
            cmd_runner_review_files_page,
            cmd_runner_bootstrap_helper,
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
            tool_config::cmd_imported_mcp_servers_list,
            tool_config::cmd_imported_mcp_servers_save,
            engine::best_of_n::cmd_best_of_n_list,
            engine::best_of_n::cmd_best_of_n_start,
            engine::best_of_n::cmd_best_of_n_record_run,
            engine::best_of_n::cmd_best_of_n_promote,
            campaigns::commands::cmd_campaign_list,
            campaigns::commands::cmd_campaign_create,
            campaigns::commands::cmd_campaign_export_replay,
            ledger::transcript_fts::cmd_transcript_fts_search,
            mcp::inspector::cmd_mcp_inspector_recent,
            mcp::inspector::cmd_mcp_inspector_stats,
            workspace::importers::cmd_workspace_import_preview,
            workspace::importers::cmd_workspace_import_apply,
            desktop::diagnostics::cmd_export_diagnostics_bundle,
            cmd_isolation_probe_backends,
            cmd_isolation_audit_devcontainer,
            cmd_isolation_get_policy,
            cmd_isolation_set_policy,
            cmd_isolation_enforce_floor,
            cmd_isolation_reconcile_lanes,
            cmd_isolation_egress_log,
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
            remote::commands::cmd_remote_status,
            remote::commands::cmd_remote_config_save,
            remote::commands::cmd_remote_provision_trust_anchors,
            remote::commands::cmd_remote_relay_start,
            remote::commands::cmd_remote_relay_stop,
            remote::commands::cmd_remote_pairing_qr_generate,
            remote::commands::cmd_remote_pair_device,
            remote::commands::cmd_remote_revoke_device,
            remote::commands::cmd_remote_pty_consent_grant,
            remote::commands::cmd_remote_pty_consent_revoke,
        ])
        .build(context())
        .expect("error while building Waylode")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                use tauri::Manager;
                #[cfg(unix)]
                alerts::approval_broker::stop_default_broker();
                teardown::run(&app.state::<terminal::TerminalSessions>());
                // No Mavi agent outlives the app that shows it.
                mavi::stop_all(&app.state::<mavi::MaviState>());
            }
            desktop::handle_run_event(app, &event);
        });
}

#[cfg(all(test, feature = "gui"))]
mod pulse_gate_tests {
    use super::*;

    fn sample_pulse(
        admit: bool,
        notice: bool,
        pressure: sysload::PressureInput,
    ) -> sysload::HostLoadPulse {
        sysload::HostLoadPulse {
            state: sysload::SensorState::Fresh,
            pressure,
            level: Some(sysload::Level::Normal),
            age_ms: Some(100),
            enabled: true,
            compressor_thrash: false,
            role: sysload::Role::Writer,
            governor: sysload::GovernorPulse {
                admit,
                shed_background: !admit,
                shed_reactive: false,
                binding: (!admit).then_some(sysload::Binding::MemoryPressure),
                refusing_for_s: (!admit).then_some(60),
                notice,
                overridden: false,
                largest_foreign: None,
            },
            snapshot_seq: Some(1),
            power: None,
            thermal: None,
            load_per_core: Some(0.5),
            cpu_pct: Some(10.0),
            gpu_pct: None,
            mem_used_bytes: None,
            mem_total_bytes: None,
            swap_used_bytes: None,
            thermal_temp_c: None,
            disk_free_bytes: None,
            disk_total_bytes: None,
            disk_write_rate: None,
            disk_fill_rate: None,
            launch_queue: Vec::new(),
        }
    }

    #[test]
    fn should_emit_host_load_pulse_gates_calm_hidden_ticks_but_allows_notice_and_verdict_changes() {
        let mut last = None;
        let calm = sample_pulse(true, false, sysload::PressureInput::Normal);

        // Visible: always emits even when identical.
        assert!(should_emit_host_load_pulse(false, &mut last, &calm));
        assert!(should_emit_host_load_pulse(false, &mut last, &calm));

        // Hidden/hibernated with unchanged calm verdict: suppressed.
        assert!(!should_emit_host_load_pulse(true, &mut last, &calm));

        // Hidden/hibernated with verdict change: emitted once, then suppressed while unchanged.
        let refusing = sample_pulse(false, false, sysload::PressureInput::Critical);
        assert!(should_emit_host_load_pulse(true, &mut last, &refusing));
        assert!(!should_emit_host_load_pulse(true, &mut last, &refusing));

        // Hidden/hibernated with refusal notice: always emitted.
        let notice = sample_pulse(false, true, sysload::PressureInput::Critical);
        assert!(should_emit_host_load_pulse(true, &mut last, &notice));
        assert!(should_emit_host_load_pulse(true, &mut last, &notice));
    }
}
