//! A single multiplexed `kqueue` on the split ancestors of all narrowed
//! registrations (macOS).
//!
//! A narrowed registration registers the entries of the worktree root (and of
//! every other split ancestor, see [`super::scope`]) one by one, so a NEW entry
//! there lies under no registered path and the stream says nothing. Previously,
//! each narrowed watch opened its own `kqueue` and spawned its own
//! `gitpulse-fs-ancestors` OS thread.
//!
//! [`AncestorMux`] multiplexes all narrowed registrations onto ONE `kqueue`
//! descriptor and ONE `gitpulse-fs-ancestors` thread managed by
//! [`super::daemon::WatcherDaemon`]. Each [`AncestorWatch`] handle is a
//! lightweight registration against the shared mux.

use super::debouncer::Registration;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

/// How long a burst of vnode events is allowed to settle before the entry
/// names are compared: an atomic save's temporary file is gone by then.
const SETTLE_QUIET: Duration = Duration::from_millis(60);
const SETTLE_MAX: Duration = Duration::from_millis(300);
/// `EVFILT_USER` ident the stop and reconfigure signals use.
const WAKE_IDENT: libc::uintptr_t = 0;
const EVENT_BATCH: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct WatchId(u64);

struct WatchRequest {
    registration: Weak<Registration>,
    generation: u64,
    dirs: Vec<PathBuf>,
}

struct Shared {
    kq: OwnedFd,
    stop: AtomicBool,
    next_id: AtomicU64,
    /// Desired watches keyed by `WatchId`. The mux thread diffs this against
    /// its open descriptor table on wake.
    watches: Mutex<HashMap<WatchId, WatchRequest>>,
}

impl Shared {
    fn kevent(&self, change: &libc::kevent) -> bool {
        // SAFETY: `kq` is an open kqueue for as long as `self` lives; one
        // change is read from a valid pointer and no event list is written.
        unsafe {
            libc::kevent(
                self.kq.as_raw_fd(),
                change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            ) >= 0
        }
    }

