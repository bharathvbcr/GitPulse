// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Lane integration in the object database.
//!
//! `merge-tree` writes the merged tree into the repository's own object
//! database (not a quarantine: that tree is deleted with the quarantine, so
//! it cannot be committed). `commit-tree` records it, and `update-ref` moves
//! `refs/heads/<target>` only when the tip is still the one this call read.
//! The checkout is fast-forwarded afterwards only when it is clean and already
//! on that branch. A conflict, a rejected candidate, or a tip that moved is
//! reported without changing any worktree.
//!
//! The in-checkout merge stays in `worktree` and is used only when this git
//! has no `merge-tree` write. This module does not build that merge.

use crate::engine::conflict_service::AutoResolve;
use crate::engine::cow_clone::{clone_ignored_caches, CacheSelection};
use crate::engine::git_cli::{
    git_captured, git_captured_with_alternate_objects, git_supports, git_text,
    git_text_with_alternate_objects, resolve_git_common_dir, resolve_git_dir, without_lazy_fetch,
    HOOK_LIST, MERGE_TREE_WRITE_TREE,
};
use crate::engine::git_writer::{is_full_oid, GitWriter};
use crate::engine::object_quarantine::{
    parse_merge_tree_output, refuse_partial_clone, MergeOutcome, QuarantineError,
};
use crate::engine::process::plain_path_text;
use crate::harness::host_command::Allowed;
use crate::harness::removal::Absent;
use crate::harness::{GateArgv, HostCommand};
use crate::ipc_error::CommandError;
use crate::leak_scan::range::LandScan;
use crate::sysload::{free_bytes, FreeSpace, Reading, LOW_DISK_FLOOR};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// How this call decides whether `merge-tree` can write a tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteTreeMode {
    /// Ask the installed git's version.
    Detect,
    /// Treat the write as available. Tests use this; production does not.
    #[cfg(test)]
    ForceSupported,
    /// Treat the write as unavailable, so the caller takes the fallback or
    /// refuses. Tests use this so an old git need not be installed.
    #[cfg(test)]
    ForceUnsupported,
}

/// Which integrator a merge-and-teardown uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IntegrateConfig {
    /// The wave sets this: below git 2.38 it refuses instead of merging in
    /// the checkout. The Worktrees panel leaves it false and takes the fallback.
    pub require_write_tree: bool,
    pub write_tree: WriteTreeMode,
    /// Settle conflicts by rule: the person's own setting, off by default.
    pub auto_resolve: bool,
}

impl Default for IntegrateConfig {
    fn default() -> Self {
        Self {
            require_write_tree: false,
            write_tree: WriteTreeMode::Detect,
            auto_resolve: false,
        }
    }
}

/// Whether `mode` may compute the merge in the object database.
pub(crate) fn write_tree_available(mode: WriteTreeMode) -> bool {
    match mode {
        WriteTreeMode::Detect => git_supports(MERGE_TREE_WRITE_TREE),
        #[cfg(test)]
        WriteTreeMode::ForceSupported => true,
        #[cfg(test)]
        WriteTreeMode::ForceUnsupported => false,
    }
}

/// Sentence a result carries when the checkout was not moved to the new tip.
pub(crate) const CHECKOUT_NOT_ADVANCED: &str = "checkout not advanced";

/// The option a refusal and a fallback both name, so a reader can tell which
/// git capability was missing.
pub(crate) const WRITE_TREE_FLAG: &str = "merge-tree --write-tree";

/// What the wave says when this git cannot write a merge tree. Nothing is merged.
pub(crate) fn wave_unsupported_message() -> String {
    format!(
        "This git is older than 2.38, so {WRITE_TREE_FLAG} is unavailable. \
         The wave will not merge in the checkout. Nothing was merged."
    )
}

/// What a successful in-checkout fallback says, so the panel can show it.
pub(crate) fn fallback_note() -> String {
    format!(
        "Git is older than 2.38, so this lane was merged in the checkout. \
         {WRITE_TREE_FLAG} is unavailable."
    )
}

/// A candidate check: sees the detached scratch worktree and the candidate
/// commit, and may reject it before the target ref moves.
pub(crate) type CandidateVerifier<'a> = dyn FnMut(&Path, &str) -> Result<(), String> + 'a;

/// Why a checkout that has the target branch checked out cannot be moved with
/// it. Typed, so the wave can hold the task instead of halting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeldReason {
    /// A checkout with the target has uncommitted files.
    CheckoutDirty,
    /// A checkout with the target could not be read, so it is not known clean.
    CheckoutUnreadable,
    /// A checkout with the target has `index.lock` held by someone.
    CheckoutLocked,
    /// A repository hook the object-database commit would skip is active.
    CommitHooks,
}

/// Why a checkout that is not where Git has it on record cannot be looked at, and what
/// helps. Prune comes last: it forgets a worktree that was only moved.
pub(crate) const MISSING_DIRECTORY: &str =
    "its directory or its .git file is missing; if it was moved, run `git worktree repair \
     <its new path>`, and `git worktree prune` only if it is really gone";

/// What stops one checkout from being moved.
pub(crate) enum HolderProblem {
    Dirty,
    IndexLocked,
    Unreadable(String),
}

/// A worktree (the main checkout or a linked one) that has the target branch
/// checked out. Moving `refs/heads/<target>` moves its HEAD with it.
pub(crate) struct CheckoutHolder {
    pub path: PathBuf,
    pub problem: Option<HolderProblem>,
}

/// Every checkout that has the target checked out, read under the repository lock.
pub(crate) struct CheckoutTouch {
    pub holders: Vec<CheckoutHolder>,
}

/// Why the object-database integration did not move the target.
#[derive(Debug)]
pub(crate) enum IntegrateFailure {
    Conflict {
        message: String,
        paths: Vec<String>,
        total: usize,
        /// The tree `merge-tree` wrote. No commit was created from it.
        candidate: String,
    },
    /// The candidate commit exists and was rejected before the ref moved.
    CandidateFailed {
        message: String,
        candidate: String,
    },
    Refused {
        message: String,
    },
    /// This git rejected the write. The caller falls back or refuses.
    Unsupported {
        message: String,
    },
    /// A checkout that has the target is not safe to move. Nothing was moved.
    Held {
        reason: HeldReason,
        message: String,
        path: Option<String>,
    },
    /// The commit would skip these active repository hooks. The caller takes
    /// the in-checkout merge, which runs them, or refuses.
    CommitHooks {
        hooks: Vec<String>,
    },
}

/// The target ref now points at `candidate_oid`.
pub(crate) struct ObjectLanded {
    pub candidate_oid: String,
    pub checkout_note: Option<String>,
    pub checkout_advanced: bool,
    pub green_ref_note: Option<String>,
}

/// Computes the merge of `branch_sha` into `target_sha` and, when it is clean
/// and the candidate is accepted, moves `refs/heads/<target>` with
/// compare-and-swap. `verify`, when set, sees a detached scratch worktree of
/// the candidate commit and may reject it before that move.
///
/// Caller holds the repository mutation lock. `target_sha` is the tip read
/// under that lock. A caller that has to wait on verification uses [`prepare`]
/// and [`land`] instead, and does not hold the lock between them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn integrate(
    repo: &Path,
    branch: &str,
    target: &str,
    target_sha: &str,
    branch_sha: &str,
    squash: bool,
    checkout: &CheckoutTouch,
    verify: Option<&mut CandidateVerifier<'_>>,
    scan: &mut Option<LandScan>,
    auto: &mut AutoResolve,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<ObjectLanded, IntegrateFailure> {
    let candidate = prepare(
        repo, branch, target, target_sha, branch_sha, squash, scan, auto, gate,
    )?;
    let mut verified = false;
    if let Some(verify) = verify {
        verify_in_scratch(repo, &candidate, verify, gate)?;
        verified = true;
    }
    land_verified(
        repo, branch, target, target_sha, &candidate, checkout, verified, gate,
    )
}

/// Writes the candidate commit and does not move the target ref.
///
/// The candidate is the branch tip on a fast-forward, the target tip when a
/// squash would be empty, and a new commit otherwise. A conflict returns the
/// merged tree and writes no commit.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare(
    repo: &Path,
    branch: &str,
    target: &str,
    target_sha: &str,
    branch_sha: &str,
    squash: bool,
    scan: &mut Option<LandScan>,
    auto: &mut AutoResolve,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<String, IntegrateFailure> {
    prepare_with_message(
        repo, branch, target, target_sha, branch_sha, squash, None, scan, auto, gate,
    )
}

