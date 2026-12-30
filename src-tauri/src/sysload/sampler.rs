// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The sampling thread: one tick every [`CADENCE_MS`], in the app process.
//!
//! Each tick elects (or keeps) the writer, samples the host and the process
//! table, publishes `host-load.v1`, and leaves a status for Health and a
//! pulse for the frontend. The cadence is fixed: a tick that runs long is an
//! overrun, a slot the thread woke too late for is missed, and both are
//! published rather than absorbed by stretching the interval.
//!
//! The thread asks for the user-initiated QoS class for its whole life: it is
//! the sensor the governor fails closed on and must not be starved under the
//! pressure it measures. It holds an `NSProcessInfo` activity, so App Nap does
//! not coalesce its timer while the window is hidden, only while
//! `host_load.enabled` is true: the activity begins on the tick that sees the
//! switch on and ends on the tick that sees it off. Either request failing is
//! recorded in the status, not hidden.

use super::diskrate::FillTracker;
use super::governor::{self, Governor, GovernorPulse, GovernorReport, Input};
use super::procscan::{ProcView, ScanContext, Scanner};
use super::profile::{current as current_profile, ProfileChoice, ResourceProfile};
use super::sensor::{
    CompressorTrend, HostSample, Level, OsSensor, Power, Reading, Sensor, Thermal, Why,
};
use super::snapshot::{self, PublishedVerdict, Snapshot, TickStats, Writer, WriterIdentity};
use super::trace::{self, PreviousBoot, TraceFeed, TraceRecord};
use super::{Clock, Platform, SensorReport, SensorState, CADENCE_MS};
use serde::Serialize;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Relaxed sampling cadence when the main WebView is hibernated, no active
/// managed runs, builds, or launched agents are running, and the governor
/// verdict is clear with no active hold. Capped at <= 20 s so snapshot readers
/// retain ample margin under `STALE_RECENT_MS`.
pub const HIBERNATED_CADENCE_MS: u64 = 20_000;

/// Relaxed sampling cadence when the main WebView is hibernated (hidden),
/// active managed runs or launched agents are running, and the governor
/// verdict is clear with no active Keep Awake hold. Bounded below
/// [`super::FRESH_MS`] (`10_000 ms`) so snapshot readers never see
/// [`SensorState::StaleRecent`] during calm agent runs while cutting
/// steady-state wakeups by ~67% compared to [`CADENCE_MS`].
pub const CALM_ACTIVE_CADENCE_MS: u64 = 6_000;

/// Duration a launch burst or lease-directory activity keeps the sampler at
/// normal ([`CADENCE_MS`]) cadence so newly spawned agents or builds are
/// observed promptly before `procscan` sees their child PIDs.
pub const LAUNCH_BURST_WAKE_WINDOW: Duration = Duration::from_secs(10);

/// How often a sampler asleep at a relaxed cadence looks at the build-lease
/// directory while nothing is watching it (see [`LeaseWatch`]). Without this a
/// lease another program takes is noticed only at the next tick, up to
/// [`HIBERNATED_CADENCE_MS`] later. A few `stat` calls, made with the wake mutex
/// released.
const LEASE_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// How often it still looks while the directory is watched: the net under an
/// event that never arrives (dropped, a change made from another machine or
/// across a container mount, a folder swapped under the watch).
#[cfg(unix)]
const LEASE_NET_INTERVAL: Duration = Duration::from_secs(10);

/// Maximum number of recent host-load pulses kept in the sampler's bounded
/// in-memory ring buffer for on-demand Health / popover reads.
pub const MAX_PULSE_HISTORY: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SleepMode {
    Normal,
    VisibleIdle,
    CalmActive,
    HibernatedIdle,
}

impl SleepMode {
    fn cadence(
        self,
        normal: Duration,
        calm_active: Duration,
        hibernated_idle: Duration,
    ) -> Duration {
        match self {
            Self::Normal => normal,
            Self::VisibleIdle | Self::CalmActive => calm_active,
            Self::HibernatedIdle => hibernated_idle,
        }
    }
}

fn sleep_mode(
    hibernated_requested: bool,
    active_work: bool,
    awake_active: bool,
    governor_clear: bool,
    launch_burst: bool,
) -> SleepMode {
    if awake_active || !governor_clear || launch_burst {
        SleepMode::Normal
    } else if !hibernated_requested {
        if active_work {
            SleepMode::Normal
        } else {
            SleepMode::VisibleIdle
        }
    } else if active_work {
        SleepMode::CalmActive
    } else {
        SleepMode::HibernatedIdle
    }
}

static APP_HIBERNATED: AtomicBool = AtomicBool::new(false);
static LAUNCH_BURST_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

fn launch_burst_now_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let elapsed = EPOCH.get_or_init(Instant::now).elapsed().as_millis();
    u64::try_from(elapsed)
        .unwrap_or(u64::MAX - 1)
        .saturating_add(1)
}

fn wake_signal() -> &'static (Mutex<u64>, Condvar) {
    static SIGNAL: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();
    SIGNAL.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

pub(crate) fn notify_wake() {
    let (lock, cvar) = wake_signal();
    let mut gen = lock.lock().unwrap_or_else(PoisonError::into_inner);
    *gen = gen.wrapping_add(1);
    cvar.notify_all();
}

/// Wakes the host-load sampler immediately and holds it at normal
/// ([`CADENCE_MS`]) cadence for [`LAUNCH_BURST_WAKE_WINDOW`] (10 s).
///
/// Called on launch admission and PTY launch setup so burst launches do not
/// wait for an idle sleep interval before the sampler observes the new child
/// processes. Expires automatically so the sampler returns to `VisibleIdle`
/// or `HibernatedIdle` when no active work materializes.
pub fn notify_launch_burst() {
    notify_launch_burst_for(LAUNCH_BURST_WAKE_WINDOW);
}

fn notify_launch_burst_for(window: Duration) {
    let window_ms = u64::try_from(window.as_millis()).unwrap_or(u64::MAX);
    let deadline = launch_burst_now_ms().saturating_add(window_ms);
    LAUNCH_BURST_UNTIL_MS.fetch_max(deadline, Ordering::SeqCst);
    notify_wake();
}

fn launch_burst_active() -> bool {
    LAUNCH_BURST_UNTIL_MS.load(Ordering::Acquire) > launch_burst_now_ms()
}

#[cfg(unix)]
fn lease_dir_mtime(dir: &Path) -> (Option<std::time::SystemTime>, Option<std::time::SystemTime>) {
    let lease_root = super::lease::lease_dir(dir);
    let root_mtime = std::fs::metadata(&lease_root)
        .ok()
        .and_then(|m| m.modified().ok());
    let queue_mtime = std::fs::metadata(lease_root.join(super::lease::QUEUE_DIR))
        .ok()
        .and_then(|m| m.modified().ok());
    (root_mtime, queue_mtime)
}

#[cfg(not(unix))]
fn lease_dir_mtime(_dir: &Path) -> (Option<std::time::SystemTime>, Option<std::time::SystemTime>) {
    (None, None)
}

/// Hears of changes under the build-lease directory, so that a sleeping sampler
/// looks at once and can otherwise look less often. It never says whether
/// anything changed: [`lease_dir_mtime`] does, after a signal and after every
/// interval. While it is not watching (no folder yet, or the watcher failed) the
/// interval is [`LEASE_CHECK_INTERVAL`], as if there were no watcher.
#[cfg(unix)]
struct LeaseWatch {
    root: PathBuf,
    /// The watcher, and the two folders it was set on (device and inode).
    armed: Option<(notify::RecommendedWatcher, [(u64, u64); 2])>,
    /// An event arrived since the last [`arm`](Self::arm).
    stirred: Arc<AtomicBool>,
    /// The watcher reported an error or could not be set up. It is not tried
    /// again in this run.
    failed: Arc<AtomicBool>,
    /// Test seam: a watcher whose events are all lost.
    #[cfg(test)]
    deaf: bool,
}

#[cfg(unix)]
impl LeaseWatch {
    fn new(dir: &Path) -> Self {
        Self {
            root: super::lease::lease_dir(dir),
            armed: None,
            stirred: Arc::default(),
            failed: Arc::default(),
            #[cfg(test)]
            deaf: false,
        }
    }

    /// Sets, replaces or drops the watch to match what is on disk, and returns
    /// how long the sampler may sleep before it looks again. Call it before
    /// [`lease_dir_mtime`], so that a change made while the watch was being set
    /// is read; and never with the wake mutex held, which the watcher's callback
    /// takes while dropping a watcher may wait for that callback's thread.
    fn arm(&mut self) -> Duration {
        self.stirred.store(false, Ordering::Release);
        let folders = if self.failed.load(Ordering::Acquire) {
            None
        } else {
            self.folders()
        };
        let Some(folders) = folders else {
            self.armed = None;
            return LEASE_CHECK_INTERVAL;
        };
        if self.armed.as_ref().is_some_and(|(_, on)| *on == folders) {
            return LEASE_NET_INTERVAL;
        }
        self.armed = None;
        match self.watch() {
            Ok(watcher) => {
                self.armed = Some((watcher, folders));
                LEASE_NET_INTERVAL
            }
            Err(error) => {
                log::warn!(target: "host_load", "the build-lease directory cannot be watched, so it is checked every {LEASE_CHECK_INTERVAL:?}: {error}");
                self.failed.store(true, Ordering::Release);
                LEASE_CHECK_INTERVAL
            }
        }
    }

    fn stirred(&self) -> bool {
        self.stirred.load(Ordering::Acquire)
    }

    fn folders(&self) -> Option<[(u64, u64); 2]> {
        use std::os::unix::fs::MetadataExt as _;
        let id = |path: &Path| {
            std::fs::metadata(path)
                .ok()
                .filter(std::fs::Metadata::is_dir)
                .map(|meta| (meta.dev(), meta.ino()))
        };
        Some([
            id(&self.root)?,
            id(&self.root.join(super::lease::QUEUE_DIR))?,
        ])
    }

    fn watch(&self) -> notify::Result<notify::RecommendedWatcher> {
        use notify::{Event, EventKind, RecursiveMode, Watcher as _};
        let stirred = Arc::clone(&self.stirred);
        let failed = Arc::clone(&self.failed);
        #[cfg(test)]
        let deaf = self.deaf;
        let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            #[cfg(test)]
            {
                if deaf {
                    return;
                }
            }
            match result {
                Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
                Ok(_) => {}
                Err(error) => {
                    log::warn!(target: "host_load", "the build-lease watcher failed, so the directory is checked every {LEASE_CHECK_INTERVAL:?}: {error}");
                    failed.store(true, Ordering::Release);
                }
            }
            stirred.store(true, Ordering::Release);
            // Not `notify_wake`: an event is a reason to look, not to tick.
            let (lock, cvar) = wake_signal();
            let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
            cvar.notify_all();
        })?;
        watcher.watch(&self.root, RecursiveMode::Recursive)?;
        Ok(watcher)
    }
}

/// Build leases are Unix-only, so there is nothing to watch elsewhere.
#[cfg(not(unix))]
struct LeaseWatch;

#[cfg(not(unix))]
impl LeaseWatch {
    fn new(_dir: &Path) -> Self {
        Self
    }

    fn arm(&mut self) -> Duration {
        LEASE_CHECK_INTERVAL
    }

    fn stirred(&self) -> bool {
        false
    }
}

type UnhibernateHook = Arc<dyn Fn() + Send + Sync>;

fn unhibernate_hook_slot() -> &'static Mutex<Option<UnhibernateHook>> {
    static HOOK: OnceLock<Mutex<Option<UnhibernateHook>>> = OnceLock::new();
    HOOK.get_or_init(|| Mutex::new(None))
}

/// Registers a callback invoked when [`set_app_hibernated`] transitions from
/// `true` to `false`, allowing the desktop host to emit a catch-up pulse.
pub fn set_unhibernate_hook(hook: Option<UnhibernateHook>) {
    *unhibernate_hook_slot()
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = hook;
}

/// Returns whether the main WebView is currently marked hibernated.
pub fn is_app_hibernated() -> bool {
    APP_HIBERNATED.load(Ordering::Acquire)
}

/// Updates whether the main WebView is hibernated. When hibernated and idle,
/// the sampler releases its `NSProcessInfo` App Nap activity token and relaxes
/// its cadence to [`HIBERNATED_CADENCE_MS`]; returning `false` wakes it
/// immediately to restore the activity token and normal cadence.
pub fn set_app_hibernated(hibernated: bool) {
    let prev = APP_HIBERNATED.swap(hibernated, Ordering::SeqCst);
    if prev != hibernated {
        notify_wake();
        if prev && !hibernated {
            let hook = unhibernate_hook_slot()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(hook) = hook {
                hook();
            }
        }
    }
}

pub fn active_agent_work_present(dir: &Path) -> bool {
    if let Some(shared) = app_sampler() {
        let procs = shared
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|s| s.procs.clone());
        if active_work_present(dir, procs.as_ref()) {
            return true;
        }
    } else if active_work_present(dir, None) {
        return true;
    }

    // Recent snapshot check (covers launched agents even before procs field is populated).
    if let Ok(snap) = snapshot::read(&dir.join(snapshot::SNAPSHOT_FILE_NAME)) {
        if snap.enabled
            && super::age_ms(snap.written, Clock::now())
                .is_ok_and(|age| age <= super::STALE_RECENT_MS)
            && (snap.claude.value().is_some_and(|c| c.launched > 0)
                || snap.codex.value().is_some_and(|c| c.launched > 0))
        {
            return true;
        }
    }

    // Check active workbench runs in <dir>/workbench.sqlite if present.
    if active_workbench_runs_present(&dir.join("workbench.sqlite")) {
        return true;
    }

    // Check active agent terminal tabs if pty-host is live.
    if active_agent_terminals_present(dir) {
        return true;
    }

    false
}

struct CachedWorkbenchRunsConn {
    path: PathBuf,
    file_id: Option<crate::workbench::store_probe::FileId>,
    conn: rusqlite::Connection,
}

static WORKBENCH_RUNS_OPEN_COUNT: AtomicU64 = AtomicU64::new(0);

fn workbench_runs_cache() -> &'static Mutex<Option<CachedWorkbenchRunsConn>> {
    static CACHE: OnceLock<Mutex<Option<CachedWorkbenchRunsConn>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn open_workbench_runs_conn(db_path: &Path) -> Option<CachedWorkbenchRunsConn> {
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let file_id = crate::workbench::store_probe::FileId::at(db_path);
    let conn = rusqlite::Connection::open_with_flags(db_path, flags).ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(50));
    WORKBENCH_RUNS_OPEN_COUNT.fetch_add(1, Ordering::Relaxed);
    Some(CachedWorkbenchRunsConn {
        path: db_path.to_path_buf(),
        file_id,
        conn,
    })
}

fn query_active_workbench_runs(conn: &rusqlite::Connection, now_s: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM work_runs WHERE state IN ('starting','running','unresolved') OR (state='prepared' AND expires_at>?1))",
        rusqlite::params![now_s],
        |row| row.get::<_, bool>(0),
    )
}

/// Drops the cached read-only `workbench.sqlite` connection used by Keep-Awake
/// sampling during idle hibernation passes so it holds no descriptors or page
/// cache while idle.
pub(crate) fn trim_idle_workbench_runs_cache() -> usize {
    let Ok(mut guard) = workbench_runs_cache().try_lock() else {
        return 0;
    };
    if guard.take().is_some() {
        1
    } else {
        0
    }
}

/// Benchmark-only counter of fresh SQLite opens performed by
/// `active_workbench_runs_present`.
#[doc(hidden)]
pub fn bench_workbench_runs_open_count() -> u64 {
    WORKBENCH_RUNS_OPEN_COUNT.load(Ordering::Relaxed)
}

/// Benchmark-only wrapper invoking the cached `active_workbench_runs_present`
/// path directly.
#[doc(hidden)]
pub fn bench_active_workbench_runs_cached(db_path: &Path) -> bool {
    active_workbench_runs_present(db_path)
}

/// Benchmark-only baseline wrapper reopening a fresh read-only connection on
/// every call (pre-fix behaviour).
#[doc(hidden)]
pub fn bench_active_workbench_runs_uncached(db_path: &Path) -> bool {
    if !db_path.is_file() {
        return false;
    }
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = rusqlite::Connection::open_with_flags(db_path, flags) else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::from_millis(50));
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0i64, |d| d.as_secs() as i64);
    query_active_workbench_runs(&conn, now_s).unwrap_or(false)
}

/// Benchmark-only wrapper to clear the cached sampler connection.
#[doc(hidden)]
pub fn bench_trim_idle_workbench_runs_cache() -> usize {
    trim_idle_workbench_runs_cache()
}

fn active_workbench_runs_present(db_path: &Path) -> bool {
    let mut guard = workbench_runs_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !db_path.is_file() {
        if guard.as_ref().is_some_and(|c| c.path == db_path) {
            *guard = None;
        }
        return false;
    }

    let current_file_id = crate::workbench::store_probe::FileId::at(db_path);
    let need_reopen = match guard.as_ref() {
        Some(cached) => {
            if cached.path != db_path {
                true
            } else {
                match (cached.file_id, current_file_id) {
                    (Some(old), Some(now)) => old.replaced_by(&now),
                    (Some(_), None) => true,
                    _ => false,
                }
            }
        }
        None => true,
    };

    if need_reopen {
        *guard = open_workbench_runs_conn(db_path);
    }

    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0i64, |d| d.as_secs() as i64);

    if let Some(cached) = guard.as_ref() {
        match query_active_workbench_runs(&cached.conn, now_s) {
            Ok(active) => return active,
            Err(_) => {
                // Evict and reopen once in case the file was replaced or schema changed.
                *guard = None;
            }
        }
    }

    let reopened = open_workbench_runs_conn(db_path);
    let Some(fresh) = reopened else {
        return false;
    };
    match query_active_workbench_runs(&fresh.conn, now_s) {
        Ok(active) => {
            *guard = Some(fresh);
            active
        }
        Err(_) => false,
    }
}

struct CachedAgentTerminals {
    path: PathBuf,
    file_id: crate::workbench::store_probe::FileId,
    len: u64,
    modified: std::time::SystemTime,
    active: bool,
}

static SESSION_LEDGER_PARSE_COUNT: AtomicU64 = AtomicU64::new(0);

fn agent_terminals_cache() -> &'static Mutex<Option<CachedAgentTerminals>> {
    static CACHE: OnceLock<Mutex<Option<CachedAgentTerminals>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// Drops the cached session ledger check used by Keep-Awake sampling during
/// idle hibernation passes.
pub(crate) fn trim_idle_agent_terminals_cache() -> usize {
    let Ok(mut guard) = agent_terminals_cache().try_lock() else {
        return 0;
    };
    if guard.take().is_some() {
        1
    } else {
        0
    }
}

fn parse_active_agent_terminals_ledger(
    ledger_path: &Path,
) -> Option<(bool, Option<std::fs::Metadata>)> {
    use std::io::Read;
    let file = std::fs::File::open(ledger_path).ok()?;
    let post_meta = file.metadata().ok();
    let mut text = String::new();
    if file.take(512 * 1024).read_to_string(&mut text).is_err() {
        return None;
    }
    SESSION_LEDGER_PARSE_COUNT.fetch_add(1, Ordering::Relaxed);
    let mut latest: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let Some(row_id) = val.get("row_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let end_state = val
            .get("end_state")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let launcher = val
            .get("launcher")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        latest.insert(row_id.to_string(), (end_state, launcher));
    }
    let active = latest
        .values()
        .any(|(state, launcher)| state == "running" && launcher != "shell" && !launcher.is_empty());
    Some((active, post_meta))
}

fn active_agent_terminals_in_ledger(ledger_path: &Path) -> bool {
    let mut guard = agent_terminals_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Ok(meta) = std::fs::metadata(ledger_path) else {
        if guard.as_ref().is_some_and(|c| c.path == ledger_path) {
            *guard = None;
        }
        return false;
    };

    let file_id = crate::workbench::store_probe::FileId::of_metadata(&meta);
    let len = meta.len();
    let modified = meta.modified().ok();

    if let Some(active) = modified.and_then(|mtime| {
        guard.as_ref().and_then(|cached| {
            (cached.path == ledger_path
                && cached.file_id == file_id
                && cached.len == len
                && cached.modified == mtime)
                .then_some(cached.active)
        })
    }) {
        return active;
    }

    let Some((active, post_meta)) = parse_active_agent_terminals_ledger(ledger_path) else {
        if guard.as_ref().is_some_and(|c| c.path == ledger_path) {
            *guard = None;
        }
        return false;
    };

    let effective_meta = post_meta.as_ref().unwrap_or(&meta);
    if let Ok(mtime) = effective_meta.modified() {
        *guard = Some(CachedAgentTerminals {
            path: ledger_path.to_path_buf(),
            file_id: crate::workbench::store_probe::FileId::of_metadata(effective_meta),
            len: effective_meta.len(),
            modified: mtime,
            active,
        });
    } else if guard.as_ref().is_some_and(|c| c.path == ledger_path) {
        *guard = None;
    }

    active
}

