//! Repository disk-usage scanner: what is taking up space, what is reclaimable,
//! and what is silently growing.
//!
//! The scan answers four questions in one pass:
//!
//! 1. **Git internals** — packfiles vs loose objects (authoritative numbers
//!    from `git count-objects -v`), reflogs, LFS, submodule `.git/modules`
//!    payloads, per-worktree admin directories, and the index.
//! 2. **Build & cache artifacts** — known directory names across ecosystems
//!    (`node_modules`, `target`, `__pycache__`, …), sized wherever they nest,
//!    each byte attributed to its nearest enclosing artifact scope.
//! 3. **Hygiene gaps** — an artifact directory *not* covered by ignore rules,
//!    or an ignored one that still has files committed to the index. Both are
//!    how "temporary" junk ends up in status noise or in history forever.
//! 4. **Large files** outside the git dir that dominate the working tree.
//!
//! Every walk is budgeted (deadline, file count, depth, entries per directory)
//! and never follows symlinks, so a hostile or enormous repository degrades
//! into an honest `truncated` report instead of a hang. Sub-scan failures
//! degrade into notes on the report; only an invalid repository fails the
//! command.

use crate::engine::git_cli::{git_text, resolve_git_common_dir, validate_repo};
use crate::engine::process::is_deferred_under_load;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "macos")]
pub(crate) mod clone_size;
pub mod commit_graph;
pub mod hygiene;
pub mod repo_tuning;
pub mod stale_worktrees;

/// Measures private (reclaimable) bytes of a linked worktree's Cargo `target`
/// directory without ever following a `target` symlink. On macOS APFS this
/// reads `ATTR_CMNEXT_PRIVATESIZE` via [`clone_size::private_tree_bytes_bounded`];
/// on non-macOS platforms it performs a bounded, symlink-safe walk of regular
/// file sizes under `worktree/target`. Returns `None` if `target` is absent,
/// is a symlink, or cannot be measured.
pub(crate) fn worktree_target_private_bytes(worktree: &Path) -> Option<u64> {
    let target = worktree.join(crate::engine::cow_clone::CARGO_TARGET_DIR);
    let meta = fs::symlink_metadata(&target).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        clone_size::private_tree_bytes_bounded(&target, MAX_FILES_PER_ARTIFACT)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut total = 0u64;
        let mut visited = 0usize;
        let mut stack = vec![target];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_symlink() {
                    continue;
                }
                if kind.is_dir() {
                    stack.push(entry.path());
                } else if kind.is_file() {
                    visited += 1;
                    if visited > MAX_FILES_PER_ARTIFACT {
                        return Some(total);
                    }
                    if let Ok(m) = entry.metadata() {
                        total = total.saturating_add(m.len());
                    }
                }
            }
        }
        Some(total)
    }
}
#[cfg(test)]
mod walk_adversarial;
#[cfg(test)]
mod walk_bench;

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

/// Soft deadline for one full scan. Hitting it stops expansion and flags
/// `scan.truncated` rather than presenting a partial total as complete.
const SCAN_DEADLINE: Duration = Duration::from_secs(20);
/// Maximum traversal depth below the scanned root.
const MAX_DEPTH: usize = 48;
/// Maximum regular files visited across the main worktree walk before truncating.
const MAX_FILES_WORKTREE: usize = 250_000;
/// Maximum regular files visited across the git directory walk before truncating.
const MAX_FILES_GIT: usize = 100_000;
/// Maximum regular files visited per linked worktree walk before truncating.
const MAX_FILES_PER_WORKTREE: usize = 100_000;
/// Maximum directory entries enumerated per directory in normal source trees
/// before truncating (defends against pathological flat directories).
const MAX_ENTRIES_PER_DIR: usize = 4_000;
/// Maximum directory entries enumerated per directory inside known build/cache
/// artifact trees and git directories. Large compilation trees (like Cargo deps)
/// easily exceed 4,000 files without being pathological.
///
/// Inside an artifact tree this is deliberately the tree's own file allowance:
/// one number says how much of one artifact tree the walk will enumerate, and
/// no directory inside it binds before that. A separate, smaller per-directory
/// cap bound first and did so at a value real workspaces straddle —
/// `rust/target/debug/deps` in DevCouncil holds 110,472 entries while
/// GitPulse's holds 80,529, so a cap of 100,000 fell between two ordinary
/// Cargo workspaces and condemned the larger one. The git-directory walk uses
/// directory keeps its own, unchanged cap below.
const MAX_ENTRIES_PER_ARTIFACT_DIR: usize = MAX_FILES_PER_ARTIFACT;
/// Maximum directory entries enumerated per directory inside the git
/// directory. Unchanged, and deliberately not widened along with the artifact
/// cap: measured, `GitPulse/.git` holds 575 files and `DevCouncil/.git` holds
/// 818, so nothing there wanted a larger bound and widening one costs only
/// worst-case time.
const MAX_ENTRIES_PER_GIT_DIR: usize = 100_000;

/// The caps that govern an artifact tree have to agree, or the loosest one is
/// decorative: a per-directory entry cap that binds before the tree's own file
/// allowance makes that allowance unreachable. This was a runtime `assert!` in
/// a test, which `clippy::assertions_on_constants` rightly objected to -- the
/// values are known at compile time, so the invariant belongs here, where no
/// test filter can skip it and a bad edit cannot build.
const _: () = assert!(
    MAX_ENTRIES_PER_ARTIFACT_DIR >= MAX_FILES_PER_ARTIFACT,
    "a flat directory inside an artifact tree must be bounded by the tree's own budget, not by a smaller cap underneath it"
);
const _: () = assert!(
    MAX_ENTRIES_PER_DIR < MAX_ENTRIES_PER_ARTIFACT_DIR,
    "source trees keep the tight per-directory cap"
);
/// How often the deadline is consulted while enumerating one directory. A
/// clock read per entry would cost more than the `stat` it guards; once every
/// few thousand keeps the worst-case overshoot inside one directory to the
/// same order as a single ordinary directory's walk.
const DEADLINE_CHECK_STRIDE: usize = 4_096;
/// Maximum regular files enumerated inside ONE artifact directory tree.
///
/// An artifact tree gets its own budget because the question asked of it is
/// different from the question asked of the repository. The repository-wide
/// walk answers "what is on disk here", and a cheap bounded sample is a fine
/// answer to that. An artifact tree is a candidate for wholesale removal, and
/// the only honest answer there is "enumerated to the end" or "not examined".
/// Spending the repository's 250,000-file budget on the interior of a Cargo
/// `target` directory left both answers worse: the repository was flagged
/// partial, and whether the big tree was reached at all depended on the order
/// siblings happened to be walked in.
///
/// Measured (2026-11-01, warm cache): `GitPulse/src-tauri/target` 146,891
/// files in 1.3 s, `DevCouncil/rust/target` 210,314 files in 2.2 s. This cap
/// is ~3x the larger of those, and the scan deadline still bounds the whole
/// walk, so a pathological tree costs time once and is then refused, never
/// walked without end.
///
/// Enforced where [`WalkBudget::exhausted`] is consulted: on entering a
/// directory, and every [`DEADLINE_CHECK_STRIDE`] entries inside one. So the
/// allowance can be overshot by up to one directory's worth of entries, or
/// 4,096 of them in a single flat directory, before the tree is marked
/// unexamined. That is the cost of not reading the clock once per `stat`; the
/// overshoot is bounded and the verdict is still fail-closed.
const MAX_FILES_PER_ARTIFACT: usize = 600_000;
/// How many times a directory name may repeat in its own ancestor chain before
/// the walk treats the nesting as runaway and prunes it.
///
/// Two is right for source trees, where `orch/backend/orch/backend/orch` is a
/// build that copied itself. It is wrong inside artifact trees, where repeating
/// the same name is how the ecosystems work:
/// `node_modules/@scope/pkg/node_modules/dep/node_modules` is ordinary npm, and
/// Cargo nests `build/<pkg>/out/build`. A single such chain in GitPulse's
/// `node_modules` truncated the whole repository scan 0.3 s in, after 12,874
/// files, with no budget anywhere near exhausted. Inside an artifact tree the
/// real bounds are [`MAX_FILES_PER_ARTIFACT`], [`MAX_DEPTH`], the directory
/// inode set that catches true cycles, and [`SCAN_DEADLINE`]; this limit only
/// has to be high enough that legitimate nesting clears it.
const MAX_NESTING_REPEAT_SOURCE: usize = 2;
const MAX_NESTING_REPEAT_ARTIFACT: usize = 8;
/// Files at or above this size are large-file candidates.
const LARGE_FILE_THRESHOLD: u64 = 10 * 1024 * 1024;
/// Report at most this many large files.
const MAX_LARGE_FILES: usize = 25;
/// Report at most this many artifact directories (largest first).
const MAX_ARTIFACT_DIRS: usize = 64;
/// Size at most this many linked worktrees.
const MAX_SIZED_WORKTREES: usize = 8;
/// Sample at most this many stale branch names in the summary.
const MAX_BRANCH_SAMPLES: usize = 20;

/// A build-output or cache directory found in the working tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactDir {
    /// Path relative to the repository root, forward slashes.
    pub path: String,
    pub bytes: u64,
    /// Build output vs cache classification.
    pub kind: ArtifactKind,
    /// True when NO ignore rule covers this directory: it shows up as noise
    /// in every status listing and can be committed by accident.
    pub unignored: bool,
    /// Number of index-tracked files inside this directory. Committed cache
    /// content survives even a correct .gitignore — the classic history bloat.
    /// Zero is a measurement only when [`Self::checks_unexamined`] is false.
    pub tracked_files: u64,
    /// The ignore probe or the tracked-file probe did not run. `unignored`
    /// and `tracked_files` are then unknown, not a finding that the directory
    /// is disposable.
    #[serde(default)]
    pub checks_unexamined: bool,
    /// THIS directory's own tree was enumerated to the end: every file under
    /// it was visited, so [`Self::bytes`] is exact and nothing inside it went
    /// unseen. False means a budget cut this tree short — the directory is
    /// then not a removal candidate, whatever the git probes said.
    ///
    /// Distinct from `scan.truncated`, which is a statement about the
    /// repository: that the totals are floors and the artifact list may be a
    /// sample. A repository can be truncated for reasons that say nothing
    /// about this tree (unsized linked worktrees, a 65th artifact directory, a
    /// flat source directory past the entry cap), and this field is what keeps
    /// those reasons from condemning a tree that was in fact read in full.
    ///
    /// `#[serde(default)]` is `false`: a payload written before this field
    /// existed claims no completeness, so an older record fails closed.
    #[serde(default)]
    pub scan_complete: bool,
    /// What deleting this directory frees now: clone-private bytes on a
    /// volume that holds clones, the logical size on one that cannot. Absent
    /// when the tree was not read in full, a file's private size was not
    /// read, or nothing reads how much reflinks share. The global cleaner's
    /// worktree scope charges its byte budget with this, not with `bytes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Build,
    Cache,
}

/// One oversized file in the working tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LargeFile {
    pub path: String,
    pub bytes: u64,
}

/// Disk usage of one linked worktree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeUsage {
    pub path: String,
    pub name: String,
    pub branch: Option<String>,
    /// Logical bytes: what the files say they hold. A floor when `truncated`.
    pub bytes: u64,
    pub truncated: bool,
    /// What deleting this worktree would free now: its clone-private bytes,
    /// hard-linked files excluded. A worktree whose `target/` was cloned from
    /// the main checkout's is logically tens of gigabytes and privately a
    /// fraction of that. Absent when any file's private size was not read or
    /// the platform cannot read it; then only `bytes` is known, as an upper
    /// bound. Counted over the same files as `bytes`, so a floor too when
    /// `truncated`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_bytes: Option<u64>,
    /// Regular files the walk counted, so a truncated size carries how far it
    /// got as well as the floor it reached.
    #[serde(default)]
    pub files_counted: u64,
}

/// Breakdown of the (common) git directory itself.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitStorage {
    /// Bytes held in packfiles (`size-pack` from count-objects, authoritative;
    /// KiB-rounded upward by git's own accounting).
    pub pack_bytes: u64,
    pub pack_file_count: u64,
    /// Bytes held by loose objects (`size`; KiB-rounded by git).
    pub loose_bytes: u64,
    pub loose_object_count: u64,
    pub refs_bytes: u64,
    /// Reflog data under `logs/`; grows without bound on active repos until
    /// expired — frequently the second-largest consumer after packs.
    pub reflog_bytes: u64,
    /// Git LFS object payloads, when present.
    pub lfs_bytes: u64,
    /// Embedded submodule repositories under `.git/modules`.
    pub modules_bytes: u64,
    /// Per-worktree admin state (HEADs, index copies) for linked worktrees.
    pub worktrees_admin_bytes: u64,
    pub index_bytes: u64,
    /// Everything else in the git dir not accounted above (hooks, info,
    /// COMMIT_EDITMSG, …).
    pub other_bytes: u64,
    /// Total bytes under the resolved common git directory from the walk.
    pub total_bytes: u64,
    /// True when loose objects are numerous enough that `git gc` would
    /// meaningfully compact the repository.
    pub gc_recommended: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BranchStorageSummary {
    pub local_count: usize,
    pub remote_tracking_count: usize,
    /// Local branches already merged into the default branch — deletable
    /// weight, deliberately identical to MANVI's conservative cleanup plan.
    pub merged_stale_count: usize,
    /// Unmerged local branches whose squash/rebase comparison did not run, so
    /// `merged_stale_count` may undercount (the plan's `unchecked_branches`).
    #[serde(default)]
    pub merged_unchecked_count: usize,
    /// Local branches whose upstream no longer exists on the remote.
    pub gone_upstream_count: usize,
    pub sample_merged_stale: Vec<String>,
    pub sample_gone_upstream: Vec<String>,
    pub error: Option<String>,
}

/// How confident the audit is that a reclaim item's bytes are real.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReclaimConfidence {
    /// The bytes were walked and counted. Deleting the item frees this much.
    Measured,
    /// The bytes are an upper bound on what the action could free — repacking
    /// loose objects reclaims *some* of their size, never all of it.
    Estimated,
}

/// Whether reclaiming is a decision GitPulse would make for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReclaimSafety {
    /// Regenerable output. Deleting it costs a rebuild and nothing else.
    Safe,
    /// Needs a human: the content may not be reproducible, or removing it
    /// changes what git tracks.
    NeedsReview,
}

/// What kind of waste an item is. The UI groups by this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReclaimCategory {
    BuildOutput,
    Cache,
    /// Loose objects a repack would compact.
    GitObjects,
    /// Reflog entries past their expiry.
    Reflog,
    /// `.git/worktrees/<name>` whose worktree no longer exists on disk.
    OrphanedWorktreeAdmin,
    /// Local branches already merged into the default branch.
    MergedBranches,
    /// Oversized files in the working tree.
    LargeFile,
}

/// One line of the reclaim audit: a thing taking space, what it would take to
/// get the space back, and how sure the audit is about both.
///
/// The report used to publish raw sizes and leave every judgement to the
/// reader: `artifacts` said a directory was 4 GB, `gc_recommended` was a bare
/// boolean, prunable worktree admin was not detected at all, and nothing
/// anywhere said how many bytes were actually recoverable. A number with no
/// action attached is not an audit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReclaimItem {
    pub category: ReclaimCategory,
    /// Repository-relative path, or a synthetic label for items that are not
    /// one path (`.git objects`, `merged branches`).
    pub label: String,
    pub bytes: u64,
    pub confidence: ReclaimConfidence,
    pub safety: ReclaimSafety,
    /// The command that reclaims it. Shown, never run: this audit reports, and
    /// destructive git operations stay behind the user's own hand.
    pub action: String,
    /// Why this item is here, in one sentence.
    pub detail: String,
    /// Set when something prevents a straightforward reclaim — a build
    /// directory with files committed to git, for instance.
    pub blocked_reason: Option<String>,
}

