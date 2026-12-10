//! Shared per-repository-family watcher for UI-only common-directory events.
//!
//! When per-worktree watch streams narrow their `common_dir` registration to
//! status-relevant files (`config`, `info`, `packed-refs`), open tab watches
//! ([`super::WatchPurpose::Full`]) still need UI `repo-changed` notifications
//! when a sibling updates a shared branch ref (`<common>/refs/**`) or creates /
//! removes a linked worktree (`<common>/worktrees/<name>`).
//!
//! Rather than having every tab register `<common>` recursively (which fans out
//! `fseventsd` callbacks and advances every idle worktree's `PollSkip` epoch),
//! this module maintains at most ONE native watcher per repository family
//! (`common_dir`), shared across all open tab watches in that family. Settled
//! `ChangeKind::Refs` and directory-level `ChangeKind::GitState` notifications
//! are dispatched directly to each subscribed tab's `on_change` callback
//! without touching any worktree's [`super::filter::EventFilter`] or
//! [`super::skip::PollSkip`].
//!
//! Background status-only watches ([`super::WatchPurpose::StatusOnly`], e.g.
//! `scan_watch.rs`) never subscribe here.

use super::{is_git_internal_noise, ChangeKind, RepoChange, RepoChangedPayload};
use crate::supervisor::lock_or_recover;
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const QUEUE_CAPACITY: usize = 1024;
const SETTLE_QUIET: Duration = Duration::from_millis(120);
const SETTLE_MAX: Duration = Duration::from_millis(400);
const HEARTBEAT: Duration = Duration::from_secs(2);

pub(crate) type ChangeCallback = Arc<Mutex<Box<dyn Fn(RepoChangedPayload) + Send>>>;

/// Which shared common-directory UI notifications a tab watch wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommonSubscriptionFilter {
    /// `<common>/refs/**` updates (`ChangeKind::Refs`).
    pub refs: bool,
    /// `<common>/worktrees` directory-level additions/removals (`ChangeKind::GitState`).
    pub worktrees: bool,
}

struct Subscriber {
    id: u64,
    emit_path: String,
    filter: CommonSubscriptionFilter,
    on_change: ChangeCallback,
}

struct WatchedSubpaths {
    watcher: RecommendedWatcher,
    refs_watched: bool,
    worktrees_watched: bool,
}

struct CommonFamilyEntry {
    common_dir: PathBuf,
    stop: Arc<AtomicBool>,
    wake: SyncSender<Result<Event, notify::Error>>,
    watcher: Mutex<Option<WatchedSubpaths>>,
    subscribers: Mutex<Vec<Subscriber>>,
}

impl CommonFamilyEntry {
    fn start(common_dir: PathBuf) -> Result<Arc<Self>, String> {
        let (tx, rx) = sync_channel::<Result<Event, notify::Error>>(QUEUE_CAPACITY);
        let wake = tx.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let callback_tx = tx.clone();
        let mut watcher = RecommendedWatcher::new(
            move |res| {
                let _ = callback_tx.try_send(res);
            },
            Config::default().with_poll_interval(Duration::from_millis(150)),
        )
        .map_err(|e| format!("Failed to create common family watcher: {e}"))?;

        let (refs_watched, worktrees_watched) = register_subpaths(&mut watcher, &common_dir)?;

        let entry = Arc::new(Self {
            common_dir: common_dir.clone(),
            stop: Arc::clone(&stop),
            wake,
            watcher: Mutex::new(Some(WatchedSubpaths {
                watcher,
                refs_watched,
                worktrees_watched,
            })),
            subscribers: Mutex::new(Vec::new()),
        });

        let loop_entry = Arc::clone(&entry);
        let common_canonical = common_dir.canonicalize().ok();
        crate::supervisor::spawn_one_of_many(
            "gitpulse-common-watch",
            "common family watcher",
            move || {
                run_common_loop(loop_entry, rx, common_canonical);
            },
        )
        .map_err(|e| format!("Failed to spawn common family watcher: {e}"))?;

        Ok(entry)
    }

