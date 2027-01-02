// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared batch-landing coordinator for desktop IPC, MCP, and CLI callers.
//!
//! Owns the full landing sequence so all three surfaces share one execution
//! path without behavioral drift:
//! 1. Target branch and `before_oid` resolution.
//! 2. Per-lane validation, optional pre-queue worktree check, and policy gating.
//! 3. Pre-land stack capture and speculative depth inspection.
//! 4. Planned submission through [`LandQueueRegistry::submit_batch_with_plan_static`].
//! 5. Non-fatal [`post_land_restack::after_landing`] before any branch teardown. Only
//!    a landing in the app may rewrite stacked branches there; the others suggest.
//! 6. Optional caller-provided lane teardown gated by `keep_landed`.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::engine::conflict_service::AutoResolvedFile;
use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_reader::compute_default_base;
use crate::engine::git_writer::validate_ref_name;
use crate::engine::land_queue::{global_land_queue, LandError, LandRequest, PostLandRestackMode};
use crate::engine::merge_tree::HeldReason;
use crate::engine::post_land_restack::{self, PostLandRestackStep};
use crate::harness::{GateArgv, HostRoute};
use crate::ipc_error::CommandError;

/// One candidate lane submitted to [`coordinate_batch_land`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchLandLane {
    pub worktree_path: Option<String>,
    pub branch: String,
    pub source_oid: Option<String>,
    pub squash: bool,
    pub commit_message: Option<String>,
    pub hot_files: Vec<String>,
    pub verify_in_scratch: bool,
}

/// Unified per-lane outcome returned by [`coordinate_batch_land`], including
/// merge-queue plan metadata and speculative merge-train telemetry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchLandOutcome {
    pub branch: String,
    pub worktree_path: Option<String>,
    pub ok: bool,
    pub already_landed: bool,
    pub reverted_by: Option<String>,
    pub source_oid: Option<String>,
    pub landed_oid: Option<String>,
    pub before_oid: Option<String>,
    pub batch_tip: Option<String>,
    pub checkout_advanced: bool,
    pub checkout_note: Option<String>,
    pub green_ref_note: Option<String>,
    pub would_refuse: Option<String>,
    pub scan_note: Option<String>,
    pub worktree_removed: bool,
    pub removal_error: Option<String>,
    pub branch_deleted: bool,
    pub branch_error: Option<String>,
    pub backup_ref: Option<String>,
    pub hook_notice: Option<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub conflict_paths: Vec<String>,
    pub held_reason: Option<HeldReason>,
    pub plan_batch_index: Option<usize>,
    pub plan_degraded_reason: Option<String>,
    pub proposal_ref: Option<String>,
    /// The lane's conflicted files that were settled by rule, which nobody has read.
    #[serde(default)]
    pub auto_resolved: Vec<AutoResolvedFile>,
    pub speculative_train_hits: usize,
    pub train_invalidations: usize,
    pub bisection_steps: usize,
    pub bisection_depth: usize,
    pub tree_verify_cache_hits: usize,
    pub cas_attempts: usize,
}

/// Aggregated result returned by [`coordinate_batch_land`] across desktop IPC,
/// MCP, and CLI callers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchLandResult {
    pub target_branch: String,
    pub before_oid: Option<String>,
    pub after_oid: Option<String>,
    pub plan_applied: bool,
    pub plan_degraded_reason: Option<String>,
    pub effective_speculative_depth: usize,
    pub governor_clamp_reason: Option<String>,
    pub post_land_restack_mode: String,
    pub restack_steps: Vec<PostLandRestackStep>,
    pub restack_id: Option<String>,
    pub restack_note: Option<String>,
    pub keep_landed: Option<String>,
    pub outcomes: Vec<BatchLandOutcome>,
}