/// The audit's bottom line.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReclaimSummary {
    /// Sum of `Measured` + `Safe` items only.
    ///
    /// Deliberately narrow. Adding estimates in would produce a headline the
    /// repository cannot actually deliver, and adding `NeedsReview` items in
    /// would promise space that only exists if the user agrees to lose
    /// something. Both are reported separately rather than folded in.
    pub reclaimable_bytes: u64,
    /// Upper bound contributed by `Estimated` items.
    pub estimated_bytes: u64,
    /// Bytes behind items a human has to judge.
    pub needs_review_bytes: u64,
    pub item_count: usize,
    /// True when the walk that fed this audit was cut short, so the ledger is
    /// a sample and `reclaimable_bytes` is a floor.
    pub partial: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanStats {
    pub elapsed_ms: u128,
    pub files_visited: u64,
    /// Locations a permission refusal kept the walk out of. Counted apart so
    /// the UI can say why, but their bytes are in no total either, so any
    /// value above zero also sets `truncated`.
    pub permission_denied: u64,
    /// Locations any other IO error (EIO, ESTALE, ENAMETOOLONG, a walk root
    /// that does not exist, ...) kept the walk from reading, or a git probe
    /// that gave no answer. Their bytes are in no total, so any value above
    /// zero also sets `truncated`. An entry deleted mid-walk is not counted:
    /// nothing is missing from the total.
    #[serde(default)]
    pub unreadable: u64,
    /// Entries whose name is not valid UTF-8. They are walked by their real
    /// path and their bytes counted (only display labels are lossy), so this
    /// is informational: it does not make the totals a floor.
    #[serde(default)]
    pub non_utf8: u64,
    /// Items an audit cap kept from being examined (linked worktrees beyond
    /// the sizing cap, orphan-audit entries beyond its cap). Any value above
    /// zero also sets `truncated`.
    #[serde(default)]
    pub unaudited: u64,
    /// True when any budget (time/files/entries/depth) cut the scan short, or
    /// when any location was left out (`permission_denied`, `unreadable`,
    /// `unaudited`). Totals are floors then, not ceilings — never render them
    /// as complete.
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StorageTotals {
    /// Everything under the main working tree excluding the git directory.
    pub worktree_bytes: u64,
    /// The resolved COMMON git directory (shared by all linked worktrees).
    pub git_dir_bytes: u64,
    pub grand_bytes: u64,
    pub build_artifacts_bytes: u64,
    pub cache_artifacts_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageReport {
    pub repo_path: String,
    pub generated_at_epoch_secs: u64,
    pub is_bare: bool,
    pub totals: StorageTotals,
    pub git: GitStorage,
    /// Working-tree artifact directories with nonzero size, largest first.
    pub artifacts: Vec<ArtifactDir>,
    pub largest_files: Vec<LargeFile>,
    /// Linked worktrees with their on-disk size. The MAIN worktree's tree is
    /// already `totals.worktree_bytes`; only additional worktrees appear here.
    pub worktrees: Vec<WorktreeUsage>,
    /// Linked worktrees the repository has, sized or not. `worktrees` holds at
    /// most the sizing cap; when this is larger the rest were not measured, and
    /// the report says how many rather than implying the list is all of them.
    #[serde(default)]
    pub worktrees_listed: u32,
    pub branches: BranchStorageSummary,
    /// Ranked reclaim audit, largest recoverable first.
    #[serde(default)]
    pub reclaim: Vec<ReclaimItem>,
    #[serde(default)]
    pub reclaim_summary: ReclaimSummary,
    /// Read-only commit-graph census (zero git spawns). Old payloads without
    /// it deserialize to `Unknown`, never to a claim that the graph is fine.
    #[serde(default)]
    pub commit_graph: commit_graph::CommitGraphReport,
    /// What the repository tuning detector found and which tuning is worth
    /// offering. `None` when the git directory could not be resolved.
    #[serde(default)]
    pub tuning: Option<repo_tuning::TuningAdvice>,
    pub scan: ScanStats,
}

/// Mutable budget governing one walk phase.
struct WalkBudget {
    deadline: Instant,
    truncated: bool,
    permission_denied: u64,
    /// Non-permission, non-vanished IO errors: an uncounted location, so it
    /// also truncates.
    unreadable: u64,
    non_utf8: u64,
    /// Items a cap kept the audit from examining; also truncates.
    unaudited: u64,
    files_visited: u64,
    /// Files visited by artifact sub-budgets absorbed into this one. Reported
    /// in the stats so `files_visited` stays a true count of what was read,
    /// but deliberately NOT part of [`Self::exhausted`]: an artifact tree is
    /// budgeted on its own, so enumerating it must not consume the
    /// repository's allowance for everything else.
    artifact_files_visited: u64,
    max_files: usize,
    /// File allowance handed to each artifact sub-budget. A field rather than
    /// the constant read inline, so a test can shrink it and exercise the
    /// cap's fail-closed path without creating six hundred thousand files.
    /// Production always carries [`MAX_FILES_PER_ARTIFACT`].
    artifact_max_files: usize,
    /// Test-only fault injection: paths whose read fails with `EIO` instead of
    /// touching the filesystem (the walkers have no other fs seam).
    #[cfg(test)]
    fail_paths: Vec<PathBuf>,
}

impl WalkBudget {
    #[cfg(test)]
    fn new() -> Self {
        Self::with_limits(Instant::now() + SCAN_DEADLINE, MAX_FILES_WORKTREE)
    }

    fn with_limits(deadline: Instant, max_files: usize) -> Self {
        Self {
            deadline,
            truncated: false,
            permission_denied: 0,
            unreadable: 0,
            non_utf8: 0,
            unaudited: 0,
            files_visited: 0,
            artifact_files_visited: 0,
            max_files,
            artifact_max_files: MAX_FILES_PER_ARTIFACT,
            #[cfg(test)]
            fail_paths: Vec::new(),
        }
    }

    /// A budget for re-reading a location an enclosing walk already covered
    /// (the `.git` subdirectories, `.git/index`, the orphan audit). It shares
    /// the deadline and limits; its counters are NOT merged back, so a bad
    /// location is counted once, by the walk that owns it. Only the partial
    /// flag is carried over, with [`Self::absorb_partial`].
    fn child(&self) -> Self {
        #[cfg(test)]
        return Self {
            fail_paths: self.fail_paths.clone(),
            ..Self::with_limits(self.deadline, self.max_files)
        };
        #[cfg(not(test))]
        Self::with_limits(self.deadline, self.max_files)
    }

    fn absorb_partial(&mut self, child: &Self) {
        self.truncated |= child.truncated;
    }

    /// A budget for ONE artifact directory tree: the shared deadline, its own
    /// [`MAX_FILES_PER_ARTIFACT`] allowance. The tree it governs is a
    /// candidate for wholesale removal, so it has to be enumerated to the end
    /// or reported unexamined, and it must reach that verdict independently of
    /// how much of the repository's allowance earlier siblings spent.
    fn artifact_child(&self) -> Self {
        #[cfg(test)]
        return Self {
            fail_paths: self.fail_paths.clone(),
            artifact_max_files: self.artifact_max_files,
            ..Self::with_limits(self.deadline, self.artifact_max_files)
        };
        #[cfg(not(test))]
        Self {
            artifact_max_files: self.artifact_max_files,
            ..Self::with_limits(self.deadline, self.artifact_max_files)
        }
    }

    /// Takes over everything an artifact sub-budget counted. The error and
    /// skip counters merge so the stats still describe the whole walk, and
    /// `truncated` merges so the repository's totals stay honest floors when
    /// any tree inside was cut short. The files it visited land in
    /// `artifact_files_visited`, counted in the report but not against this
    /// budget's own cap — see [`Self::artifact_files_visited`].
    fn absorb_artifact(&mut self, child: &Self) {
        self.artifact_files_visited = self
            .artifact_files_visited
            .saturating_add(child.files_visited)
            .saturating_add(child.artifact_files_visited);
        self.permission_denied = self
            .permission_denied
            .saturating_add(child.permission_denied);
        self.unreadable = self.unreadable.saturating_add(child.unreadable);
        self.non_utf8 = self.non_utf8.saturating_add(child.non_utf8);
        self.unaudited = self.unaudited.saturating_add(child.unaudited);
        self.truncated |= child.truncated;
    }

    /// A location whose bytes could not be read and are in no total.
    fn note_unread(&mut self) {
        self.unreadable += 1;
        self.truncated = true;
    }

    /// Classifies one IO error. Every walker error arm calls this (or
    /// propagates): a permission refusal is counted on its own, anything else
    /// is an uncounted location and marks the scan partial.
    fn note_io_error(&mut self, e: &io::Error) {
        if e.kind() == io::ErrorKind::PermissionDenied {
            // Counted on its own for the UI's wording, and a floor all the same.
            self.permission_denied += 1;
            self.truncated = true;
        } else if e.kind() == io::ErrorKind::NotFound {
            // The entry was deleted between listing and reading: its bytes
            // are gone, not missing from the total.
        } else {
            self.note_unread();
        }
    }

    #[cfg(test)]
    fn injected(&self, path: &Path) -> Option<io::Error> {
        // EIO, which is neither a permission error nor a missing entry. On
        // Windows 5 is ERROR_ACCESS_DENIED, so the I/O device error stands in.
        #[cfg(unix)]
        const INJECTED_IO_ERROR: i32 = 5;
        #[cfg(windows)]
        const INJECTED_IO_ERROR: i32 = 1117;
        self.fail_paths
            .iter()
            .any(|p| p == path)
            .then(|| io::Error::from_raw_os_error(INJECTED_IO_ERROR))
    }

    /// `read_dir`, with the failure classified. `None` means skip the subtree.
    fn read_dir(&mut self, dir: &Path) -> Option<fs::ReadDir> {
        self.open_dir(dir, false)
    }

    /// `read_dir` of a walk ROOT. A root the caller expected to exist and that
    /// is gone (a stale mount, a pruned worktree) is unreadable, not an empty
    /// tree; `NotFound` further down is still a delete mid-walk.
    fn read_root(&mut self, dir: &Path) -> Option<fs::ReadDir> {
        self.open_dir(dir, true)
    }

    fn open_dir(&mut self, dir: &Path, root: bool) -> Option<fs::ReadDir> {
        #[cfg(test)]
        if let Some(e) = self.injected(dir) {
            self.note_io_error(&e);
            return None;
        }
        match fs::read_dir(dir) {
            Ok(read) => Some(read),
            Err(e) if root && e.kind() == io::ErrorKind::NotFound => {
                self.note_unread();
                None
            }
            Err(e) => {
                self.note_io_error(&e);
                None
            }
        }
    }

    /// `metadata` / `symlink_metadata` of an entry, with the failure classified.
    fn stat(&mut self, path: &Path, follow: bool) -> Option<fs::Metadata> {
        #[cfg(test)]
        if let Some(e) = self.injected(path) {
            self.note_io_error(&e);
            return None;
        }
        match if follow {
            fs::metadata(path)
        } else {
            fs::symlink_metadata(path)
        } {
            Ok(meta) => Some(meta),
            Err(e) => {
                self.note_io_error(&e);
                None
            }
        }
    }

    /// What the walk needs to know about one regular file, from one metadata
    /// call: on macOS a single `getattrlist` that also returns the file's
    /// clone-private size, so sizing for clones costs no syscall beyond the
    /// `stat` the walk always made. A failure is classified as [`Self::stat`]'s
    /// are; anything `getattrlist` does not describe as a regular file falls
    /// back to `stat`.
    fn file_facts(&mut self, path: &Path) -> Option<FileFacts> {
        #[cfg(test)]
        if let Some(e) = self.injected(path) {
            self.note_io_error(&e);
            return None;
        }
        #[cfg(target_os = "macos")]
        match clone_size::file_facts(path) {
            Ok(Some(facts)) => return Some(facts),
            Ok(None) => {}
            Err(e) => {
                self.note_io_error(&e);
                return None;
            }
        }
        self.stat(path, true)
            .map(|meta| FileFacts::from_metadata(&meta))
    }

    /// One `read_dir` item. A failed read means an unknown number of entries
    /// were lost, so it is counted as one unreadable location.
    fn entry(&mut self, item: io::Result<fs::DirEntry>) -> Option<fs::DirEntry> {
        match item {
            Ok(entry) => Some(entry),
            Err(e) => {
                self.note_io_error(&e);
                None
            }
        }
    }

    fn file_type(&mut self, entry: &fs::DirEntry) -> Option<fs::FileType> {
        match entry.file_type() {
            Ok(t) => Some(t),
            Err(e) => {
                self.note_io_error(&e);
                None
            }
        }
    }

    /// The entry's name for display and name matching. A name that is not
    /// valid UTF-8 is counted and rendered lossily; the walk itself uses
    /// `entry.path()` and the raw name, which keep the exact bytes. The valid
    /// case reuses the allocation `file_name()` already made.
    fn name(&mut self, entry: &fs::DirEntry) -> String {
        match entry.file_name().into_string() {
            Ok(name) => name,
            Err(raw) => self.label(&raw).text,
        }
    }

    /// A display label that still knows which name it came from: two labels
    /// compare equal only when the underlying names do.
    fn label(&mut self, raw: &std::ffi::OsStr) -> Label {
        let text = match raw.to_str() {
            Some(name) => name.to_string(),
            None => {
                self.non_utf8 += 1;
                raw.to_string_lossy().into_owned()
            }
        };
        Label {
            text,
            raw: raw.to_os_string(),
        }
    }

    fn exhausted(&self) -> bool {
        Instant::now() >= self.deadline || self.files_visited >= self.max_files as u64
    }

    fn mark_exhausted(&mut self) {
        self.truncated = true;
    }
}

/// A name as shown, plus the name as it is. Display and `==` against a string
/// use the text; `==` against another label uses the exact bytes, so distinct
/// non-UTF-8 names never collapse into one lossy rendering.
#[derive(Debug, Clone)]
struct Label {
    text: String,
    raw: std::ffi::OsString,
}

impl std::fmt::Display for Label {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl PartialEq for Label {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl PartialEq<&str> for Label {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

/// What every walk of one scan counted, summed for `ScanStats`.
#[derive(Default)]
struct WalkTally {
    files_visited: u64,
    permission_denied: u64,
    unreadable: u64,
    non_utf8: u64,
    unaudited: u64,
}

impl WalkTally {
    fn add(&mut self, budget: &WalkBudget) {
        self.files_visited = self
            .files_visited
            .saturating_add(budget.files_visited)
            .saturating_add(budget.artifact_files_visited);
        self.permission_denied = self
            .permission_denied
            .saturating_add(budget.permission_denied);
        self.unreadable = self.unreadable.saturating_add(budget.unreadable);
        self.non_utf8 = self.non_utf8.saturating_add(budget.non_utf8);
        self.unaudited = self.unaudited.saturating_add(budget.unaudited);
    }
}

fn artifact_kind(dir_name: &str) -> Option<ArtifactKind> {
    // Known output/cache directory names across ecosystems. Deliberately
    // name-based (not path-based) so monorepo nesting is caught anywhere.
    const BUILD: &[&str] = &[
        "node_modules",
        "target",
        "dist",
        "build",
        "buildout",
        "out",
        ".next",
        ".nuxt",
        ".output",
        ".svelte-kit",
        "cmake-build-debug",
        "cmake-build-release",
        "DerivedData",
        "_build",
    ];
    const CACHE: &[&str] = &[
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
        ".tox",
        ".venv",
        "venv",
        ".gradle",
        ".dart_tool",
        ".terraform",
        ".cxx",
        ".kotlin",
        "Pods",
        "obj",
        ".parcel-cache",
        ".turbo",
        ".eslintcache",
        ".pnpm-store",
        ".npm-cache",
        ".yarn-cache",
        "coverage",
        ".nyc_output",
        ".vite",
        ".webpack",
        ".sass-cache",
        ".cache",
        ".devcouncil",
        ".gitnexus",
        ".claude",
        ".cursor",
        ".agents",
        ".gemini",
        ".antigravity",
        // Go ecosystem compilation and module caches
        ".gocache",
        ".gopath",
        ".gomodcache",
        // Temporary, scratch, and test artifact directories
        ".tmp",
        "tmp",
        "temp",
        // Runtime and test log outputs
        "logs",
        "log",
        // Benchmarking suites
        ".bench-cache",
        ".bench",
        // Agent state directories
        ".opencode",
    ];
    if BUILD.contains(&dir_name) || dir_name.starts_with("target-") {
        Some(ArtifactKind::Build)
    } else if CACHE.contains(&dir_name) {
        Some(ArtifactKind::Cache)
    } else {
        None
    }
}

/// Returns true if a directory path is located inside a source tree (`src/`, `*/src/`).
fn is_inside_src(rel: &str) -> bool {
    rel.starts_with("src/") || rel.contains("/src/")
}

/// Generic directory names that are commonly used inside source trees (e.g.
/// `src/lib/coverage` in GitPulse, or `src/build/`), which must NOT be treated
/// as build/cache artifacts when found inside source roots.
fn is_generic_source_name(name: &str) -> bool {
    matches!(
        name,
        "coverage"
            | "vendor"
            | "build"
            | "out"
            | "dist"
            | "obj"
            | "_build"
            | "tmp"
            | "temp"
            | "log"
            | "logs"
    )
}

/// Known monolithic artifact containers that should NEVER open nested child
/// artifact scopes. Everything inside them belongs entirely to this container.
fn is_container_artifact(name: &str) -> bool {
    name.starts_with("target-")
        || matches!(
            name,
            "target"
                | "node_modules"
                | ".venv"
                | "venv"
                | "DerivedData"
                | "cmake-build-debug"
                | "cmake-build-release"
                | ".gradle"
                | ".dart_tool"
                | ".pnpm-store"
        )
}

/// Generic build subdirectories that should never open as a new child artifact
/// scope if already inside ANY active artifact scope.
fn is_generic_build_subdir(name: &str) -> bool {
    matches!(name, "build" | "out" | "dist" | "obj" | "_build")
}

/// Directories never descended into during any walk.
fn is_special_dir(name: &str) -> bool {
    // Nested git directories (submodule working copies, vendored repos) are
    // accounted through `.git/modules` or reported as ordinary subtrees; the
    // walker must never cross into them or follow them elsewhere.
    name == ".git"
}

/// Helper to collect the largest files across traversals using a bounded min-heap.
struct LargeFileCollector {
    heap: std::collections::BinaryHeap<std::cmp::Reverse<(u64, String)>>,
}

impl LargeFileCollector {
    fn new() -> Self {
        Self {
            heap: std::collections::BinaryHeap::with_capacity(MAX_LARGE_FILES + 1),
        }
    }

    fn consider(&mut self, bytes: u64, rel_path: &str) {
        if bytes >= LARGE_FILE_THRESHOLD {
            self.heap
                .push(std::cmp::Reverse((bytes, rel_path.to_string())));
            if self.heap.len() > MAX_LARGE_FILES {
                self.heap.pop();
            }
        }
    }

    fn finish(mut self) -> Vec<LargeFile> {
        let mut files: Vec<LargeFile> = Vec::with_capacity(self.heap.len());
        while let Some(std::cmp::Reverse((bytes, path))) = self.heap.pop() {
            files.push(LargeFile { path, bytes });
        }
        files.reverse(); // descending order: largest first
        files
    }
}

/// Sums the logical size of every regular file under `root`, iteratively.
///
/// Symlinks are never followed (their own link size counts, targets do not).
/// Returns the byte floor plus whether any budget cut the walk short.
fn size_tree(root: &Path, budget: &mut WalkBudget) -> (u64, bool) {
    size_tree_scoped(root, budget, false, None)
}

/// What deleting a whole tree would free now, tallied during the same walk
/// that sums its logical size. On a volume that holds clones, a tree cloned
/// from another (a worktree's `target/` copied with `clonefile`) is logically
/// whole and privately almost nothing; its logical size says nothing about
/// what removing it returns to the disk.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PrivateTally {
    /// Clone-private bytes of the singly linked files whose private size was
    /// read.
    pub(crate) bytes: u64,
    /// Regular files whose private size could not be read.
    pub(crate) unread: u64,
    /// Logical bytes in files with another hard link: deleting this name
    /// frees none of them while the other stands, so they are not in `bytes`.
    pub(crate) hard_linked: u64,
}

impl PrivateTally {
    /// The bytes deleting the tree frees now, or `None` when some file's
    /// private size was not read, or this platform cannot read it at all.
    pub(crate) fn freed(&self) -> Option<u64> {
        (cfg!(target_os = "macos") && self.unread == 0).then_some(self.bytes)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn add_file(&mut self, facts: &FileFacts) {
        #[cfg(unix)]
        if facts.nlink > 1 {
            self.hard_linked = self.hard_linked.saturating_add(facts.len);
            return;
        }
        #[cfg(target_os = "macos")]
        match facts.private {
            Some(private) => self.bytes = self.bytes.saturating_add(private),
            None => self.unread = self.unread.saturating_add(1),
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = facts;
            self.unread = self.unread.saturating_add(1);
        }
    }
}

fn size_tree_scoped(
    root: &Path,
    budget: &mut WalkBudget,
    is_git: bool,
    mut private: Option<&mut PrivateTally>,
) -> (u64, bool) {
    let mut total = 0u64;
    // (dir, depth, in_artifact)
    let mut stack: Vec<(PathBuf, usize, bool)> = vec![(root.to_path_buf(), 0, is_git)];
    let mut local_truncated = false;
    #[cfg(unix)]
    let mut seen_inodes = std::collections::HashSet::<(u64, u64)>::new();
    #[cfg(unix)]
    let mut seen_dir_inodes = std::collections::HashSet::<(u64, u64)>::new();
    #[cfg(unix)]
    if let Ok(meta) = fs::metadata(root) {
        seen_dir_inodes.insert((meta.dev(), meta.ino()));
    }

    while let Some((dir, depth, in_artifact)) = stack.pop() {
        if budget.exhausted() || local_truncated {
            budget.mark_exhausted();
            return (total, true);
        }
        let opened = if depth == 0 {
            budget.read_root(&dir)
        } else {
            budget.read_dir(&dir)
        };
        let Some(read) = opened else {
            continue;
        };

        let max_entries = if is_git {
            MAX_ENTRIES_PER_GIT_DIR
        } else if in_artifact {
            MAX_ENTRIES_PER_ARTIFACT_DIR
        } else {
            MAX_ENTRIES_PER_DIR
        };

        let mut entries_seen = 0usize;
        for item in read {
            entries_seen += 1;
            if entries_seen > max_entries {
                local_truncated = true;
                break;
            }
            if entries_seen.is_multiple_of(DEADLINE_CHECK_STRIDE) && budget.exhausted() {
                local_truncated = true;
                break;
            }
            let Some(entry) = budget.entry(item) else {
                continue;
            };
            let Some(file_type) = budget.file_type(&entry) else {
                continue;
            };
            let name = budget.name(&entry);
            if file_type.is_symlink() {
                // Count the link's own size, never its target's.
                if let Some(meta) = budget.stat(&entry.path(), false) {
                    total += meta.len();
                }
                continue;
            }
            if file_type.is_dir() {
                if is_special_dir(&name) {
                    continue;
                }
                if depth >= MAX_DEPTH {
                    local_truncated = true;
                    break;
                }
                #[cfg(unix)]
                if let Ok(meta) = fs::metadata(entry.path()) {
                    if !seen_dir_inodes.insert((meta.dev(), meta.ino())) {
                        continue;
                    }
                }
                let child_in_artifact = in_artifact || artifact_kind(&name).is_some();
                stack.push((entry.path(), depth + 1, child_in_artifact));
            } else if file_type.is_file() {
                budget.files_visited += 1;
                // With a private tally, one `getattrlist` per file (macOS)
                // reads the length and the clone-private size together, so
                // asking costs no syscall beyond the `stat` made without it.
                if let Some(tally) = private.as_deref_mut() {
                    if let Some(facts) = budget.file_facts(&entry.path()) {
                        #[cfg(unix)]
                        let is_dup = facts.nlink > 1 && !seen_inodes.insert((facts.dev, facts.ino));
                        #[cfg(not(unix))]
                        let is_dup = false;
                        if !is_dup {
                            total += facts.len;
                            tally.add_file(&facts);
                        }
                    }
                } else if let Some(meta) = budget.stat(&entry.path(), true) {
                    let logical_len = meta.len();
                    #[cfg(unix)]
                    let is_dup = if meta.nlink() > 1 {
                        !seen_inodes.insert((meta.dev(), meta.ino()))
                    } else {
                        false
                    };
                    #[cfg(not(unix))]
                    let is_dup = false;

                    if !is_dup {
                        total += logical_len;
                    }
                }
            }
        }
    }
    if local_truncated {
        budget.mark_exhausted();
    }
    (total, local_truncated)
}

/// Collects regular files at or above [`LARGE_FILE_THRESHOLD`] under `root`,
/// keeping the [`MAX_LARGE_FILES`] biggest, sorted descending by size.
#[cfg(test)]
fn collect_large_files(
    root: &Path,
    budget: &mut WalkBudget,
    skip_top_level: &[&str],
) -> Vec<LargeFile> {
    let mut collector = LargeFileCollector::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut truncated = false;

    'outer: while let Some((dir, depth)) = stack.pop() {
        if budget.exhausted() {
            budget.mark_exhausted();
            break;
        }
        let Some(read) = budget.read_dir(&dir) else {
            continue;
        };
        let mut entries_seen = 0usize;
        for item in read {
            entries_seen += 1;
            if entries_seen > MAX_ENTRIES_PER_DIR {
                truncated = true;
                break;
            }
            let Some(entry) = budget.entry(item) else {
                continue;
            };
            let Some(file_type) = budget.file_type(&entry) else {
                continue;
            };
            let name = budget.name(&entry);
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if is_special_dir(&name) {
                    continue;
                }
                if depth >= MAX_DEPTH {
                    truncated = true;
                    break;
                }
                if depth == 0 && skip_top_level.contains(&name.as_str()) {
                    continue;
                }
                stack.push((entry.path(), depth + 1));
            } else if file_type.is_file() {
                budget.files_visited += 1;
                let len = budget.stat(&entry.path(), true).map_or(0, |m| m.len());
                if len >= LARGE_FILE_THRESHOLD {
                    let rel = entry
                        .path()
                        .strip_prefix(root)
                        .unwrap_or(entry.path().as_path())
                        .to_string_lossy()
                        .replace('\\', "/");
                    collector.consider(len, &rel);
                }
            }
            if budget.exhausted() {
                budget.mark_exhausted();
                break 'outer;
            }
        }
    }
    if truncated {
        budget.mark_exhausted();
    }
    collector.finish()
}

/// Parses `git count-objects -v` into authoritative object-store numbers:
/// (loose_count, loose_kib, pack_file_count, pack_kib). Values carry git's
/// own unit suffix ("24 KiB"), so only the leading integer is taken.
/// Malformed lines degrade to zero, matching reader conventions elsewhere.
///
/// `None` unless every one of the four figures was present and numeric, so a
/// reader never takes a missing figure for a measured zero.
pub(crate) fn parse_count_objects(stdout: &str) -> Option<(u64, u64, u64, u64)> {
    let mut out = [None::<u64>; 4];
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let digits: String = value
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let slot = match key.trim() {
            "count" => 0,
            "size" => 1,
            "packs" => 2,
            "size-pack" => 3,
            _ => continue,
        };
        out[slot] = digits.parse::<u64>().ok();
    }
    Some((out[0]?, out[1]?, out[2]?, out[3]?))
}

/// The tuning detector's report and offers for `repo`, with the object counts
/// git itself gives (`counted`: the `parse_count_objects` figures). The scan
/// passes the counts it already has, through the cached config;
/// [`tuning_advice_fresh`] asks git for everything. Either way the offers read
/// the same numbers, so what the panel showed is what the apply's own check sees.
pub(crate) fn tuning_advice(
    repo: &Path,
    private: &Path,
    common: &Path,
    counted: Option<(u64, u64, u64, u64)>,
) -> repo_tuning::TuningAdvice {
    advise_with(counted, |counts| {
        repo_tuning::inspect(repo, private, common, counts)
    })
}

/// [`tuning_advice`] for the apply: one `git count-objects -v` for the counts
/// and the config read fresh, never from the cache.
pub(crate) fn tuning_advice_fresh(
    repo: &Path,
    private: &Path,
    common: &Path,
) -> repo_tuning::TuningAdvice {
    let counted = git_text(repo, &["count-objects", "-v"])
        .ok()
        .and_then(|text| parse_count_objects(&text));
    advise_with(counted, |counts| {
        repo_tuning::inspect_fresh(repo, private, common, counts)
    })
}

fn advise_with(
    counted: Option<(u64, u64, u64, u64)>,
    inspect: impl FnOnce(Option<repo_tuning::ObjectCounts>) -> repo_tuning::RepoTuningReport,
) -> repo_tuning::TuningAdvice {
    let counts = counted.map(|(loose_objects, _, packs, _)| repo_tuning::ObjectCounts {
        loose_objects,
        packs,
    });
    repo_tuning::advise(inspect(counts), repo_tuning::GitEnv::current())
}

/// Sizes the named subdirectory of the git dir, tolerating absence.
fn git_subdir_bytes(git_dir: &Path, name: &str, budget: &mut WalkBudget) -> u64 {
    let path = git_dir.join(name);
    match fs::symlink_metadata(&path) {
        // The `.git` walk already visited this tree and counted whatever it
        // could not read; this pass only measures it again for the breakdown.
        Ok(meta) if meta.is_dir() => {
            let mut again = budget.child();
            let (bytes, _) = size_tree(&path, &mut again);
            budget.absorb_partial(&again);
            bytes
        }
        Ok(_) => 0,
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => {
            budget.note_io_error(&e);
            0
        }
    }
}

/// What one git probe established.
///
/// `Answered` is a measurement, including the empty one: `check-ignore` exit 1
/// means none of the paths are ignored. `Unexamined` means git did not answer.
/// Those must not share a representation — an empty set is also what exit 1
/// produces, and callers turn that into "nothing is ignored" or "nothing is
/// tracked", which is how a deferred probe becomes a license to delete.
enum GitProbe<T> {
    Answered(T),
    Unexamined,
}

/// `check-ignore` exit 1, and not exit 10, 11, or 128.
///
/// The producer writes `failed with status 1` with the code at a token
/// boundary. A substring search matches `failed with status 128`, which is
/// how a broken repository was classified as "nothing is ignored".
fn is_check_ignore_exit_one(reason: &str) -> bool {
    const MARK: &str = "failed with status 1";
    reason
        .match_indices(MARK)
        .any(|(at, _)| match reason.as_bytes().get(at + MARK.len()) {
            None => true,
            Some(byte) => !byte.is_ascii_digit(),
        })
}

/// Classify one `check-ignore` result.
///
/// A message that carries the spawn gate's deferral marker is unexamined even
/// when it also mentions exit status 1: the gate's sentence is the cause, and
/// a status code that was never returned must not win.
fn census_from_check_ignore(
    result: Result<Vec<u8>, CommandError>,
) -> GitProbe<std::collections::HashSet<Vec<u8>>> {
    match result {
        Ok(out) => GitProbe::Answered(parse_check_ignore_z(&out)),
        Err(reason) if is_deferred_under_load(reason.message()) => GitProbe::Unexamined,
        Err(reason) if is_check_ignore_exit_one(reason.message()) => {
            GitProbe::Answered(std::collections::HashSet::new())
        }
        Err(_) => GitProbe::Unexamined,
    }
}

/// Which of `candidates` are covered by ignore rules, in ONE batched call.
///
/// Candidates are directories, so each is fed with a trailing `/`: patterns
/// like `coverage/` only match directory paths, and check-ignore compares
/// the pathname as given. Echoed names are normalized back to bare paths so
/// callers can look candidates up directly.
///
/// Exit code 1 means "nothing is ignored" — a valid answer, not an error.
/// Any other failure, including a spawn the gate deferred, is
/// [`GitProbe::Unexamined`]: the directory is not reported as unignored.
fn batch_check_ignore(
    repo: &Path,
    candidates: &[std::ffi::OsString],
) -> GitProbe<std::collections::HashSet<Vec<u8>>> {
    if candidates.is_empty() {
        return GitProbe::Answered(std::collections::HashSet::new());
    }

    // Paths go over stdin (they are pathnames, not pathspecs): no globbing,
    // no argv-length limit, and `-z` framing survives any byte except NUL.
    let mut stdin_bytes = Vec::with_capacity(candidates.iter().map(|c| c.len() + 2).sum());
    for candidate in candidates {
        stdin_bytes.extend_from_slice(candidate.as_encoded_bytes());
        stdin_bytes.push(b'/');
        stdin_bytes.push(0);
    }

    census_from_check_ignore(crate::engine::git_cli::git_with_stdin(
        repo,
        // `--no-index`: report what the RULES say, independent of index
        // state. Without it, any directory containing tracked files is
        // silently reported as non-ignored — hiding exactly the
        // "ignored dir with committed content" gap this scan exists to find.
        &[
            "-c",
            "core.fsmonitor=false",
            "check-ignore",
            "--stdin",
            "-z",
            "--verbose",
            "--no-index",
        ],
        &stdin_bytes,
    ))
}

/// Parses `check-ignore -z --verbose` output: records of
/// `<source>\0<linenum>\0<pattern>\0<pathname>\0`. Only records carrying a
/// real source and pattern mean "ignored"; anything malformed is skipped.
/// Trailing slashes are stripped from echoed names (candidates are fed with
/// one to activate directory-only patterns).
fn parse_check_ignore_z(stdout: &[u8]) -> std::collections::HashSet<Vec<u8>> {
    let blank = |field: &[u8]| field.iter().all(u8::is_ascii_whitespace);
    let mut ignored = std::collections::HashSet::new();
    let fields: Vec<&[u8]> = stdout.split(|b| *b == 0).collect();
    let mut i = 0;
    while i + 3 < fields.len() {
        let (source, pattern) = (fields[i], fields[i + 2]);
        let mut pathname = fields[i + 3];
        while let Some((b'/', rest)) = pathname.split_last() {
            pathname = rest;
        }
        if !blank(source) && !blank(pattern) && !pathname.is_empty() {
            ignored.insert(pathname.to_vec());
        }
        i += 4;
    }
    ignored
}

/// Counts index-tracked files under each candidate prefix in ONE batched
/// `git ls-files` call. Candidate prefixes get `:(literal)` pathspec magic so
/// glob characters inside user-named intermediate directories cannot widen
/// what is counted.
fn batch_tracked_counts(
    repo: &Path,
    candidates: &[std::ffi::OsString],
) -> GitProbe<HashMap<Vec<u8>, u64>> {
    let mut counts: HashMap<Vec<u8>, u64> = HashMap::new();
    if candidates.is_empty() {
        return GitProbe::Answered(counts);
    }
    let mut argv: Vec<&str> = vec!["-c", "core.fsmonitor=false", "ls-files", "-z"];
    // A pathspec travels in argv, which here is text. When every candidate is
    // text, ask git only about them; when one is not, list the whole index and
    // match the exact bytes ourselves, so a tracked file under a non-UTF-8
    // directory is counted instead of being skipped.
    let literal: Option<Vec<String>> = candidates
        .iter()
        .map(|c| c.to_str().map(|c| format!(":(literal){c}")))
        .collect();
    if let Some(literal) = &literal {
        argv.push("--");
        argv.extend(literal.iter().map(String::as_str));
    }
    let Ok(bytes) = crate::engine::git_cli::git_with_stdin(repo, &argv, &[]) else {
        return GitProbe::Unexamined;
    };
    for raw in bytes.split(|b| *b == 0).filter(|raw| !raw.is_empty()) {
        for candidate in candidates {
            let prefix = candidate.as_encoded_bytes();
            if raw.starts_with(prefix) && matches!(raw.get(prefix.len()), None | Some(b'/')) {
                *counts.entry(prefix.to_vec()).or_insert(0) += 1;
                break;
            }
        }
    }
    GitProbe::Answered(counts)
}

/// What the walk learns about one regular file from one metadata call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileFacts {
    /// `st_size`.
    len: u64,
    /// `st_nlink`. A file with more than one link frees nothing when one name
    /// is removed, whatever its private size says.
    #[cfg(unix)]
    nlink: u64,
    /// With `ino`, the file's identity, for hard-link deduplication.
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    /// Clone-private bytes: what deleting the file frees now; `None` when the
    /// volume did not report them.
    #[cfg(target_os = "macos")]
    private: Option<u64>,
}

impl FileFacts {
    fn from_metadata(meta: &fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            #[cfg(unix)]
            nlink: meta.nlink(),
            // `getattrlist` returns the 32-bit `dev_t`, so identity is kept in
            // that width on macOS: the same file must key identically however
            // it was read.
            #[cfg(target_os = "macos")]
            dev: u64::from(meta.dev() as u32),
            #[cfg(all(unix, not(target_os = "macos")))]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(target_os = "macos")]
            private: None,
        }
    }
}