    /// Registers `<common>/refs` or `<common>/worktrees` if either appeared
    /// after the family watcher was originally started.
    fn sync_paths(&self) {
        let mut guard = lock_or_recover(&self.watcher);
        let Some(watched) = guard.as_mut() else {
            return;
        };
        if !watched.refs_watched {
            let refs = self.common_dir.join("refs");
            if refs.is_dir()
                && watched
                    .watcher
                    .watch(&refs, RecursiveMode::Recursive)
                    .is_ok()
            {
                watched.refs_watched = true;
            }
        }
        if !watched.worktrees_watched {
            let worktrees = self.common_dir.join("worktrees");
            if worktrees.is_dir()
                && watched
                    .watcher
                    .watch(&worktrees, RecursiveMode::NonRecursive)
                    .is_ok()
            {
                watched.worktrees_watched = true;
            }
        }
    }

    fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.wake.try_send(Ok(Event::new(EventKind::Other)));
        // Drop the native watcher immediately so OS resources are released
        // without waiting on the debounce thread's heartbeat.
        drop(lock_or_recover(&self.watcher).take());
    }

    fn dispatch(&self, kinds: &BTreeSet<ChangeKind>) {
        if kinds.is_empty() {
            return;
        }
        let snapshot: Vec<(String, CommonSubscriptionFilter, ChangeCallback)> = {
            let guard = lock_or_recover(&self.subscribers);
            guard
                .iter()
                .map(|sub| {
                    (
                        sub.emit_path.clone(),
                        sub.filter,
                        Arc::clone(&sub.on_change),
                    )
                })
                .collect()
        };
        for (emit_path, filter, on_change) in snapshot {
            let filtered: Vec<ChangeKind> = kinds
                .iter()
                .copied()
                .filter(|kind| match kind {
                    ChangeKind::Refs => filter.refs,
                    ChangeKind::GitState => filter.worktrees,
                    _ => false,
                })
                .collect();
            if filtered.is_empty() {
                continue;
            }
            let payload = RepoChangedPayload {
                path: emit_path,
                change: RepoChange {
                    kinds: filtered,
                    paths: Vec::new(),
                    paths_truncated: false,
                },
            };
            let cb = lock_or_recover(&on_change);
            cb(payload);
        }
    }
}

fn register_subpaths(
    watcher: &mut RecommendedWatcher,
    common_dir: &Path,
) -> Result<(bool, bool), String> {
    let refs = common_dir.join("refs");
    let worktrees = common_dir.join("worktrees");
    let mut refs_watched = false;
    let mut worktrees_watched = false;
    let mut registrar = watcher.paths_mut();
    if refs.is_dir() {
        registrar
            .add(&refs, RecursiveMode::Recursive)
            .map_err(|e| format!("Failed to watch common refs directory: {e}"))?;
        refs_watched = true;
    }
    if worktrees.is_dir() {
        registrar
            .add(&worktrees, RecursiveMode::NonRecursive)
            .map_err(|e| format!("Failed to watch common worktrees directory: {e}"))?;
        worktrees_watched = true;
    }
    if refs_watched || worktrees_watched {
        registrar
            .commit()
            .map_err(|e| format!("Failed to install common family watches: {e}"))?;
    }
    Ok((refs_watched, worktrees_watched))
}

