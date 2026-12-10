//! The native callback's gate for the recursive worktree-root watch.
//!
//! On macOS the worktree root is watched recursively: FSEvents is recursive in
//! the kernel and the stream already covers the root because `.git` lives under
//! it, so the backend's `NonRecursive` mode was only a user-space filter that
//! threw nested paths away. With the filter gone a nested edit is seen, and so
//! is everything a build writes under `target/` or `node_modules/`. That volume
//! must not reach the bounded event queue: ten thousand writes would fill it,
//! and a full queue is answered with a full refresh. So the callback, on the
//! backend's own thread, asks the same classifier the debounce loop uses
//! ([`super::event_has_signal`]) and forwards only events that can matter.
//!
//! # What this gate is allowed to be wrong about
//!
//! Only DELIVERY. An event dropped here that should have been forwarded costs
//! one refresh, up to one status poll late (6 s): the poll reads every time,
//! exactly as it did when the root watch was non-recursive, and nothing treats
//! the absence of an event as proof that the worktree is unchanged. That is why
//! the ignore list behind it is the plain `git ls-files -o -i --directory`
//! answer, which describes what is ignored now and not why, and why it is
//! reloaded only when a rule file is edited or a directory appears (see
//! [`super::event_may_change_ignore_rules`]). Nothing here, and nothing built on
//! it, may rely on a path having been classified as unable to matter.
//!
//! (The narrowed registration in [`super::scope`] does leave some directories
//! out of the stream, so their writes never reach this gate at all. It does not
//! use this gate's listing to decide that; see the exception in [`super::skip`].)
//!
//! The poll's "nothing happened since the read I kept" fact ([`super::skip`])
//! does not use this gate's ignore-rule verdict either: every worktree-root
//! callback, backend error, rescan flag, pathless event, and own-`git_dir`
//! event moves the epoch unconditionally. The only events that do not move the
//! epoch are those whose every path lies strictly under a fixed,
//! status-irrelevant subtree of the shared common git directory (sibling
//! worktrees, objects, reflogs, turn checkpoints, Waylode metadata, fsmonitor
//! daemon state, and — for linked worktrees — the main checkout's `HEAD` and
//! `index`).
//!
//! Ignored FILES that the listing prints one by one (a nested
//! `.claude/settings.local.json`, `lcov.info`, `.DS_Store`) are dropped too
//! when an event names nothing else; main produced no event at all for them
//! (the backend discarded every nested path), so forwarding them would be a
//! new cost. The list is bounded; past the bound a file is forwarded.
//!
//! A rule-file event (`.gitignore`) can itself be dropped here, when it lies
//! under a directory the list names or a build-looking name (`node_modules/pkg/
//! .gitignore`), so it never reaches the loop and cannot ask for a reload. That
//! does not matter for delivery: git ignores a `.gitignore` inside an ignored
//! directory, and in a directory that is only listed because its files are
//! ignored a stale list costs a refresh now and then, which the poll covers.
//! Forwarding them instead would hand a reload to every `npm install`.
//!
//! What is never dropped: a backend error, a must-rescan flag, an event with no
//! path, and an event naming the worktree root itself (the only trace of a repository
//! that moved away, and what wakes the loop to notice).
//!
//! On Linux and Windows the root stays non-recursive (inotify holds one
//! descriptor per directory and ReadDirectoryChangesW reports a whole tree), so
//! the backend never delivers nested paths and this gate forwards everything.

use super::debouncer::Registration;
use super::skip::PollSkip;
use super::{
    event_has_signal, is_git_internal_noise, is_known_coverage_artifact, is_worktree_root,
    IgnoreRules,
};
use crate::engine::git_reader::FileStatus;
use notify::{Event, EventKind, RecursiveMode};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};

/// How the worktree root is registered. Recursive only where the backend's
/// recursion is a user-space filter over a kernel-recursive stream (FSEvents).
pub(crate) const ROOT_WATCH_MODE: RecursiveMode = if cfg!(target_os = "macos") {
    RecursiveMode::Recursive
} else {
    RecursiveMode::NonRecursive
};