/// One multiply linked file as a scope has met it.
#[cfg(target_os = "macos")]
struct LinkTally {
    len: u64,
    nlink: u64,
    /// Names of it the walk has seen inside the scope.
    seen: u64,
    private: Option<u64>,
}

/// One artifact scope the walk opened.
struct FoundArtifact {
    /// The real repo-relative path (`/`-joined, exact bytes): it is what git
    /// is asked about, never a lossy label.
    rel: std::ffi::OsString,
    kind: ArtifactKind,
    abs: PathBuf,
    /// Bytes attributed to THIS scope only, not to nested ones.
    bytes: u64,
    /// Of those, the bytes no clone or snapshot shares: what deleting the scope
    /// frees now. Only files whose private size was read are in it.
    #[cfg(target_os = "macos")]
    private_bytes: u64,
    /// Files in this scope whose private size could not be read.
    #[cfg(target_os = "macos")]
    private_unread: u64,
    /// Every multiply linked file met in this scope, by identity, with how many
    /// of its names the walk saw here. Resolved in [`Self::sizing`]: a file all
    /// of whose links are inside is freed with the scope, any other is not.
    #[cfg(target_os = "macos")]
    links: HashMap<(u64, u64), LinkTally>,
    /// This tree was enumerated to the end. Starts false and is only set once
    /// the subtree has been walked and its budget came back unexhausted, so a
    /// scope the walk never finished keeps the honest answer.
    complete: bool,
}

/// Attributes every walked byte to its nearest enclosing artifact scope, so
/// nested artifacts report both levels honestly and category totals count
/// each byte exactly once. Monolithic containers (like `target`) roll up all
/// nested compilation output (e.g. `debug/build/.../out`) without fragmentation.
struct ArtifactCollector {
    found: Vec<FoundArtifact>,
    /// Indices into `found` for scopes currently being walked.
    open: Vec<usize>,
    build_total: u64,
    cache_total: u64,
}

impl ArtifactCollector {
    fn new() -> Self {
        Self {
            found: Vec::new(),
            open: Vec::new(),
            build_total: 0,
            cache_total: 0,
        }
    }

    fn on_dir_enter(&mut self, abs: &Path, rel: &str, name: &str) {
        // Protect source trees: generic names like `coverage` inside `src/` are source code.
        if is_inside_src(rel) && is_generic_source_name(name) {
            return;
        }

        let Some(kind) = artifact_kind(name) else {
            return;
        };

        // If already inside an artifact scope, do not open nested child scopes if:
        // 1. The enclosing scope is a monolithic container (e.g. `target`, `node_modules`, `.venv`).
        // 2. The child directory is a generic build output directory (e.g. `build`, `out`, `dist`).
        if let Some(&top) = self.open.last() {
            let enclosing_name = self.found[top]
                .abs
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if is_container_artifact(&enclosing_name) || is_generic_build_subdir(name) {
                return;
            }
        }

        // `rel` is a display string (lossy for a non-UTF-8 ancestor); the real
        // repo-relative path is the same number of trailing components of
        // `abs`.
        let depth = Path::new(rel).components().count();
        let parts: Vec<_> = abs.components().collect();
        let mut real = std::ffi::OsString::new();
        for (i, part) in parts[parts.len().saturating_sub(depth)..]
            .iter()
            .enumerate()
        {
            if i > 0 {
                real.push("/");
            }
            real.push(part.as_os_str());
        }
        self.found.push(FoundArtifact {
            rel: real,
            kind,
            abs: abs.to_path_buf(),
            bytes: 0,
            #[cfg(target_os = "macos")]
            private_bytes: 0,
            #[cfg(target_os = "macos")]
            private_unread: 0,
            #[cfg(target_os = "macos")]
            links: HashMap::new(),
            complete: false,
        });
        self.open.push(self.found.len() - 1);
    }