fn run_common_loop(
    entry: Arc<CommonFamilyEntry>,
    rx: std::sync::mpsc::Receiver<Result<Event, notify::Error>>,
    common_canonical: Option<PathBuf>,
) {
    let mut pending_kinds: BTreeSet<ChangeKind> = BTreeSet::new();
    let mut first_pending: Option<Instant> = None;
    let mut last_event: Option<Instant> = None;

    while !entry.stop.load(Ordering::Acquire) {
        let timeout = match (first_pending, last_event) {
            (Some(first), Some(last)) => {
                let quiet_left = SETTLE_QUIET.saturating_sub(last.elapsed());
                let max_left = SETTLE_MAX.saturating_sub(first.elapsed());
                quiet_left.min(max_left)
            }
            _ => HEARTBEAT,
        };
        match rx.recv_timeout(timeout) {
            Ok(_) if entry.stop.load(Ordering::Acquire) => break,
            Ok(Ok(event)) => {
                let mut found = classify_common_family_event(
                    &event,
                    &entry.common_dir,
                    common_canonical.as_deref(),
                );
                while let Ok(leftover) = rx.try_recv() {
                    if entry.stop.load(Ordering::Acquire) {
                        return;
                    }
                    if let Ok(ev) = leftover {
                        found.extend(classify_common_family_event(
                            &ev,
                            &entry.common_dir,
                            common_canonical.as_deref(),
                        ));
                    }
                }
                if !found.is_empty() {
                    let now = Instant::now();
                    if first_pending.is_none() {
                        first_pending = Some(now);
                    }
                    last_event = Some(now);
                    pending_kinds.extend(found);
                }
            }
            Ok(Err(_)) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        if let (Some(first), Some(last)) = (first_pending, last_event) {
            if last.elapsed() >= SETTLE_QUIET || first.elapsed() >= SETTLE_MAX {
                let to_emit = std::mem::take(&mut pending_kinds);
                first_pending = None;
                last_event = None;
                if !entry.stop.load(Ordering::Acquire) {
                    entry.dispatch(&to_emit);
                }
            }
        }
    }
}

/// Classifies one native event from the shared per-family common watcher into
/// UI-only [`ChangeKind`]s:
///
/// - Paths under `<common>/refs/**` (excluding git-internal noise such as
///   `.lock` files and turn-checkpoint refs) produce [`ChangeKind::Refs`].
/// - `<common>/worktrees` itself or a direct child `<common>/worktrees/<name>`
///   (worktree added/removed) produces [`ChangeKind::GitState`].
/// - Nested writes inside a sibling worktree's private git directory
///   (`<common>/worktrees/<name>/index`, `HEAD`, `logs/HEAD`, etc.) are
///   ignored.
pub(crate) fn classify_common_family_event(
    event: &Event,
    common_dir: &Path,
    common_canonical: Option<&Path>,
) -> BTreeSet<ChangeKind> {
    let mut kinds = BTreeSet::new();
    if matches!(event.kind, EventKind::Access(_)) {
        return kinds;
    }
    if event.need_rescan() {
        kinds.insert(ChangeKind::Refs);
        kinds.insert(ChangeKind::GitState);
        return kinds;
    }
    let mut roots = vec![common_dir.to_path_buf()];
    if let Some(canonical) = common_canonical {
        if canonical != common_dir {
            roots.push(canonical.to_path_buf());
        }
    }
    for path in &event.paths {
        if is_git_internal_noise(path, &roots) {
            continue;
        }
        let Some(relative) = path
            .strip_prefix(common_dir)
            .ok()
            .or_else(|| common_canonical.and_then(|c| path.strip_prefix(c).ok()))
        else {
            continue;
        };
        let mut components = relative.components();
        let Some(first) = components.next() else {
            continue;
        };
        let first_name = first.as_os_str().to_string_lossy();
        if first_name.eq_ignore_ascii_case("refs") {
            let is_ref_lock = path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with(".lock"));
            if !is_ref_lock {
                kinds.insert(ChangeKind::Refs);
            }
        } else if first_name.eq_ignore_ascii_case("worktrees") {
            // Only directory-level changes (`worktrees` itself or a direct
            // child `worktrees/<name>`), never nested per-worktree state such
            // as `worktrees/<other>/index` or `worktrees/<other>/HEAD`.
            let rest_count = components.count();
            if rest_count <= 1 {
                kinds.insert(ChangeKind::GitState);
            }
        }
    }
    kinds
}

/// Registry of shared per-repository-family common watchers, owned by
/// [`super::WatcherState`].
#[derive(Clone, Default)]
pub(crate) struct CommonFamilyRegistry {
    families: Arc<Mutex<HashMap<PathBuf, Arc<CommonFamilyEntry>>>>,
    next_id: Arc<AtomicU64>,
}

/// RAII subscription handle to a [`CommonFamilyRegistry`] entry. Dropping it
/// unsubscribes and shuts down the shared watcher when the last tab in the
/// repository family closes.
pub(crate) struct CommonFamilySubscription {
    registry: CommonFamilyRegistry,
    common_key: PathBuf,
    id: u64,
}

impl Drop for CommonFamilySubscription {
    fn drop(&mut self) {
        self.registry.unsubscribe(&self.common_key, self.id);
    }
}

