// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared Linux `inotify` descriptor budget controller and directory watch
//! planner used by both [`super::multiplexer::WorktreeWatchMultiplexer`] and
//! [`super::common_dir_hub::CommonDirHub`].
//!
//! Linux `inotify` allocates one watch descriptor per watched directory.
//! Sharing a single [`LinuxInotifyBudget`] across worktree watches and shared
//! `<common_dir>` watches guarantees that combined descriptor usage never
//! exceeds the configured host ceiling ([`DEFAULT_LINUX_INOTIFY_BUDGET`]),
//! while pruning `.git` internal noise trees (`objects/`, `worktrees/`,
//! `logs/`, `hooks/`, `info/`, `modules/`) and worktree build directories
//! *before* registration.

use super::is_build_dir_name;
use notify::RecursiveMode;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Default process-wide Linux `inotify` directory-descriptor budget shared
/// across worktree and `<common_dir>` watchers when
/// `/proc/sys/fs/inotify/max_user_watches` is unavailable or unparseable.
pub(crate) const DEFAULT_LINUX_INOTIFY_BUDGET: usize = 2048;

/// Upper ceiling for the probed Linux `inotify` budget so hosts with very large
/// `fs.inotify.max_user_watches` values (e.g. 524,288+) do not allow runaway
/// descriptor allocation in a single desktop process.
#[cfg(any(target_os = "linux", test))]
const MAX_PROBED_LINUX_BUDGET: usize = 16_384;

/// Sysctl procfs path reporting the per-user Linux `inotify` watch limit.
#[cfg(target_os = "linux")]
const LINUX_MAX_USER_WATCHES_PATH: &str = "/proc/sys/fs/inotify/max_user_watches";

/// Computes the process-wide Linux `inotify` budget from the raw text of
/// `/proc/sys/fs/inotify/max_user_watches`.
///
/// Reserves half of the kernel ceiling (leaving headroom for other desktop
/// processes and editors on the host), capped at [`MAX_PROBED_LINUX_BUDGET`].
/// Falls back to [`DEFAULT_LINUX_INOTIFY_BUDGET`] when `raw` is absent or
/// unparseable.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_linux_inotify_budget(raw: Option<&str>) -> usize {
    let Some(max_watches) = raw.and_then(|value| value.trim().parse::<usize>().ok()) else {
        return DEFAULT_LINUX_INOTIFY_BUDGET;
    };
    if max_watches == 0 {
        return 0;
    }
    (max_watches / 2).clamp(1, MAX_PROBED_LINUX_BUDGET)
}

/// Probes `/proc/sys/fs/inotify/max_user_watches` on Linux to initialize the
/// shared [`LinuxInotifyBudget`], falling back to
/// [`DEFAULT_LINUX_INOTIFY_BUDGET`] on non-Linux hosts or read errors.
pub(crate) fn probe_linux_inotify_budget() -> usize {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string(LINUX_MAX_USER_WATCHES_PATH).ok();
        parse_linux_inotify_budget(raw.as_deref())
    }
    #[cfg(not(target_os = "linux"))]
    {
        DEFAULT_LINUX_INOTIFY_BUDGET
    }
}

/// Top-level subdirectories inside a Git `<common_dir>` that are pruned before
/// Linux `inotify` watch registration. Only direct children of `<common_dir>`
/// match these names so nested branch folders such as `refs/heads/logs/foo` or
/// `refs/heads/modules/bar` are never excluded.
const COMMON_DIR_PRUNED_DIRS: &[&str] =
    &["objects", "worktrees", "logs", "hooks", "info", "modules"];

/// The most descriptors the folders of linked worktrees take, a few for each.
/// Beyond that, only their coming and going is watched, not their `HEAD`.
const WORKTREES_WATCH_LIMIT: usize = 256;

/// Thread-safe Linux `inotify` descriptor budget shared across
/// [`super::multiplexer::WorktreeWatchMultiplexer`] and
/// [`super::common_dir_hub::CommonDirHub`].
pub(crate) struct LinuxInotifyBudget {
    limit: usize,
    used: AtomicUsize,
}