    /// Records what deleting a singly linked file of `bytes` logical length
    /// would free (`private`, as the walk's one metadata call read it), in the
    /// scope [`Self::on_file`] attributed its length to. A file whose private
    /// size was not reported is counted, never assumed private or shared.
    #[cfg(target_os = "macos")]
    fn on_private(&mut self, bytes: u64, private: Option<u64>) {
        if bytes == 0 {
            return;
        }
        let Some(&top) = self.open.last() else {
            return;
        };
        match private {
            Some(private) => self.found[top].private_bytes += private,
            None => self.found[top].private_unread += 1,
        }
    }

    /// Records one name of a multiply linked file in the innermost open scope.
    /// Its private size is its whole length, yet deleting one name frees none
    /// of it while another stands: whether the scope frees it depends on
    /// whether every link was seen inside, which [`FoundArtifact::sizing`]
    /// settles once, per file, not per name.
    #[cfg(target_os = "macos")]
    fn on_hard_linked(&mut self, facts: &FileFacts) {
        if facts.len == 0 {
            return;
        }
        let Some(&top) = self.open.last() else {
            return;
        };
        self.found[top]
            .links
            .entry((facts.dev, facts.ino))
            .or_insert(LinkTally {
                len: facts.len,
                nlink: facts.nlink,
                seen: 0,
                private: facts.private,
            })
            .seen += 1;
    }

    fn on_file(&mut self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        if let Some(&top) = self.open.last() {
            self.found[top].bytes += bytes;
            match self.found[top].kind {
                ArtifactKind::Build => self.build_total += bytes,
                ArtifactKind::Cache => self.cache_total += bytes,
            }
        }
    }
}

/// Traversal context passed down during the single-pass worktree walk.
struct WorktreeWalkContext<'a> {
    root: &'a Path,
    collector: &'a mut ArtifactCollector,
    entered_depths: &'a mut Vec<(usize, usize)>,
    #[cfg(unix)]
    seen_inodes: &'a mut std::collections::HashSet<(u64, u64)>,
    large_collector: &'a mut LargeFileCollector,
    linked_worktrees: &'a std::collections::HashSet<PathBuf>,
    ancestor_names: &'a mut Vec<std::ffi::OsString>,
    #[cfg(unix)]
    seen_dir_inodes: &'a mut std::collections::HashSet<(u64, u64)>,
}

/// Depth-first worktree walk attributing sizes to artifact scopes and collecting
/// large files in a single pass. Returns total bytes under `root` excluding the
/// `.git` entry and any linked worktrees (measured separately).
fn walk_worktree(
    ctx: &mut WorktreeWalkContext<'_>,
    dir: &Path,
    depth: usize,
    budget: &mut WalkBudget,
) -> u64 {
    if budget.exhausted() {
        budget.mark_exhausted();
        return 0;
    }
    // An unreadable subtree is skipped and counted — never fatal, and never
    // silently treated as "empty" in the stats.
    let opened = if depth == 0 {
        budget.read_root(dir)
    } else {
        budget.read_dir(dir)
    };
    let Some(read) = opened else {
        return 0;
    };
    let mut total = 0u64;
    let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
    let mut entries_seen = 0usize;

    let in_artifact = !ctx.collector.open.is_empty();
    let max_entries = if in_artifact {
        MAX_ENTRIES_PER_ARTIFACT_DIR
    } else {
        MAX_ENTRIES_PER_DIR
    };

    let rel_dir = dir
        .strip_prefix(ctx.root)
        .unwrap_or(Path::new(""))
        .to_string_lossy()
        .replace('\\', "/");

    for item in read {
        entries_seen += 1;
        if entries_seen > max_entries {
            budget.mark_exhausted();
            break;
        }
        // The deadline is otherwise only consulted between directories, which
        // was close enough while no single directory could exceed 100,000
        // entries. An artifact tree's per-directory cap is now its whole file
        // allowance, so one flat directory has to be able to end the walk too.
        if entries_seen.is_multiple_of(DEADLINE_CHECK_STRIDE) && budget.exhausted() {
            budget.mark_exhausted();
            break;
        }
        let Some(entry) = budget.entry(item) else {
            continue;
        };
        let Some(file_type) = budget.file_type(&entry) else {
            continue;
        };
        let name = budget.name(&entry);
        let child_rel = if rel_dir.is_empty() {
            name.clone()
        } else {
            format!("{rel_dir}/{name}")
        };

        if file_type.is_symlink() {
            let bytes = budget.stat(&entry.path(), false).map_or(0, |m| m.len());
            ctx.collector.on_file(bytes);
            total += bytes;
        } else if file_type.is_dir() {
            if is_special_dir(&name) && depth == 0 {
                // Only the checkout's own .git entry is excluded here; deeper
                // `.git` lookalikes are ordinary (vendored) trees.
                continue;
            }
            if depth >= MAX_DEPTH {
                budget.mark_exhausted();
                break;
            }
            subdirs.push((entry.path(), child_rel));
        } else if file_type.is_file() {
            budget.files_visited += 1;
            if let Some(facts) = budget.file_facts(&entry.path()) {
                let logical_len = facts.len;
                #[cfg(unix)]
                let is_dup = if facts.nlink > 1 {
                    !ctx.seen_inodes.insert((facts.dev, facts.ino))
                } else {
                    false
                };
                #[cfg(not(unix))]
                let is_dup = false;
                // Every name of a multiply linked file inside the scope, the
                // repeat names too: deleting this tree may free none of it.
                #[cfg(target_os = "macos")]
                if facts.nlink > 1 {
                    ctx.collector.on_hard_linked(&facts);
                }

                if !is_dup {
                    ctx.collector.on_file(logical_len);
                    #[cfg(target_os = "macos")]
                    if facts.nlink == 1 {
                        ctx.collector.on_private(logical_len, facts.private);
                    }
                    total += logical_len;
                    ctx.large_collector.consider(logical_len, &child_rel);
                }
            }
        }
    }

    // Enter subdirectories after files so scope bookkeeping stays ordered.
    for (child_path, child_rel) in subdirs {
        // Linked worktrees (e.g. .claude/worktrees/*, .cursor/worktrees/*, or worktrees/*)
        // or submodules with their own git pointers: skip descending. They are sized
        // individually in collect_worktree_usage, never as part of the main worktree.
        let mut is_linked_worktree = ctx.linked_worktrees.contains(&child_path);
        if !is_linked_worktree {
            match fs::canonicalize(&child_path) {
                Ok(canonical) => is_linked_worktree = ctx.linked_worktrees.contains(&canonical),
                Err(e) => budget.note_io_error(&e),
            }
        }
        if !is_linked_worktree {
            match fs::metadata(child_path.join(".git")) {
                Ok(_) => is_linked_worktree = true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    // Cannot tell whether this is a worktree of its own, so it
                    // is neither descended into (it could be counted twice)
                    // nor passed over silently: counted, which marks the
                    // totals a floor.
                    budget.note_io_error(&e);
                    continue;
                }
            }
        }
        if is_linked_worktree {
            // Outside an artifact scope this is the design: linked worktrees
            // and submodules are measured on their own in
            // `collect_worktree_usage`, so skipping one here loses nothing.
            //
            // Inside an artifact scope it is not. The enclosing tree is a
            // candidate for wholesale removal, and this says the tree contains
            // a repository of its own: its bytes are then a floor, and
            // removing it would take a working tree with it. Mark the
            // enclosing artifact tree unexamined — the budget here IS that
            // tree's own sub-budget, so this condemns the tree and nothing
            // else.
            if in_artifact {
                budget.mark_exhausted();
            }
            continue;
        }

        #[cfg(unix)]
        if let Ok(meta) = fs::metadata(&child_path) {
            if !ctx.seen_dir_inodes.insert((meta.dev(), meta.ino())) {
                // Reached twice (a bind mount, or the same directory under two
                // names): counted once, by whichever path got there first. If
                // that path was outside this artifact tree, the tree's bytes
                // are a floor, and this walk cannot tell which case it is.
                if in_artifact {
                    budget.mark_exhausted();
                }
                continue;
            }
        }

        let child_depth = depth + 1;
        let child_name = child_rel.rsplit('/').next().unwrap_or_default().to_string();
        // Identity is the real name, not its lossy rendering.
        let child_key = child_path.file_name().unwrap_or_default().to_os_string();

        // Rogue nesting / recursive loop heuristic: if a directory component name
        // appears too often in its active parent chain (e.g. backend/go_orchestrator/backend/go_orchestrator/backend),
        // prune the runaway recursion and mark budget exhausted. The limit is
        // tight in source trees and loose inside artifact trees, where
        // repeating a name is normal — see MAX_NESTING_REPEAT_ARTIFACT.
        let repetition_count = ctx
            .ancestor_names
            .iter()
            .filter(|&a| a == &child_key)
            .count();
        let repetition_limit = if in_artifact {
            MAX_NESTING_REPEAT_ARTIFACT
        } else {
            MAX_NESTING_REPEAT_SOURCE
        };
        if repetition_count >= repetition_limit {
            budget.mark_exhausted();
            continue;
        }

        ctx.ancestor_names.push(child_key);
        let scopes_before = ctx.collector.open.len();
        ctx.collector
            .on_dir_enter(&child_path, &child_rel, &child_name);
        let opened_scope = ctx.collector.open.len() > scopes_before;
        if opened_scope {
            ctx.entered_depths
                .push((ctx.collector.open.len() - 1, child_depth));
        }
        // The OUTERMOST artifact scope's subtree is walked on its own budget,
        // and every scope opened inside it takes that budget's verdict. The
        // tree has to be enumerated to the end to be removable, which the
        // repository's shared allowance cannot promise: it may already have
        // been spent by an earlier sibling. Scopes nested inside this one
        // share its budget, so they inherit its verdict — conservatively, a
        // nested scope is incomplete whenever anything in the enclosing tree
        // was cut short.
        if opened_scope && scopes_before == 0 {
            let first_scope = ctx.collector.found.len() - 1;
            let mut artifact_budget = budget.artifact_child();
            total = total.saturating_add(walk_worktree(
                ctx,
                &child_path,
                child_depth,
                &mut artifact_budget,
            ));
            let complete = !artifact_budget.truncated;
            for found in &mut ctx.collector.found[first_scope..] {
                found.complete = complete;
            }
            budget.absorb_artifact(&artifact_budget);
        } else {
            total = total.saturating_add(walk_worktree(ctx, &child_path, child_depth, budget));
        }
        ctx.ancestor_names.pop();
        // The child's subtree is done: close ITS scope and anything deeper
        // it opened. Without this, a finished artifact scope stays open and
        // every later sibling's bytes are attributed to it.
        if opened_scope {
            while let Some(&(_, d)) = ctx.entered_depths.last() {
                if d < child_depth {
                    break;
                }
                ctx.entered_depths.pop();
                let closed = ctx.collector.open.pop();
                debug_assert!(closed.is_some(), "scope stack underflow");
            }
        }
    }

    total
}

/// Sizes one linked worktree, logical and clone-private bytes in one walk,
/// under its own file budget and the caller's deadline.
fn size_linked_worktree(
    info: &crate::engine::WorktreeInfo,
    deadline: Instant,
) -> (WorktreeUsage, WalkBudget) {
    size_worktree_at(&info.path, &info.name, info.branch.as_deref(), deadline)
}

fn size_worktree_at(
    path_text: &str,
    name: &str,
    branch: Option<&str>,
    deadline: Instant,
) -> (WorktreeUsage, WalkBudget) {
    let path = PathBuf::from(path_text);
    let mut budget = WalkBudget::with_limits(deadline, MAX_FILES_PER_WORKTREE);
    let mut private = PrivateTally::default();
    let (bytes, truncated) = size_tree_scoped(&path, &mut budget, false, Some(&mut private));
    let truncated = truncated || budget.truncated;
    let usage = WorktreeUsage {
        path: path_text.to_string(),
        name: name.to_string(),
        branch: branch.map(str::to_string),
        bytes,
        truncated,
        private_bytes: private.freed(),
        files_counted: budget.files_visited,
    };
    (usage, budget)
}

/// [`size_linked_worktree`] for callers outside the scan: the stale-worktree
/// report sizes the worktrees it lists the same way.
pub(crate) fn measure_linked_worktree(
    path: &str,
    name: &str,
    branch: Option<&str>,
    deadline: Instant,
) -> WorktreeUsage {
    size_worktree_at(path, name, branch, deadline).0
}

/// Sizes linked worktrees (never the main one — it is the scanned tree
/// itself). Each linked worktree receives its own file budget bounded by the
/// global scan deadline so a large worktree cannot starve other scans.
fn collect_worktree_usage(
    infos: &[crate::engine::WorktreeInfo],
    deadline: Instant,
) -> (Vec<WorktreeUsage>, WalkTally, bool) {
    let mut out = Vec::new();
    let mut tally = WalkTally::default();
    let mut any_truncated = false;

    for info in infos
        .iter()
        .filter(|i| !i.is_main)
        .take(MAX_SIZED_WORKTREES)
    {
        let (usage, wt_budget) = size_linked_worktree(info, deadline);
        tally.add(&wt_budget);
        if usage.truncated {
            any_truncated = true;
        }
        out.push(usage);
    }
    let listed = infos.iter().filter(|i| !i.is_main).count();
    if listed > MAX_SIZED_WORKTREES {
        // Worktrees past the cap are not sized: say how many, never imply the
        // listed ones are all of them.
        tally.unaudited = tally
            .unaudited
            .saturating_add((listed - MAX_SIZED_WORKTREES) as u64);
        any_truncated = true;
    }
    (out, tally, any_truncated)
}

fn branch_summary(repo_path: &str) -> BranchStorageSummary {
    let mut summary = BranchStorageSummary::default();
    let branches = match crate::engine::GitReader::list_branches(repo_path) {
        Ok(b) => b,
        Err(e) => {
            summary.error = Some(e.into_message());
            return summary;
        }
    };
    // `is_gone` is list_branches' own upstream-vanished signal — the same
    // source every other view uses, so this panel cannot disagree with them.
    let gone_upstreams = || -> Vec<&crate::engine::BranchInfo> {
        branches
            .iter()
            .filter(|b| !b.is_remote && b.is_gone)
            .collect()
    };
    summary.local_count = branches.iter().filter(|b| !b.is_remote).count();
    summary.remote_tracking_count = branches.iter().filter(|b| b.is_remote).count();
    summary.gone_upstream_count = gone_upstreams().len();
    summary.sample_gone_upstream = gone_upstreams()
        .into_iter()
        .take(MAX_BRANCH_SAMPLES)
        .map(|b| b.name.clone())
        .collect();

    // Reuse the ops cleanup plan, which applies the dead-branch scan's own
    // merge rule (`deadbranch::classify_merge`): this panel, the ops panel and
    // the cleanup modal count the same branches as merged. A gone upstream is
    // counted above as a fact about the remote, never as a merge.
    match crate::ops::branch_cleanup_plan(repo_path) {
        Ok(plan) => {
            summary.merged_stale_count = plan.candidates.len();
            summary.merged_unchecked_count = plan.unchecked_branches;
            summary.sample_merged_stale = plan
                .candidates
                .iter()
                .take(MAX_BRANCH_SAMPLES)
                .map(|c| c.name.clone())
                .collect();
        }
        Err(e) => summary.error = Some(e.into_message()),
    }
    summary
}

/// Full storage scan. Fails only when `repo_path` is not a readable git
/// repository; everything else degrades into the report.
/// Cap on reclaim rows. The audit is a to-do list, not an inventory.
const MAX_RECLAIM_ITEMS: usize = 40;

/// Loose-object weight past which repacking is worth suggesting.
const GC_LOOSE_OBJECT_FLOOR: u64 = 10_000;
const GC_LOOSE_BYTES_FLOOR: u64 = 256 * 1024 * 1024;

/// Reflog weight past which expiry is worth suggesting. Below this the reflog
/// is doing its job cheaply and telling the user to prune their own safety net
/// would be bad advice.
const RECLAIM_REFLOG_FLOOR: u64 = 32 * 1024 * 1024;

/// Linked-worktree admin directories whose worktree is gone.
///
/// `.git/worktrees/<name>/gitdir` holds the path of the `.git` file inside the
/// checkout. When that path no longer exists the worktree was deleted with
/// `rm -rf` instead of `git worktree remove`, and the admin directory — index
/// copy, HEAD, ORIG_HEAD, per-worktree refs — is pure residue that `git
/// worktree prune` deletes.
///
/// Nothing in the previous report noticed this. `worktrees_admin_bytes` counted
/// the space and attributed it to live worktrees.
fn orphaned_worktree_admin(git_dir: &Path, budget: &mut WalkBudget) -> Vec<(String, u64)> {
    const CAP: usize = MAX_SIZED_WORKTREES * 8;
    let mut found = Vec::new();
    // The `.git` walk already read this tree and counted what it could not;
    // the audit works on a child budget so those locations are not counted
    // again, and keeps the partial flag. Reads only the audit makes (each
    // `gitdir` file's contents, its target) are counted on `budget`.
    let mut audit = budget.child();
    // `NotFound` here means no linked worktree was ever added.
    let Some(entries) = audit.read_dir(&git_dir.join("worktrees")) else {
        budget.absorb_partial(&audit);
        return found;
    };
    let mut audited = 0usize;
    for item in entries {
        let Some(entry) = audit.entry(item) else {
            continue;
        };
        if audited >= CAP || budget.exhausted() {
            // A capped audit is a sample: say how much it left out.
            budget.unaudited += 1;
            budget.truncated = true;
            continue;
        }
        audited += 1;
        let Some(file_type) = audit.file_type(&entry) else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let admin = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // An orphan is claimed only on positive evidence: the `gitdir` file is
        // absent, or it names a path that is absent. Anything that could not
        // be read is unknown, and unknown is never offered as reclaimable.
        let orphaned = match fs::read(admin.join("gitdir")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(e) => {
                budget.note_io_error(&e);
                false
            }
            Ok(raw) => match gitdir_target(raw) {
                None => {
                    budget.note_unread();
                    false
                }
                Some(target) => match fs::metadata(&target) {
                    Ok(_) => false,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                    Err(e) => {
                        budget.note_io_error(&e);
                        false
                    }
                },
            },
        };
        if orphaned {
            let (bytes, _) = size_tree(&admin, &mut audit);
            found.push((name, bytes));
        }
    }
    budget.absorb_partial(&audit);
    found
}