/// Like [`prepare`], using `commit_message` when supplied and non-blank.
/// `scan` is filled as soon as the secret scan has answered, and so is there
/// whatever this returns afterwards. `auto` says whether a conflict may be settled
/// by rule, and names the files that were.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_with_message(
    repo: &Path,
    branch: &str,
    target: &str,
    target_sha: &str,
    branch_sha: &str,
    squash: bool,
    commit_message: Option<&str>,
    scan: &mut Option<LandScan>,
    auto: &mut AutoResolve,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<String, IntegrateFailure> {
    refuse_partial_clone(repo).map_err(refused)?;
    // What an earlier attempt settled, before the target moved, is not in this one.
    auto.files.clear();
    *scan = Some(
        crate::leak_scan::range::guard_land(repo, branch_sha, target_sha, squash)
            .map_err(refused)?,
    );
    let fast_forward = is_ancestor(repo, target_sha, branch_sha)?;
    // A squash always records a commit, and a non-fast-forward records a merge
    // commit. Both need an identity before any object is written, matching the
    // in-checkout path, which asks before it stages.
    if squash || !fast_forward {
        GitWriter::require_commit_identity(repo).map_err(refused)?;
    }

    // `commit-tree` runs no hooks. The in-checkout merge ran pre-commit,
    // pre-merge-commit and commit-msg (secret scanners live there), so a
    // repository that has any of them active does not get its commit written
    // behind them. Asked once: before a conflict is settled, or before the commit.
    let mut hooks_known_absent = false;
    let merged_tree = match merge_trees(repo, target_sha, branch_sha, gate)? {
        MergeOutcome::Clean { tree } => tree,
        MergeOutcome::Conflicted {
            tree,
            paths,
            paths_total,
        } => {
            let mut message = conflict_message(branch, target, &paths, paths_total);
            // With hooks the merge would go to the checkout, where git stops at
            // the same conflict, so there it stays one and no file is touched.
            let settled = if auto.is_on() {
                match active_commit_hooks(repo, gate) {
                    Ok(hooks) if hooks.is_empty() => {
                        hooks_known_absent = true;
                        auto.settle(repo, target_sha, branch_sha)
                    }
                    Ok(hooks) => Some(Err(format!(
                        "this repository has commit hooks ({})",
                        hooks.join(", ")
                    ))),
                    Err(error) => Some(Err(error.into_message())),
                }
            } else {
                None
            };
            match settled {
                Some(Ok(tree)) => tree,
                refused => {
                    if let Some(Err(why)) = refused {
                        let why = why.trim_end_matches('.');
                        message.push_str(&format!(" Nothing was settled by rule: {why}."));
                    }
                    return Err(IntegrateFailure::Conflict {
                        message,
                        paths,
                        total: paths_total,
                        candidate: tree,
                    });
                }
            }
        }
    };

    let target_tree = tree_of(repo, target_sha)?;
    if !squash && fast_forward {
        // The branch tip already contains the target. Recording another commit
        // would hide that it was a fast-forward.
        return Ok(branch_sha.to_string());
    }
    if squash && merged_tree == target_tree {
        // Nothing new: the change is already on the target. An empty commit
        // would also leave a parked squash message behind, which the
        // in-checkout path deletes instead of committing. No settled text lands.
        auto.files.clear();
        return Ok(target_sha.to_string());
    }
    if !hooks_known_absent {
        let hooks = active_commit_hooks(repo, gate).map_err(refused)?;
        if !hooks.is_empty() {
            return Err(IntegrateFailure::CommitHooks { hooks });
        }
    }
    let message = match commit_message.filter(|m| !m.trim().is_empty()) {
        Some(custom) => custom.to_string(),
        None if squash => format!("Merge branch '{branch}' (squashed)"),
        None => format!("Merge branch '{branch}' into {target}"),
    };
    let message = crate::engine::conflict_service::name_settled(repo, &message, &auto.files)
        .map_err(refused)?;
    let second = if squash { None } else { Some(branch_sha) };
    commit_tree(repo, &merged_tree, target_sha, second, &message, gate)
}

/// Whether `candidate` is already covered by a verdict the caller holds.
///
/// The target tip is not a new tree. The verified tip, and any commit with
/// that tip's tree, was judged before this merge. Anything else is a combined
/// tree and has to be judged on its own before the ref moves.
pub(crate) fn already_covered(
    repo: &Path,
    candidate: &str,
    target_sha: &str,
    verified_tip: Option<&str>,
) -> Result<bool, IntegrateFailure> {
    if candidate == target_sha {
        return Ok(true);
    }
    let Some(verified) = verified_tip else {
        return Ok(false);
    };
    if candidate == verified {
        return Ok(true);
    }
    Ok(tree_of(repo, candidate)? == tree_of(repo, verified)?)
}

fn refused(error: CommandError) -> IntegrateFailure {
    IntegrateFailure::Refused {
        message: error.into_message(),
    }
}

fn refused_text(message: impl Into<String>) -> IntegrateFailure {
    IntegrateFailure::Refused {
        message: message.into(),
    }
}

pub(crate) fn is_ancestor(
    repo: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, IntegrateFailure> {
    if let Some(result) =
        crate::engine::gix_pool::is_ancestor(repo, ancestor, descendant).map_err(refused)?
    {
        return Ok(result);
    }
    let run = git_captured(repo, &["merge-base", "--is-ancestor", ancestor, descendant])
        .map_err(refused)?;
    match run.status_code {
        0 => Ok(true),
        1 => Ok(false),
        code => Err(refused_text(format!(
            "Could not tell whether {descendant} contains {ancestor} (git exit {code}): {}. Nothing was merged.",
            String::from_utf8_lossy(&run.stderr).trim()
        ))),
    }
}

fn merge_trees(
    repo: &Path,
    target_sha: &str,
    branch_sha: &str,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<MergeOutcome, IntegrateFailure> {
    let merge = HostCommand::git([
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        "-z",
    ])
    .oid(target_sha)
    .oid(branch_sha);
    gate(&merge.args()).map_err(refused)?;
    let run = without_lazy_fetch(|| git_captured(repo, &merge.args()))
        .map_err(refused)?
        .require_complete("git merge-tree")
        .map_err(|error| refused_text(error.message().to_string()))?;
    parse_merge_tree_output(
        &run.stdout,
        run.status_code,
        &String::from_utf8_lossy(&run.stderr),
    )
    .map_err(|error| match error {
        QuarantineError::Unsupported(reason) => IntegrateFailure::Unsupported { message: reason },
        other => refused_text(other.to_string()),
    })
}

pub(crate) fn tree_of(repo: &Path, oid: &str) -> Result<String, IntegrateFailure> {
    let spec = format!("{oid}^{{tree}}");
    let text = git_text(repo, &["rev-parse", "--verify", spec.as_str()]).map_err(refused)?;
    let tree = text.trim();
    if !is_full_oid(tree) {
        return Err(refused_text(format!(
            "{oid} has no tree this call can record. Nothing was merged."
        )));
    }
    Ok(tree.to_string())
}

fn commit_tree(
    repo: &Path,
    tree: &str,
    first_parent: &str,
    second_parent: Option<&str>,
    message: &str,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<String, IntegrateFailure> {
    let mut commit = HostCommand::git(["commit-tree"])
        .oid(tree)
        .word("-p")
        .oid(first_parent);
    if let Some(second) = second_parent {
        commit = commit.word("-p").oid(second);
    }
    let commit = commit.text_for("-m", message);
    gate(&commit.args()).map_err(refused)?;
    let text = git_text(repo, &commit.args()).map_err(refused)?;
    let oid = text.trim();
    if !is_full_oid(oid) {
        return Err(refused_text(format!(
            "commit-tree did not return a commit id ({oid}). Nothing was merged."
        )));
    }
    Ok(oid.to_string())
}

static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const MAX_VERIFIED_CANDIDATE_CACHE: usize = 256;

fn verified_candidates() -> &'static Mutex<VecDeque<(PathBuf, String)>> {
    static VERIFIED: OnceLock<Mutex<VecDeque<(PathBuf, String)>>> = OnceLock::new();
    VERIFIED.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn verified_repo_key(repo: &Path) -> PathBuf {
    resolve_git_common_dir(repo)
        .ok()
        .and_then(|p| p.canonicalize().ok())
        .or_else(|| repo.canonicalize().ok())
        .unwrap_or_else(|| repo.to_path_buf())
}

fn record_verified_candidate(repo: &Path, candidate: &str) {
    let key = (verified_repo_key(repo), candidate.to_string());
    let mut cache = verified_candidates()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !cache.contains(&key) {
        if cache.len() >= MAX_VERIFIED_CANDIDATE_CACHE {
            cache.pop_front();
        }
        cache.push_back(key);
    }
}

fn take_verified_candidate(repo: &Path, candidate: &str) -> bool {
    let key = (verified_repo_key(repo), candidate.to_string());
    let mut cache = verified_candidates()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(pos) = cache.iter().position(|entry| entry == &key) {
        cache.remove(pos);
        true
    } else {
        false
    }
}

/// Checks `candidate` out, detached, and runs `verify` before the target moves.
///
/// Reuses a `flock`-guarded pooled scratch worktree under
/// `<common>/gitpulse/verify-scratch/` seeded with CoW-cloned `node_modules`/
/// `target` caches and reset via `git clean -fdx -e target -e node_modules` +
/// `git read-tree --reset -u <candidate>`, falling back automatically to a
/// clean detached `temp_dir()` checkout when busy or when free disk is below
/// [`LOW_DISK_FLOOR`].
pub(crate) fn verify_in_scratch(
    repo: &Path,
    candidate: &str,
    verify: &mut CandidateVerifier<'_>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<(), IntegrateFailure> {
    verify_in_scratch_with_free_space(repo, candidate, Some(verify), gate, free_bytes).map(|_| ())
}

/// Why a scratch checkout used a cold detached `temp_dir()` instead of the
/// pooled, cache-seeded worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScratchFallback {
    /// Another process or lane holds `pool.lock`.
    PoolBusy,
    /// Free disk is below [`LOW_DISK_FLOOR`].
    LowDisk,
    /// The pool directory or the common git dir could not be used.
    PoolUnavailable,
    /// The pooled worktree could not be reset or added.
    PoolSetupFailed,
}

impl ScratchFallback {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::PoolBusy => "pool busy",
            Self::LowDisk => "low disk",
            Self::PoolUnavailable => "pool unavailable",
            Self::PoolSetupFailed => "pool setup failed",
        }
    }

    pub(crate) fn note(self) -> String {
        format!(
            "cold scratch fallback: {} (a detached temp_dir checkout was used instead of the pooled scratch worktree, so its target/node_modules caches were not reused)",
            self.reason()
        )
    }
}

/// What a scratch checkout did, beyond its verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScratchReport {
    /// `Some` when the pooled worktree was not used.
    pub fallback: Option<ScratchFallback>,
    /// `true` only when a verifier ran against the checkout and passed.
    /// A checkout with no verifier is not a verdict.
    pub verified: bool,
}

/// Default number of concurrent pooled scratch worktree slots under
/// `<common>/gitpulse/verify-scratch/`.
pub(crate) const DEFAULT_SCRATCH_POOL_CAPACITY: usize = 2;

/// Checks `candidate` out in scratch and, when `verify` is `Some`, runs it.
///
/// With `verify: None` the candidate is only checked out: nothing ran, so
/// the candidate is not recorded as verified and `ScratchReport::verified` is
/// `false`. Every fallback to a cold `temp_dir()` checkout is logged and
/// returned in the report.
pub(crate) fn verify_in_scratch_with_free_space(
    repo: &Path,
    candidate: &str,
    verify: Option<&mut CandidateVerifier<'_>>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    free_space: FreeSpace,
) -> Result<ScratchReport, IntegrateFailure> {
    verify_in_scratch_with_pool_capacity(repo, candidate, verify, gate, free_space, 1)
}