/// Caller-provided teardown callback invoked per cleanly landed lane when
/// `remove_worktrees` is true. Receives `keep_landed` so branch deletion is
/// skipped whenever post-land restacking needs the landed branch ref kept.
pub type TeardownLaneHook<'a> =
    dyn Fn(&Path, &str, &BatchLandLane, &mut BatchLandOutcome, Option<&str>) + 'a;

const ONLY_THE_APP_RESTACKS: &str = "only a landing in the Waylode app restacks by itself";

/// The questions an automatic restack asks: see [`post_land_restack::Checks`].
struct AutomaticRestack<'a> {
    gate: &'a dyn Fn(&GateArgv<'_>) -> Result<(), String>,
    worktree_free: &'a dyn Fn(&str) -> Result<(), String>,
}

/// Caller-specific hooks injected into [`coordinate_batch_land`] so desktop
/// IPC, MCP, and CLI can keep their own policy verdict folding, workbench run
/// checks, and teardown/backup-ref behavior while sharing one landing pipeline.
pub struct BatchLandHooks<'a> {
    pub(crate) route: Option<HostRoute>,
    /// Optional pre-queue check for a lane's worktree path (used by desktop
    /// IPC to refuse worktrees currently held by a workbench run).
    pub pre_queue_worktree_check: Option<&'a dyn Fn(&str) -> Result<(), String>>,
    /// Policy gate evaluated for each queued `git merge` lane. Returning `Err`
    /// aborts the batch before submission.
    pub gate_merge: &'a dyn Fn(&GateArgv<'_>) -> Result<(), String>,
    /// Resolves the effective [`PostLandRestackMode`] before landing and again
    /// before restacking (clamped downward only).
    pub restack_mode_now: &'a dyn Fn() -> Result<PostLandRestackMode, CommandError>,
    /// What an automatic restack asks on the way. `None` for every caller but the
    /// app: `auto` is the person's word about their own landings, so without it a
    /// landing suggests at most.
    automatic_restack: Option<AutomaticRestack<'a>>,
    /// Optional per-lane teardown callback executed after
    /// [`post_land_restack::after_landing`] when `remove_worktrees` is true.
    pub teardown_lane: Option<&'a TeardownLaneHook<'a>>,
}

impl<'a> BatchLandHooks<'a> {
    /// Builds a [`BatchLandHooks`] instance with default headless route and no
    /// pre-queue check or teardown callback. A landing with it moves no stacked
    /// branch, whatever `restack_mode_now` says.
    pub fn new(
        gate_merge: &'a dyn Fn(&GateArgv<'_>) -> Result<(), String>,
        restack_mode_now: &'a dyn Fn() -> Result<PostLandRestackMode, CommandError>,
    ) -> Self {
        Self {
            route: None,
            pre_queue_worktree_check: None,
            gate_merge,
            restack_mode_now,
            automatic_restack: None,
            teardown_lane: None,
        }
    }

    /// Lets this landing restack by itself where the person chose `auto`. For the
    /// app's own landings only: an agent or a command line proposes a restack and
    /// does not do it.
    pub(crate) fn restacking_automatically(
        mut self,
        gate: &'a dyn Fn(&GateArgv<'_>) -> Result<(), String>,
        worktree_free: &'a dyn Fn(&str) -> Result<(), String>,
    ) -> Self {
        self.automatic_restack = Some(AutomaticRestack {
            gate,
            worktree_free,
        });
        self
    }

    /// The mode this landing may use now: [`Self::restack_mode_now`], and no more
    /// than a suggestion for a caller that may not restack by itself.
    fn allowed_restack_mode(&self) -> Result<PostLandRestackMode, CommandError> {
        let mode = (self.restack_mode_now)()?;
        Ok(match self.automatic_restack {
            Some(_) => mode,
            None => mode.min(PostLandRestackMode::Suggest),
        })
    }

    /// Attaches a [`HostRoute`] to every queued [`LandRequest`].
    pub(crate) fn with_route(mut self, route: HostRoute) -> Self {
        self.route = Some(route);
        self
    }
}