/// The path a `gitdir` file names: its trimmed bytes, exactly. `None` when the
/// file is empty or (off Unix) not UTF-8, so it cannot be judged.
fn gitdir_target(raw: Vec<u8>) -> Option<PathBuf> {
    let trimmed = raw.trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(trimmed)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(trimmed).ok().map(PathBuf::from)
    }
}

/// What an artifact's reclaim figure measures. `ArtifactDir::bytes` stays the
/// logical length (it orders and bounds the cleaner's candidates); this decides
/// what the audit may call reclaimable.
///
/// The variants are gated with the platforms that construct them, so none is
/// dead code anywhere. Whether a platform can have shared storage is a fact
/// about what GitPulse itself creates there: macOS reads it per file; Linux
/// gets `FICLONE` reflinks from `engine::cow_clone` and has no per-file read,
/// so its logical size is only an upper bound; elsewhere GitPulse creates no
/// clones (`rg reflink|FICLONE|CopyFileEx` finds none), so the logical size
/// stands, labelled as logical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReclaimSizing {
    /// Every singly linked file's clone-private size was read; `bytes` is what
    /// deleting the directory frees now, `hard_linked` the logical bytes in
    /// files with another hard link, which are not in it.
    #[cfg(target_os = "macos")]
    Private { bytes: u64, hard_linked: u64 },
    /// `files` files' private size could not be read on a volume that holds
    /// clones, so the logical length is only an upper bound.
    #[cfg(target_os = "macos")]
    PrivateUnread { files: u64, hard_linked: u64 },
    /// Reflinks are made here and nothing reads how much of a tree they share:
    /// the logical length is an upper bound.
    #[cfg(target_os = "linux")]
    MayShare,
    /// No clones can share this tree's storage (a volume that cannot hold
    /// them, or a platform where GitPulse makes none): the logical length is
    /// exact for what deleting it frees, hard links aside.
    #[cfg(not(target_os = "linux"))]
    Logical,
}

impl ReclaimSizing {
    /// The figure to report for a directory of `logical` bytes, how sure the
    /// audit is of it, and the sentence that says what it measures. A walk that
    /// stopped inside the tree says so in the item's own detail, which then
    /// reads this sentence as a count of what was reached.
    fn describe(self, logical: u64) -> (u64, ReclaimConfidence, String) {
        match self {
            #[cfg(target_os = "macos")]
            Self::Private { bytes, hard_linked } => {
                let mut note = format!(
                    "Counted as clone-private bytes, the ones no clone or snapshot shares: {bytes} of {logical} logical bytes; the rest is shared. A point-in-time reading."
                );
                if hard_linked > 0 {
                    note.push_str(&format!(
                        " {hard_linked} bytes in hard-linked files are not counted: they are freed only if every other link goes too."
                    ));
                }
                (bytes, ReclaimConfidence::Measured, note)
            }
            #[cfg(target_os = "macos")]
            Self::PrivateUnread { files, hard_linked } => {
                let mut note = format!(
                    "Logical size, an upper bound: how much of it a clone or snapshot shares could not be read for {files} file(s)."
                );
                if hard_linked > 0 {
                    note.push_str(&format!(
                        " It includes {hard_linked} bytes in hard-linked files."
                    ));
                }
                (logical, ReclaimConfidence::Estimated, note)
            }
            #[cfg(target_os = "linux")]
            Self::MayShare => (
                logical,
                ReclaimConfidence::Estimated,
                "Logical size, an upper bound: Waylode makes reflink clones on this platform and nothing reads how much of this is shared with one.".to_string(),
            ),
            #[cfg(not(target_os = "linux"))]
            Self::Logical => (
                logical,
                ReclaimConfidence::Measured,
                "Logical size: nothing here can share its storage with a clone, so this is what deleting it frees, except bytes in hard-linked files, which are freed only if every other link goes too.".to_string(),
            ),
        }
    }
}

