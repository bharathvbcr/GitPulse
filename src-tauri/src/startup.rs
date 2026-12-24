// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Desktop startup phase orchestration: separates pre-WebView work from
//! non-window-blocking background tasks spawned after the main window exists.
//!
//! Before this split, `lib.rs` ran `ModsState::load_default()`,
//! `repository_trust::migrate_store`, `workbench::agy_plugin::apply_from_settings()`,
//! and `ModWatcher::start` synchronously before `build_main_window_with_visibility`.
//! Moving those tasks behind `supervisor::spawn_once` after window creation keeps
//! the pre-WebView critical path free of synchronous disk scans while preserving
//! the trust migration once-barrier and mod registry load barrier.

/// Summary of synchronous tasks executed before the main WebView is created.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PreWebViewCounters {
    pub mods_loaded_sync: usize,
    pub trust_migrated_sync: usize,
    pub agy_plugin_applied_sync: usize,
    pub mod_watcher_started_sync: usize,
    pub bridge_handoff_sync: usize,
}

/// Injectable hooks for testing and benchmarking the pre-WebView vs
/// post-WebView startup split without requiring a live Tauri event loop.
pub struct StartupPhases<FMods, FTrustArm, FTrustMigrate, FAgy, FWatcher, FBridge, FWindow> {
    pub load_mods: FMods,
    pub arm_trust_barrier: FTrustArm,
    pub migrate_trust: FTrustMigrate,
    pub apply_agy_plugin: FAgy,
    pub start_mod_watcher: FWatcher,
    pub run_bridge_handoff: FBridge,
    pub build_main_window: FWindow,
}

/// Runs the post-fix startup ordering:
/// 1. Arm the in-memory trust migration barrier (zero disk I/O).
/// 2. Build the main WebView window immediately (0 synchronous non-window disk tasks).
/// 3. Spawn background tasks (`mods-load`, `trust-store-migrate`, `agy-plugin-sync`,
///    `mod-watcher`, and `bridge-handoff`) via `supervisor::spawn_once`.
pub fn run_deferred_startup<FMods, FTrustArm, FTrustMigrate, FAgy, FWatcher, FBridge, FWindow>(
    phases: StartupPhases<FMods, FTrustArm, FTrustMigrate, FAgy, FWatcher, FBridge, FWindow>,
) -> PreWebViewCounters
where
    FMods: FnOnce() + Send + 'static,
    FTrustArm: FnOnce(),
    FTrustMigrate: FnOnce() + Send + 'static,
    FAgy: FnOnce() + Send + 'static,
    FWatcher: FnOnce() + Send + 'static,
    FBridge: FnOnce() + Send + 'static,
    FWindow: FnOnce(),
{
    let StartupPhases {
        load_mods,
        arm_trust_barrier,
        migrate_trust,
        apply_agy_plugin,
        start_mod_watcher,
        run_bridge_handoff,
        build_main_window,
    } = phases;

    // Pre-WebView: arm the in-memory trust barrier (no disk I/O), then build the window.
    arm_trust_barrier();
    let pre_counters = PreWebViewCounters::default();
    build_main_window();

    // Post-WebView: dispatch non-window setup off the critical path via supervisor.
    if let Err(error) = crate::supervisor::spawn_once(
        "trust-store-migrate",
        "repository trust migration",
        migrate_trust,
    ) {
        log::warn!(target: "trust", "repository trust migration did not spawn: {error}");
    }
    if let Err(error) = crate::supervisor::spawn_once("mods-load", "mods load", move || {
        load_mods();
        start_mod_watcher();
    }) {
        log::warn!(target: "setup", "mods background load did not spawn: {error}");
    }
    if let Err(error) = crate::supervisor::spawn_once(
        "agy-plugin-sync",
        "antigravity plugin sync",
        apply_agy_plugin,
    ) {
        log::warn!(target: "setup", "antigravity plugin sync did not spawn: {error}");
    }
    if let Err(error) = crate::supervisor::spawn_once(
        "bridge-handoff",
        "bridge migration handoff",
        run_bridge_handoff,
    ) {
        log::warn!(target: "setup", "bridge migration handoff did not spawn: {error}");
    }

    pre_counters
}