fn active_agent_terminals_in_sqlite(db_path: &Path) -> Option<bool> {
    if !db_path.is_file() {
        return None;
    }
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(db_path, flags).ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(50));
    let active: i64 = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM session_ledger_rows
                WHERE entry_kind = 'valid'
                  AND end_state = 'running'
                  AND withdrawn = 0
                  AND launcher IS NOT NULL
                  AND launcher != ''
                  AND launcher != 'shell'
            )",
            [],
            |row| row.get(0),
        )
        .ok()?;
    Some(active != 0)
}

fn active_agent_terminals_present(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        // Agents run in this build's host and in any previous protocol's host
        // an update left running (its sessions outlive the app that started
        // them). A lock that could not be examined counts as held: letting
        // the machine sleep under a running agent costs more than staying up.
        // In the person's own profile that host is not under `dir` on Linux.
        let own = (crate::path_layout::state_dir().as_deref() == Some(dir))
            .then(crate::terminal::host::default_dir)
            .flatten();
        let earlier = own
            .as_ref()
            .and_then(|_| crate::terminal::host::settings_dir());
        let host_dir = own.unwrap_or_else(|| dir.join("pty-host"));
        let mut lock_dirs = crate::terminal::host::lock_dirs(&host_dir);
        lock_dirs.extend(earlier);
        let protocols = std::iter::once(crate::terminal::host::PROTOCOL).chain(
            crate::terminal::host::legacy::COMPAT_PROTOCOLS
                .iter()
                .copied(),
        );
        let mut held = protocols.map(|protocol| {
            crate::daemon_lock::running_in(&lock_dirs, &crate::terminal::host::lock_name(protocol))
        });
        if !held.any(|owner| !matches!(owner, Ok(None))) {
            return false;
        }
    }
    let db_path = dir.join(crate::terminal::session_ledger::SESSION_LEDGER_DB_FILE);
    if let Some(active) = active_agent_terminals_in_sqlite(&db_path) {
        return active;
    }
    let ledger_path = dir.join(crate::terminal::session_ledger::SESSION_LEDGER_FILE);
    active_agent_terminals_in_ledger(&ledger_path)
}