    fn wake(&self) {
        let trigger = libc::kevent {
            ident: WAKE_IDENT,
            filter: libc::EVFILT_USER,
            flags: 0,
            fflags: libc::NOTE_TRIGGER,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let _ = self.kevent(&trigger);
    }
}

/// Shared `kqueue` multiplexer owning one OS thread for all narrowed watches.
pub(crate) struct AncestorMux {
    shared: Arc<Shared>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl AncestorMux {
    /// Opens one `kqueue` and spawns the single `gitpulse-fs-ancestors` thread.
    pub(crate) fn start() -> Result<Arc<Self>, String> {
        // SAFETY: `kqueue` takes no arguments and returns a new descriptor or -1.
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(format!(
                "could not open a kqueue: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: `raw` was just returned by `kqueue` and nothing else owns it.
        let kq = unsafe { OwnedFd::from_raw_fd(raw) };
        // Closed with the kqueue; not inherited by a spawned git.
        // SAFETY: `fcntl` on an owned open descriptor.
        unsafe { libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        let shared = Arc::new(Shared {
            kq,
            stop: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            watches: Mutex::new(HashMap::new()),
        });
        let wake = libc::kevent {
            ident: WAKE_IDENT,
            filter: libc::EVFILT_USER,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        if !shared.kevent(&wake) {
            return Err(format!(
                "could not register the kqueue wake event: {}",
                std::io::Error::last_os_error()
            ));
        }
        let thread_shared = Arc::clone(&shared);
        let thread =
            crate::supervisor::spawn_once("gitpulse-fs-ancestors", "watch ancestors", move || {
                run_mux(thread_shared)
            })
            .map_err(|e| format!("could not start the ancestor mux: {e}"))?;
        Ok(Arc::new(Self {
            shared,
            thread: Mutex::new(Some(thread)),
        }))
    }

    /// Registers a watch on `dirs` with this multiplexer.
    pub(crate) fn watch(
        self: &Arc<Self>,
        registration: Weak<Registration>,
        dirs: Vec<PathBuf>,
    ) -> AncestorWatch {
        let id = WatchId(self.shared.next_id.fetch_add(1, Ordering::Relaxed));
        {
            let mut watches = self
                .shared
                .watches
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            watches.insert(
                id,
                WatchRequest {
                    registration,
                    generation: 1,
                    dirs,
                },
            );
        }
        self.shared.wake();
        AncestorWatch {
            mux: Arc::clone(self),
            id,
        }
    }

    fn set_dirs(&self, id: WatchId, dirs: Vec<PathBuf>) {
        let changed = {
            let mut watches = self
                .shared
                .watches
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(req) = watches.get_mut(&id) {
                if req.dirs == dirs {
                    false
                } else {
                    req.generation += 1;
                    req.dirs = dirs;
                    true
                }
            } else {
                false
            }
        };
        if changed {
            self.shared.wake();
        }
    }

    fn remove(&self, id: WatchId) {
        let removed = self
            .shared
            .watches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id)
            .is_some();
        if removed {
            self.shared.wake();
        }
    }
}

impl Drop for AncestorMux {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wake();
        if let Some(thread) = self
            .thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            if thread.thread().id() != std::thread::current().id() {
                let deadline = Instant::now() + Duration::from_millis(500);
                while !thread.is_finished() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if thread.is_finished() {
                    let _ = thread.join();
                }
            }
        }
    }
}

/// Process-wide fallback mux for standalone `RepoFileWatcher` instances created
/// outside a [`super::daemon::WatcherDaemon`] (e.g. unit tests).
fn fallback_mux() -> Result<Arc<AncestorMux>, String> {
    static FALLBACK: OnceLock<Result<Arc<AncestorMux>, String>> = OnceLock::new();
    match FALLBACK.get_or_init(AncestorMux::start) {
        Ok(mux) => Ok(Arc::clone(mux)),
        Err(err) => Err(err.clone()),
    }
}

/// The handle a registration keeps; dropping it unregisters from the shared
/// [`AncestorMux`].
pub(crate) struct AncestorWatch {
    mux: Arc<AncestorMux>,
    id: WatchId,
}

impl AncestorWatch {
    /// Registers `dirs` on `mux` (or the shared fallback mux if `None`).
    pub(crate) fn start(
        registration: Weak<Registration>,
        dirs: Vec<PathBuf>,
        mux: Option<Arc<AncestorMux>>,
    ) -> Result<Self, String> {
        let mux = match mux {
            Some(mux) => mux,
            None => fallback_mux()?,
        };
        Ok(mux.watch(registration, dirs))
    }

    /// The directories to watch now; the mux thread reopens this watch's descriptors.
    pub(crate) fn set_dirs(&self, dirs: Vec<PathBuf>) {
        self.mux.set_dirs(self.id, dirs);
    }

    /// Unregisters this watch from the shared mux.
    pub(crate) fn stop(&self) {
        self.mux.remove(self.id);
    }

    /// No-op on the shared mux: the mux thread serves other watches and does
    /// not exit when a single watch stops.
    pub(crate) fn join(&mut self, _within: Duration) {
        self.stop();
    }
}

impl Drop for AncestorWatch {
    fn drop(&mut self) {
        self.stop();
    }
}

struct LiveWatch {
    registration: Weak<Registration>,
    generation: u64,
    fds: Vec<OwnedFd>,
    /// Immediate comparison due after (re)opening descriptors.
    report: bool,
    /// Burst settle state when `EVFILT_VNODE` fires for this watch.
    settle_first: Option<Instant>,
    settle_quiet_at: Option<Instant>,
}

fn open_all(shared: &Shared, dirs: &[PathBuf]) -> Vec<OwnedFd> {
    let mut open = Vec::with_capacity(dirs.len());
    for dir in dirs {
        let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else {
            continue;
        };
        // SAFETY: `path` is a NUL-terminated string that outlives the call.
        let raw: RawFd = unsafe { libc::open(path.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
        if raw < 0 {
            continue;
        }
        // SAFETY: `raw` was just returned by `open` and nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let watch = libc::kevent {
            ident: raw as libc::uintptr_t,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        if shared.kevent(&watch) {
            open.push(fd);
        }
    }
    open
}

fn wait_events(shared: &Shared, timeout: Option<Duration>) -> Option<(usize, Vec<RawFd>)> {
    let mut events: [libc::kevent; EVENT_BATCH] = [libc::kevent {
        ident: 0,
        filter: 0,
        flags: 0,
        fflags: 0,
        data: 0,
        udata: std::ptr::null_mut(),
    }; EVENT_BATCH];
    let spec = timeout.map(|timeout| libc::timespec {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_nsec: timeout.subsec_nanos() as libc::c_long,
    });
    let spec_ptr = spec
        .as_ref()
        .map_or(std::ptr::null(), |spec| spec as *const libc::timespec);
    // SAFETY: `events` has room for `EVENT_BATCH` entries, the kqueue is open,
    // and `spec_ptr` is null or points at a live `timespec`.
    let got = unsafe {
        libc::kevent(
            shared.kq.as_raw_fd(),
            std::ptr::null(),
            0,
            events.as_mut_ptr(),
            EVENT_BATCH as libc::c_int,
            spec_ptr,
        )
    };
    if got < 0 {
        return if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            Some((0, Vec::new()))
        } else {
            None
        };
    }
    let got = got as usize;
    let vnode_fds: Vec<RawFd> = events[..got]
        .iter()
        .filter(|event| event.filter == libc::EVFILT_VNODE)
        .map(|event| event.ident as RawFd)
        .collect();
    Some((got, vnode_fds))
}

fn run_mux(shared: Arc<Shared>) {
    let mut live: HashMap<WatchId, LiveWatch> = HashMap::new();
    let mut fd_to_watch: HashMap<RawFd, WatchId> = HashMap::new();

    loop {
        if shared.stop.load(Ordering::Acquire) {
            return;
        }

        // 1. Sync desired watches against live descriptors.
        let snapshot: HashMap<WatchId, (Weak<Registration>, u64, Vec<PathBuf>)> = {
            let watches = shared
                .watches
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            watches
                .iter()
                .map(|(&id, req)| {
                    (
                        id,
                        (req.registration.clone(), req.generation, req.dirs.clone()),
                    )
                })
                .collect()
        };

        // Drop removed watches (closing their fds removes their kevents).
        let removed_ids: Vec<WatchId> = live
            .keys()
            .filter(|id| !snapshot.contains_key(id))
            .copied()
            .collect();
        for id in removed_ids {
            if let Some(old) = live.remove(&id) {
                for fd in &old.fds {
                    fd_to_watch.remove(&fd.as_raw_fd());
                }
            }
        }

        // Open or reopen changed watches.
        for (id, (reg, gen, dirs)) in snapshot {
            let needs_open = live.get(&id).is_none_or(|w| w.generation != gen);
            if needs_open {
                if let Some(old) = live.remove(&id) {
                    for fd in &old.fds {
                        fd_to_watch.remove(&fd.as_raw_fd());
                    }
                }
                let fds = open_all(&shared, &dirs);
                for fd in &fds {
                    fd_to_watch.insert(fd.as_raw_fd(), id);
                }
                live.insert(
                    id,
                    LiveWatch {
                        registration: reg,
                        generation: gen,
                        fds,
                        report: true,
                        settle_first: None,
                        settle_quiet_at: None,
                    },
                );
            }
        }

        // 2. Compute earliest timeout across all live watches.
        let now = Instant::now();
        let mut earliest: Option<Instant> = None;
        let mut update_earliest = |at: Instant| {
            earliest = Some(match earliest {
                Some(prev) => prev.min(at),
                None => at,
            });
        };

        let mut dead_ids = Vec::new();
        for (&id, watch) in &live {
            if watch.report {
                update_earliest(now);
                continue;
            }
            if let Some(quiet_at) = watch.settle_quiet_at {
                let cap = watch
                    .settle_first
                    .map_or(quiet_at, |first| first + SETTLE_MAX);
                update_earliest(quiet_at.min(cap));
            }
            if let Some(reg) = watch.registration.upgrade() {
                if let Some(pending_at) = reg.pending_at() {
                    update_earliest(pending_at);
                }
            } else {
                dead_ids.push(id);
            }
        }
        for id in dead_ids {
            if let Some(old) = live.remove(&id) {
                for fd in &old.fds {
                    fd_to_watch.remove(&fd.as_raw_fd());
                }
            }
            shared
                .watches
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
        }

        let timeout = earliest.map(|at| at.saturating_duration_since(now));
        let Some((_got, vnode_fds)) = wait_events(&shared, timeout) else {
            log::warn!(target: "watcher", "the ancestor mux kqueue failed; it stops");
            return;
        };
        if shared.stop.load(Ordering::Acquire) {
            return;
        }

        // 3. Record vnode bursts per watch.
        let now = Instant::now();
        let mut touched_ids = HashSet::new();
        for fd in vnode_fds {
            if let Some(&id) = fd_to_watch.get(&fd) {
                touched_ids.insert(id);
            }
        }
        for id in touched_ids {
            if let Some(watch) = live.get_mut(&id) {
                watch.settle_first.get_or_insert(now);
                watch.settle_quiet_at = Some(now + SETTLE_QUIET);
            }
        }

        // 4. Fire watches whose settle window or pending_at has expired.
        let mut to_notify: Vec<(WatchId, bool)> = Vec::new();
        for (&id, watch) in &mut live {
            let mut changed = std::mem::take(&mut watch.report);
            if let Some(quiet_at) = watch.settle_quiet_at {
                let cap = watch
                    .settle_first
                    .map_or(quiet_at, |first| first + SETTLE_MAX);
                if now >= quiet_at.min(cap) {
                    watch.settle_first = None;
                    watch.settle_quiet_at = None;
                    changed = true;
                }
            }
            let pending_due = watch
                .registration
                .upgrade()
                .and_then(|r| r.pending_at())
                .is_some_and(|at| now >= at);
            if changed || pending_due {
                to_notify.push((id, changed));
            }
        }

        for (id, changed) in to_notify {
            let Some(reg) = live.get(&id).and_then(|w| w.registration.upgrade()) else {
                continue;
            };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if changed {
                    reg.ancestors_changed();
                }
                reg.run_pending();
            }));
        }
    }
}