/// Checks `candidate` out in a bounded pool of up to `pool_capacity`
/// `flock`-guarded scratch worktrees under `<common>/gitpulse/verify-scratch/`,
/// gated by `free_space` against [`LOW_DISK_FLOOR`].
///
/// Slot 0 uses `pool.lock` / `worktree` (preserving backwards compatibility),
/// and additional slots `k >= 1` use `pool-{k}.lock` / `worktree-{k}`. When
/// all slots are busy or disk headroom is below [`LOW_DISK_FLOOR`], falls back
/// automatically to a clean detached `temp_dir()` checkout.
pub(crate) fn verify_in_scratch_with_pool_capacity(
    repo: &Path,
    candidate: &str,
    verify: Option<&mut CandidateVerifier<'_>>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    free_space: FreeSpace,
    pool_capacity: usize,
) -> Result<ScratchReport, IntegrateFailure> {
    verify_in_scratch_with_pool_capacity_and_alternates(
        repo,
        candidate,
        verify,
        gate,
        free_space,
        pool_capacity,
        None,
    )
}

/// Like [`verify_in_scratch_with_pool_capacity`], but appends
/// `alternate_objects` to `GIT_ALTERNATE_OBJECT_DIRECTORIES` for the scratch
/// worktree checkout commands so quarantined candidates can be verified
/// without migrating objects into `<common>/objects/pack/`.
pub(crate) fn verify_in_scratch_with_pool_capacity_and_alternates(
    repo: &Path,
    candidate: &str,
    verify: Option<&mut CandidateVerifier<'_>>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    free_space: FreeSpace,
    pool_capacity: usize,
    alternate_objects: Option<&Path>,
) -> Result<ScratchReport, IntegrateFailure> {
    // One directory is one alternate. Downstream the value is read as a path
    // list, so a directory holding the list separator would be split into
    // others; it is refused here instead, as it was before chained alternates.
    let alternates = alternate_objects
        .map(|dir| std::env::join_paths([dir]))
        .transpose()
        .map_err(|e| {
            refused_text(format!(
                "The quarantine directory cannot be handed to git as an alternate object directory ({e}), so {candidate} was not checked. Nothing was merged."
            ))
        })?;
    verify_in_scratch_with_slot_mode(
        repo,
        candidate,
        ScratchSlotMode::PoolCapacity(pool_capacity.max(1)),
        verify,
        gate,
        free_space,
        alternates.as_deref(),
    )
}

/// Checks `candidate` out in a numbered pooled scratch slot (`slot_index`) and
/// runs `verify` against it, optionally exposing a temporary quarantine object
/// directory (or platform-delimited list of chained quarantine directories)
/// via `GIT_ALTERNATE_OBJECT_DIRECTORIES` so speculative train candidates can
/// be verified before `pack_and_migrate()`.
///
/// Slot `0` uses the default `pool.lock` / `worktree` path; speculative train
/// slots (`slot_index >= 1`) use isolated `pool-slot-<n>.lock` /
/// `worktree-slot-<n>` directories so trailing speculative batches can verify
/// concurrently without evicting the front batch's pooled checkout. Still
/// respects [`LOW_DISK_FLOOR`] and falls back to a detached temp checkout if
/// the slot is busy or low on disk. Appends `alternate_objects` (when present)
/// to `GIT_ALTERNATE_OBJECT_DIRECTORIES` for the scratch worktree checkout
/// commands so quarantined speculative candidates can be verified before CAS
/// promotion.
pub(crate) fn verify_in_scratch_with_free_space_in_slot_and_alternates(
    repo: &Path,
    candidate: &str,
    slot_index: usize,
    verify: Option<&mut CandidateVerifier<'_>>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    free_space: FreeSpace,
    alternate_objects: Option<&std::ffi::OsStr>,
) -> Result<ScratchReport, IntegrateFailure> {
    verify_in_scratch_with_slot_mode(
        repo,
        candidate,
        ScratchSlotMode::FixedSlot(slot_index),
        verify,
        gate,
        free_space,
        alternate_objects,
    )
}

enum ScratchSlotMode {
    PoolCapacity(usize),
    FixedSlot(usize),
}

fn verify_in_scratch_with_slot_mode(
    repo: &Path,
    candidate: &str,
    mode: ScratchSlotMode,
    verify: Option<&mut CandidateVerifier<'_>>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    free_space: FreeSpace,
    alternate_objects: Option<&std::ffi::OsStr>,
) -> Result<ScratchReport, IntegrateFailure> {
    let Ok(common) = resolve_git_common_dir(repo) else {
        log::warn!("Cold scratch fallback (pool unavailable): the git common dir of {} could not be resolved", repo.display());
        return verify_in_detached_temp_dir(
            repo,
            candidate,
            verify,
            gate,
            ScratchFallback::PoolUnavailable,
            alternate_objects,
        );
    };
    let pool_root = common.join("gitpulse").join("verify-scratch");
    if let Err(err) = crate::fs_entry::ensure_private_dir(&pool_root) {
        log::warn!(
            "Cold scratch fallback (pool unavailable): pooled verify scratch dir {} unavailable ({err}); using temp_dir",
            pool_root.display()
        );
        return verify_in_detached_temp_dir(
            repo,
            candidate,
            verify,
            gate,
            ScratchFallback::PoolUnavailable,
            alternate_objects,
        );
    }

    if let Reading::Value(free) = crate::engine::cow_clone::read_free(free_space, &pool_root) {
        if free < LOW_DISK_FLOOR {
            log::warn!(
                "Cold scratch fallback (low disk): free disk ({free} B) is below LOW_DISK_FLOOR ({LOW_DISK_FLOOR} B); using detached temp_dir for verify_in_scratch"
            );
            return verify_in_detached_temp_dir(
                repo,
                candidate,
                verify,
                gate,
                ScratchFallback::LowDisk,
                alternate_objects,
            );
        }
    }

    let (pooled, _pool_guard) = match mode {
        ScratchSlotMode::PoolCapacity(capacity) => {
            let mut acquired: Option<(usize, PoolLockGuard)> = None;
            for slot in 0..capacity {
                let lock_path = if slot == 0 {
                    pool_root.join("pool.lock")
                } else {
                    pool_root.join(format!("pool-{slot}.lock"))
                };
                if let Some(guard) = try_acquire_pool_lock(&lock_path) {
                    acquired = Some((slot, guard));
                    break;
                }
            }
            let Some((slot, guard)) = acquired else {
                log::warn!(
                    "Cold scratch fallback (pool busy): all {capacity} scratch pool slot(s) under {} are held; using detached temp_dir for verify_in_scratch",
                    pool_root.display()
                );
                return verify_in_detached_temp_dir(
                    repo,
                    candidate,
                    verify,
                    gate,
                    ScratchFallback::PoolBusy,
                    alternate_objects,
                );
            };
            let pooled = if slot == 0 {
                pool_root.join("worktree")
            } else {
                pool_root.join(format!("worktree-{slot}"))
            };
            (pooled, guard)
        }
        ScratchSlotMode::FixedSlot(slot_index) => {
            let lock_path = if slot_index == 0 {
                pool_root.join("pool.lock")
            } else {
                pool_root.join(format!("pool-slot-{slot_index}.lock"))
            };
            let Some(guard) = try_acquire_pool_lock(&lock_path) else {
                log::warn!(
                    "Cold scratch fallback (pool busy): {} is held; using detached temp_dir for verify_in_scratch",
                    lock_path.display()
                );
                return verify_in_detached_temp_dir(
                    repo,
                    candidate,
                    verify,
                    gate,
                    ScratchFallback::PoolBusy,
                    alternate_objects,
                );
            };
            let pooled = if slot_index == 0 {
                pool_root.join("worktree")
            } else {
                pool_root.join(format!("worktree-slot-{slot_index}"))
            };
            (pooled, guard)
        }
    };
    let checkout_dir = match pooled.to_str() {
        Some(text) => PathBuf::from(plain_path_text(text)),
        None => pooled,
    };
    match prepare_pooled_worktree(
        repo,
        &common,
        &checkout_dir,
        candidate,
        gate,
        free_space,
        alternate_objects,
    ) {
        Ok(true) => {}
        Ok(false) => {
            drop(_pool_guard);
            log::warn!("Cold scratch fallback (pool setup failed): using detached temp_dir for verify_in_scratch");
            return verify_in_detached_temp_dir(
                repo,
                candidate,
                verify,
                gate,
                ScratchFallback::PoolSetupFailed,
                alternate_objects,
            );
        }
        Err(failure) => return Err(failure),
    }

    let Some(verify) = verify else {
        if alternate_objects.is_some() {
            reset_pooled_head_to_repo_head(repo, &common, &checkout_dir, gate);
        }
        return Ok(ScratchReport {
            fallback: None,
            verified: false,
        });
    };
    let verdict = verify_unchanged(&checkout_dir, candidate, verify, alternate_objects);
    if alternate_objects.is_some() {
        // Point the pooled worktree's detached HEAD back at a real commit in
        // the main ODB so dropping the temporary quarantine directory never
        // leaves a dangling HEAD reference.
        reset_pooled_head_to_repo_head(repo, &common, &checkout_dir, gate);
    }
    match verdict.map_err(refused)? {
        Ok(()) => {
            record_verified_candidate(repo, candidate);
            Ok(ScratchReport {
                fallback: None,
                verified: true,
            })
        }
        Err(why) => Err(IntegrateFailure::CandidateFailed {
            message: format!(
                "The candidate {candidate} for merging into the target failed verification ({why}). \
                 Nothing was merged."
            ),
            candidate: candidate.to_string(),
        }),
    }
}