impl LinuxInotifyBudget {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            used: AtomicUsize::new(0),
        }
    }

    /// Process-wide shared Linux `inotify` budget used by
    /// `CommonDirHub::global()` and `WorktreeWatchMultiplexer::new()`.
    ///
    /// Initialized by probing `/proc/sys/fs/inotify/max_user_watches` on Linux
    /// (falling back to [`DEFAULT_LINUX_INOTIFY_BUDGET`]).
    pub(crate) fn global() -> &'static Arc<Self> {
        static BUDGET: OnceLock<Arc<LinuxInotifyBudget>> = OnceLock::new();
        BUDGET.get_or_init(|| Arc::new(LinuxInotifyBudget::new(probe_linux_inotify_budget())))
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    pub(crate) fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }

    pub(crate) fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.used())
    }

    /// Atomically reserves `count` descriptors if `used + count <= limit`.
    /// Returns `true` on success and `false` (leaving `used` unchanged) if the
    /// reservation would exceed the budget.
    pub(crate) fn try_reserve(&self, count: usize) -> bool {
        if count == 0 {
            return true;
        }
        let mut current = self.used.load(Ordering::Acquire);
        loop {
            let Some(next) = current.checked_add(count) else {
                return false;
            };
            if next > self.limit {
                return false;
            }
            match self.used.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    /// Atomically reserves `count` descriptors, invoking `reclaim_one`
    /// repeatedly while `remaining() < count` until either the reservation
    /// succeeds or `reclaim_one` reports no more reclaimable watchers.
    ///
    /// Short-circuits immediately when `count > self.limit` so callers never
    /// evict live watchers for a registration that cannot fit even in an empty
    /// budget.
    pub(crate) fn try_reserve_with_reclaim(
        &self,
        count: usize,
        mut reclaim_one: impl FnMut() -> bool,
    ) -> bool {
        if self.try_reserve(count) {
            return true;
        }
        if count > self.limit {
            return false;
        }
        while reclaim_one() {
            if self.try_reserve(count) {
                return true;
            }
        }
        self.try_reserve(count)
    }

    /// Releases `count` previously reserved descriptors back to the budget.
    pub(crate) fn release(&self, count: usize) {
        if count == 0 {
            return;
        }
        let mut current = self.used.load(Ordering::Acquire);
        while let Err(actual) = self.used.compare_exchange_weak(
            current,
            current.saturating_sub(count),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            current = actual;
        }
    }
}

/// Result of planning Linux `inotify` watch registrations for a directory tree
/// under a descriptor budget while excluding pruned subdirectories.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct LinuxWatchPlan {
    pub(crate) paths: Vec<(PathBuf, RecursiveMode)>,
    pub(crate) descriptors_needed: usize,
    pub(crate) excluded_dirs: usize,
    pub(crate) budget_exceeded: bool,
}

/// Plans bounded `inotify` registrations for a worktree `root` without
/// registering `.git`, built-in build directories (`target`, `node_modules`,
/// etc.), or any `ignored_prefixes`.
///
/// Subtrees containing no excluded directories are registered with
/// `RecursiveMode::Recursive` (so `inotify` automatically covers newly created
/// nested directories); ancestors of excluded directories are registered with
/// `RecursiveMode::NonRecursive` and their non-excluded children are planned
/// recursively.
pub(crate) fn plan_linux_worktree_watches(
    root: &Path,
    budget: usize,
    ignored_prefixes: &HashSet<String>,
) -> LinuxWatchPlan {
    plan_linux_watches(root, budget, false, &|name, child_rel| {
        name == ".git" || is_build_dir_name(name) || ignored_prefixes.contains(child_rel)
    })
}

/// Plans bounded `inotify` registrations for a Git `<common_dir>` without
/// registering `objects/`, `logs/`, `hooks/`, `info/`, or `modules/`. Of
/// `worktrees/`, as much as fits: all of it, or the folder alone, or nothing.
///
/// `<common_dir>` itself is always registered with `RecursiveMode::NonRecursive`
/// so future creation of `objects/` or `worktrees/` subdirectories never causes
/// `notify` to watch them recursively, while nested `refs/` and `reftable/`
/// subdirectories are registered with `RecursiveMode::Recursive` and counted
/// against `budget`.
pub(crate) fn plan_linux_common_dir_watches(common_dir: &Path, budget: usize) -> LinuxWatchPlan {
    let mut plan = plan_linux_watches(common_dir, budget, true, &|_name, child_rel| {
        COMMON_DIR_PRUNED_DIRS.contains(&child_rel)
    });
    let left = budget.saturating_sub(plan.descriptors_needed);
    if !plan.budget_exceeded {
        if let Some((path, mode, descriptors)) = plan_linux_worktrees_watch(common_dir, left) {
            plan.paths.push((path, mode));
            plan.descriptors_needed += descriptors;
        }
    }
    plan
}

/// The watch on `<common_dir>/worktrees` that fits in `budget`, with its cost.
pub(crate) fn plan_linux_worktrees_watch(
    common_dir: &Path,
    budget: usize,
) -> Option<(PathBuf, RecursiveMode, usize)> {
    let worktrees = common_dir.join("worktrees");
    if budget == 0 || !worktrees.is_dir() {
        return None;
    }
    let all = plan_linux_watches(
        &worktrees,
        budget.min(WORKTREES_WATCH_LIMIT),
        false,
        &|_, _| false,
    );
    Some(if all.budget_exceeded {
        (worktrees, RecursiveMode::NonRecursive, 1)
    } else {
        (worktrees, RecursiveMode::Recursive, all.descriptors_needed)
    })
}

