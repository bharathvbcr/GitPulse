// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
//! does not use this gate's verdict either: the callback counts every
//! invocation, before any filtering, so an event dropped here still ends it.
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

use super::common_dir_hub::{
    classify_common_dir_event, read_head_branch_ref, CommonDirEventKind, RefInterest,
};
use super::debouncer::Registration;
use super::skip::PollSkip;
use super::{event_has_signal, is_worktree_root, IgnoreRules};
use crate::engine::git_reader::FileStatus;
use notify::{Event, EventKind, RecursiveMode};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};

/// How the worktree root is registered. Recursive only where the backend's
/// recursion is a user-space filter over a kernel-recursive stream (FSEvents).
pub(crate) const ROOT_WATCH_MODE: RecursiveMode = if cfg!(target_os = "macos") {
    RecursiveMode::Recursive
} else {
    RecursiveMode::NonRecursive
};

pub(crate) struct EventFilter {
    recursive: AtomicBool,
    root: PathBuf,
    root_canonical: Option<PathBuf>,
    internal_roots: Vec<PathBuf>,
    /// Canonical form of `internal_roots[0]` (this worktree's own `git_dir`),
    /// cached at construction so callback filtering performs zero I/O.
    own_git_canonical: Option<PathBuf>,
    /// Shared `<common_dir>` when known (for linked worktrees, the main
    /// repository's `.git` directory; for the main worktree, its own `.git`).
    common_dir: Option<PathBuf>,
    common_canonical: Option<PathBuf>,
    /// Which loose branches under `<common_dir>/refs/heads/*` wake this
    /// worktree. Shared with [`super::common_dir_hub::CommonDirHub`] so
    /// updating it on a `HEAD` change updates both layers atomically.
    ref_interest: Arc<RwLock<RefInterest>>,
    /// The rule set the debounce loop classifies with, published by it after
    /// every load: one load serves both.
    rules: RwLock<Arc<IgnoreRules>>,
    /// Counts every callback invocation, before any filtering, so the poll can
    /// tell that nothing at all happened (see [`super::skip`]).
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
    #[cfg(test)]
    pub(crate) fn new(
        root: Option<&Path>,
        internal_roots: Vec<PathBuf>,
        root_mode: RecursiveMode,
    ) -> Arc<Self> {
        Self::new_with_common(
            root,
            internal_roots,
            None,
            RefInterest {
                tracked_branch: None,
                base_ref: None,
                repo_wide: true,
            },
            root_mode,
        )
    }