/// The part of the `worktree_free` check of an automatic restack that needs no
/// workbench: live-process detection and `worktree::agent_hold` session checks.
/// `post_land_restack::rewrite` enforces branch-lock and `restack_hold::take`
/// guards.
pub(crate) fn headless_worktree_free(repo_path: &str, path: &str) -> Result<(), String> {
    let in_use = crate::engine::worktree::live_process_refusal(Path::new(path))
        .or_else(|| crate::engine::worktree::agent_hold(repo_path, path, None, false));
    match in_use {
        Some(why) => Err(format!("its worktree is in use: {why}")),
        None => Ok(()),
    }
}

/// Policy gate for a landing that whoever typed the command asked for: it has no
/// route of Waylode's own, so each step is judged as anybody's command is, in the
/// folder the step runs in.
pub fn headless_gate(repo_path: &str, argv: &GateArgv<'_>) -> Result<(), String> {
    crate::harness::guard_argv(repo_path, argv).map(drop)
}

/// Resolves the effective [`PostLandRestackMode`] for `repo_path` from the
/// global land queue registry (personal setting clamped by `.waylode/ci.toml`).
pub fn default_restack_mode(repo_path: &str) -> Result<PostLandRestackMode, CommandError> {
    let repo = validate_repo(repo_path)?;
    Ok(global_land_queue().resolve_post_land_restack_mode(&repo))
}

/// Decomposes a [`LandError`] into its canonical `(error_code, message,
/// conflict_paths, held_reason)` tuple.
pub fn land_error_parts(err: LandError) -> (&'static str, String, Vec<String>, Option<HeldReason>) {
    match err {
        LandError::Conflict { message, paths, .. } => ("conflict", message, paths, None),
        LandError::PermissionDenied { message } => ("permission_denied", message, Vec::new(), None),
        LandError::InvalidArgument { message } => ("invalid_argument", message, Vec::new(), None),
        LandError::Held {
            reason, message, ..
        } => ("held", message, Vec::new(), Some(reason)),
        LandError::CommitHooks { hooks } => (
            "commit_hooks",
            format!("active commit hooks blocked landing: {}", hooks.join(", ")),
            Vec::new(),
            Some(HeldReason::CommitHooks),
        ),
        LandError::Rejected { message } => ("rejected", message, Vec::new(), None),
        LandError::CasExhausted { message } => ("cas_exhausted", message, Vec::new(), None),
        LandError::Canceled => (
            "canceled",
            "land request canceled".to_string(),
            Vec::new(),
            None,
        ),
        LandError::Failed { message } => ("failed", message, Vec::new(), None),
    }
}

fn failed_outcome(
    lane: &BatchLandLane,
    before_oid: Option<&str>,
    source_oid: Option<String>,
    code: &str,
    message: String,
    conflict_paths: Vec<String>,
    held_reason: Option<HeldReason>,
) -> BatchLandOutcome {
    BatchLandOutcome {
        branch: lane.branch.clone(),
        worktree_path: lane.worktree_path.clone(),
        ok: false,
        already_landed: false,
        reverted_by: None,
        source_oid,
        landed_oid: None,
        before_oid: before_oid.map(str::to_string),
        batch_tip: None,
        checkout_advanced: false,
        checkout_note: None,
        green_ref_note: None,
        would_refuse: None,
        scan_note: None,
        worktree_removed: false,
        removal_error: None,
        branch_deleted: false,
        branch_error: None,
        backup_ref: None,
        hook_notice: None,
        error_code: Some(code.to_string()),
        error: Some(message),
        conflict_paths,
        held_reason,
        plan_batch_index: None,
        plan_degraded_reason: None,
        proposal_ref: None,
        auto_resolved: Vec::new(),
        speculative_train_hits: 0,
        train_invalidations: 0,
        bisection_steps: 0,
        bisection_depth: 0,
        tree_verify_cache_hits: 0,
        cas_attempts: 0,
    }
}