fn active_work_present(dir: &Path, procs: Option<&ProcView>) -> bool {
    if let Some(view) = procs {
        if view.claude.launched > 0
            || view.codex.launched > 0
            || view.other.launched > 0
            || !view.trees.is_empty()
        {
            return true;
        }
    }
    #[cfg(unix)]
    {
        let lease_root = super::lease::lease_dir(dir);
        if lease_root.is_dir() {
            if let Ok(lease_dir) = super::lease::Dir::open(&lease_root) {
                let board = lease_dir.board(&super::lease::Own::default());
                if board.occupied() > 0 || !board.waiters.is_empty() {
                    return true;
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    false
}

/// What the background gate (card 1c) consumes: a level when the sensor may
/// be acted on, otherwise unavailable — never a guessed "normal".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureInput {
    Normal,
    Warn,
    Critical,
    Unavailable,
}

impl PressureInput {
    fn of(report: &SensorReport) -> Self {
        let enabled = report.enabled.unwrap_or(false);
        match (report.state.governs() && enabled, report.level) {
            (true, Some(Level::Normal)) => Self::Normal,
            (true, Some(Level::Warn)) => Self::Warn,
            (true, Some(Level::Critical)) => Self::Critical,
            _ => Self::Unavailable,
        }
    }
}

/// This process's part in sampling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// This process writes the snapshot.
    Writer,
    /// Another GitPulse holds the election; this one reads its snapshot.
    Reader,
    /// No sampler runs in this process (a CLI, the MCP server, a test).
    NotSampling,
    /// No sensor on this platform.
    Unsupported,
}

/// Everything Health shows about host load.
#[derive(Debug, Clone, Serialize)]
pub struct HostLoadStatus {
    pub platform: Platform,
    pub role: Role,
    pub sensor: SensorReport,
    pub pressure: PressureInput,
    /// What the governor decided from this sensor: admission, shedding and
    /// why (`sysload::governor`).
    pub governor: GovernorReport,
    /// What this machine can afford GitPulse to hold, sized from the memory
    /// this sensor reads and `host_load_profile` (`sysload::profile`).
    pub profile: ResourceProfile,
    pub snapshot_path: Option<String>,
    pub writer: Option<WriterIdentity>,
    pub writer_is_self: bool,
    pub snapshot: Option<Snapshot>,
    /// The detailed process view, present only where this process is the
    /// writer: another process's sessions are not ours to rescan per click.
    pub procs: Option<ProcView>,
    pub tick: TickStats,
    /// Requests the sampler made that the OS refused (QoS, activity,
    /// election, publish).
    pub problems: Vec<String>,
    /// The tail of the previous boot's trace (`host-load-trace.prev.v1`) and
    /// its peaks, read once when the sampler started, for "Before the last
    /// restart". `None` when there is none; a file that could not be trusted
    /// is a value that says so.
    pub previous_boot: Option<PreviousBoot>,
}

/// The small per-tick message the frontend listens for.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct HostLoadPulse {
    pub state: SensorState,
    pub pressure: PressureInput,
    pub level: Option<Level>,
    pub age_ms: Option<u64>,
    pub enabled: bool,
    pub compressor_thrash: bool,
    pub role: Role,
    pub governor: GovernorPulse,
    /// What the machine runs on, from the last snapshot. `None` when there is
    /// no snapshot or the reading is unavailable; a consumer treats that as
    /// unknown, never as mains power. Read by features that spend only when the
    /// host has room for it (the moving wallpaper).
    pub power: Option<Power>,
    /// `NSProcessInfo.thermalState` from the last snapshot, or `None`.
    pub thermal: Option<Thermal>,
    /// The one-minute load average divided by the logical core count, or
    /// `None` when either reading is unavailable or the count is zero.
    pub load_per_core: Option<f64>,
    /// CPU utilization percentage (`0.0..=100.0`), or `None`.
    pub cpu_pct: Option<f64>,
    /// GPU device utilization percentage (`0.0..=100.0`), or `None`.
    pub gpu_pct: Option<f64>,
    /// Physical memory used (Activity Monitor formula on macOS,
    /// `MemTotal - MemAvailable` on Linux), in bytes.
    pub mem_used_bytes: Option<u64>,
    /// Total physical RAM in bytes.
    pub mem_total_bytes: Option<u64>,
    /// Swap currently used in bytes.
    pub swap_used_bytes: Option<u64>,
    /// SoC die temperature in degrees Celsius, or `None`.
    pub thermal_temp_c: Option<f64>,
    /// Free disk bytes available to this user on the state volume.
    pub disk_free_bytes: Option<u64>,
    /// Total capacity of the state volume in bytes.
    pub disk_total_bytes: Option<u64>,
    /// Bytes per second written by launched agent trees together.
    pub disk_write_rate: Option<u64>,
    /// Short-horizon disk fill rate in bytes per minute.
    pub disk_fill_rate: Option<u64>,
    /// Sequence number of the snapshot this pulse was built from, when a
    /// snapshot is present (`None` when absent, omitted from JSON so older
    /// test fixtures remain unchanged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_seq: Option<u64>,
}

/// The host-room readings the pulse carries: power source, thermal state and
/// one-minute load per logical core, each `None` when it cannot be read.
fn room_of(host: &HostSample) -> (Option<Power>, Option<Thermal>, Option<f64>) {
    let load_per_core = match (host.load.value(), host.cores.value()) {
        (Some(load), Some(cores)) if cores.logical > 0 && load[0].is_finite() && load[0] >= 0.0 => {
            Some((load[0] / f64::from(cores.logical) * 100.0).round() / 100.0)
        }
        _ => None,
    };
    (host.power.value(), host.thermal.value(), load_per_core)
}

pub fn pulse_of(status: &HostLoadStatus) -> HostLoadPulse {
    let enabled = status.sensor.enabled.unwrap_or(false);
    let live = enabled && status.sensor.state.governs();
    let snap = if live {
        status.snapshot.as_ref().filter(|s| s.enabled)
    } else {
        None
    };
    let effective_live = live && status.snapshot.as_ref().is_none_or(|s| s.enabled);
    let (power, thermal, load_per_core) = snap.map_or((None, None, None), |s| room_of(&s.host));
    HostLoadPulse {
        state: status.sensor.state,
        pressure: if effective_live {
            status.pressure
        } else {
            PressureInput::Unavailable
        },
        level: status.sensor.level,
        age_ms: status.sensor.age_ms,
        enabled,
        compressor_thrash: snap.is_some_and(|s| s.compressor_thrash),
        role: status.role,
        governor: GovernorPulse::of(&status.governor),
        snapshot_seq: status.snapshot.as_ref().map(|s| s.seq),
        power,
        thermal,
        load_per_core,
        cpu_pct: snap
            .and_then(|s| s.host.cpu_usage.value())
            .map(|c| c.total_pct)
            .filter(|v| v.is_finite() && *v >= 0.0),
        gpu_pct: snap
            .and_then(|s| s.host.gpu.value())
            .map(|g| g.utilization_pct)
            .filter(|v| v.is_finite() && *v >= 0.0),
        mem_used_bytes: snap
            .and_then(|s| s.host.memory.value())
            .map(|m| m.used_bytes),
        mem_total_bytes: snap.and_then(|s| s.host.memsize.value()),
        swap_used_bytes: snap.and_then(|s| s.host.swap_used.value()),
        thermal_temp_c: snap
            .and_then(|s| s.host.thermal_temp_c.value())
            .filter(|t| t.is_finite()),
        disk_free_bytes: snap.and_then(|s| s.host.free_disk.value()),
        disk_total_bytes: snap.and_then(|s| s.host.total_disk.value()),
        disk_write_rate: snap.and_then(|s| s.launched_write_rate.value()),
        disk_fill_rate: snap.and_then(|s| s.disk_fill_rate.value()),
    }
}

fn is_live_pulse(pulse: &HostLoadPulse) -> bool {
    pulse.enabled && pulse.state.governs()
}

fn push_pulse_history(
    history: &mut VecDeque<HostLoadPulse>,
    last_reader_seq: &mut Option<u64>,
    pulse: HostLoadPulse,
) {
    let live = is_live_pulse(&pulse);
    let seq = if pulse.role == Role::Reader {
        pulse.snapshot_seq
    } else {
        None
    };

    if live {
        if let Some(s) = seq {
            if *last_reader_seq == Some(s) {
                return;
            }
            *last_reader_seq = Some(s);
        }
    } else {
        *last_reader_seq = None;
        if history.back().is_some_and(|prev| !is_live_pulse(prev)) {
            return;
        }
    }

    if history.len() >= MAX_PULSE_HISTORY {
        history.pop_front();
    }
    history.push_back(pulse);
}

fn rounded_f64_key(value: Option<f64>, scale: f64) -> Option<i64> {
    value
        .filter(|v| v.is_finite())
        .map(|v| (v * scale).round() as i64)
}

fn compact_size_key(value: Option<u64>) -> Option<(u8, u64)> {
    const MIB: f64 = (1u64 << 20) as f64;
    const GIB: f64 = (1u64 << 30) as f64;
    const TIB: f64 = (1u64 << 40) as f64;
    let v = value? as f64;
    if v >= TIB {
        Some((4, ((v / TIB) * 10.0).round() as u64))
    } else if v >= 10.0 * GIB {
        Some((3, (v / GIB).round() as u64))
    } else if v >= GIB {
        Some((2, ((v / GIB) * 10.0).round() as u64))
    } else if v >= MIB {
        Some((1, (v / MIB).round() as u64))
    } else {
        Some((0, value?))
    }
}

fn ratio_pct_key(part: Option<u64>, total: Option<u64>) -> Option<u8> {
    let part = part?;
    let total = total.filter(|t| *t > 0)?;
    Some(
        ((part as f64 / total as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8,
    )
}

fn mem_severity_bucket(used: Option<u64>, total: Option<u64>) -> u8 {
    let (Some(u), Some(t)) = (used, total.filter(|t| *t > 0)) else {
        return 0;
    };
    let ratio = u as f64 / t as f64;
    if ratio >= 0.92 {
        2
    } else if ratio >= 0.82 {
        1
    } else {
        0
    }
}

fn disk_severity_bucket(free: Option<u64>, total: Option<u64>) -> u8 {
    let (Some(f), Some(t)) = (free, total.filter(|t| *t > 0)) else {
        return 0;
    };
    let ratio = f as f64 / t as f64;
    if ratio < 0.08 {
        2
    } else if ratio < 0.15 {
        1
    } else {
        0
    }
}

/// The longest a window on screen goes without a `host-load-pulse`, however
/// steady the host. The page counts pulses and takes `PULSE_EXPIRY_MS` of
/// silence for a sensor that stopped (`wallpaperMotion.ts`). A pulse goes on a
/// tick, so the longest silence is one held back just under this long and then
/// one calm sleep; a contract test keeps that sum under the page's limit.
pub const PULSE_RESEND_AFTER: Duration = Duration::from_millis(3_000);

/// Whether a window on screen is sent `next`: it shows something `prev`, the
/// last pulse sent, did not, or `since_sent` has reached
/// [`PULSE_RESEND_AFTER`]. With nothing known to have been sent, it is sent.
pub fn should_send_pulse(
    prev: Option<&HostLoadPulse>,
    next: &HostLoadPulse,
    since_sent: Option<Duration>,
) -> bool {
    since_sent.is_none_or(|since| since >= PULSE_RESEND_AFTER) || should_emit_pulse(prev, next)
}

/// Returns `true` when `next` changes any status-bar display metric, sensor
/// visibility/pressure state, or governor refusal / notice state relative to
/// `prev`, so a change, a refusal notice or forced visibility goes at once.
/// A tick that changes none of them is not silent for good:
/// [`should_send_pulse`] still sends it once [`PULSE_RESEND_AFTER`] has passed.
pub fn should_emit_pulse(prev: Option<&HostLoadPulse>, next: &HostLoadPulse) -> bool {
    let Some(prev) = prev else {
        return true;
    };

    if prev.enabled != next.enabled
        || prev.state != next.state
        || prev.role != next.role
        || prev.pressure != next.pressure
        || prev.level != next.level
        || prev.compressor_thrash != next.compressor_thrash
        || prev.power != next.power
        || prev.thermal != next.thermal
    {
        return true;
    }

    let pg = &prev.governor;
    let ng = &next.governor;
    if pg.admit != ng.admit
        || pg.shed_background != ng.shed_background
        || pg.shed_reactive != ng.shed_reactive
        || pg.binding != ng.binding
        || pg.notice != ng.notice
        || pg.overridden != ng.overridden
        || pg.largest_foreign != ng.largest_foreign
    {
        return true;
    }
    if (!ng.admit || ng.notice || !pg.admit || pg.notice) && pg.refusing_for_s != ng.refusing_for_s
    {
        return true;
    }

    if rounded_f64_key(prev.cpu_pct, 1.0) != rounded_f64_key(next.cpu_pct, 1.0)
        || rounded_f64_key(prev.load_per_core, 10.0) != rounded_f64_key(next.load_per_core, 10.0)
        || rounded_f64_key(prev.gpu_pct, 1.0) != rounded_f64_key(next.gpu_pct, 1.0)
        || rounded_f64_key(prev.thermal_temp_c, 1.0) != rounded_f64_key(next.thermal_temp_c, 1.0)
    {
        return true;
    }

    if compact_size_key(prev.mem_used_bytes) != compact_size_key(next.mem_used_bytes)
        || ratio_pct_key(prev.mem_used_bytes, prev.mem_total_bytes)
            != ratio_pct_key(next.mem_used_bytes, next.mem_total_bytes)
        || mem_severity_bucket(prev.mem_used_bytes, prev.mem_total_bytes)
            != mem_severity_bucket(next.mem_used_bytes, next.mem_total_bytes)
    {
        return true;
    }

    if compact_size_key(prev.disk_free_bytes) != compact_size_key(next.disk_free_bytes)
        || disk_severity_bucket(prev.disk_free_bytes, prev.disk_total_bytes)
            != disk_severity_bucket(next.disk_free_bytes, next.disk_total_bytes)
    {
        return true;
    }

    false
}

/// Predicate checking whether active managed runs, builds, or launched agents are running.
pub type ActiveWorkCheck = Box<dyn Fn(Option<&ProcView>) -> bool + Send>;

/// Test seam factory supplying a deterministic [`Sensor`].
#[cfg(test)]
pub type SensorFactory = Box<dyn Fn(&Path) -> Box<dyn Sensor> + Send>;

/// How to run one sampler.
pub struct SamplerOptions {
    /// The per-user config directory the snapshot and its lock live in.
    pub dir: PathBuf,
    pub cadence: Duration,
    /// `host_load.enabled`, read once per tick.
    pub enabled: Box<dyn Fn() -> bool + Send>,
    /// `host_load.govern_launches`, read once per tick: whether severe
    /// pressure refuses agent launches.
    pub govern_launches: Box<dyn Fn() -> bool + Send>,
    /// `host_load_profile`, read once per tick: the tier the user asked for.
    pub profile_choice: Box<dyn Fn() -> ProfileChoice + Send>,
    /// Each input's mode and thresholds, read once per tick like
    /// `govern_launches`.
    pub thresholds: Box<dyn Fn() -> super::Thresholds + Send>,
    /// Called after every tick with that tick's pulse.
    pub on_tick: Option<Box<dyn Fn(HostLoadPulse) + Send>>,
    /// Begins the App Nap opt-out; dropping what it returns ends it. A seam so
    /// the begin/end transitions can be observed without a real activity.
    pub begin_activity: Box<dyn Fn() -> Result<Box<dyn Send>, String> + Send>,
    /// Opens where the pre-crash trace is written, on the trace thread. A seam
    /// so a test can make the write block.
    pub trace_opener: trace::TraceOpener,
    /// The exec-latency reading, read once per tick and put on the governor's
    /// input. Unsupported unless [`start_app`] starts the probe, so a sampler
    /// started by a test or the soak never spawns a child of its own.
    pub exec_latency: Box<dyn Fn() -> Reading<super::exec_probe::ExecLatency> + Send>,
    /// Notifies [`super::exec_probe::ExecProbe`] whether load is escalated
    /// (`tier != Tier::Clear` or tick overrun). `None` in tests unless wired.
    pub exec_probe_escalated: Option<Box<dyn Fn(bool) + Send>>,
    /// Sleep cadence when the app is hibernated and idle.
    pub hibernated_cadence: Duration,
    /// Sleep cadence when the app is hibernated (hidden) with calm active work
    /// and a clear governor verdict.
    pub calm_active_cadence: Duration,
    /// Whether the main WebView is hibernated. Defaults to `APP_HIBERNATED`.
    pub hibernated: Box<dyn Fn() -> bool + Send>,
    /// Whether Keep Awake is currently active, keeping App Nap disabled and
    /// cadence unstretched even if the main WebView is hibernated.
    pub awake_active: Box<dyn Fn() -> bool + Send>,
    /// Whether active managed runs, builds, or launched agents are running.
    pub active_work: ActiveWorkCheck,
    /// Whether a launch-burst wake window is currently active, holding the
    /// sampler at normal cadence during startup. Defaults to `false` in
    /// [`SamplerOptions::new`] so isolated test samplers are not affected by
    /// parallel `governor::admit` calls; [`start_app`] wires it to the global
    /// atomic deadline updated by [`notify_launch_burst`].
    pub launch_burst: Box<dyn Fn() -> bool + Send>,
    /// How long lease-directory mtime changes hold the sampler in normal
    /// cadence. Defaults to [`LAUNCH_BURST_WAKE_WINDOW`].
    pub(crate) launch_burst_window: Duration,
    /// Test seam to supply a deterministic [`Sensor`] (e.g. [`super::sensor::ReplaySensor`])
    /// so hibernation/App Nap tests do not depend on the live host's current VM pressure.
    #[cfg(test)]
    pub sensor_factory: Option<SensorFactory>,
    /// Test seam to override `snap.platform` (e.g. [`Platform::Governed`]) so
    /// governor escalation tests run deterministically on Linux (`Platform::Advise`).
    #[cfg(test)]
    pub platform_override: Option<Platform>,
    /// Test seam: the lease watcher is set but never heard from.
    #[cfg(all(test, unix))]
    pub lease_watch_deaf: bool,
    /// Whether each tick also feeds the WebContent footprint ring. Only
    /// [`start_app`] turns it on: the ring is process-wide, so a sampler a
    /// test starts must not write to it.
    pub watch_webcontent: bool,
    /// Makes the pressure relief (`sysload::relief`) this sampler ticks while
    /// it holds the writer election. `None` (the default) is no relief: a
    /// sampler a test or the soak starts must never stop or slow the agents
    /// running on the machine. Only [`start_app`] sets it.
    pub(crate) relief: Option<Box<dyn Fn() -> super::relief::Relief + Send>>,
}

impl SamplerOptions {
    pub fn new(dir: PathBuf) -> Self {
        let lease_dir = dir.clone();
        Self {
            dir,
            cadence: Duration::from_millis(CADENCE_MS),
            enabled: Box::new(|| true),
            govern_launches: Box::new(|| true),
            profile_choice: Box::new(|| ProfileChoice::Auto),
            thresholds: Box::new(super::Thresholds::default),
            on_tick: None,
            begin_activity: Box::new(|| {
                super::probe::Activity::begin("Waylode host-load sampler")
                    .map(|activity| Box::new(activity) as Box<dyn Send>)
            }),
            trace_opener: trace::file_opener(),
            exec_latency: Box::new(Reading::default),
            exec_probe_escalated: None,
            hibernated_cadence: Duration::from_millis(HIBERNATED_CADENCE_MS),
            calm_active_cadence: Duration::from_millis(CALM_ACTIVE_CADENCE_MS),
            hibernated: Box::new(|| APP_HIBERNATED.load(Ordering::Acquire)),
            awake_active: Box::new(crate::desktop::awake::is_session_active),
            active_work: Box::new(move |procs| active_work_present(&lease_dir, procs)),
            launch_burst: Box::new(|| false),
            launch_burst_window: LAUNCH_BURST_WAKE_WINDOW,
            #[cfg(test)]
            sensor_factory: None,
            #[cfg(test)]
            platform_override: None,
            #[cfg(all(test, unix))]
            lease_watch_deaf: false,
            watch_webcontent: false,
            relief: None,
        }
    }
}

/// The App Nap opt-out, held exactly while the sensor is switched on.
#[derive(Default)]
struct ActivityHold {
    held: Option<Box<dyn Send>>,
    /// Whether the last tick saw the sensor on. The request is made on a
    /// change, not every tick, so a refusal is recorded once and not retried
    /// at the cadence.
    engaged: bool,
    failure: Option<String>,
}

impl ActivityHold {
    /// Follows `enabled`: begins the activity on the tick it turns on and ends
    /// it on the tick it turns off. Returns the standing problem, if the OS
    /// refused the last request.
    fn follow(
        &mut self,
        enabled: bool,
        begin: &dyn Fn() -> Result<Box<dyn Send>, String>,
    ) -> Option<&str> {
        if enabled != self.engaged {
            self.engaged = enabled;
            self.held = None;
            self.failure = None;
            if enabled {
                match begin() {
                    Ok(activity) => self.held = Some(activity),
                    Err(why) => self.failure = Some(format!("App Nap activity: {why}")),
                }
            }
        }
        self.failure.as_deref()
    }
}

struct Shared {
    dir: PathBuf,
    status: Mutex<Option<HostLoadStatus>>,
    /// Bounded 60-sample ring buffer of recent pulses for on-demand reads.
    history: Mutex<VecDeque<HostLoadPulse>>,
    /// Read once when the sampler starts; refreshed when the trace rotates.
    previous_boot: Mutex<Option<PreviousBoot>>,
    /// This sampler's governor. Only the app's is registered for the rest
    /// of the process to ask (`governor::report`).
    governor: Arc<Mutex<Governor>>,
    stop: AtomicBool,
}

/// A running sampler. Dropping it does not stop the thread; [`StopHandle::stop`]
/// does, and waits for it.
pub struct StopHandle {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The exec probe `start_app` started, stopped with the sampler.
    probe: Option<super::exec_probe::ExecProbe>,
}

impl StopHandle {
    pub fn stop(mut self) {
        if let Some(probe) = self.probe.take() {
            probe.stop();
        }
        self.shared.stop.store(true, Ordering::Release);
        notify_wake();
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }

    /// The latest status this sampler left.
    pub fn status(&self) -> Option<HostLoadStatus> {
        self.shared
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Recent bounded pulse history collected by this sampler.
    pub fn history(&self) -> Vec<HostLoadPulse> {
        self.shared
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }
}

/// The app's own sampler, whose status [`status`] serves.
#[cfg(not(test))]
static APP_SAMPLER: OnceLock<Arc<Shared>> = OnceLock::new();

#[cfg(test)]
static APP_SAMPLER: Mutex<Option<(std::thread::ThreadId, Arc<Shared>)>> = Mutex::new(None);

#[cfg(not(test))]
fn app_sampler() -> Option<Arc<Shared>> {
    APP_SAMPLER.get().cloned()
}

#[cfg(test)]
fn app_sampler() -> Option<Arc<Shared>> {
    let slot = APP_SAMPLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    slot.as_ref()
        .filter(|(tid, _)| *tid == std::thread::current().id())
        .map(|(_, shared)| Arc::clone(shared))
}

#[cfg(not(test))]
fn set_app_sampler(shared: Arc<Shared>) -> bool {
    APP_SAMPLER.set(shared).is_ok()
}

#[cfg(test)]
fn set_app_sampler(shared: Arc<Shared>) -> bool {
    let mut slot = APP_SAMPLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_some() {
        return false;
    }
    *slot = Some((std::thread::current().id(), shared));
    true
}

#[cfg(test)]
struct AppSamplerTestGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

#[cfg(test)]
impl Drop for AppSamplerTestGuard {
    fn drop(&mut self) {
        let mut slot = APP_SAMPLER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = None;
        governor::clear_app_for_test();
    }
}

#[cfg(test)]
fn lock_app_sampler_for_test() -> AppSamplerTestGuard {
    static LOCK: Mutex<()> = Mutex::new(());
    let guard = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut slot = APP_SAMPLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = None;
    governor::clear_app_for_test();
    AppSamplerTestGuard(guard)
}

/// Starts the app's sampler: the one [`status`] reports. Called once, from
/// `lib.rs::run`; a second call is refused rather than starting a second
/// writer candidate in the same process.
pub fn start_app(mut options: SamplerOptions) -> Result<StopHandle, String> {
    // The probe belongs to the app's sampler only: it spawns a child every
    // 15 s, which a sampler started by a test or a second process must not.
    let probe = super::exec_probe::start();
    options.watch_webcontent = true;
    options.launch_burst = Box::new(launch_burst_active);
    let relief_dir = options.dir.clone();
    options.relief = Some(Box::new(move || {
        super::relief::Relief::os(relief_dir.clone())
    }));
    if let Some(probe) = &probe {
        options.exec_latency = Box::new(probe.reader());
        options.exec_probe_escalated = Some(Box::new(probe.escalator()));
    }
    let mut handle = match start(options) {
        Ok(handle) => handle,
        Err(error) => {
            if let Some(probe) = probe {
                probe.stop();
            }
            return Err(error);
        }
    };
    handle.probe = probe;
    if !set_app_sampler(handle.shared.clone())
        || !governor::register_app(handle.shared.governor.clone())
    {
        handle.stop();
        return Err("the app's host-load sampler is already running".into());
    }
    Ok(handle)
}

/// Starts a sampler thread that [`status`] does not report: what the tests,
/// the soak and the benchmark run.
pub fn start(options: SamplerOptions) -> Result<StopHandle, String> {
    if Platform::current() == Platform::Unavailable {
        return Err("no host-load sensor on this platform".into());
    }
    let shared = Arc::new(Shared {
        dir: options.dir.clone(),
        status: Mutex::new(None),
        history: Mutex::new(VecDeque::with_capacity(MAX_PULSE_HISTORY)),
        previous_boot: Mutex::new(None),
        governor: Arc::new(Mutex::new(Governor::default())),
        stop: AtomicBool::new(false),
    });
    let worker = shared.clone();
    // Restarted after a panic: the body rebuilds its sensor, scanner and
    // writer election from `options`, and a sampler that keeps panicking
    // stops visibly (Diagnostics) instead of leaving the last pulse standing.
    let thread = crate::supervisor::spawn_service_with(
        SUBSYSTEM,
        crate::supervisor::Policy::RESTART,
        move || run(&worker, &options),
    )
    .map_err(|e| format!("could not start the host-load sampler: {e}"))?;
    Ok(StopHandle {
        shared,
        thread: Some(thread),
        probe: None,
    })
}

/// Host load as this process can see it: the app's sampler's latest status,
/// or — in a process that does not sample — what the snapshot says.
pub fn status() -> HostLoadStatus {
    if let Some(shared) = app_sampler() {
        if let Some(status) = shared
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            // Aged to now, not to the tick that stored it: a sampler that
            // stopped ticking must not leave a fresh-looking verdict.
            // The profile is re-derived from the stored choice too: a change in
            // Settings must reach the page on its next read, not after the
            // sampler's next tick.
            return HostLoadStatus {
                governor: governor::report(),
                profile: current_profile(stored_profile_choice()),
                previous_boot: shared
                    .previous_boot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone(),
                ..status
            };
        }
        return reader_status(
            &shared.dir,
            Role::Reader,
            Vec::new(),
            TickStats::default(),
            stored_profile_choice(),
        );
    }
    match crate::path_layout::state_dir() {
        Some(dir) => reader_status_with_fallback(
            &dir,
            legacy_host_load_dir(&dir).as_deref(),
            Role::NotSampling,
            Vec::new(),
            TickStats::default(),
            stored_profile_choice(),
        ),
        None => HostLoadStatus {
            platform: Platform::current(),
            role: Role::NotSampling,
            sensor: SensorReport {
                state: SensorState::Dead,
                age_ms: None,
                level: None,
                enabled: None,
                reason: Some("no per-user config directory (HOME / APPDATA unset)".into()),
            },
            pressure: PressureInput::Unavailable,
            governor: governor::report(),
            profile: current_profile(stored_profile_choice()),
            snapshot_path: None,
            writer: None,
            writer_is_self: false,
            snapshot: None,
            procs: None,
            tick: TickStats::default(),
            problems: Vec::new(),
            previous_boot: None,
        },
    }
}

/// Recent bounded pulse history from the app's sampler, fetched on demand when
/// the host-load popover opens or Health mounts.
pub fn history() -> Vec<HostLoadPulse> {
    if let Some(shared) = app_sampler() {
        return shared
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect();
    }
    Vec::new()
}

/// The user's `host_load_profile`, as stored.
fn stored_profile_choice() -> ProfileChoice {
    crate::tool_config::host_load_settings().profile
}

/// What this machine can afford GitPulse to hold: its installed memory under
/// the stored `host_load_profile`. Like [`governor::shed`], it answers in
/// every process, sampling or not: installed memory is read from the
/// operating system directly, so the "Measure memory pressure" switch and the
/// sampler's first tick do not change it. `memory_unreadable` means that read
/// itself failed.
pub fn profile() -> ResourceProfile {
    current_profile(stored_profile_choice())
}

/// Legacy `GitPulse/` directory for read-only `host-load.v1` fallback when
/// `Waylode/host-load.v1` is absent or dead/stale while legacy `GitPulse.app` /
/// `GitPulse-Labs.app` is still the live sampler. Disabled in tests and under
/// explicit config env overrides so tests stay hermetic.
fn legacy_host_load_dir(primary: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    {
        let _ = primary;
        None
    }
    #[cfg(not(test))]
    {
        if crate::path_layout::any_override_active() {
            return None;
        }
        crate::tool_config::legacy_config_dir().filter(|dir| dir != primary)
    }
}

fn reader_status_with_fallback(
    primary: &Path,
    legacy: Option<&Path>,
    role: Role,
    problems: Vec<String>,
    tick: TickStats,
    choice: ProfileChoice,
) -> HostLoadStatus {
    let primary_status = reader_status(primary, role, problems.clone(), tick, choice);
    if primary_status.sensor.state.governs() {
        return primary_status;
    }
    if let Some(legacy_dir) = legacy.filter(|d| *d != primary && d.is_dir()) {
        let legacy_status = reader_status(legacy_dir, role, problems, tick, choice);
        if legacy_status.sensor.state.governs()
            || (primary_status.snapshot.is_none() && legacy_status.snapshot.is_some())
        {
            return legacy_status;
        }
    }
    primary_status
}

fn reader_status(
    dir: &Path,
    role: Role,
    problems: Vec<String>,
    tick: TickStats,
    choice: ProfileChoice,
) -> HostLoadStatus {
    let path = dir.join(snapshot::SNAPSHOT_FILE_NAME);
    let (sensor, snap) = snapshot::report(&path, Clock::now());
    let role = if Platform::current() == Platform::Unavailable {
        Role::Unsupported
    } else {
        role
    };
    HostLoadStatus {
        platform: Platform::current(),
        role,
        pressure: PressureInput::of(&sensor),
        governor: governor::report_beside(&sensor, snap.as_ref()),
        profile: current_profile(choice),
        sensor,
        snapshot_path: Some(path.to_string_lossy().into_owned()),
        writer: snap.as_ref().map(|s| s.writer.clone()),
        writer_is_self: false,
        snapshot: snap,
        procs: None,
        tick,
        problems,
        previous_boot: None,
    }
}

fn own_identity() -> WriterIdentity {
    let pid = std::process::id();
    WriterIdentity {
        pid,
        start_us: i32::try_from(pid)
            .ok()
            .and_then(super::procscan::probe_one)
            .map_or(0, |f| f.start_us),
        version: env!("CARGO_PKG_VERSION").to_string(),
        path: std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

/// Fills a snapshot's readings from one tick's host sample and scan.
fn fill(
    snap: &mut Snapshot,
    sensor: &mut dyn Sensor,
    trend: &mut CompressorTrend,
    view: &ProcView,
) {
    snap.host = sensor.sample();
    let (delta, thrash) = trend.observe(snap.host.compressor);
    snap.compressor_delta = delta;
    snap.compressor_thrash = thrash;
    if view.ok {
        snap.processes = Reading::Value(view.processes);
        snap.unreadable_processes = view.unreadable;
        snap.claude = Reading::Value(view.claude);
        snap.codex = Reading::Value(view.codex);
    }
    snap.launched_footprint = view.launched_footprint;
    snap.observed_footprint = view.observed_footprint;
    snap.largest_foreign = view.largest_foreign;
    snap.launched_write_rate = view.launched_write_rate;
    snap.max_tree_write_rate = view.max_tree_write_rate;
    snap.memguard_present = view.memguard.present;
    snap.memguard_warn = view.memguard.warn;
    snap.memguard_pid = view
        .memguard
        .pid
        .and_then(|p| u32::try_from(p).ok())
        .unwrap_or(0);
    snap.orphans = u32::try_from(view.orphans.len()).unwrap_or(u32::MAX);
}

/// What tells one published sample from another: the writer's boot, its
/// sequence number and when it wrote.
type SampleKey = (u64, u64, u64);

/// Whether `snapshot` is a sample the governor has not counted yet, noting it
/// in `last` when it is. A reader ticks on its own clock and rereads its
/// writer's last record until the next one lands; counting each reread as a
/// sample would let one reading from a stalled writer trip the hysteresis.
/// No snapshot is never a new sample: there is nothing to count.
fn new_sample(last: &mut Option<SampleKey>, snapshot: Option<&Snapshot>) -> bool {
    let Some(snapshot) = snapshot else {
        return false;
    };
    let key = (
        snapshot.written.boot_id,
        snapshot.seq,
        snapshot.written.mono_ns,
    );
    if *last == Some(key) {
        return false;
    }
    *last = Some(key);
    true
}

/// The supervised thread's name and its Diagnostics subsystem.
const SUBSYSTEM: &str = "host-load-sampler";

fn run(shared: &Shared, options: &SamplerOptions) {
    let mut problems = Vec::new();
    if let Err(why) = super::probe::set_user_initiated_qos() {
        problems.push(format!("QoS: {why}"));
    }
    let mut activity = ActivityHold::default();
    #[cfg(test)]
    let mut sensor: Box<dyn Sensor> = match &options.sensor_factory {
        Some(make) => make(&options.dir),
        None => Box::new(OsSensor::new(&options.dir)),
    };
    #[cfg(not(test))]
    let mut sensor = OsSensor::new(&options.dir);
    let mut scanner = Scanner::os();
    let mut relief = options.relief.as_ref().map(|make| make());
    let me_pid = i32::try_from(std::process::id()).unwrap_or(-1);
    let mut trend = CompressorTrend::default();
    // The free-space history behind the disk fill rate. Only the writer keeps
    // one; its rate rides in the snapshot for everyone else.
    let mut fill_tracker = FillTracker::default();
    let mut writer: Option<Writer> = None;
    let identity = own_identity();
    let cadence = options.cadence.max(Duration::from_millis(10));
    let hibernated_cadence = options.hibernated_cadence.max(cadence);
    let default_cadence = Duration::from_millis(CADENCE_MS);
    let default_calm = Duration::from_millis(CALM_ACTIVE_CADENCE_MS);
    let calm_active_cadence =
        if cadence < default_cadence && options.calm_active_cadence == default_calm {
            let ratio = u32::try_from((CALM_ACTIVE_CADENCE_MS / CADENCE_MS).max(1)).unwrap_or(3);
            cadence.saturating_mul(ratio)
        } else {
            options.calm_active_cadence.max(cadence)
        };
    let mut origin = Instant::now();
    let cpu_origin = super::probe::thread_cpu_ns();
    let mut slot: u64 = 0;
    let mut was_hibernated_idle = false;
    let mut last_governor_clear = true;
    let mut tick = TickStats::default();
    let mut last_sample = None;
    // The governor's held verdict after the last tick's count, for the next
    // record to carry; pending until there has been a count.
    let mut held_verdict: Reading<PublishedVerdict> = Reading::Unavailable(Why::NotYet);
    // The pre-crash trace: opened only once this process holds the writer
    // election, so a reader process never appends.
    // The ring is written on its own thread; the tick only hands a record to a
    // one-slot feed, which drops and counts rather than wait.
    let mut trace_feed: Option<TraceFeed> = None;
    let mut trace_problem: Option<String> = None;
    let mut drops_seen: u64 = 0;
    let mut last_drop: Option<Instant> = None;
    let mut last_webcontent: Option<Instant> = None;
    let mut last_lease_mtime = lease_dir_mtime(&shared.dir);
    let mut lease_burst_until: Option<Instant> = None;
    let mut lease_watch = LeaseWatch::new(&shared.dir);
    #[cfg(all(test, unix))]
    {
        lease_watch.deaf = options.lease_watch_deaf;
    }
    let mut last_history_reader_seq: Option<u64> = None;
    *shared
        .previous_boot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = trace::previous_boot(&shared.dir);

    while !shared.stop.load(Ordering::Acquire) {
        let began = Instant::now();
        let wake_gen = *wake_signal()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let current_lease_mtime = lease_dir_mtime(&shared.dir);
        if current_lease_mtime != last_lease_mtime {
            last_lease_mtime = current_lease_mtime;
            lease_burst_until = Some(Instant::now() + options.launch_burst_window);
        }
        let tick_launch_burst = (options.launch_burst)()
            || lease_burst_until.is_some_and(|until| Instant::now() < until);
        let mut tick_problems = problems.clone();
        let enabled = (options.enabled)();
        let awake_active = (options.awake_active)();
        let hibernated_requested = (options.hibernated)() && !awake_active;
        let mut activity_checked = false;
        if awake_active || !enabled || !hibernated_requested {
            tick_problems.extend(
                activity
                    .follow(enabled || awake_active, options.begin_activity.as_ref())
                    .map(str::to_string),
            );
            activity_checked = true;
        }
        if writer.is_none() {
            match Writer::elect(&shared.dir) {
                Ok(elected) => writer = elected,
                Err(why) => tick_problems.push(format!("election: {why}")),
            }
        }
        if writer.is_some() && trace_feed.is_none() {
            // The feed's thread opens the ring (which moves one written under
            // another boot to `host-load-trace.prev.v1`), so the open never
            // runs on this tick.
            match TraceFeed::start(
                options.trace_opener.clone(),
                shared.dir.clone(),
                Clock::now().boot_id,
            ) {
                Ok(started) => trace_feed = Some(started),
                Err(why) => trace_problem = Some(format!("trace: {why}")),
            }
        }
        if let Some(feed) = &trace_feed {
            // The previous boot is read once the thread has rotated the ring.
            if feed.take_opened() {
                *shared
                    .previous_boot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    trace::previous_boot(&shared.dir);
            }
            trace_problem = feed.problem();
            let dropped = feed.dropped();
            if dropped > drops_seen {
                drops_seen = dropped;
                last_drop = Some(Instant::now());
            }
        }
        tick_problems.extend(trace_problem.clone());
        // The content processes' footprints, for the next one that is killed.
        // Off with host-load sampling, and only in the app's own sampler.
        if enabled
            && options.watch_webcontent
            && last_webcontent.is_none_or(|at| at.elapsed() >= super::webcontent::SAMPLE_EVERY)
        {
            last_webcontent = Some(Instant::now());
            super::webcontent::sample_now();
        }
        if let Some(at) = last_drop.filter(|at| at.elapsed() < DROP_NOTICE) {
            tick_problems.push(format!(
                "trace: {drops_seen} reading(s) dropped while the trace write was blocked or failing (last {} s ago); the ring has a gap",
                at.elapsed().as_secs()
            ));
        }
        let tick_active_work;
        let status = match writer.as_mut() {
            Some(w) => {
                let mut snap = Snapshot::empty(Clock::now(), identity.clone(), enabled);
                #[cfg(test)]
                if let Some(platform) = options.platform_override {
                    snap.platform = platform;
                }
                let mut procs = None;
                if enabled {
                    let view = scanner.scan(&ScanContext::here());
                    #[cfg(test)]
                    fill(&mut snap, sensor.as_mut(), &mut trend, &view);
                    #[cfg(not(test))]
                    fill(&mut snap, &mut sensor, &mut trend, &view);
                    let at_ms = snap.written.mono_ns / 1_000_000;
                    fill_tracker.observe(snap.written.boot_id, at_ms, snap.host.free_disk);
                    let rates = fill_tracker.rates(at_ms);
                    snap.disk_fill_rate = rates.quick;
                    snap.disk_fill_sustained = rates.sustained;
                    procs = Some(view);
                } else {
                    // Off is not calm: the next run starts its probe delta,
                    // thrash count and free-space history from nothing rather
                    // than from samples hours old.
                    sensor.reset();
                    trend = CompressorTrend::default();
                    fill_tracker.reset();
                    // Said as what it is: not an older build, not a calm disk.
                    snap.disk_fill_rate = Reading::Unavailable(Why::Disabled);
                    snap.disk_fill_sustained = Reading::Unavailable(Why::Disabled);
                }
                let active_work = (options.active_work)(procs.as_ref());
                tick_active_work = active_work;
                let mode = sleep_mode(
                    hibernated_requested,
                    active_work,
                    awake_active,
                    last_governor_clear,
                    tick_launch_burst,
                );
                let nap_allowed = mode != SleepMode::Normal;
                if !activity_checked {
                    tick_problems.extend(
                        activity
                            .follow(
                                (enabled && !nap_allowed) || awake_active,
                                options.begin_activity.as_ref(),
                            )
                            .map(str::to_string),
                    );
                }
                let tick_cadence = mode.cadence(cadence, calm_active_cadence, hibernated_cadence);
                snap.tick = tick;
                snap.cadence_ms = u32::try_from(tick_cadence.as_millis()).unwrap_or(u32::MAX);
                // The verdict the previous tick's count produced (pending on
                // the first): the record is published before this tick's
                // sample is counted.
                snap.verdict = if enabled {
                    held_verdict
                } else {
                    Reading::Unavailable(Why::Disabled)
                };
                if let Err(why) = w.publish(&snap) {
                    tick_problems.push(format!("publish: {why}"));
                }
                let mut status = reader_status(
                    &shared.dir,
                    Role::Writer,
                    tick_problems,
                    tick,
                    (options.profile_choice)(),
                );
                status.writer_is_self = true;
                status.snapshot_path = Some(w.path().to_string_lossy().into_owned());
                status.procs = procs;
                status
            }
            None => {
                let active_work = (options.active_work)(None);
                tick_active_work = active_work;
                let mode = sleep_mode(
                    hibernated_requested,
                    active_work,
                    awake_active,
                    last_governor_clear,
                    tick_launch_burst,
                );
                let nap_allowed = mode != SleepMode::Normal;
                if !activity_checked {
                    tick_problems.extend(
                        activity
                            .follow(
                                (enabled && !nap_allowed) || awake_active,
                                options.begin_activity.as_ref(),
                            )
                            .map(str::to_string),
                    );
                }
                reader_status(
                    &shared.dir,
                    Role::Reader,
                    tick_problems,
                    tick,
                    (options.profile_choice)(),
                )
            }
        };

        let govern_launches = (options.govern_launches)();
        let thresholds = (options.thresholds)();
        let mut status = status;
        let mut relief_input = None;
        {
            let mut governor = shared
                .governor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut input = Input::from_report(
                &status.sensor,
                status.snapshot.as_ref(),
                govern_launches,
                thresholds,
            );
            // Measured in this process, so it is not in the snapshot.
            input.readings.exec_latency = (options.exec_latency)();
            if relief.is_some() && writer.is_some() {
                relief_input = Some(input.clone());
            }
            let observation = if new_sample(&mut last_sample, status.snapshot.as_ref()) {
                governor.observe(Instant::now(), input)
            } else {
                governor.observe_repeat(Instant::now(), input)
            };
            if observation.notice_raised {
                log::warn!(
                    target: "host_load",
                    "refusing agent launches for {} min under host load: {}",
                    governor::REFUSAL_NOTICE_AFTER.as_secs() / 60,
                    observation.verdict.message
                );
            }
            status.governor = governor.report(Instant::now());
            held_verdict = if enabled {
                Reading::Value(PublishedVerdict::of(&status.governor.verdict))
            } else {
                Reading::Unavailable(Why::NotYet)
            };
        }

        // The pressure relief: on the elected writer's tick, from the scan this
        // tick just made, with no Manvi, spawn gate or subprocess. It reads the
        // memory inputs itself, so the governor's hysteresis does not decide
        // for it.
        if let (Some(relief), Some(input)) = (relief.as_mut(), relief_input.as_ref()) {
            relief.recover();
            // Whether the build-lease board is refusing new builds under the
            // verdict this tick published: what lets a build that holds a
            // slot be frozen, and sets it going the tick it is not.
            let refuses = held_verdict.value().is_some_and(|verdict| {
                super::lease::capacity(1, &super::lease::Load::Verdict(verdict)).refuses
            });
            relief.tick(Instant::now(), input, refuses, &|| {
                scanner.relief_table(me_pid)
            });
        }

        // One record every fifth tick (10 s), from the elected writer only.
        // A write that fails is a problem in Health, not a silent gap.
        if trace::due(writer.is_some(), enabled, tick.ticks + 1) {
            if let (Some(feed), Some(snapshot)) = (trace_feed.as_ref(), status.snapshot.as_ref()) {
                let verdict = &status.governor.verdict;
                // Dropped when the thread is still writing the last one; the
                // feed counts it and the next record that lands says so.
                feed.offer(TraceRecord::of(
                    snapshot,
                    verdict.tier,
                    verdict.binding,
                    verdict.admit,
                ));
            }
        }

        let took = began.elapsed();
        tick.ticks += 1;
        tick.last_us = u32::try_from(took.as_micros()).unwrap_or(u32::MAX);
        tick.max_us = tick.max_us.max(tick.last_us);
        let tick_overran = took > cadence;
        if tick_overran {
            tick.overruns += 1;
        }
        if let (Some(origin), Some(now)) = (cpu_origin, super::probe::thread_cpu_ns()) {
            tick.cpu_ns = now.saturating_sub(origin);
        }
        let governor_clear = status.governor.verdict.tier == super::governor::Tier::Clear
            && status.governor.verdict.admit
            && !status.governor.verdict.shed.background
            && !status.governor.verdict.shed.reactive;
        last_governor_clear = governor_clear;
        let exec_escalated = enabled
            && (status.governor.verdict.tier != super::governor::Tier::Clear || tick_overran);
        if let Some(set_escalated) = &options.exec_probe_escalated {
            set_escalated(exec_escalated);
        }
        let pulse = pulse_of(&status);
        *shared
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(HostLoadStatus { tick, ..status });
        {
            let mut ring = shared
                .history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            push_pulse_history(&mut ring, &mut last_history_reader_seq, pulse);
        }
        if let Some(on_tick) = &options.on_tick {
            on_tick(pulse);
        }
        // A restarted sampler is healthy again once a tick completes; the
        // supervisor clears its record only when the body returns.
        crate::supervisor::note_recovered(SUBSYSTEM);

        let post_launch_burst = (options.launch_burst)()
            || lease_burst_until.is_some_and(|until| Instant::now() < until);
        let post_mode = sleep_mode(
            hibernated_requested,
            tick_active_work,
            awake_active,
            governor_clear,
            post_launch_burst,
        );
        let nap_sleep = post_mode != SleepMode::Normal;
        if !nap_sleep && (enabled || awake_active) && !activity.engaged {
            let _ = activity.follow(true, options.begin_activity.as_ref());
        }

        if nap_sleep {
            was_hibernated_idle = true;
            let sleep_cadence = post_mode.cadence(cadence, calm_active_cadence, hibernated_cadence);
            let deadline = Instant::now() + sleep_cadence;
            loop {
                // Watch, then read, both before the wake mutex is taken: no
                // change falls between the two, and no file system call ever
                // holds up a signal.
                let look_again = lease_watch.arm();
                let current_lease_mtime = lease_dir_mtime(&shared.dir);
                if current_lease_mtime != last_lease_mtime {
                    last_lease_mtime = current_lease_mtime;
                    lease_burst_until = Some(Instant::now() + options.launch_burst_window);
                    break;
                }
                let next_check = deadline.min(Instant::now() + look_again);
                let (lock, cvar) = wake_signal();
                let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
                // Every reason to wake is asked again under the mutex: a signal
                // sent during the lease check has already moved `wake_gen` on.
                let sleep_on = loop {
                    let asleep = !shared.stop.load(Ordering::Acquire)
                        && *guard == wake_gen
                        && !(options.launch_burst)()
                        && (post_mode == SleepMode::VisibleIdle || (options.hibernated)())
                        && !(options.awake_active)();
                    let now = Instant::now();
                    if !asleep || now >= deadline {
                        break false;
                    }
                    if now >= next_check || lease_watch.stirred() {
                        break true;
                    }
                    let (next_guard, _) = cvar
                        .wait_timeout(guard, next_check - now)
                        .unwrap_or_else(PoisonError::into_inner);
                    guard = next_guard;
                };
                if !sleep_on {
                    break;
                }
            }
            origin = Instant::now();
            slot = 0;
        } else {
            if was_hibernated_idle {
                origin = Instant::now();
                slot = 0;
                was_hibernated_idle = false;
            }
            // The next slot on the fixed grid. Waking later than one whole
            // cadence past it means slots went by with no tick: those are missed.
            slot += 1;
            let mut next = origin + cadence * u32::try_from(slot).unwrap_or(u32::MAX);
            let now = Instant::now();
            if now > next {
                let behind = (now - next).as_nanos() / cadence.as_nanos().max(1);
                let behind = u64::try_from(behind).unwrap_or(u64::MAX);
                tick.missed = tick.missed.saturating_add(behind);
                slot = slot.saturating_add(behind);
                next = origin + cadence * u32::try_from(slot).unwrap_or(u32::MAX);
            }
            let (lock, cvar) = wake_signal();
            let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            while !shared.stop.load(Ordering::Acquire) {
                let now = Instant::now();
                if now >= next {
                    break;
                }
                if !hibernated_requested && (options.hibernated)() && !(options.awake_active)() {
                    break;
                }
                let (next_guard, _) = cvar
                    .wait_timeout(guard, next - now)
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next_guard;
            }
        }
    }
    // Stopped: close the feed. The thread writes a record still in its slot;
    // a write blocked in the kernel is detached after `STOP_WAIT` rather than
    // held up, so stopping the sampler stays bounded.
    if let Some(mut feed) = trace_feed.take() {
        feed.stop(trace::STOP_WAIT);
    }
}

/// How long a dropped reading stays a line in the status after the last one.
const DROP_NOTICE: Duration = Duration::from_secs(60);

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader rereads its writer's last record until the next one lands:
    /// the reread is not a new sample, a new sequence or a new boot is.
    #[test]
    fn a_reread_record_is_not_a_new_sample() {
        let clock = |mono_ns, boot_id| Clock {
            wall_ms: 1_700_000_000_000,
            mono_ns,
            boot_id,
        };
        let record = |seq, mono_ns, boot_id| {
            let mut snap = Snapshot::empty(clock(mono_ns, boot_id), own_identity(), true);
            snap.seq = seq;
            snap
        };
        let mut last = None;
        assert!(!new_sample(&mut last, None), "no record, nothing to count");
        assert!(new_sample(&mut last, Some(&record(7, 100, 1))));
        assert!(!new_sample(&mut last, Some(&record(7, 100, 1))), "a reread");
        assert!(!new_sample(&mut last, Some(&record(7, 100, 1))), "a reread");
        assert!(new_sample(&mut last, Some(&record(8, 200, 1))));
        // A new writer that restarted its sequence, or a new boot.
        assert!(new_sample(&mut last, Some(&record(8, 300, 1))));
        assert!(new_sample(&mut last, Some(&record(8, 300, 2))));
    }

    /// The pulse's host-room readings: each is a value only when it was read,
    /// and load per core needs both the load and a non-zero core count.
    #[test]
    fn host_room_is_read_only_from_readings_that_exist() {
        use super::super::sensor::Cores;
        let unread = HostSample::default();
        assert_eq!(
            room_of(&unread),
            (None, None, None),
            "nothing read is nothing claimed"
        );

        let cores = |logical| Cores {
            logical,
            levels: 1,
            perf0: logical,
            perf1: 0,
        };
        let read = HostSample {
            load: Reading::Value([6.0, 4.0, 2.0]),
            cores: Reading::Value(cores(8)),
            power: Reading::Value(Power::Ac),
            thermal: Reading::Value(Thermal::Fair),
            ..HostSample::default()
        };
        assert_eq!(
            room_of(&read),
            (Some(Power::Ac), Some(Thermal::Fair), Some(0.75))
        );

        let no_cores = HostSample {
            cores: Reading::Value(cores(0)),
            ..read
        };
        assert_eq!(
            room_of(&no_cores).2,
            None,
            "a zero core count divides nothing"
        );
        let bad_load = HostSample {
            load: Reading::Value([f64::NAN, 0.0, 0.0]),
            ..read
        };
        assert_eq!(
            room_of(&bad_load).2,
            None,
            "a non-finite load is not a reading"
        );
        let battery = HostSample {
            power: Reading::Value(Power::Battery),
            ..read
        };
        assert_eq!(room_of(&battery).0, Some(Power::Battery));
    }

    #[test]
    fn pulse_carries_metrics_when_present_and_none_when_absent() {
        use super::super::sensor::{CpuUsage, GpuSample, MemorySample};
        let empty = HostLoadStatus {
            platform: Platform::Governed,
            role: Role::Writer,
            sensor: SensorReport {
                state: SensorState::Fresh,
                age_ms: Some(100),
                level: Some(Level::Normal),
                enabled: Some(true),
                reason: None,
            },
            pressure: PressureInput::Normal,
            governor: super::governor::report(),
            profile: super::super::profile::derive(
                Reading::Value(16 << 30),
                Some(8),
                ProfileChoice::Auto,
            ),
            snapshot_path: None,
            writer: None,
            writer_is_self: true,
            snapshot: None,
            procs: None,
            tick: TickStats::default(),
            problems: Vec::new(),
            previous_boot: None,
        };
        let empty_pulse = pulse_of(&empty);
        assert_eq!(empty_pulse.cpu_pct, None);
        assert_eq!(empty_pulse.gpu_pct, None);
        assert_eq!(empty_pulse.mem_used_bytes, None);
        assert_eq!(empty_pulse.mem_total_bytes, None);
        assert_eq!(empty_pulse.swap_used_bytes, None);
        assert_eq!(empty_pulse.thermal_temp_c, None);
        assert_eq!(empty_pulse.disk_free_bytes, None);
        assert_eq!(empty_pulse.disk_total_bytes, None);
        assert_eq!(empty_pulse.disk_write_rate, None);
        assert_eq!(empty_pulse.disk_fill_rate, None);

        let mut with_snap = empty;
        let mut snap = Snapshot::empty(
            Clock {
                wall_ms: 1,
                mono_ns: 1,
                boot_id: 1,
            },
            snapshot::WriterIdentity::default(),
            true,
        );
        snap.host.cpu_usage = Reading::Value(CpuUsage {
            total_pct: 37.5,
            user_pct: 25.0,
            system_pct: 12.5,
        });
        snap.host.gpu = Reading::Value(GpuSample {
            utilization_pct: 14.0,
            renderer_pct: Some(11.0),
            tiler_pct: None,
            memory_in_use: Some(512 << 20),
            memory_allocated: None,
        });
        snap.host.memory = Reading::Value(MemorySample {
            used_bytes: 28 << 30,
            app_bytes: Some(16 << 30),
            wired_bytes: Some(5 << 30),
            compressed_bytes: Some(7 << 30),
            cached_bytes: Some(10 << 30),
        });
        snap.host.memsize = Reading::Value(64 << 30);
        snap.host.swap_used = Reading::Value(2 << 30);
        snap.host.thermal_temp_c = Reading::Value(68.2);
        snap.host.free_disk = Reading::Value(220 << 30);
        snap.host.total_disk = Reading::Value(926 << 30);
        snap.launched_write_rate = Reading::Value(4 << 20);
        snap.disk_fill_rate = Reading::Value(128 << 20);
        with_snap.snapshot = Some(snap);

        let p = pulse_of(&with_snap);
        assert_eq!(p.cpu_pct, Some(37.5));
        assert_eq!(p.gpu_pct, Some(14.0));
        assert_eq!(p.mem_used_bytes, Some(28 << 30));
        assert_eq!(p.mem_total_bytes, Some(64 << 30));
        assert_eq!(p.swap_used_bytes, Some(2 << 30));
        assert_eq!(p.thermal_temp_c, Some(68.2));
        assert_eq!(p.disk_free_bytes, Some(220 << 30));
        assert_eq!(p.disk_total_bytes, Some(926 << 30));
        assert_eq!(p.disk_write_rate, Some(4 << 20));
        assert_eq!(p.disk_fill_rate, Some(128 << 20));
        assert_eq!(
            p.snapshot_seq,
            Some(with_snap.snapshot.as_ref().unwrap().seq)
        );
    }

    #[test]
    fn pulse_of_clears_live_scalars_when_disabled_or_non_governing() {
        use super::super::sensor::{Cores, CpuUsage, GpuSample, MemorySample};
        let mut snap = Snapshot::empty(
            Clock {
                wall_ms: 1,
                mono_ns: 1,
                boot_id: 1,
            },
            snapshot::WriterIdentity::default(),
            true,
        );
        snap.seq = 42;
        snap.compressor_thrash = true;
        snap.host.power = Reading::Value(Power::Ac);
        snap.host.thermal = Reading::Value(Thermal::Fair);
        snap.host.load = Reading::Value([4.0, 2.0, 1.0]);
        snap.host.cores = Reading::Value(Cores {
            logical: 8,
            levels: 1,
            perf0: 8,
            perf1: 0,
        });
        snap.host.cpu_usage = Reading::Value(CpuUsage {
            total_pct: 52.0,
            user_pct: 32.0,
            system_pct: 20.0,
        });
        snap.host.gpu = Reading::Value(GpuSample {
            utilization_pct: 25.0,
            renderer_pct: None,
            tiler_pct: None,
            memory_in_use: None,
            memory_allocated: None,
        });
        snap.host.memory = Reading::Value(MemorySample {
            used_bytes: 16 << 30,
            app_bytes: Some(10 << 30),
            wired_bytes: Some(3 << 30),
            compressed_bytes: Some(3 << 30),
            cached_bytes: Some(2 << 30),
        });
        snap.host.memsize = Reading::Value(32 << 30);
        snap.host.swap_used = Reading::Value(1 << 30);
        snap.host.thermal_temp_c = Reading::Value(71.5);
        snap.host.free_disk = Reading::Value(100 << 30);
        snap.host.total_disk = Reading::Value(500 << 30);
        snap.launched_write_rate = Reading::Value(8 << 20);
        snap.disk_fill_rate = Reading::Value(64 << 20);

        let base = HostLoadStatus {
            platform: Platform::Governed,
            role: Role::Reader,
            sensor: SensorReport {
                state: SensorState::Fresh,
                age_ms: Some(100),
                level: Some(Level::Normal),
                enabled: Some(true),
                reason: None,
            },
            pressure: PressureInput::Normal,
            governor: super::governor::report(),
            profile: super::super::profile::derive(
                Reading::Value(16 << 30),
                Some(8),
                ProfileChoice::Auto,
            ),
            snapshot_path: None,
            writer: None,
            writer_is_self: false,
            snapshot: Some(snap),
            procs: None,
            tick: TickStats::default(),
            problems: Vec::new(),
            previous_boot: None,
        };

        let stale_recent = pulse_of(&HostLoadStatus {
            sensor: SensorReport {
                state: SensorState::StaleRecent,
                ..base.sensor.clone()
            },
            ..base.clone()
        });
        assert_eq!(stale_recent.cpu_pct, Some(52.0));
        assert!(stale_recent.compressor_thrash);
        assert_eq!(stale_recent.snapshot_seq, Some(42));

        for (state, enabled) in [
            (SensorState::StaleOld, true),
            (SensorState::Dead, true),
            (SensorState::Fresh, false),
        ] {
            let p = pulse_of(&HostLoadStatus {
                sensor: SensorReport {
                    state,
                    enabled: Some(enabled),
                    ..base.sensor.clone()
                },
                pressure: PressureInput::Critical,
                ..base.clone()
            });
            assert_eq!(p.snapshot_seq, Some(42));
            assert_eq!(
                p.pressure,
                PressureInput::Unavailable,
                "{state:?} enabled={enabled}"
            );
            assert!(!p.compressor_thrash, "{state:?} enabled={enabled}");
            assert_eq!(p.power, None);
            assert_eq!(p.thermal, None);
            assert_eq!(p.load_per_core, None);
            assert_eq!(p.cpu_pct, None);
            assert_eq!(p.gpu_pct, None);
            assert_eq!(p.mem_used_bytes, None);
            assert_eq!(p.mem_total_bytes, None);
            assert_eq!(p.swap_used_bytes, None);
            assert_eq!(p.thermal_temp_c, None);
            assert_eq!(p.disk_free_bytes, None);
            assert_eq!(p.disk_total_bytes, None);
            assert_eq!(p.disk_write_rate, None);
            assert_eq!(p.disk_fill_rate, None);
        }
    }

    /// Installed memory is a fact about the machine, not a sample: a status
    /// read before any tick (no snapshot behind it) already carries a tier
    /// derived from it, so a big machine is never left on `standard` while it
    /// waits for the sampler. A chosen tier is carried through as before.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_status_read_before_any_tick_already_derives_from_installed_memory() {
        use super::super::profile::ProfileBasis;
        let dir = tempfile::tempdir().unwrap();
        let none = |choice| {
            reader_status(
                dir.path(),
                Role::NotSampling,
                Vec::new(),
                TickStats::default(),
                choice,
            )
        };
        let auto = none(ProfileChoice::Auto);
        assert!(auto.snapshot.is_none(), "no sampler has written anything");
        assert_eq!(auto.profile.basis, ProfileBasis::Memory);
        assert!(auto.profile.memory_bytes.is_some_and(|bytes| bytes > 0));
        let pinned = none(ProfileChoice::Compact).profile;
        assert_eq!(pinned.tier, super::super::profile::ProfileTier::Compact);
        assert_eq!(pinned.basis, ProfileBasis::Override);
    }

    /// The "Measure memory pressure" switch stops the readings; it must not
    /// change what the machine is. With sampling off the tick writes an empty
    /// snapshot, and the profile is still the one sampling on gives.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_profile_with_sampling_off_equals_the_profile_with_sampling_on() {
        use super::super::profile::ProfileBasis;
        let first_status = |enabled: bool| {
            let dir = tempfile::tempdir().unwrap();
            let mut options = SamplerOptions::new(dir.path().to_path_buf());
            options.cadence = Duration::from_millis(100);
            options.enabled = Box::new(move || enabled);
            let sampler = start(options).unwrap();
            let mut status = None;
            crate::test_support::wait_until(Duration::from_secs(10), || {
                status = sampler.status();
                status.is_some()
            });
            sampler.stop();
            status.expect("a status within ten seconds")
        };
        let off = first_status(false);
        let on = first_status(true);
        assert_eq!(off.profile.basis, ProfileBasis::Memory, "{:?}", off.profile);
        assert_eq!(off.profile, on.profile);
    }

    fn report(state: SensorState, level: Option<Level>, enabled: bool) -> SensorReport {
        SensorReport {
            state,
            age_ms: Some(0),
            level,
            enabled: Some(enabled),
            reason: None,
        }
    }

    #[test]
    fn the_pressure_input_is_a_level_only_when_the_sensor_may_be_acted_on() {
        use PressureInput as P;
        for (state, level, enabled, want) in [
            (SensorState::Fresh, Some(Level::Critical), true, P::Critical),
            (SensorState::StaleRecent, Some(Level::Warn), true, P::Warn),
            (SensorState::Fresh, Some(Level::Normal), true, P::Normal),
            (
                SensorState::StaleOld,
                Some(Level::Critical),
                true,
                P::Unavailable,
            ),
            (
                SensorState::Dead,
                Some(Level::Critical),
                true,
                P::Unavailable,
            ),
            (SensorState::Fresh, None, true, P::Unavailable),
            // The kill switch off: nothing to govern on.
            (
                SensorState::Fresh,
                Some(Level::Critical),
                false,
                P::Unavailable,
            ),
        ] {
            assert_eq!(
                P::of(&report(state, level, enabled)),
                want,
                "{state:?} {level:?}"
            );
        }
    }

    /// Real: a sampler on this host, at a short cadence, in a temp config
    /// directory. It elects itself, publishes fresh snapshots a reader can
    /// decode, and a second sampler beside it reads instead of writing.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_sampler_publishes_and_a_second_one_reads() {
        let dir = tempfile::tempdir().unwrap();
        let ticks = Arc::new(Mutex::new(Vec::new()));
        let seen = ticks.clone();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(200);
        options.on_tick = Some(Box::new(move |pulse| seen.lock().unwrap().push(pulse)));
        let first = start(options).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let ready = {
                let guard = ticks.lock().unwrap();
                guard.len() >= 3
                    && (!cfg!(target_os = "macos")
                        || guard.last().is_some_and(|p| p.cpu_pct.is_some()))
            };
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let status = first.status().expect("a status after three ticks");
        // The pulse a real tick emits carries the host-room readings the
        // moving wallpaper reads. A pulse built from a status without its
        // snapshot would carry None and hold the wallpaper still forever,
        // while every test of `room_of` on a hand-built sample passed.
        let last = *ticks.lock().unwrap().last().expect("a pulse per tick");
        #[cfg(target_os = "macos")]
        {
            assert!(last.power.is_some(), "{last:?}");
            assert!(last.thermal.is_some(), "{last:?}");
            assert!(
                last.load_per_core.is_some_and(|load| load >= 0.0),
                "{last:?}"
            );
            assert!(
                last.cpu_pct.is_some_and(|cpu| (0.0..=100.0).contains(&cpu)),
                "{last:?}"
            );
            assert!(last.mem_used_bytes.is_some_and(|u| u > 0), "{last:?}");
            assert!(last.mem_total_bytes.is_some_and(|t| t > 0), "{last:?}");
            assert!(last.disk_free_bytes.is_some(), "{last:?}");
            assert!(last.disk_total_bytes.is_some_and(|t| t > 0), "{last:?}");
        }
        let _ = last;
        assert_eq!(status.role, Role::Writer, "{:?}", status.problems);
        assert!(status.writer_is_self);
        assert_eq!(
            status.sensor.state,
            SensorState::Fresh,
            "{:?}",
            status.sensor
        );
        assert_eq!(status.writer.as_ref().unwrap().pid, std::process::id());
        assert_eq!(
            status.profile.basis,
            super::super::profile::ProfileBasis::Memory,
            "a real host reads its own memory: {:?}",
            status.profile
        );
        let procs = status
            .procs
            .as_ref()
            .expect("the writer has the process view");
        assert!(procs.ok && procs.processes > 1, "{procs:?}");
        #[cfg(target_os = "macos")]
        assert!(status.problems.is_empty(), "{:?}", status.problems);

        let mut second = SamplerOptions::new(dir.path().to_path_buf());
        second.cadence = Duration::from_millis(200);
        let second = start(second).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut reader = None;
        while reader.is_none() && Instant::now() < deadline {
            reader = second.status();
            std::thread::sleep(Duration::from_millis(50));
        }
        let reader = reader.unwrap();
        assert_eq!(reader.role, Role::Reader);
        assert!(reader.procs.is_none());
        assert_eq!(reader.writer.unwrap().pid, std::process::id());
        second.stop();
        first.stop();
        let pulses = ticks.lock().unwrap();
        assert!(pulses.iter().all(|p| p.role == Role::Writer));
    }

    /// Real: the governor's held verdict rides in the snapshot a reader with
    /// no history can read. The record is published before the tick's sample
    /// is counted, so the first one has none and later ones carry the verdict
    /// the previous count produced.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_sampler_publishes_the_held_verdict_one_tick_behind() {
        let dir = tempfile::tempdir().unwrap();
        let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = ticks.clone();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(50);
        options.on_tick = Some(Box::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        let sampler = start(options).unwrap();
        crate::test_support::wait_until(Duration::from_secs(20), || {
            ticks.load(Ordering::SeqCst) >= 6
        });
        sampler.stop();
        let record = snapshot::read(&dir.path().join(snapshot::SNAPSHOT_FILE_NAME)).unwrap();
        assert_eq!(record.version, snapshot::VERSION);
        let Reading::Value(verdict) = record.verdict else {
            panic!("no verdict after six ticks: {:?}", record.verdict);
        };
        // A host this test runs on may be under load; what must hold is that
        // the published fields agree with each other.
        if verdict.tier == super::governor::Tier::Clear {
            assert!(verdict.admit && !verdict.shed_background && !verdict.shed_reactive);
            assert_eq!(verdict.binding, None);
        }
        assert!(!verdict.shed_reactive || verdict.shed_background);
    }

    /// Real: the elected sampler appends a record every fifth tick, and on
    /// starting after a reboot keeps the old boot's ring as the previous
    /// one and reports its tail. A reader beside it appends nothing.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_sampler_traces_every_fifth_tick_and_keeps_the_last_boots_ring() {
        let dir = tempfile::tempdir().unwrap();
        let foreign_boot = Clock::now().boot_id ^ 0x5eed;
        {
            // A ring a previous boot left behind.
            let mut old = super::trace::TraceWriter::open(dir.path(), foreign_boot).unwrap();
            let snap = Snapshot::empty(Clock::now(), own_identity(), true);
            old.append(&TraceRecord::of(
                &snap,
                super::governor::Tier::Severe,
                None,
                false,
            ))
            .unwrap();
        }
        let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = ticks.clone();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(20);
        options.on_tick = Some(Box::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        let writer = start(options).unwrap();
        crate::test_support::wait_until(Duration::from_secs(30), || {
            ticks.load(Ordering::SeqCst) >= 16
        });
        let status = writer.status().expect("a status");
        assert_eq!(status.role, Role::Writer, "{:?}", status.problems);
        // A second sampler in the same directory loses the election and
        // reads: it must append nothing.
        let mut second = SamplerOptions::new(dir.path().to_path_buf());
        second.cadence = Duration::from_millis(20);
        let reader = start(second).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        reader.stop();
        // What Health shows under "Before the last restart" (`status()` adds
        // it to the stored status): the tail of the ring the old boot left.
        let shown = writer
            .shared
            .previous_boot
            .lock()
            .unwrap()
            .clone()
            .expect("the previous boot is reported");
        assert_eq!((shown.records.len(), shown.error.as_deref()), (1, None));
        assert_eq!(shown.peaks.max_tier, Some(super::governor::Tier::Severe));
        assert!(shown.peaks.refused);
        writer.stop();

        let held = trace::read_ring(&dir.path().join(trace::TRACE_FILE_NAME)).unwrap();
        let counted = ticks.load(Ordering::SeqCst);
        assert!(
            held.len() >= 3,
            "{} records after {counted} ticks",
            held.len()
        );
        assert!(
            held.len() <= counted / 5 + 1,
            "{} records after {counted} ticks: more than one per five",
            held.len()
        );
        assert!(held.iter().all(|r| r.boot_id == Clock::now().boot_id));
        let previous = trace::read_ring(&dir.path().join(trace::PREV_TRACE_FILE_NAME)).unwrap();
        assert_eq!(previous.len(), 1, "the old boot's ring was kept");
        assert_eq!(previous[0].tier, Some(super::governor::Tier::Severe));
        assert_eq!(previous[0].admit, Some(false));
    }

    /// The exec-latency reading the options supply reaches the governor the
    /// sampler feeds: a slow one sheds background work (here, as on any host,
    /// unless something else already binds first, which sheds it too).
    #[cfg(target_os = "macos")]
    #[test]
    fn the_exec_latency_option_reaches_the_governor() {
        use super::super::exec_probe::ExecLatency;
        let dir = tempfile::tempdir().unwrap();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(20);
        options.exec_latency = Box::new(|| {
            Reading::Value(ExecLatency {
                median_ms: 1_360,
                n: 9,
                slow: true,
            })
        });
        let sampler = start(options).unwrap();
        crate::test_support::wait_until(Duration::from_secs(30), || {
            sampler
                .status()
                .is_some_and(|s| s.governor.verdict.shed.background)
        });
        let status = sampler.status().expect("a status");
        assert!(
            status.governor.verdict.shed.background,
            "{:?}",
            status.governor.verdict
        );
        sampler.stop();
    }

    /// Real: the elected sampler ticks the pressure relief itself, from its
    /// own scan and its own governor input, and publishes what it decided.
    /// Nothing else is running in this test: no steward, no `manvi use`
    /// probe, no spawn gate. The relief's actuator is one that refuses every
    /// change, so the live agents on this host are never touched.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_elected_sampler_ticks_the_relief_without_manvi_and_serves_its_snapshot() {
        use super::super::procscan::{ReliefProc, ReliefSession, ReliefTable};
        use super::super::relief::{
            snapshot, Actuator, Delivery, LeaseBoard, Probe, Relief, Rung, Signal,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        /// Asked to slow, and says no: the count is how often it was asked.
        struct Refusing(Arc<AtomicUsize>);
        impl Actuator for Refusing {
            fn set_background(&self, _: i32, _: u64, enable: bool) -> Result<bool, String> {
                if enable {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
                Err("this test never changes a priority".into())
            }
            fn signal(&self, _: i32, _: u64, _: Signal) -> Result<Delivery, String> {
                Err("this test never signals".into())
            }
            fn is_background(&self, _: i32, _: u64) -> Option<bool> {
                None
            }
            fn is_stopped(&self, _: i32, _: u64) -> Result<bool, String> {
                Err("this test never reads a process state".into())
            }
            fn process_table(&self) -> Vec<(i32, i32, u64)> {
                Vec::new()
            }
        }
        struct Blind;
        impl Probe for Blind {
            fn cwd(&self, _: i32) -> Option<PathBuf> {
                None
            }
            fn environment(&self, _: i32) -> Option<Vec<String>> {
                None
            }
            fn argv(&self, _: i32) -> Option<Vec<String>> {
                None
            }
            fn lease_board(&self) -> Result<LeaseBoard, String> {
                Err("this test reads no lease board".into())
            }
        }
        // One agent session with one worker, so there is something to slow
        // whatever this host is running.
        let member = |pid: i32, ppid: i32, name: &str| ReliefProc {
            pid,
            ppid,
            start_us: 1_000_000 + pid as u64,
            name: name.into(),
            footprint: Some(64 << 20),
            exempt: false,
        };
        let table = ReliefTable {
            sessions: vec![ReliefSession {
                root: ReliefProc {
                    exempt: true,
                    ..member(7_000_100, 1, "claude")
                },
                kind: super::super::AgentKind::Claude,
                launched: true,
                terminal_session_id: None,
                run_id: None,
                members: vec![member(7_000_101, 7_000_100, "worker")],
            }],
        };
        let asked = Arc::new(AtomicUsize::new(0));
        let dir = tempfile::tempdir().unwrap();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(20);
        options.sensor_factory = Some(Box::new(|_| {
            Box::new(super::super::sensor::ReplaySensor::new(vec![HostSample {
                pressure: Reading::Value(Level::Critical),
                ..HostSample::default()
            }]))
        }));
        let relief_dir = dir.path().to_path_buf();
        let counted = asked.clone();
        let shown = table.clone();
        options.relief = Some(Box::new(move || {
            Relief::new(
                relief_dir.clone(),
                Box::new(Refusing(counted.clone())),
                Box::new(Blind),
                Box::new(|| crate::tool_config::SupervisorMode::Act),
                Box::new(|_| false),
            )
            .with_table(Arc::new({
                let shown = shown.clone();
                move || shown.clone()
            }))
            .publishing()
        }));
        let sampler = start(options).unwrap();
        // The rung alone could be the trigger's verdict with nothing done:
        // wait for the actuator itself to have been asked to slow.
        let reached = crate::test_support::wait_until(Duration::from_secs(30), || {
            snapshot().rung == Rung::Slow && asked.load(Ordering::SeqCst) > 0
        });
        let seen = snapshot();
        sampler.stop();
        assert!(reached, "the relief never slowed anything: {seen:?}");
        assert!(
            asked.load(Ordering::SeqCst) > 0,
            "the actuator was never asked to slow the session's worker"
        );
        assert!(
            seen.failures
                .iter()
                .any(|f| f.what.contains("never changes a priority")),
            "the refusal is in the snapshot, not dropped: {seen:?}"
        );
        assert_eq!(seen.tier, Some(super::super::Tier::Severe));
        assert_eq!(seen.binding, Some(super::super::Binding::MemoryPressure));
        assert_eq!(seen.mode, crate::tool_config::SupervisorMode::Act);
    }

    /// Real: while the trace write is blocked the sampler keeps publishing at
    /// cadence and its governor keeps counting; readings it cannot hand over
    /// are dropped, said in the status, and the count is in the ring once the
    /// write resumes. A write on the tick would have stopped all of it.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_blocked_trace_write_does_not_stop_the_sampler_and_the_drops_are_counted() {
        use super::trace::blocked_sink_tests::{blocked_writes, Gate};
        let dir = tempfile::tempdir().unwrap();
        let gate = Gate::new();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(20);
        options.trace_opener = blocked_writes(gate.clone());
        let sampler = start(options).unwrap();
        let snapshot_path = dir.path().join(snapshot::SNAPSHOT_FILE_NAME);
        let wait = crate::test_support::coverage_relaxed(Duration::from_secs(30));
        assert!(
            gate.wait_entered(wait),
            "no record ever reached the trace write"
        );
        let seq_when_blocked = snapshot::read(&snapshot_path).unwrap().seq;
        let ticks_when_blocked = sampler.status().expect("a status").tick.ticks;

        // Thirty cadences later, with the write still blocked.
        let mut dropping = false;
        crate::test_support::wait_until(Duration::from_secs(30), || {
            let status = sampler.status().expect("a status");
            dropping = status
                .problems
                .iter()
                .any(|p| p.contains("dropped while the trace write was blocked"));
            dropping && status.tick.ticks >= ticks_when_blocked + 30
        });
        let status = sampler.status().expect("a status");
        let record = snapshot::read(&snapshot_path).unwrap();
        assert!(
            record.seq >= seq_when_blocked + 20,
            "snapshots stopped while the write was blocked: seq {} then {}",
            seq_when_blocked,
            record.seq
        );
        assert!(
            status.tick.ticks >= ticks_when_blocked + 20,
            "{:?}",
            status.tick
        );
        assert!(
            matches!(record.verdict, Reading::Value(_)),
            "the governor stopped counting: {:?}",
            record.verdict
        );
        assert!(dropping, "the drops were not said: {:?}", status.problems);

        gate.release();
        sampler.stop();
        let held = trace::read_ring(&dir.path().join(trace::TRACE_FILE_NAME)).unwrap();
        let carried: u64 = held.iter().map(|r| r.dropped_before).sum();
        assert!(carried >= 3, "the ring says {carried} dropped: {held:?}");
        assert_eq!(held.last().map(|r| r.dropped_total), Some(carried));
    }

    /// Real: opening the ring (which can rename the previous boot's) is on
    /// the trace thread too, so a stuck open leaves the sampler publishing.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_blocked_trace_open_does_not_stop_the_sampler() {
        use super::trace::blocked_sink_tests::{blocked_open, Gate};
        let dir = tempfile::tempdir().unwrap();
        let gate = Gate::new();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(20);
        options.trace_opener = blocked_open(gate.clone());
        let sampler = start(options).unwrap();
        let wait = crate::test_support::coverage_relaxed(Duration::from_secs(30));
        assert!(gate.wait_entered(wait), "the open was never attempted");
        let snapshot_path = dir.path().join(snapshot::SNAPSHOT_FILE_NAME);
        // The open is attempted in the tick that wins the election, before
        // that tick's first publish: wait for the first snapshot to exist.
        let seq = || snapshot::read(&snapshot_path).map_or(0, |s| s.seq);
        crate::test_support::wait_until(Duration::from_secs(30), || seq() > 0);
        let first = seq();
        assert!(first > 0, "no snapshot was ever published");
        crate::test_support::wait_until(Duration::from_secs(30), || seq() >= first + 15);
        assert!(
            seq() >= first + 15,
            "snapshots stopped while the open was blocked"
        );
        gate.release();
        sampler.stop();
    }

    /// Real: a tick that panics does not end the sampler. A raw thread died
    /// with its first panic and the pulse simply stopped, so the status bar
    /// kept showing the last reading as though it were current.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_sampler_keeps_publishing_after_a_tick_panics() {
        let dir = tempfile::tempdir().unwrap();
        let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = ticks.clone();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(50);
        options.on_tick = Some(Box::new(move |_| {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("injected sampler panic");
            }
        }));
        let sampler = start(options).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while ticks.load(Ordering::SeqCst) < 4 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let after = ticks.load(Ordering::SeqCst);
        sampler.stop();
        assert!(
            after >= 4,
            "the sampler stopped ticking after its first tick panicked ({after} ticks)"
        );
    }

    /// Real: the kill switch off still publishes — enabled false and no
    /// readings — so a reader can tell "switched off" from "no sampler".
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_sampler_switched_off_publishes_a_heartbeat_without_readings() {
        let dir = tempfile::tempdir().unwrap();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(100);
        options.enabled = Box::new(|| false);
        let sampler = start(options).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut status = None;
        while status.is_none() && Instant::now() < deadline {
            status = sampler.status();
            std::thread::sleep(Duration::from_millis(20));
        }
        sampler.stop();
        let status = status.unwrap();
        assert_eq!(status.sensor.enabled, Some(false));
        assert_eq!(status.pressure, PressureInput::Unavailable);
        let snap = status.snapshot.unwrap();
        assert!(!snap.enabled);
        assert_eq!(snap.host.pressure, Reading::Unavailable(Why::Disabled));
        assert_eq!(snap.host.cpu_usage, Reading::Unavailable(Why::Disabled));
        assert_eq!(snap.verdict, Reading::Unavailable(Why::Disabled));
        assert!(status.procs.is_none());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_sampler_resets_sensor_baseline_when_switched_off_and_re_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let snap_path = dir.path().join(snapshot::SNAPSHOT_FILE_NAME);
        let enabled = Arc::new(AtomicBool::new(true));
        let switch = enabled.clone();
        let seen = Arc::new(Mutex::new(Vec::<(
            HostLoadPulse,
            Option<Reading<super::snapshot::PublishedVerdict>>,
        )>::new()));
        let rec = seen.clone();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(80);
        options.enabled = Box::new(move || switch.load(Ordering::SeqCst));
        options.on_tick = Some(Box::new(move |pulse| {
            let verdict = snapshot::read(&snap_path).ok().map(|s| s.verdict);
            rec.lock().unwrap().push((pulse, verdict));
        }));
        let sampler = start(options).unwrap();
        let limit = crate::test_support::coverage_relaxed(Duration::from_secs(20));
        let deadline = Instant::now() + limit;

        // Wait until the live probe has published at least one CPU reading and verdict.
        while Instant::now() < deadline {
            if seen.lock().unwrap().iter().any(|(p, v)| {
                p.enabled && p.cpu_pct.is_some() && matches!(v, Some(Reading::Value(_)))
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|(p, _)| p.enabled && p.cpu_pct.is_some()),
            "expected live CPU reading before toggle"
        );

        // Switch off and wait for at least one disabled heartbeat tick.
        enabled.store(false, Ordering::SeqCst);
        while Instant::now() < deadline {
            if seen.lock().unwrap().iter().any(|(p, _)| !p.enabled) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let disabled_idx = seen
            .lock()
            .unwrap()
            .iter()
            .rposition(|(p, _)| !p.enabled)
            .expect("disabled tick");

        // Re-enable and wait for at least two enabled ticks after turning back on.
        enabled.store(true, Ordering::SeqCst);
        while Instant::now() < deadline {
            let guard = seen.lock().unwrap();
            if guard[disabled_idx..]
                .iter()
                .filter(|(p, _)| p.enabled)
                .count()
                >= 2
                && guard[disabled_idx..]
                    .iter()
                    .any(|(p, _)| p.enabled && p.cpu_pct.is_some())
            {
                break;
            }
            drop(guard);
            std::thread::sleep(Duration::from_millis(20));
        }
        sampler.stop();

        let guard = seen.lock().unwrap();
        let after_off: Vec<_> = guard[disabled_idx..]
            .iter()
            .filter(|(p, _)| p.enabled)
            .copied()
            .collect();
        assert!(
            after_off.len() >= 2,
            "expected >= 2 re-enabled ticks, got {after_off:?}"
        );
        assert_eq!(
            after_off[0].0.cpu_pct, None,
            "first re-enabled tick must re-establish baseline (Why::NotYet) instead of diffing across disabled gap"
        );
        assert_eq!(
            after_off[0].1,
            Some(Reading::Unavailable(Why::NotYet)),
            "first re-enabled tick must not publish stale verdict from before disabled spell"
        );
    }

    /// Counts activities begun and still alive; dropping one ends it.
    struct Live(Arc<std::sync::atomic::AtomicUsize>);

    impl Drop for Live {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn counting_begin(
        begun: &Arc<std::sync::atomic::AtomicUsize>,
        live: &Arc<std::sync::atomic::AtomicUsize>,
    ) -> impl Fn() -> Result<Box<dyn Send>, String> {
        let (begun, live) = (begun.clone(), live.clone());
        move || {
            begun.fetch_add(1, Ordering::SeqCst);
            live.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Live(live.clone())) as Box<dyn Send>)
        }
    }

    #[test]
    fn the_activity_follows_the_switch_and_is_never_held_while_it_is_off() {
        let begun = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let begin = counting_begin(&begun, &live);
        let mut hold = ActivityHold::default();
        let at = |live: &Arc<std::sync::atomic::AtomicUsize>| live.load(Ordering::SeqCst);

        // Disabled from the first tick: nothing is ever begun.
        for _ in 0..3 {
            assert_eq!(hold.follow(false, &begin), None);
        }
        assert_eq!((begun.load(Ordering::SeqCst), at(&live)), (0, 0));

        // Enabled: begun once, not once per tick.
        for _ in 0..3 {
            assert_eq!(hold.follow(true, &begin), None);
        }
        assert_eq!((begun.load(Ordering::SeqCst), at(&live)), (1, 1));

        // Disabled: ended on that tick.
        assert_eq!(hold.follow(false, &begin), None);
        assert_eq!((begun.load(Ordering::SeqCst), at(&live)), (1, 0));

        // Enabled again: begun again.
        assert_eq!(hold.follow(true, &begin), None);
        assert_eq!((begun.load(Ordering::SeqCst), at(&live)), (2, 1));
    }

    #[test]
    fn a_refused_activity_is_reported_once_and_not_retried_every_tick() {
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = attempts.clone();
        let refuse = move || -> Result<Box<dyn Send>, String> {
            counted.fetch_add(1, Ordering::SeqCst);
            Err("no".to_string())
        };
        let mut hold = ActivityHold::default();
        for _ in 0..4 {
            assert_eq!(hold.follow(true, &refuse), Some("App Nap activity: no"));
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(hold.follow(false, &refuse), None, "off clears the problem");
    }

    /// Real: the sampler thread itself, not just the state machine, holds no
    /// activity at start while `host_load.enabled` is false, begins one when
    /// it turns on and ends it when it turns off.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_sampler_holds_its_activity_only_while_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let enabled = Arc::new(AtomicBool::new(false));
        let begun = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(50);
        options.hibernated = Box::new(|| false);
        let switch = enabled.clone();
        options.enabled = Box::new(move || switch.load(Ordering::SeqCst));
        options.begin_activity = Box::new(counting_begin(&begun, &live));
        let sampler = start(options).unwrap();
        let limit = crate::test_support::coverage_relaxed(Duration::from_secs(20));
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + limit;
            while !done() {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for {what}: live={}, status={:?}",
                    live.load(Ordering::SeqCst),
                    sampler.status().map(|s| (
                        s.snapshot.as_ref().map(|sn| (sn.seq, sn.cadence_ms)),
                        s.governor.verdict.clone(),
                        s.tick,
                    ))
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        wait_for("the first published tick", &|| {
            sampler
                .status()
                .is_some_and(|status| status.tick.ticks >= 3)
        });
        assert_eq!(begun.load(Ordering::SeqCst), 0, "begun while disabled");

        enabled.store(true, Ordering::SeqCst);
        wait_for("the activity to begin", &|| {
            live.load(Ordering::SeqCst) == 1
        });
        enabled.store(false, Ordering::SeqCst);
        wait_for("the activity to end", &|| live.load(Ordering::SeqCst) == 0);
        enabled.store(true, Ordering::SeqCst);
        wait_for("the activity to begin again", &|| {
            begun.load(Ordering::SeqCst) == 2 && live.load(Ordering::SeqCst) == 1
        });
        sampler.stop();
        assert_eq!(live.load(Ordering::SeqCst), 0, "stop ends the activity");
    }

    #[test]
    fn set_app_hibernated_toggles_global_flag() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                set_app_hibernated(false);
            }
        }
        let _reset = Reset;
        assert!(!APP_HIBERNATED.load(Ordering::Acquire));
        set_app_hibernated(true);
        assert!(APP_HIBERNATED.load(Ordering::Acquire));
        set_app_hibernated(false);
        assert!(!APP_HIBERNATED.load(Ordering::Acquire));
    }

    /// The defect: only this build's host lock was looked at, so an agent
    /// still running in the host of the protocol before an update (left up
    /// across it, as hosts are) let the machine sleep under it.
    #[cfg(unix)]
    #[test]
    fn an_agent_in_a_previous_protocols_host_keeps_the_machine_awake() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path()
                .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE),
            "{\"row_id\":\"r1\",\"end_state\":\"running\",\"launcher\":\"claude\"}\n",
        )
        .unwrap();
        assert!(
            !active_agent_terminals_present(dir.path()),
            "no host holds anything"
        );
        for protocol in crate::terminal::host::legacy::COMPAT_PROTOCOLS
            .iter()
            .copied()
            .chain([crate::terminal::host::PROTOCOL])
        {
            let lock = crate::daemon_lock::acquire_named(
                &dir.path().join("pty-host"),
                &crate::terminal::host::lock_name(protocol),
                "test",
            );
            assert!(matches!(lock, crate::daemon_lock::Acquire::Held(_)));
            assert!(
                active_agent_terminals_present(dir.path()),
                "an agent in a protocol-{protocol} host was not counted"
            );
            drop(lock);
            assert!(!active_agent_terminals_present(dir.path()));
        }
        // A lock that cannot be examined counts as held.
        use std::os::unix::fs::PermissionsExt;
        let unreadable = dir
            .path()
            .join("pty-host")
            .join(crate::terminal::host::lock_name(6));
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
        let counted = active_agent_terminals_present(dir.path());
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(counted, "an unreadable host lock was read as no host");
    }

    #[test]
    fn active_work_present_checks_launched_agents_and_trees() {
        let dir = tempfile::tempdir().unwrap();
        let empty = super::super::procscan::ProcView {
            ok: true,
            error: None,
            processes: 1,
            other_users: 0,
            unreadable: 0,
            claude: Default::default(),
            codex: Default::default(),
            other: Default::default(),
            sessions: Vec::new(),
            sessions_truncated: false,
            trees: Vec::new(),
            launched_footprint: Reading::Unavailable(Why::NotYet),
            observed_footprint: Reading::Unavailable(Why::NotYet),
            foreign_top: Vec::new(),
            largest_foreign: Reading::Unavailable(Why::NotYet),
            launched_write_rate: Reading::Unavailable(Why::NotYet),
            max_tree_write_rate: Reading::Unavailable(Why::NotYet),
            memguard: super::super::procscan::MemguardHealth {
                present: false,
                pid: None,
                start_us: None,
                exec: None,
                flags: Vec::new(),
                log_path: Reading::Unavailable(Why::Unsupported),
                heartbeat_age_s: Reading::Unavailable(Why::Unsupported),
                heartbeat_interval_s: None,
                warn: false,
                warnings: Vec::new(),
            },
            orphans: Vec::new(),
        };
        assert!(!active_work_present(dir.path(), Some(&empty)));

        let mut observed_only = empty.clone();
        observed_only.claude.observed = 2;
        assert!(
            !active_work_present(dir.path(), Some(&observed_only)),
            "external observed agents should not block Waylode hibernation"
        );

        let mut launched_agent = empty.clone();
        launched_agent.claude.launched = 1;
        assert!(active_work_present(dir.path(), Some(&launched_agent)));

        let mut with_tree = empty;
        with_tree.trees.push(super::super::procscan::LaunchedTree {
            tree: "run:1".into(),
            run_id: Some("1".into()),
            session_id: None,
            members: 1,
            unreadable_members: 0,
            footprint: Reading::Unavailable(Why::NotYet),
            write_rate: Reading::Unavailable(Why::NotYet),
            cpu_rate: Reading::Unavailable(Why::NotYet),
        });
        assert!(active_work_present(dir.path(), Some(&with_tree)));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_sampler_releases_app_nap_when_hibernated_and_wakes_immediately() {
        // The wake signal is process-wide: each one sent by a test beside this
        // one would end the hibernated sleep and add a tick to those counted.
        const CHILD: &str = "GITPULSE_TEST_SAMPLER_NAP_CHILD";
        if std::env::var_os(CHILD).is_none() {
            use crate::procguard::LockedSpawn;
            use std::process::Stdio;
            let (mut command, _harness) = crate::test_support::isolated_libtest_command("sysload::sampler::tests::real_sampler_releases_app_nap_when_hibernated_and_wakes_immediately");
            command
                .env(CHILD, "1")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let child = {
                // The child keeps the environment it starts with, so no other
                // test's override may be in place at that moment.
                let _env = crate::test_support::env::env_serial();
                command
                    .spawn_locked()
                    .expect("start the test's own process")
            };
            let run = child.wait_with_output().expect("wait for the test");
            let stdout = String::from_utf8_lossy(&run.stdout);
            // `--exact` with a name that matches nothing also exits 0.
            assert!(
                run.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&run.stderr)
            );
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let hibernated = Arc::new(AtomicBool::new(false));
        let active_work = Arc::new(AtomicBool::new(false));
        let begun = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(250);
        // The wake limit is scaled for coverage and host load, so the
        // hibernated sleep it must beat is sized from it: a fixed 6 s sleep
        // would sit inside a limit stretched to 8 s on a busy host, and the
        // "woke immediately" assertion could then never fail.
        let wake_limit = crate::test_support::coverage_relaxed(Duration::from_secs(2));
        let hibernated_cadence = wake_limit * 3;
        let hibernated_cadence_ms = u32::try_from(hibernated_cadence.as_millis()).unwrap();
        let calm_active_cadence = Duration::from_millis(2_500);
        let calm_active_cadence_ms = u32::try_from(calm_active_cadence.as_millis()).unwrap();
        options.hibernated_cadence = hibernated_cadence;
        options.calm_active_cadence = calm_active_cadence;
        options.thresholds = Box::new(|| {
            use super::super::thresholds::{InputMode, Thresholds};
            let mut t = Thresholds::default();
            t.swap.mode = InputMode::Off;
            t.compressor_segments.mode = InputMode::Off;
            t.load.mode = InputMode::Off;
            t.thermal.mode = InputMode::Off;
            t.battery.mode = InputMode::Off;
            t.disk.mode = InputMode::Off;
            t.disk_guard.fill.mode = InputMode::Off;
            t.disk_guard.coverage.mode = InputMode::Off;
            t
        });
        let hib_read = hibernated.clone();
        options.hibernated = Box::new(move || hib_read.load(Ordering::Acquire));
        let active_read = active_work.clone();
        options.active_work = Box::new(move |_| active_read.load(Ordering::Acquire));
        options.awake_active = Box::new(|| false);
        options.begin_activity = Box::new(counting_begin(&begun, &live));
        options.sensor_factory = Some(Box::new(|_| {
            Box::new(super::super::sensor::ReplaySensor::new(vec![HostSample {
                pressure: Reading::Value(Level::Normal),
                ..HostSample::default()
            }]))
        }));

        let sampler = start(options).unwrap();
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            let reached = crate::test_support::wait_until(Duration::from_secs(20), done);
            assert!(
                reached,
                "timed out waiting for {what}: live={}, status={:?}",
                live.load(Ordering::SeqCst),
                sampler.status().map(|s| (
                    s.snapshot.as_ref().map(|sn| (sn.seq, sn.cadence_ms)),
                    s.governor.verdict.clone(),
                    s.tick,
                ))
            );
        };

        wait_for("initial activity and visible-idle ticks", &|| {
            live.load(Ordering::SeqCst) == 1
                && sampler
                    .status()
                    .and_then(|s| s.snapshot)
                    .is_some_and(|s| s.cadence_ms == calm_active_cadence_ms)
        });
        assert_eq!(
            sampler
                .status()
                .and_then(|s| s.snapshot)
                .map(|s| s.cadence_ms),
            Some(calm_active_cadence_ms)
        );
        let missed_before_hibernate = sampler.status().unwrap().tick.missed;

        // Enter hibernation while idle: App Nap activity token must be released
        // and the sampler enters the stretched 6 s sleep, publishing its real
        // cadence_ms in the snapshot.
        //
        // The wake signal is process-wide and tests running beside this one
        // send it too, each good for one tick. Counted from before this test's
        // own signal, so with no other sender the allowance is one tick.
        let signals = || {
            *wake_signal()
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        let signals_before = signals();
        hibernated.store(true, Ordering::Release);
        notify_wake();
        wait_for("activity release on hibernation", &|| {
            live.load(Ordering::SeqCst) == 0
                && sampler
                    .status()
                    .and_then(|s| s.snapshot)
                    .is_some_and(|s| s.cadence_ms == hibernated_cadence_ms)
        });
        let ticks_at_hibernate = sampler.status().unwrap().tick.ticks;
        std::thread::sleep(Duration::from_millis(400));
        let ticks_while_hibernated = sampler.status().unwrap().tick.ticks;
        let signalled = signals() - signals_before;
        assert!(
            ticks_while_hibernated <= ticks_at_hibernate + signalled,
            "hibernated sampler kept ticking fast: {ticks_at_hibernate} -> {ticks_while_hibernated} for {signalled} signals"
        );

        // Wake from hibernation: must wake immediately (well before 6 s) and
        // re-acquire the App Nap activity token.
        let wake_start = Instant::now();
        hibernated.store(false, Ordering::Release);
        notify_wake();
        wait_for("immediate wake and activity restore", &|| {
            live.load(Ordering::SeqCst) == 1
                && sampler
                    .status()
                    .is_some_and(|s| s.tick.ticks > ticks_while_hibernated)
        });
        assert!(
            wake_start.elapsed() < wake_limit,
            "wake took {:?} instead of waking immediately",
            wake_start.elapsed()
        );
        assert_eq!(
            sampler.status().unwrap().tick.missed,
            missed_before_hibernate,
            "intentional hibernated sleep must not be counted as missed ticks"
        );

        // Hibernated flag true while calm active work is running: releases the
        // App Nap hold and relaxes cadence to calm_active_cadence (above normal
        // cadence, below hibernated_cadence and FRESH_MS).
        active_work.store(true, Ordering::Release);
        hibernated.store(true, Ordering::Release);
        notify_wake();
        wait_for("calm active cadence and activity release", &|| {
            live.load(Ordering::SeqCst) == 0
                && sampler
                    .status()
                    .and_then(|s| s.snapshot)
                    .is_some_and(|s| s.cadence_ms == calm_active_cadence_ms)
        });

        // Window focus while active work is running wakes immediately and
        // restores App Nap and normal cadence.
        hibernated.store(false, Ordering::Release);
        notify_wake();
        wait_for("restore fast cadence on focus with active work", &|| {
            live.load(Ordering::SeqCst) == 1
                && sampler
                    .status()
                    .and_then(|s| s.snapshot)
                    .is_some_and(|s| s.cadence_ms == 250)
        });

        sampler.stop();
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn calm_hidden_active_work_relaxes_cadence_and_snaps_back_on_escalation() {
        const {
            assert!(CALM_ACTIVE_CADENCE_MS > CADENCE_MS);
            assert!(CALM_ACTIVE_CADENCE_MS < super::super::FRESH_MS);
        }

        struct DynamicSensor {
            pressure: Arc<std::sync::atomic::AtomicU8>,
        }
        impl Sensor for DynamicSensor {
            fn sample(&mut self) -> HostSample {
                let level = match self.pressure.load(Ordering::Acquire) {
                    2 => Level::Critical,
                    1 => Level::Warn,
                    _ => Level::Normal,
                };
                HostSample {
                    pressure: Reading::Value(level),
                    ..HostSample::default()
                }
            }
            fn reset(&mut self) {}
        }

        let dir = tempfile::tempdir().unwrap();
        let pressure = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let exec_escalated = Arc::new(AtomicBool::new(false));
        let begun = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(80);
        options.calm_active_cadence = Duration::from_millis(2_100);
        options.hibernated_cadence = Duration::from_millis(HIBERNATED_CADENCE_MS);
        options.hibernated = Box::new(|| true);
        options.active_work = Box::new(|_| true);
        options.awake_active = Box::new(|| false);
        options.begin_activity = Box::new(counting_begin(&begun, &live));
        options.thresholds = Box::new(|| {
            use super::super::thresholds::{InputMode, Thresholds};
            let mut t = Thresholds::default();
            t.swap.mode = InputMode::Off;
            t.compressor_segments.mode = InputMode::Off;
            t.load.mode = InputMode::Off;
            t.thermal.mode = InputMode::Off;
            t.battery.mode = InputMode::Off;
            t.disk.mode = InputMode::Off;
            t.disk_guard.fill.mode = InputMode::Off;
            t.disk_guard.coverage.mode = InputMode::Off;
            t
        });
        let esc_flag = exec_escalated.clone();
        options.exec_probe_escalated = Some(Box::new(move |escalated| {
            esc_flag.store(escalated, Ordering::Release);
        }));
        let pressure_for_sensor = pressure.clone();
        options.sensor_factory = Some(Box::new(move |_| {
            Box::new(DynamicSensor {
                pressure: pressure_for_sensor.clone(),
            })
        }));
        options.platform_override = Some(Platform::Governed);

        let sampler = start(options).unwrap();
        let reached_calm = crate::test_support::wait_until(Duration::from_secs(10), || {
            live.load(Ordering::SeqCst) == 0
                && !exec_escalated.load(Ordering::Acquire)
                && sampler
                    .status()
                    .and_then(|s| s.snapshot)
                    .is_some_and(|s| s.cadence_ms == 2_100 && s.cadence_ms as u64 > CADENCE_MS)
        });
        assert!(
            reached_calm,
            "calm hidden active_work must relax cadence above 2000 ms, release App Nap, and keep exec_probe parked: status={:?}",
            sampler.status().map(|s| s.snapshot.map(|sn| sn.cadence_ms))
        );

        // Escalate host pressure: feed enough critical samples to cross
        // governor enter hysteresis (3 samples).
        pressure.store(2, Ordering::Release);
        let snapped_back = crate::test_support::wait_until(Duration::from_secs(15), || {
            live.load(Ordering::SeqCst) == 1
                && exec_escalated.load(Ordering::Acquire)
                && sampler
                    .status()
                    .and_then(|s| s.snapshot)
                    .is_some_and(|s| s.cadence_ms == 80)
        });
        assert!(
            snapped_back,
            "load escalation must snap cadence back to fast cadence, re-acquire App Nap, and wake ExecProbe: live={}, esc={}, status={:?}",
            live.load(Ordering::SeqCst),
            exec_escalated.load(Ordering::Acquire),
            sampler.status().map(|s| (s.snapshot.map(|sn| sn.cadence_ms), s.governor.verdict.tier))
        );

        sampler.stop();
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn reader_status_with_fallback_uses_fresh_legacy_when_primary_absent_and_stays_hermetic_when_none(
    ) {
        let root = tempfile::tempdir().unwrap();
        let primary = root.path().join("Waylode");
        let legacy = root.path().join("GitPulse");
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(&legacy).unwrap();

        let mut snap = Snapshot::empty(Clock::now(), own_identity(), true);
        snap.cadence_ms = 5_000;
        snap.host.pressure = Reading::Value(super::super::Level::Normal);
        let mut legacy_writer = snapshot::Writer::elect(&legacy).unwrap().unwrap();
        legacy_writer.publish(&snap).unwrap();

        // A host with no load sensor (Platform::Unavailable: Windows) reads
        // every record as ungoverned and hands none back, primary or legacy
        // (snapshot::report_on), so the fallback has nothing to fall back to.
        if Platform::current() == Platform::Unavailable {
            let status = reader_status_with_fallback(
                &primary,
                Some(&legacy),
                Role::NotSampling,
                Vec::new(),
                TickStats::default(),
                ProfileChoice::Auto,
            );
            assert_eq!(status.sensor.state, SensorState::Dead);
            assert!(status.snapshot.is_none());
            assert!(
                status
                    .sensor
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.starts_with("ungoverned")),
                "{:?}",
                status.sensor
            );
            return;
        }

        // Primary absent, legacy fresh -> falls back read-only to legacy fresh snapshot.
        let status = reader_status_with_fallback(
            &primary,
            Some(&legacy),
            Role::NotSampling,
            Vec::new(),
            TickStats::default(),
            ProfileChoice::Auto,
        );
        assert_eq!(status.sensor.state, SensorState::Fresh);
        assert!(status.snapshot.is_some());

        // Hermetic mode (legacy = None) -> stays Dead/absent, never reads outside primary.
        let hermetic = reader_status_with_fallback(
            &primary,
            None,
            Role::NotSampling,
            Vec::new(),
            TickStats::default(),
            ProfileChoice::Auto,
        );
        assert_eq!(hermetic.sensor.state, SensorState::Dead);
        assert!(hermetic.snapshot.is_none());

        // Once primary has its own fresh snapshot, primary wins over legacy.
        let mut primary_snap = Snapshot::empty(Clock::now(), own_identity(), true);
        primary_snap.cadence_ms = 5_000;
        primary_snap.host.pressure = Reading::Value(super::super::Level::Warn);
        let mut primary_writer = snapshot::Writer::elect(&primary).unwrap().unwrap();
        primary_writer.publish(&primary_snap).unwrap();

        let from_primary = reader_status_with_fallback(
            &primary,
            Some(&legacy),
            Role::NotSampling,
            Vec::new(),
            TickStats::default(),
            ProfileChoice::Auto,
        );
        assert_eq!(from_primary.sensor.state, SensorState::Fresh);
        assert_eq!(
            from_primary
                .snapshot
                .as_ref()
                .and_then(|s| s.host.pressure.value()),
            Some(super::super::Level::Warn)
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn real_sampler_holds_app_nap_while_awake_session_active_even_when_hibernated() {
        let dir = tempfile::tempdir().unwrap();
        let hibernated = Arc::new(AtomicBool::new(true));
        let awake_active = Arc::new(AtomicBool::new(true));
        let begun = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(80);
        options.hibernated_cadence = Duration::from_secs(10);
        let hib_read = hibernated.clone();
        options.hibernated = Box::new(move || hib_read.load(Ordering::Acquire));
        let awake_read = awake_active.clone();
        options.awake_active = Box::new(move || awake_read.load(Ordering::Acquire));
        options.active_work = Box::new(|_| false);
        options.begin_activity = Box::new(counting_begin(&begun, &live));
        options.sensor_factory = Some(Box::new(|_| {
            Box::new(super::super::sensor::ReplaySensor::new(vec![HostSample {
                pressure: Reading::Value(Level::Normal),
                ..HostSample::default()
            }]))
        }));

        let sampler = start(options).unwrap();
        let reached = crate::test_support::wait_until(Duration::from_secs(20), || {
            live.load(Ordering::SeqCst) == 1 && sampler.status().is_some_and(|s| s.tick.ticks >= 3)
        });
        assert!(
            reached,
            "awake session must keep App Nap token held and fast ticks running"
        );
        assert_eq!(
            sampler
                .status()
                .and_then(|s| s.snapshot)
                .map(|s| s.cadence_ms),
            Some(80)
        );
        sampler.stop();
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn active_workbench_runs_present_caches_connection_reopens_on_change_and_matches_uncached() {
        let dir = tempfile::tempdir().unwrap();
        let db1 = dir.path().join("wb-1.sqlite");
        let db2 = dir.path().join("wb-2.sqlite");

        let init_db = |path: &Path, active: bool| {
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE work_runs (id TEXT PRIMARY KEY, state TEXT NOT NULL, expires_at INTEGER NOT NULL);",
            )
            .unwrap();
            if active {
                conn.execute(
                    "INSERT INTO work_runs (id, state, expires_at) VALUES ('r1', 'running', 0)",
                    [],
                )
                .unwrap();
            }
        };

        init_db(&db1, false);
        init_db(&db2, true);
        let _ = trim_idle_workbench_runs_cache();

        let opens_before = bench_workbench_runs_open_count();
        for _ in 0..100 {
            assert!(!active_workbench_runs_present(&db1));
        }
        let opens_delta = bench_workbench_runs_open_count() - opens_before;
        assert_eq!(
            opens_delta, 1,
            "100 Keep-Awake ticks on the same workbench.sqlite must open SQLite once, got {opens_delta}"
        );
        assert_eq!(
            active_workbench_runs_present(&db1),
            bench_active_workbench_runs_uncached(&db1)
        );

        // Inserting a running row is visible immediately on the cached connection (no open).
        {
            let writer = rusqlite::Connection::open(&db1).unwrap();
            writer
                .execute(
                    "INSERT INTO work_runs (id, state, expires_at) VALUES ('r-live', 'running', 0)",
                    [],
                )
                .unwrap();
        }
        let opens_before_live = bench_workbench_runs_open_count();
        assert!(active_workbench_runs_present(&db1));
        assert_eq!(bench_workbench_runs_open_count(), opens_before_live);
        assert_eq!(
            active_workbench_runs_present(&db1),
            bench_active_workbench_runs_uncached(&db1)
        );

        // Replacing the file on disk (new inode on Unix) triggers automatic reopen.
        #[cfg(unix)]
        {
            let replacement = dir.path().join("wb-1-replacement.sqlite");
            init_db(&replacement, false);
            // Clear stale WAL/SHM sidecars from the replaced DB so SQLite reads
            // the replacement DB cleanly after atomic rename.
            let _ = std::fs::remove_file(dir.path().join("wb-1.sqlite-wal"));
            let _ = std::fs::remove_file(dir.path().join("wb-1.sqlite-shm"));
            std::fs::rename(&replacement, &db1).unwrap();
            let opens_before_replace = bench_workbench_runs_open_count();
            assert!(!active_workbench_runs_present(&db1));
            assert_eq!(
                bench_workbench_runs_open_count() - opens_before_replace,
                1,
                "replacing workbench.sqlite must invalidate and reopen cached connection"
            );
        }

        // Switching database path reopens automatically and returns the new DB's state.
        let opens_before_switch = bench_workbench_runs_open_count();
        assert!(active_workbench_runs_present(&db2));
        assert_eq!(bench_workbench_runs_open_count() - opens_before_switch, 1);

        // Idle trim drops the cached handle so the next tick reopens cleanly.
        assert_eq!(trim_idle_workbench_runs_cache(), 1);
        assert_eq!(trim_idle_workbench_runs_cache(), 0);
        let opens_before_after_trim = bench_workbench_runs_open_count();
        assert!(active_workbench_runs_present(&db2));
        assert_eq!(
            bench_workbench_runs_open_count() - opens_before_after_trim,
            1
        );
    }

    #[test]
    fn active_agent_terminals_in_ledger_caches_by_metadata_and_invalidates_on_change() {
        use std::io::Write;

        let dir1 = tempfile::tempdir().unwrap();
        let dir2 = tempfile::tempdir().unwrap();
        let ledger1 = dir1
            .path()
            .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE);
        let ledger2 = dir2
            .path()
            .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE);

        let inactive_line =
            "{\"row_id\":\"r1\",\"end_state\":\"stopped\",\"launcher\":\"claude\"}\n";
        let active_line = "{\"row_id\":\"r1\",\"end_state\":\"running\",\"launcher\":\"claude\"}\n";
        assert_eq!(
            inactive_line.len(),
            active_line.len(),
            "test fixture lines must have equal byte length to exercise FileId invalidation on rename"
        );

        std::fs::write(&ledger1, inactive_line).unwrap();
        std::fs::write(&ledger2, active_line).unwrap();
        let _ = trim_idle_agent_terminals_cache();

        // Baseline (uncached) parses the file on every tick: 100 ticks -> 100 parses.
        let uncached_before = SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed);
        for _ in 0..100 {
            assert_eq!(
                parse_active_agent_terminals_ledger(&ledger1).map(|(active, _)| active),
                Some(false)
            );
        }
        assert_eq!(
            SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed) - uncached_before,
            100,
            "uncached baseline must parse on every tick"
        );

        let parses_before = SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed);
        for _ in 0..100 {
            assert!(!active_agent_terminals_in_ledger(&ledger1));
        }
        let parses_delta = SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed) - parses_before;
        assert_eq!(
            parses_delta, 1,
            "100 unchanged ticks on the same session ledger must parse once, got {parses_delta}"
        );

        // In-place append changes file length and must invalidate the cache.
        {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&ledger1)
                .unwrap();
            f.write_all(active_line.as_bytes()).unwrap();
            f.sync_all().unwrap();
        }
        let parses_before_append = SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed);
        assert!(active_agent_terminals_in_ledger(&ledger1));
        assert_eq!(
            SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed) - parses_before_append,
            1,
            "in-place append must invalidate the session ledger cache"
        );

        // Atomic rename to an equal-length file (new inode on Unix) must invalidate the cache.
        #[cfg(unix)]
        {
            let replacement = dir1.path().join("session-ledger.replacement.jsonl");
            // Match the current two-line length of ledger1 with two inactive lines.
            let same_len_inactive = format!("{inactive_line}{inactive_line}");
            assert_eq!(
                same_len_inactive.len() as u64,
                std::fs::metadata(&ledger1).unwrap().len()
            );
            std::fs::write(&replacement, &same_len_inactive).unwrap();
            std::fs::rename(&replacement, &ledger1).unwrap();
            let parses_before_rename = SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed);
            assert!(!active_agent_terminals_in_ledger(&ledger1));
            assert_eq!(
                SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed) - parses_before_rename,
                1,
                "atomic rename with identical byte length must invalidate via FileId"
            );
        }

        // Switching directories reparses and reflects the new ledger's state.
        let parses_before_switch = SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed);
        assert!(active_agent_terminals_in_ledger(&ledger2));
        assert_eq!(
            SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed) - parses_before_switch,
            1,
            "switching ledger path must reparse"
        );
        // Repeating on ledger2 hits the cache.
        let parses_before_repeat = SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed);
        assert!(active_agent_terminals_in_ledger(&ledger2));
        assert_eq!(
            SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed) - parses_before_repeat,
            0
        );

        // Deleting the ledger clears the cached entry and returns false without parsing.
        std::fs::remove_file(&ledger2).unwrap();
        let parses_before_delete = SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed);
        assert!(!active_agent_terminals_in_ledger(&ledger2));
        assert_eq!(
            SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed) - parses_before_delete,
            0
        );

        // Recreating the file at the same path reparses cleanly.
        std::fs::write(&ledger2, active_line).unwrap();
        let parses_before_recreate = SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed);
        assert!(active_agent_terminals_in_ledger(&ledger2));
        assert_eq!(
            SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed) - parses_before_recreate,
            1
        );

        // Idle trim drops the cached entry so the next tick reparses cleanly.
        assert_eq!(trim_idle_agent_terminals_cache(), 1);
        assert_eq!(trim_idle_agent_terminals_cache(), 0);
        let parses_before_after_trim = SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed);
        assert!(active_agent_terminals_in_ledger(&ledger2));
        assert_eq!(
            SESSION_LEDGER_PARSE_COUNT.load(Ordering::Relaxed) - parses_before_after_trim,
            1
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn visible_idle_uses_calm_cadence_fresh_and_wakes_immediately_on_active_work() {
        assert_eq!(
            sleep_mode(false, false, false, true, false),
            SleepMode::VisibleIdle
        );
        assert_eq!(
            SleepMode::VisibleIdle.cadence(
                Duration::from_millis(CADENCE_MS),
                Duration::from_millis(CALM_ACTIVE_CADENCE_MS),
                Duration::from_millis(HIBERNATED_CADENCE_MS),
            ),
            Duration::from_millis(CALM_ACTIVE_CADENCE_MS)
        );
        const {
            assert!(CALM_ACTIVE_CADENCE_MS == 6_000);
            assert!(CALM_ACTIVE_CADENCE_MS < super::super::FRESH_MS);
        }

        let dir = tempfile::tempdir().unwrap();
        let active_work = Arc::new(AtomicBool::new(false));
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(CADENCE_MS);
        options.calm_active_cadence = Duration::from_millis(CALM_ACTIVE_CADENCE_MS);
        options.hibernated_cadence = Duration::from_millis(HIBERNATED_CADENCE_MS);
        options.hibernated = Box::new(|| false);
        options.awake_active = Box::new(|| false);
        let active_read = active_work.clone();
        options.active_work = Box::new(move |_| active_read.load(Ordering::Acquire));
        options.thresholds = Box::new(|| {
            use super::super::thresholds::{InputMode, Thresholds};
            let mut t = Thresholds::default();
            t.swap.mode = InputMode::Off;
            t.compressor_segments.mode = InputMode::Off;
            t.load.mode = InputMode::Off;
            t.thermal.mode = InputMode::Off;
            t.battery.mode = InputMode::Off;
            t.disk.mode = InputMode::Off;
            t.disk_guard.fill.mode = InputMode::Off;
            t.disk_guard.coverage.mode = InputMode::Off;
            t
        });
        options.sensor_factory = Some(Box::new(|_| {
            Box::new(super::super::sensor::ReplaySensor::new(vec![HostSample {
                pressure: Reading::Value(Level::Normal),
                ..HostSample::default()
            }]))
        }));

        let sampler = start(options).unwrap();
        let reached_visible_idle = crate::test_support::wait_until(Duration::from_secs(10), || {
            sampler.status().is_some_and(|s| {
                s.sensor.state == SensorState::Fresh
                    && s.snapshot
                        .as_ref()
                        .is_some_and(|sn| sn.cadence_ms == CALM_ACTIVE_CADENCE_MS as u32)
            })
        });
        assert!(
            reached_visible_idle,
            "visible 0-agent sampler must relax to 6000 ms while remaining SensorState::Fresh: {:?}",
            sampler
                .status()
                .map(|s| (s.sensor.state, s.snapshot.map(|sn| sn.cadence_ms)))
        );

        // Starting active work and firing notify_wake() must break out of the
        // 6000 ms VisibleIdle sleep immediately and restore 2000 ms cadence.
        let wake_start = Instant::now();
        active_work.store(true, Ordering::Release);
        notify_wake();
        let woke_fast = crate::test_support::wait_until(Duration::from_secs(3), || {
            sampler
                .status()
                .and_then(|s| s.snapshot)
                .is_some_and(|sn| sn.cadence_ms == CADENCE_MS as u32)
        });
        assert!(
            woke_fast,
            "notify_wake() with active work must immediately restore 2000 ms cadence"
        );
        assert!(
            wake_start.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(3)),
            "wake took {:?}, expected immediate wake well below 6000 ms",
            wake_start.elapsed()
        );

        sampler.stop();
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn notify_launch_burst_holds_normal_mode_before_procscan_and_expires_to_idle() {
        assert_eq!(
            sleep_mode(true, false, false, true, true),
            SleepMode::Normal
        );
        assert_eq!(
            sleep_mode(false, false, false, true, true),
            SleepMode::Normal
        );
        assert_eq!(
            sleep_mode(true, false, false, true, false),
            SleepMode::HibernatedIdle
        );

        let dir = tempfile::tempdir().unwrap();
        let burst_until_ms = Arc::new(AtomicU64::new(0));
        let burst_read = burst_until_ms.clone();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(80);
        options.calm_active_cadence = Duration::from_millis(4_000);
        options.hibernated_cadence = Duration::from_millis(HIBERNATED_CADENCE_MS);
        options.hibernated = Box::new(|| true);
        options.awake_active = Box::new(|| false);
        options.active_work = Box::new(|_| false);
        options.launch_burst =
            Box::new(move || burst_read.load(Ordering::Acquire) > launch_burst_now_ms());
        options.thresholds = Box::new(|| {
            use super::super::thresholds::{InputMode, Thresholds};
            let mut t = Thresholds::default();
            t.swap.mode = InputMode::Off;
            t.compressor_segments.mode = InputMode::Off;
            t.load.mode = InputMode::Off;
            t.thermal.mode = InputMode::Off;
            t.battery.mode = InputMode::Off;
            t.disk.mode = InputMode::Off;
            t.disk_guard.fill.mode = InputMode::Off;
            t.disk_guard.coverage.mode = InputMode::Off;
            t
        });
        options.sensor_factory = Some(Box::new(|_| {
            Box::new(super::super::sensor::ReplaySensor::new(vec![HostSample {
                pressure: Reading::Value(Level::Normal),
                ..HostSample::default()
            }]))
        }));

        let sampler = start(options).unwrap();
        let reached_hibernated_idle =
            crate::test_support::wait_until(Duration::from_secs(10), || {
                sampler
                    .status()
                    .and_then(|s| s.snapshot)
                    .is_some_and(|sn| sn.cadence_ms == HIBERNATED_CADENCE_MS as u32)
            });
        assert!(
            reached_hibernated_idle,
            "hibernated 0-work sampler must relax to HIBERNATED_CADENCE_MS: {:?}",
            sampler
                .status()
                .and_then(|s| s.snapshot)
                .map(|sn| sn.cadence_ms)
        );

        // Trigger a 400 ms launch burst while active_work remains false (no child PID observed yet).
        let wake_start = Instant::now();
        burst_until_ms.store(launch_burst_now_ms().saturating_add(400), Ordering::SeqCst);
        notify_wake();

        let woke_to_normal = crate::test_support::wait_until(Duration::from_secs(3), || {
            sampler
                .status()
                .and_then(|s| s.snapshot)
                .is_some_and(|sn| sn.cadence_ms == 80)
        });
        assert!(
            woke_to_normal,
            "launch burst must wake hibernated sampler to SleepMode::Normal even with active_work=false"
        );
        assert!(
            wake_start.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(3)),
            "burst wake took {:?}, expected immediate wake",
            wake_start.elapsed()
        );

        // Once the burst window expires with no active work, the sampler must
        // automatically return to HibernatedIdle.
        let returned_to_idle = crate::test_support::wait_until(Duration::from_secs(5), || {
            sampler
                .status()
                .and_then(|s| s.snapshot)
                .is_some_and(|sn| sn.cadence_ms == HIBERNATED_CADENCE_MS as u32)
        });
        assert!(
            returned_to_idle,
            "sampler must return to HibernatedIdle after launch burst expires: {:?}",
            sampler
                .status()
                .and_then(|s| s.snapshot)
                .map(|sn| sn.cadence_ms)
        );

        sampler.stop();
    }

    #[cfg(unix)]
    #[test]
    fn lease_directory_activity_wakes_hibernated_sampler_from_idle_cadence() {
        let dir = tempfile::tempdir().unwrap();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(80);
        options.calm_active_cadence = Duration::from_millis(4_000);
        options.hibernated_cadence = Duration::from_millis(HIBERNATED_CADENCE_MS);
        options.hibernated = Box::new(|| true);
        options.awake_active = Box::new(|| false);
        options.active_work = Box::new(|_| false);
        options.launch_burst = Box::new(|| false);
        options.launch_burst_window = Duration::from_millis(400);
        options.thresholds = Box::new(|| {
            use super::super::thresholds::{InputMode, Thresholds};
            let mut t = Thresholds::default();
            t.swap.mode = InputMode::Off;
            t.compressor_segments.mode = InputMode::Off;
            t.load.mode = InputMode::Off;
            t.thermal.mode = InputMode::Off;
            t.battery.mode = InputMode::Off;
            t.disk.mode = InputMode::Off;
            t.disk_guard.fill.mode = InputMode::Off;
            t.disk_guard.coverage.mode = InputMode::Off;
            t
        });
        options.sensor_factory = Some(Box::new(|_| {
            Box::new(super::super::sensor::ReplaySensor::new(vec![HostSample {
                pressure: Reading::Value(Level::Normal),
                ..HostSample::default()
            }]))
        }));

        let sampler = start(options).unwrap();
        let reached_hibernated_idle =
            crate::test_support::wait_until(Duration::from_secs(10), || {
                sampler
                    .status()
                    .and_then(|s| s.snapshot)
                    .is_some_and(|sn| sn.cadence_ms == HIBERNATED_CADENCE_MS as u32)
            });
        assert!(
            reached_hibernated_idle,
            "hibernated sampler must reach HIBERNATED_CADENCE_MS before lease activity"
        );

        // Simulate an out-of-process `waylode-hook` creating a lease ticket in `<dir>/leases/queue/`.
        let wake_start = Instant::now();
        let lease_queue =
            super::super::lease::lease_dir(dir.path()).join(super::super::lease::QUEUE_DIR);
        std::fs::create_dir_all(&lease_queue).unwrap();
        std::fs::write(lease_queue.join("1-99999.json"), "{}").unwrap();

        let woke_on_lease = crate::test_support::wait_until(Duration::from_secs(3), || {
            sampler
                .status()
                .and_then(|s| s.snapshot)
                .is_some_and(|sn| sn.cadence_ms == 80)
        });
        assert!(
            woke_on_lease,
            "out-of-process lease directory activity must wake hibernated sampler to normal cadence"
        );
        assert!(
            wake_start.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(3)),
            "lease wake took {:?}, expected prompt wake well below 20s HibernatedIdle",
            wake_start.elapsed()
        );

        sampler.stop();
    }

    #[cfg(unix)]
    fn lease_folders(dir: &Path) -> PathBuf {
        let queue = super::super::lease::lease_dir(dir).join(super::super::lease::QUEUE_DIR);
        std::fs::create_dir_all(&queue).unwrap();
        queue
    }

    #[cfg(unix)]
    #[test]
    fn a_lease_watch_looks_seldom_only_while_it_is_watching() {
        let dir = tempfile::tempdir().unwrap();
        let mut watch = LeaseWatch::new(dir.path());
        assert_eq!(watch.arm(), LEASE_CHECK_INTERVAL, "no folder to watch");

        let queue = lease_folders(dir.path());
        assert_eq!(watch.arm(), LEASE_NET_INTERVAL, "the folder appeared");
        std::fs::write(queue.join("1-1.json"), "{}").unwrap();
        assert!(
            crate::test_support::wait_until(Duration::from_secs(10), || watch.stirred()),
            "a new ticket is heard of"
        );

        std::fs::remove_dir_all(super::super::lease::lease_dir(dir.path())).unwrap();
        assert_eq!(watch.arm(), LEASE_CHECK_INTERVAL, "the folder went");
        lease_folders(dir.path());
        assert_eq!(watch.arm(), LEASE_NET_INTERVAL, "and came back");

        watch.failed.store(true, Ordering::Release);
        assert_eq!(watch.arm(), LEASE_CHECK_INTERVAL, "a failed watcher");
        assert!(watch.armed.is_none());
    }

    /// The net under the watcher: every event is lost, and the lease is still
    /// read, at the latest one [`LEASE_NET_INTERVAL`] on.
    #[cfg(unix)]
    #[test]
    fn a_lease_the_watcher_never_reports_is_still_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let queue = lease_folders(dir.path());
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(80);
        options.calm_active_cadence = Duration::from_millis(4_000);
        options.hibernated_cadence = Duration::from_secs(120);
        options.hibernated = Box::new(|| true);
        options.awake_active = Box::new(|| false);
        options.active_work = Box::new(|_| false);
        options.launch_burst = Box::new(|| false);
        options.lease_watch_deaf = true;
        options.thresholds = Box::new(|| {
            use super::super::thresholds::{InputMode, Thresholds};
            let mut t = Thresholds::default();
            t.swap.mode = InputMode::Off;
            t.compressor_segments.mode = InputMode::Off;
            t.load.mode = InputMode::Off;
            t.thermal.mode = InputMode::Off;
            t.battery.mode = InputMode::Off;
            t.disk.mode = InputMode::Off;
            t.disk_guard.fill.mode = InputMode::Off;
            t.disk_guard.coverage.mode = InputMode::Off;
            t
        });
        options.sensor_factory = Some(Box::new(|_| {
            Box::new(super::super::sensor::ReplaySensor::new(vec![HostSample {
                pressure: Reading::Value(Level::Normal),
                ..HostSample::default()
            }]))
        }));

        let sampler = start(options).unwrap();
        let cadence = || {
            sampler
                .status()
                .and_then(|s| s.snapshot)
                .map(|snapshot| snapshot.cadence_ms)
        };
        assert!(
            crate::test_support::wait_until(Duration::from_secs(10), || cadence() == Some(120_000)),
            "the sampler must be asleep at the hibernated cadence: {:?}",
            cadence()
        );
        std::thread::sleep(Duration::from_millis(500));
        std::fs::write(queue.join("1-99999.json"), "{}").unwrap();
        assert!(
            crate::test_support::wait_until(LEASE_NET_INTERVAL + Duration::from_secs(20), || {
                cadence() == Some(80)
            }),
            "a lease nothing reported must still wake the sampler: {:?}",
            cadence()
        );
        sampler.stop();
    }

    #[cfg(unix)]
    #[test]
    fn hibernated_idle_does_not_tick_for_a_lease_check() {
        let dir = tempfile::tempdir().unwrap();
        let ticks = Arc::new(AtomicU64::new(0));
        let ticks_counter = ticks.clone();
        let mut options = SamplerOptions::new(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(80);
        options.calm_active_cadence = Duration::from_millis(4_000);
        options.hibernated_cadence = Duration::from_millis(HIBERNATED_CADENCE_MS);
        options.hibernated = Box::new(|| true);
        options.awake_active = Box::new(|| false);
        options.active_work = Box::new(|_| false);
        options.launch_burst = Box::new(|| false);
        options.on_tick = Some(Box::new(move |_| {
            ticks_counter.fetch_add(1, Ordering::SeqCst);
        }));
        options.thresholds = Box::new(|| {
            use super::super::thresholds::{InputMode, Thresholds};
            let mut t = Thresholds::default();
            t.swap.mode = InputMode::Off;
            t.compressor_segments.mode = InputMode::Off;
            t.load.mode = InputMode::Off;
            t.thermal.mode = InputMode::Off;
            t.battery.mode = InputMode::Off;
            t.disk.mode = InputMode::Off;
            t.disk_guard.fill.mode = InputMode::Off;
            t.disk_guard.coverage.mode = InputMode::Off;
            t
        });
        options.sensor_factory = Some(Box::new(|_| {
            Box::new(super::super::sensor::ReplaySensor::new(vec![HostSample {
                pressure: Reading::Value(Level::Normal),
                ..HostSample::default()
            }]))
        }));

        let sampler = start(options).unwrap();
        let reached_hibernated_idle =
            crate::test_support::wait_until(Duration::from_secs(10), || {
                sampler
                    .status()
                    .and_then(|s| s.snapshot)
                    .is_some_and(|sn| sn.cadence_ms == HIBERNATED_CADENCE_MS as u32)
            });
        assert!(
            reached_hibernated_idle,
            "hibernated sampler must reach HIBERNATED_CADENCE_MS"
        );

        // The wake signal is process-wide and tests running beside this one
        // send it too, each good for one tick; the pause lets a tick already
        // on its way land before the count starts.
        let signals = || {
            *wake_signal()
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        let signals_before = signals();
        std::thread::sleep(Duration::from_millis(500));
        let before = ticks.load(Ordering::SeqCst);
        // Longer than LEASE_CHECK_INTERVAL, so a check has run: it finds
        // nothing, and finding nothing costs two `stat` calls, not a tick.
        std::thread::sleep(Duration::from_millis(2_300));
        let own_ticks = ticks.load(Ordering::SeqCst) - before;
        let signalled = signals() - signals_before;
        assert!(
            own_ticks <= signalled,
            "hibernated idle sampler ticked {own_ticks} times for {signalled} signals during the 20 s sleep window"
        );
        assert!(
            !sampler.history().is_empty(),
            "sampler must record recent pulses in its bounded history ring"
        );

        sampler.stop();
    }

    #[test]
    fn pulse_history_ring_buffer_caps_at_max_and_deduplicates_reader_ticks() {
        let mut ring = VecDeque::with_capacity(MAX_PULSE_HISTORY);
        let mut last_seq = None;
        let base = HostLoadPulse {
            state: SensorState::Fresh,
            pressure: PressureInput::Normal,
            level: Some(Level::Normal),
            age_ms: Some(100),
            enabled: true,
            compressor_thrash: false,
            role: Role::Writer,
            governor: GovernorPulse {
                admit: true,
                shed_background: false,
                shed_reactive: false,
                binding: None,
                refusing_for_s: None,
                notice: false,
                overridden: false,
                largest_foreign: None,
            },
            power: Some(Power::Ac),
            thermal: Some(Thermal::Nominal),
            load_per_core: Some(0.5),
            cpu_pct: Some(20.0),
            gpu_pct: Some(5.0),
            mem_used_bytes: Some(16 << 30),
            mem_total_bytes: Some(32 << 30),
            swap_used_bytes: Some(0),
            thermal_temp_c: Some(50.0),
            disk_free_bytes: Some(100 << 30),
            disk_total_bytes: Some(500 << 30),
            disk_write_rate: None,
            disk_fill_rate: None,
            snapshot_seq: Some(1),
        };

        for i in 0..(MAX_PULSE_HISTORY + 15) {
            let mut p = base;
            p.cpu_pct = Some(i as f64);
            p.snapshot_seq = Some(i as u64);
            push_pulse_history(&mut ring, &mut last_seq, p);
        }
        assert_eq!(ring.len(), MAX_PULSE_HISTORY);
        assert_eq!(ring.front().and_then(|p| p.cpu_pct), Some(15.0));
        assert_eq!(
            ring.back().and_then(|p| p.cpu_pct),
            Some((MAX_PULSE_HISTORY + 14) as f64)
        );

        // Reader ticks with unchanged snapshot_seq are deduplicated.
        let mut reader_ring = VecDeque::with_capacity(MAX_PULSE_HISTORY);
        let mut reader_seq = None;
        let mut r1 = base;
        r1.role = Role::Reader;
        r1.snapshot_seq = Some(42);
        push_pulse_history(&mut reader_ring, &mut reader_seq, r1);
        push_pulse_history(&mut reader_ring, &mut reader_seq, r1);
        assert_eq!(reader_ring.len(), 1);

        // Repeated non-live ticks collapse to a single gap entry.
        let mut dead = base;
        dead.state = SensorState::Dead;
        push_pulse_history(&mut reader_ring, &mut reader_seq, dead);
        push_pulse_history(&mut reader_ring, &mut reader_seq, dead);
        assert_eq!(reader_ring.len(), 2);
    }

    #[test]
    fn an_unchanged_pulse_is_sent_again_once_the_limit_has_passed() {
        let pulse = pulse_of(&status());
        let under = PULSE_RESEND_AFTER - Duration::from_millis(1);
        assert!(should_send_pulse(None, &pulse, None));
        assert!(!should_send_pulse(
            Some(&pulse),
            &pulse,
            Some(Duration::ZERO)
        ));
        assert!(!should_send_pulse(Some(&pulse), &pulse, Some(under)));
        assert!(should_send_pulse(
            Some(&pulse),
            &pulse,
            Some(PULSE_RESEND_AFTER)
        ));
        let mut changed = pulse;
        changed.enabled = !changed.enabled;
        assert!(should_send_pulse(
            Some(&pulse),
            &changed,
            Some(Duration::ZERO)
        ));
    }

    #[test]
    fn should_emit_pulse_suppresses_steady_ticks_and_emits_on_display_or_governor_changes() {
        let base = HostLoadPulse {
            state: SensorState::Fresh,
            pressure: PressureInput::Normal,
            level: Some(Level::Normal),
            age_ms: Some(100),
            enabled: true,
            compressor_thrash: false,
            role: Role::Writer,
            governor: GovernorPulse {
                admit: true,
                shed_background: false,
                shed_reactive: false,
                binding: None,
                refusing_for_s: None,
                notice: false,
                overridden: false,
                largest_foreign: None,
            },
            power: Some(Power::Ac),
            thermal: Some(Thermal::Nominal),
            load_per_core: Some(0.50),
            cpu_pct: Some(25.1),
            gpu_pct: Some(12.2),
            mem_used_bytes: Some(18 << 30),
            mem_total_bytes: Some(36 << 30),
            swap_used_bytes: Some(0),
            thermal_temp_c: Some(54.1),
            disk_free_bytes: Some(180 << 30),
            disk_total_bytes: Some(500 << 30),
            disk_write_rate: Some(1024),
            disk_fill_rate: Some(0),
            snapshot_seq: Some(1),
        };

        // First pulse always emits.
        assert!(should_emit_pulse(None, &base));

        // Steady tick with updated age_ms, snapshot_seq, sub-rounding jitter,
        // and non-status-bar metrics must NOT emit.
        let mut steady = base;
        steady.age_ms = Some(2_100);
        steady.snapshot_seq = Some(2);
        steady.cpu_pct = Some(25.3);
        steady.gpu_pct = Some(12.4);
        steady.thermal_temp_c = Some(54.4);
        steady.swap_used_bytes = Some(64 << 20);
        steady.disk_write_rate = Some(4096);
        assert!(!should_emit_pulse(Some(&base), &steady));

        // Governor admission refusal (StatusBar forced-visibility override) emits immediately.
        let mut refused = base;
        refused.governor.admit = false;
        assert!(should_emit_pulse(Some(&base), &refused));

        // Governor refusal notice emits immediately.
        let mut notice = refused;
        notice.governor.notice = true;
        assert!(should_emit_pulse(Some(&refused), &notice));

        // Governor override toggle emits immediately.
        let mut overridden = refused;
        overridden.governor.overridden = true;
        assert!(should_emit_pulse(Some(&refused), &overridden));

        // Pressure / level tier change emits immediately.
        let mut warn_level = base;
        warn_level.level = Some(Level::Warn);
        warn_level.pressure = PressureInput::Warn;
        assert!(should_emit_pulse(Some(&base), &warn_level));

        // Displayed CPU % change emits immediately.
        let mut cpu_moved = base;
        cpu_moved.cpu_pct = Some(26.0);
        assert!(should_emit_pulse(Some(&base), &cpu_moved));
    }

    #[test]
    fn notify_launch_burst_updates_global_atomic_deadline() {
        let before = LAUNCH_BURST_UNTIL_MS.load(Ordering::Acquire);
        notify_launch_burst_for(Duration::from_millis(50));
        let after = LAUNCH_BURST_UNTIL_MS.load(Ordering::Acquire);
        assert!(
            after >= before && after > launch_burst_now_ms().saturating_sub(50),
            "notify_launch_burst must advance the atomic wake deadline"
        );
    }

    #[test]
    fn app_host_load_gate_follows_sensor_and_stored_settings() {
        if Platform::current() == Platform::Unavailable {
            return;
        }
        let _app_lock = lock_app_sampler_for_test();
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let repo_str = repo.path().to_string_lossy().into_owned();
        let tools_json = dir.path().join("tools.json");

        std::fs::write(
            &tools_json,
            r#"{"version":1,"host_load":{"enabled":true,"govern_launches":true}}"#,
        )
        .unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
            .invalidating(crate::tool_config::invalidate_cache);

        struct ConstantCriticalSensor;
        impl Sensor for ConstantCriticalSensor {
            fn sample(&mut self) -> HostSample {
                HostSample {
                    pressure: Reading::Value(Level::Critical),
                    ..HostSample::default()
                }
            }
        }

        let mut options = crate::host_load_sampler_options(dir.path().to_path_buf());
        options.cadence = Duration::from_millis(20);
        options.hibernated = Box::new(|| false);
        options.awake_active = Box::new(|| true);
        options.sensor_factory = Some(Box::new(|_| Box::new(ConstantCriticalSensor)));
        options.platform_override = Some(Platform::Governed);

        let handle = start_app(options).expect("start_app with stored host_load settings");

        // Under critical sensor pressure with govern_launches=true, governor::admit refuses.
        let refused = crate::test_support::wait_until(Duration::from_secs(10), || {
            governor::admit(governor::Site::PtySpawn, &repo_str).is_err()
        });
        assert!(
            refused,
            "governor::admit must refuse when start_app sees critical pressure and govern_launches=true; status={:?}",
            status().governor.verdict
        );

        // Flipping govern_launches=false in tools.json must be picked up live by the app sampler.
        std::fs::write(
            &tools_json,
            r#"{"version":1,"host_load":{"enabled":true,"govern_launches":false}}"#,
        )
        .unwrap();
        crate::tool_config::invalidate_cache();
        let admitted_when_off = crate::test_support::wait_until(Duration::from_secs(10), || {
            governor::admit(governor::Site::PtySpawn, &repo_str).is_ok()
        });
        assert!(
            admitted_when_off,
            "governor::admit must admit once tools.json sets govern_launches=false; status={:?}",
            status().governor.verdict
        );

        // Flipping govern_launches=true again must resume refusing launches.
        std::fs::write(
            &tools_json,
            r#"{"version":1,"host_load":{"enabled":true,"govern_launches":true}}"#,
        )
        .unwrap();
        crate::tool_config::invalidate_cache();
        let refused_again = crate::test_support::wait_until(Duration::from_secs(10), || {
            governor::admit(governor::Site::PtySpawn, &repo_str).is_err()
        });
        assert!(
            refused_again,
            "governor::admit must refuse again once tools.json restores govern_launches=true; status={:?}",
            status().governor.verdict
        );

        handle.stop();
    }
}