    pub(crate) fn new_with_common(
        root: Option<&Path>,
        internal_roots: Vec<PathBuf>,
        common_dir: Option<&Path>,
        interest: RefInterest,
        root_mode: RecursiveMode,
    ) -> Arc<Self> {
        let recursive = root.is_some() && root_mode == RecursiveMode::Recursive;
        let own_git_canonical = internal_roots.first().and_then(|d| d.canonicalize().ok());
        Arc::new(Self {
            recursive: AtomicBool::new(recursive),
            skip: PollSkip::new(root, recursive),
            root: root.map(Path::to_path_buf).unwrap_or_default(),
            root_canonical: root.and_then(|root| root.canonicalize().ok()),
            internal_roots,
            own_git_canonical,
            common_dir: common_dir.map(Path::to_path_buf),
            common_canonical: common_dir.and_then(|dir| dir.canonicalize().ok()),
            ref_interest: Arc::new(RwLock::new(interest)),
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

    pub(crate) fn ref_interest(&self) -> Arc<RwLock<RefInterest>> {
        Arc::clone(&self.ref_interest)
    }

    /// Re-reads `<git_dir>/HEAD` off the native callback thread and updates
    /// the tracked branch ref shared with [`super::common_dir_hub::CommonDirHub`].
    pub(crate) fn refresh_tracked_branch(&self, git_dir: &Path) {
        let branch = read_head_branch_ref(git_dir);
        let mut guard = self
            .ref_interest
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        guard.tracked_branch = branch;
    }

    #[cfg(test)]
    pub(crate) fn set_tracked_branch(&self, branch: Option<String>) {
        self.ref_interest
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .tracked_branch = branch;
    }

    #[cfg(test)]
    pub(crate) fn set_repo_wide(&self, repo_wide: bool) {
        self.ref_interest
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .repo_wide = repo_wide;
    }

    /// Zero-I/O check: returns `true` when `event` names ONLY ignorable
    /// `<common_dir>` paths — either internal git noise (`*.lock`, `objects/*`,
    /// `logs/*`, a sibling's index, etc., excluding this checkout's own `git_dir`
    /// state such as `index`/`HEAD`) or loose/remote branch refs that do not
    /// match this worktree's tracked branch, base ref, or repo-wide scope.
    ///
    /// Fail-open: returns `false` for worktree-root paths, `packed-refs*`,
    /// `reftable/*`, `config`, `<common_dir>` root events, `need_rescan()`, or
    /// pathless events.
    pub(crate) fn is_ignorable_common_dir_event(&self, event: &Event) -> bool {
        let Some(common_dir) = self.common_dir.as_deref() else {
            return false;
        };
        if let Some(own_git_dir) = self.internal_roots.first() {
            let own_canon = self.own_git_canonical.as_deref();
            if event
                .paths
                .iter()
                .any(|p| is_own_checkout_git_state(p, own_git_dir, own_canon))
            {
                return false;
            }
        }
        let branches =
            match classify_common_dir_event(event, common_dir, self.common_canonical.as_deref()) {
                CommonDirEventKind::Ignore => return true,
                CommonDirEventKind::LooseBranches(branches)
                | CommonDirEventKind::RemoteRefs {
                    branch_refs: branches,
                } => branches,
                CommonDirEventKind::SharedBurst(_) | CommonDirEventKind::FailOpenImmediate => {
                    return false;
                }
            };
        let interest = self
            .ref_interest
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        !branches.iter().any(|b| interest.matches_branch(b))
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

    /// True when the root watch currently has verified recursive coverage.
    pub(crate) fn recursive(&self) -> bool {
        self.recursive.load(Ordering::Acquire)
    }

    /// Marks this filter as degraded to non-recursive coverage (e.g. after
    /// Linux `inotify` `ENOSPC`), immediately ending vouching.
    pub(crate) fn degrade_non_recursive(&self) {
        self.recursive.store(false, Ordering::Release);
        self.skip.degrade_non_recursive();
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
                let printed = relative.to_string_lossy();
                if cfg!(windows) {
                    rules.files.contains(printed.replace('\\', "/").as_str())
                } else {
                    rules.files.contains(printed.as_ref())
                }
            })
        })
    }

