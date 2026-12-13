//! Desktop supervisor for the bundled `wayloded` attribution daemon.
//!
//! Waylode Desktop supervises at most one child `wayloded` process for the
//! active trusted repository so background transcript and reflog catch-up
//! continues even when the desktop window is hidden.
//!
//! # Single-owner coexistence
//!
//! Before spawning, the supervisor probes [`crate::daemon_lock`] (`wayloded.lock`
//! and legacy `gitpulsed.lock`). When an operator-started or launchd `wayloded`
//! already holds the lock, the supervisor reuses it (`mode: "external"`) and
//! never spawns a competing process or signals the external daemon.
//!
//! # Crash and exit safety
//!
//! Managed children are spawned through [`crate::procguard::spawn_background`]
//! with [`crate::procguard::Ownership::Owned`] (Unix process-group containment
//! and `reap_all`; Windows kill-on-close Job Object) and `WAYLODE_EXIT_ON_STDIN_EOF=1`
//! with a held `stdin` pipe so even a desktop `SIGKILL` causes the managed
//! `wayloded` child to exit cleanly without leaving orphans. Clean app exit
//! calls [`shutdown`] to reap only desktop-owned children.
//!
//! # UI refresh notifications
//!
//! Managed children emit one NDJSON `CycleReport` per cycle on stdout; whenever
//! `recorded > 0` or `pruned > 0`, the supervisor notifies the desktop app via
//! [`crate::ledger::notify_external_append`]. A lightweight metadata poller on
//! `.devcouncil/ledger.sqlite` (and `-wal`) also detects writes from external
//! `wayloded` instances without contending on SQLite locks.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::daemon_lock;
use crate::engine::git_cli::validate_repo;
use crate::ipc_error::{CommandError, IpcError};
use crate::ledger;
use crate::procguard::{self, Ownership, Registration};

/// Binary name for the bundled attribution daemon.
pub const BINARY: &str = if cfg!(windows) {
    "wayloded.exe"
} else {
    "wayloded"
};

/// Environment variable overriding the bundled `wayloded` binary path.
pub const BINARY_ENV: &str = "WAYLODE_DAEMON_BIN";

/// Environment variable overriding the supervised catch-up interval (seconds).
pub const INTERVAL_ENV: &str = "WAYLODE_DAEMON_INTERVAL_SECS";

/// Default interval between supervised `wayloded` cycles (seconds).
/// Above `wayloded`'s 15s floor and responsive enough for live sessions.
pub const DEFAULT_INTERVAL_SECS: u64 = 60;

const MIN_INTERVAL_SECS: u64 = 15;
const MAX_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// Maximum time clean shutdown or repo-switch waits for a managed child to exit.
const STOP_GRACE: Duration = Duration::from_millis(1200);

/// Interval between lightweight `.devcouncil/ledger.sqlite` metadata checks.
const DEFAULT_WATCH_INTERVAL: Duration = Duration::from_secs(3);

/// Supervision status surfaced to `PolicyActivity.svelte` and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaylodedStatus {
    /// One of `"managed"`, `"external"`, `"stopped"`, `"unavailable"`, `"error"`.
    pub mode: String,
    pub running: bool,
    pub managed: bool,
    pub pid: Option<u32>,
    pub version: Option<String>,
    pub app_version: &'static str,
    pub mismatch: bool,
    pub repos: Vec<String>,
    pub last_cycle: u64,
    pub last_recorded: i64,
    pub error: Option<String>,
}

/// Subset of `wayloded`'s stdout NDJSON `CycleReport`.
#[derive(Debug, Deserialize)]
struct CycleLine {
    repo: String,
    #[serde(default)]
    cycle: u64,
    #[serde(default)]
    recorded: i64,
    #[serde(default)]
    pruned: i64,
    #[serde(default)]
    error: String,
}

type AppendNotifier = Arc<dyn Fn(&str, i64) + Send + Sync>;
type BinaryResolver = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;

/// Injectable configuration for [`WaylodedSupervisor`] (production + tests).
#[derive(Clone)]
pub struct SupervisorConfig {
    pub lock_dir: Option<PathBuf>,
    pub legacy_lock_dir: Option<PathBuf>,
    pub interval_secs: u64,
    pub watch_interval: Duration,
    pub resolve_binary: BinaryResolver,
    pub notify_append: AppendNotifier,
}