/// Executes a planned batch landing, captures the pre-land stack, runs
/// non-fatal [`post_land_restack::after_landing`], and optionally runs
/// caller-provided lane teardown gated by `keep_landed`.
pub fn coordinate_batch_land(
    repo_path: &str,
    target_branch: Option<&str>,
    lanes: &[BatchLandLane],
    remove_worktrees: bool,
    hooks: &BatchLandHooks<'_>,
) -> Result<BatchLandResult, CommandError> {
    if lanes.is_empty() {
        return Err("At least one lane is required for batch merge".into());
    }
    let repo = validate_repo(repo_path)?;
    let target = match target_branch.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            validate_ref_name(name)?;
            name.to_string()
        }
        None => compute_default_base(&repo)
            .checked()
            .ok()
            .and_then(|d| d.base.map(|(n, _)| n))
            .unwrap_or_else(|| "main".to_string()),
    };

    let target_ref = format!("refs/heads/{target}");
    let before_oid = git_text(&repo, &["rev-parse", "--verify", &target_ref])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut outcomes: Vec<Option<BatchLandOutcome>> = vec![None; lanes.len()];
    let mut queued_indices = Vec::new();
    let mut requests = Vec::new();

    for (idx, lane) in lanes.iter().enumerate() {
        let branch = lane.branch.trim();
        if branch.is_empty() || validate_ref_name(branch).is_err() {
            outcomes[idx] = Some(failed_outcome(
                lane,
                before_oid.as_deref(),
                lane.source_oid.clone(),
                "invalid_argument",
                format!("Invalid branch name {:?}", lane.branch),
                Vec::new(),
                None,
            ));
            continue;
        }
        if branch == target {
            outcomes[idx] = Some(failed_outcome(
                lane,
                before_oid.as_deref(),
                lane.source_oid.clone(),
                "invalid_argument",
                format!("Cannot merge branch {branch:?} into itself"),
                Vec::new(),
                None,
            ));
            continue;
        }
        if let Some(check) = hooks.pre_queue_worktree_check {
            if let Some(wt_path) = lane
                .worktree_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Err(err) = check(wt_path) {
                    outcomes[idx] = Some(failed_outcome(
                        lane,
                        before_oid.as_deref(),
                        lane.source_oid.clone(),
                        "refused",
                        err,
                        Vec::new(),
                        None,
                    ));
                    continue;
                }
            }
        }

        let branch_ref = format!("refs/heads/{branch}");
        let resolved_oid = match git_text(
            &repo,
            &["rev-parse", "--verify", &format!("{branch_ref}^{{commit}}")],
        ) {
            Ok(oid) => oid.trim().to_string(),
            Err(err) => {
                outcomes[idx] = Some(failed_outcome(
                    lane,
                    before_oid.as_deref(),
                    lane.source_oid.clone(),
                    "invalid_argument",
                    format!("Branch {branch:?} could not be resolved: {}", err.message()),
                    Vec::new(),
                    None,
                ));
                continue;
            }
        };

        if let Some(expected) = lane
            .source_oid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if expected != resolved_oid {
                outcomes[idx] = Some(failed_outcome(
                    lane,
                    before_oid.as_deref(),
                    Some(resolved_oid.clone()),
                    "moved",
                    format!(
                        "Branch {branch} moved from {} to {} before landing",
                        &expected[..expected.len().min(12)],
                        &resolved_oid[..resolved_oid.len().min(12)]
                    ),
                    Vec::new(),
                    None,
                ));
                continue;
            }
        }

        let merge_flag = if lane.squash { "--squash" } else { "--no-edit" };
        (hooks.gate_merge)(&GateArgv::plain_line(&["git", "merge", merge_flag, branch]))?;

        let mut req = LandRequest::new(&repo, branch, &target, &resolved_oid);
        if let Some(route) = hooks.route {
            req.route = route;
        }
        req.squash = lane.squash;
        req.commit_message = lane.commit_message.clone();
        req.hot_files = lane.hot_files.clone();
        req.verify_in_scratch = lane.verify_in_scratch;
        queued_indices.push(idx);
        requests.push(req);
    }

    let mut plan_applied = false;
    let mut plan_degraded_reason: Option<String> = None;
    let depth_info = global_land_queue().effective_speculative_depth_with_reason(&repo, &target);

    let restack_mode = hooks.allowed_restack_mode()?;
    // Capture the stack before any ref moves, any worktree is removed, or any
    // branch is deleted.
    let stack = if restack_mode == PostLandRestackMode::Off {
        Ok(Vec::new())
    } else {
        crate::stack::stack_hierarchy_for_repo(repo_path)
            .and_then(post_land_restack::complete_stack)
    };

    let mut landed_branches: HashSet<String> = HashSet::new();
    let mut teardown_indices: Vec<usize> = Vec::new();

    if !requests.is_empty() {
        let queue_outcomes = global_land_queue().submit_batch_with_plan_static(requests);
        for (idx, (res, plan_meta)) in queued_indices.into_iter().zip(queue_outcomes) {
            if plan_meta.plan_applied {
                plan_applied = true;
            }
            if plan_degraded_reason.is_none() {
                plan_degraded_reason = plan_meta.degraded_reason.clone();
            }
            let lane = &lanes[idx];
            let mut outcome = match res {
                Ok(landed) if landed.reverted_by.is_some() => {
                    let reverted_by = landed.reverted_by.clone();
                    let mut failed = failed_outcome(
                        lane,
                        before_oid.as_deref(),
                        Some(landed.source_oid),
                        "refused",
                        format!(
                            "{} already landed on {} as {} (AlreadyLanded), but that landing was reverted by {}; worktree and branch were kept.",
                            landed.branch,
                            landed.target_branch,
                            landed.landed_oid,
                            reverted_by.as_deref().unwrap_or("")
                        ),
                        Vec::new(),
                        None,
                    );
                    failed.already_landed = landed.already_landed;
                    failed.reverted_by = reverted_by;
                    failed.landed_oid = Some(landed.landed_oid);
                    failed.batch_tip = Some(landed.batch_tip);
                    failed.speculative_train_hits = landed.telemetry.speculative_train_hits;
                    failed.train_invalidations = landed.telemetry.train_invalidations;
                    failed.bisection_steps = landed.telemetry.bisection_steps;
                    failed.bisection_depth = landed.telemetry.bisection_depth;
                    failed.tree_verify_cache_hits = landed.telemetry.tree_verify_cache_hits;
                    failed.cas_attempts = landed.telemetry.cas_attempts;
                    failed
                }
                Ok(landed) => {
                    landed_branches.insert(landed.branch.clone());
                    if remove_worktrees {
                        teardown_indices.push(idx);
                    }
                    BatchLandOutcome {
                        branch: landed.branch,
                        worktree_path: lane.worktree_path.clone(),
                        ok: true,
                        already_landed: landed.already_landed,
                        reverted_by: None,
                        source_oid: Some(landed.source_oid),
                        landed_oid: Some(landed.landed_oid),
                        before_oid: before_oid.clone(),
                        batch_tip: Some(landed.batch_tip),
                        checkout_advanced: landed.checkout_advanced,
                        checkout_note: landed.checkout_note,
                        green_ref_note: landed.green_ref_note,
                        would_refuse: landed.would_refuse,
                        scan_note: landed.scan_note,
                        worktree_removed: false,
                        removal_error: None,
                        branch_deleted: false,
                        branch_error: None,
                        backup_ref: None,
                        hook_notice: None,
                        error_code: None,
                        error: None,
                        conflict_paths: Vec::new(),
                        held_reason: None,
                        plan_batch_index: None,
                        plan_degraded_reason: None,
                        proposal_ref: None,
                        auto_resolved: landed.auto_resolved,
                        speculative_train_hits: landed.telemetry.speculative_train_hits,
                        train_invalidations: landed.telemetry.train_invalidations,
                        bisection_steps: landed.telemetry.bisection_steps,
                        bisection_depth: landed.telemetry.bisection_depth,
                        tree_verify_cache_hits: landed.telemetry.tree_verify_cache_hits,
                        cas_attempts: landed.telemetry.cas_attempts,
                    }
                }
                Err(err) => {
                    let (code, message, conflict_paths, held_reason) = land_error_parts(err);
                    failed_outcome(
                        lane,
                        before_oid.as_deref(),
                        lane.source_oid.clone(),
                        code,
                        message,
                        conflict_paths,
                        held_reason,
                    )
                }
            };
            outcome.plan_batch_index = plan_meta.batch_index;
            outcome.plan_degraded_reason = plan_meta.degraded_reason;
            outcome.proposal_ref = plan_meta.proposal_ref;
            outcomes[idx] = Some(outcome);
        }
    }

    // A landing can take a while and the user may have lowered the mode in the
    // meantime. Never raise it: with "off" the pre-land stack was not read.
    let restack_mode = restack_mode.min(
        hooks
            .allowed_restack_mode()
            .unwrap_or(PostLandRestackMode::Suggest),
    );

    // Non-fatal: restack failures never mask a completed landing, and this runs
    // before teardown so landed branches still mark where stacked ones were cut.
    // Without the app's checks the mode is at most "suggest", which asks neither.
    let no_gate = |_: &GateArgv<'_>| -> Result<(), String> { Err(ONLY_THE_APP_RESTACKS.into()) };
    let no_worktree = |_: &str| -> Result<(), String> { Err(ONLY_THE_APP_RESTACKS.into()) };
    let checks = match &hooks.automatic_restack {
        Some(app) => post_land_restack::Checks {
            gate: app.gate,
            worktree_free: app.worktree_free,
            auto_resolve: crate::tool_config::personal_auto_resolve_conflicts(),
        },
        None => post_land_restack::Checks {
            gate: &no_gate,
            worktree_free: &no_worktree,
            auto_resolve: false,
        },
    };
    let restacked = post_land_restack::after_landing(
        repo_path,
        &repo,
        &target,
        restack_mode,
        stack,
        &landed_branches,
        &checks,
    );

    if remove_worktrees {
        if let Some(teardown) = hooks.teardown_lane {
            for idx in teardown_indices {
                let lane = &lanes[idx];
                let Some(outcome) = outcomes[idx].as_mut() else {
                    continue;
                };
                teardown(
                    &repo,
                    repo_path,
                    lane,
                    outcome,
                    restacked.keep_landed.as_deref(),
                );
            }
        }
    }

    let after_oid = git_text(&repo, &["rev-parse", "--verify", &target_ref])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let final_outcomes = outcomes
        .into_iter()
        .enumerate()
        .map(|(idx, opt)| {
            opt.unwrap_or_else(|| {
                failed_outcome(
                    &lanes[idx],
                    before_oid.as_deref(),
                    lanes[idx].source_oid.clone(),
                    "failed",
                    "batch merge produced no outcome".to_string(),
                    Vec::new(),
                    None,
                )
            })
        })
        .collect();

    Ok(BatchLandResult {
        target_branch: target,
        before_oid,
        after_oid,
        plan_applied,
        plan_degraded_reason,
        effective_speculative_depth: depth_info.effective_depth,
        governor_clamp_reason: depth_info.clamp_reason,
        post_land_restack_mode: restack_mode.as_str().to_string(),
        restack_steps: restacked.steps,
        restack_id: restacked.record_id,
        restack_note: restacked.note,
        keep_landed: restacked.keep_landed,
        outcomes: final_outcomes,
    })
}