/// Spawns the non-window-blocking desktop startup tasks after
/// `build_main_window_with_visibility` completes.
#[cfg(feature = "gui")]
pub(crate) fn spawn_post_webview_tasks<FSampler>(app: &tauri::AppHandle, start_sampler: FSampler)
where
    FSampler: FnOnce() + Send + 'static,
{
    use tauri::Manager as _;

    // 1. Repository trust filename migration (barrier was armed before window creation).
    if let Err(error) = crate::supervisor::spawn_once(
        "trust-store-migrate",
        "repository trust migration",
        crate::repository_trust::run_async_migration,
    ) {
        log::warn!(
            target: "trust",
            "repository trust migration did not start on background thread; running inline: {error}"
        );
        crate::repository_trust::run_async_migration();
    }

    // 2. Declarative mods registry load + directory watcher.
    let mods_loader = app.state::<crate::mods::ModsState>().loader();
    let watcher_app = app.clone();
    if let Err(error) = crate::supervisor::spawn_once("mods-load", "mods load", move || {
        mods_loader.populate_from_disk();
        if !crate::mods::is_safe_mode() {
            if let Ok(root) = crate::mods::mods_root_dir() {
                if let Ok(w) = crate::mods::watcher::ModWatcher::start(watcher_app.clone(), &root) {
                    let mods_state = watcher_app.state::<crate::mods::ModsState>();
                    let mut guard = mods_state
                        .watcher
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *guard = Some(w);
                }
            }
        }
    }) {
        log::warn!(target: "setup", "mods background load did not start: {error}");
    }

    // 3. Antigravity plugin sync.
    if let Err(error) = crate::supervisor::spawn_once(
        "agy-plugin-sync",
        "antigravity plugin sync",
        crate::workbench::agy_plugin::apply_from_settings,
    ) {
        log::warn!(target: "setup", "antigravity plugin sync did not start: {error}");
    }

    // 4. Bridge migration receipt handoff (~/.config/waylode/migration-state.json).
    // Runs off the setup thread so cold/warm startup never blocks the event loop
    // on codesign, keychain probes, SHA-256 config hashing, or fsync.
    if let Err(error) = crate::supervisor::spawn_once(
        "bridge-handoff",
        "bridge migration handoff",
        || match crate::desktop::bridge_migration::run_bridge_handoff_default() {
            Ok(receipt) => {
                log::info!(
                    target: "setup",
                    "bridge migration receipt ready: signing_mode={} configs={} keychain_services={}",
                    receipt.source_signing_mode,
                    receipt.config_checksums.len(),
                    receipt.keychain_services.len()
                );
            }
            Err(error) => {
                log::warn!(
                    target: "setup",
                    "bridge migration receipt skipped: {error}"
                );
            }
        },
    ) {
        log::warn!(target: "setup", "bridge migration handoff did not start: {error}");
    }

    // 5. Session alerts worker + hook bridge listener.
    // Alerts start before the hook bridge binds its socket so incoming hook
    // notifications always find an initialized hub.
    let alerts_app = app.clone();
    if let Err(error) = crate::supervisor::spawn_once(
        "alerts-bootstrap",
        "alerts and hook bridge startup",
        move || {
            crate::alerts::start(crate::workbench::notifications::session_host(&alerts_app));
            crate::alerts::bridge::apply(crate::tool_config::session_alerts().hook_bridge);
        },
    ) {
        log::warn!(target: "alerts", "alerts bootstrap did not start: {error}");
    }

    // 6. Host-load sampler (single-process writer election owned by the app).
    if let Err(error) = crate::supervisor::spawn_once(
        "host-load-sampler-start",
        "host-load sampler startup",
        start_sampler,
    ) {
        log::warn!(target: "host_load", "host-load sampler startup did not spawn: {error}");
    }

    // 7. Keybindings file watcher (`KeybindingsState` is already managed pre-window).
    let kb_app = app.clone();
    if let Err(error) = crate::supervisor::spawn_once(
        "keybindings-watcher-start",
        "keybindings watcher startup",
        move || {
            let kb_state = kb_app.state::<crate::keybindings::KeybindingsState>();
            if let Err(err) = kb_state.start_watcher(kb_app.clone()) {
                log::warn!(target: "keybindings", "keybindings watcher not started: {err}");
            }
        },
    ) {
        log::warn!(target: "keybindings", "keybindings watcher startup did not spawn: {error}");
    }

    // 8. Storage hygiene cleaner scheduler.
    if let Err(error) = crate::supervisor::spawn_once(
        "cleaner-scheduler-start",
        "cleaner scheduler startup",
        || {
            if let Err(err) = crate::storage::hygiene::global::start_scheduler() {
                log::error!(
                    "Cleaner scheduler failed to start: {err}",
                    err = err.message()
                );
            }
        },
    ) {
        log::warn!(target: "setup", "cleaner scheduler startup did not spawn: {error}");
    }

    // 9. Idle runtime resource reaper (read via `try_state` on exit so
    // post-window registration never panics).
    let reaper_app = app.clone();
    if let Err(error) = crate::supervisor::spawn_once(
        "runtime-resource-reaper-start",
        "runtime resource reaper startup",
        move || match crate::idle_trim::start_runtime_resource_reaper() {
            Ok(reaper) => {
                reaper_app.manage(reaper);
            }
            Err(err) => {
                log::warn!(target: "desktop", "runtime resource reaper did not start: {err}");
            }
        },
    ) {
        log::warn!(target: "desktop", "runtime resource reaper startup did not spawn: {error}");
    }

    // 10. Deferred terminal session ledger maintenance (startup repair & trim).
    // SessionLedger::open applies repair/trim in memory so pre-window setup never
    // blocks on SQLite writes; flush those pending updates once the window is up.
    let flush_app = app.clone();
    if let Err(error) = crate::supervisor::spawn_once(
        "session-ledger-flush",
        "session ledger startup maintenance flush",
        move || {
            flush_app
                .state::<crate::terminal::TerminalSessions>()
                .session_ledger()
                .flush_deferred();
        },
    ) {
        log::warn!(
            target: "setup",
            "session ledger startup maintenance flush did not start: {error}"
        );
    }

    // 11. Git hook folders that are gone, made again where git looks for them.
    crate::hooks::pre_push::settle_hooks_folders_in_background();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    #[test]
    fn pre_webview_setup_skips_sync_disk_tasks_and_runs_them_after_window_creation() {
        let mods_ran = Arc::new(AtomicUsize::new(0));
        let trust_ran = Arc::new(AtomicUsize::new(0));
        let agy_ran = Arc::new(AtomicUsize::new(0));
        let watcher_ran = Arc::new(AtomicUsize::new(0));
        let bridge_ran = Arc::new(AtomicUsize::new(0));
        let window_built = Arc::new(AtomicBool::new(false));
        let done = Arc::new((Mutex::new(0usize), Condvar::new()));

        let mark_done = |done: &Arc<(Mutex<usize>, Condvar)>| {
            let (lock, cvar) = &**done;
            let mut count = lock.lock().unwrap();
            *count += 1;
            cvar.notify_all();
        };

        let m_c = Arc::clone(&mods_ran);
        let t_c = Arc::clone(&trust_ran);
        let a_c = Arc::clone(&agy_ran);
        let w_c = Arc::clone(&watcher_ran);
        let b_c = Arc::clone(&bridge_ran);
        let win_c = Arc::clone(&window_built);
        let d1 = Arc::clone(&done);
        let d2 = Arc::clone(&done);
        let d3 = Arc::clone(&done);
        let d4 = Arc::clone(&done);
        let d5 = Arc::clone(&done);

        let mut observed_at_window_build = PreWebViewCounters::default();
        let pre = run_deferred_startup(StartupPhases {
            load_mods: move || {
                m_c.fetch_add(1, Ordering::SeqCst);
                mark_done(&d1);
            },
            arm_trust_barrier: || {},
            migrate_trust: move || {
                t_c.fetch_add(1, Ordering::SeqCst);
                mark_done(&d2);
            },
            apply_agy_plugin: move || {
                a_c.fetch_add(1, Ordering::SeqCst);
                mark_done(&d3);
            },
            start_mod_watcher: move || {
                w_c.fetch_add(1, Ordering::SeqCst);
                mark_done(&d4);
            },
            run_bridge_handoff: move || {
                b_c.fetch_add(1, Ordering::SeqCst);
                mark_done(&d5);
            },
            build_main_window: || {
                observed_at_window_build = PreWebViewCounters {
                    mods_loaded_sync: mods_ran.load(Ordering::SeqCst),
                    trust_migrated_sync: trust_ran.load(Ordering::SeqCst),
                    agy_plugin_applied_sync: agy_ran.load(Ordering::SeqCst),
                    mod_watcher_started_sync: watcher_ran.load(Ordering::SeqCst),
                    bridge_handoff_sync: bridge_ran.load(Ordering::SeqCst),
                };
                win_c.store(true, Ordering::SeqCst);
            },
        });

        assert!(window_built.load(Ordering::SeqCst));
        assert_eq!(pre, PreWebViewCounters::default());
        assert_eq!(pre.bridge_handoff_sync, 0);
        assert_eq!(observed_at_window_build, PreWebViewCounters::default());
        assert_eq!(observed_at_window_build.bridge_handoff_sync, 0);

        // Wait via Condvar (no sleep) for all 5 background tasks to finish.
        let (lock, cvar) = &*done;
        let mut count = lock.lock().unwrap();
        while *count < 5 {
            count = cvar.wait(count).unwrap();
        }
        assert_eq!(mods_ran.load(Ordering::SeqCst), 1);
        assert_eq!(trust_ran.load(Ordering::SeqCst), 1);
        assert_eq!(agy_ran.load(Ordering::SeqCst), 1);
        assert_eq!(watcher_ran.load(Ordering::SeqCst), 1);
        assert_eq!(bridge_ran.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn trust_reads_wait_on_migration_barrier_until_migration_completes() {
        crate::repository_trust::reset_migration_barrier_for_test();
        crate::repository_trust::begin_async_migration();

        let reader_entered = Arc::new((Mutex::new(false), Condvar::new()));
        let reader_finished = Arc::new(AtomicBool::new(false));

        let entered_clone = Arc::clone(&reader_entered);
        let finished_clone = Arc::clone(&reader_finished);
        let handle = std::thread::spawn(move || {
            {
                let (lock, cvar) = &*entered_clone;
                *lock.lock().unwrap() = true;
                cvar.notify_all();
            }
            // Calls `wait_for_migration()` before resolving the trust root.
            let _ = crate::repository_trust::persistent_root();
            finished_clone.store(true, Ordering::SeqCst);
        });

        // Wait until reader thread is active and blocked on the barrier.
        {
            let (lock, cvar) = &*reader_entered;
            let mut entered = lock.lock().unwrap();
            while !*entered {
                entered = cvar.wait(entered).unwrap();
            }
        }
        std::thread::yield_now();
        assert!(
            !reader_finished.load(Ordering::SeqCst),
            "trust reader bypassed an in-flight migration barrier"
        );

        // Release the barrier and confirm the reader completes cleanly.
        crate::repository_trust::finish_migration_barrier_for_test();
        handle.join().unwrap();
        assert!(reader_finished.load(Ordering::SeqCst));
        crate::repository_trust::reset_migration_barrier_for_test();
    }

    #[cfg(feature = "gui")]
    #[test]
    fn mods_state_empty_populates_before_ensure_loaded_returns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = crate::mods::ModsState::empty_at(dir.path().to_path_buf());
        let loader = state.loader();
        assert!(!loader.is_loaded());

        // Calling ensure_loaded() populates synchronously if background load
        // hasn't started, or waits if it is in flight.
        loader.ensure_loaded();
        assert!(loader.is_loaded());
    }

    #[test]
    fn lib_rs_wires_deferred_startup_after_build_main_window() {
        let lib_rs = include_str!("lib.rs");
        assert!(
            !lib_rs.contains(".manage(mods::ModsState::load_default())"),
            "lib.rs must manage ModsState::empty() instead of synchronous load_default()"
        );
        assert!(
            lib_rs.contains(".manage(mods::ModsState::empty())"),
            "lib.rs must manage ModsState::empty()"
        );
        let build_pos = lib_rs
            .find("build_main_window_with_visibility")
            .expect("build_main_window_with_visibility in lib.rs");
        let spawn_pos = lib_rs
            .find("startup::spawn_post_webview_tasks")
            .expect("startup::spawn_post_webview_tasks in lib.rs");
        assert!(
            spawn_pos > build_pos,
            "post-WebView tasks must be spawned after build_main_window_with_visibility"
        );
        let pre_window = &lib_rs[..build_pos];
        assert!(
            !pre_window.contains("repository_trust::migrate_store"),
            "repository_trust::migrate_store must not run synchronously before window creation"
        );
        assert!(
            !pre_window.contains("agy_plugin::apply_from_settings"),
            "agy_plugin::apply_from_settings must not run synchronously before window creation"
        );
        assert!(
            !pre_window.contains("ModWatcher::start"),
            "ModWatcher::start must not run synchronously before window creation"
        );
        assert!(
            !lib_rs.contains("bridge_migration::run_bridge_handoff_default"),
            "bridge_migration::run_bridge_handoff_default must run in startup::spawn_post_webview_tasks, not synchronously in lib.rs setup"
        );
        // Non-window-critical background services must not run synchronously
        // before build_main_window_with_visibility.
        assert!(
            !pre_window.contains("alerts::start("),
            "alerts::start must be deferred into startup::spawn_post_webview_tasks"
        );
        assert!(
            !pre_window.contains("start_host_load_sampler(app.handle())"),
            "start_host_load_sampler must be deferred into startup::spawn_post_webview_tasks"
        );
        assert!(
            !pre_window.contains("alerts::bridge::apply("),
            "alerts::bridge::apply must be deferred into startup::spawn_post_webview_tasks"
        );
        assert!(
            !pre_window.contains(".start_watcher("),
            "kb_state.start_watcher must be deferred into startup::spawn_post_webview_tasks"
        );
        assert!(
            !pre_window.contains("storage::hygiene::global::start_scheduler"),
            "storage::hygiene::global::start_scheduler must be deferred into startup::spawn_post_webview_tasks"
        );
        assert!(
            !pre_window.contains("idle_trim::start_runtime_resource_reaper"),
            "idle_trim::start_runtime_resource_reaper must be deferred into startup::spawn_post_webview_tasks"
        );
        // Window-critical managed state and guards must remain initialized before
        // build_main_window_with_visibility.
        assert!(
            pre_window.contains("KeybindingsState::load_default()"),
            "KeybindingsState must remain managed before window creation"
        );
        assert!(
            pre_window.contains("TerminalSessions::from_settings()"),
            "TerminalSessions must remain managed before window creation"
        );
        assert!(
            pre_window.contains("desktop::install_menu("),
            "desktop::install_menu must run before window creation"
        );
        assert!(
            pre_window.contains("repository_trust::begin_async_migration()"),
            "trust migration barrier must be armed before window creation"
        );
        // Deferred background services must be spawned inside spawn_post_webview_tasks.
        let startup_rs = include_str!("startup.rs");
        let spawn_fn = startup_rs
            .split("pub(crate) fn spawn_post_webview_tasks")
            .nth(1)
            .and_then(|s| s.split("#[cfg(test)]").next())
            .expect("spawn_post_webview_tasks body in startup.rs");
        assert!(spawn_fn.contains("crate::alerts::start("));
        assert!(spawn_fn.contains("crate::alerts::bridge::apply("));
        assert!(spawn_fn.contains("start_sampler"));
        assert!(spawn_fn.contains("kb_state.start_watcher("));
        assert!(spawn_fn.contains("crate::storage::hygiene::global::start_scheduler()"));
        assert!(spawn_fn.contains("crate::idle_trim::start_runtime_resource_reaper()"));
    }

    #[test]
    fn managed_state_accessors_tolerate_post_window_deferred_reaper() {
        let lib_rs = include_str!("lib.rs");
        // Exit handler must read RuntimeResourceReaper via try_state so an
        // early exit before the post-window reaper thread finishes never panics.
        assert!(
            lib_rs.contains("app.try_state::<idle_trim::RuntimeResourceReaper>()"),
            "RuntimeResourceReaper must be read via try_state"
        );
        assert!(
            !lib_rs.contains("app.state::<idle_trim::RuntimeResourceReaper>()"),
            "RuntimeResourceReaper must not be read via panicking app.state()"
        );
    }
}
