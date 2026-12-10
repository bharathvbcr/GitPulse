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
mod agent_connect;
pub mod agent_env;
mod agent_mailbox;
pub mod ai;
pub mod alerts;
pub mod analyzer;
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
pub mod docs;
pub mod engine;
pub mod env_compat;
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
mod pools;
// Linux only: the group-of-one rule it exercises is applied there only, and it
// reads /etc/passwd and /etc/group. Its oracle's own tests run on every unix.
#[cfg(all(test, unix))]
mod private_group_live_tests;
pub mod procguard;
pub mod remote;
pub mod repository_trust;
pub(crate) mod rt;
pub mod runner;
pub(crate) mod secitem;
pub mod secrets;
pub mod singleflight;
pub mod stack;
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
    options.on_tick = Some(Box::new(move |pulse| {
        harness::steward::notify_pulse(&pulse);
        if let Err(error) = emitter.emit("host-load-pulse", pulse) {
            log::debug!(target: "host_load", "pulse not delivered: {error}");
        }
    }));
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
    #[cfg(target_os = "macos")]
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
        .manage(mods::ModsState::load_default())
        .setup(|app| {
            use tauri::Manager as _;
            let mut orchestrator = desktop::startup::StartupOrchestrator::new();

            // On Windows/Linux, `tauri_plugin_single_instance` establishes
            // single-instance ownership before `setup` runs. Migrate legacy
            // profile data here (gated on the shipped bundle identifier) before
            // WebView migration or any store writes into `Waylode/`.
            #[cfg(not(target_os = "macos"))]
            {
                let identifier = app.config().identifier.clone();
                orchestrator.add_pre_window_fallible("profile-migration", move || {
                    if let Err(reason) = tool_config::migrate_profile_dir(
                        Some(&identifier),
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
                    Ok(())
                });
            }

            // Migrate WebView origin data before `"main"` is created on all 3 OSes.
            // On macOS `launch::establish` already ran this for bundled launches;
            // running here too covers Windows and Linux after single-instance
            // ownership has been established.
            {
                let identifier = app.config().identifier.clone();
                orchestrator.add_pre_window("identity-migration-pre-webview", move || {
                    desktop::identity_migration::run_pre_webview(&identifier);
                });
            }

            // Registered after profile migration so `SessionLedger::for_app()`
            // opens the migrated `terminal-sessions.v1.jsonl` rather than
            // caching an empty ledger from before migration.
            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("terminal-sessions-state", move || {
                    handle.manage(crate::terminal::TerminalSessions::from_settings());
                });
            }

            // This launch owns the app now: read how the last one ended, then
            // mark this one as running (cleared by `teardown::run`).
            orchestrator.add_pre_window("crash-session-begin", || {
                logging::crash::begin_session();
            });

            // A signal exit stops what procguard does not own; the normal exit
            // reaches the same teardown from `RunEvent::Exit`.
            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("procguard-shutdown-hook", move || {
                    let terminals = handle.state::<terminal::TerminalSessions>().inner().clone();
                    procguard::set_shutdown_hook(move || teardown::run(&terminals));
                });
            }

            // Installed before anything can mutate, so the first guarded action
            // of the session is announced like every one after it.
            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("ledger-and-workbench-wiring", move || {
                    crate::ledger::set_app_handle(handle.clone());
                    workbench::notifications::install(&handle);
                    // Tasks other processes file (an agent over MCP) reach the board
                    // without waiting for the window to lose and regain focus.
                    workbench::external_changes::install(&handle);
                    // An agent's `done` is held in review until Manvi verifies it;
                    // this starts that verification and settles the card.
                    let wb = handle.state::<workbench::WorkbenchState>().inner().clone();
                    workbench::verification_driver::install(wb.clone());
                    // CI results on an agent's branch reach its task and the
                    // inbox; delivery is the notification coordinator above.
                    workbench::ci_watch::install(wb);
                });
            }

            // Terminal session limit, app binding, adopter hook, and non-host
            // session ledger reconciliation before any window opens a session.
            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("terminal-setup", move || {
                    let terminals = handle.state::<terminal::TerminalSessions>().inner().clone();
                    terminals.apply_stored_limit();
                    let state = handle.state::<workbench::WorkbenchState>().inner().clone();
                    state.attach_terminals(terminals.clone());
                    // Sessions a terminal host kept from an earlier app report
                    // here, and a task run among them is observed again.
                    terminals.bind_app(&handle);
                    #[cfg(unix)]
                    {
                        let (adopter_handle, runs) = (handle.clone(), state.clone());
                        terminals.set_adopter(std::sync::Arc::new(move |run_id: &str| {
                            workbench::terminal_run::adopted_observer(
                                &adopter_handle,
                                &runs,
                                run_id,
                            )
                        }));
                    }
                    log::info!(
                        target: "terminal",
                        "terminal sessions are held {}",
                        match terminals.backend() {
                            "host" => "by the terminal host and survive a quit",
                            _ => "in the app",
                        }
                    );
                    if terminals.backend() != "host" {
                        let lost = terminals.reconcile_session_ledger();
                        if lost > 0 {
                            log::info!(
                                target: "terminal",
                                "marked {lost} previously running terminal session(s) as lost on launch"
                            );
                        }
                        // Always: the ledger opened unreconciled, and a window
                        // that read it before now would otherwise keep saying so.
                        terminals.session_ledger().emit_view(&handle);
                    }
                    if logging::crash::safe_mode() {
                        log::warn!(
                            target: "terminal",
                            "safe mode: the terminal host is not reconnected and earlier task runs are left alone"
                        );
                    }
                });
            }

            // Session notifications and host-load sampler.
            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("alerts-and-host-load", move || {
                    // Session notifications share the notification centre installed
                    // above, so they start after it — but unconditionally, because a
                    // centre that failed to install is a fault the status readout has
                    // to be able to report rather than a reason to have no worker.
                    alerts::start(workbench::notifications::session_host(&handle));
                    // The host-load sampler: here and nowhere else, so only the app
                    // process ever samples (`tests/host_load_sampler_scope.rs` pins
                    // that). A second GitPulse beside this one loses the snapshot's
                    // writer election and reads instead.
                    start_host_load_sampler(&handle);
                });
            }

            // The status item and the banner for a build the relief
            // supervisor paused. Native and read-only: it works when the web
            // view is gone, and the supervisor itself is not started here.
            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("desktop-pressure", move || {
                    if let Some(pressure) = desktop::pressure::start(&handle) {
                        handle.manage(pressure);
                    }
                });
            }

            // Register lightweight Keep Awake state before window creation;
            // backstop refresh and session reconciliation run in PostWindowBackground.
            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("awake-state-register", move || {
                    let awake = desktop::awake::register_state(&handle);
                    handle.manage(awake);
                });
            }

            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("harness-and-watchers", move || {
                    harness::steward::install(
                        &handle,
                        handle.state::<workbench::WorkbenchState>().inner().clone(),
                        handle.state::<watcher::WatcherState>().inner().clone(),
                    );
                    // The tab watches, and watches the app keeps on the worktrees
                    // its insights and collision answers read, may vouch that a
                    // worktree is unchanged so its status is not read again.
                    watcher::scan_watch::install(handle.state::<watcher::WatcherState>().inner());
                });
            }

            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("alerts-bridge-and-mods", move || {
                    alerts::bridge::apply(tool_config::session_alerts().hook_bridge);
                    if !mods::is_safe_mode() {
                        if let Ok(root) = mods::mods_root_dir() {
                            if let Ok(w) = mods::watcher::ModWatcher::start(handle.clone(), &root) {
                                let mods_state = handle.state::<mods::ModsState>();
                                let mut guard = mods_state
                                    .watcher
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                *guard = Some(w);
                            }
                        }
                    }
                });
            }

            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("tool-handles-and-hygiene-scheduler", move || {
                    crate::tool_install::set_app_handle(handle.clone());
                    crate::devmap::set_build_progress_handle(handle);
                    if let Err(error) = storage::hygiene::global::start_scheduler() {
                        log::error!(
                            "Cleaner scheduler failed to start: {error}",
                            error = error.message()
                        );
                    }
                });
            }

            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window_fallible("install-menu", move || {
                    if let Err(e) = desktop::install_menu(&handle) {
                        log::error!(target: "setup", "menu installation failed: {e}");
                        return Err(e.into());
                    }
                    Ok(())
                });
            }

            // Cmd-Q, Dock → Quit and a Quit Apple event reach the exit guard
            // only through this; without it AppKit terminates unasked.
            #[cfg(target_os = "macos")]
            {
                let handle = app.handle().clone();
                orchestrator.add_pre_window("install-terminate-guard", move || {
                    if let Err(error) = desktop::terminate::install(&handle) {
                        log::error!(
                            target: "setup",
                            "quit guard not installed; AppKit quits bypass it: {error}"
                        );
                    }
                });
            }

            orchestrator.run_pre_window()?;

            // Build `"main"` lazily on `--background` when the persisted tray
            // hint confirms the status icon is enabled, so login launches use
            // 0 MB WebView RAM until revealed. When `--background` is absent, or
            // when tray visibility is unknown/disabled, build `"main"` now
            // (hidden on `--background` so `menuStateStore` can project
            // `showStatusIcon`).
            {
                let is_background = std::env::args_os().any(|arg| arg == "--background");
                let tray_hint = desktop::hibernate::read_boot_tray_hint();
                let skip_main_on_bg = is_background && matches!(tray_hint, Some((true, _)));
                if skip_main_on_bg {
                    let (_, hide_dock) = tray_hint.unwrap_or((true, true));
                    if let Err(error) =
                        desktop::apply_background_boot_tray(app.handle(), true, hide_dock)
                    {
                        log::warn!(
                            target: "setup",
                            "lazy background tray setup failed; building main window: {error}"
                        );
                        if let Err(build_err) = desktop::hibernate::build_main_window_with_visibility(
                            app.handle(),
                            false,
                            false,
                        ) {
                            log::error!(target: "setup", "main window creation failed: {build_err}");
                        }
                    }
                } else if let Err(error) = desktop::hibernate::build_main_window_with_visibility(
                    app.handle(),
                    false,
                    !is_background,
                ) {
                    log::error!(target: "setup", "main window creation failed: {error}");
                }
                if is_background && !skip_main_on_bg {
                    workbench::external_changes::note_main_window_on_screen(false);
                    #[cfg(target_os = "macos")]
                    {
                        let _ = app
                            .handle()
                            .set_activation_policy(tauri::ActivationPolicy::Accessory);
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

            // Last before background phases, so a request another launch sent
            // while this one started is answered after the `--background` hide
            // above rather than undone by it, and after the notification worker
            // it may need exists.
            #[cfg(target_os = "macos")]
            desktop::launch::attach(app.handle());

            // PostWindowBackground: tasks that may be awaited via readiness
            // barriers by early user actions or quit handlers.
            orchestrator.add_post_window(
                "repository-trust-migrate",
                "repository trust migration",
                || match repository_trust::persistent_root() {
                    Ok(root) => {
                        if let Err(error) = repository_trust::migrate_store(&root) {
                            log::warn!(
                                target: "trust",
                                "repository trust migration failed: {error}",
                                error = error.message()
                            );
                        }
                    }
                    Err(error) => {
                        log::warn!(
                            target: "trust",
                            "repository trust migration skipped: {error}",
                            error = error.message()
                        );
                    }
                },
            );

            {
                let awake = desktop::awake::global();
                let awake_bg = std::sync::Arc::clone(&awake);
                let awake_barrier = orchestrator.add_post_window(
                    "awake-startup",
                    "keep awake startup",
                    move || {
                        desktop::awake::start_background(&awake_bg);
                    },
                );
                awake.set_startup_barrier(awake_barrier);
            }

            // Safe mode (a crash loop) leaves what an earlier session held
            // alone: the terminal host is not reconnected, so no earlier run
            // is adopted or released, until the person starts normally.
            if !logging::crash::safe_mode() {
                let terminals = app.state::<terminal::TerminalSessions>().inner().clone();
                let state = app.state::<workbench::WorkbenchState>().inner().clone();
                let ledger_app = app.handle().clone();
                orchestrator.add_post_window(
                    "task-run-reconcile",
                    "task run reconcile",
                    move || {
                        // First: what the host holds is adopted and what ended
                        // while no app was there is recorded, so no run whose
                        // agent is still alive in the host is released, and an
                        // agent that finished gets its real exit. A host that
                        // cannot be reached answers every run as held.
                        if let Err(error) = terminals.connect_host() {
                            log::error!(
                                target: "terminal",
                                "the terminal host could not be reached at startup; its runs are left alone: {error}"
                            );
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
                                log::info!(
                                    target: "workbench",
                                    "released {released} task run(s) left behind by an earlier session"
                                );
                            }
                            Err(error) => {
                                log::warn!(
                                    target: "workbench",
                                    "task run reconciliation failed: {}: {}",
                                    error.code,
                                    error.message
                                );
                            }
                        }
                    },
                );
            }

            // IdleMaintenance: non-urgent startup syncs and probes deferred
            // briefly so they never contend with first paint.
            orchestrator.add_idle_maintenance(
                "agy-plugin-sync",
                "antigravity plugin sync",
                || {
                    workbench::agy_plugin::apply_from_settings();
                },
            );

            // The cleaner and launch-at-login agents each record one fixed
            // executable path, rewritten only on a Settings save. Compare them
            // with the running app so a moved, translocated or older copy is
            // not started every minute, and migrate any legacy "GitPulse"
            // login autostart entry on all 3 OSes.
            {
                use tauri_plugin_autostart::ManagerExt as _;
                let handle = app.handle().clone();
                let name = app.package_info().name.clone();
                orchestrator.add_idle_maintenance(
                    "launch-agent-check",
                    "launch agent check",
                    move || {
                        #[cfg(target_os = "macos")]
                        match storage::hygiene::background::refresh_if_stale() {
                            Ok(desktop::launch_agent::Registration::Stale { registered }) => {
                                log::warn!(
                                    target: "setup",
                                    "the cleaner LaunchAgent started {registered:?}; it now starts this app"
                                );
                            }
                            Ok(_) => {}
                            Err(error) => log::warn!(
                                target: "setup",
                                "cleaner LaunchAgent check: {error}",
                                error = error.message()
                            ),
                        }
                        desktop::launch_agent::migrate_and_refresh_autostart(&name, || {
                            handle.autolaunch().enable().map_err(|e| e.to_string())
                        });
                    },
                );
            }

            // Off the setup path: making the links runs the hook beside this
            // executable to ask whether it is a lease wrapper, bounded at two
            // seconds a probe, which startup must not wait for.
            #[cfg(unix)]
            orchestrator.add_idle_maintenance(
                "lease-links",
                "build lease links",
                install_lease_links,
            );

            let readiness = orchestrator.launch_background_phases();
            app.manage(readiness);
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
            mavi::cmd_mavi_send,
            mavi::cmd_mavi_pick_files,
            mavi::cmd_mavi_inspect_attachments,
            mavi::cmd_mavi_answer,
            mavi::cmd_mavi_interrupt,
            mavi::cmd_mavi_set_mode,
            mavi::cmd_mavi_stop,
            mavi::cmd_mavi_list,
            mavi::cmd_mavi_events,
            mavi::cmd_mavi_file_diff,
            mavi::cmd_mavi_ssh_hosts,
            mavi::cmd_mavi_ssh_probe,
            mavi::cmd_mavi_conversation_check,
            mavi::cmd_mavi_summarize,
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
            browser::commands::cmd_browser_discover_local_servers,
            cmd_pick_folder,
            cmd_list_branches,
            cmd_branch_stats,
            cmd_get_status,
            cmd_get_commit_graph,
            cmd_cancel_read,
            cmd_get_file_diff,
            cmd_get_commit_diff,
            cmd_get_commit_file_diff,
            cmd_get_range_diff,
            cmd_get_compare_diff,
            cmd_get_compare_files,
            cmd_get_commit_notes,
            cmd_get_commit_bodies,
            cmd_get_commit_files,
            cmd_get_commit_details,
            cmd_verify_commit_signature,
            cmd_get_head_id,
            cmd_get_file_content,
            cmd_get_file_blob,
            cmd_write_file_content,
            cmd_create_file,
            cmd_syntax_highlight,
            cmd_stage_file,
            cmd_change_index,
            cmd_unstage_file,
            cmd_stage_selective_patch,
            cmd_unstage_selective_patch,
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
            cmd_conflict_snapshot,
            cmd_save_conflict,
            cmd_save_export,
            cmd_preview_conflict,
            cmd_load_conflict_proposal,
            cmd_build_resolved_proposal_tree,
            cmd_detect_language,
            cmd_get_file_blame,
            cmd_list_repo_files,
            cmd_resolve_path_target,
            cmd_list_folder_files,
            cmd_get_folder_file_blob,
            cmd_rebase_interactive,
            cmd_get_stack_hierarchy,
            cmd_list_tags,
            cmd_get_reflog,
            cmd_list_turn_checkpoints,
            cmd_diff_turn_checkpoint,
            cmd_restore_turn_checkpoint,
            cmd_non_standard_ref_inventory,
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
            cmd_github_context,
            cmd_github_runs,
            cmd_github_dependabot_alerts,
            cmd_github_author_avatars,
            cmd_github_code_scanning_alerts,
            cmd_github_create_issue,
            cmd_github_checkout_pr,
            cmd_github_open_pr_worktree,
            cmd_github_pr_view,
            cmd_github_pr_diff,
            cmd_github_pr_action,
            cmd_github_workflows,
            cmd_firebase_status,
            cmd_firebase_backends,
            cmd_firebase_rollouts,
            cmd_firebase_create_rollout,
            cmd_github_trigger_workflow,
            cmd_github_rerun_run,
            cmd_github_cancel_run,
            cmd_ci_local,
            cmd_watch_repo,
            cmd_unwatch_repo,
            cmd_resolve_repo,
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
            cmd_create_capability_grant,
            cmd_revoke_capability_grant,
            cmd_list_capability_grants,
            cmd_spend_summary,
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
            cmd_host_load_idle,
            cmd_host_load_park,
            cmd_host_load_terminate_orphan,
            cmd_host_load_admit_anyway,
            cmd_host_load_settings,
            cmd_host_load_settings_save,
            cmd_attempt_review,
            cmd_attempt_review_record,
            cmd_review_gate_save,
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
            // Wave-2 Primary endpoints activated in Wave-3 (22)
            cmd_forge_discover,
            cmd_forge_load_context,
            cmd_forge_post_note,
            cmd_tracker_import_linear,
            cmd_tracker_import_jira,
            cmd_runner_status,
            cmd_runner_list,
            cmd_runner_add,
            cmd_runner_probe,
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
            engine::best_of_n::cmd_best_of_n_start,
            engine::best_of_n::cmd_best_of_n_promote,
            campaigns::commands::cmd_campaign_list,
            campaigns::commands::cmd_campaign_create,
            campaigns::commands::cmd_campaign_export_replay,
            ledger::transcript_fts::cmd_transcript_fts_search,
            mcp::inspector::cmd_mcp_inspector_recent,
            workspace::importers::cmd_workspace_import_preview,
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
        ])
        .build(context())
        .expect("error while building Waylode")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                use tauri::Manager;
                teardown::run(&app.state::<terminal::TerminalSessions>());
                // No Mavi agent outlives the app that shows it.
                mavi::stop_all(&app.state::<mavi::MaviState>());
            }
            desktop::handle_run_event(app, &event);
        });
}