impl SupervisorConfig {
    pub fn production() -> Self {
        Self {
            lock_dir: daemon_lock::default_dir(),
            legacy_lock_dir: daemon_lock::legacy_default_dir(),
            interval_secs: configured_interval_secs(),
            watch_interval: DEFAULT_WATCH_INTERVAL,
            resolve_binary: Arc::new(resolve_bundled_binary),
            notify_append: Arc::new(ledger::notify_external_append),
        }
    }
}

fn configured_interval_secs() -> u64 {
    std::env::var(INTERVAL_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(|secs| secs.clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS))
        .unwrap_or(DEFAULT_INTERVAL_SECS)
}

/// Locates the bundled `wayloded` executable: `WAYLODE_DAEMON_BIN` override
/// first, then beside the running desktop executable (`Contents/MacOS`,
/// `/usr/bin`, or `target/<profile>`).
pub fn resolve_bundled_binary() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os(BINARY_ENV).filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(override_path);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let sibling = dir.join(BINARY);
    sibling.is_file().then_some(sibling)
}

struct ManagedChild {
    pid: u32,
    repos: Vec<String>,
    child: Child,
    stdin: Option<ChildStdin>,
    registration: Registration,
    generation: u64,
}

impl ManagedChild {
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn stop(mut self) {
        // Closing stdin first wakes `wayloded`'s stdin-watch thread immediately
        // even while the main loop is sleeping between cycles.
        drop(self.stdin.take());
        let _ = self.registration.stop_and_reap(&mut self.child, STOP_GRACE);
    }
}

#[derive(Default)]
struct SupervisorState {
    managed: Option<ManagedChild>,
    active_repos: Vec<String>,
    generation: u64,
    last_cycle: u64,
    last_recorded: i64,
    last_error: Option<String>,
    binary_missing: bool,
}

/// Process-wide desktop supervisor for `wayloded`.
pub struct WaylodedSupervisor {
    config: SupervisorConfig,
    state: Arc<Mutex<SupervisorState>>,
    watcher_started: AtomicBool,
    shutdown_flag: Arc<AtomicBool>,
}

