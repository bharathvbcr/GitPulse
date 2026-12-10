use super::registry::ModRegistry;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::BTreeSet;
use std::path::{Component, Path};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Runtime};

pub const EVENT_MODS_CHANGED: &str = "waylode:mods-changed";

/// Returns the sorted, deduplicated mod directory names touched by `event`,
/// ignoring `state.json`, `state.json.tmp`, `state.json.bak`, and dot-prefixed
/// entries (such as staging directories or OS metadata).
pub fn classify_event_mod_ids(root_dir: &Path, event: &Event) -> Vec<String> {
    let mut ids = BTreeSet::new();
    for path in &event.paths {
        let Ok(rel) = path.strip_prefix(root_dir) else {
            continue;
        };
        let Some(Component::Normal(first)) = rel.components().next() else {
            continue;
        };
        let Some(name) = first.to_str() else {
            continue;
        };
        if name.starts_with('.')
            || matches!(name, "state.json" | "state.json.tmp" | "state.json.bak")
        {
            continue;
        }
        ids.insert(name.to_string());
    }
    ids.into_iter().collect()
}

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
    pub fn start<R: Runtime>(
        app: AppHandle<R>,
        root_dir: &Path,
        registry: Arc<Mutex<ModRegistry>>,
    ) -> Result<Self, String> {
        if super::is_safe_mode() {
            return Err("Mods directory watcher disabled in Safe Mode".into());
        }
        std::fs::create_dir_all(root_dir).map_err(|e| e.to_string())?;
        let watch_root = root_dir.to_path_buf();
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
            let mut dirty_mods: BTreeSet<String> = BTreeSet::new();

            let flush_dirty = |dirty: &mut BTreeSet<String>| {
                if dirty.is_empty() || super::is_safe_mode() {
                    dirty.clear();
                    return;
                }
                let ids: Vec<String> = std::mem::take(dirty).into_iter().collect();
                let delta = {
                    let mut reg = registry
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    reg.sync_mod_ids(&ids, None)
                };
                if let Some(delta) = delta {
                    let _ = app.emit(EVENT_MODS_CHANGED, &delta);
                }
            };

            loop {
                let received = match debounce.wait(Instant::now()) {
                    Some(wait) => rx.recv_timeout(wait),
                    None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                let announce = match received {
                    Ok(Ok(event)) => {
                        if super::is_safe_mode() {
                            false
                        } else {
                            let mod_ids = classify_event_mod_ids(&watch_root, &event);
                            if mod_ids.is_empty() {
                                // Ignore state.json, state.json.tmp, state.json.bak, and dot-files.
                                false
                            } else {
                                dirty_mods.extend(mod_ids);
                                debounce.event(Instant::now())
                            }
                        }
                    }
                    Ok(Err(_)) => false,
                    Err(RecvTimeoutError::Timeout) => debounce.quiet_elapsed(Instant::now()),
                    Err(RecvTimeoutError::Disconnected) => {
                        if debounce.flush() {
                            flush_dirty(&mut dirty_mods);
                        }
                        break;
                    }
                };
                if announce {
                    flush_dirty(&mut dirty_mods);
                }
            }
        })
        .map_err(|e| e.to_string())?;

        Ok(Self { _watcher: watcher })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::EventKind;
    use std::path::PathBuf;

    const QUIET: Duration = Duration::from_millis(350);

    fn ms(base: Instant, n: u64) -> Instant {
        base + Duration::from_millis(n)
    }

    fn event_with_paths(paths: Vec<PathBuf>) -> Event {
        Event {
            kind: EventKind::Any,
            paths,
            attrs: Default::default(),
        }
    }

    #[test]
    fn state_json_and_backup_writes_are_excluded_from_watcher_events() {
        let root = Path::new("/tmp/waylode-mods");
        let state_event = event_with_paths(vec![
            root.join("state.json"),
            root.join("state.json.tmp"),
            root.join("state.json.bak"),
            root.join(".staging-123/manifest.json"),
        ]);
        assert!(
            classify_event_mod_ids(root, &state_event).is_empty(),
            "state.json* and dot-prefixed entries must never trigger mod reloads"
        );
    }

    #[test]
    fn classifies_only_the_modified_mod_directories() {
        let root = Path::new("/tmp/waylode-mods");
        let event = event_with_paths(vec![
            root.join("nord-theme/theme.css"),
            root.join("nord-theme/manifest.json"),
            root.join("state.json"),
            root.join("compact-cards/styles/main.css"),
        ]);
        assert_eq!(
            classify_event_mod_ids(root, &event),
            vec!["compact-cards".to_string(), "nord-theme".to_string()]
        );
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