pub(crate) struct EventFilter {
    recursive: bool,
    root: PathBuf,
    root_canonical: Option<PathBuf>,
    internal_roots: Vec<PathBuf>,
    /// The rule set the debounce loop classifies with, published by it after
    /// every load: one load serves both.
    rules: RwLock<Arc<IgnoreRules>>,
    /// Counts every status-relevant callback invocation, before ignore-rule
    /// filtering, so the poll can tell that nothing affecting this worktree's
    /// status happened (see [`super::skip`]).
    skip: PollSkip,
    /// The directories a narrowed registration leaves out of its stream,
    /// worktree-relative and `/`-separated (empty when the whole root is
    /// registered). A status row under one of them is evidence the narrowing was
    /// wrong; see [`Self::row_under_excluded`].
    excluded: RwLock<Arc<Vec<String>>>,
    /// The registration that owns the stream, so evidence can widen it. One
    /// owner: the filter only asks.
    registration: Mutex<Weak<Registration>>,
    /// Paths classified by the callback; the bound a test holds a storm to.
    #[cfg(test)]
    examined: std::sync::atomic::AtomicU64,
    /// Rule sets published, i.e. `git ls-files` reloads the loop made.
    #[cfg(all(test, target_os = "macos"))]
    loads: std::sync::atomic::AtomicU64,
    /// Native callback invocations, whether or not they were forwarded.
    #[cfg(all(test, target_os = "macos"))]
    callbacks: std::sync::atomic::AtomicU64,
}

impl EventFilter {
    pub(crate) fn new(
        root: Option<&Path>,
        internal_roots: Vec<PathBuf>,
        root_mode: RecursiveMode,
    ) -> Arc<Self> {
        let recursive = root.is_some() && root_mode == RecursiveMode::Recursive;
        Arc::new(Self {
            recursive,
            skip: PollSkip::new(root, recursive),
            root: root.map(Path::to_path_buf).unwrap_or_default(),
            root_canonical: root.and_then(|root| root.canonicalize().ok()),
            internal_roots,
            excluded: RwLock::new(Arc::new(Vec::new())),
            registration: Mutex::new(Weak::new()),
            // Until the loop publishes its first load, only the built-in
            // build-output names are known.
            rules: RwLock::new(Arc::new(IgnoreRules::builtin())),
            #[cfg(test)]
            examined: std::sync::atomic::AtomicU64::new(0),
            #[cfg(all(test, target_os = "macos"))]
            loads: std::sync::atomic::AtomicU64::new(0),
            #[cfg(all(test, target_os = "macos"))]
            callbacks: std::sync::atomic::AtomicU64::new(0),
        })
    }

    pub(crate) fn skip(&self) -> &PollSkip {
        &self.skip
    }

    /// Tells the filter which registration to widen on evidence.
    pub(crate) fn bind(&self, registration: &Arc<Registration>) {
        *self
            .registration
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(registration);
    }

    fn registration(&self) -> Option<Arc<Registration>> {
        self.registration
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .upgrade()
    }

    pub(crate) fn set_excluded(&self, dirs: Vec<String>) {
        *self
            .excluded
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(dirs);
    }