fn reset_pooled_head_to_repo_head(
    repo: &Path,
    common: &Path,
    checkout_dir: &Path,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) {
    // What was just checked in there may have changed what the path leads to.
    if !is_pooled_worktree_valid(repo, common, checkout_dir) {
        log::warn!(
            "Pooled verify worktree {} is not the pool's own any more; its HEAD was left",
            checkout_dir.display()
        );
        return;
    }
    let Ok(repo_head) = git_text(repo, &["rev-parse", "--verify", "HEAD"]) else {
        return;
    };
    let head = repo_head.trim();
    if !is_full_oid(head) {
        return;
    }
    let update = HostCommand::git(["update-ref", "--no-deref", "HEAD"]).oid(head);
    if let Err(error) = update
        .args()
        .judged_in(checkout_dir, gate)
        .and_then(|judged| judged.run(git_text))
    {
        log::warn!("Pooled verify HEAD was not put back: {}", error.message());
    }
}

struct PoolLockGuard {
    file: std::fs::File,
}

impl Drop for PoolLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn try_acquire_pool_lock(lock_path: &Path) -> Option<PoolLockGuard> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(lock_path).ok()?;
    match file.try_lock() {
        Ok(()) => Some(PoolLockGuard { file }),
        Err(_) => None,
    }
}

/// Whether the pool's own worktree is at `checkout_dir`: a directory, not a link
/// to one, that this repository records under that very path. Everything run in
/// there resets and deletes files, and the code it was last used to check could
/// have put a link there.
fn is_pooled_worktree_valid(repo: &Path, common: &Path, checkout_dir: &Path) -> bool {
    if !std::fs::symlink_metadata(checkout_dir).is_ok_and(|found| found.is_dir())
        || !checkout_dir.join(".git").exists()
    {
        return false;
    }
    let Ok(wt_common) = resolve_git_common_dir(checkout_dir) else {
        return false;
    };
    let Ok(canon_wt) = wt_common.canonicalize() else {
        return false;
    };
    let Ok(canon_common) = common.canonicalize() else {
        return false;
    };
    if canon_wt != canon_common {
        return false;
    }
    let Ok(git_dir) = resolve_git_dir(checkout_dir) else {
        return false;
    };
    let recorded = checkout_dir.to_str().and_then(|path| {
        crate::engine::worktree::find_own_worktree_record(repo, path)
            .ok()
            .flatten()
    });
    if !recorded.is_some_and(|record| same_dir(&record, &git_dir)) {
        return false;
    }
    !git_dir.join("index.lock").exists()
}

fn same_dir(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn forget_pooled_record(repo: &Path, checkout_dir: &str) {
    if let Err(error) =
        crate::engine::worktree::remove_own_worktree_record(repo, &plain_path_text(checkout_dir))
    {
        log::info!(
            "Pooled verify worktree record not cleared: {}",
            error.message()
        );
    }
}

/// How often a `git worktree add` is tried that another one got in the way of.
const ADD_ATTEMPTS: u32 = 4;
/// What the other one needs to finish its record: it writes one short line.
const ADD_PAUSE: std::time::Duration = std::time::Duration::from_millis(25);

/// Runs `add`, a `git worktree add`, and tries again when another worktree was being
/// added at that moment.
///
/// Git looks through every worktree's record first and gives up at one whose `commondir`
/// is made and not yet written: "failed to read .git/worktrees/x/commondir: Success". It
/// has made nothing by then. Any other error is an answer, and so is this one when it
/// stays.
fn add_beside_others(
    mut add: impl FnMut() -> Result<String, CommandError>,
) -> Result<String, CommandError> {
    for _ in 1..ADD_ATTEMPTS {
        match add() {
            Err(error) if met_an_unfinished_record(error.message()) => {
                std::thread::sleep(ADD_PAUSE);
            }
            answer => return answer,
        }
    }
    add()
}

fn met_an_unfinished_record(message: &str) -> bool {
    message.lines().any(|line| {
        line.contains("failed to read ") && line.contains("worktrees") && line.contains("commondir")
    })
}

/// Returns `Ok(true)` if the pooled worktree is ready at `candidate`, `Ok(false)`
/// if pooled setup failed non-fatally and the caller should fall back to
/// `temp_dir()`, or `Err` on a `gate` refusal.
fn prepare_pooled_worktree(
    repo: &Path,
    common: &Path,
    checkout_dir: &Path,
    candidate: &str,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    free_space: FreeSpace,
    alternate_objects: Option<&std::ffi::OsStr>,
) -> Result<bool, IntegrateFailure> {
    let mut ready = false;
    if is_pooled_worktree_valid(repo, common, checkout_dir) {
        ready = reset_pooled_worktree(checkout_dir, candidate, gate, alternate_objects)?;
    }
    if !ready {
        // Of a link, this removes the link.
        if std::fs::symlink_metadata(checkout_dir).is_ok() {
            let _ = std::fs::remove_dir_all(checkout_dir);
        }
        let Some(path_str) = checkout_dir.to_str() else {
            return Ok(false);
        };
        // Its own stale record, which would stop the add. Never a prune, which
        // deletes the record of every worktree whose directory is away.
        forget_pooled_record(repo, path_str);
        let add = HostCommand::git(["worktree", "add", "--detach"])
            .path(path_str)
            .revision(candidate);
        gate(&add.args()).map_err(refused)?;
        let added = add_beside_others(|| {
            git_text_with_alternate_objects(repo, &add.args(), alternate_objects)
        });
        if let Err(err) = added {
            log::warn!(
                "Pooled verify worktree add failed at {} ({}); falling back to temp_dir",
                checkout_dir.display(),
                err.message()
            );
            let _ = std::fs::remove_dir_all(checkout_dir);
            forget_pooled_record(repo, path_str);
            return Ok(false);
        }
    }

    let selection = CacheSelection::for_new_worktree().with_free_space(free_space);
    match clone_ignored_caches(repo, checkout_dir, &selection) {
        Ok(report) => {
            if let Some(err) = report.error() {
                log::warn!("Pooled verify cache seed partial warning: {err}");
            }
        }
        Err(err) => {
            log::warn!(
                "Pooled verify cache seed skipped ({}); continuing without pre-seeded caches",
                err.message()
            );
        }
    }
    Ok(true)
}

fn reset_pooled_worktree(
    checkout_dir: &Path,
    candidate: &str,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    alternate_objects: Option<&std::ffi::OsStr>,
) -> Result<bool, IntegrateFailure> {
    let in_checkout =
        |dir: &Path, args: &[&str]| git_text_with_alternate_objects(dir, args, alternate_objects);
    let clean = HostCommand::git(["clean", "-fdx", "-e", "target", "-e", "node_modules"]);
    if let Err(err) = clean
        .args()
        .judged_in(checkout_dir, gate)
        .map_err(refused)?
        .run(in_checkout)
    {
        log::warn!(
            "Pooled verify clean failed ({}); recreating pooled worktree",
            err.message()
        );
        return Ok(false);
    }

    let read_tree = HostCommand::git(["read-tree", "--reset", "-u"]).oid(candidate);
    if let Err(err) = read_tree
        .args()
        .judged_in(checkout_dir, gate)
        .map_err(refused)?
        .run(in_checkout)
    {
        log::warn!(
            "Pooled verify read-tree failed ({}); recreating pooled worktree",
            err.message()
        );
        return Ok(false);
    }

    let update_head = HostCommand::git(["update-ref", "--no-deref", "HEAD"]).revision(candidate);
    if let Err(err) = update_head
        .args()
        .judged_in(checkout_dir, gate)
        .map_err(refused)?
        .run(in_checkout)
    {
        log::warn!(
            "Pooled verify HEAD update failed ({}); recreating pooled worktree",
            err.message()
        );
        return Ok(false);
    }

    // None of this reaches into a submodule, and what a check left there would pass for
    // how the next one found it.
    match differences(checkout_dir, candidate, alternate_objects) {
        Ok(changes) => Ok(!changes
            .iter()
            .any(|change| change.contains("\n+Subproject commit "))),
        Err(err) => {
            log::warn!(
                "Pooled verify checkout could not be read ({}); recreating it",
                err.message()
            );
            Ok(false)
        }
    }
}

/// Runs `verify` on `candidate`, checked out at `checkout`. A pass counts only while the
/// candidate is still what is there: a step that rewrites a tracked file, or commits,
/// has the later ones pass on text that does not land. New files are no part of it.
///
/// The outer error is a checkout that could not be read, which says nothing about the
/// candidate.
fn verify_unchanged(
    checkout: &Path,
    candidate: &str,
    verify: &mut CandidateVerifier<'_>,
    alternate_objects: Option<&std::ffi::OsStr>,
) -> Result<Result<(), String>, CommandError> {
    let unread = |e: CommandError| {
        e.wrap(|e| {
            format!("The checkout of {candidate} could not be read, so nothing was merged: {e}")
        })
    };
    let differences = || differences(checkout, candidate, alternate_objects).map_err(unread);
    // Some can be there from the start: a file that a checkout filter rewrites.
    let before = differences()?;
    if let Err(why) = verify(checkout, candidate) {
        return Ok(Err(why));
    }
    let after = differences()?;
    let files: Vec<String> = after
        .iter()
        .filter(|change| !before.contains(*change))
        .filter(|change| !is_as_checked_out(checkout, candidate, change, alternate_objects))
        .map(|change| changed_path(change))
        .collect();
    if !files.is_empty() {
        let more = match files.len().saturating_sub(5) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        return Ok(Err(format!(
            "the check changed files that the repository tracks, so it did not pass on what \
             would be merged: {}{more}",
            files[..files.len().min(5)].join(", ")
        )));
    }
    let head = git_text_with_alternate_objects(checkout, &["rev-parse", "HEAD"], alternate_objects)
        .map_err(unread)?;
    if head.trim() != candidate {
        return Ok(Err(
            "the check moved HEAD, so it did not pass on what would be merged".into(),
        ));
    }
    Ok(Ok(()))
}

/// How the tracked files at `checkout` differ from `candidate`, one part per file.
pub(super) fn differences(
    checkout: &Path,
    candidate: &str,
    alternate_objects: Option<&std::ffi::OsStr>,
) -> Result<std::collections::HashSet<String>, CommandError> {
    git_text_with_alternate_objects(
        checkout,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--full-index",
            "--submodule=short",
            // Over a setting that hides a moved submodule. A build in one is no change.
            "--ignore-submodules=untracked",
            "--src-prefix=",
            "--dst-prefix=",
            // Over a `diff.orderFile`, which need not exist in this checkout.
            "-O/dev/null",
            candidate,
            "--",
        ],
        alternate_objects,
    )
    .map(|text| per_file(&text))
}

