//! Shared main-window visibility and hibernation lifecycle state + wake beacon.
//!
//! Background services (`workbench-external-changes`, `workbench-verification`,
//! `workbench-ci-watch`, `workbench-notifications`, `sysload::sampler`, and
//! `waylode-awake-monitor`) read this state to relax their polling intervals
//! while the main window is hidden or hibernated, and block on [`LifecycleBeacon::wait`]
//! so show, hide, hibernate, wake, and shutdown transitions wake them immediately.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

type WakeHook = Arc<dyn Fn() + Send + Sync>;

/// Combines main-window visibility (`on_screen`), WebView hibernation
/// (`hibernated`), and a monotonically increasing generation counter +
/// condition variable so waiting background loops never miss a transition.
pub(crate) struct LifecycleBeacon {
    on_screen: AtomicBool,
    hibernated: AtomicBool,
    /// Moves on every visibility, hibernation, or explicit wake event.
    /// Held while `on_screen` or `hibernated` is written so callers never
    /// observe a flag out of step with the generation counter.
    generation: Mutex<u64>,
    moved: Condvar,
    /// Callbacks invoked when `on_screen` transitions to `true` (e.g. waking
    /// `workbench-notifications` when blocked on `preferences.background == false`).
    on_show_hooks: Mutex<Vec<WakeHook>>,
}

impl LifecycleBeacon {
    /// Creates a beacon with the given initial `on_screen` and `hibernated` states.
    pub(crate) const fn new(on_screen: bool, hibernated: bool) -> Self {
        Self {
            on_screen: AtomicBool::new(on_screen),
            hibernated: AtomicBool::new(hibernated),
            generation: Mutex::new(0),
            moved: Condvar::new(),
            on_show_hooks: Mutex::new(Vec::new()),
        }
    }

    /// Records that the main window is, or is not, on screen. Every event
    /// increments the generation counter so an in-flight `correct_on_screen`
    /// cannot overwrite a newer event, and wakes all waiters.
    pub(crate) fn set_on_screen(&self, on_screen: bool) {
        {
            let mut generation = crate::supervisor::lock_or_recover(&self.generation);
            self.on_screen.store(on_screen, Ordering::Release);
            *generation = generation.wrapping_add(1);
            self.moved.notify_all();
        }
        if on_screen {
            self.fire_on_show_hooks();
        }
    }

    /// Records whether the main WebView is hibernated, returning the previous
    /// value. When the state changes, increments the generation counter and
    /// wakes all waiters.
    pub(crate) fn set_hibernated(&self, hibernated: bool) -> bool {
        let mut generation = crate::supervisor::lock_or_recover(&self.generation);
        let prev = self.hibernated.swap(hibernated, Ordering::SeqCst);
        if prev != hibernated {
            *generation = generation.wrapping_add(1);
            self.moved.notify_all();
        }
        prev
    }

    /// Wakes all waiters without changing visibility or hibernation state
    /// (for example, on host shutdown).
    pub(crate) fn wake(&self) {
        let mut generation = crate::supervisor::lock_or_recover(&self.generation);
        *generation = generation.wrapping_add(1);
        self.moved.notify_all();
    }

    pub(crate) fn on_screen(&self) -> bool {
        self.on_screen.load(Ordering::Acquire)
    }

    pub(crate) fn is_hibernated(&self) -> bool {
        self.hibernated.load(Ordering::Acquire)
    }

    /// True when the main window is hidden or the WebView is hibernated.
    pub(crate) fn is_background(&self) -> bool {
        !self.on_screen() || self.is_hibernated()
    }

    pub(crate) fn generation(&self) -> u64 {
        *crate::supervisor::lock_or_recover(&self.generation)
    }

    #[cfg(test)]
    pub(crate) fn generation_mutex(&self) -> &Mutex<u64> {
        &self.generation
    }

    /// Replaces `on_screen` with a real window query's answer unless an event
    /// arrived after `seen`.
    pub(crate) fn correct_on_screen(&self, seen: u64, real: bool) {
        let generation = crate::supervisor::lock_or_recover(&self.generation);
        if *generation == seen {
            self.on_screen.store(real, Ordering::Release);
        }
    }

    /// Blocks until the generation counter differs from `seen` or `timeout`
    /// elapses. Returns `true` if the counter moved.
    pub(crate) fn wait(&self, seen: u64, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let mut generation = crate::supervisor::lock_or_recover(&self.generation);
        loop {
            if *generation != seen {
                return true;
            }
            let left = deadline.map_or(timeout, |at| at.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return false;
            }
            generation = self
                .moved
                .wait_timeout(generation, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Registers a non-blocking callback invoked whenever `set_on_screen(true)` fires.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub(crate) fn register_on_show(&self, hook: WakeHook) {
        let mut hooks = crate::supervisor::lock_or_recover(&self.on_show_hooks);
        hooks.push(hook);
    }

    fn fire_on_show_hooks(&self) {
        let hooks: Vec<WakeHook> = {
            let guard = crate::supervisor::lock_or_recover(&self.on_show_hooks);
            guard.clone()
        };
        for hook in hooks {
            hook();
        }
    }
}

/// Process-wide lifecycle beacon. Starts on-screen and not hibernated because
/// the main window is created visible; `--background` launches immediately
/// call [`note_main_window_on_screen`] with `false`.
static SHARED: LifecycleBeacon = LifecycleBeacon::new(true, false);

pub(crate) fn shared() -> &'static LifecycleBeacon {
    &SHARED
}

pub(crate) fn note_main_window_on_screen(on_screen: bool) {
    SHARED.set_on_screen(on_screen);
}

pub(crate) fn set_hibernated(hibernated: bool) -> bool {
    SHARED.set_hibernated(hibernated)
}

#[allow(dead_code)]
pub(crate) fn is_on_screen() -> bool {
    SHARED.on_screen()
}

pub(crate) fn is_hibernated() -> bool {
    SHARED.is_hibernated()
}

#[allow(dead_code)]
pub(crate) fn is_background() -> bool {
    SHARED.is_background()
}

pub(crate) fn wake_all() {
    SHARED.wake();
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) fn register_on_show(hook: WakeHook) {
    SHARED.register_on_show(hook);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn beacon_combines_visibility_and_hibernation_and_wakes_waiters() {
        let beacon = Arc::new(LifecycleBeacon::new(true, false));
        assert!(beacon.on_screen());
        assert!(!beacon.is_hibernated());
        assert!(!beacon.is_background());

        beacon.set_on_screen(false);
        assert!(beacon.is_background());

        let seen = beacon.generation();
        let waiter = Arc::clone(&beacon);
        let handle = std::thread::spawn(move || waiter.wait(seen, Duration::from_secs(5)));

        std::thread::sleep(Duration::from_millis(20));
        assert!(!beacon.set_hibernated(true));
        assert!(beacon.is_hibernated());
        assert!(beacon.is_background());
        assert!(
            handle.join().unwrap(),
            "hibernation transition must wake waiters immediately"
        );

        let show_count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&show_count);
        beacon.register_on_show(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));

        beacon.set_hibernated(false);
        beacon.set_on_screen(true);
        assert!(!beacon.is_background());
        assert_eq!(show_count.load(Ordering::Relaxed), 1);
    }
}