impl WaylodedSupervisor {
    pub fn new(config: SupervisorConfig) -> Self {
        Self {
            config,
            state: Arc::new(Mutex::new(SupervisorState::default())),
            watcher_started: AtomicBool::new(false),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, SupervisorState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Updates the supervised repository target.
    ///
    /// - `Some(repo)`: ensures a single `wayloded` runs for `repo` (reusing an
    ///   external daemon if one already holds `wayloded.lock`, or spawning a
    ///   managed child if the lock is free).
    /// - `None`: stops any desktop-owned managed child while leaving externally
    ///   started daemons untouched.
    pub fn supervise_repo(&self, repo: Option<String>) -> WaylodedStatus {
        let desired_repos: Vec<String> = repo.into_iter().collect();

        if desired_repos.is_empty() {
            let old = {
                let mut state = self.lock_state();
                state.active_repos.clear();
                state.last_error = None;
                state.binary_missing = false;
                state.managed.take()
            };
            if let Some(child) = old {
                child.stop();
            }
            return self.status();
        }

        // Start the lightweight ledger.sqlite metadata watcher once so external
        // `wayloded` writes also trigger `ledger-appended` -> `syncLedger`.
        self.ensure_ledger_watcher();

        // Fast path: our own managed child is already alive and watching the
        // exact desired repository list.
        let old_managed = {
            let mut state = self.lock_state();
            state.active_repos = desired_repos.clone();
            state.binary_missing = false;
            if let Some(managed) = state.managed.as_mut() {
                if managed.is_alive() && managed.repos == desired_repos {
                    return self.status_under_lock(&mut state);
                }
                // Either exited or target repo changed: take it out to stop
                // outside the lock before re-probing `wayloded.lock`.
                state.managed.take()
            } else {
                None
            }
        };

        if let Some(child) = old_managed {
            child.stop();
        }

        // Probe the single-owner daemon lock. If an external daemon holds it
        // (including an orphaned legacy `gitpulsed`), never spawn a second one.
        let Some(lock_dir) = self.config.lock_dir.as_deref() else {
            let mut state = self.lock_state();
            state.last_error = Some("Application config directory unavailable".into());
            return self.status_under_lock(&mut state);
        };

        let lock_status = daemon_lock::status_with_legacy(
            lock_dir,
            self.config.legacy_lock_dir.as_deref(),
            env!("CARGO_PKG_VERSION"),
        );
        if lock_status.running || lock_status.error.is_some() {
            let mut state = self.lock_state();
            state.last_error = lock_status.error.clone();
            return self.status_under_lock(&mut state);
        }

        // Lock is free: locate the bundled `wayloded` binary and spawn it.
        let Some(binary) = (self.config.resolve_binary)() else {
            let mut state = self.lock_state();
            state.binary_missing = true;
            state.last_error = Some("Bundled wayloded binary not found beside application".into());
            return self.status_under_lock(&mut state);
        };

        match self.spawn_managed(&binary, &desired_repos) {
            Ok((managed, stdout_reader)) => {
                let generation = managed.generation;
                {
                    let mut state = self.lock_state();
                    // Guard against a concurrent `supervise_repo(None)` or repo
                    // switch while we were spawning.
                    if self.shutdown_flag.load(Ordering::Acquire)
                        || state.active_repos != desired_repos
                    {
                        drop(state);
                        managed.stop();
                        return self.status();
                    }
                    state.managed = Some(managed);
                    state.last_error = None;
                    state.binary_missing = false;
                }
                self.spawn_stdout_reader(stdout_reader, generation);
            }
            Err(err) => {
                log::warn!(target: "wayloded", "could not spawn managed wayloded: {err}");
                let mut state = self.lock_state();
                state.last_error = Some(err);
            }
        }

        self.status()
    }

    /// Returns the current supervision status without spawning or stopping.
    pub fn status(&self) -> WaylodedStatus {
        let mut state = self.lock_state();
        self.status_under_lock(&mut state)
    }

    fn status_under_lock(&self, state: &mut SupervisorState) -> WaylodedStatus {
        let app_version = env!("CARGO_PKG_VERSION");

        // Reap a managed child that exited on its own so status stays honest.
        if let Some(managed) = state.managed.as_mut() {
            if !managed.is_alive() {
                if let Some(exited) = state.managed.take() {
                    drop(exited.stdin);
                }
            }
        }

        if let Some(managed) = state.managed.as_ref() {
            return WaylodedStatus {
                mode: "managed".into(),
                running: true,
                managed: true,
                pid: Some(managed.pid),
                version: Some(app_version.to_string()),
                app_version,
                mismatch: false,
                repos: managed.repos.clone(),
                last_cycle: state.last_cycle,
                last_recorded: state.last_recorded,
                error: state.last_error.clone(),
            };
        }

        if let Some(lock_dir) = self.config.lock_dir.as_deref() {
            let probe = daemon_lock::status_with_legacy(
                lock_dir,
                self.config.legacy_lock_dir.as_deref(),
                app_version,
            );
            if probe.running {
                return WaylodedStatus {
                    mode: "external".into(),
                    running: true,
                    managed: false,
                    pid: probe.pid,
                    version: probe.version,
                    app_version,
                    mismatch: probe.mismatch,
                    repos: state.active_repos.clone(),
                    last_cycle: state.last_cycle,
                    last_recorded: state.last_recorded,
                    error: probe.error,
                };
            }
            if let Some(err) = probe.error {
                return WaylodedStatus {
                    mode: "error".into(),
                    running: false,
                    managed: false,
                    pid: None,
                    version: None,
                    app_version,
                    mismatch: false,
                    repos: state.active_repos.clone(),
                    last_cycle: state.last_cycle,
                    last_recorded: state.last_recorded,
                    error: Some(err),
                };
            }
        } else {
            return WaylodedStatus {
                mode: "error".into(),
                running: false,
                managed: false,
                pid: None,
                version: None,
                app_version,
                mismatch: false,
                repos: state.active_repos.clone(),
                last_cycle: state.last_cycle,
                last_recorded: state.last_recorded,
                error: Some("Application config directory unavailable".into()),
            };
        }

        let mode = if state.binary_missing {
            "unavailable"
        } else if state.last_error.is_some() {
            "error"
        } else {
            "stopped"
        };

        WaylodedStatus {
            mode: mode.into(),
            running: false,
            managed: false,
            pid: None,
            version: None,
            app_version,
            mismatch: false,
            repos: state.active_repos.clone(),
            last_cycle: state.last_cycle,
            last_recorded: state.last_recorded,
            error: state.last_error.clone(),
        }
    }

    fn spawn_managed(
        &self,
        binary: &Path,
        repos: &[String],
    ) -> Result<(ManagedChild, std::process::ChildStdout), String> {
        let mut cmd = Command::new(binary);
        cmd.arg("--interval")
            .arg(self.config.interval_secs.to_string());
        for repo in repos {
            cmd.arg(repo);
        }
        cmd.env("WAYLODE_EXIT_ON_STDIN_EOF", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let (mut child, registration) =
            procguard::spawn_background(&mut cmd, "wayloded", Ownership::Owned)
                .map_err(|e| format!("failed to spawn {}: {e}", binary.display()))?;

        let pid = child.id();
        let stdin = child.stdin.take();
        let Some(stdout) = child.stdout.take() else {
            drop(stdin);
            let _ = registration.stop_and_reap(&mut child, STOP_GRACE);
            return Err("managed wayloded stdout pipe unavailable".into());
        };

        let generation = {
            let mut state = self.lock_state();
            state.generation = state.generation.wrapping_add(1);
            state.generation
        };

        log::info!(
            target: "wayloded",
            "started supervised wayloded (pid {pid}, interval {}s, {} repo(s))",
            self.config.interval_secs,
            repos.len()
        );

        Ok((
            ManagedChild {
                pid,
                repos: repos.to_vec(),
                child,
                stdin,
                registration,
                generation,
            },
            stdout,
        ))
    }

    fn spawn_stdout_reader(&self, stdout: std::process::ChildStdout, generation: u64) {
        let state = Arc::clone(&self.state);
        let notify = Arc::clone(&self.config.notify_append);
        let _ = std::thread::Builder::new()
            .name("wayloded-stdout".into())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    let Ok(text) = line else {
                        break;
                    };
                    if text.trim().is_empty() {
                        continue;
                    }
                    let Ok(report) = serde_json::from_str::<CycleLine>(&text) else {
                        continue;
                    };
                    {
                        let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
                        if guard
                            .managed
                            .as_ref()
                            .is_none_or(|m| m.generation != generation)
                        {
                            break;
                        }
                        guard.last_cycle = report.cycle;
                        guard.last_recorded = report.recorded;
                        guard.last_error = (!report.error.is_empty()).then_some(report.error);
                    }
                    if report.recorded > 0 || report.pruned > 0 {
                        let cursor = ledger::latest_cursor(&report.repo).unwrap_or(0);
                        (notify)(&report.repo, cursor);
                    }
                }
            });
    }