/// Whether the file of `change` holds the very bytes a checkout of `candidate` writes.
/// Git compares a file with its commit only once its times have changed, so one that a
/// checkout filter rewrites can first show up when a step writes it again unchanged.
pub(super) fn is_as_checked_out(
    checkout: &Path,
    candidate: &str,
    change: &str,
    alternate_objects: Option<&std::ffi::OsStr>,
) -> bool {
    let path = changed_path(change);
    let file = checkout.join(&path);
    if change.contains("\nold mode ")
        || !std::fs::symlink_metadata(&file).is_ok_and(|found| found.is_file())
    {
        return false;
    }
    let object = format!("{candidate}:{path}");
    let written = git_captured_with_alternate_objects(
        checkout,
        &["cat-file", "--filters", &object],
        alternate_objects,
    )
    .and_then(|run| run.require_complete("git cat-file"));
    matches!((written, std::fs::read(&file)),
        (Ok(run), Ok(bytes)) if run.success && run.stdout == bytes)
}

/// The parts of a `git diff`, one per file, without those that only say a file was touched.
fn per_file(diff: &str) -> std::collections::HashSet<String> {
    format!("\n{diff}")
        .split("\ndiff --git ")
        .map(str::trim_end)
        .filter(|change| change.contains('\n'))
        .map(str::to_string)
        .collect()
}

/// The path a part of [`per_file`] is about: without prefixes the header names it twice,
/// in quotes where the name has a character that Git escapes.
fn changed_path(change: &str) -> String {
    let header = change.lines().next().unwrap_or_default();
    let path = header.get(..header.len() / 2).unwrap_or(header);
    crate::engine::git_reader::unquote_c_style(path).unwrap_or_else(|| path.to_string())
}

