//! A process-wide kqueue multiplexer on the split ancestors of narrowed
//! registrations (macOS).
//!
//! A narrowed registration registers the entries of the worktree root (and of
//! every other split ancestor, see [`super::scope`]) one by one, so a NEW entry
//! there lies under no registered path and the stream says nothing. One
//! process-wide [`AncestorMux`] owns a single `kqueue` descriptor and a single
//! `gitpulse-fs-ancestors` thread that watches every active narrowed watch's
//! ancestor directories with `EVFILT_VNODE`
//! (`NOTE_WRITE | NOTE_DELETE | NOTE_RENAME | NOTE_REVOKE`).
//!
//! Each `O_EVTONLY` descriptor is tagged via `kevent.udata` with a unique
//! non-zero watch ID, so the single mux thread dispatches `ancestors_changed()`
//! only to the owning `Weak<Registration>`. Every `O_EVTONLY` descriptor is
//! owned by its watch entry and closed immediately when that watch's
//! [`AncestorWatch`] handle is stopped or dropped, or when its `Weak` expires.
//! No locks are ever held across `ancestors_changed()` or `run_pending()` git
//! queries.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// How long a burst of vnode events is allowed to settle before the entry
/// names are compared: an atomic save's temporary file is gone by then.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const SETTLE_QUIET: Duration = Duration::from_millis(60);
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const SETTLE_MAX: Duration = Duration::from_millis(300);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug)]
struct SettleWindow {
    first_at: Instant,
    last_at: Instant,
}