    fn ensure_ledger_watcher(&self) {
        if self
            .watcher_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let state = Arc::clone(&self.state);
        let shutdown_flag = Arc::clone(&self.shutdown_flag);
        let notify = Arc::clone(&self.config.notify_append);
        let poll = self.config.watch_interval;
        let _ = std::thread::Builder::new()
            .name("wayloded-ledger-watch".into())
            .spawn(move || {
                let mut tracked_repo: Option<String> = None;
                let mut last_fp: Option<LedgerFingerprint> = None;
                let mut last_cursor: i64 = 0;

                while !shutdown_flag.load(Ordering::Acquire) {
                    let active = {
                        let guard = state.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.active_repos.first().cloned()
                    };
                    if active != tracked_repo {
                        tracked_repo = active.clone();
                        last_fp = tracked_repo.as_deref().map(ledger_fingerprint);
                        last_cursor = tracked_repo
                            .as_deref()
                            .and_then(|repo| ledger::latest_cursor(repo).ok())
                            .unwrap_or(0);
                    } else if let Some(repo) = tracked_repo.as_deref() {
                        let fp = ledger_fingerprint(repo);
                        if Some(fp) != last_fp {
                            last_fp = Some(fp);
                            if let Ok(cursor) = ledger::latest_cursor(repo) {
                                if cursor > last_cursor {
                                    last_cursor = cursor;
                                    (notify)(repo, cursor);
                                }
                            }
                        }
                    }
                    std::thread::sleep(poll);
                }
            });
    }