    /// Whether `res` is handed to the debounce loop. Runs on the backend's
    /// thread: it spawns nothing and takes only the rule set's read lock.
    pub(crate) fn admit(&self, res: &Result<Event, notify::Error>) -> bool {
        if !self.recursive.load(Ordering::Acquire) {
            return true;
        }
        let Ok(event) = res else {
            self.skip.event();
            return true;
        };
        let root_canonical = self.root_canonical.as_deref();
        let is_common_root_lifecycle = matches!(
            event.kind,
            EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))
        ) && self.common_dir.as_deref().is_some_and(|common| {
            let common_canon = self.common_canonical.as_deref();
            event
                .paths
                .iter()
                .any(|path| path == common || common_canon.is_some_and(|c| path == c))
        });
        if is_common_root_lifecycle
            || event
                .paths
                .iter()
                .any(|path| is_worktree_root(path, &self.root, root_canonical))
        {
            self.skip.event();
            #[cfg(test)]
            self.examined.fetch_add(
                event.paths.len() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
            return true;
        }
        // Narrow `<common_dir>` exemption: ignorable sibling git noise and
        // unrelated sibling branch refs strictly inside `common_dir` drop
        // before advancing `PollSkip` so idle siblings stay vouched.
        if self.is_ignorable_common_dir_event(event) {
            return false;
        }
        // For every worktree-root path and every non-ignorable event, the poll
        // may not skip on the strength of a read that began before it. Nothing
        // below may influence that.
        self.skip.event();
        let rules = Arc::clone(&self.rules.read().unwrap_or_else(PoisonError::into_inner));
        #[cfg(test)]
        self.examined.fetch_add(
            event.paths.len() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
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
}

/// Returns `true` if `path` is a non-lock checkout state file inside this
/// worktree's own `git_dir` (e.g. `HEAD`, `index`, `MERGE_HEAD`, `rebase-merge/*`)
/// that must still advance `PollSkip` and wake the watcher even when
/// `own_git_dir == common_dir` (the main worktree).
fn is_own_checkout_git_state(
    path: &Path,
    own_git_dir: &Path,
    own_canonical: Option<&Path>,
) -> bool {
    let Some(relative) = path
        .strip_prefix(own_git_dir)
        .ok()
        .or_else(|| own_canonical.and_then(|canon| path.strip_prefix(canon).ok()))
    else {
        return false;
    };
    let mut comps = relative.components().filter_map(|c| match c {
        Component::Normal(s) => s.to_str(),
        _ => None,
    });
    let Some(first) = comps.next() else {
        return false;
    };
    let last = relative.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if last.ends_with(".lock") {
        return false;
    }
    match first {
        "HEAD" | "index" | "MERGE_HEAD" | "CHERRY_PICK_HEAD" | "REBASE_HEAD" | "REVERT_HEAD"
        | "BISECT_START" | "BISECT_LOG" | "config.worktree" | "rebase-merge" | "rebase-apply"
        | "sequencer" => true,
        "info" => comps.next() == Some("exclude"),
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

    /// The poll's premise for worktree-root paths (and filters without a
    /// `<common_dir>` exemption): EVERY callback invocation moves the epoch,
    /// whether or not the event is forwarded, and whatever it is.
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
    /// discarded every nested path), so forwarding one is a new cost.
    #[test]
    fn a_write_to_a_listed_ignored_nested_file_forwards_nothing() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let filter = filter(&root, RecursiveMode::Recursive);
        with_files(
            &filter,
            &["crates/p/lcov.info", ".claude/settings.local.json"],
        );
        assert!(!filter.admit(&write(root.join("crates/p/lcov.info"))));
        assert!(!filter.admit(&write(root.join(".claude/settings.local.json"))));
        // Not listed: forwarded, as is a tracked nested file.
        assert!(filter.admit(&write(root.join("crates/p/Cargo.toml"))));
        assert!(filter.admit(&write(root.join("crates/p/lcov.info.bak"))));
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

    #[test]
    fn common_dir_loose_branch_filtering_preserves_fail_open_and_poll_skip() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let common = root.join(".git");
        std::fs::create_dir_all(common.join("refs/heads")).unwrap();
        let filter = EventFilter::new_with_common(
            Some(&root),
            vec![common.clone()],
            Some(&common),
            RefInterest {
                tracked_branch: Some("refs/heads/branch-a".into()),
                base_ref: Some("refs/heads/main".into()),
                repo_wide: false,
            },
            RecursiveMode::Recursive,
        );

        // Narrow `<common_dir>` exemption: unrelated sibling branch and internal
        // git noise are dropped BEFORE advancing PollSkip so idle siblings stay
        // vouched.
        let before = filter.skip().epoch_now();
        for noise in [
            common.join("refs/heads/branch-b"),
            common.join("refs/heads/branch-a.lock"),
            common.join("index.lock"),
            common.join("objects/ab/1234567890"),
            common.join("logs/HEAD"),
            common.join("worktrees/wt-2/index"),
            common.join("unknown-internal-meta"),
        ] {
            assert!(
                !filter.admit(&write(noise.clone())),
                "{} must be dropped",
                noise.display()
            );
            assert_eq!(
                filter.skip().epoch_now(),
                before,
                "{} must leave PollSkip epoch unchanged",
                noise.display()
            );
        }

        // Worktree-root paths ALWAYS advance PollSkip even when dropped as build noise.
        assert!(!filter.admit(&write(root.join("target/debug/out"))));
        assert_eq!(filter.skip().epoch_now(), before + 1);

        // Main worktree's own checkout state (.git/index, .git/HEAD) is still admitted
        // and advances PollSkip.
        assert!(filter.admit(&write(common.join("index"))));
        assert!(filter.admit(&write(common.join("HEAD"))));

        // Tracked branch and base ref are admitted and advance PollSkip.
        let before_ref = filter.skip().epoch_now();
        assert!(filter.admit(&write(common.join("refs/heads/branch-a"))));
        assert_eq!(filter.skip().epoch_now(), before_ref + 1);
        assert!(filter.admit(&write(common.join("refs/heads/main"))));

        // Fail-open shared files, root removal, rescan, error, and pathless events are admitted.
        assert!(filter.admit(&write(common.join("packed-refs"))));
        assert!(filter.admit(&write(common.join("reftable/tables.list"))));
        assert!(filter.admit(&write(common.join("config"))));
        assert!(filter.admit(&Ok(Event::new(EventKind::Remove(
            notify::event::RemoveKind::Folder
        ))
        .add_path(common.clone()))));
        let rescan = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert!(filter.admit(&Ok(rescan)));
        assert!(filter.admit(&Err(notify::Error::generic("lost"))));
        assert!(filter.admit(&Ok(Event::new(EventKind::Other))));

        // Switching tracked branch updates filtering immediately.
        filter.set_tracked_branch(Some("refs/heads/branch-b".into()));
        assert!(filter.admit(&write(common.join("refs/heads/branch-b"))));
        let before_old = filter.skip().epoch_now();
        assert!(!filter.admit(&write(common.join("refs/heads/branch-a"))));
        assert_eq!(filter.skip().epoch_now(), before_old);

        // Repo-wide scope admits all branches.
        filter.set_repo_wide(true);
        assert!(filter.admit(&write(common.join("refs/heads/branch-a"))));
        assert!(filter.admit(&write(common.join("refs/heads/branch-c"))));
    }

    #[test]
    fn linked_worktree_filter_keeps_poll_skip_vouched_on_sibling_git_activity() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let common = root.join("main/.git");
        let own_git_dir = common.join("worktrees/wt-1");
        let wt_root = root.join("wt-1");
        std::fs::create_dir_all(&own_git_dir).unwrap();
        std::fs::create_dir_all(common.join("worktrees/wt-2")).unwrap();
        std::fs::create_dir_all(&wt_root).unwrap();

        let filter = EventFilter::new_with_common(
            Some(&wt_root),
            vec![own_git_dir.clone(), common.clone()],
            Some(&common),
            RefInterest {
                tracked_branch: Some("refs/heads/wt-1".into()),
                base_ref: Some("refs/heads/main".into()),
                repo_wide: false,
            },
            RecursiveMode::Recursive,
        );

        let before = filter.skip().epoch_now();
        // Sibling worktree index, main checkout index/HEAD, objects, logs, locks,
        // and unknown files under common_dir must all leave PollSkip unchanged.
        for noise in [
            common.join("worktrees/wt-2/index"),
            common.join("index"),
            common.join("HEAD"),
            common.join("objects/01/abcdef"),
            common.join("logs/refs/heads/wt-2"),
            common.join("refs/heads/wt-2.lock"),
            common.join("refs/heads/wt-2"),
            common.join("gc.pid"),
        ] {
            assert!(!filter.admit(&write(noise.clone())));
            assert_eq!(filter.skip().epoch_now(), before);
        }

        // Own linked worktree index and HEAD still admit and advance PollSkip.
        assert!(filter.admit(&write(own_git_dir.join("index"))));
        assert_eq!(filter.skip().epoch_now(), before + 1);
        assert!(filter.admit(&write(own_git_dir.join("HEAD"))));
        assert_eq!(filter.skip().epoch_now(), before + 2);
    }
}
