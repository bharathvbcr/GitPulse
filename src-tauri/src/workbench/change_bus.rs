//! Central workbench change bus and wake scheduler.
//!
//! Coordinates change notifications and desktop lifecycle transitions across
//! all background workbench and desktop services (`workbench-external-changes`,
//! `workbench-verification`, `workbench-ci-watch`, `workbench-notifications`,
//! `waylode-awake-monitor`, and `sysload::sampler`) so idle worker threads
//! block on event-driven wake handles instead of waking on independent 3–5 s
//! polling timers.
//!
//! Design guarantees:
//! - Publishing never blocks the caller or holds a SQLite lock during
//!   subscriber notification.
//! - Rapid bursts of identical events (e.g. `StoreCommitted`) coalesce into a
//!   single subscriber generation increment and wakeup, preventing queue
//!   overflow and wakeup storms.
//! - Subscribers are held via `Weak` references; a slow, dropped, or panicking
//!   subscriber cannot stall delivery to other subscribers, and supervisor
//!   restarts re-subscribe cleanly.
//! - The single [`StoreObserver`] owns the one [`ChangeProbe`] connection and
//!   WAL [`Fingerprint`] check, never creates `workbench.sqlite`, and
//!   preserves [`FileId::replaced_by`] handling.

use super::store_probe::{ChangeProbe, FileId};
use std::ops::{BitOr, BitOrAssign};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime};

/// A file written this recently when it was last looked at is read regardless
/// of whether its size and modification time moved: a second write inside the
/// filesystem's timestamp granularity would leave both as they were.
const RACY: Duration = Duration::from_secs(2);

/// Bitmask of event categories a subscriber cares about or has received.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct EventKinds(u8);