    /// Terminates any desktop-owned managed `wayloded` child cleanly while
    /// leaving externally started daemons untouched. Idempotent.
    pub fn shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Release);
        let managed = {
            let mut state = self.lock_state();
            state.active_repos.clear();
            state.managed.take()
        };
        if let Some(child) = managed {
            log::info!(
                target: "wayloded",
                "stopping supervised wayloded (pid {})",
                child.pid
            );
            child.stop();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LedgerFingerprint {
    db_mtime: Option<SystemTime>,
    db_len: u64,
    wal_mtime: Option<SystemTime>,
    wal_len: u64,
}

fn file_stamp(path: &Path) -> (Option<SystemTime>, u64) {
    match std::fs::metadata(path) {
        Ok(meta) => (meta.modified().ok(), meta.len()),
        Err(_) => (None, 0),
    }
}

fn ledger_fingerprint(repo_path: &str) -> LedgerFingerprint {
    let db = ledger::ledger_path(repo_path);
    let mut wal_os = db.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal = PathBuf::from(wal_os);
    let (db_mtime, db_len) = file_stamp(&db);
    let (wal_mtime, wal_len) = file_stamp(&wal);
    LedgerFingerprint {
        db_mtime,
        db_len,
        wal_mtime,
        wal_len,
    }
}

static SUPERVISOR: OnceLock<WaylodedSupervisor> = OnceLock::new();

fn supervisor() -> &'static WaylodedSupervisor {
    SUPERVISOR.get_or_init(|| WaylodedSupervisor::new(SupervisorConfig::production()))
}

/// Stops any desktop-owned `wayloded` child on clean app exit.
pub fn shutdown() {
    if let Some(sup) = SUPERVISOR.get() {
        sup.shutdown();
    }
}

/// Updates the desktop `wayloded` supervisor for the active trusted repository.
///
/// Passing `None` (or closing the active repository) stops any desktop-owned
/// child while leaving externally started daemons untouched. Passing an
/// untrusted repository is refused without spawning a daemon.
#[tauri::command(async)]
pub async fn cmd_wayloded_supervise(repo_path: Option<String>) -> Result<WaylodedStatus, IpcError> {
    crate::commands::off_thread(move || match repo_path {
        None => Ok(supervisor().supervise_repo(None)),
        Some(raw) if raw.trim().is_empty() => Ok(supervisor().supervise_repo(None)),
        Some(raw) => {
            let canonical = validate_repo(&raw)?;
            crate::repository_trust::require(&canonical)
                .map_err(|err| CommandError::plain(err.message().to_string()))?;
            let path_str = canonical.to_string_lossy().into_owned();
            Ok(supervisor().supervise_repo(Some(path_str)))
        }
    })
    .await
}