fn verify_in_detached_temp_dir(
    repo: &Path,
    candidate: &str,
    verify: Option<&mut CandidateVerifier<'_>>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    fallback: ScratchFallback,
    alternate_objects: Option<&std::ffi::OsStr>,
) -> Result<ScratchReport, IntegrateFailure> {
    let scratch = std::env::temp_dir().join(format!(
        "gitpulse-candidate-{}-{}",
        std::process::id(),
        SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    if scratch.exists() {
        return Err(refused_text(format!(
            "The scratch checkout {} already exists, so {} was not checked. Nothing was merged.",
            scratch.display(),
            candidate
        )));
    }
    let path = scratch.to_str().ok_or_else(|| {
        refused_text(
            "The scratch checkout path is not UTF-8, so the candidate was not checked. Nothing was merged.",
        )
    })?;
    let add = HostCommand::git(["worktree", "add", "--detach"])
        .path(path)
        .revision(candidate);
    gate(&add.args()).map_err(refused)?;
    let absent = Absent::at(path);
    add_beside_others(|| git_text_with_alternate_objects(repo, &add.args(), alternate_objects))
        .map_err(refused)?;
    let made = absent.and_then(Absent::created);

    let ran = verify.is_some();
    let verdict = match verify {
        Some(verify) => verify_unchanged(Path::new(path), candidate, verify, alternate_objects),
        None => Ok(Ok(())),
    };

    let removed = match &made {
        Some(made) => made.remove(
            gate,
            || Ok(()),
            |remove| git_text_with_alternate_objects(repo, &remove.args(), alternate_objects),
        ),
        None => Err(CommandError::plain(
            "something else was at that path, so it was left alone",
        )),
    };
    let leftover = match &removed {
        Err(error) => format!(
            " The scratch worktree at {path} could not be removed: {}.",
            error.message()
        ),
        Ok(_) => String::new(),
    };
    let verdict =
        verdict.map_err(|error| refused_text(format!("{}.{leftover}", error.into_message())))?;
    match verdict {
        Err(why) => Err(IntegrateFailure::CandidateFailed {
            message: format!(
                "The candidate {candidate} for merging into the target failed verification ({why}). \
                 Nothing was merged.{leftover}"
            ),
            candidate: candidate.to_string(),
        }),
        Ok(()) => match removed {
            Ok(_) => {
                if ran {
                    record_verified_candidate(repo, candidate);
                }
                Ok(ScratchReport {
                    fallback: Some(fallback),
                    verified: ran,
                })
            }
            Err(_) => Err(refused_text(format!(
                "The candidate {candidate} was verified, but its scratch worktree could not be removed.{leftover} Nothing was merged."
            ))),
        },
    }
}

fn conflict_message(branch: &str, target: &str, paths: &[String], total: usize) -> String {
    let shown: Vec<&str> = paths.iter().take(5).map(String::as_str).collect();
    let more = if total > shown.len() {
        format!(" and {} more", total - shown.len())
    } else {
        String::new()
    };
    format!(
        "Merging {branch} into {target} conflicted in {total} file(s): {}{more}. \
         Nothing was merged and no worktree was changed.",
        shown.join(", ")
    )
}

/// The hook events `git commit` and `git merge` run for the commit this
/// integration records, any of which can abort it, and `commit-tree` runs none.
const COMMIT_HOOKS: [&str; 4] = [
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
];

/// The commit hooks that are active for `repo`, as git 2.54 would run them.
/// [`active_commit_hooks_with`] with this git's own `hook list` support.
pub(crate) fn active_commit_hooks(
    repo: &Path,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<Vec<String>, CommandError> {
    active_commit_hooks_with(repo, git_supports(HOOK_LIST), gate)
}

/// The names in [`COMMIT_HOOKS`] that are active for `repo`. Two sources, both
/// fail closed:
/// - the hooks directory git would use (`core.hooksPath` respected): a regular
///   file with an executable bit. A directory that cannot be read is an error,
///   not "none";
/// - `git hook list <event>` when `hook_list` is set (git 2.54+), which also
///   reports hooks defined in configuration with no file anywhere. Exit 0 lists
///   hooks, exit 1 with "no hooks found" is none, and anything else (a failed
///   run, another exit code) counts as hooks present.
///
/// Below 2.54 there are no config hooks, so the directory is the whole answer.
pub(crate) fn active_commit_hooks_with(
    repo: &Path,
    hook_list: bool,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<Vec<String>, CommandError> {
    let spelled = git_text(repo, &["rev-parse", "--git-path", "hooks"])?;
    let dir = repo.join(spelled.trim());
    let mut active: Vec<String> = Vec::new();
    for name in COMMIT_HOOKS {
        match std::fs::metadata(dir.join(name)) {
            Ok(meta) if meta.is_file() && is_executable(&meta) => active.push(name.to_string()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(CommandError::plain(format!(
                    "The hook {name} in {} could not be checked ({error}), so nothing was merged.",
                    dir.display()
                )))
            }
        }
        if hook_list {
            if let Some(found) = listed_hook(repo, name, gate)? {
                if !active.iter().any(|seen| seen.starts_with(name)) {
                    active.push(found);
                }
            }
        }
    }
    Ok(active)
}

/// `git hook list <event>` in `repo`: the event (with the reason, when git
/// could not say) if anything may run for it, `None` when git says there is
/// nothing.
fn listed_hook(
    repo: &Path,
    event: &str,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<Option<String>, CommandError> {
    let list = HostCommand::git(["hook", "list"]).reference(event);
    gate(&list.args())?;
    let run = match git_captured(repo, &list.args()) {
        Ok(run) => run,
        Err(error) => {
            return Ok(Some(format!(
                "{event} (git hook list could not run: {})",
                error.message()
            )))
        }
    };
    Ok(classify_hook_list(
        event,
        run.status_code,
        &String::from_utf8_lossy(&run.stderr),
    ))
}

/// What `git hook list <event>` said: exit 0 lists hooks, exit 1 with "no hooks
/// found" is none, anything else is hooks that may run (fail closed).
pub(crate) fn classify_hook_list(event: &str, status: i32, stderr: &str) -> Option<String> {
    match status {
        0 => Some(event.to_string()),
        1 if stderr.contains("no hooks found") => None,
        code => Some(format!(
            "{event} (git hook list exited {code}: {})",
            stderr.trim()
        )),
    }
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &std::fs::Metadata) -> bool {
    true
}

/// What the panel says when it merged in the checkout because the object
/// database would have skipped these hooks.
pub(crate) fn hooks_fallback_note(hooks: &[String]) -> String {
    format!(
        "This repository has active {} hook(s), which an object-database commit would skip, \
         so this lane was merged in the checkout.",
        hooks.join(", ")
    )
}

/// What the wave says when it will not skip those hooks. Nothing was merged.
pub(crate) fn hooks_refusal_message(hooks: &[String]) -> String {
    format!(
        "This repository has active {} hook(s), which the object-database commit would skip. \
         The wave will not land a commit behind them. Nothing was merged.",
        hooks.join(", ")
    )
}

fn no_checkout_note(target: &str) -> String {
    format!(
        "{CHECKOUT_NOT_ADVANCED}: no checkout has {target} checked out, so no files were changed."
    )
}

struct IncomingEntry {
    old_mode: String,
    new_mode: String,
    path: String,
}

fn held(reason: HeldReason, target: &str, shown: &str, why: &str) -> IntegrateFailure {
    IntegrateFailure::Held {
        reason,
        message: format!(
            "{target} is checked out in {shown}, which {why}. Moving {target} would change \
             that checkout underneath whoever is using it, so nothing was merged and nothing \
             was moved."
        ),
        path: Some(shown.to_string()),
    }
}

fn incoming_changes(
    repo: &Path,
    old_tree: &str,
    new_tree: &str,
) -> Result<(Vec<IncomingEntry>, bool), IntegrateFailure> {
    let run = git_captured(
        repo,
        &[
            "diff-tree",
            "-r",
            "--no-renames",
            // Submodules are listed whatever `.gitmodules` says.
            "--ignore-submodules=none",
            "--raw",
            "-z",
            old_tree,
            new_tree,
        ],
    )
    .map_err(refused)?
    .require_complete("git diff-tree")
    .map_err(refused)?;
    if run.status_code != 0 {
        return Err(refused_text(format!(
            "Could not inspect incoming tree diff ({} -> {}, git exit {}): {}. Nothing was merged.",
            old_tree,
            new_tree,
            run.status_code,
            String::from_utf8_lossy(&run.stderr).trim()
        )));
    }
    parse_diff_tree_raw_z(&run.stdout)
}

fn parse_diff_tree_raw_z(bytes: &[u8]) -> Result<(Vec<IncomingEntry>, bool), IntegrateFailure> {
    if bytes.is_empty() {
        return Ok((Vec::new(), false));
    }
    let mut entries = Vec::new();
    let mut touches_gitlink = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(meta_rel_end) = bytes[i..].iter().position(|&b| b == 0) else {
            return Err(refused_text(
                "git diff-tree returned a truncated raw entry; refusing to advance checkouts.",
            ));
        };
        let meta = std::str::from_utf8(&bytes[i..i + meta_rel_end]).map_err(|_| {
            refused_text("git diff-tree returned non-UTF-8 metadata; refusing to advance.")
        })?;
        i += meta_rel_end + 1;

        let Some(rest) = meta.strip_prefix(':') else {
            return Err(refused_text(format!(
                "Unexpected git diff-tree raw header '{meta}'; refusing to advance."
            )));
        };
        let parts: Vec<&str> = rest.split_ascii_whitespace().collect();
        if parts.len() != 5 {
            return Err(refused_text(format!(
                "Unexpected git diff-tree raw fields in '{meta}'; refusing to advance."
            )));
        }
        let (old_mode, new_mode, status) = (parts[0], parts[1], parts[4]);
        if !matches!(status, "A" | "M" | "D" | "T") {
            return Err(refused_text(format!(
                "Unexpected git diff-tree status '{status}'; refusing to advance."
            )));
        }

        let Some(path_rel_end) = bytes[i..].iter().position(|&b| b == 0) else {
            return Err(refused_text(
                "git diff-tree returned a truncated path entry; refusing to advance.",
            ));
        };
        let path = std::str::from_utf8(&bytes[i..i + path_rel_end]).map_err(|_| {
            refused_text(
                "Incoming change has a non-UTF-8 path; refusing to advance dirty checkouts.",
            )
        })?;
        i += path_rel_end + 1;

        if path.is_empty()
            || path.starts_with('/')
            || path.ends_with('/')
            || path
                .split('/')
                .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        {
            return Err(refused_text(format!(
                "Incoming change path '{path}' is unsafe; refusing to advance."
            )));
        }
        if old_mode == "160000" || new_mode == "160000" {
            touches_gitlink = true;
        }
        entries.push(IncomingEntry {
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            path: path.to_string(),
        });
    }
    Ok((entries, touches_gitlink))
}

fn holder_ignores_case(holder: &Path) -> Result<bool, IntegrateFailure> {
    let platform_ci = cfg!(any(target_os = "macos", target_os = "windows"));
    let shown = holder.display().to_string();
    let run =
        git_captured(holder, &["config", "--bool", "--get", "core.ignorecase"]).map_err(|e| {
            held(
                HeldReason::CheckoutUnreadable,
                "target",
                &shown,
                &format!("could not read core.ignorecase ({})", e.message()),
            )
        })?;
    match run.status_code {
        0 => Ok(platform_ci
            || String::from_utf8_lossy(&run.stdout)
                .trim()
                .eq_ignore_ascii_case("true")),
        1 => Ok(platform_ci),
        code => Err(held(
            HeldReason::CheckoutUnreadable,
            "target",
            &shown,
            &format!(
                "could not read core.ignorecase (git exit {code}: {})",
                String::from_utf8_lossy(&run.stderr).trim()
            ),
        )),
    }
}

fn normalize_rel_path(raw: &str, ignore_case: bool) -> Option<String> {
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    if ignore_case {
        Some(trimmed.to_ascii_lowercase())
    } else {
        Some(trimmed.to_string())
    }
}

fn paths_overlap(a: &str, b: &str) -> bool {
    a == b
        || (a.len() > b.len() && a.as_bytes()[b.len()] == b'/' && a.starts_with(b))
        || (b.len() > a.len() && b.as_bytes()[a.len()] == b'/' && b.starts_with(a))
}

fn mode_file_type(mode: &str) -> &str {
    mode.get(..3).unwrap_or(mode)
}

fn has_symlink_ancestor(root: &Path, rel_path: &str) -> Result<bool, std::io::Error> {
    let mut parts = rel_path.split('/').peekable();
    let mut cur = root.to_path_buf();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        cur.push(part);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(true),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        }
    }
    Ok(false)
}

/// Validates every checkout holding `target` against the 5 disjoint-dirty guards.
/// Clean holders and strictly disjoint dirty holders pass; anything unsafe or
/// unreadable fails closed before `refs/heads/<target>` moves.
fn refuse_unsafe_holders(
    repo: &Path,
    target: &str,
    old_tree: &str,
    new_tree: &str,
    checkout: &CheckoutTouch,
) -> Result<(), IntegrateFailure> {
    if checkout.holders.is_empty() {
        return Ok(());
    }
    for holder in &checkout.holders {
        let shown = holder.path.display().to_string();
        match &holder.problem {
            None | Some(HolderProblem::Dirty) => {}
            Some(HolderProblem::IndexLocked) => {
                return Err(held(
                    HeldReason::CheckoutLocked,
                    target,
                    &shown,
                    "has its index.lock held",
                ));
            }
            Some(HolderProblem::Unreadable(why)) => {
                return Err(held(
                    HeldReason::CheckoutUnreadable,
                    target,
                    &shown,
                    &format!("could not be checked ({why})"),
                ));
            }
        }
    }

    let (incoming, touches_gitlink) = incoming_changes(repo, old_tree, new_tree)?;

    for holder in &checkout.holders {
        let shown = holder.path.display().to_string();

        // Guard 2: index.lock, parked operation, and unmerged entries on EVERY holder.
        let git_dir = resolve_git_dir(&holder.path).map_err(|e| {
            held(
                HeldReason::CheckoutUnreadable,
                target,
                &shown,
                &format!("could not be checked ({})", e.message()),
            )
        })?;
        match std::fs::symlink_metadata(git_dir.join("index.lock")) {
            Ok(_) => {
                return Err(held(
                    HeldReason::CheckoutLocked,
                    target,
                    &shown,
                    "has its index.lock held",
                ));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(held(
                    HeldReason::CheckoutUnreadable,
                    target,
                    &shown,
                    &format!("could not check index.lock ({err})"),
                ));
            }
        }
        match crate::engine::repo_op::detect_kind(&holder.path) {
            Ok(None) => {}
            Ok(Some(kind)) => {
                return Err(held(
                    HeldReason::CheckoutDirty,
                    target,
                    &shown,
                    &format!("has a {} in progress", kind.label()),
                ));
            }
            Err(err) => {
                return Err(held(
                    HeldReason::CheckoutUnreadable,
                    target,
                    &shown,
                    &format!("could not check for a parked operation ({})", err.message()),
                ));
            }
        }
        match crate::engine::repo_op::conflicted_paths(&holder.path) {
            Ok((_, 0)) => {}
            Ok((_, total)) => {
                return Err(held(
                    HeldReason::CheckoutDirty,
                    target,
                    &shown,
                    &format!("has {total} unmerged file(s)"),
                ));
            }
            Err(err) => {
                return Err(held(
                    HeldReason::CheckoutUnreadable,
                    target,
                    &shown,
                    &format!("could not check unmerged files ({})", err.message()),
                ));
            }
        }

        // Guard 3: untruncated dirty path scan on each holder.
        let holder_str = holder.path.to_str().ok_or_else(|| {
            held(
                HeldReason::CheckoutUnreadable,
                target,
                &shown,
                "could not be checked (its path is not UTF-8)",
            )
        })?;
        let (dirty_paths, truncated) = match crate::engine::worktree::user_changed_paths(holder_str)
        {
            Ok(res) => res,
            Err(err) if err.message().contains("exceeded scan cap") => {
                return Err(held(
                    HeldReason::CheckoutDirty,
                    target,
                    &shown,
                    "has too many uncommitted files to verify disjointness",
                ));
            }
            Err(err) => {
                return Err(held(
                    HeldReason::CheckoutUnreadable,
                    target,
                    &shown,
                    &format!("could not be checked ({})", err.message()),
                ));
            }
        };
        if truncated {
            return Err(held(
                HeldReason::CheckoutDirty,
                target,
                &shown,
                "has too many uncommitted files to verify disjointness (scan truncated)",
            ));
        }

        // Guards 1 & 4: when the holder has uncommitted files, enforce submodule
        // refusal and path/prefix-ancestry disjointness (case-folded when needed).
        if !dirty_paths.is_empty() {
            if touches_gitlink {
                return Err(held(
                    HeldReason::CheckoutDirty,
                    target,
                    &shown,
                    "has uncommitted files and the merge updates a submodule (160000)",
                ));
            }
            let ignore_case = holder_ignores_case(&holder.path)?;
            if ignore_case
                && (dirty_paths.iter().any(|p| !p.is_ascii())
                    || incoming.iter().any(|e| !e.path.is_ascii()))
            {
                return Err(held(
                    HeldReason::CheckoutDirty,
                    target,
                    &shown,
                    "has uncommitted files with non-ASCII paths on a case-insensitive filesystem",
                ));
            }
            let mut norm_incoming = Vec::with_capacity(incoming.len());
            for entry in &incoming {
                let Some(norm) = normalize_rel_path(&entry.path, ignore_case) else {
                    return Err(held(
                        HeldReason::CheckoutDirty,
                        target,
                        &shown,
                        "has uncommitted files and an incoming path cannot be normalized",
                    ));
                };
                norm_incoming.push(norm);
            }
            for raw_dirty in &dirty_paths {
                let Some(norm_dirty) = normalize_rel_path(raw_dirty, ignore_case) else {
                    return Err(held(
                        HeldReason::CheckoutDirty,
                        target,
                        &shown,
                        "has uncommitted files with an unsafe path",
                    ));
                };
                if let Some(clash) = norm_incoming
                    .iter()
                    .find(|inc| paths_overlap(inc, &norm_dirty))
                {
                    return Err(held(
                        HeldReason::CheckoutDirty,
                        target,
                        &shown,
                        &format!(
                            "has uncommitted files overlapping incoming change '{clash}' ({raw_dirty})"
                        ),
                    ));
                }
            }
        }

        // Guard 5: incoming added or mode-type-changed paths must not exist on disk
        // (catches APFS case collisions with staged files and gitignored files).
        for entry in &incoming {
            let is_added = entry.old_mode == "000000";
            let is_type_change = !is_added
                && entry.new_mode != "000000"
                && mode_file_type(&entry.old_mode) != mode_file_type(&entry.new_mode);
            if !is_added && !(is_type_change && !dirty_paths.is_empty()) {
                continue;
            }
            match has_symlink_ancestor(&holder.path, &entry.path) {
                Ok(false) => {}
                Ok(true) => {
                    return Err(held(
                        HeldReason::CheckoutDirty,
                        target,
                        &shown,
                        &format!(
                            "has a symlinked parent directory for incoming path '{}'",
                            entry.path
                        ),
                    ));
                }
                Err(err) => {
                    return Err(held(
                        HeldReason::CheckoutDirty,
                        target,
                        &shown,
                        &format!("could not inspect parent path for '{}' ({err})", entry.path),
                    ));
                }
            }
            match std::fs::symlink_metadata(holder.path.join(&entry.path)) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_) => {
                    return Err(held(
                        HeldReason::CheckoutDirty,
                        target,
                        &shown,
                        &format!(
                            "already has '{}' on disk (uncommitted, staged, or gitignored)",
                            entry.path
                        ),
                    ));
                }
                Err(err) => {
                    return Err(held(
                        HeldReason::CheckoutDirty,
                        target,
                        &shown,
                        &format!(
                            "could not verify path '{}' is absent on disk ({err})",
                            entry.path
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The line that brings a checkout's index and files from one tree to another.
fn read_tree(from_tree: &str, to_tree: &str) -> HostCommand {
    HostCommand::git(["read-tree", "-m", "-u"])
        .oid(from_tree)
        .oid(to_tree)
}

/// One checkout's move from one tree to another, allowed and not yet made. The
/// index is refreshed first, so a file whose bytes are unchanged but whose
/// mtime moved (an editor save) is not mistaken for a local edit.
pub(super) struct Move<'a> {
    refresh: Allowed<'a>,
    read: Allowed<'a>,
}

impl<'a> Move<'a> {
    pub(super) fn judged(
        path: &'a Path,
        refresh: &'a HostCommand,
        read: &'a HostCommand,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<Self, CommandError> {
        Ok(Self {
            refresh: refresh.args().judged_in(path, gate)?,
            read: read.args().judged_in(path, gate)?,
        })
    }

    pub(super) fn run(self) -> Result<(), CommandError> {
        self.refresh.run(git_text)?;
        self.read.run(git_text).map(drop)
    }
}

/// A checkout with the target, and its moves: with the target
/// and back again.
struct Follower<'a> {
    holder: &'a CheckoutHolder,
    ahead: Move<'a>,
    behind: Move<'a>,
}

/// SHA-256 of the raw staged index diff against `old_tree` (`git diff-index --cached --raw -z <old_tree>`).
/// Preserves pre-existing staged edits across disjoint-dirty advance and rollback.
fn cached_index_digest(path: &Path, old_tree: &str) -> Result<[u8; 32], CommandError> {
    let run = git_captured(path, &["diff-index", "--cached", "--raw", "-z", old_tree])?
        .require_complete("git diff-index")?;
    if run.status_code != 0 {
        return Err(CommandError::plain(format!(
            "git diff-index --cached --raw -z {old_tree} exited {}: {}",
            run.status_code,
            String::from_utf8_lossy(&run.stderr).trim()
        )));
    }
    Ok(Sha256::digest(&run.stdout).into())
}

/// Puts back what a checkout that could not follow left half done: the
/// checkouts already moved go back via reverse `read-tree -m -u` (never
/// `--reset`), then the ref returns to `target_sha` (a compare-and-swap from
/// the candidate, so a ref somebody else has since moved is left alone), and
/// `failed` (plus any rolled-back holder) is verified against its
/// `pre_cached_digest` against `old_tree`. All of it was allowed before the ref
/// moved, so nobody is asked here and nobody can refuse.
#[allow(clippy::too_many_arguments)]
fn restore_after_failed_advance(
    repo: &Path,
    target: &str,
    target_sha: &str,
    back: &HostCommand,
    failed: &CheckoutHolder,
    failed_pre_digest: [u8; 32],
    advanced: Vec<(&CheckoutHolder, Move<'_>, [u8; 32])>,
    old_tree: &str,
    why: &CommandError,
) -> String {
    let mut unresolved: Vec<String> = Vec::new();
    for (holder, behind, pre_digest) in advanced.into_iter().rev() {
        match behind.run() {
            Err(error) => {
                unresolved.push(format!(
                    "{} could not be moved back ({})",
                    holder.path.display(),
                    error.message()
                ));
            }
            Ok(()) => match cached_index_digest(&holder.path, old_tree) {
                Ok(digest) if digest == pre_digest => {}
                Ok(_) => unresolved.push(format!(
                    "the staged index of {} changed during rollback",
                    holder.path.display()
                )),
                Err(error) => unresolved.push(format!(
                    "the staged index of {} could not be verified ({})",
                    holder.path.display(),
                    error.message()
                )),
            },
        }
    }
    if let Err(error) = git_text(repo, &back.args()) {
        unresolved.push(format!(
            "refs/heads/{target} could not be put back at {target_sha} ({})",
            error.message()
        ));
    }
    match cached_index_digest(&failed.path, old_tree) {
        Ok(digest) if digest == failed_pre_digest => {}
        Ok(_) => unresolved.push(format!(
            "the staged index of {} no longer matches its pre-merge state",
            failed.path.display()
        )),
        Err(error) => unresolved.push(format!(
            "the staged index of {} could not be verified ({})",
            failed.path.display(),
            error.message()
        )),
    }
    let shown = failed.path.display();
    if unresolved.is_empty() {
        format!(
            "The checkout {shown} could not be updated to the new {target} ({}), so {target} was \
             put back at {target_sha} and nothing was merged.",
            why.message()
        )
    } else {
        format!(
            "The checkout {shown} could not be updated to the new {target} ({}), and the \
             restore was incomplete: {}. Run `git status` in each checkout named here before \
             doing anything else; the lane was kept.",
            why.message(),
            unresolved.join("; ")
        )
    }
}

/// Lists every checkout holding `target` (main or linked worktree) with its
/// cleanliness status, for callers inside `engine` (e.g. `land_queue`).
pub(crate) fn checkout_holders_for_target(
    repo: &Path,
    target: &str,
) -> Result<CheckoutTouch, IntegrateFailure> {
    let entries = crate::engine::worktree::read_worktree_entries(repo).map_err(|e| {
        refused_text(format!(
            "The worktrees that have {target} checked out could not be listed ({}), so nothing was merged.",
            e.message()
        ))
    })?;
    let mut holders = Vec::new();
    for entry in entries
        .iter()
        .filter(|entry| entry.branch.as_deref() == Some(target))
    {
        let path = PathBuf::from(&entry.path);
        let problem = if entry.is_prunable || !path.is_dir() {
            Some(HolderProblem::Unreadable(MISSING_DIRECTORY.into()))
        } else {
            match resolve_git_dir(&path) {
                Ok(git_dir) => {
                    if std::fs::symlink_metadata(git_dir.join("index.lock")).is_ok() {
                        Some(HolderProblem::IndexLocked)
                    } else if let Some(text) = path.to_str() {
                        match crate::engine::worktree::user_changed_paths(text) {
                            Ok((paths, _)) if paths.is_empty() => None,
                            Ok(_) => Some(HolderProblem::Dirty),
                            Err(err) => Some(HolderProblem::Unreadable(err.into_message())),
                        }
                    } else {
                        Some(HolderProblem::Unreadable("its path is not UTF-8".into()))
                    }
                }
                Err(err) => Some(HolderProblem::Unreadable(err.into_message())),
            }
        };
        holders.push(CheckoutHolder { path, problem });
    }
    Ok(CheckoutTouch { holders })
}

/// What happens between the branch's move and a checkout's. Nothing, except in a
/// test: nobody is asked there any more, so a test has no other way in.
pub(crate) mod following {
    use super::CommandError;

    #[cfg(not(test))]
    pub(super) fn step(_at: usize) -> Result<(), CommandError> {
        Ok(())
    }

    #[cfg(test)]
    type Step = Box<dyn FnMut(usize) -> Result<(), CommandError>>;

    #[cfg(test)]
    thread_local! {
        static STEP: std::cell::RefCell<Option<Step>> = const { std::cell::RefCell::new(None) };
    }

    #[cfg(test)]
    pub(super) fn step(at: usize) -> Result<(), CommandError> {
        STEP.with(|step| step.borrow_mut().as_mut().map_or(Ok(()), |step| step(at)))
    }

    /// Ends with the test that asked for it.
    #[cfg(test)]
    #[must_use]
    pub(crate) struct Injected;

    #[cfg(test)]
    impl Drop for Injected {
        fn drop(&mut self) {
            STEP.with(|step| step.borrow_mut().take());
        }
    }

    /// Calls `step` before each checkout of this thread's landings follows, with
    /// its number. An error is that checkout's.
    #[cfg(test)]
    pub(crate) fn inject(
        step: impl FnMut(usize) -> Result<(), CommandError> + 'static,
    ) -> Injected {
        STEP.with(|slot| *slot.borrow_mut() = Some(Box::new(step)));
        Injected
    }

    /// Checkout number `fails` cannot follow.
    #[cfg(test)]
    pub(crate) fn fail_at(fails: usize, why: &'static str) -> Injected {
        inject(move |at| {
            if at == fails {
                Err(CommandError::plain(why))
            } else {
                Ok(())
            }
        })
    }
}

/// How a landing that lost the race for the target begins. A caller that may
/// try again goes by it; a refused command is not that.
pub(crate) fn target_changed(target: &str) -> String {
    format!("{target} changed while")
}

/// Moves the target ref, then every checkout that has it.
///
/// Before anything moves, each checkout with the target must pass the
/// disjoint-dirty and safety guards; one that does not refuses the integration
/// with a typed reason naming it. Nothing is detached: a live session keeps its
/// HEAD. The ref moves by compare-and-swap, then each checkout's index and
/// files follow with `read-tree -m -u` (not a merge: the CAS has already
/// refused a target that moved). If one cannot follow, the others and the ref
/// are put back and the failure says what could not be, so HEAD, index and
/// files never silently disagree. Every command for that, there and back, is
/// judged before the first one runs: a gate that stops answering in the middle
/// cannot leave the target moved and its checkouts behind.
///
/// When `candidate` recently passed [`verify_in_scratch`], best-effort
/// advances `refs/gitpulse/green/<target>` after landing without ever failing
/// the already-landed merge on a non-fatal green-ref error.
pub(crate) fn land(
    repo: &Path,
    branch: &str,
    target: &str,
    target_sha: &str,
    candidate: &str,
    checkout: &CheckoutTouch,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<ObjectLanded, IntegrateFailure> {
    let verified = take_verified_candidate(repo, candidate);
    land_verified(
        repo, branch, target, target_sha, candidate, checkout, verified, gate,
    )
}

/// Like [`land`], with explicit `verified` flag indicating whether `candidate`
/// passed verification and should best-effort advance `refs/gitpulse/green/<target>`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn land_verified(
    repo: &Path,
    branch: &str,
    target: &str,
    target_sha: &str,
    candidate: &str,
    checkout: &CheckoutTouch,
    verified: bool,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<ObjectLanded, IntegrateFailure> {
    let refname = format!("refs/heads/{target}");
    let move_ref = |to: &str, from: &str| {
        HostCommand::git(["update-ref"])
            .reference(&refname)
            .oid(to)
            .oid(from)
    };
    let update = move_ref(candidate, target_sha);
    let back = move_ref(target_sha, candidate);
    let refresh = HostCommand::git(["update-index", "-q", "--refresh"]);
    // Read before the ref moves: nothing after the CAS may fail for want of them.
    let trees = if candidate == target_sha {
        None
    } else {
        Some((tree_of(repo, target_sha)?, tree_of(repo, candidate)?))
    };
    let reads = trees
        .as_ref()
        .map(|(old_tree, new_tree)| (read_tree(old_tree, new_tree), read_tree(new_tree, old_tree)));
    let safe_to_move = |checkout: &CheckoutTouch| match &trees {
        Some((old_tree, new_tree)) => {
            refuse_unsafe_holders(repo, target, old_tree, new_tree, checkout)
        }
        None => Ok(()),
    };
    safe_to_move(checkout)?;
    if trees.is_none() {
        // Nothing to move: the target has it. Its checkouts must have it too.
        let behind = crate::engine::left_behind::checkout_left_behind(repo, target, target_sha)
            .map_err(refused)?;
        if let Some(behind) = behind {
            return Err(IntegrateFailure::Held {
                reason: HeldReason::CheckoutDirty,
                message: behind.message,
                path: Some(behind.path.display().to_string()),
            });
        }
    }

    let not_allowed = |error: CommandError| {
        refused_text(format!(
            "{target} was not moved, because a command this landing needs was refused. Nothing \
             was changed. {}",
            error.message()
        ))
    };
    gate(&update.args()).map_err(not_allowed)?;
    let mut followers: Vec<Follower<'_>> = Vec::new();
    if let Some((ahead, behind)) = &reads {
        for holder in &checkout.holders {
            if followers.is_empty() {
                gate(&back.args()).map_err(not_allowed)?;
            }
            let path = &holder.path;
            followers.push(Follower {
                holder,
                ahead: Move::judged(path, &refresh, ahead, gate).map_err(not_allowed)?,
                behind: Move::judged(path, &refresh, behind, gate).map_err(not_allowed)?,
            });
        }
    }

    // Asking can take a while, so the checkouts are looked at once more. One
    // that is on another branch by now would get this landing staged there, and
    // one that came to the target would stay behind.
    if trees.is_some() {
        let now = checkout_holders_for_target(repo, target)?;
        let paths = |touch: &CheckoutTouch| -> std::collections::BTreeSet<PathBuf> {
            touch.holders.iter().map(|h| h.path.clone()).collect()
        };
        if paths(&now) != paths(checkout) {
            return Err(refused_text(format!(
                "{} {branch} was being integrated: other checkouts have it now, so nothing was \
                 written to refs/heads/{target}. Try again.",
                target_changed(target)
            )));
        }
        safe_to_move(&now)?;
    }
    let mut pre_digests = Vec::with_capacity(followers.len());
    if let Some((old_tree, _)) = &trees {
        for Follower { holder, .. } in &followers {
            let digest = cached_index_digest(&holder.path, old_tree).map_err(|e| {
                held(
                    HeldReason::CheckoutUnreadable,
                    target,
                    &holder.path.display().to_string(),
                    &format!("could not snapshot staged index ({})", e.message()),
                )
            })?;
            pre_digests.push(digest);
        }
    }

    if let Err(error) = git_text(repo, &update.args()) {
        return Err(refused_text(format!(
            "{} {branch} was being integrated, so the update was refused and nothing was written to refs/heads/{target}: {}",
            target_changed(target),
            error.message()
        )));
    }

    if let Some((old_tree, _)) = &trees {
        let mut advanced = Vec::with_capacity(followers.len());
        for (at, (follower, pre_digest)) in followers.into_iter().zip(pre_digests).enumerate() {
            let Follower {
                holder,
                ahead,
                behind,
            } = follower;
            if let Err(why) = following::step(at).and_then(|()| ahead.run()) {
                return Err(refused_text(restore_after_failed_advance(
                    repo, target, target_sha, &back, holder, pre_digest, advanced, old_tree, &why,
                )));
            }
            advanced.push((holder, behind, pre_digest));
        }
    }

    let green_ref_note = if verified {
        match crate::engine::provenance::advance_green_ref(repo, target, candidate) {
            Ok(moved) => {
                if moved {
                    log::info!("Advanced refs/gitpulse/green/{target} to {candidate}");
                }
                None
            }
            Err(err) => {
                let msg = format!(
                    "advisory: refs/gitpulse/green/{target} was not updated ({})",
                    err.message()
                );
                log::warn!("{msg}");
                Some(msg)
            }
        }
    } else {
        None
    };

    let held = !checkout.holders.is_empty();
    Ok(ObjectLanded {
        candidate_oid: candidate.to_string(),
        checkout_advanced: held,
        checkout_note: if held {
            None
        } else {
            Some(no_checkout_note(target))
        },
        green_ref_note,
    })
}

#[cfg(test)]
mod cache_policy_tests {
    use super::*;

    #[test]
    fn prepare_pooled_worktree_uses_for_new_worktree_cache_budget() {
        fn stub_free(_: &Path) -> crate::sysload::Reading<u64> {
            crate::sysload::Reading::Value(128 * 1024 * 1024 * 1024)
        }

        let sel = CacheSelection::for_new_worktree().with_free_space(stub_free);
        assert_eq!(
            (sel.free_space)(Path::new(".")),
            crate::sysload::Reading::Value(128 * 1024 * 1024 * 1024)
        );

        // Guard against regressing prepare_pooled_worktree back to an unbounded selection.
        let src = include_str!("merge_tree.rs");
        let fn_body = src
            .split("fn prepare_pooled_worktree(")
            .nth(1)
            .and_then(|s| s.split("fn reset_pooled_worktree(").next())
            .expect("prepare_pooled_worktree body");
        assert!(
            fn_body.contains("CacheSelection::for_new_worktree().with_free_space(free_space)"),
            "prepare_pooled_worktree must build its CacheSelection via CacheSelection::for_new_worktree().with_free_space(free_space)"
        );
        assert!(
            !fn_body.contains("unbounded_for_tests"),
            "prepare_pooled_worktree must not opt out of the cache budget"
        );
    }
}

#[cfg(test)]
mod add_beside_others_tests {
    use super::*;

    /// Git itself, beside a record that is made and not yet written.
    #[test]
    fn an_add_is_tried_again_when_another_worktree_is_being_added() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q", "-b", "main", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let record = repo.join(".git/worktrees/other");
        std::fs::create_dir_all(&record).unwrap();
        std::fs::write(record.join("gitdir"), "/away/.git\n").unwrap();
        let common = record.join("commondir");
        let lane = dir.path().join("lane");
        let lane = lane.to_str().unwrap();
        let add = || git_text(&repo, &["worktree", "add", "--detach", lane, "HEAD"]);

        // It is written while the second try is waited for.
        std::fs::write(&common, "").unwrap();
        let mut tries = 0;
        let added = add_beside_others(|| {
            tries += 1;
            if tries == 2 {
                std::fs::write(&common, "../..\n").unwrap();
            }
            add()
        });
        assert!(added.is_ok(), "{:?}", added.err());
        assert_eq!(tries, 2);
        assert!(Path::new(lane).join(".git").exists());

        // One that stays unwritten is told, as is any other error, which is not tried again.
        std::fs::write(&common, "").unwrap();
        for (path, expected) in [("again", ADD_ATTEMPTS), ("lane", 1)] {
            let path = dir.path().join(path);
            let path = path.to_str().unwrap();
            if expected == 1 {
                std::fs::write(&common, "../..\n").unwrap();
            }
            let mut tries = 0;
            let refused = add_beside_others(|| {
                tries += 1;
                git_text(&repo, &["worktree", "add", "--detach", path, "HEAD"])
            });
            assert!(refused.is_err());
            assert_eq!(tries, expected, "{}", refused.unwrap_err().message());
        }
    }
}
