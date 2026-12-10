//! Optional parent-container `FSEventStream` coalescing (macOS).
//!
//! When multiple linked worktrees live under a shared container directory
//! (such as `.gitpulse/worktrees/` or `.claude/worktrees/`) and are watched in
//! `Whole` mode (no narrowed exclusions), registering a single recursive stream
//! on the container parent avoids registering N separate `FSEventStream`s with
//! `fseventsd` and demultiplexes events by canonical worktree prefix.
//!
//! Worktrees with narrowed exclusions (`WatchScope::Narrow` with heavy ignored
//! dirs like `target/`) keep their narrowed per-worktree path list so
//! `fseventsd` does not scan excluded build directories.

use super::common_hub::SessionId;
use super::debouncer::EventSink;
use super::filter::EventFilter;
use crate::supervisor::lock_or_recover;
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

/// Known worktree container parent suffixes eligible for parent-stream
/// coalescing when worktrees are watched in `Whole` mode.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
const CONTAINER_SUFFIXES: &[&[&str]] = &[&[".gitpulse", "worktrees"], &[".claude", "worktrees"]];

/// Returns the canonical parent container directory if `worktree_root` sits
/// directly inside a recognized worktree container (e.g.
/// `<repo>/.gitpulse/worktrees/<lane>` -> `<repo>/.gitpulse/worktrees`).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn shared_container_parent(worktree_root: &Path) -> Option<PathBuf> {
    let parent = worktree_root.parent()?;
    let comps: Vec<&str> = parent
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    for suffix in CONTAINER_SUFFIXES {
        if comps.len() >= suffix.len()
            && comps[comps.len() - suffix.len()..]
                .iter()
                .zip(suffix.iter())
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            return Some(
                parent
                    .canonicalize()
                    .unwrap_or_else(|_| parent.to_path_buf()),
            );
        }
    }
    None
}

/// One worktree subscribed to a shared parent-container stream.
pub(crate) struct ContainerSubscriber {
    pub(crate) session_id: SessionId,
    pub(crate) canonical_root: PathBuf,
    pub(crate) filter: Arc<EventFilter>,
    pub(crate) sink: EventSink,
}

type ContainerSubMap = Arc<RwLock<HashMap<SessionId, Arc<ContainerSubscriber>>>>;

struct ContainerEntry {
    _watcher: RecommendedWatcher,
    subscribers: ContainerSubMap,
}

/// Coalesces recursive worktree watches sharing a common parent container
/// directory behind a single native stream, demultiplexing events by canonical
/// prefix.
#[derive(Default)]
pub(crate) struct ParentStreamMux {
    containers: Mutex<HashMap<PathBuf, ContainerEntry>>,
}

impl ParentStreamMux {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Subscribes a worktree to its shared container parent stream.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn subscribe(
        &self,
        container: &Path,
        subscriber: Arc<ContainerSubscriber>,
    ) -> Result<PathBuf, String> {
        let key = container
            .canonicalize()
            .unwrap_or_else(|_| container.to_path_buf());
        let mut containers = lock_or_recover(&self.containers);
        if let Some(entry) = containers.get(&key) {
            entry
                .subscribers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(subscriber.session_id, subscriber);
            return Ok(key);
        }
        let subscribers: ContainerSubMap = Arc::new(RwLock::new(HashMap::from([(
            subscriber.session_id,
            subscriber,
        )])));
        let subs_cb = Arc::clone(&subscribers);
        let mut watcher = RecommendedWatcher::new(
            move |res| {
                demux_container_event(&subs_cb, res);
            },
            Config::default().with_poll_interval(Duration::from_millis(150)),
        )
        .map_err(|e| format!("Failed to create parent container watcher: {e}"))?;
        let mut registrar = watcher.paths_mut();
        registrar
            .add(&key, RecursiveMode::Recursive)
            .map_err(|e| format!("Failed to watch parent container {}: {e}", key.display()))?;
        registrar
            .commit()
            .map_err(|e| format!("Failed to commit parent container watcher: {e}"))?;
        containers.insert(
            key.clone(),
            ContainerEntry {
                _watcher: watcher,
                subscribers,
            },
        );
        Ok(key)
    }

    /// Unsubscribes a session from its shared container stream, dropping the
    /// native stream when the last subscriber leaves.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn unsubscribe(&self, container_key: &Path, session_id: SessionId) {
        let removed = {
            let mut containers = lock_or_recover(&self.containers);
            let empty = if let Some(entry) = containers.get(container_key) {
                let mut subs = entry
                    .subscribers
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                subs.remove(&session_id);
                subs.is_empty()
            } else {
                false
            };
            if empty {
                containers.remove(container_key)
            } else {
                None
            }
        };
        drop(removed);
    }

    pub(crate) fn shutdown_all(&self) {
        let drained: Vec<_> = {
            let mut containers = lock_or_recover(&self.containers);
            containers.drain().collect()
        };
        drop(drained);
    }
}