impl EventKinds {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const STORE_COMMITTED: Self = Self(1 << 0);
    pub(crate) const VISIBILITY_CHANGED: Self = Self(1 << 1);
    pub(crate) const HIBERNATION_CHANGED: Self = Self(1 << 2);
    pub(crate) const CONFIG_CHANGED: Self = Self(1 << 3);
    pub(crate) const SHUTDOWN: Self = Self(1 << 4);
    #[cfg(test)]
    pub(crate) const ALL: Self = Self(0b1_1111);

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub(crate) const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub(crate) const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOr for EventKinds {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

impl BitOrAssign for EventKinds {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Typed wake event published through [`WorkbenchChangeBus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeEvent {
    StoreCommitted {
        sequence: Option<u64>,
        external: bool,
    },
    VisibilityChanged {
        visible: bool,
    },
    HibernationChanged {
        hibernated: bool,
    },
    ConfigChanged,
    Shutdown,
}

impl ChangeEvent {
    pub(crate) const fn kind(self) -> EventKinds {
        match self {
            Self::StoreCommitted { .. } => EventKinds::STORE_COMMITTED,
            Self::VisibilityChanged { .. } => EventKinds::VISIBILITY_CHANGED,
            Self::HibernationChanged { .. } => EventKinds::HIBERNATION_CHANGED,
            Self::ConfigChanged => EventKinds::CONFIG_CHANGED,
            Self::Shutdown => EventKinds::SHUTDOWN,
        }
    }
}

/// Result returned when a [`WakeHandle`] finishes waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WakeOutcome {
    pub events: EventKinds,
    pub generation: u64,
    pub timed_out: bool,
    pub shutdown: bool,
}

#[derive(Default)]
struct SubscriberInner {
    pending: EventKinds,
    generation: u64,
    shutdown: bool,
}

struct SubscriberState {
    #[allow(dead_code)]
    name: &'static str,
    interest: EventKinds,
    inner: Mutex<SubscriberInner>,
    cvar: Condvar,
}

impl SubscriberState {
    fn notify(&self, event: ChangeEvent) {
        let kind = event.kind();
        let is_shutdown = kind == EventKinds::SHUTDOWN;
        if !is_shutdown && !self.interest.intersects(kind) {
            return;
        }
        let mut inner = crate::supervisor::lock_or_recover(&self.inner);
        let next_pending = inner.pending | kind;
        let shutdown_changed = is_shutdown && !inner.shutdown;
        if next_pending == inner.pending && !shutdown_changed {
            // Coalesce burst: the subscriber already has this event pending.
            return;
        }
        inner.pending = next_pending;
        if is_shutdown {
            inner.shutdown = true;
        }
        inner.generation = inner.generation.wrapping_add(1);
        drop(inner);
        self.cvar.notify_all();
    }
}

/// Per-subscriber wake handle backed by a [`Condvar`].
///
/// Dropping the handle automatically unregisters it from the bus on the next
/// publish or subscribe, so supervisor restarts re-subscribe cleanly.
pub(crate) struct WakeHandle {
    state: Arc<SubscriberState>,
    last_seen: u64,
}

impl WakeHandle {
    /// Non-blocking drain of any pending coalesced events.
    #[cfg(test)]
    pub(crate) fn try_take(&mut self) -> EventKinds {
        let mut inner = crate::supervisor::lock_or_recover(&self.state.inner);
        let events = inner.pending;
        inner.pending = EventKinds::NONE;
        self.last_seen = inner.generation;
        events
    }

    /// True if the bus has broadcast [`ChangeEvent::Shutdown`].
    pub(crate) fn is_shutdown(&self) -> bool {
        crate::supervisor::lock_or_recover(&self.state.inner).shutdown
    }

    /// Current coalesced subscriber generation (for tests and diagnostics).
    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        crate::supervisor::lock_or_recover(&self.state.inner).generation
    }

    /// Blocks until a matching event arrives, the bus shuts down, or `timeout`
    /// elapses. When `timeout` is `None`, blocks indefinitely with zero
    /// periodic wakeups.
    pub(crate) fn wait_timeout(&mut self, timeout: Option<Duration>) -> WakeOutcome {
        let deadline = timeout.and_then(|d| Instant::now().checked_add(d));
        let mut inner = crate::supervisor::lock_or_recover(&self.state.inner);
        loop {
            if !inner.pending.is_empty() || inner.shutdown || inner.generation != self.last_seen {
                let events = inner.pending;
                let shutdown = inner.shutdown || events.contains(EventKinds::SHUTDOWN);
                inner.pending = EventKinds::NONE;
                self.last_seen = inner.generation;
                return WakeOutcome {
                    events,
                    generation: self.last_seen,
                    timed_out: false,
                    shutdown,
                };
            }
            match (timeout, deadline) {
                (None, _) => {
                    inner = self
                        .state
                        .cvar
                        .wait(inner)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                (Some(d), None) if d.is_zero() => {
                    return WakeOutcome {
                        events: EventKinds::NONE,
                        generation: self.last_seen,
                        timed_out: true,
                        shutdown: inner.shutdown,
                    };
                }
                (Some(_), Some(at)) => {
                    let left = at.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return WakeOutcome {
                            events: EventKinds::NONE,
                            generation: self.last_seen,
                            timed_out: true,
                            shutdown: inner.shutdown,
                        };
                    }
                    inner = self
                        .state
                        .cvar
                        .wait_timeout(inner, left)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0;
                }
                (Some(d), None) => {
                    inner = self
                        .state
                        .cvar
                        .wait_timeout(inner, d)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0;
                }
            }
        }
    }

    /// Blocks until a matching event arrives, the bus shuts down, or `deadline`
    /// is reached. When `deadline` is `None`, blocks indefinitely.
    pub(crate) fn wait_until(&mut self, deadline: Option<Instant>) -> WakeOutcome {
        let timeout = deadline.map(|at| at.saturating_duration_since(Instant::now()));
        self.wait_timeout(timeout)
    }
}

type WakerFn = Box<dyn Fn(ChangeEvent) + Send + Sync>;

struct WakerEntry {
    #[allow(dead_code)]
    name: &'static str,
    interest: EventKinds,
    callback: WakerFn,
}

/// RAII registration for a lightweight non-blocking callback waker (used by
/// services that already own an `mpsc` channel or custom `Condvar`).
///
/// Dropping this handle unregisters the callback cleanly.
pub(crate) struct WakerRegistration {
    _entry: Arc<WakerEntry>,
}

/// Size and modification time of one file.
type Stamp = (u64, Option<SystemTime>);

/// The database and its write-ahead log, as `stat` sees them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Fingerprint {
    database: Stamp,
    wal: Option<Stamp>,
}

impl Fingerprint {
    fn of(database: &std::fs::Metadata, path: &Path) -> Self {
        let stamp = |meta: &std::fs::Metadata| (meta.len(), meta.modified().ok());
        Self {
            database: stamp(database),
            wal: std::fs::metadata(wal_of(path)).ok().as_ref().map(stamp),
        }
    }

    fn racy(&self, looked_at: SystemTime) -> bool {
        [Some(self.database), self.wal]
            .into_iter()
            .flatten()
            .any(|(_, modified)| match modified {
                None => true,
                Some(at) => looked_at.duration_since(at).map_or(true, |age| age < RACY),
            })
    }
}

/// The write-ahead log beside `path`, which is where a WAL-mode commit lands.
fn wal_of(path: &Path) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push("-wal");
    name.into()
}

fn open_probe(path: &Path) -> Result<ChangeProbe, String> {
    use rusqlite::OpenFlags;
    // Never pass SQLITE_OPEN_CREATE: probing must never create a profile.
    ChangeProbe::open(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        Duration::from_millis(250),
    )
}

/// One read-only observer of `workbench.sqlite`'s commit counter (`PRAGMA data_version`),
/// gated by a WAL [`Fingerprint`] check and [`FileId::replaced_by`] detection.
#[derive(Default)]
pub(crate) struct StoreObserver {
    connection: Option<ChangeProbe>,
    last: Option<i64>,
    seen: Option<(Fingerprint, SystemTime)>,
    reads: u64,
}

impl StoreObserver {
    /// True when another connection committed since the previous poll.
    ///
    /// The first successful poll establishes a baseline. A missing profile is
    /// never created. A profile replaced on disk is reopened and counted as a
    /// change.
    pub(crate) fn poll(&mut self, path: &Path) -> Result<bool, String> {
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.seen = None;
                let had = self.connection.take().is_some();
                return Ok(had);
            }
            Err(error) => return Err(format!("cannot inspect {}: {error}", path.display())),
        };
        let identity = FileId::of_metadata(&meta);
        let replaced = self
            .connection
            .as_ref()
            .is_some_and(|probe| probe.opened_as().replaced_by(&identity));
        if replaced {
            self.connection = None;
        }
        if self.connection.is_none() {
            self.connection = Some(open_probe(path)?);
            self.last = None;
            self.seen = None;
        }
        let fingerprint = Fingerprint::of(&meta, path);
        if let Some((before, looked_at)) = self.seen {
            if before == fingerprint && !fingerprint.racy(looked_at) {
                return Ok(false);
            }
        }
        let probe = self.connection.as_ref().expect("connection just ensured");
        self.reads += 1;
        let version = match probe.data_version() {
            Ok(version) => version,
            Err(error) => {
                self.connection = None;
                self.seen = None;
                return Err(error);
            }
        };
        let changed = replaced || self.last.is_some_and(|last| last != version);
        self.last = Some(version);
        self.seen = Some((fingerprint, SystemTime::now()));
        Ok(changed)
    }

    #[cfg(test)]
    pub(crate) fn reads(&self) -> u64 {
        self.reads
    }
}

/// Central coordinator for workbench store commits and desktop lifecycle events.
pub(crate) struct WorkbenchChangeBus {
    visible: AtomicBool,
    hibernated: AtomicBool,
    shutdown: AtomicBool,
    generation: AtomicU64,
    store_generation: AtomicU64,
    subscribers: Mutex<Vec<Weak<SubscriberState>>>,
    wakers: Mutex<Vec<Weak<WakerEntry>>>,
    observer: Mutex<StoreObserver>,
}

impl Default for WorkbenchChangeBus {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkbenchChangeBus {
    pub(crate) fn new() -> Self {
        Self {
            visible: AtomicBool::new(true),
            hibernated: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            store_generation: AtomicU64::new(0),
            subscribers: Mutex::new(Vec::new()),
            wakers: Mutex::new(Vec::new()),
            observer: Mutex::new(StoreObserver::default()),
        }
    }

    /// Process-wide bus shared by desktop lifecycle hooks, `tool_config`,
    /// `sysload::sampler`, `desktop::awake`, and the live desktop
    /// `WorkbenchState`.
    pub(crate) fn shared() -> &'static Arc<Self> {
        static SHARED: OnceLock<Arc<WorkbenchChangeBus>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(Self::new()))
    }

    /// Subscribes a worker to `interest` events (plus `Shutdown`, which is
    /// always delivered).
    pub(crate) fn subscribe(&self, name: &'static str, interest: EventKinds) -> WakeHandle {
        let already_shutdown = self.shutdown.load(Ordering::Acquire);
        let state = Arc::new(SubscriberState {
            name,
            interest: interest | EventKinds::SHUTDOWN,
            inner: Mutex::new(SubscriberInner {
                pending: if already_shutdown {
                    EventKinds::SHUTDOWN
                } else {
                    EventKinds::NONE
                },
                generation: 0,
                shutdown: already_shutdown,
            }),
            cvar: Condvar::new(),
        });
        let mut subscribers = crate::supervisor::lock_or_recover(&self.subscribers);
        subscribers.retain(|weak| weak.strong_count() > 0);
        subscribers.push(Arc::downgrade(&state));
        WakeHandle {
            state,
            last_seen: 0,
        }
    }

    /// Registers a non-blocking waker callback for `interest` events (plus
    /// `Shutdown`). The callback must never block or acquire SQLite locks.
    pub(crate) fn register_waker(
        &self,
        name: &'static str,
        interest: EventKinds,
        callback: impl Fn(ChangeEvent) + Send + Sync + 'static,
    ) -> WakerRegistration {
        let entry = Arc::new(WakerEntry {
            name,
            interest: interest | EventKinds::SHUTDOWN,
            callback: Box::new(callback),
        });
        let mut wakers = crate::supervisor::lock_or_recover(&self.wakers);
        wakers.retain(|weak| weak.strong_count() > 0);
        wakers.push(Arc::downgrade(&entry));
        drop(wakers);
        if self.shutdown.load(Ordering::Acquire) {
            (entry.callback)(ChangeEvent::Shutdown);
        }
        WakerRegistration { _entry: entry }
    }

    /// Publishes an event to all matching subscribers without blocking the
    /// caller or holding any SQLite lock.
    pub(crate) fn publish(&self, event: ChangeEvent) -> u64 {
        match event {
            ChangeEvent::StoreCommitted { .. } => {
                self.store_generation.fetch_add(1, Ordering::AcqRel);
            }
            ChangeEvent::VisibilityChanged { visible } => {
                self.visible.store(visible, Ordering::Release);
            }
            ChangeEvent::HibernationChanged { hibernated } => {
                self.hibernated.store(hibernated, Ordering::Release);
            }
            ChangeEvent::ConfigChanged => {}
            ChangeEvent::Shutdown => {
                self.shutdown.store(true, Ordering::Release);
            }
        }
        let next_gen = self
            .generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);

        // Snapshot live subscribers under a brief lock, then notify outside it.
        let live_subs: Vec<Arc<SubscriberState>> = {
            let mut subscribers = crate::supervisor::lock_or_recover(&self.subscribers);
            let mut live = Vec::with_capacity(subscribers.len());
            subscribers.retain(|weak| match weak.upgrade() {
                Some(arc) => {
                    live.push(arc);
                    true
                }
                None => false,
            });
            live
        };
        for sub in live_subs {
            sub.notify(event);
        }

        // Snapshot live wakers under a brief lock, then invoke outside it.
        let kind = event.kind();
        let is_shutdown = kind == EventKinds::SHUTDOWN;
        let live_wakers: Vec<Arc<WakerEntry>> = {
            let mut wakers = crate::supervisor::lock_or_recover(&self.wakers);
            let mut live = Vec::with_capacity(wakers.len());
            wakers.retain(|weak| match weak.upgrade() {
                Some(arc) => {
                    if is_shutdown || arc.interest.intersects(kind) {
                        live.push(arc);
                    }
                    true
                }
                None => false,
            });
            live
        };
        for waker in live_wakers {
            // Isolate any panicking waker so other subscribers still receive
            // the event.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (waker.callback)(event);
            }));
        }

        next_gen
    }

    pub(crate) fn publish_store_committed(&self, sequence: Option<u64>, external: bool) -> u64 {
        self.publish(ChangeEvent::StoreCommitted { sequence, external })
    }

    pub(crate) fn set_visible(&self, visible: bool) -> u64 {
        self.publish(ChangeEvent::VisibilityChanged { visible })
    }

    pub(crate) fn set_hibernated(&self, hibernated: bool) -> u64 {
        self.publish(ChangeEvent::HibernationChanged { hibernated })
    }

    pub(crate) fn publish_config_changed(&self) -> u64 {
        self.publish(ChangeEvent::ConfigChanged)
    }

    pub(crate) fn shutdown(&self) -> u64 {
        self.publish(ChangeEvent::Shutdown)
    }

    #[cfg(test)]
    pub(crate) fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Acquire)
    }

    pub(crate) fn is_hibernated(&self) -> bool {
        self.hibernated.load(Ordering::Acquire)
    }

    pub(crate) fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    pub(crate) fn store_generation(&self) -> u64 {
        self.store_generation.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Runs one pass of the bus's single [`StoreObserver`] against `path`.
    ///
    /// Releases the observer lock before publishing `StoreCommitted` so no
    /// SQLite handle or observer lock is held during subscriber notification.
    pub(crate) fn poll_external(&self, path: &Path) -> Result<bool, String> {
        let changed = {
            let mut observer = crate::supervisor::lock_or_recover(&self.observer);
            observer.poll(path)?
        };
        if changed {
            self.publish_store_committed(None, true);
        }
        Ok(changed)
    }

    /// Total `PRAGMA data_version` reads executed by the owned [`StoreObserver`].
    #[cfg(test)]
    pub(crate) fn probe_reads(&self) -> u64 {
        crate::supervisor::lock_or_recover(&self.observer).reads()
    }
}

/// Process-wide shared [`WorkbenchChangeBus`].
pub(crate) fn shared() -> &'static Arc<WorkbenchChangeBus> {
    WorkbenchChangeBus::shared()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn write_sqlite(path: &Path, value: i64) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS t(v INTEGER);")
            .unwrap();
        conn.execute("INSERT INTO t(v) VALUES (?1)", [value])
            .unwrap();
    }

    #[test]
    fn rapid_store_commits_coalesce_into_single_subscriber_generation() {
        let bus = WorkbenchChangeBus::new();
        let mut handle = bus.subscribe("test-worker", EventKinds::STORE_COMMITTED);

        for seq in 1..=100 {
            bus.publish_store_committed(Some(seq), false);
        }

        // Bus store_generation tracks every commit for cache invalidation,
        // while the subscriber coalesced the burst into a single generation bump.
        assert_eq!(bus.store_generation(), 100);
        assert_eq!(handle.generation(), 1);

        let outcome = handle.wait_timeout(Some(Duration::from_millis(50)));
        assert!(!outcome.timed_out);
        assert!(!outcome.shutdown);
        assert_eq!(outcome.events, EventKinds::STORE_COMMITTED);
        assert_eq!(outcome.generation, 1);

        // No extra queued wakeups remain.
        let idle = handle.wait_timeout(Some(Duration::from_millis(10)));
        assert!(idle.timed_out);
        assert!(idle.events.is_empty());
    }

    #[test]
    fn broadcasts_store_committed_to_all_subscribers() {
        let bus = Arc::new(WorkbenchChangeBus::new());
        let mut h1 = bus.subscribe("w1", EventKinds::STORE_COMMITTED);
        let mut h2 = bus.subscribe("w2", EventKinds::STORE_COMMITTED);
        let mut h3 = bus.subscribe("w3", EventKinds::CONFIG_CHANGED);

        let t1 = std::thread::spawn(move || h1.wait_timeout(Some(Duration::from_secs(2))));
        let t2 = std::thread::spawn(move || h2.wait_timeout(Some(Duration::from_secs(2))));
        std::thread::sleep(Duration::from_millis(15));

        bus.publish_store_committed(Some(42), false);

        let o1 = t1.join().unwrap();
        let o2 = t2.join().unwrap();
        assert!(!o1.timed_out && o1.events.contains(EventKinds::STORE_COMMITTED));
        assert!(!o2.timed_out && o2.events.contains(EventKinds::STORE_COMMITTED));

        // Uninterested subscriber does not wake on StoreCommitted.
        let o3 = h3.wait_timeout(Some(Duration::from_millis(15)));
        assert!(o3.timed_out);
    }

    #[test]
    fn wakes_immediately_on_visibility_hibernation_config_and_shutdown() {
        let bus = Arc::new(WorkbenchChangeBus::new());
        let mut handle = bus.subscribe("lifecycle", EventKinds::ALL);

        let bus_clone = Arc::clone(&bus);
        let t = std::thread::spawn(move || {
            let vis = handle.wait_timeout(Some(Duration::from_secs(2)));
            let hib = handle.wait_timeout(Some(Duration::from_secs(2)));
            let cfg = handle.wait_timeout(Some(Duration::from_secs(2)));
            let sd = handle.wait_timeout(Some(Duration::from_secs(2)));
            (vis, hib, cfg, sd)
        });

        std::thread::sleep(Duration::from_millis(10));
        bus_clone.set_visible(false);
        assert!(!bus_clone.is_visible());

        std::thread::sleep(Duration::from_millis(10));
        bus_clone.set_hibernated(true);
        assert!(bus_clone.is_hibernated());

        std::thread::sleep(Duration::from_millis(10));
        bus_clone.publish_config_changed();

        std::thread::sleep(Duration::from_millis(10));
        bus_clone.shutdown();
        assert!(bus_clone.is_shutdown());

        let (vis, hib, cfg, sd) = t.join().unwrap();
        assert!(!vis.timed_out && vis.events.contains(EventKinds::VISIBILITY_CHANGED));
        assert!(!hib.timed_out && hib.events.contains(EventKinds::HIBERNATION_CHANGED));
        assert!(!cfg.timed_out && cfg.events.contains(EventKinds::CONFIG_CHANGED));
        assert!(!sd.timed_out && sd.shutdown && sd.events.contains(EventKinds::SHUTDOWN));
    }

    #[test]
    fn panicking_waker_does_not_stall_other_subscribers_and_resubscribe_works() {
        let bus = WorkbenchChangeBus::new();
        let seen = Arc::new(AtomicUsize::new(0));
        let seen_clone = Arc::clone(&seen);

        let _bad = bus.register_waker("panicker", EventKinds::STORE_COMMITTED, |_| {
            panic!("boom");
        });
        let _good = bus.register_waker("healthy", EventKinds::STORE_COMMITTED, move |_| {
            seen_clone.fetch_add(1, Ordering::AcqRel);
        });
        let handle = bus.subscribe("restarting", EventKinds::STORE_COMMITTED);

        bus.publish_store_committed(Some(1), false);
        assert_eq!(seen.load(Ordering::Acquire), 1);

        // Simulate supervisor restart: drop old handle and re-subscribe.
        drop(handle);
        let mut restarted = bus.subscribe("restarting", EventKinds::STORE_COMMITTED);
        bus.publish_store_committed(Some(2), false);
        let outcome = restarted.wait_timeout(Some(Duration::from_millis(50)));
        assert!(!outcome.timed_out);
        assert!(outcome.events.contains(EventKinds::STORE_COMMITTED));
        assert_eq!(seen.load(Ordering::Acquire), 2);
    }

    #[test]
    fn poll_external_never_creates_missing_db_and_broadcasts_on_external_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        let bus = WorkbenchChangeBus::new();
        let mut sub1 = bus.subscribe("sub1", EventKinds::STORE_COMMITTED);
        let mut sub2 = bus.subscribe("sub2", EventKinds::STORE_COMMITTED);

        assert!(!bus.poll_external(&path).unwrap());
        assert!(!path.exists(), "probing must never create workbench.sqlite");
        assert_eq!(bus.probe_reads(), 0);

        // Create database and take baseline.
        write_sqlite(&path, 1);
        assert!(!bus.poll_external(&path).unwrap(), "baseline poll");
        assert_eq!(bus.probe_reads(), 1);
        assert!(sub1.try_take().is_empty());

        // External commit from a second connection triggers one probe read and
        // wakes all subscribed workers.
        write_sqlite(&path, 2);
        let reads_before = bus.probe_reads();
        assert!(bus.poll_external(&path).unwrap());
        assert_eq!(bus.probe_reads() - reads_before, 1);

        let o1 = sub1.wait_timeout(Some(Duration::from_millis(50)));
        let o2 = sub2.wait_timeout(Some(Duration::from_millis(50)));
        assert!(!o1.timed_out && o1.events.contains(EventKinds::STORE_COMMITTED));
        assert!(!o2.timed_out && o2.events.contains(EventKinds::STORE_COMMITTED));
    }

    #[cfg(unix)]
    #[test]
    fn poll_external_reopens_replaced_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        write_sqlite(&path, 1);
        let bus = WorkbenchChangeBus::new();
        let mut sub = bus.subscribe("sub", EventKinds::STORE_COMMITTED);

        assert!(!bus.poll_external(&path).unwrap());
        let staged = dir.path().join("staged.sqlite");
        write_sqlite(&staged, 2);
        std::fs::rename(&staged, &path).unwrap();

        assert!(bus.poll_external(&path).unwrap());
        assert!(sub.try_take().contains(EventKinds::STORE_COMMITTED));
    }

    struct CountingVerificationBackend {
        host: crate::workbench::WorkbenchState,
    }

    impl crate::workbench::verification_driver::Backend for CountingVerificationBackend {
        fn start(
            &self,
            _params: serde_json::Value,
        ) -> Result<serde_json::Value, crate::workbench::WorkbenchError> {
            Ok(serde_json::json!({}))
        }
        fn head_of(&self, _worktree: &str) -> Result<String, crate::ipc_error::CommandError> {
            Err("unused".into())
        }
        fn base_of(
            &self,
            _worktree: &str,
            _head: &str,
        ) -> Result<String, crate::ipc_error::CommandError> {
            Err("unused".into())
        }
        fn now(&self) -> Instant {
            Instant::now()
        }
        fn cancelled(&self) -> bool {
            self.host.check_open().is_err() || self.host.change_bus().is_shutdown()
        }
    }

    struct CountingCiBackend {
        host: crate::workbench::WorkbenchState,
    }

    impl crate::workbench::ci_watch::Backend for CountingCiBackend {
        fn trusted(&self, _checkout: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn remote(&self, _checkout: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn runs(&self, _checkout: &str) -> crate::github::GitHubRunsReport {
            crate::github::GitHubRunsReport {
                available: true,
                checked: true,
                cli_present: true,
                owner: "acme".into(),
                repo: "app".into(),
                runs: Vec::new(),
                truncated: false,
                error: None,
                went_red: Vec::new(),
            }
        }
        fn take_finished(&self, _max: usize) -> Vec<crate::github::outcome::Finished> {
            Vec::new()
        }
        fn dropped(&self) -> u64 {
            0
        }
        fn wake(&self) {}
        fn now(&self) -> Instant {
            Instant::now()
        }
        fn unix_now(&self) -> i64 {
            1_700_000_000
        }
        fn cancelled(&self) -> bool {
            self.host.check_open().is_err() || self.host.change_bus().is_shutdown()
        }
    }

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while !pred() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        pred()
    }

    #[test]
    fn in_process_mutation_wakes_verification_ci_watch_and_notifications_without_timer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        let host = crate::workbench::WorkbenchState::for_profile(&path);
        // Seed the profile so workers open it on startup.
        host.request("items.list", r#"{"limit":1,"query":""}"#)
            .unwrap();

        let ver_sweeps = Arc::new(AtomicUsize::new(0));
        let ci_ticks = Arc::new(AtomicUsize::new(0));
        let notif_wakes = Arc::new(AtomicUsize::new(0));

        let (notif_tx, notif_rx) = std::sync::mpsc::sync_channel::<()>(8);
        let _notif_reg = host.change_bus().register_waker(
            "test-notifications",
            EventKinds::STORE_COMMITTED | EventKinds::VISIBILITY_CHANGED | EventKinds::SHUTDOWN,
            move |_| {
                let _ = notif_tx.try_send(());
            },
        );
        let notif_host = host.clone();
        let notif_counter = Arc::clone(&notif_wakes);
        let notif_thread = std::thread::spawn(move || {
            while !notif_host.change_bus().is_shutdown() {
                if notif_rx.recv().is_err() {
                    break;
                }
                if notif_host.change_bus().is_shutdown() {
                    break;
                }
                notif_counter.fetch_add(1, Ordering::AcqRel);
            }
        });

        let ver_host = host.clone();
        let ver_counter = Arc::clone(&ver_sweeps);
        let ver_thread = std::thread::spawn(move || {
            let backend = CountingVerificationBackend {
                host: ver_host.clone(),
            };
            crate::workbench::verification_driver::run_loop(ver_host, &backend, |_| {
                ver_counter.fetch_add(1, Ordering::AcqRel);
            });
        });

        let ci_host = host.clone();
        let ci_counter = Arc::clone(&ci_ticks);
        let ci_thread = std::thread::spawn(move || {
            let backend = CountingCiBackend {
                host: ci_host.clone(),
            };
            crate::workbench::ci_watch::run_loop(
                ci_host,
                &backend,
                || true,
                |_| {
                    ci_counter.fetch_add(1, Ordering::AcqRel);
                },
            );
        });

        // Wait for initial startup sweep on verification and ci_watch.
        assert!(wait_until(Duration::from_secs(2), || {
            ver_sweeps.load(Ordering::Acquire) >= 1 && ci_ticks.load(Ordering::Acquire) >= 1
        }));
        let ver_before = ver_sweeps.load(Ordering::Acquire);
        let ci_before = ci_ticks.load(Ordering::Acquire);
        let notif_before = notif_wakes.load(Ordering::Acquire);

        // Perform an in-process mutation through WorkbenchState::request.
        let started = Instant::now();
        host.request(
            "notifications.settings.put",
            r#"{"id":"profile","request_id":"bus-wake-test","expected_revision":1,"enabled":true}"#,
        )
        .unwrap();

        assert!(
            wait_until(Duration::from_millis(500), || {
                ver_sweeps.load(Ordering::Acquire) > ver_before
                    && ci_ticks.load(Ordering::Acquire) > ci_before
                    && notif_wakes.load(Ordering::Acquire) > notif_before
            }),
            "workers did not wake immediately after in-process mutation ({:?})",
            started.elapsed()
        );

        // Shutdown broadcasts exit to all worker threads promptly.
        let stopping = Instant::now();
        host.change_bus().shutdown();
        ver_thread.join().unwrap();
        ci_thread.join().unwrap();
        notif_thread.join().unwrap();
        assert!(
            stopping.elapsed() < Duration::from_secs(1),
            "shutdown took {:?}",
            stopping.elapsed()
        );
    }

    #[test]
    fn external_sqlite_commit_triggers_one_probe_read_and_notifies_all_workers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        let host = crate::workbench::WorkbenchState::for_profile(&path);
        host.request("items.list", r#"{"limit":1,"query":""}"#)
            .unwrap();
        // Establish baseline on the bus's single ChangeProbe.
        assert!(!host.change_bus().poll_external(&path).unwrap());

        let ver_sweeps = Arc::new(AtomicUsize::new(0));
        let ci_ticks = Arc::new(AtomicUsize::new(0));
        let notif_wakes = Arc::new(AtomicUsize::new(0));

        let notif_counter = Arc::clone(&notif_wakes);
        let _notif_reg = host.change_bus().register_waker(
            "ext-notifications",
            EventKinds::STORE_COMMITTED | EventKinds::SHUTDOWN,
            move |ev| {
                if matches!(ev, ChangeEvent::StoreCommitted { external: true, .. }) {
                    notif_counter.fetch_add(1, Ordering::AcqRel);
                }
            },
        );

        let ver_host = host.clone();
        let ver_counter = Arc::clone(&ver_sweeps);
        let ver_thread = std::thread::spawn(move || {
            let backend = CountingVerificationBackend {
                host: ver_host.clone(),
            };
            crate::workbench::verification_driver::run_loop(ver_host, &backend, |_| {
                ver_counter.fetch_add(1, Ordering::AcqRel);
            });
        });

        let ci_host = host.clone();
        let ci_counter = Arc::clone(&ci_ticks);
        let ci_thread = std::thread::spawn(move || {
            let backend = CountingCiBackend {
                host: ci_host.clone(),
            };
            crate::workbench::ci_watch::run_loop(
                ci_host,
                &backend,
                || true,
                |_| {
                    ci_counter.fetch_add(1, Ordering::AcqRel);
                },
            );
        });

        assert!(wait_until(Duration::from_secs(2), || {
            ver_sweeps.load(Ordering::Acquire) >= 1 && ci_ticks.load(Ordering::Acquire) >= 1
        }));
        let ver_before = ver_sweeps.load(Ordering::Acquire);
        let ci_before = ci_ticks.load(Ordering::Acquire);

        // External SQLite commit from a second connection.
        write_sqlite(&path, 99);
        let reads_before = host.change_bus().probe_reads();
        assert!(host.change_bus().poll_external(&path).unwrap());
        assert_eq!(
            host.change_bus().probe_reads() - reads_before,
            1,
            "external commit must trigger exactly one ChangeProbe read"
        );

        assert!(wait_until(Duration::from_millis(500), || {
            ver_sweeps.load(Ordering::Acquire) > ver_before
                && ci_ticks.load(Ordering::Acquire) > ci_before
                && notif_wakes.load(Ordering::Acquire) >= 1
        }));

        host.change_bus().shutdown();
        ver_thread.join().unwrap();
        ci_thread.join().unwrap();
    }

    #[test]
    fn idle_workers_perform_zero_periodic_wakeups_and_zero_queries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        let host = crate::workbench::WorkbenchState::for_profile(&path);
        host.request("items.list", r#"{"limit":1,"query":""}"#)
            .unwrap();

        let ver_sweeps = Arc::new(AtomicUsize::new(0));
        let ci_ticks = Arc::new(AtomicUsize::new(0));
        let notif_auth_calls = Arc::new(AtomicUsize::new(0));

        let (notif_tx, notif_rx) = std::sync::mpsc::sync_channel::<()>(8);
        let _notif_reg = host.change_bus().register_waker(
            "idle-notifications",
            EventKinds::STORE_COMMITTED | EventKinds::VISIBILITY_CHANGED | EventKinds::SHUTDOWN,
            move |_| {
                let _ = notif_tx.try_send(());
            },
        );
        let notif_host = host.clone();
        let auth_counter = Arc::clone(&notif_auth_calls);
        let notif_thread = std::thread::spawn(move || {
            // Mirrors notifications::run blocking on receiver.recv() when no
            // snooze, quiet-hour, or active-banner deadline exists.
            while !notif_host.change_bus().is_shutdown() {
                if notif_rx.recv().is_err() || notif_host.change_bus().is_shutdown() {
                    break;
                }
                auth_counter.fetch_add(1, Ordering::AcqRel);
            }
        });

        let ver_host = host.clone();
        let ver_counter = Arc::clone(&ver_sweeps);
        let ver_thread = std::thread::spawn(move || {
            let backend = CountingVerificationBackend {
                host: ver_host.clone(),
            };
            crate::workbench::verification_driver::run_loop(ver_host, &backend, |_| {
                ver_counter.fetch_add(1, Ordering::AcqRel);
            });
        });

        let ci_host = host.clone();
        let ci_counter = Arc::clone(&ci_ticks);
        let ci_thread = std::thread::spawn(move || {
            let backend = CountingCiBackend {
                host: ci_host.clone(),
            };
            crate::workbench::ci_watch::run_loop(
                ci_host,
                &backend,
                || true,
                |_| {
                    ci_counter.fetch_add(1, Ordering::AcqRel);
                },
            );
        });

        assert!(wait_until(Duration::from_secs(2), || {
            ver_sweeps.load(Ordering::Acquire) >= 1 && ci_ticks.load(Ordering::Acquire) >= 1
        }));
        // Let startup settle, then verify zero periodic wakeups while idle.
        std::thread::sleep(Duration::from_millis(40));
        let ver_idle = ver_sweeps.load(Ordering::Acquire);
        let ci_idle = ci_ticks.load(Ordering::Acquire);
        let auth_idle = notif_auth_calls.load(Ordering::Acquire);

        std::thread::sleep(Duration::from_millis(150));

        assert_eq!(ver_sweeps.load(Ordering::Acquire), ver_idle);
        assert_eq!(ci_ticks.load(Ordering::Acquire), ci_idle);
        assert_eq!(notif_auth_calls.load(Ordering::Acquire), auth_idle);

        host.change_bus().shutdown();
        ver_thread.join().unwrap();
        ci_thread.join().unwrap();
        notif_thread.join().unwrap();
    }
}