fn plan_linux_watches(
    root: &Path,
    budget: usize,
    force_root_non_recursive: bool,
    exclude: &impl Fn(&str, &str) -> bool,
) -> LinuxWatchPlan {
    let mut plan = LinuxWatchPlan::default();
    if budget == 0 {
        plan.budget_exceeded = true;
        return plan;
    }
    let _ = plan_dir_recursive(
        root,
        "",
        budget,
        force_root_non_recursive,
        exclude,
        &mut plan,
    );
    if plan.budget_exceeded {
        plan.paths.clear();
    }
    plan
}

/// Returns `(has_excluded_descendant, subtree_dir_count)` for `dir`.
fn plan_dir_recursive(
    dir: &Path,
    rel_prefix: &str,
    budget: usize,
    force_non_recursive: bool,
    exclude: &impl Fn(&str, &str) -> bool,
    plan: &mut LinuxWatchPlan,
) -> (bool, usize) {
    if plan.budget_exceeded {
        return (false, 0);
    }
    // Count `dir` itself.
    if plan.descriptors_needed.saturating_add(1) > budget {
        plan.budget_exceeded = true;
        return (false, 0);
    }
    plan.descriptors_needed += 1;

    let Ok(entries) = std::fs::read_dir(dir) else {
        plan.paths
            .push((dir.to_path_buf(), RecursiveMode::NonRecursive));
        return (false, 1);
    };

    let mut child_dirs: Vec<(PathBuf, String)> = Vec::new();
    let mut has_excluded = force_non_recursive;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let name_os = entry.file_name();
        let name = name_os.to_string_lossy();
        let child_rel = if rel_prefix.is_empty() {
            name.to_ascii_lowercase()
        } else {
            format!("{rel_prefix}/{}", name.to_ascii_lowercase())
        };
        if exclude(&name, &child_rel) {
            has_excluded = true;
            plan.excluded_dirs += 1;
            continue;
        }
        child_dirs.push((entry.path(), child_rel));
    }

    let checkpoint = plan.paths.len();
    let mut total_dirs = 1usize;
    let mut any_child_excluded = has_excluded;

    for (child_path, child_rel) in child_dirs {
        let (child_excl, child_count) =
            plan_dir_recursive(&child_path, &child_rel, budget, false, exclude, plan);
        if plan.budget_exceeded {
            return (true, total_dirs);
        }
        any_child_excluded |= child_excl;
        total_dirs += child_count;
    }

    if !any_child_excluded {
        // Nothing excluded beneath `dir`: collapse child registrations into a
        // single `Recursive` watch on `dir` so new subdirectories are watched
        // automatically by `notify`'s inotify backend.
        plan.paths.truncate(checkpoint);
        plan.paths
            .push((dir.to_path_buf(), RecursiveMode::Recursive));
    } else {
        // An excluded directory exists beneath `dir` (or root is forced
        // non-recursive): watch `dir` itself non-recursively while keeping the
        // planned watches for its non-excluded children.
        plan.paths
            .push((dir.to_path_buf(), RecursiveMode::NonRecursive));
    }

    (any_child_excluded, total_dirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_reserve_and_release_enforce_limit_atomically() {
        let budget = LinuxInotifyBudget::new(10);
        assert_eq!(budget.limit(), 10);
        assert_eq!(budget.used(), 0);
        assert_eq!(budget.remaining(), 10);

        assert!(budget.try_reserve(6));
        assert_eq!(budget.used(), 6);
        assert_eq!(budget.remaining(), 4);

        assert!(
            !budget.try_reserve(5),
            "must reject reservation above limit"
        );
        assert_eq!(
            budget.used(),
            6,
            "rejected reservation leaves used unchanged"
        );

        assert!(budget.try_reserve(4));
        assert_eq!(budget.used(), 10);
        assert_eq!(budget.remaining(), 0);

        budget.release(3);
        assert_eq!(budget.used(), 7);
        assert_eq!(budget.remaining(), 3);

        budget.release(100);
        assert_eq!(budget.used(), 0, "release saturates at 0");
    }

    #[test]
    fn common_dir_plan_prunes_internal_dirs_and_counts_nested_refs() {
        let temp = tempfile::TempDir::new().unwrap();
        let common = temp.path().join(".git");
        std::fs::create_dir_all(common.join("refs/heads/team/feature")).unwrap();
        std::fs::create_dir_all(common.join("refs/heads/logs/nested")).unwrap();
        std::fs::create_dir_all(common.join("refs/remotes/origin")).unwrap();
        std::fs::create_dir_all(common.join("objects/00")).unwrap();
        std::fs::create_dir_all(common.join("objects/ff")).unwrap();
        std::fs::create_dir_all(common.join("worktrees/wt-1/logs")).unwrap();
        std::fs::create_dir_all(common.join("logs/refs/heads")).unwrap();
        std::fs::create_dir_all(common.join("hooks")).unwrap();
        std::fs::create_dir_all(common.join("info")).unwrap();
        std::fs::create_dir_all(common.join("modules/sub")).unwrap();

        // Descriptors needed:
        // .git (1) + refs (1) + heads (1) + team (1) + feature (1)
        // + logs (under refs/heads, 1) + nested (1) + remotes (1) + origin (1) = 9,
        // and worktrees (1) + wt-1 (1) + its logs (1).
        let plan = plan_linux_common_dir_watches(&common, 20);
        assert!(!plan.budget_exceeded);
        assert_eq!(plan.descriptors_needed, 12);
        assert_eq!(plan.excluded_dirs, 6);
        assert!(
            plan.paths
                .iter()
                .any(|(p, m)| p == &common && *m == RecursiveMode::NonRecursive),
            "common_dir root must be watched NonRecursive: {:?}",
            plan.paths
        );
        assert!(
            plan.paths
                .iter()
                .any(|(p, m)| p == &common.join("refs") && *m == RecursiveMode::Recursive),
            "refs/ subtree must be watched Recursive: {:?}",
            plan.paths
        );
        let worktrees = |plan: &LinuxWatchPlan| {
            plan.paths
                .iter()
                .find(|(p, _)| p == &common.join("worktrees"))
                .map(|(_, mode)| *mode)
        };
        assert_eq!(worktrees(&plan), Some(RecursiveMode::Recursive));
        // Where they do not all fit, the refs come first.
        for (budget, mode, needed) in [(11, Some(RecursiveMode::NonRecursive), 10), (9, None, 9)] {
            let plan = plan_linux_common_dir_watches(&common, budget);
            assert!(!plan.budget_exceeded);
            assert_eq!((worktrees(&plan), plan.descriptors_needed), (mode, needed));
        }
        for excluded in ["objects", "logs", "hooks", "info", "modules"] {
            assert!(
                plan.paths.iter().all(|(p, _)| p != &common.join(excluded)),
                "pruned dir {excluded} must never be registered: {:?}",
                plan.paths
            );
        }

        // Tight budget (8 < 9) triggers budget_exceeded cleanly.
        let tight = plan_linux_common_dir_watches(&common, 8);
        assert!(tight.budget_exceeded);
        assert!(tight.paths.is_empty());
    }

    #[test]
    fn parse_linux_inotify_budget_scales_and_clamps_safely() {
        assert_eq!(
            parse_linux_inotify_budget(None),
            DEFAULT_LINUX_INOTIFY_BUDGET
        );
        assert_eq!(
            parse_linux_inotify_budget(Some("")),
            DEFAULT_LINUX_INOTIFY_BUDGET
        );
        assert_eq!(
            parse_linux_inotify_budget(Some("not-a-number")),
            DEFAULT_LINUX_INOTIFY_BUDGET
        );
        assert_eq!(parse_linux_inotify_budget(Some("0")), 0);
        assert_eq!(parse_linux_inotify_budget(Some("1")), 1);
        assert_eq!(parse_linux_inotify_budget(Some("1024\n")), 512);
        assert_eq!(parse_linux_inotify_budget(Some("8192")), 4096);
        assert_eq!(
            parse_linux_inotify_budget(Some("524288")),
            MAX_PROBED_LINUX_BUDGET
        );
    }

    #[test]
    fn try_reserve_with_reclaim_evicts_until_room_and_skips_impossible_requests() {
        let budget = LinuxInotifyBudget::new(10);
        assert!(budget.try_reserve(8));
        assert_eq!(budget.remaining(), 2);

        // Requesting more than total limit must not invoke reclaim_one at all.
        let mut called = 0usize;
        assert!(!budget.try_reserve_with_reclaim(11, || {
            called += 1;
            true
        }));
        assert_eq!(called, 0);
        assert_eq!(budget.used(), 8);

        // Requesting 6 descriptors when only 2 remain reclaims two 2-descriptor
        // victims (freeing 4 -> 6 remaining) and succeeds.
        let mut victims = vec![2usize, 2, 2];
        let reserved = budget.try_reserve_with_reclaim(6, || {
            if let Some(d) = victims.pop() {
                budget.release(d);
                true
            } else {
                false
            }
        });
        assert!(reserved);
        assert_eq!(budget.used(), 10);
        assert_eq!(
            victims.len(),
            1,
            "must stop reclaiming once enough room exists"
        );
    }
}