impl CommonFamilyRegistry {
    pub(crate) fn subscribe(
        &self,
        common_dir: &Path,
        emit_path: String,
        filter: CommonSubscriptionFilter,
        on_change: ChangeCallback,
    ) -> Result<CommonFamilySubscription, String> {
        let key = common_dir
            .canonicalize()
            .unwrap_or_else(|_| common_dir.to_path_buf());
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let subscriber = Subscriber {
            id,
            emit_path,
            filter,
            on_change,
        };
        let mut families = lock_or_recover(&self.families);
        let entry = match families.get(&key) {
            Some(existing) => {
                existing.sync_paths();
                Arc::clone(existing)
            }
            None => {
                let created = CommonFamilyEntry::start(key.clone())?;
                families.insert(key.clone(), Arc::clone(&created));
                created
            }
        };
        lock_or_recover(&entry.subscribers).push(subscriber);
        Ok(CommonFamilySubscription {
            registry: self.clone(),
            common_key: key,
            id,
        })
    }

    fn unsubscribe(&self, common_key: &Path, id: u64) {
        let to_shutdown = {
            let mut families = lock_or_recover(&self.families);
            let Some(entry) = families.get(common_key) else {
                return;
            };
            let empty = {
                let mut subs = lock_or_recover(&entry.subscribers);
                subs.retain(|sub| sub.id != id);
                subs.is_empty()
            };
            if empty {
                families.remove(common_key)
            } else {
                None
            }
        };
        if let Some(entry) = to_shutdown {
            entry.shutdown();
        }
    }

    #[cfg(test)]
    pub(crate) fn active_family_count(&self) -> usize {
        lock_or_recover(&self.families).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, ModifyKind};

    #[test]
    fn classifies_refs_and_worktree_dir_changes_while_ignoring_sibling_internal_churn() {
        let common = PathBuf::from("/repo/.git");

        let ref_event = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(common.join("refs/heads/feature"));
        assert_eq!(
            classify_common_family_event(&ref_event, &common, None),
            BTreeSet::from([ChangeKind::Refs])
        );

        let lock_event = Event::new(EventKind::Create(CreateKind::File))
            .add_path(common.join("refs/heads/feature.lock"));
        assert!(
            classify_common_family_event(&lock_event, &common, None).is_empty(),
            "lock transients must be filtered"
        );

        let wt_added = Event::new(EventKind::Create(CreateKind::Folder))
            .add_path(common.join("worktrees/agent-2"));
        assert_eq!(
            classify_common_family_event(&wt_added, &common, None),
            BTreeSet::from([ChangeKind::GitState])
        );

        let sibling_index = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(common.join("worktrees/agent-2/index"));
        assert!(
            classify_common_family_event(&sibling_index, &common, None).is_empty(),
            "nested sibling index writes must not emit family events"
        );

        let sibling_objects = Event::new(EventKind::Create(CreateKind::File))
            .add_path(common.join("objects/ab/cdef0123"));
        assert!(classify_common_family_event(&sibling_objects, &common, None).is_empty());

        let gitpulse_write = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(common.join("gitpulse/state.json"));
        assert!(classify_common_family_event(&gitpulse_write, &common, None).is_empty());
    }

    #[test]
    fn shared_family_registry_reuses_one_watcher_and_cleans_up_on_last_drop() {
        let temp = tempfile::TempDir::new().unwrap();
        let common = temp.path().canonicalize().unwrap().join(".git");
        std::fs::create_dir_all(common.join("refs/heads")).unwrap();
        std::fs::create_dir_all(common.join("worktrees")).unwrap();

        let registry = CommonFamilyRegistry::default();
        let (tx1, rx1) = std::sync::mpsc::channel();
        let (tx2, rx2) = std::sync::mpsc::channel();

        let sub1 = registry
            .subscribe(
                &common,
                "/wt1".into(),
                CommonSubscriptionFilter {
                    refs: true,
                    worktrees: true,
                },
                Arc::new(Mutex::new(Box::new(move |p| {
                    let _ = tx1.send(p);
                }))),
            )
            .expect("subscribe 1");
        let sub2 = registry
            .subscribe(
                &common,
                "/wt2".into(),
                CommonSubscriptionFilter {
                    refs: false,
                    worktrees: true,
                },
                Arc::new(Mutex::new(Box::new(move |p| {
                    let _ = tx2.send(p);
                }))),
            )
            .expect("subscribe 2");

        assert_eq!(
            registry.active_family_count(),
            1,
            "two tabs in the same repo family share one common watcher"
        );

        std::thread::sleep(Duration::from_millis(150));
        std::fs::write(common.join("refs/heads/sibling-branch"), "deadbeef\n").unwrap();

        let received = rx1
            .recv_timeout(Duration::from_secs(3))
            .expect("linked tab should receive ChangeKind::Refs");
        assert_eq!(received.path, "/wt1");
        assert!(received.change.kinds.contains(&ChangeKind::Refs));

        assert!(
            rx2.recv_timeout(Duration::from_millis(400)).is_err(),
            "subscriber with refs=false must not receive refs-only events"
        );

        drop(sub1);
        assert_eq!(registry.active_family_count(), 1);
        drop(sub2);
        assert_eq!(
            registry.active_family_count(),
            0,
            "last unsubscribe tears down the shared family watcher"
        );
    }

