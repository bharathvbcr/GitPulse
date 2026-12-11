use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Runtime};

pub const EVENT_MODS_CHANGED: &str = "waylode:mods-changed";

/// A burst of file events is one change: the first event of a burst is
/// announced at once, and once the directory has been quiet for `quiet` the
/// burst's last event is announced too, so a reader that refreshed on the
/// first one still learns about the files written after it.
///
/// Time is passed in, never read, so the behaviour is tested with synthetic
/// instants.
#[derive(Debug)]
pub struct Debouncer {
    quiet: Duration,
    last_emit: Option<Instant>,
    last_event: Option<Instant>,
    pending: bool,
}

impl Debouncer {
    pub fn new(quiet: Duration) -> Self {
        Self {
            quiet,
            last_emit: None,
            last_event: None,
            pending: false,
        }
    }

    /// A file event at `now`; true when it should be announced immediately.
    pub fn event(&mut self, now: Instant) -> bool {
        self.last_event = Some(now);
        let settled = self
            .last_emit
            .is_none_or(|at| now.saturating_duration_since(at) >= self.quiet);
        if settled {
            self.last_emit = Some(now);
            self.pending = false;
        } else {
            self.pending = true;
        }
        settled
    }

    /// How long to wait for another event before the trailing announcement is
    /// due, or None when nothing is waiting to be announced.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        if !self.pending {
            return None;
        }
        let since = self
            .last_event
            .map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        Some(self.quiet.saturating_sub(since))
    }

    /// True once, when the burst has been quiet for the full period and its
    /// trailing announcement has not been made.
    pub fn quiet_elapsed(&mut self, now: Instant) -> bool {
        if self.wait(now) == Some(Duration::ZERO) {
            self.pending = false;
            self.last_emit = Some(now);
            return true;
        }
        false
    }

    /// True when the channel closed with an announcement still owed.
    pub fn flush(&mut self) -> bool {
        std::mem::take(&mut self.pending)
    }
}

pub struct ModWatcher {
    _watcher: RecommendedWatcher,
}

impl ModWatcher {
    pub fn start<R: Runtime>(app: AppHandle<R>, root_dir: &Path) -> Result<Self, String> {
        if super::is_safe_mode() {
            return Err("Mods directory watcher disabled in Safe Mode".into());
        }
        std::fs::create_dir_all(root_dir).map_err(|e| e.to_string())?;
        let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = tx.send(res);
        })
        .map_err(|e| e.to_string())?;
        watcher
            .watch(root_dir, RecursiveMode::Recursive)
            .map_err(|e| e.to_string())?;

        // Through the supervisor, like every long-lived thread: a panic here is
        // recorded as a stopped subsystem instead of silently ending the
        // watcher (tests/supervised_threads.rs).
        crate::supervisor::spawn_once("waylode-mod-watcher", "mod watcher", move || {
            let mut debounce = Debouncer::new(Duration::from_millis(350));
            loop {
                let received = match debounce.wait(Instant::now()) {
                    Some(wait) => rx.recv_timeout(wait),
                    None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                let announce = match received {
                    Ok(res) => {
                        res.is_ok() && !super::is_safe_mode() && debounce.event(Instant::now())
                    }
                    Err(RecvTimeoutError::Timeout) => debounce.quiet_elapsed(Instant::now()),
                    Err(RecvTimeoutError::Disconnected) => {
                        if debounce.flush() && !super::is_safe_mode() {
                            let _ = app.emit(EVENT_MODS_CHANGED, ());
                        }
                        break;
                    }
                };
                if announce {
                    let _ = app.emit(EVENT_MODS_CHANGED, ());
                }
            }
        })
        .map_err(|e| e.to_string())?;

        Ok(Self { _watcher: watcher })
    }

    #[cfg(test)]
    pub(crate) fn start_headless(root_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(root_dir).map_err(|e| e.to_string())?;
        let mut watcher = notify::recommended_watcher(|_| {}).map_err(|e| e.to_string())?;
        watcher
            .watch(root_dir, RecursiveMode::Recursive)
            .map_err(|e| e.to_string())?;
        Ok(Self { _watcher: watcher })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUIET: Duration = Duration::from_millis(350);

    fn ms(base: Instant, n: u64) -> Instant {
        base + Duration::from_millis(n)
    }

    #[test]
    fn the_first_event_of_a_burst_is_announced_and_the_trailing_one_follows_the_quiet() {
        let base = Instant::now();
        let mut d = Debouncer::new(QUIET);
        assert!(d.event(base), "leading event announces at once");
        assert!(!d.event(ms(base, 100)), "inside the window: held back");
        assert!(!d.event(ms(base, 200)));
        assert_eq!(d.wait(ms(base, 200)), Some(QUIET));
        assert!(
            !d.quiet_elapsed(ms(base, 400)),
            "not quiet for a full period yet"
        );
        assert!(
            d.quiet_elapsed(ms(base, 550)),
            "the last event is announced"
        );
        assert!(!d.quiet_elapsed(ms(base, 900)), "and only once");
        assert_eq!(d.wait(ms(base, 900)), None);
    }

    #[test]
    fn a_lone_event_owes_nothing_and_a_spaced_event_announces_again() {
        let base = Instant::now();
        let mut d = Debouncer::new(QUIET);
        assert!(d.event(base));
        assert_eq!(d.wait(ms(base, 10)), None);
        assert!(!d.quiet_elapsed(ms(base, 1000)));
        assert!(d.event(ms(base, 1000)));
    }

    #[test]
    fn a_closed_channel_flushes_an_owed_announcement_once() {
        let base = Instant::now();
        let mut d = Debouncer::new(QUIET);
        assert!(d.event(base));
        assert!(!d.event(ms(base, 50)));
        assert!(d.flush());
        assert!(!d.flush());
    }
}