/// Per-watch settle coalescing state owned exclusively by the mux thread.
///
/// Tracks bursts per watch ID independently so a burst in one narrowed
/// worktree never blocks dispatch or kqueue polling for sibling watches.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Default)]
struct SettleTracker {
    settling: HashMap<usize, SettleWindow>,
    immediate: HashSet<usize>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl SettleTracker {
    fn mark_immediate(&mut self, id: usize) {
        self.immediate.insert(id);
    }

    fn note_vnode(&mut self, id: usize, now: Instant) {
        self.settling
            .entry(id)
            .and_modify(|window| window.last_at = now)
            .or_insert(SettleWindow {
                first_at: now,
                last_at: now,
            });
    }

    fn remove(&mut self, id: usize) {
        self.settling.remove(&id);
        self.immediate.remove(&id);
    }

    /// Earliest instant at which any tracked watch will become ready.
    fn next_deadline(&self, now: Instant) -> Option<Instant> {
        if !self.immediate.is_empty() {
            return Some(now);
        }
        self.settling
            .values()
            .map(|window| (window.last_at + SETTLE_QUIET).min(window.first_at + SETTLE_MAX))
            .min()
    }

    /// Drains and returns all watch IDs whose settle window has elapsed (or
    /// that were marked for immediate comparison after descriptor reopen).
    fn take_ready(&mut self, now: Instant) -> Vec<usize> {
        let mut ready: Vec<usize> = self.immediate.drain().collect();
        let mut due_settling = Vec::new();
        for (&id, window) in &self.settling {
            let due_at = (window.last_at + SETTLE_QUIET).min(window.first_at + SETTLE_MAX);
            if now >= due_at {
                due_settling.push(id);
            }
        }
        for id in due_settling {
            self.settling.remove(&id);
            if !ready.contains(&id) {
                ready.push(id);
            }
        }
        ready
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{Duration, Instant, SettleTracker};
    use crate::watcher::debouncer::Registration;
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError, Weak};

    /// `EVFILT_USER` ident used to wake the single mux thread when entries are
    /// added, reconfigured, or removed.
    const WAKE_IDENT: libc::uintptr_t = 0;
    const EVENT_BATCH: usize = 64;

    /// One watched directory. Closing the descriptor automatically removes its
    /// `EVFILT_VNODE` kevent from the kqueue.
    struct Dir {
        _fd: OwnedFd,
    }

    struct WatchEntry {
        registration: Weak<Registration>,
        generation: u64,
        applied_gen: u64,
        dirs: Vec<PathBuf>,
        open_fds: Vec<Dir>,
    }

    /// Single process-wide kqueue multiplexer shared by all narrowed macOS
    /// watches.
    struct AncestorMux {
        kq: OwnedFd,
        alive: AtomicBool,
        next_id: AtomicUsize,
        entries: Mutex<HashMap<usize, WatchEntry>>,
    }

    static MUX: Mutex<Option<Arc<AncestorMux>>> = Mutex::new(None);
    #[cfg(test)]
    static THREAD_SPAWNS: AtomicUsize = AtomicUsize::new(0);

    impl AncestorMux {
        fn get_or_start() -> Result<Arc<Self>, String> {
            let mut guard = MUX.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(existing) = guard
                .as_ref()
                .filter(|existing| existing.alive.load(Ordering::Acquire))
            {
                return Ok(Arc::clone(existing));
            }
            let mux = Self::start_new()?;
            *guard = Some(Arc::clone(&mux));
            Ok(mux)
        }

        fn start_new() -> Result<Arc<Self>, String> {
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
            let mux = Arc::new(Self {
                kq,
                alive: AtomicBool::new(true),
                next_id: AtomicUsize::new(1),
                entries: Mutex::new(HashMap::new()),
            });
            let wake = libc::kevent {
                ident: WAKE_IDENT,
                filter: libc::EVFILT_USER,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            if !mux.kevent(&wake) {
                return Err(format!(
                    "could not register the kqueue wake event: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let thread_mux = Arc::clone(&mux);
            crate::supervisor::spawn_once("gitpulse-fs-ancestors", "watch ancestors", move || {
                run(thread_mux);
            })
            .map_err(|e| format!("could not start the ancestor watch mux: {e}"))?;
            #[cfg(test)]
            THREAD_SPAWNS.fetch_add(1, Ordering::Relaxed);
            Ok(mux)
        }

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

        fn register(&self, registration: Weak<Registration>, dirs: Vec<PathBuf>) -> usize {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            {
                let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
                entries.insert(
                    id,
                    WatchEntry {
                        registration,
                        generation: 1,
                        applied_gen: 0,
                        dirs,
                        open_fds: Vec::new(),
                    },
                );
            }
            self.wake();
            id
        }

        fn set_dirs(&self, id: usize, dirs: Vec<PathBuf>) {
            let changed = {
                let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(entry) = entries.get_mut(&id) {
                    if entry.dirs == dirs {
                        false
                    } else {
                        entry.dirs = dirs;
                        entry.generation += 1;
                        true
                    }
                } else {
                    false
                }
            };
            if changed {
                self.wake();
            }
        }

        fn unregister(&self, id: usize) {
            // Remove entry under lock, then drop outside lock so every
            // `O_EVTONLY` descriptor closes immediately without holding the
            // mutex or waiting on the mux thread.
            let removed = {
                let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
                entries.remove(&id)
            };
            if removed.is_some() {
                drop(removed);
                self.wake();
            }
        }
    }

    /// The handle a narrowed registration keeps; dropping it unregisters from
    /// the shared [`AncestorMux`] and closes all of its `O_EVTONLY` descriptors.
    pub(crate) struct AncestorWatch {
        mux: Arc<AncestorMux>,
        id: usize,
        active: AtomicBool,
    }

    impl AncestorWatch {
        /// Registers `dirs` with the process-wide [`AncestorMux`]. Fails (so
        /// the caller registers the whole worktree) if the shared kqueue or
        /// thread cannot be created.
        pub(crate) fn start(
            registration: Weak<Registration>,
            dirs: Vec<PathBuf>,
        ) -> Result<Self, String> {
            let mux = AncestorMux::get_or_start()?;
            let id = mux.register(registration, dirs);
            Ok(Self {
                mux,
                id,
                active: AtomicBool::new(true),
            })
        }

        /// The directories to watch now; the mux thread reopens this watch's
        /// `O_EVTONLY` descriptors.
        pub(crate) fn set_dirs(&self, dirs: Vec<PathBuf>) {
            if self.active.load(Ordering::Acquire) {
                self.mux.set_dirs(self.id, dirs);
            }
        }

        /// Unregisters this watch from the mux and closes its `O_EVTONLY`
        /// descriptors immediately. Does not stop the shared mux thread.
        pub(crate) fn stop(&self) {
            if self.active.swap(false, Ordering::AcqRel) {
                self.mux.unregister(self.id);
            }
        }

        /// Kept for API parity with `Registration::shutdown`; the shared mux
        /// thread is process-wide and is not joined when an individual watch
        /// closes.
        pub(crate) fn join(&mut self, _within: Duration) {
            self.stop();
        }
    }

    impl Drop for AncestorWatch {
        fn drop(&mut self) {
            self.stop();
        }
    }

    /// Opens `dirs` with `O_EVTONLY | O_CLOEXEC` and registers each with the
    /// shared kqueue, tagging `kevent.udata` with `watch_id`.
    fn open_all(mux: &AncestorMux, watch_id: usize, dirs: &[PathBuf]) -> Vec<Dir> {
        let mut open = Vec::with_capacity(dirs.len());
        for dir in dirs {
            let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else {
                continue;
            };
            // SAFETY: `path` is a NUL-terminated string that outlives the call.
            let raw: RawFd =
                unsafe { libc::open(path.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
            if raw < 0 {
                continue;
            }
            // SAFETY: `raw` was just returned by `open` and nothing else owns it.
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            let watch = libc::kevent {
                ident: raw as libc::uintptr_t,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: libc::NOTE_WRITE
                    | libc::NOTE_DELETE
                    | libc::NOTE_RENAME
                    | libc::NOTE_REVOKE,
                data: 0,
                udata: watch_id as *mut libc::c_void,
            };
            if mux.kevent(&watch) {
                open.push(Dir { _fd: fd });
            }
        }
        open
    }

    /// Waits on the shared kqueue. `None` indicates an unrecoverable kqueue
    /// error; `Some(ids)` returns the watch IDs from `EVFILT_VNODE` events.
    fn wait(mux: &AncestorMux, timeout: Option<Duration>) -> Option<Vec<usize>> {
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
        // SAFETY: `events` has room for `EVENT_BATCH` entries, the kqueue is
        // open, and `spec_ptr` is null or points at a live `timespec`.
        let got = unsafe {
            libc::kevent(
                mux.kq.as_raw_fd(),
                std::ptr::null(),
                0,
                events.as_mut_ptr(),
                EVENT_BATCH as libc::c_int,
                spec_ptr,
            )
        };
        if got < 0 {
            return if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                Some(Vec::new())
            } else {
                None
            };
        }
        let got = got as usize;
        let ids = events[..got]
            .iter()
            .filter(|event| event.filter == libc::EVFILT_VNODE)
            .map(|event| event.udata as usize)
            .filter(|&id| id != 0)
            .collect();
        Some(ids)
    }

    fn run(mux: Arc<AncestorMux>) {
        let mut tracker = SettleTracker::default();
        loop {
            // 1. Collect entries needing descriptor (re)open and reap dead Weaks.
            let mut to_open: Vec<(usize, u64, Vec<PathBuf>)> = Vec::new();
            let mut dead_entries: Vec<WatchEntry> = Vec::new();
            let mut live_regs: Vec<(usize, Arc<Registration>)> = Vec::new();
            {
                let mut entries = mux.entries.lock().unwrap_or_else(PoisonError::into_inner);
                let mut dead_ids = Vec::new();
                for (&id, entry) in entries.iter() {
                    let Some(reg) = entry.registration.upgrade() else {
                        dead_ids.push(id);
                        continue;
                    };
                    if entry.applied_gen != entry.generation {
                        to_open.push((id, entry.generation, entry.dirs.clone()));
                    }
                    live_regs.push((id, reg));
                }
                for id in dead_ids {
                    if let Some(entry) = entries.remove(&id) {
                        dead_entries.push(entry);
                    }
                    tracker.remove(id);
                }
            }
            // Drop dead entries' O_EVTONLY descriptors outside the lock.
            drop(dead_entries);

            // 2. Open/reopen descriptors outside the lock, then swap them in.
            for (id, gen, dirs) in to_open {
                let reopened = open_all(&mux, id, &dirs);
                let dropped_fds = {
                    let mut entries = mux.entries.lock().unwrap_or_else(PoisonError::into_inner);
                    match entries.get_mut(&id) {
                        Some(entry) if entry.generation == gen => {
                            entry.applied_gen = gen;
                            tracker.mark_immediate(id);
                            std::mem::replace(&mut entry.open_fds, reopened)
                        }
                        _ => {
                            // Entry was removed or reconfigured while opening;
                            // close the newly opened descriptors outside lock.
                            reopened
                        }
                    }
                };
                drop(dropped_fds);
            }

            // 3. Compute the earliest deadline across settling watches and
            // rate-bounded `pending_at()` registrations.
            let now = Instant::now();
            let mut earliest = tracker.next_deadline(now);
            for (_, reg) in &live_regs {
                if let Some(at) = reg.pending_at() {
                    earliest = Some(earliest.map_or(at, |cur| cur.min(at)));
                }
            }
            // Release Arc<Registration> refs before blocking in kevent so we
            // never keep a Registration alive while idle.
            drop(live_regs);

            let timeout = earliest.map(|at| at.saturating_duration_since(now));
            let Some(vnode_ids) = wait(&mux, timeout) else {
                log::warn!(target: "watcher", "the shared ancestor mux kqueue failed; stopping");
                mux.alive.store(false, Ordering::Release);
                return;
            };

            let after = Instant::now();
            for id in vnode_ids {
                tracker.note_vnode(id, after);
            }

            // 4. Collect ready watches and live registrations, then release
            // `mux.entries` BEFORE calling `pending_at()`, `ancestors_changed()`,
            // or `run_pending()` (which lock `Registration::state`, whereas
            // `Registration::sync_ancestors` locks `state` before `mux.entries`).
            let ready_ids = tracker.take_ready(after);
            let mut ready_regs: Vec<Arc<Registration>> = Vec::with_capacity(ready_ids.len());
            let mut all_live: Vec<Arc<Registration>> = Vec::new();
            {
                let entries = mux.entries.lock().unwrap_or_else(PoisonError::into_inner);
                for id in &ready_ids {
                    if let Some(entry) = entries.get(id) {
                        if let Some(reg) = entry.registration.upgrade() {
                            ready_regs.push(reg);
                        }
                    } else {
                        tracker.remove(*id);
                    }
                }
                for entry in entries.values() {
                    if let Some(reg) = entry.registration.upgrade() {
                        all_live.push(reg);
                    }
                }
            }

            for reg in &ready_regs {
                reg.ancestors_changed();
                reg.run_pending();
            }
            for reg in all_live {
                if reg.pending_at().is_some_and(|at| after >= at) {
                    reg.run_pending();
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn thread_spawn_count() -> usize {
        THREAD_SPAWNS.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn active_watch_count() -> usize {
        let guard = MUX.lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_ref().map_or(0, |mux| {
            mux.entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len()
        })
    }

    #[cfg(test)]
    pub(crate) fn open_fd_count() -> usize {
        let guard = MUX.lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_ref().map_or(0, |mux| {
            mux.entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
                .map(|entry| entry.open_fds.len())
                .sum()
        })
    }
}

#[cfg(target_os = "macos")]
pub(crate) use macos::AncestorWatch;

#[cfg(all(test, target_os = "macos"))]
pub(crate) use macos::{active_watch_count, open_fd_count, thread_spawn_count};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settle_tracker_coalesces_bursts_independently_per_watch() {
        let mut tracker = SettleTracker::default();
        let t0 = Instant::now();

        tracker.note_vnode(1, t0);
        tracker.note_vnode(2, t0 + Duration::from_millis(40));

        // At t0 + 60ms, watch 1 has been quiet for SETTLE_QUIET while watch 2 is still settling.
        let ready = tracker.take_ready(t0 + SETTLE_QUIET);
        assert_eq!(ready, vec![1]);
        assert_eq!(
            tracker.next_deadline(t0 + SETTLE_QUIET),
            Some(t0 + Duration::from_millis(40) + SETTLE_QUIET)
        );

        // Continuous burst on watch 2 still fires at SETTLE_MAX from its first event.
        let mut t = t0 + Duration::from_millis(80);
        while t < t0 + Duration::from_millis(40) + SETTLE_MAX {
            tracker.note_vnode(2, t);
            assert!(tracker.take_ready(t).is_empty());
            t += Duration::from_millis(40);
        }
        let ready = tracker.take_ready(t0 + Duration::from_millis(40) + SETTLE_MAX);
        assert_eq!(ready, vec![2]);
        assert!(tracker.next_deadline(t).is_none());
    }

    #[test]
    fn settle_tracker_immediate_and_remove_work_cleanly() {
        let mut tracker = SettleTracker::default();
        let t0 = Instant::now();
        tracker.mark_immediate(7);
        tracker.note_vnode(8, t0);
        assert_eq!(tracker.next_deadline(t0), Some(t0));
        tracker.remove(7);
        assert_eq!(tracker.next_deadline(t0), Some(t0 + SETTLE_QUIET));
        tracker.remove(8);
        assert_eq!(tracker.next_deadline(t0), None);
    }
}