    #[cfg(unix)]
    #[test]
    fn open_tab_watch_receives_refs_ui_notification_on_sibling_commit_without_invalidating_poll_skip(
    ) {
        use crate::engine::git_cli::{resolve_git_common_dir, resolve_git_dir};
        use crate::test_support::{git_in, trust_repo};
        use crate::watcher::{RepoFileWatcher, WatchPurpose, WatchScope};

        let main_temp = tempfile::TempDir::new().unwrap();
        let main_root = main_temp.path().canonicalize().unwrap();
        git_in(&main_root, &["init", "-q", "-b", "main"]);
        trust_repo(&main_root);
        std::fs::write(main_root.join("seed.txt"), "seed\n").unwrap();
        git_in(&main_root, &["add", "-A"]);
        git_in(&main_root, &["commit", "-q", "-m", "seed"]);

        let wt_parent = tempfile::TempDir::new().unwrap();
        let idle_wt = wt_parent.path().join("idle-tab");
        let sibling_wt = wt_parent.path().join("sibling-tab");
        git_in(
            &main_root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "idle-br",
                idle_wt.to_str().unwrap(),
            ],
        );
        git_in(
            &main_root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "sibling-br",
                sibling_wt.to_str().unwrap(),
            ],
        );
        trust_repo(&idle_wt);
        trust_repo(&sibling_wt);
        let idle_wt = idle_wt.canonicalize().unwrap();
        let sibling_wt = sibling_wt.canonicalize().unwrap();

        let idle_git_dir = resolve_git_dir(&idle_wt).unwrap();
        let common_dir = resolve_git_common_dir(&idle_wt).unwrap();

        let watcher = RepoFileWatcher::watch_repo_targeted_common_for_test(
            &idle_git_dir,
            Some(&idle_wt),
            Some(&common_dir),
            RecursiveMode::Recursive,
            WatchScope::Narrow,
            WatchPurpose::Full,
        )
        .expect("tab watcher");

        let registry = CommonFamilyRegistry::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let _sub = registry
            .subscribe(
                &common_dir,
                idle_wt.to_string_lossy().into_owned(),
                CommonSubscriptionFilter {
                    refs: true,
                    worktrees: true,
                },
                Arc::new(Mutex::new(Box::new(move |payload| {
                    let _ = tx.send(payload);
                }))),
            )
            .expect("subscribe");

        std::thread::sleep(Duration::from_millis(150));
        let epoch_before = watcher.filter().skip().epoch_now();

        // Sibling commits on another branch.
        std::fs::write(sibling_wt.join("change.txt"), "hello\n").unwrap();
        git_in(&sibling_wt, &["add", "-A"]);
        git_in(
            &sibling_wt,
            &["commit", "-q", "-m", "sibling branch commit"],
        );

        let payload = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("open tab watch must receive ChangeKind::Refs on sibling commit");
        assert_eq!(payload.path, idle_wt.to_string_lossy());
        assert!(
            payload.change.kinds.contains(&ChangeKind::Refs),
            "expected ChangeKind::Refs, got {:?}",
            payload.change.kinds
        );
        assert_eq!(
            watcher.filter().skip().epoch_now(),
            epoch_before,
            "UI-only shared ref notification must not invalidate idle tab PollSkip epoch"
        );
    }
}