    pub(crate) fn excluded(&self) -> Arc<Vec<String>> {
        Arc::clone(&self.excluded.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// The first excluded directory a status row (or the old path of a rename)
    /// lies in, if any. `git status` never reports inside a directory git
    /// ignores, so a row there means the directory was excluded wrongly.
    pub(crate) fn row_under_excluded(&self, rows: &[FileStatus]) -> Option<String> {
        self.path_under_excluded(
            rows.iter()
                .flat_map(|row| std::iter::once(row.path.as_str()).chain(row.old_path.as_deref())),
        )
    }

    /// [`Self::row_under_excluded`] over bare worktree-relative paths: the
    /// status cell's porcelain rows, both sides of a rename included.
    pub(crate) fn path_under_excluded<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Option<String> {
        let excluded = self.excluded();
        if excluded.is_empty() {
            return None;
        }
        let under = |path: &str| {
            excluded.iter().find(|dir| {
                path.len() >= dir.len()
                    && path.as_bytes()[..dir.len()].eq_ignore_ascii_case(dir.as_bytes())
                    && (path.len() == dir.len() || path.as_bytes()[dir.len()] == b'/')
            })
        };
        paths.into_iter().find_map(|path| under(path).cloned())
    }

    /// Evidence that the narrowing is wrong: the registration is the whole root
    /// for the rest of this watch's life.
    pub(crate) fn widen_for_evidence(&self, reason: &str) {
        if let Some(registration) = self.registration() {
            registration.widen_for_evidence(reason);
        }
    }

    /// Called by the poll after it decides: a convicted watch that is narrowed
    /// goes whole. The conviction itself stays.
    pub(crate) fn note_conviction(&self) {
        if self.skip.convicted() {
            self.widen_for_evidence("the poll-skip convicted this watch of missing a change");
        }
    }

    pub(crate) fn publish_rules(&self, rules: Arc<IgnoreRules>) {
        *self.rules.write().unwrap_or_else(PoisonError::into_inner) = rules;
        #[cfg(all(test, target_os = "macos"))]
        self.loads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn examined(&self) -> u64 {
        self.examined.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn loads(&self) -> u64 {
        self.loads.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Called by the native callback before [`Self::admit`], so a measurement
    /// can count what the backend delivered to us.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn count_callback(&self) {
        self.callbacks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn callbacks(&self) -> u64 {
        self.callbacks.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// True when the root watch is recursive, i.e. on macOS.
    pub(crate) fn recursive(&self) -> bool {
        self.recursive
    }

    /// Whether every path of `event` is an ignored file the listing printed
    /// one by one. Such a write cannot matter to an immediate refresh and is
    /// not worth a queue slot; an event that also names anything else is
    /// forwarded (an editor's atomic save names a temporary file and the
    /// tracked file it replaces).
    fn names_only_listed_ignored_files(&self, event: &Event, rules: &IgnoreRules) -> bool {
        if rules.files.is_empty() || event.paths.is_empty() {
            return false;
        }
        let root_canonical = self.root_canonical.as_deref();
        event.paths.iter().all(|path| {
            let relative = path
                .strip_prefix(&self.root)
                .ok()
                .or_else(|| root_canonical.and_then(|root| path.strip_prefix(root).ok()));
            relative.is_some_and(|relative| {
                if is_known_coverage_artifact(relative) {
                    return false;
                }
                let printed = relative.to_string_lossy();
                if cfg!(windows) {
                    rules.files.contains(printed.replace('\\', "/").as_str())
                } else {
                    rules.files.contains(printed.as_ref())
                }
            })
        })
    }

    /// Whether `res` can affect this worktree's `git status` output and must
    /// therefore advance [`PollSkip`].
    ///
    /// Structural, fail-open, and zero-I/O (runs on the native FSEvents
    /// callback thread). Never consults `.gitignore` or [`IgnoreRules`]: every
    /// backend error, `need_rescan()` event, pathless event, path outside
    /// `common_dir`, and path inside this checkout's own `git_dir`
    /// (`internal_roots[0]`) advances the epoch unconditionally.
    fn event_may_affect_status(&self, res: &Result<Event, notify::Error>) -> bool {
        let Ok(event) = res else {
            return true;
        };
        if event.need_rescan() || event.paths.is_empty() {
            return true;
        }
        let Some(own_git_dir) = self.internal_roots.first() else {
            return true;
        };
        let common_dir = self.internal_roots.get(1).unwrap_or(own_git_dir);
        let is_linked = common_dir != own_git_dir;
        !event
            .paths
            .iter()
            .all(|path| is_status_irrelevant_common_path(path, own_git_dir, common_dir, is_linked))
    }

    /// Whether `res` is handed to the debounce loop. Runs on the backend's
    /// thread: it spawns nothing and takes only the rule set's read lock.
    pub(crate) fn admit(&self, res: &Result<Event, notify::Error>) -> bool {
        if !self.recursive {
            return true;
        }
        // Any event that could affect this worktree's status advances the
        // epoch before ignore-rule filtering runs. Only proven status-irrelevant
        // subtrees under the shared common git directory are skipped.
        if self.event_may_affect_status(res) {
            self.skip.event();
        }
        let Ok(event) = res else {
            return true;
        };
        let rules = Arc::clone(&self.rules.read().unwrap_or_else(PoisonError::into_inner));
        #[cfg(test)]
        self.examined.fetch_add(
            event.paths.len() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        let root_canonical = self.root_canonical.as_deref();
        if event
            .paths
            .iter()
            .any(|path| is_worktree_root(path, &self.root, root_canonical))
        {
            return true;
        }
        if self.names_only_listed_ignored_files(event, &rules) {
            return false;
        }
        event_has_signal(
            event,
            &self.internal_roots,
            &self.root,
            root_canonical,
            &rules,
        )
    }

    /// Whether a shared `common_dir` event from [`super::common_hub::CommonDirHub`]
    /// should be forwarded to this subscriber's debounce loop.
    ///
    /// Unlike [`Self::admit`], this does NOT bump `self.skip`: the hub owns
    /// path-scoped `PollSkip` invalidation for shared `common_dir` events while
    /// [`Self::admit`] retains the unconditional `PollSkip::event()` invariant
    /// for events from this worktree's own root and private `git_dir` stream.
    pub(crate) fn admit_common(&self, res: &Result<Event, notify::Error>) -> bool {
        let Ok(event) = res else {
            return true;
        };
        if event.need_rescan() || event.paths.is_empty() {
            return true;
        }
        if matches!(event.kind, EventKind::Access(_)) {
            return false;
        }
        event
            .paths
            .iter()
            .any(|path| !is_git_internal_noise(path, &self.internal_roots))
    }
}

/// Returns `true` only when `path` lies strictly under a fixed,
/// status-irrelevant subtree of `common_dir` that does not belong to this
/// checkout's own `git_dir` (`own_git_dir`).
///
/// Purely structural (no filesystem I/O or canonicalization) and fail-open:
/// any unrecognized path, non-normal component, or path outside `common_dir`
/// returns `false` so [`EventFilter::admit`] advances `PollSkip`.
fn is_status_irrelevant_common_path(
    path: &Path,
    own_git_dir: &Path,
    common_dir: &Path,
    is_linked: bool,
) -> bool {
    if is_linked && path.starts_with(own_git_dir) {
        return false;
    }
    let Ok(relative) = path.strip_prefix(common_dir) else {
        return false;
    };
    let mut components = relative.components().map(|c| match c {
        Component::Normal(part) => Some(part),
        _ => None,
    });
    let first = match components.next() {
        Some(Some(part)) => part,
        _ => return false,
    };
    let second = match components.next() {
        None => None,
        Some(Some(part)) => Some(part),
        Some(None) => return false,
    };
    let third = match components.next() {
        None => None,
        Some(Some(part)) => Some(part),
        Some(None) => return false,
    };
    if components.any(|c| c.is_none()) {
        return false;
    }
    match (
        first.to_str(),
        second.and_then(std::ffi::OsStr::to_str),
        third.and_then(std::ffi::OsStr::to_str),
    ) {
        // Sibling worktree private directories: `worktrees/<other>/**`.
        // For linked worktrees `own_git_dir` was already rejected above.
        (Some("worktrees"), _, _) if second.is_some() => true,
        // Waylode metadata and worktree teardown staging under `<common>`.
        (Some("gitpulse"), _, _) => true,
        (Some(dir), _, _) if dir == crate::engine::worktree::TEARDOWN_DIR => true,
        // Turn checkpoint refs under `<common>/refs/gitpulse/turns/**`.
        (Some("refs"), Some("gitpulse"), Some("turns")) => true,
        // Reflogs and object database under `<common>`.
        (Some("logs" | "objects"), _, _) => true,
        // Git's built-in fsmonitor daemon state and IPC socket.
        (Some("fsmonitor--daemon"), _, _) => true,
        (Some("fsmonitor--daemon.ipc"), None, None) if second.is_none() => true,
        // Main checkout's own HEAD and index do not affect a linked worktree.
        (Some("HEAD" | "index"), None, None) if is_linked && second.is_none() => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, ModifyKind};
    use notify::EventKind;

    fn filter(root: &Path, mode: RecursiveMode) -> Arc<EventFilter> {
        EventFilter::new(Some(root), vec![root.join(".git")], mode)
    }

    fn with_rules(filter: &EventFilter, prefixes: &[&str]) {
        let mut rules = IgnoreRules::builtin();
        rules.prefixes = prefixes.iter().map(|p| p.to_string()).collect();
        filter.publish_rules(Arc::new(rules));
    }

    fn write(path: PathBuf) -> Result<Event, notify::Error> {
        Ok(Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path))
    }

    #[test]
    fn a_nested_edit_is_forwarded_and_an_ignored_directory_write_is_not() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::Recursive);
        with_rules(&filter, &["gen"]);
        assert!(filter.admit(&write(root.join("src/deep/er/x.rs"))));
        assert!(!filter.admit(&write(root.join("gen/out/a.o"))));
        assert!(!filter.admit(&write(root.join("target/debug/x"))));
        assert!(!filter.admit(&write(root.join(".git/index.lock"))));
        assert!(filter.admit(&write(root.join(".git/index"))));
    }

    #[test]
    fn what_cannot_be_classified_is_never_dropped() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::Recursive);
        // Before the first rule set exists only the built-in names are known.
        assert!(filter.admit(&write(root.join("gen/out/a.o"))));
        assert!(!filter.admit(&write(root.join("target/debug/x"))));
        with_rules(&filter, &["gen"]);
        let rescan = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert!(filter.admit(&Ok(rescan)), "must-rescan");
        assert!(filter.admit(&Err(notify::Error::generic("lost"))), "error");
        assert!(
            filter.admit(&Ok(Event::new(EventKind::Other))),
            "an event with no path"
        );
        assert!(
            filter.admit(&Ok(Event::new(EventKind::Any).add_path(root.clone()))),
            "the root itself wakes the loop"
        );
    }

    #[test]
    fn a_non_recursive_root_watch_forwards_everything_it_is_given() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::NonRecursive);
        with_rules(&filter, &["gen"]);
        assert!(filter.admit(&write(root.join("gen/out/a.o"))));
        assert!(filter.admit(&write(root.join(".git/index.lock"))));
        assert_eq!(filter.examined(), 0, "no classification where none is due");
    }