/// Returns the current `wayloded` supervision status (managed, external,
/// stopped, unavailable, or error). Off the GUI thread because it probes
/// `wayloded.lock` on disk.
#[tauri::command(async)]
pub fn cmd_wayloded_status() -> WaylodedStatus {
    supervisor().status()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn test_config(
        lock_dir: PathBuf,
        binary: Option<PathBuf>,
        notifier: AppendNotifier,
    ) -> SupervisorConfig {
        SupervisorConfig {
            lock_dir: Some(lock_dir),
            legacy_lock_dir: None,
            interval_secs: MIN_INTERVAL_SECS,
            watch_interval: Duration::from_millis(50),
            resolve_binary: Arc::new(move || binary.clone()),
            notify_append: notifier,
        }
    }

    #[test]
    fn reuses_external_daemon_holding_lock_without_spawning_second() {
        let lock_dir = tempfile::tempdir().unwrap();
        let external = match daemon_lock::acquire(lock_dir.path(), env!("CARGO_PKG_VERSION")) {
            daemon_lock::Acquire::Held(lock) => lock,
            other => panic!("expected lock acquisition: {other:?}"),
        };

        let (tx, _rx) = mpsc::channel();
        let sup = WaylodedSupervisor::new(test_config(
            lock_dir.path().to_path_buf(),
            Some(PathBuf::from("/nonexistent/wayloded")),
            Arc::new(move |repo, cursor| {
                let _ = tx.send((repo.to_string(), cursor));
            }),
        ));

        let status = sup.supervise_repo(Some("/tmp/fake-repo".into()));
        assert_eq!(status.mode, "external");
        assert!(status.running);
        assert!(!status.managed);
        assert_eq!(status.pid, Some(std::process::id()));
        assert!(!status.mismatch);

        // Shutting down the supervisor must NOT drop or disturb the external lock.
        sup.shutdown();
        let after = daemon_lock::status_in(lock_dir.path(), env!("CARGO_PKG_VERSION"));
        assert!(after.running, "external daemon lock must remain held");
        drop(external);
    }

    #[test]
    fn reports_unavailable_when_bundled_binary_is_missing() {
        let lock_dir = tempfile::tempdir().unwrap();
        let sup = WaylodedSupervisor::new(test_config(
            lock_dir.path().to_path_buf(),
            None,
            Arc::new(|_, _| {}),
        ));

        let status = sup.supervise_repo(Some("/tmp/fake-repo".into()));
        assert_eq!(status.mode, "unavailable");
        assert!(!status.running);
        assert!(!status.managed);
        assert!(status.error.is_some());
        sup.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn spawns_managed_child_reads_ndjson_notifies_and_stops_on_switch_and_shutdown() {
        use std::os::unix::fs::PermissionsExt;

        let lock_dir = tempfile::tempdir().unwrap();
        let script_dir = tempfile::tempdir().unwrap();
        let script = script_dir.path().join("fake-wayloded.sh");
        // Emits one CycleReport NDJSON line with recorded=2 for the passed repo
        // argument, then blocks reading stdin until EOF (mirroring real wayloded).
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             repo=\"$3\"\n\
             printf '{\"repo\":\"%s\",\"cycle\":1,\"recorded\":2,\"pruned\":0,\"error\":\"\"}\\n' \"$repo\"\n\
             cat >/dev/null\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (tx, rx) = mpsc::channel::<(String, i64)>();
        let sup = WaylodedSupervisor::new(test_config(
            lock_dir.path().to_path_buf(),
            Some(script),
            Arc::new(move |repo, cursor| {
                let _ = tx.send((repo.to_string(), cursor));
            }),
        ));

        let first = sup.supervise_repo(Some("/tmp/repo-a".into()));
        assert_eq!(first.mode, "managed");
        assert!(first.running);
        assert!(first.managed);
        let first_pid = first.pid.expect("managed child pid");
        assert_eq!(first.repos, vec!["/tmp/repo-a".to_string()]);

        let (notified_repo, _) = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("stdout NDJSON cycle report must trigger append notification");
        assert_eq!(notified_repo, "/tmp/repo-a");

        // Switching repositories stops the first child cleanly and spawns a new one.
        let second = sup.supervise_repo(Some("/tmp/repo-b".into()));
        assert_eq!(second.mode, "managed");
        assert!(second.running);
        assert!(second.managed);
        let second_pid = second.pid.expect("second managed child pid");
        assert_ne!(first_pid, second_pid);
        assert_eq!(second.repos, vec!["/tmp/repo-b".to_string()]);

        let (notified_repo_b, _) = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("second repo cycle report must trigger append notification");
        assert_eq!(notified_repo_b, "/tmp/repo-b");

        // Shutdown terminates the desktop-owned managed child cleanly.
        sup.shutdown();
        let after = sup.status();
        assert!(!after.running);
        assert!(!after.managed);
        assert_eq!(after.mode, "stopped");
    }

    #[test]
    fn ledger_watcher_detects_external_sqlite_writes() {
        let lock_dir = tempfile::tempdir().unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = repo_dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        let repo_str = repo.to_string_lossy().into_owned();

        // Hold an external lock so the supervisor runs in external mode and relies
        // on the lightweight ledger.sqlite watcher.
        let _external = match daemon_lock::acquire(lock_dir.path(), env!("CARGO_PKG_VERSION")) {
            daemon_lock::Acquire::Held(lock) => lock,
            other => panic!("expected external lock: {other:?}"),
        };

        let (tx, rx) = mpsc::channel::<(String, i64)>();
        let sup = WaylodedSupervisor::new(test_config(
            lock_dir.path().to_path_buf(),
            None,
            Arc::new(move |r, cursor| {
                let _ = tx.send((r.to_string(), cursor));
            }),
        ));

        let status = sup.supervise_repo(Some(repo_str.clone()));
        assert_eq!(status.mode, "external");

        // Give the watcher thread one tick to capture the initial empty baseline.
        std::thread::sleep(Duration::from_millis(120));

        // Simulate an external writer appending a row to `.devcouncil/ledger.sqlite`.
        let seq = ledger::append(ledger::Draft {
            repo_path: repo_str.clone(),
            action: "session.edit".into(),
            object: Some("src/external.rs".into()),
            ..Default::default()
        })
        .expect("append external ledger row");

        let (notified_repo, notified_cursor) = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("ledger.sqlite change watcher must detect external append");
        assert_eq!(notified_repo, repo_str);
        assert!(notified_cursor >= seq);

        sup.shutdown();
    }
}