impl FoundArtifact {
    /// What deleting this scope frees now, when that is known: only for a
    /// tree read to the end, and only where [`Self::sizing`] states it.
    fn freed_bytes(&self) -> Option<u64> {
        if !self.complete {
            return None;
        }
        match self.sizing() {
            #[cfg(target_os = "macos")]
            ReclaimSizing::Private { bytes, .. } => Some(bytes),
            #[cfg(not(target_os = "linux"))]
            ReclaimSizing::Logical => Some(self.bytes),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// What this scope's bytes mean. The volume is asked per scope: a mount
    /// inside the repository may differ from the repository's own.
    fn sizing(&self) -> ReclaimSizing {
        #[cfg(target_os = "macos")]
        {
            if clone_size::volume_clones(&self.abs) == clone_size::VolumeClones::No {
                return ReclaimSizing::Logical;
            }
            let (mut bytes, mut unread, mut hard_linked) =
                (self.private_bytes, self.private_unread, 0);
            for link in self.links.values() {
                if link.seen >= link.nlink {
                    // Every name is inside: deleting the scope frees the file.
                    match link.private {
                        Some(private) => bytes += private,
                        None => unread += 1,
                    }
                } else {
                    hard_linked += link.len;
                }
            }
            if unread == 0 {
                ReclaimSizing::Private { bytes, hard_linked }
            } else {
                ReclaimSizing::PrivateUnread {
                    files: unread,
                    hard_linked,
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            ReclaimSizing::MayShare
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            ReclaimSizing::Logical
        }
    }
}

/// Builds the reclaim audit from measurements the scan already took.
///
/// Everything here is derived, not re-walked — the audit costs one extra
/// `read_dir` of `.git/worktrees` and nothing else. An audit that doubled the
/// scan time would not be run often enough to matter.
///
/// `sizing` says, per artifact path, what its bytes mean; a path it does not
/// name is reported as an unmeasured upper bound.
fn build_reclaim(
    artifacts: &[ArtifactDir],
    sizing: &HashMap<String, ReclaimSizing>,
    git: &GitStorage,
    branches: &BranchStorageSummary,
    large_files: &[LargeFile],
    orphaned_admin: &[(String, u64)],
    partial: bool,
) -> (Vec<ReclaimItem>, ReclaimSummary) {
    let mut items: Vec<ReclaimItem> = Vec::new();

    for artifact in artifacts {
        if artifact.bytes == 0 {
            continue;
        }
        let committed = artifact.tracked_files > 0;
        let protected = hygiene::providers::protected_artifact(&artifact.path);
        let unknown = artifact.checks_unexamined;
        // A tree the walk stopped inside is not a tree that was found clean:
        // its byte figure is a floor and nothing can be said about what the
        // unvisited part holds.
        let incomplete = !artifact.scan_complete;
        let category = match artifact.kind {
            ArtifactKind::Build => ReclaimCategory::BuildOutput,
            ArtifactKind::Cache => ReclaimCategory::Cache,
        };
        // What the figure is: clone-private bytes where the volume reports
        // them, otherwise the logical length, named as such.
        // `scan_storage` sizes every artifact. One it did not is a logical
        // length nobody checked for sharing: an upper bound, never Measured.
        let (bytes, confidence, size_note) = match sizing.get(&artifact.path) {
            Some(sizing) => sizing.describe(artifact.bytes),
            None => (
                artifact.bytes,
                ReclaimConfidence::Estimated,
                "Logical size, an upper bound: how much of it a clone, a snapshot or a hard link shares was not measured.".to_string(),
            ),
        };
        items.push(ReclaimItem {
            category,
            label: artifact.path.clone(),
            bytes,
            confidence,
            // Committed content is not regenerable output any more, whatever
            // the directory is named: deleting it changes the working tree.
            safety: if committed || protected || unknown || incomplete {
                ReclaimSafety::NeedsReview
            } else {
                ReclaimSafety::Safe
            },
            action: if committed || protected {
                "Review and preserve local state".into()
            } else {
                "Preview in Repository hygiene before cleanup".into()
            },
            detail: if incomplete && !committed && !protected {
                "The walk did not reach the end of this directory, so its size is a floor and what the rest of it holds is unknown.".into()
            } else if unknown && !artifact.unignored && !committed {
                "Git did not answer whether this directory is ignored or contains tracked files, so it is not treated as disposable.".into()
            } else if protected {
                "This directory may hold environments, dependencies, persistent state or unrecoverable local work. Its name does not prove it is disposable.".into()
            } else if committed {
                format!(
                    "{} file(s) inside this directory are tracked by git.",
                    artifact.tracked_files
                )
            } else if artifact.unignored {
                "Regenerable output that no ignore rule covers, so it shows up in every status listing.".into()
            } else {
                "Regenerable build or cache output.".into()
            },
            blocked_reason: if committed {
                Some("Tracked in git — removing it is a commit, not a cleanup.".to_string())
            } else if protected {
                Some("Protected content: use the owning tool or review it manually.".to_string())
            } else if unknown {
                Some("The ignore or tracked-file check did not run.".to_string())
            } else if incomplete {
                Some("This directory was not read to the end.".to_string())
            } else {
                None
            },
        });
        if let Some(item) = items.last_mut() {
            item.detail.push(' ');
            item.detail.push_str(&size_note);
        }
    }

    for (name, bytes) in orphaned_admin {
        items.push(ReclaimItem {
            category: ReclaimCategory::OrphanedWorktreeAdmin,
            label: format!(".git/worktrees/{name}"),
            bytes: *bytes,
            confidence: ReclaimConfidence::Measured,
            safety: ReclaimSafety::Safe,
            action: "git worktree prune".into(),
            detail: "Admin state for a linked worktree whose directory no longer exists.".into(),
            blocked_reason: None,
        });
    }

    if git.loose_object_count > GC_LOOSE_OBJECT_FLOOR || git.loose_bytes > GC_LOOSE_BYTES_FLOOR {
        items.push(ReclaimItem {
            category: ReclaimCategory::GitObjects,
            label: ".git/objects (loose)".into(),
            bytes: git.loose_bytes,
            // A repack compresses and deduplicates; how much it wins depends on
            // the content. Reporting the loose size as recoverable would be a
            // promise the repository cannot keep.
            confidence: ReclaimConfidence::Estimated,
            safety: ReclaimSafety::Safe,
            action: "git gc".into(),
            detail: format!(
                "{} loose object(s). Repacking compacts them; the figure is their current size, not the guaranteed saving.",
                git.loose_object_count
            ),
            blocked_reason: None,
        });
    }

    if git.reflog_bytes > RECLAIM_REFLOG_FLOOR {
        items.push(ReclaimItem {
            category: ReclaimCategory::Reflog,
            label: ".git/logs".into(),
            bytes: git.reflog_bytes,
            confidence: ReclaimConfidence::Estimated,
            // The reflog is the undo history for every ref. Expiring it is a
            // real loss of recoverability, so it is never "safe" here.
            safety: ReclaimSafety::NeedsReview,
            action: "git reflog expire --expire=90.days --all && git gc --prune=now".into(),
            detail: "Reflog entries accumulate without bound until expired; they are also what makes a bad reset recoverable.".into(),
            blocked_reason: None,
        });
    }

    if branches.merged_stale_count > 0 {
        items.push(ReclaimItem {
            category: ReclaimCategory::MergedBranches,
            label: format!("{} merged branch(es)", branches.merged_stale_count),
            // Branch refs are ~41 bytes each; the space is not the point, the
            // clutter is. Reporting a byte figure would overstate the win.
            bytes: 0,
            confidence: ReclaimConfidence::Estimated,
            safety: ReclaimSafety::NeedsReview,
            action: "Review in MANVI cleanup".into(),
            detail: "Local branches already merged into the default branch. They cost almost no disk, but they crowd every branch listing.".into(),
            blocked_reason: None,
        });
    }

    for file in large_files.iter().take(5) {
        items.push(ReclaimItem {
            category: ReclaimCategory::LargeFile,
            label: file.path.clone(),
            bytes: file.bytes,
            confidence: ReclaimConfidence::Measured,
            // GitPulse has no idea whether this is a dataset the user needs.
            safety: ReclaimSafety::NeedsReview,
            action: "Review, or move to Git LFS".into(),
            detail: "An oversized file in the working tree.".into(),
            blocked_reason: None,
        });
    }

    // Largest first, and a stable tiebreak so two scans of an unchanged
    // repository produce byte-identical reports.
    items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.label.cmp(&b.label)));
    items.truncate(MAX_RECLAIM_ITEMS);

    let mut summary = ReclaimSummary {
        item_count: items.len(),
        partial,
        ..Default::default()
    };
    for item in &items {
        match (item.confidence, item.safety) {
            (ReclaimConfidence::Measured, ReclaimSafety::Safe) => {
                summary.reclaimable_bytes = summary.reclaimable_bytes.saturating_add(item.bytes);
            }
            (ReclaimConfidence::Estimated, _) => {
                summary.estimated_bytes = summary.estimated_bytes.saturating_add(item.bytes);
            }
            (ReclaimConfidence::Measured, ReclaimSafety::NeedsReview) => {
                summary.needs_review_bytes = summary.needs_review_bytes.saturating_add(item.bytes);
            }
        }
    }
    (items, summary)
}

pub fn scan_storage(repo_path: &str) -> Result<StorageReport, CommandError> {
    let started = Instant::now();
    let repo = validate_repo(repo_path)?;
    let resolved = crate::engine::git_cli::resolve_repo(repo_path)?;
    let git_dir = resolve_git_common_dir(&repo)?;

    let deadline = started + SCAN_DEADLINE;

    // Discover worktree layout upfront: identify any linked worktrees whose roots
    // live inside the repository (e.g. .claude/worktrees/*, .cursor/worktrees/*, or worktrees/*).
    // A deferred listing is not an invalid repository. Continuing without it
    // can count a nested worktree inside the main walk, so the scan is marked
    // truncated and must not be read as a complete total.
    let (worktree_infos, worktrees_unexamined) =
        match crate::engine::worktree::list_worktrees_lite(repo_path) {
            Ok(infos) => (infos, false),
            Err(reason) if is_deferred_under_load(reason.message()) => (Vec::new(), true),
            Err(reason) => return Err(reason),
        };
    let mut linked_worktrees = std::collections::HashSet::new();
    for wt in worktree_infos.iter().filter(|w| !w.is_main) {
        let p = PathBuf::from(&wt.path);
        if let Ok(canonical) = fs::canonicalize(&p) {
            linked_worktrees.insert(canonical);
        }
        linked_worktrees.insert(p);
    }

    // ---- Worktree walk: totals, artifacts, large files -------------------
    let mut collector = ArtifactCollector::new();
    let mut worktree_bytes = 0u64;
    let mut large_files: Vec<LargeFile> = Vec::new();
    let mut worktree_budget = WalkBudget::with_limits(deadline, MAX_FILES_WORKTREE);

    if !resolved.is_bare {
        let mut entered_depths: Vec<(usize, usize)> = Vec::new();
        let mut large_collector = LargeFileCollector::new();
        let mut ancestor_names: Vec<std::ffi::OsString> = Vec::new();
        #[cfg(unix)]
        let mut seen_inodes = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dir_inodes = std::collections::HashSet::new();
        #[cfg(unix)]
        if let Ok(meta) = fs::metadata(&repo) {
            seen_dir_inodes.insert((meta.dev(), meta.ino()));
        }

        let mut ctx = WorktreeWalkContext {
            root: &repo,
            collector: &mut collector,
            entered_depths: &mut entered_depths,
            #[cfg(unix)]
            seen_inodes: &mut seen_inodes,
            large_collector: &mut large_collector,
            linked_worktrees: &linked_worktrees,
            ancestor_names: &mut ancestor_names,
            #[cfg(unix)]
            seen_dir_inodes: &mut seen_dir_inodes,
        };
        worktree_bytes = walk_worktree(&mut ctx, &repo, 0, &mut worktree_budget);
        large_files = large_collector.finish();
    }

    // ---- Object store: authoritative counters ----------------------------
    // git said nothing usable: the object figures below are unknown, not
    // zero, so the scan is marked partial once the git budget exists.
    let counted = git_text(&repo, &["count-objects", "-v"])
        .ok()
        .and_then(|text| parse_count_objects(&text));
    let count_objects_unread = counted.is_none();
    let (loose_objects, loose_kib, pack_files, pack_kib) = counted.unwrap_or_default();

    // ---- Git directory walk ----------------------------------------------
    // Dedicated budget: even if the worktree walk reached its file cap, the .git
    // directory sizing starts with a fresh budget up to MAX_FILES_GIT.
    let mut git_budget = WalkBudget::with_limits(deadline, MAX_FILES_GIT);
    if count_objects_unread {
        git_budget.note_unread();
    }
    let (raw_git_dir_bytes, git_truncated) =
        size_tree_scoped(&git_dir, &mut git_budget, true, None);
    let refs_bytes = git_subdir_bytes(&git_dir, "refs", &mut git_budget);
    let reflog_bytes = git_subdir_bytes(&git_dir, "logs", &mut git_budget);
    let lfs_bytes = git_subdir_bytes(&git_dir, "lfs", &mut git_budget);
    let modules_bytes = git_subdir_bytes(&git_dir, "modules", &mut git_budget);
    let worktrees_admin_bytes = git_subdir_bytes(&git_dir, "worktrees", &mut git_budget);
    // Already visited by the `.git` walk above, which counted any failure.
    let index_bytes = git_budget
        .child()
        .stat(&git_dir.join("index"), false)
        .map_or(0, |m| m.len());

    let pack_bytes = pack_kib.saturating_mul(1024);
    let loose_bytes = loose_kib.saturating_mul(1024);
    let admin_accounted = refs_bytes
        .saturating_add(reflog_bytes)
        .saturating_add(lfs_bytes)
        .saturating_add(modules_bytes)
        .saturating_add(worktrees_admin_bytes)
        .saturating_add(index_bytes);
    let total_authoritative = pack_bytes
        .saturating_add(loose_bytes)
        .saturating_add(admin_accounted);

    // Fallback: If the git dir walk was truncated or returned fewer bytes
    // than the authoritative objects + admin metadata, floor it so Git data
    // never falsely reports 0 B when objects exist.
    let git_dir_bytes = raw_git_dir_bytes.max(total_authoritative);
    let other_bytes = git_dir_bytes.saturating_sub(total_authoritative);

    let git_storage = GitStorage {
        pack_bytes,
        pack_file_count: pack_files,
        loose_bytes,
        loose_object_count: loose_objects,
        refs_bytes,
        reflog_bytes,
        lfs_bytes,
        modules_bytes,
        worktrees_admin_bytes,
        index_bytes,
        other_bytes,
        total_bytes: git_dir_bytes,
        gc_recommended: loose_objects > 10_000 || loose_bytes > 256 * 1024 * 1024,
    };

    // ---- Artifacts: hygiene cross-check ----------------------------------
    // Each artifact travels with its real repo-relative path: `path` is only
    // what is shown, git is always asked about the exact bytes.
    let mut keyed: Vec<(std::ffi::OsString, ArtifactDir)> = collector
        .found
        .iter()
        .filter(|found| found.bytes > 0)
        .map(|found| {
            (
                found.rel.clone(),
                ArtifactDir {
                    path: found.rel.to_string_lossy().into_owned(),
                    bytes: found.bytes,
                    kind: found.kind,
                    unignored: false,
                    tracked_files: 0,
                    checks_unexamined: false,
                    scan_complete: found.complete,
                    private_bytes: found.freed_bytes(),
                },
            )
        })
        .collect();
    keyed.sort_by(|a, b| {
        b.1.bytes
            .cmp(&a.1.bytes)
            .then_with(|| a.1.path.cmp(&b.1.path))
            .then_with(|| a.0.cmp(&b.0))
    });
    let artifacts_truncated = keyed.len() > MAX_ARTIFACT_DIRS;
    if artifacts_truncated {
        keyed.truncate(MAX_ARTIFACT_DIRS);
    }
    let (candidates, mut artifacts): (Vec<std::ffi::OsString>, Vec<ArtifactDir>) =
        keyed.into_iter().unzip();

    let ignored = batch_check_ignore(&repo, &candidates);
    let tracked = batch_tracked_counts(&repo, &candidates);
    let checks_unexamined =
        matches!(ignored, GitProbe::Unexamined) || matches!(tracked, GitProbe::Unexamined);
    for (artifact, key) in artifacts.iter_mut().zip(&candidates) {
        let bytes = key.as_encoded_bytes();
        artifact.checks_unexamined = checks_unexamined;
        if let GitProbe::Answered(ignored) = &ignored {
            artifact.unignored = !ignored.contains(bytes);
        }
        if let GitProbe::Answered(tracked) = &tracked {
            artifact.tracked_files = tracked.get(bytes).copied().unwrap_or(0);
        }
    }

    // ---- Linked worktrees + branches -------------------------------------
    let (worktrees, wt_tally, wt_truncated) = collect_worktree_usage(&worktree_infos, deadline);
    let branches = branch_summary(repo_path);

    // Category totals can exceed the walked tree only through budget skew;
    // clamp so the UI's stacked bar can never overflow the total.
    let build_total = collector.build_total.min(worktree_bytes);
    let cache_total = collector.cache_total.min(worktree_bytes);
    let grand = worktree_bytes.saturating_add(git_dir_bytes);

    // The deep audit. Derived from what the walks already measured, plus one
    // cheap read_dir for prunable worktree admin. It runs before the totals
    // below so an error it counts reaches them.
    let orphaned_admin = orphaned_worktree_admin(&git_dir, &mut git_budget);

    let mut tally = wt_tally;
    tally.add(&worktree_budget);
    tally.add(&git_budget);
    let is_truncated = artifacts_truncated
        || worktrees_unexamined
        || worktree_budget.truncated
        || git_truncated
        || git_budget.truncated
        || wt_truncated;
    let sizing: HashMap<String, ReclaimSizing> = collector
        .found
        .iter()
        .map(|found| (found.rel.to_string_lossy().into_owned(), found.sizing()))
        .collect();
    let (reclaim, reclaim_summary) = build_reclaim(
        &artifacts,
        &sizing,
        &git_storage,
        &branches,
        &large_files,
        &orphaned_admin,
        is_truncated,
    );

    Ok(StorageReport {
        repo_path: repo_path.to_string(),
        generated_at_epoch_secs: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        is_bare: resolved.is_bare,
        totals: StorageTotals {
            worktree_bytes,
            git_dir_bytes,
            grand_bytes: grand,
            build_artifacts_bytes: build_total,
            cache_artifacts_bytes: cache_total,
        },
        git: git_storage,
        artifacts,
        largest_files: large_files,
        worktrees_listed: u32::try_from(worktree_infos.iter().filter(|i| !i.is_main).count())
            .unwrap_or(u32::MAX),
        worktrees,
        branches,
        reclaim,
        reclaim_summary,
        commit_graph: match crate::engine::git_cli::resolve_git_dir(&repo) {
            Ok(private_dir) => {
                let (major, minor, _) = crate::engine::git_writer::COMMIT_GRAPH_CHANGED_PATHS_GIT;
                let mut report = commit_graph::gated_on_git(
                    commit_graph::inspect(&repo, &private_dir, &git_dir),
                    crate::engine::git_cli::git_supports(
                        crate::engine::git_writer::COMMIT_GRAPH_CHANGED_PATHS_GIT,
                    ),
                    &format!("{major}.{minor}"),
                );
                report.write_in_flight =
                    crate::engine::git_writer::commit_graph_write_running(&git_dir);
                report
            }
            Err(reason) => commit_graph::CommitGraphReport {
                note: Some(format!(
                    "the git directory could not be resolved: {reason}",
                    reason = reason.message()
                )),
                ..commit_graph::CommitGraphReport::default()
            },
        },
        tuning: crate::engine::git_cli::resolve_git_dir(&repo)
            .ok()
            .map(|private_dir| {
                let mut advice = tuning_advice(&repo, &private_dir, &git_dir, counted);
                advice.apply_in_flight =
                    crate::engine::tuning_apply::tuning_apply_running(&git_dir);
                advice
            }),
        scan: ScanStats {
            elapsed_ms: started.elapsed().as_millis(),
            files_visited: tally.files_visited,
            permission_denied: tally.permission_denied,
            unreadable: tally.unreadable,
            non_utf8: tally.non_utf8,
            unaudited: tally.unaudited,
            truncated: is_truncated,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, size: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![b'x'; size]).unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn test_walk_ctx<'a>(
        root: &'a Path,
        collector: &'a mut ArtifactCollector,
        entered: &'a mut Vec<(usize, usize)>,
        large: &'a mut LargeFileCollector,
        linked: &'a std::collections::HashSet<PathBuf>,
        ancestors: &'a mut Vec<std::ffi::OsString>,
        #[cfg(unix)] seen_inodes: &'a mut std::collections::HashSet<(u64, u64)>,
        #[cfg(unix)] seen_dir_inodes: &'a mut std::collections::HashSet<(u64, u64)>,
    ) -> WorktreeWalkContext<'a> {
        WorktreeWalkContext {
            root,
            collector,
            entered_depths: entered,
            #[cfg(unix)]
            seen_inodes,
            large_collector: large,
            linked_worktrees: linked,
            ancestor_names: ancestors,
            #[cfg(unix)]
            seen_dir_inodes,
        }
    }

    #[test]
    fn artifact_kind_classifies_known_ecosystems() {
        assert_eq!(artifact_kind("node_modules"), Some(ArtifactKind::Build));
        assert_eq!(artifact_kind("__pycache__"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind(".next"), Some(ArtifactKind::Build));
        assert_eq!(artifact_kind(".gocache"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind(".gopath"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind(".gomodcache"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind(".tmp"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind("tmp"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind("temp"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind("logs"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind("log"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind(".bench-cache"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind(".opencode"), Some(ArtifactKind::Cache));
        assert_eq!(artifact_kind("src"), None);
        assert_eq!(artifact_kind(""), None);
    }

    #[test]
    fn size_tree_skips_git_dirs_and_never_follows_links() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("a.txt"), 100);
        write_file(&root.join(".git/objects/pack/x.pack"), 5_000);
        write_file(&root.join("node_modules/pkg/index.js"), 700);
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hosts", root.join("hostlink")).unwrap();

        let mut budget = WalkBudget::new();
        let (total, truncated) = size_tree(root, &mut budget);
        assert!(!truncated);
        #[cfg(unix)]
        {
            // A symlink's counted size is the length of its target-path
            // string, not the target file's content size.
            let link_len = std::fs::symlink_metadata(root.join("hostlink"))
                .unwrap()
                .len();
            assert_eq!(total, 100 + 700 + link_len);
        }
        #[cfg(not(unix))]
        assert_eq!(total, 800);
    }

    #[test]
    fn parse_count_objects_handles_real_output() {
        let text =
            "count: 17\nsize: 24 KiB\nin-pack: 300\npacks: 2\nsize-pack: 50000 KiB\ngarbage: 1\n";
        assert_eq!(parse_count_objects(text), Some((17, 24, 2, 50_000)));
        assert_eq!(parse_count_objects(""), None);
        assert_eq!(parse_count_objects("garbage"), None);
        // One figure missing or non-numeric is unknown, not a measured zero.
        assert_eq!(
            parse_count_objects("count: 1\nsize: 2 KiB\npacks: 3\n"),
            None
        );
        assert_eq!(
            parse_count_objects("count: x\nsize: 2\npacks: 3\nsize-pack: 4\n"),
            None
        );
    }

    #[test]
    fn check_ignore_parser_reads_verbose_z_records() {
        // \x00 keeps the NUL explicit: "\012" would read as an octal escape.
        let ignored = parse_check_ignore_z(b".gitignore\x0012\0/build/\0build\0::\0src\0");
        assert!(ignored.contains(b"build".as_slice()));
        assert!(!ignored.contains(b"src".as_slice()));
        assert!(parse_check_ignore_z(b"").is_empty());
        // Truncated trailing record must not panic or half-match.
        assert!(parse_check_ignore_z(b"x\x001\0/p\0").is_empty());
    }

    fn artifact(path: &str, unexamined: bool, unignored: bool) -> ArtifactDir {
        ArtifactDir {
            path: path.into(),
            bytes: 64,
            kind: ArtifactKind::Build,
            unignored,
            tracked_files: 0,
            checks_unexamined: unexamined,
            scan_complete: true,
            private_bytes: None,
        }
    }

    fn branches() -> BranchStorageSummary {
        BranchStorageSummary {
            local_count: 0,
            remote_tracking_count: 0,
            merged_stale_count: 0,
            merged_unchecked_count: 0,
            gone_upstream_count: 0,
            sample_merged_stale: Vec::new(),
            sample_gone_upstream: Vec::new(),
            error: None,
        }
    }

    /// Strings the spawn gate and git actually produce. A deferred or broken
    /// probe must not classify as exit 1 ("nothing is ignored"), and a message
    /// that contains both markers must follow the gate, not the status code.
    #[test]
    fn a_check_ignore_that_did_not_run_is_not_an_empty_ignore_census() {
        let deferred = "git check-ignore deferred under load after 2.008s: the git spawn rate \
                        limit admitted nothing sooner";
        let shed = "git check-ignore deferred under load after 0.000s: background work is shed \
                    while the git spawn rate budget is low";
        let both = format!("{deferred}; failed with status 1");
        let cases = [
            deferred,
            shed,
            both.as_str(),
            "git check-ignore timed out after 2.000s waiting for a process slot",
            "git check-ignore failed with status 128: fatal: not a git repository",
            "git check-ignore failed with status 128",
            "git check-ignore failed with status 10",
            "git check-ignore failed with status 11",
            "",
        ];
        for case in cases {
            assert!(
                matches!(
                    census_from_check_ignore(Err(case.into())),
                    GitProbe::Unexamined
                ),
                "{case}"
            );
        }

        match census_from_check_ignore(Err("git check-ignore failed with status 1".into())) {
            GitProbe::Answered(set) => assert!(set.is_empty(), "exit 1 is a measured empty census"),
            GitProbe::Unexamined => panic!("exit 1 is a real answer"),
        }

        let answered =
            census_from_check_ignore(Ok(b".gitignore\x001\0/target/\0target\0".to_vec()));
        match answered {
            GitProbe::Answered(set) => assert!(set.contains(b"target".as_slice())),
            GitProbe::Unexamined => panic!("stdout is a measurement"),
        }
    }

    #[test]
    fn an_unexamined_artifact_is_not_disposable() {
        let (unknown, _) = build_reclaim(
            &[artifact("my-build-output", true, false)],
            &HashMap::new(),
            &GitStorage::default(),
            &branches(),
            &[],
            &[],
            false,
        );
        let item = unknown
            .iter()
            .find(|item| item.label == "my-build-output")
            .expect("row");
        assert_eq!(item.safety, ReclaimSafety::NeedsReview);
        let reason = item.blocked_reason.as_deref().expect("blocked");
        assert!(reason.contains("did not run"), "{reason}");
        assert!(
            !item.detail.contains("no ignore rule"),
            "an unrun check must not be described as a missing ignore rule: {}",
            item.detail
        );

        let (measured, _) = build_reclaim(
            &[artifact("my-build-output", false, true)],
            &HashMap::new(),
            &GitStorage::default(),
            &branches(),
            &[],
            &[],
            false,
        );
        let item = measured
            .iter()
            .find(|item| item.label == "my-build-output")
            .expect("row");
        assert!(item.detail.contains("no ignore rule"), "{}", item.detail);
        assert!(item.blocked_reason.is_none(), "{:?}", item.blocked_reason);
    }

    #[test]
    fn deep_tree_respects_depth_cap_without_hanging() {
        let tmp = tempfile::tempdir().unwrap();
        let mut deep = tmp.path().to_path_buf();
        for i in 0..(MAX_DEPTH + 8) {
            deep.push(format!("d{i}"));
            std::fs::create_dir_all(&deep).unwrap();
        }
        write_file(&deep.join("leaf.bin"), 64);
        let mut budget = WalkBudget::new();
        let (_, truncated) = size_tree(tmp.path(), &mut budget);
        assert!(truncated, "depth cap must truncate, not recurse forever");
    }

    #[test]
    fn huge_fanout_respects_entries_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let fan = tmp.path().join("fan");
        std::fs::create_dir_all(&fan).unwrap();
        for i in 0..(MAX_ENTRIES_PER_DIR + 10) {
            write_file(&fan.join(format!("f{i}")), 1);
        }
        let mut budget = WalkBudget::new();
        let (_, truncated) = size_tree(tmp.path(), &mut budget);
        assert!(truncated);
    }

    #[test]
    fn large_files_skip_threshold_and_git_and_sort_descending() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join(".git/huge.pack"), 20 * 1024 * 1024);
        write_file(&root.join("video.mp4"), 15 * 1024 * 1024);
        write_file(&root.join("bigger.iso"), 30 * 1024 * 1024);
        write_file(&root.join("small.txt"), 12);
        let mut budget = WalkBudget::new();
        let files = collect_large_files(root, &mut budget, &[".git"]);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path.replace('\\', "/"), "bigger.iso");
        assert_eq!(files[0].bytes, 30 * 1024 * 1024);
        assert_eq!(files[1].path.replace('\\', "/"), "video.mp4");
    }

    #[test]
    fn nested_artifact_dirs_attribute_to_nearest_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("build/direct.o"), 100);
        write_file(&root.join("build/node_modules/lib.js"), 400);
        write_file(&root.join("__pycache__/m.pyc"), 50);
        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        let total = walk_worktree(&mut ctx, root, 0, &mut budget);
        assert_eq!(total, 550);
        let mut by_path: HashMap<String, (u64, ArtifactKind)> = collector
            .found
            .iter()
            .map(|found| {
                (
                    found.rel.to_string_lossy().into_owned(),
                    (found.bytes, found.kind),
                )
            })
            .collect();
        assert_eq!(by_path.remove("build"), Some((100, ArtifactKind::Build)));
        assert_eq!(
            by_path.remove("build/node_modules"),
            Some((400, ArtifactKind::Build))
        );
        assert_eq!(
            by_path.remove("__pycache__"),
            Some((50, ArtifactKind::Cache))
        );
        assert!(by_path.is_empty());
        assert_eq!(collector.build_total, 500);
        assert_eq!(collector.cache_total, 50);
    }

    #[test]
    fn container_artifacts_roll_up_inner_build_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("target/debug/app"), 100);
        write_file(&root.join("target/debug/build/pkg/out/lib.a"), 400);
        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        let total = walk_worktree(&mut ctx, root, 0, &mut budget);
        assert_eq!(total, 500);
        assert_eq!(collector.found.len(), 1);
        assert_eq!(collector.found[0].rel, "target");
        assert_eq!(collector.found[0].bytes, 500);
    }

    #[test]
    fn source_dirs_exclude_generic_cache_names() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("src/lib/coverage/file.ts"), 100);
        write_file(&root.join("src/build/script.rs"), 200);
        write_file(&root.join("src/lib/log/runtime.log"), 150);
        write_file(&root.join("src/lib/tmp/scratch.txt"), 80);
        write_file(&root.join("coverage/report.html"), 300);
        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        let total = walk_worktree(&mut ctx, root, 0, &mut budget);
        assert_eq!(total, 830);
        // Only coverage at root is an artifact, not src/lib/coverage, src/build, src/lib/log, src/lib/tmp.
        assert_eq!(collector.found.len(), 1);
        assert_eq!(collector.found[0].rel, "coverage");
        assert_eq!(collector.found[0].bytes, 300);
    }

    /// An APFS directory clone of `src` at `dst` (what `cp -c -R` makes).
    #[cfg(target_os = "macos")]
    fn clone_dir(src: &Path, dst: &Path) {
        let src = std::ffi::CString::new(src.to_str().unwrap()).unwrap();
        let dst = std::ffi::CString::new(dst.to_str().unwrap()).unwrap();
        // SAFETY: both are valid NUL-terminated strings.
        let status = unsafe { libc::clonefile(src.as_ptr(), dst.as_ptr(), 0) };
        assert_eq!(status, 0, "clonefile: {}", io::Error::last_os_error());
    }