    /// The poll's premise: EVERY callback invocation moves the epoch, whether
    /// or not the event is forwarded, and whatever it is.
    #[test]
    fn every_callback_invocation_moves_the_epoch_whatever_the_filter_says() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::Recursive);
        with_rules(&filter, &["gen"]);
        let rescan = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        let access = Event::new(EventKind::Access(notify::event::AccessKind::Any))
            .add_path(root.join("src/a.rs"));
        let cases: Vec<(&str, Result<Event, notify::Error>, bool)> = vec![
            ("a source edit", write(root.join("src/a.rs")), true),
            (
                "an ignored-directory write",
                write(root.join("gen/x.o")),
                false,
            ),
            (
                "a build-looking directory write",
                write(root.join("target/x")),
                false,
            ),
            (
                "git-internal noise",
                write(root.join(".git/index.lock")),
                false,
            ),
            ("an access event", Ok(access), false),
            ("a must-rescan flag", Ok(rescan), true),
            ("a backend error", Err(notify::Error::generic("lost")), true),
            (
                "an event with no path",
                Ok(Event::new(EventKind::Other)),
                true,
            ),
        ];
        for (what, event, forwarded) in cases {
            let before = filter.skip().epoch_now();
            assert_eq!(filter.admit(&event), forwarded, "{what}: forwarded");
            assert_eq!(filter.skip().epoch_now(), before + 1, "{what}: epoch");
        }
    }

    /// Where the root watch is not recursive nothing is counted: the poll
    /// there always reads (see `PollSkip::begin`).
    #[test]
    fn a_non_recursive_watch_cannot_vouch_for_anything() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::NonRecursive);
        let begun = filter.skip().begin(std::time::Instant::now(), true);
        assert!(begun.served.is_none() && begun.keep_under.is_none());
    }

    /// Ten thousand writes under an ignored directory: each is classified once,
    /// none is forwarded, and nothing spawns (this function has no process API).
    #[test]
    fn ten_thousand_ignored_writes_are_dropped_with_one_classification_each() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::Recursive);
        with_rules(&filter, &["out"]);
        for i in 0..10_000u32 {
            assert!(!filter.admit(&write(
                root.join("out")
                    .join(format!("d{}", i % 50))
                    .join(format!("f{i}.o"))
            )));
        }
        assert_eq!(filter.examined(), 10_000);
        assert!(filter.admit(&Ok(
            Event::new(EventKind::Create(CreateKind::File)).add_path(root.join("sentinel.txt"))
        )));
    }

    fn with_files(filter: &EventFilter, files: &[&str]) {
        let mut rules = IgnoreRules::builtin();
        rules.files = files.iter().map(|f| f.to_string()).collect();
        filter.publish_rules(Arc::new(rules));
    }

    /// Main produced no event at all for a nested ignored file (the backend
    /// discarded every nested path), so forwarding one is a new cost — except
    /// for known coverage artifacts, which are selectively admitted so the
    /// Coverage view refreshes promptly.
    #[test]
    fn a_write_to_a_listed_ignored_nested_file_forwards_nothing() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::Recursive);
        with_files(
            &filter,
            &["crates/p/lcov.info", ".claude/settings.local.json"],
        );
        // Known coverage artifacts are admitted even when listed as ignored.
        assert!(filter.admit(&write(root.join("crates/p/lcov.info"))));
        // Ordinary ignored files remain dropped.
        assert!(!filter.admit(&write(root.join(".claude/settings.local.json"))));
        // Not listed: forwarded, as is a tracked nested file.
        assert!(filter.admit(&write(root.join("crates/p/Cargo.toml"))));
        assert!(filter.admit(&write(root.join("crates/p/lcov.info.bak"))));
    }

    /// Known coverage artifacts are admitted even under gitignored directories
    /// like `coverage/`, while unrelated ignored files and build directories
    /// (`target/`, `node_modules/`) remain dropped.
    #[test]
    fn known_coverage_artifacts_are_selectively_admitted_outside_build_dirs() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::Recursive);
        let mut rules = IgnoreRules::builtin();
        rules.prefixes.insert("coverage".to_string());
        rules.files.insert("coverage/lcov.info".to_string());
        rules.files.insert("coverage/index.html".to_string());
        rules.files.insert("coverage.out".to_string());
        filter.publish_rules(Arc::new(rules));

        assert!(filter.admit(&write(root.join("coverage/lcov.info"))));
        assert!(filter.admit(&write(root.join("coverage/coverage-final.json"))));
        assert!(filter.admit(&write(root.join("coverage.out"))));
        assert!(filter.admit(&write(root.join("coverage/coverage.xml"))));

        // Non-artifact files under an ignored coverage dir stay dropped.
        assert!(!filter.admit(&write(root.join("coverage/index.html"))));
        assert!(!filter.admit(&write(root.join("coverage/lcov.info.tmp"))));
        // Build directories are never admitted, even for matching filenames.
        assert!(!filter.admit(&write(root.join("target/llvm-cov/lcov.info"))));
        assert!(!filter.admit(&write(root.join("node_modules/pkg/lcov.info"))));
    }

    /// An editor's atomic save writes a temporary file and renames it over the
    /// tracked file; the tracked path must still be forwarded, together with
    /// the temporary one and on its own.
    #[test]
    fn an_atomic_save_over_a_tracked_file_is_still_forwarded() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::Recursive);
        // The temporary name is itself ignored (`*.swp`), the tracked one is not.
        with_files(&filter, &["src/.main.rs.swp"]);
        let rename = Event::new(EventKind::Modify(ModifyKind::Name(
            notify::event::RenameMode::Both,
        )))
        .add_path(root.join("src/.main.rs.swp"))
        .add_path(root.join("src/main.rs"));
        assert!(filter.admit(&Ok(rename)), "both paths in one event");
        assert!(
            filter.admit(&write(root.join("src/main.rs"))),
            "the tracked path alone"
        );
        assert!(
            !filter.admit(&write(root.join("src/.main.rs.swp"))),
            "the swap file alone"
        );
    }

    /// A `.gitignore` under a directory the list names is dropped here, so it
    /// cannot ask for a reload; see the module comment for why that is fine.
    #[test]
    fn a_rule_file_under_an_ignored_or_build_directory_is_dropped() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::Recursive);
        with_rules(&filter, &["gen"]);
        assert!(!filter.admit(&write(root.join("gen/.gitignore"))));
        assert!(!filter.admit(&write(root.join("node_modules/pkg/.gitignore"))));
        assert!(filter.admit(&write(root.join("src/.gitignore"))));
    }

    /// Status-irrelevant subtrees under the shared common git directory do not
    /// move `PollSkip::epoch_now()` for a linked worktree, allowing both
    /// `PollSkip::begin` (`serve_kept`) and `PollSkip::vouch_for_cell` to skip.
    #[test]
    fn status_irrelevant_common_dir_paths_do_not_advance_linked_worktree_epoch() {
        let temp = tempfile::TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let common = base.join("main/.git");
        let own_git_dir = common.join("worktrees/idle");
        let linked_root = base.join("idle");
        std::fs::create_dir_all(&own_git_dir).unwrap();
        std::fs::create_dir_all(&linked_root).unwrap();

        let filter = EventFilter::new(
            Some(&linked_root),
            vec![own_git_dir.clone(), common.clone()],
            RecursiveMode::Recursive,
        );
        #[cfg(unix)]
        let (t0, epoch) = {
            let t0 = std::time::Instant::now();
            let begun = filter.skip().begin(t0, true);
            let ep = begun.keep_under.expect("armed recursive filter");
            filter.skip().settle(ep, &[], t0);
            (t0, ep)
        };

        let irrelevant_paths = [
            common.join("worktrees/active/index"),
            common.join("worktrees/active/HEAD"),
            common.join("worktrees/active/logs/HEAD"),
            common.join("objects/ab/cdef0123456789"),
            common.join("objects/pack/pack-123.pack"),
            common.join("logs/HEAD"),
            common.join("logs/refs/heads/main"),
            common.join("refs/gitpulse/turns/0123456789abcdef/0001"),
            common.join("gitpulse/file-claims.jsonl"),
            common.join("gitpulse/live-sessions/sess-1.json"),
            common.join("gitpulse/campaigns/dag.json"),
            common.join("gitpulse-teardown/1-2-3/file.rs"),
            common.join("fsmonitor--daemon/cookies/4242-1"),
            common.join("fsmonitor--daemon.ipc"),
            common.join("HEAD"),
            common.join("index"),
        ];

        for path in &irrelevant_paths {
            let before = filter.skip().epoch_now();
            let _ = filter.admit(&write(path.clone()));
            assert_eq!(
                filter.skip().epoch_now(),
                before,
                "{} must not advance linked worktree epoch",
                path.display()
            );
        }

        // Multi-path event naming only status-irrelevant common paths.
        let multi = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(common.join("worktrees/active/index"))
            .add_path(common.join("objects/ab/cdef"));
        let before = filter.skip().epoch_now();
        let _ = filter.admit(&Ok(multi));
        assert_eq!(filter.skip().epoch_now(), before);

        #[cfg(unix)]
        {
            assert!(
                filter.skip().begin(t0, true).served.is_some(),
                "PollSkip::serve_kept must skip after sibling common-dir noise"
            );
            assert!(
                filter.skip().vouch_for_cell(epoch, t0, t0),
                "PollSkip::vouch_for_cell must vouch after sibling common-dir noise"
            );
        }
    }

    /// Any event that can affect a linked worktree's status — worktree-root
    /// edits (including ignored dirs), own `git_dir` writes, shared rules/refs,
    /// unrecognized common files, rescan flags, pathless events, and backend
    /// errors — must still advance `PollSkip::epoch_now()`.
    #[test]
    fn status_relevant_and_fail_open_events_advance_linked_worktree_epoch() {
        let temp = tempfile::TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let common = base.join("main/.git");
        let own_git_dir = common.join("worktrees/idle");
        let linked_root = base.join("idle");
        std::fs::create_dir_all(&own_git_dir).unwrap();
        std::fs::create_dir_all(&linked_root).unwrap();

        let filter = EventFilter::new(
            Some(&linked_root),
            vec![own_git_dir.clone(), common.clone()],
            RecursiveMode::Recursive,
        );
        with_rules(&filter, &["gen"]);

        let rescan_with_irrelevant = Event::new(EventKind::Other)
            .add_path(common.join("objects/ab/cdef"))
            .set_flag(notify::event::Flag::Rescan);
        let mixed = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(common.join("objects/ab/cdef"))
            .add_path(common.join("refs/heads/main"));

        let cases: Vec<(&str, Result<Event, notify::Error>)> = vec![
            ("worktree source edit", write(linked_root.join("src/a.rs"))),
            (
                "worktree ignored dir edit",
                write(linked_root.join("gen/out.o")),
            ),
            (
                "worktree build dir edit",
                write(linked_root.join("target/debug/bin")),
            ),
            ("own git_dir index", write(own_git_dir.join("index"))),
            ("own git_dir HEAD", write(own_git_dir.join("HEAD"))),
            ("own git_dir logs", write(own_git_dir.join("logs/HEAD"))),
            ("common config", write(common.join("config"))),
            ("common info/exclude", write(common.join("info/exclude"))),
            ("common packed-refs", write(common.join("packed-refs"))),
            (
                "common refs/heads/main",
                write(common.join("refs/heads/main")),
            ),
            (
                "common refs/gitpulse/ops",
                write(common.join("refs/gitpulse/ops/1")),
            ),
            ("common dir itself", write(common.clone())),
            (
                "common worktrees dir itself",
                write(common.join("worktrees")),
            ),
            ("common unrecognized file", write(common.join("shallow"))),
            (
                "common traversal path",
                write(common.join("objects/../index")),
            ),
            ("mixed irrelevant + ref", Ok(mixed)),
            ("rescan flag", Ok(rescan_with_irrelevant)),
            ("pathless event", Ok(Event::new(EventKind::Other))),
            ("backend error", Err(notify::Error::generic("lost"))),
        ];

        for (what, event) in cases {
            let before = filter.skip().epoch_now();
            let _ = filter.admit(&event);
            assert_eq!(
                filter.skip().epoch_now(),
                before + 1,
                "{what} must advance linked worktree epoch"
            );
        }
    }

    /// For the main worktree (`git_dir == common_dir`), `<common>/HEAD`,
    /// `<common>/index`, `<common>/config`, `<common>/info/**`, and
    /// `<common>/refs/**` (except `refs/gitpulse/turns/**`) still advance the
    /// epoch, while sibling worktree and common metadata subtrees do not.
    #[test]
    fn main_worktree_advances_on_own_head_and_index_but_skips_sibling_and_metadata_subtrees() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let common = root.join(".git");
        std::fs::create_dir_all(&common).unwrap();
        let filter = filter(&root, RecursiveMode::Recursive);

        for path in [
            common.join("HEAD"),
            common.join("index"),
            common.join("config"),
            common.join("info/exclude"),
            common.join("packed-refs"),
            common.join("refs/heads/main"),
            common.join("refs/gitpulse/ops/1"),
        ] {
            let before = filter.skip().epoch_now();
            let _ = filter.admit(&write(path.clone()));
            assert_eq!(
                filter.skip().epoch_now(),
                before + 1,
                "main worktree must advance epoch on {}",
                path.display()
            );
        }

        for path in [
            common.join("worktrees/agent-1/index"),
            common.join("worktrees/agent-1/HEAD"),
            common.join("objects/ab/cdef"),
            common.join("logs/HEAD"),
            common.join("refs/gitpulse/turns/0123456789abcdef/0001"),
            common.join("gitpulse/file-claims.jsonl"),
            common.join("gitpulse-teardown/1-2-3"),
            common.join("fsmonitor--daemon/cookies/1"),
            common.join("fsmonitor--daemon.ipc"),
        ] {
            let before = filter.skip().epoch_now();
            let _ = filter.admit(&write(path.clone()));
            assert_eq!(
                filter.skip().epoch_now(),
                before,
                "main worktree must skip epoch on {}",
                path.display()
            );
        }
    }
}