/// Demultiplexes a container-level event by canonical worktree prefix.
///
/// Backend errors, `Flag::Rescan`, and path-less events fail closed by
/// broadcasting to every subscriber in the container (advancing `PollSkip` and
/// forwarding `ChangeKind::Unknown`).
pub(crate) fn demux_container_event(
    subscribers: &ContainerSubMap,
    res: Result<Event, notify::Error>,
) {
    let subs: Vec<Arc<ContainerSubscriber>> = subscribers
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
        .cloned()
        .collect();
    if subs.is_empty() {
        return;
    }

    let broadcast_all = match &res {
        Err(_) => true,
        Ok(event) => event.need_rescan() || event.paths.is_empty(),
    };

    if broadcast_all {
        for sub in subs {
            let cloned = match &res {
                Ok(ev) => Ok(ev.clone()),
                Err(err) => Err(notify::Error::generic(&err.to_string())),
            };
            if sub.filter.admit(&cloned) {
                sub.sink.send(cloned);
            }
        }
        return;
    }

    let Ok(event) = res else {
        return;
    };

    for sub in subs {
        let matched: Vec<PathBuf> = event
            .paths
            .iter()
            .filter(|path| path.starts_with(&sub.canonical_root))
            .cloned()
            .collect();
        if matched.is_empty() {
            continue;
        }
        let mut sub_event = event.clone();
        sub_event.paths = matched;
        let sub_res = Ok(sub_event);
        if sub.filter.admit(&sub_res) {
            sub.sink.send(sub_res);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{DataChange, ModifyKind};
    use notify::EventKind;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    #[test]
    fn shared_container_parent_detects_known_worktree_containers() {
        assert_eq!(
            shared_container_parent(Path::new("/repo/.gitpulse/worktrees/lane-1")),
            Some(PathBuf::from("/repo/.gitpulse/worktrees"))
        );
        assert_eq!(
            shared_container_parent(Path::new("/repo/.claude/worktrees/wt-2")),
            Some(PathBuf::from("/repo/.claude/worktrees"))
        );
        assert_eq!(
            shared_container_parent(Path::new("/repo/other/lane-1")),
            None
        );
    }

    #[test]
    fn demux_routes_by_canonical_prefix_and_fails_closed_on_rescan() {
        let temp = tempfile::TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let wt_a = base.join("wt-a");
        let wt_b = base.join("wt-b");
        std::fs::create_dir_all(&wt_a).unwrap();
        std::fs::create_dir_all(&wt_b).unwrap();

        let filter_a = EventFilter::new(Some(&wt_a), vec![], RecursiveMode::Recursive);
        let filter_b = EventFilter::new(Some(&wt_b), vec![], RecursiveMode::Recursive);
        let count_a = Arc::new(AtomicUsize::new(0));
        let count_b = Arc::new(AtomicUsize::new(0));
        let ca = Arc::clone(&count_a);
        let cb = Arc::clone(&count_b);

        let subs: ContainerSubMap = Arc::new(RwLock::new(HashMap::from([
            (
                SessionId(1),
                Arc::new(ContainerSubscriber {
                    session_id: SessionId(1),
                    canonical_root: wt_a.clone(),
                    filter: Arc::clone(&filter_a),
                    sink: EventSink::Mux(Arc::new(move |_| {
                        ca.fetch_add(1, Ordering::SeqCst);
                    })),
                }),
            ),
            (
                SessionId(2),
                Arc::new(ContainerSubscriber {
                    session_id: SessionId(2),
                    canonical_root: wt_b.clone(),
                    filter: Arc::clone(&filter_b),
                    sink: EventSink::Mux(Arc::new(move |_| {
                        cb.fetch_add(1, Ordering::SeqCst);
                    })),
                }),
            ),
        ])));

        let epoch_b_before = filter_b.skip().epoch_now();
        let ev_a = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(wt_a.join("src/lib.rs"));
        demux_container_event(&subs, Ok(ev_a));
        assert_eq!(count_a.load(Ordering::SeqCst), 1);
        assert_eq!(count_b.load(Ordering::SeqCst), 0);
        assert_eq!(
            filter_b.skip().epoch_now(),
            epoch_b_before,
            "unrelated worktree PollSkip epoch must stay unchanged"
        );

        // Rescan broadcasts to all subscribers and advances both PollSkip epochs.
        let rescan = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        demux_container_event(&subs, Ok(rescan));
        assert_eq!(count_a.load(Ordering::SeqCst), 2);
        assert_eq!(count_b.load(Ordering::SeqCst), 1);
        assert!(filter_b.skip().epoch_now() > epoch_b_before);
    }
}