    /// Measured 2026-11-14: four agent worktrees each read 61.9 GiB because
    /// their `target/` was cloned from the main checkout's. Their size is
    /// logical; what removing one frees is its clone-private bytes.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_linked_worktree_cloned_from_another_reports_what_removing_it_frees() {
        const LEN: usize = 4 * 1024 * 1024;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let payload: Vec<u8> = (0..LEN)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8 | 1)
            .collect();
        let anchor = root.join("anchor-target");
        std::fs::create_dir_all(&anchor).unwrap();
        std::fs::write(anchor.join("blob.bin"), &payload).unwrap();
        std::fs::File::open(anchor.join("blob.bin"))
            .unwrap()
            .sync_all()
            .unwrap();
        let worktree = root.join("agent-wt");
        std::fs::create_dir_all(&worktree).unwrap();
        clone_dir(&anchor, &worktree.join("target"));
        std::fs::write(worktree.join("own.txt"), vec![b'o'; 4096]).unwrap();
        let usage = measure_linked_worktree(
            worktree.to_str().unwrap(),
            "agent-wt",
            Some("agent"),
            Instant::now() + Duration::from_secs(30),
        );
        assert!(!usage.truncated);
        assert_eq!(usage.bytes, (LEN + 4096) as u64, "{usage:?}");
        assert_eq!(usage.files_counted, 2);
        let private = usage.private_bytes.expect("APFS reports private sizes");
        assert!(
            private < (LEN / 4) as u64,
            "the cloned 4 MiB is shared, not freed by removal: {usage:?}"
        );
        assert!(private >= 4096, "the worktree's own file is: {usage:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_cloned_directory_is_not_reported_as_fully_reclaimable() {
        const LEN: usize = 1024 * 1024;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let payload: Vec<u8> = (0..LEN)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8 | 1)
            .collect();
        for dir in ["target", ".next"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("blob.bin"), &payload).unwrap();
        }
        std::fs::File::open(root.join("target/blob.bin"))
            .unwrap()
            .sync_all()
            .unwrap();
        // `node_modules` is an APFS clone of `target`: same logical bytes,
        // shared blocks. `.next` is an independent copy.
        clone_dir(&root.join("target"), &root.join("node_modules"));

        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            &mut seen,
            &mut seen_dirs,
        );
        walk_worktree(&mut ctx, root, 0, &mut budget);

        let sizing_of = |rel: &str| {
            let found = collector
                .found
                .iter()
                .find(|found| found.rel == rel)
                .unwrap_or_else(|| panic!("{rel} not found"));
            assert_eq!(
                found.bytes, LEN as u64,
                "{rel}: logical length is unchanged"
            );
            found.sizing()
        };
        let ReclaimSizing::Private {
            bytes: shared,
            hard_linked: 0,
        } = sizing_of("node_modules")
        else {
            panic!("a clone's private size is readable on APFS");
        };
        let ReclaimSizing::Private {
            bytes: owner,
            hard_linked: 0,
        } = sizing_of("target")
        else {
            panic!("a clone source's private size is readable on APFS");
        };
        let ReclaimSizing::Private {
            bytes: alone,
            hard_linked: 0,
        } = sizing_of(".next")
        else {
            panic!("an unshared tree's private size is readable on APFS");
        };
        assert!(
            shared < LEN as u64 / 8 && owner < LEN as u64 / 8,
            "blocks shared by two trees free nothing when one is deleted: clone {shared}, source {owner}"
        );
        assert!(
            alone >= LEN as u64 / 2,
            "a tree nothing shares frees about its logical length: {alone}"
        );

        // And the audit says so: the clone's reclaim figure is its private
        // bytes, Measured, while `ArtifactDir::bytes` (which orders the
        // cleaner's candidates) stays logical.
        let dir = ArtifactDir {
            path: "node_modules".into(),
            bytes: LEN as u64,
            kind: ArtifactKind::Build,
            unignored: false,
            tracked_files: 0,
            checks_unexamined: false,
            scan_complete: true,
            private_bytes: None,
        };
        let sizing = HashMap::from([(
            "node_modules".to_string(),
            ReclaimSizing::Private {
                bytes: shared,
                hard_linked: 0,
            },
        )]);
        let (items, _) = build_reclaim(
            &[dir],
            &sizing,
            &GitStorage::default(),
            &BranchStorageSummary::default(),
            &[],
            &[],
            false,
        );
        assert_eq!(items[0].bytes, shared);
        assert_eq!(items[0].confidence, ReclaimConfidence::Measured);
        assert!(
            items[0].detail.contains("clone-private"),
            "{}",
            items[0].detail
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bytes_in_a_file_with_another_hard_link_are_not_counted_as_freed_by_deleting_the_tree() {
        const LEN: usize = 1024 * 1024;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("target")).unwrap();
        let payload: Vec<u8> = (0..LEN)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8 | 1)
            .collect();
        std::fs::write(root.join("target/blob.bin"), &payload).unwrap();
        std::fs::File::open(root.join("target/blob.bin"))
            .unwrap()
            .sync_all()
            .unwrap();
        // The second name lives outside the artifact tree: deleting `target`
        // leaves the file's blocks in place.
        std::fs::hard_link(root.join("target/blob.bin"), root.join("outside.bin")).unwrap();

        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            &mut seen,
            &mut seen_dirs,
        );
        walk_worktree(&mut ctx, root, 0, &mut budget);

        let found = collector
            .found
            .iter()
            .find(|found| found.rel == "target")
            .expect("target scope");
        let sizing = found.sizing();
        let ReclaimSizing::Private { bytes, hard_linked } = sizing else {
            panic!("private sizes are readable on APFS: {sizing:?}");
        };
        assert_eq!(bytes, 0, "a 2-link file frees nothing when one name goes");
        assert_eq!(
            hard_linked, LEN as u64,
            "and its bytes are reported on their own, whichever name the walk met first"
        );
        let dir = ArtifactDir {
            path: "target".into(),
            bytes: LEN as u64,
            kind: ArtifactKind::Build,
            unignored: false,
            tracked_files: 0,
            checks_unexamined: false,
            scan_complete: true,
            private_bytes: None,
        };
        let sizing = HashMap::from([("target".to_string(), sizing)]);
        let (items, _) = build_reclaim(
            &[dir],
            &sizing,
            &GitStorage::default(),
            &BranchStorageSummary::default(),
            &[],
            &[],
            false,
        );
        assert!(
            items[0].detail.contains("hard-linked"),
            "the detail names the bytes it did not count: {}",
            items[0].detail
        );
    }

    /// Walks `root` once and returns the `target` scope's sizing.
    #[cfg(target_os = "macos")]
    fn sizing_of_target_after_walking(root: &Path) -> ReclaimSizing {
        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            &mut seen,
            &mut seen_dirs,
        );
        walk_worktree(&mut ctx, root, 0, &mut budget);
        collector
            .found
            .iter()
            .find(|found| found.rel == "target")
            .expect("target scope")
            .sizing()
    }

    #[cfg(target_os = "macos")]
    fn write_payload(path: &Path, len: usize) {
        let payload: Vec<u8> = (0..len)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8 | 1)
            .collect();
        std::fs::write(path, payload).unwrap();
        std::fs::File::open(path).unwrap().sync_all().unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_whose_every_link_is_inside_the_tree_is_private_to_it_and_counted_once() {
        const LEN: usize = 1024 * 1024;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("target")).unwrap();
        write_payload(&root.join("target/a.bin"), LEN);
        std::fs::hard_link(root.join("target/a.bin"), root.join("target/b.bin")).unwrap();

        let sizing = sizing_of_target_after_walking(root);
        let ReclaimSizing::Private { bytes, hard_linked } = sizing else {
            panic!("private sizes are readable on APFS: {sizing:?}");
        };
        assert_eq!(
            hard_linked, 0,
            "both names are in the tree: it is all freed"
        );
        assert!(
            bytes >= LEN as u64 / 2,
            "deleting both names frees the file, once: {bytes}"
        );
        assert!(bytes <= LEN as u64, "and it is counted once: {bytes}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_with_a_link_outside_the_tree_is_named_once_however_many_links_are_inside() {
        const LEN: usize = 1024 * 1024;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("target")).unwrap();
        write_payload(&root.join("target/a.bin"), LEN);
        std::fs::hard_link(root.join("target/a.bin"), root.join("target/b.bin")).unwrap();
        std::fs::hard_link(root.join("target/a.bin"), root.join("outside.bin")).unwrap();

        let sizing = sizing_of_target_after_walking(root);
        let ReclaimSizing::Private { bytes, hard_linked } = sizing else {
            panic!("private sizes are readable on APFS: {sizing:?}");
        };
        assert_eq!(bytes, 0, "a link outside keeps the blocks");
        assert_eq!(
            hard_linked, LEN as u64,
            "the file's bytes are named once, not once per name"
        );
    }

    #[test]
    fn an_artifact_the_scan_did_not_size_is_never_labelled_measured() {
        let (items, summary) = build_reclaim(
            &[artifact("target", false, false)],
            &HashMap::new(),
            &GitStorage::default(),
            &branches(),
            &[],
            &[],
            false,
        );
        assert_eq!(items[0].confidence, ReclaimConfidence::Estimated);
        assert_eq!(summary.reclaimable_bytes, 0);
        assert!(
            items[0].detail.contains("not measured"),
            "{}",
            items[0].detail
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_tree_the_walk_stopped_inside_does_not_claim_both_a_floor_and_an_exact_figure() {
        let dir = ArtifactDir {
            path: "target".into(),
            bytes: 9_000,
            kind: ArtifactKind::Build,
            unignored: false,
            tracked_files: 0,
            checks_unexamined: false,
            scan_complete: false,
            private_bytes: None,
        };
        let sizing = HashMap::from([(
            "target".to_string(),
            ReclaimSizing::Private {
                bytes: 4_000,
                hard_linked: 0,
            },
        )]);
        let (items, _) = build_reclaim(
            &[dir],
            &sizing,
            &GitStorage::default(),
            &BranchStorageSummary::default(),
            &[],
            &[],
            false,
        );
        let detail = &items[0].detail;
        assert!(
            !(detail.contains("floor") && detail.contains("freed now")),
            "{detail}"
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_size_nothing_can_share_is_measured_and_labelled_logical() {
        let (bytes, confidence, note) = ReclaimSizing::Logical.describe(7_000);
        assert_eq!(bytes, 7_000);
        assert_eq!(confidence, ReclaimConfidence::Measured);
        assert!(note.starts_with("Logical size"), "{note}");
        assert!(note.contains("hard-linked"), "{note}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_size_that_reflinks_may_share_is_an_upper_bound_not_reclaimable() {
        let (bytes, confidence, note) = ReclaimSizing::MayShare.describe(7_000);
        assert_eq!(bytes, 7_000);
        assert_eq!(confidence, ReclaimConfidence::Estimated);
        assert!(note.contains("upper bound"), "{note}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_size_that_cannot_be_read_as_private_is_an_upper_bound_not_reclaimable() {
        let dir = ArtifactDir {
            path: "target".into(),
            bytes: 9_000,
            kind: ArtifactKind::Build,
            unignored: false,
            tracked_files: 0,
            checks_unexamined: false,
            scan_complete: true,
            private_bytes: None,
        };
        let sizing = HashMap::from([(
            "target".to_string(),
            ReclaimSizing::PrivateUnread {
                files: 3,
                hard_linked: 0,
            },
        )]);
        let (items, summary) = build_reclaim(
            &[dir],
            &sizing,
            &GitStorage::default(),
            &BranchStorageSummary::default(),
            &[],
            &[],
            false,
        );
        assert_eq!(items[0].bytes, 9_000);
        assert_eq!(items[0].confidence, ReclaimConfidence::Estimated);
        assert_eq!(
            summary.reclaimable_bytes, 0,
            "an upper bound is not reclaimable"
        );
        assert_eq!(summary.estimated_bytes, 9_000);
        assert!(
            items[0].detail.contains("upper bound"),
            "{}",
            items[0].detail
        );
    }

    #[cfg(unix)]
    #[test]
    fn hardlinks_deduplicate_in_size_tree_and_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let f1 = root.join("file1.bin");
        let f2 = root.join("file2.bin");
        write_file(&f1, 5_000);
        std::fs::hard_link(&f1, &f2).unwrap();

        let mut budget = WalkBudget::new();
        let (tree_size, _) = size_tree(root, &mut budget);
        assert_eq!(
            tree_size, 5_000,
            "size_tree must deduplicate hard links on Unix"
        );

        let mut budget2 = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut seen_dirs = std::collections::HashSet::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            &mut seen,
            &mut seen_dirs,
        );
        let walk_size = walk_worktree(&mut ctx, root, 0, &mut budget2);
        assert_eq!(
            walk_size, 5_000,
            "walk_worktree must deduplicate hard links on Unix"
        );
    }

    #[test]
    fn permission_denied_is_counted_not_fatal() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let tmp = tempfile::tempdir().unwrap();
            let locked = tmp.path().join("locked");
            std::fs::create_dir_all(&locked).unwrap();
            write_file(&locked.join("secret.bin"), 32);
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let mut budget = WalkBudget::new();
            let (_, truncated) = size_tree(tmp.path(), &mut budget);
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(!truncated, "unreadable subtree is skipped, not fatal");
        }
    }

    #[test]
    fn linked_worktrees_inside_repo_are_skipped_in_walk_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("main.rs"), 1_000);
        write_file(&root.join(".claude/worktrees/feat/heavy.bin"), 50_000);
        write_file(&root.join(".claude/worktrees/feat/.git"), 100);

        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let mut linked = std::collections::HashSet::new();
        let feat_path = root.join(".claude/worktrees/feat");
        linked.insert(feat_path.clone());
        if let Ok(c) = fs::canonicalize(&feat_path) {
            linked.insert(c);
        }
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        let total = walk_worktree(&mut ctx, root, 0, &mut budget);
        // Linked worktree feat was skipped entirely! Only main.rs was walked.
        assert_eq!(total, 1_000);
        assert_eq!(collector.cache_total, 0);
        assert!(collector.found.iter().all(|found| found.bytes == 0));
    }

    #[test]
    fn repeated_ancestor_names_prunes_recursion() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let runaway = root.join("orch/backend/orch/backend/orch/backend");
        write_file(&runaway.join("deep.bin"), 200);

        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        let total = walk_worktree(&mut ctx, root, 0, &mut budget);
        // The runaway loop must have been pruned before reaching deep.bin
        assert_eq!(total, 0);
        assert!(
            budget.truncated,
            "runaway recursion must mark budget exhausted"
        );
    }

    /// An artifact directory is a candidate for wholesale removal, so it has
    /// to be enumerated to the end whatever the repository's own allowance has
    /// left. Before the artifact tree got its own budget, the repository's
    /// 250,000-file cap was spent on the interior of `target`, which both
    /// flagged the repository partial and made the size of the big tree depend
    /// on the order its siblings happened to be walked in. The assertions
    /// below hold for either walk order, which is the point.
    #[test]
    fn an_artifact_tree_is_enumerated_in_full_when_the_repository_budget_is_small() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for i in 0..10 {
            write_file(&root.join("src").join(format!("f{i}.rs")), 10);
        }
        for i in 0..20 {
            write_file(&root.join("target").join(format!("o{i}.o")), 100);
        }

        // Smaller than the 30 files on disk, and smaller than `target` alone:
        // whichever sibling is walked first, the old shared budget ran out
        // partway through the artifact tree.
        let mut budget = WalkBudget::with_limits(Instant::now() + SCAN_DEADLINE, 12);
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        let total = walk_worktree(&mut ctx, root, 0, &mut budget);

        let target = collector
            .found
            .iter()
            .find(|found| found.rel == "target")
            .expect("target is an artifact scope");
        assert_eq!(
            target.bytes, 2_000,
            "every byte of the artifact tree must be counted, not as many as the \
             repository budget had left"
        );
        assert!(
            target.complete,
            "the artifact tree was walked to the end, so it must say so"
        );
        assert_eq!(total, 2_100, "the walked total covers both trees");
        assert!(
            !budget.truncated,
            "nothing was left unread: enumerating an artifact tree must not spend \
             the repository's allowance and must not report the scan partial"
        );
        assert_eq!(
            budget.files_visited, 10,
            "only the non-artifact files count against the repository budget"
        );
        assert_eq!(
            budget.artifact_files_visited, 20,
            "the artifact's files are still counted, on their own line"
        );
    }

    /// The other direction, which is the one that protects data: a tree the
    /// walk could not finish must never come back looking like a tree that was
    /// read and found clean.
    #[test]
    fn an_artifact_tree_cut_short_is_reported_incomplete() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("target/deps/lib.rlib"), 500);
        write_file(&root.join("target/debug/bin"), 300);

        let mut budget = WalkBudget::new();
        // The walkers have no other filesystem seam: this makes reading
        // `target/deps` fail with EIO, as an unreadable subtree would.
        budget.fail_paths = vec![root.join("target/deps")];
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        walk_worktree(&mut ctx, root, 0, &mut budget);

        let target = collector
            .found
            .iter()
            .find(|found| found.rel == "target")
            .expect("target is an artifact scope");
        assert!(
            !target.complete,
            "a subtree that could not be read leaves the artifact unexamined"
        );
        assert!(
            budget.truncated,
            "the repository totals are floors when an artifact tree was cut short"
        );
        assert_eq!(
            budget.unreadable, 1,
            "the unread location is counted on the repository's stats too"
        );
    }

    /// `node_modules/@scope/pkg/node_modules/dep/node_modules` is ordinary npm,
    /// not runaway recursion, and the same shape appears in Cargo and pip
    /// trees. One such chain in GitPulse's `node_modules` truncated the entire
    /// repository scan after 12,874 files with no budget near exhausted, which
    /// disqualified every artifact in the repository including a 45 GiB
    /// `src-tauri/target` the scan had read in full.
    #[test]
    fn legitimate_nested_package_directories_do_not_truncate_the_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(
            &root.join("node_modules/@scope/pkg/node_modules/dep/node_modules/leaf/index.js"),
            700,
        );

        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        let total = walk_worktree(&mut ctx, root, 0, &mut budget);

        assert_eq!(total, 700, "the nested package's file must be reached");
        assert!(
            !budget.truncated,
            "nesting the same package directory name is not runaway recursion"
        );
        let outer = collector
            .found
            .iter()
            .find(|found| found.rel == "node_modules")
            .expect("node_modules is an artifact scope");
        assert!(outer.complete, "the tree was read to the end");
        assert_eq!(
            outer.bytes, 700,
            "a container artifact rolls up its whole tree"
        );
    }

    /// Runaway nesting in a source tree is still pruned: the limit is loosened
    /// inside artifact trees only.
    #[test]
    fn repeated_ancestor_names_still_prune_outside_artifact_trees() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("orch/backend/orch/backend/orch/deep.bin"), 200);

        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        let total = walk_worktree(&mut ctx, root, 0, &mut budget);
        assert_eq!(total, 0, "the runaway chain is pruned before the file");
        assert!(budget.truncated);
    }

    /// The cap relationship this used to assert at runtime is now a `const`
    /// assertion beside the constants themselves, because the values are known
    /// at compile time and a build-time check cannot be filtered out. Why it
    /// matters: `target/debug/deps` holds 110,472 entries in DevCouncil and
    /// 80,529 in GitPulse, so a per-directory cap of 100,000 fell between two
    /// ordinary Cargo workspaces and reported the larger tree unexamined while
    /// the 600,000-file allowance it was walking under had barely been touched.
    ///
    /// What a test can still show is the behaviour, which is below.
    ///
    /// A flat directory wide enough to pass the source cap
    /// is still enumerated to the end inside an artifact tree, while the same
    /// width in a source tree is still sampled and still says so.
    #[test]
    fn a_flat_artifact_directory_is_enumerated_past_the_source_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let wide = MAX_ENTRIES_PER_DIR + 1;
        for i in 0..wide {
            write_file(&root.join("target").join(format!("o{i}.o")), 1);
            write_file(&root.join("src").join(format!("f{i}.rs")), 1);
        }

        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        walk_worktree(&mut ctx, root, 0, &mut budget);

        let target = collector
            .found
            .iter()
            .find(|found| found.rel == "target")
            .expect("target is an artifact scope");
        assert_eq!(
            target.bytes, wide as u64,
            "every entry of the flat artifact directory is counted"
        );
        assert!(target.complete, "so the tree is complete");
        assert!(
            budget.truncated,
            "the source tree past its own cap still makes the repository totals a floor"
        );
    }

    /// The reclaim ledger is the other place a half-read tree could pass for a
    /// clean one. Its byte figure is a floor, so it is never offered as
    /// reclaimable, and it carries its own reason rather than borrowing the
    /// git-probe wording.
    #[test]
    fn the_reclaim_ledger_never_calls_a_half_read_tree_safe() {
        let mut half = artifact("target", false, false);
        half.scan_complete = false;
        let whole = artifact("other-target", false, false);
        // Each tree's whole length is what deleting it frees: a figure the
        // platform can call measured (macOS read it, elsewhere it is logical),
        // or on Linux, where reflinks may share it, an upper bound.
        let sizing: HashMap<String, ReclaimSizing> = [&half, &whole]
            .iter()
            .map(|dir| {
                #[cfg(target_os = "macos")]
                let sizing = ReclaimSizing::Private {
                    bytes: dir.bytes,
                    hard_linked: 0,
                };
                #[cfg(target_os = "linux")]
                let sizing = ReclaimSizing::MayShare;
                #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                let sizing = ReclaimSizing::Logical;
                (dir.path.clone(), sizing)
            })
            .collect();
        let (items, summary) = build_reclaim(
            &[half, whole],
            &sizing,
            &GitStorage::default(),
            &branches(),
            &[],
            &[],
            true,
        );

        let cut = items
            .iter()
            .find(|item| item.label == "target")
            .expect("the artifact is in the ledger");
        assert_eq!(
            cut.safety,
            ReclaimSafety::NeedsReview,
            "a tree the walk did not finish is not safe to remove"
        );
        assert!(
            cut.blocked_reason.is_some(),
            "and it says why, rather than looking like any other reviewable item"
        );
        assert!(
            cut.detail.contains("floor"),
            "its size is reported as a floor: {detail}",
            detail = cut.detail
        );

        let read = items
            .iter()
            .find(|item| item.label == "other-target")
            .expect("the complete artifact is in the ledger");
        assert_eq!(
            read.safety,
            ReclaimSafety::Safe,
            "a tree that WAS read to the end is still offered"
        );
        #[cfg(not(target_os = "linux"))]
        assert_eq!(
            summary.reclaimable_bytes, read.bytes,
            "only the tree that was read in full counts towards reclaimable bytes"
        );
        #[cfg(target_os = "linux")]
        assert_eq!(
            summary.reclaimable_bytes, 0,
            "reflinks may share either tree, so neither is reclaimable"
        );
    }

    /// The loosened limit is still a limit: nesting the same name far past what
    /// any package manager produces is pruned inside an artifact tree too, and
    /// says so.
    #[test]
    fn runaway_nesting_inside_an_artifact_tree_is_still_pruned() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut deep = root.join("node_modules");
        for _ in 0..=MAX_NESTING_REPEAT_ARTIFACT {
            deep = deep.join("pkg").join("node_modules");
        }
        write_file(&deep.join("index.js"), 900);

        let mut budget = WalkBudget::new();
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        let total = walk_worktree(&mut ctx, root, 0, &mut budget);

        assert_eq!(total, 0, "the runaway chain is pruned before the file");
        assert!(budget.truncated, "and the scan says it was cut short");
        let outer = collector
            .found
            .iter()
            .find(|found| found.rel == "node_modules")
            .expect("node_modules is an artifact scope");
        assert!(
            !outer.complete,
            "a pruned artifact tree is not a tree that was read to the end"
        );
    }

    /// Builds a walk context and walks `root`, returning the collector so a
    /// test can ask what each artifact scope concluded about itself.
    fn walk_artifacts(root: &Path, budget: &mut WalkBudget) -> ArtifactCollector {
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        {
            let mut ctx = test_walk_ctx(
                root,
                &mut collector,
                &mut entered,
                &mut large,
                &linked,
                &mut ancestors,
                #[cfg(unix)]
                &mut seen,
                #[cfg(unix)]
                &mut seen_dirs,
            );
            walk_worktree(&mut ctx, root, 0, budget);
        }
        collector
    }

    fn scope<'a>(collector: &'a ArtifactCollector, rel: &str) -> &'a FoundArtifact {
        collector
            .found
            .iter()
            .find(|found| found.rel == rel)
            .unwrap_or_else(|| panic!("{rel} is an artifact scope"))
    }

    /// A Cargo `target/` is one artifact scope, read to its end, in either build-dir
    /// layout: `debug/deps/<name>-<hash>` (cargo <= 1.99) or
    /// `debug/build/<pkg>/<hash>/{out,run,fingerprint}/` (cargo >= 1.100, no `deps/`),
    /// where the generic-looking `build` and `out` directories must not open child
    /// scopes of their own and every byte must be counted once.
    #[test]
    fn a_cargo_target_is_one_complete_scope_in_both_build_dir_layouts() {
        for (label, files) in [
            (
                "cargo<=1.99",
                [
                    "target/debug/deps/libserde-aa11.rlib",
                    "target/debug/deps/serde-aa11.d",
                    "target/debug/build/serde-bb22/out/private.rs",
                    "target/debug/build/serde-bb22/output",
                    "target/debug/.fingerprint/serde-aa11/lib-serde.json",
                    "target/debug/libmine.rlib",
                ],
            ),
            (
                "cargo>=1.100",
                [
                    "target/debug/build/serde/aa11/out/libserde-aa11.rlib",
                    "target/debug/build/serde/aa11/out/serde-aa11.d",
                    "target/debug/build/serde/bb22/out/private.rs",
                    "target/debug/build/serde/bb22/run/stdout",
                    "target/debug/build/serde/aa11/fingerprint/lib-serde.json",
                    "target/debug/libmine.rlib",
                ],
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            for file in files {
                write_file(&root.join(file), 10);
            }
            let mut budget = WalkBudget::new();
            let collector = walk_artifacts(root, &mut budget);

            let rels: Vec<String> = collector
                .found
                .iter()
                .map(|f| f.rel.to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                rels,
                ["target"],
                "{label}: build/ and out/ opened child scopes"
            );
            let target = scope(&collector, "target");
            assert!(target.complete, "{label}: the tree was not read to its end");
            assert_eq!(target.bytes, 10 * files.len() as u64, "{label}");
            assert!(!budget.truncated, "{label}");
        }
    }

    /// An artifact tree past its own file allowance is refused, not trimmed and
    /// called clean. The allowance is injected rather than reached, because
    /// reaching it honestly would mean creating 600,000 files.
    ///
    /// The files are spread across subdirectories deliberately. The allowance
    /// is consulted where `exhausted()` is consulted -- on entering a
    /// directory, and every `DEADLINE_CHECK_STRIDE` entries within one -- so a
    /// single flat directory of 20 files runs to its end whatever the
    /// allowance says. That is the bound the code actually offers, and an
    /// earlier version of this test asserted a tighter one that does not
    /// exist.
    #[test]
    fn an_artifact_tree_past_its_own_file_allowance_is_incomplete() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for i in 0..20 {
            write_file(&root.join("target").join(format!("d{i}/o.o")), 10);
        }

        let mut budget = WalkBudget::new();
        budget.artifact_max_files = 5;
        let collector = walk_artifacts(root, &mut budget);

        let target = scope(&collector, "target");
        assert!(
            !target.complete,
            "a tree that outran its own allowance was not read to the end"
        );
        assert!(
            budget.truncated,
            "and the repository's totals are floors because of it"
        );
        assert!(
            target.bytes < 200,
            "its byte figure is a floor, not the whole tree: {bytes}",
            bytes = target.bytes
        );
    }

    /// The mid-directory budget check: one flat directory wide enough to reach
    /// the stride must notice an exhausted budget instead of running to the end
    /// of the directory. Driven through the file allowance because that is the
    /// same `exhausted()` predicate the deadline uses, and a wall-clock
    /// deadline in a test is a flake on a loaded host.
    #[test]
    fn a_wide_artifact_directory_notices_an_exhausted_budget_mid_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let wide = DEADLINE_CHECK_STRIDE + 16;
        for i in 0..wide {
            write_file(&root.join("target").join(format!("o{i}.o")), 1);
        }

        let mut budget = WalkBudget::new();
        budget.artifact_max_files = 8;
        let collector = walk_artifacts(root, &mut budget);

        let target = scope(&collector, "target");
        assert!(!target.complete, "the tree is refused");
        assert!(budget.truncated);
        assert!(
            target.bytes <= DEADLINE_CHECK_STRIDE as u64,
            "the walk stopped at the stride rather than finishing the directory: {bytes}",
            bytes = target.bytes
        );
    }

    /// `scan_complete` promises every file under the tree was visited, so a
    /// child the walk declines to descend has to retract that promise. A
    /// repository of its own inside a build tree is the case that matters:
    /// removing the tree would take a working tree with it.
    #[cfg(unix)]
    #[test]
    fn a_nested_repository_inside_an_artifact_tree_retracts_completeness() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("target/debug/x.o"), 400);
        // A directory carrying its own `.git` is a submodule or linked
        // worktree: `walk_worktree` declines to descend into it.
        write_file(&root.join("target/vendored/.git"), 20);
        write_file(&root.join("target/vendored/keep.rs"), 900);

        let mut budget = WalkBudget::new();
        let collector = walk_artifacts(root, &mut budget);

        let target = scope(&collector, "target");
        assert!(
            !target.complete,
            "a tree holding a repository of its own was not read in full"
        );
        assert!(budget.truncated);
        assert!(
            target.bytes < 1_320,
            "the undescended repository's bytes are not in the total: {bytes}",
            bytes = target.bytes
        );
    }

    /// The same skip OUTSIDE an artifact tree is the design, not a gap: linked
    /// worktrees and submodules are measured on their own in
    /// `collect_worktree_usage`, so skipping one there must not truncate the
    /// scan. (GitPulse's own `.claude/worktrees/*` do NOT take this path --
    /// `.claude` is itself a recognised artifact name, so those worktrees sit
    /// inside an artifact scope and correctly mark that scope unexamined. The
    /// scope is also `protected_artifact`, so it was never removable anyway.)
    #[cfg(unix)]
    #[test]
    fn a_nested_repository_outside_an_artifact_tree_does_not_truncate() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("src/main.rs"), 100);
        write_file(&root.join("plain/lane/.git"), 20);
        write_file(&root.join("plain/lane/main.rs"), 500);

        let mut budget = WalkBudget::new();
        let collector = walk_artifacts(root, &mut budget);

        assert!(
            !budget.truncated,
            "a linked worktree is measured separately, not missed"
        );
        assert!(collector.found.is_empty(), "nothing here is an artifact");
    }

    #[test]
    fn walk_budget_limits_and_exhaustion() {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut budget = WalkBudget::with_limits(deadline, 5);
        assert!(!budget.exhausted());
        budget.files_visited = 5;
        assert!(budget.exhausted());
    }

    fn walk_total(root: &Path, budget: &mut WalkBudget) -> u64 {
        let mut collector = ArtifactCollector::new();
        let mut entered = Vec::new();
        let mut large = LargeFileCollector::new();
        let linked = std::collections::HashSet::new();
        let mut ancestors = Vec::new();
        #[cfg(unix)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(unix)]
        let mut seen_dirs = std::collections::HashSet::new();
        let mut ctx = test_walk_ctx(
            root,
            &mut collector,
            &mut entered,
            &mut large,
            &linked,
            &mut ancestors,
            #[cfg(unix)]
            &mut seen,
            #[cfg(unix)]
            &mut seen_dirs,
        );
        walk_worktree(&mut ctx, root, 0, budget)
    }

    /// A Latin-1 export or a zip extract names a directory with bytes that are
    /// not UTF-8. The walkers used to skip it, so its megabyte vanished from
    /// the total while `truncated` stayed false.
    #[cfg(unix)]
    #[test]
    fn non_utf8_directory_is_walked_and_counted() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let odd = tmp
            .path()
            .join(std::ffi::OsStr::from_bytes(b"caf\xe9-export"));
        // APFS and HFS+ refuse a name that is not valid UTF-8 (EILSEQ), so no
        // walker can meet one there; the naming rule is covered below without
        // a filesystem. Anywhere else the 1 MiB directory must be measured.
        match std::fs::create_dir(&odd) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(92) && cfg!(target_os = "macos") => {
                let mut budget = WalkBudget::new();
                let name = budget.label(std::ffi::OsStr::from_bytes(b"caf\xe9-export"));
                assert_eq!(name, "caf\u{fffd}-export");
                assert_eq!(budget.non_utf8, 1);
                assert_eq!(budget.label(std::ffi::OsStr::new("plain")), "plain");
                assert_eq!(budget.non_utf8, 1, "valid names are not counted");
                return;
            }
            Err(e) => panic!("create_dir: {e}"),
        }
        std::fs::write(odd.join("data.bin"), vec![b'x'; 1 << 20]).unwrap();
        write_file(&tmp.path().join("plain.txt"), 10);

        let mut budget = WalkBudget::new();
        let (bytes, truncated) = size_tree(tmp.path(), &mut budget);
        assert_eq!(
            bytes,
            (1 << 20) + 10,
            "size_tree must walk the non-UTF-8 dir"
        );
        assert!(!truncated);
        assert_eq!(budget.non_utf8, 1);
        assert!(!budget.truncated, "a walked name is not a missing subtree");

        let mut budget = WalkBudget::new();
        assert_eq!(walk_total(tmp.path(), &mut budget), (1 << 20) + 10);
        assert_eq!(budget.non_utf8, 1);
        assert_eq!(budget.unreadable, 0);

        let mut budget = WalkBudget::new();
        let _ = collect_large_files(tmp.path(), &mut budget, &[]);
        assert_eq!(budget.non_utf8, 1);
        assert_eq!(budget.unreadable, 0);
    }

    /// EIO, ESTALE and ENAMETOOLONG are not permission errors. Each used to
    /// drop its subtree with `truncated == false`.
    #[test]
    fn injected_non_permission_errors_are_counted_and_partial() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(&root.join("ok/a.bin"), 100);
        write_file(&root.join("bad/b.bin"), 1_000);
        write_file(&root.join("ok/c.bin"), 7);

        // A directory that cannot be listed.
        let mut budget = WalkBudget::new();
        budget.fail_paths = vec![root.join("bad")];
        let (bytes, _) = size_tree(root, &mut budget);
        assert_eq!(bytes, 107);
        assert_eq!(budget.unreadable, 1);
        assert_eq!(budget.permission_denied, 0);
        assert!(
            budget.truncated,
            "an uncounted subtree must mark the walk partial"
        );

        let mut budget = WalkBudget::new();
        budget.fail_paths = vec![root.join("bad")];
        assert_eq!(walk_total(root, &mut budget), 107);
        assert_eq!(budget.unreadable, 1);
        assert!(budget.truncated);

        // A file whose metadata cannot be read.
        let mut budget = WalkBudget::new();
        budget.fail_paths = vec![root.join("ok/a.bin")];
        assert_eq!(walk_total(root, &mut budget), 1_007);
        assert_eq!(budget.unreadable, 1);
        assert!(budget.truncated);

        let mut budget = WalkBudget::new();
        budget.fail_paths = vec![root.join("ok/a.bin")];
        let (bytes, _) = size_tree(root, &mut budget);
        assert_eq!(bytes, 1_007);
        assert!(budget.truncated);

        // Nothing injected: a complete walk stays complete.
        let mut budget = WalkBudget::new();
        assert_eq!(walk_total(root, &mut budget), 1_107);
        assert_eq!((budget.unreadable, budget.non_utf8), (0, 0));
        assert!(!budget.truncated);
    }

    #[test]
    fn deleted_mid_walk_is_not_an_uncounted_subtree() {
        let mut budget = WalkBudget::new();
        budget.note_io_error(&io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(budget.unreadable, 0);
        assert!(!budget.truncated);
        budget.note_io_error(&io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!((budget.permission_denied, budget.unreadable), (1, 0));
        assert!(
            budget.truncated,
            "a refused subtree is missing from the total: its own counter, and a floor"
        );
    }

    /// A capped orphan audit says how many entries it did not examine, and an
    /// orphan is claimed only on positive evidence (an absent gitdir target).
    #[test]
    fn orphan_audit_counts_what_its_cap_left_out() {
        let tmp = tempfile::tempdir().unwrap();
        let git_dir = tmp.path().join(".git");
        let total = MAX_SIZED_WORKTREES * 8 + 3;
        for i in 0..total {
            let admin = git_dir.join(format!("worktrees/wt{i:03}"));
            std::fs::create_dir_all(&admin).unwrap();
            let target = tmp.path().join(format!("gone{i}"));
            std::fs::write(admin.join("gitdir"), target.to_str().unwrap()).unwrap();
        }
        let mut budget = WalkBudget::new();
        let found = orphaned_worktree_admin(&git_dir, &mut budget);
        assert_eq!(found.len(), MAX_SIZED_WORKTREES * 8);
        assert_eq!(budget.unaudited, 3);
        assert!(budget.truncated);
        assert_eq!((budget.unreadable, budget.permission_denied), (0, 0));
    }

    #[test]
    fn orphan_audit_does_not_claim_a_worktree_whose_target_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let git_dir = tmp.path().join(".git");
        let live = tmp.path().join("live-checkout");
        std::fs::create_dir_all(&live).unwrap();
        for (name, target) in [("live", live.clone()), ("gone", tmp.path().join("gone"))] {
            let admin = git_dir.join("worktrees").join(name);
            std::fs::create_dir_all(&admin).unwrap();
            std::fs::write(admin.join("gitdir"), target.to_str().unwrap()).unwrap();
        }
        let mut budget = WalkBudget::new();
        let found = orphaned_worktree_admin(&git_dir, &mut budget);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "gone");
        assert!(!budget.truncated);
    }

    #[test]
    fn scan_stats_from_an_older_payload_reads_zero_skips() {
        let stats: ScanStats = serde_json::from_str(
            r#"{"elapsed_ms":1,"files_visited":2,"permission_denied":0,"truncated":false}"#,
        )
        .unwrap();
        assert_eq!((stats.unreadable, stats.non_utf8), (0, 0));
    }
}
