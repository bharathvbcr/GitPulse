// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unified fail-closed preflight policy coordinator for pull request merges and
//! agent launches.
//!
//! Centralizes gate decisions (`allow`, `require_override`, `deny`), override
//! justification auditing, and policy evaluation so desktop IPC, MCP tools, and
//! workbench launch preparation share one consistent fail-closed contract across
//! blocked, degraded, unknown, unscoped, and errored preflight states.

use crate::engine::agent_bus::{
    evaluate_launch_preflight, format_preflight_refusal,
    run_siblings::{evaluate_launch_preflight_beside, RunSiblings},
    LaunchPreflightRequest, LaunchPreflightVerdict, RadarBudget,
};
use crate::engine::scope_inference::{infer_launch_scope, ScopeInferenceInput};
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::repository_trust::TrustedRepoRoot;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum per-repo launch policy JSON size read from disk.
const MAX_POLICY_FILE_BYTES: u64 = 64 * 1024;

/// Maximum in-memory override audit entries retained per repository.
const MAX_OVERRIDE_AUDIT_ENTRIES: usize = 100;

/// What an override that skipped the scan is recorded as having run over.
const NOT_SCANNED: &str =
    "The launch was overridden, so other worktrees were not checked for conflicts.";

/// Maximum characters retained for an override reason.
const MAX_OVERRIDE_REASON_CHARS: usize = 512;

fn default_true() -> bool {
    true
}

/// Fail-closed gate decision shared across PR merge and agent launch preflight.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PreflightGateDecision {
    /// Preflight passed (or an eligible override was explicitly supplied).
    #[default]
    Allow,
    /// Preflight found blockers, degraded coverage, unknown state, or errors;
    /// caller must resolve them or supply an explicit override.
    RequireOverride,
    /// Preflight hit a hard policy denial that cannot be overridden.
    Deny,
}

/// Provenance of the candidate file/symbol scope evaluated by launch preflight.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PreflightScopeSource {
    /// Caller explicitly supplied `candidate_files` or `candidate_symbols`.
    Explicit,
    /// Deterministic local inference populated scope from task metadata or branch diffs.
    Inferred,
    /// Neither explicit nor inferred scope yielded any files or symbols.
    #[default]
    Empty,
}

/// Deterministic candidate scope produced ahead of `evaluate_launch_preflight`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct InferredLaunchScope {
    pub source: PreflightScopeSource,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub symbols: Vec<String>,
    /// Ordered provenance tags (e.g. `"explicit"`, `"task_metadata"`, `"text_mentions"`, `"branch_diff"`).
    #[serde(default)]
    pub sources: Vec<String>,
}

/// Structured outcome emitted by the unified preflight policy engine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreflightPolicyOutcome {
    pub decision: PreflightGateDecision,
    pub allowed: bool,
    pub overridden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_hint: Option<String>,
}

/// Recorded audit entry when a caller explicitly overrides a blocked preflight gate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreflightOverrideAuditRecord {
    pub timestamp_unix: u64,
    pub domain: String,
    pub action: String,
    pub target: String,
    pub code: String,
    pub blockers: Vec<String>,
    pub reason: Option<String>,
}

/// Per-repository preflight gate policy governing agent launches.
///
/// Defaults are strictly fail-closed on conflicts, degraded radar scans,
/// unscoped isolated worktree launches, and evaluation errors. A repository's
/// policy file can only keep or tighten them ([`load_launch_gate_policy`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchGatePolicy {
    /// Mandatory: block launches on Layer 1/2/3 conflict hits.
    #[serde(default = "default_true")]
    pub block_on_conflicts: bool,
    /// Default fail-closed: block launches when radar scans are truncated, leave
    /// worktrees unscanned, or record scan errors.
    #[serde(default = "default_true")]
    pub block_on_degraded: bool,
    /// Default fail-closed: block isolated worktree launches when deterministic
    /// scope inference yields no files or symbols.
    #[serde(default = "default_true")]
    pub block_on_unscoped_isolated: bool,
    /// Default fail-closed: block launches when preflight evaluation errors
    /// (Git, store, or radar failure).
    #[serde(default = "default_true")]
    pub block_on_errors: bool,
}

impl LaunchGatePolicy {
    /// `self` made at least as strict as `other`, field by field: a `true`
    /// (blocking) on either side wins.
    pub fn tightened_by(&self, other: &Self) -> Self {
        Self {
            block_on_conflicts: self.block_on_conflicts || other.block_on_conflicts,
            block_on_degraded: self.block_on_degraded || other.block_on_degraded,
            block_on_unscoped_isolated: self.block_on_unscoped_isolated
                || other.block_on_unscoped_isolated,
            block_on_errors: self.block_on_errors || other.block_on_errors,
        }
    }
}

impl Default for LaunchGatePolicy {
    fn default() -> Self {
        Self {
            block_on_conflicts: true,
            block_on_degraded: true,
            block_on_unscoped_isolated: true,
            block_on_errors: true,
        }
    }
}

/// Loads optional per-repo [`LaunchGatePolicy`] from `.gitpulse/preflight-policy.json`
/// or `.waylode/preflight-policy.json`. Falls back to fail-closed defaults when
/// absent, oversized, or unparseable.
///
/// The file lives in the checkout, where the agents this gate judges can write
/// it, so it may only tighten: each field is the stricter of the file's value
/// and the default ([`LaunchGatePolicy::tightened_by`]). No repository can make
/// a conflict, a degraded scan, an unscoped isolated launch or an evaluation
/// error advisory; only an explicit, audited override admits those.
pub fn load_launch_gate_policy(repo: &Path) -> LaunchGatePolicy {
    for rel in [
        ".gitpulse/preflight-policy.json",
        ".waylode/preflight-policy.json",
    ] {
        let path = repo.join(rel);
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_POLICY_FILE_BYTES {
            continue;
        }
        if let Ok(bytes) = fs::read(&path) {
            if let Ok(policy) = serde_json::from_slice::<LaunchGatePolicy>(&bytes) {
                return LaunchGatePolicy::default().tightened_by(&policy);
            }
        }
    }
    LaunchGatePolicy::default()
}

/// Sanitizes an optional caller-provided override reason to a bounded single-line string.
pub fn sanitize_override_reason(reason: Option<&str>) -> Option<String> {
    let raw = reason?.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= MAX_OVERRIDE_REASON_CHARS {
        Some(trimmed.to_string())
    } else {
        Some(trimmed.chars().take(MAX_OVERRIDE_REASON_CHARS).collect())
    }
}

/// Evaluates blockers against fail-closed gate rules to produce a unified
/// [`PreflightPolicyOutcome`].
#[allow(clippy::too_many_arguments)]
pub fn decide_gate(
    blockers: Vec<String>,
    warnings: Vec<String>,
    allow_override: bool,
    override_requested: bool,
    override_reason: Option<String>,
    refusal_code: impl Into<String>,
    refusal_reason: impl Into<String>,
    override_hint: impl Into<String>,
) -> PreflightPolicyOutcome {
    if blockers.is_empty() {
        return PreflightPolicyOutcome {
            decision: PreflightGateDecision::Allow,
            allowed: true,
            overridden: false,
            code: None,
            blockers,
            warnings,
            reason: None,
            override_reason: None,
            override_hint: None,
        };
    }

    let code = refusal_code.into();
    let reason = refusal_reason.into();
    let hint = override_hint.into();

    if !allow_override {
        return PreflightPolicyOutcome {
            decision: PreflightGateDecision::Deny,
            allowed: false,
            overridden: false,
            code: Some(code),
            blockers,
            warnings,
            reason: Some(reason),
            override_reason: None,
            override_hint: None,
        };
    }

    if override_requested {
        return PreflightPolicyOutcome {
            decision: PreflightGateDecision::Allow,
            allowed: true,
            overridden: true,
            code: None,
            blockers,
            warnings,
            reason: Some(reason),
            override_reason,
            override_hint: Some(hint),
        };
    }

    PreflightPolicyOutcome {
        decision: PreflightGateDecision::RequireOverride,
        allowed: false,
        overridden: false,
        code: Some(code),
        blockers,
        warnings,
        reason: Some(reason),
        override_reason: None,
        override_hint: Some(hint),
    }
}

/// Input submitted to [`LaunchCoordinator`] from workbench, MCP, or IPC callers.
#[derive(Debug, Clone, Default)]
pub struct LaunchGateRequest {
    pub preflight: LaunchPreflightRequest,
    pub task_id: Option<String>,
    pub task_title: Option<String>,
    pub task_description: Option<String>,
    pub extra_text: Vec<String>,
    pub override_conflicts: bool,
    pub override_reason: Option<String>,
    pub caller: String,
    pub target_label: String,
    /// A person is watching a terminal tab start. The scan gets
    /// [`RadarBudget::PERSON_WAITING`], and an override starts the launch without
    /// one: the person was shown the refusal and answered it, so scanning again
    /// only keeps them waiting. Off for an agent's forced launch, which may never
    /// have been refused and is told what it ran over.
    pub person_waiting: bool,
}

/// Successful (allowed or explicitly overridden) launch gate outcome.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchGateOutcome {
    pub policy: PreflightPolicyOutcome,
    pub inferred_scope: InferredLaunchScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<LaunchPreflightVerdict>,
}

/// A new worktree to check before it is created
/// ([`LaunchCoordinator::check_new_worktree`]).
#[derive(Debug, Clone, Default)]
pub struct NewWorktreeCheck {
    pub repo_path: String,
    pub branch: String,
    /// Files, symbols and task the caller named as what the lane will touch.
    pub files: Vec<String>,
    pub symbols: Vec<String>,
    pub task_id: Option<String>,
    /// Paths of a sparse checkout. They stand in for `files` when the check
    /// runs, and do not ask for it by themselves.
    pub sparse_paths: Vec<String>,
    /// The caller itself: claims it already holds are not a collision.
    pub agent_id: Option<String>,
    pub session_id: Option<String>,
    /// Refuse the creation on a finding. Off unless the caller asks: what the
    /// check finds is then reported beside the new worktree.
    pub required: bool,
    pub force: bool,
    pub override_reason: Option<String>,
    pub caller: String,
}

/// Whether a worktree was checked before it was created, and what that found.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NewWorktreeCheckState {
    /// Nothing was named to check, so nothing is known about collisions.
    NotChecked,
    /// Checked, with no finding.
    Clear,
    /// Checked, with a finding; the worktree was created all the same.
    Warning,
    /// The check was required and its finding was overridden.
    Overridden,
}

/// The preflight part of the answer to a worktree creation that went ahead.
/// Kept flat and short: the full verdict is `waylode_launch_preflight`'s.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewWorktreePreflight {
    pub state: NewWorktreeCheckState,
    pub code: Option<String>,
    pub reason: Option<String>,
    pub offending_paths: Vec<String>,
    pub holding_lanes: Vec<String>,
}

impl NewWorktreePreflight {
    fn new(
        state: NewWorktreeCheckState,
        code: Option<String>,
        reason: Option<String>,
        verdict: Option<&LaunchPreflightVerdict>,
    ) -> Self {
        Self {
            state,
            code,
            reason,
            offending_paths: verdict.map_or_else(Vec::new, |v| v.offending_paths.clone()),
            holding_lanes: verdict.map_or_else(Vec::new, |v| v.holding_lanes.clone()),
        }
    }
}

/// Structured refusal returned when [`LaunchCoordinator`] blocks a launch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchGateRefusal {
    pub code: String,
    pub reason: String,
    pub policy: PreflightPolicyOutcome,
    pub inferred_scope: InferredLaunchScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<LaunchPreflightVerdict>,
    /// The evaluation failure behind a `preflight_error` refusal, kept whole
    /// so a caller can still answer with the kind its producer gave it (a
    /// repository that is not trusted stays `RepositoryTrustRequired`).
    #[serde(skip)]
    pub error: Option<CommandError>,
}

/// A refusal no override lifts: the launch may be tried again, not forced.
fn refuse_unconditionally(
    reason: String,
    inferred_scope: InferredLaunchScope,
) -> Box<LaunchGateRefusal> {
    Box::new(LaunchGateRefusal {
        code: "branch_held".to_string(),
        reason: reason.clone(),
        policy: PreflightPolicyOutcome {
            decision: PreflightGateDecision::Deny,
            allowed: false,
            overridden: false,
            code: Some("branch_held".to_string()),
            blockers: vec![reason.clone()],
            warnings: Vec::new(),
            reason: Some(reason),
            override_reason: None,
            override_hint: None,
        },
        inferred_scope,
        verdict: None,
        error: None,
    })
}

/// Evaluates a launch preflight result against [`LaunchGatePolicy`] without
/// performing any I/O, making the policy rules directly unit-testable.
pub fn evaluate_launch_gate_policy(
    verdict_result: Result<LaunchPreflightVerdict, CommandError>,
    inferred_scope: InferredLaunchScope,
    isolate_worktree: bool,
    policy: &LaunchGatePolicy,
    override_conflicts: bool,
    override_reason: Option<&str>,
) -> Result<LaunchGateOutcome, Box<LaunchGateRefusal>> {
    let clean_reason = sanitize_override_reason(override_reason);
    let override_hint = "Resolve the preflight issue or pass override_conflicts=true / force=true.";

    match verdict_result {
        Err(err) => {
            let is_trust_required = err.kind() == IpcErrorKind::RepositoryTrustRequired
                || err.origin() == Some(IpcErrorKind::RepositoryTrustRequired);
            let err_msg = err.message().to_owned();
            let mut blockers = Vec::new();
            let mut warnings = Vec::new();
            let msg = format!("Launch preflight evaluation failed: {err_msg}");
            if is_trust_required || policy.block_on_errors {
                blockers.push(msg.clone());
            } else {
                warnings.push(format!("Advisory preflight error: {msg}"));
            }
            let (allow_override, refusal_code, refusal_reason) = if is_trust_required {
                (false, "repository_trust_required", err_msg)
            } else {
                (true, "preflight_error", format!("{msg}. {override_hint}"))
            };
            let outcome = decide_gate(
                blockers,
                warnings,
                allow_override,
                override_conflicts,
                clean_reason,
                refusal_code,
                refusal_reason.clone(),
                override_hint,
            );
            if outcome.allowed {
                Ok(LaunchGateOutcome {
                    policy: outcome,
                    inferred_scope,
                    verdict: None,
                })
            } else {
                Err(Box::new(LaunchGateRefusal {
                    code: outcome
                        .code
                        .clone()
                        .unwrap_or_else(|| refusal_code.to_string()),
                    reason: refusal_reason,
                    policy: outcome,
                    inferred_scope,
                    verdict: None,
                    error: Some(err),
                }))
            }
        }
        Ok(mut verdict) => {
            verdict.scope_source = inferred_scope.source;
            verdict.inferred_files = inferred_scope.files.clone();
            verdict.inferred_symbols = inferred_scope.symbols.clone();

            let mut blockers = Vec::new();
            let mut warnings = Vec::new();
            let mut code = "preflight_conflict";

            let unscoped_isolated =
                isolate_worktree && inferred_scope.source == PreflightScopeSource::Empty;

            if verdict.blocked && policy.block_on_conflicts {
                blockers.push(verdict.summary.clone());
                code = "preflight_conflict";
            }

            if unscoped_isolated {
                let unscoped_msg = "Isolated worktree launch has no explicit or inferred file or symbol scope; Layer 1 claim and dirty-worktree checks could not verify sibling lane collisions.".to_string();
                if policy.block_on_unscoped_isolated {
                    blockers.push(unscoped_msg);
                    if !verdict.blocked {
                        code = "preflight_degraded";
                    }
                } else {
                    warnings.push(format!("Advisory unscoped launch: {unscoped_msg}"));
                }
            } else if verdict.degraded {
                let degraded_msg = if !verdict.scan_errors.is_empty() {
                    format!(
                        "Launch preflight coverage degraded ({} scan error(s)): {}",
                        verdict.scan_errors.len(),
                        verdict.scan_errors[0].error
                    )
                } else if verdict.worktrees_unscanned > 0 {
                    format!(
                        "Launch preflight coverage degraded: {} worktree(s) could not be scanned",
                        verdict.worktrees_unscanned
                    )
                } else if verdict.truncated {
                    "Launch preflight coverage degraded: collision radar scan was truncated"
                        .to_string()
                } else {
                    verdict.summary.clone()
                };
                if policy.block_on_degraded {
                    blockers.push(degraded_msg);
                    if !verdict.blocked {
                        code = "preflight_degraded";
                    }
                } else {
                    warnings.push(format!("Advisory degraded preflight: {degraded_msg}"));
                }
            }

            let refusal_reason = if verdict.blocked {
                format_preflight_refusal(&verdict)
            } else if !blockers.is_empty() {
                format!("{} {override_hint}", blockers.join(" "))
            } else {
                String::new()
            };

            let outcome = decide_gate(
                blockers,
                warnings,
                true,
                override_conflicts,
                clean_reason,
                code,
                refusal_reason.clone(),
                override_hint,
            );

            verdict.policy_decision = outcome.decision;
            verdict.policy_reason = outcome.reason.clone();
            verdict.ok = outcome.allowed;

            if outcome.allowed {
                Ok(LaunchGateOutcome {
                    policy: outcome,
                    inferred_scope,
                    verdict: Some(verdict),
                })
            } else {
                Err(Box::new(LaunchGateRefusal {
                    code: outcome.code.clone().unwrap_or_else(|| code.to_string()),
                    reason: refusal_reason,
                    policy: outcome,
                    inferred_scope,
                    verdict: Some(verdict),
                    error: None,
                }))
            }
        }
    }
}

/// Repo-scoped launch preflight coordinator enforcing [`LaunchGatePolicy`] and
/// recording structured override audit entries.
pub struct LaunchCoordinator {
    repo_root: PathBuf,
    cache_dir: PathBuf,
    override_audit: Mutex<Vec<PreflightOverrideAuditRecord>>,
}

fn repo_cache_hash(repo_root: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(repo_root.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    format!("{digest:x}")[..16].to_string()
}

fn default_cache_dir_for_repo(repo_root: &Path) -> PathBuf {
    let base = crate::path_layout::runtime_dir()
        .unwrap_or_else(|| std::env::temp_dir().join("waylode-runtime"));
    base.join("preflight-coordinator")
        .join(repo_cache_hash(repo_root))
}

fn canonicalize_repo_key(repo_path: &str) -> PathBuf {
    let p = PathBuf::from(repo_path);
    fs::canonicalize(&p).unwrap_or(p)
}

fn launch_coordinator_registry() -> &'static Mutex<HashMap<PathBuf, Arc<LaunchCoordinator>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<LaunchCoordinator>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

impl LaunchCoordinator {
    /// Returns the shared repo-scoped launch coordinator for `repo_path`.
    pub fn for_repo(repo_path: &str) -> Arc<Self> {
        let key = canonicalize_repo_key(repo_path);
        let mut guard = launch_coordinator_registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(&key) {
            return Arc::clone(existing);
        }
        let cache_dir = default_cache_dir_for_repo(&key);
        let coord = Arc::new(Self::with_cache_dir(key.clone(), cache_dir));
        guard.insert(key, Arc::clone(&coord));
        coord
    }

    /// Creates an isolated launch coordinator backed by `cache_dir` (for tests).
    pub fn with_cache_dir(repo_root: PathBuf, cache_dir: PathBuf) -> Self {
        Self {
            repo_root,
            cache_dir,
            override_audit: Mutex::new(Vec::new()),
        }
    }

    /// Loads this repository's [`LaunchGatePolicy`] (fail-closed by default).
    pub fn gate_policy(&self) -> LaunchGatePolicy {
        load_launch_gate_policy(&self.repo_root)
    }

    /// Runs deterministic local scope inference followed by
    /// `evaluate_launch_preflight`, enriching the returned verdict with
    /// inferred scope metadata and the coordinator's policy decision.
    pub fn evaluate_launch(
        &self,
        mut req: LaunchGateRequest,
    ) -> Result<LaunchPreflightVerdict, CommandError> {
        // Before the scope is inferred: that reads the repository too.
        crate::engine::git_cli::validate_repo_git_safe(&req.preflight.repo_path)?;
        let scope = self.infer_scope(&req);
        req.preflight.candidate_files = scope.files.clone();
        req.preflight.candidate_symbols = scope.symbols.clone();

        let verdict = evaluate_launch_preflight(&req.preflight)?;
        let policy = self.gate_policy();
        match evaluate_launch_gate_policy(
            Ok(verdict),
            scope,
            req.preflight.isolate_worktree,
            &policy,
            req.override_conflicts,
            req.override_reason.as_deref(),
        ) {
            Ok(outcome) => Ok(outcome
                .verdict
                .expect("Ok verdict_result always carries verdict")),
            Err(refusal) => Ok(refusal
                .verdict
                .expect("Ok verdict_result always carries verdict")),
        }
    }

    /// Runs deterministic scope inference, evaluates launch preflight, enforces
    /// [`LaunchGatePolicy`] fail-closed, and records an audit entry when
    /// explicitly overridden.
    ///
    /// Requires a [`TrustedRepoRoot`] admission token so callers cannot invoke
    /// launch orchestration without first enforcing repository trust.
    pub fn enforce_launch_gate(
        &self,
        trusted_repo: &TrustedRepoRoot,
        req: LaunchGateRequest,
    ) -> Result<LaunchGateOutcome, Box<LaunchGateRefusal>> {
        self.enforce_launch_gate_beside(trusted_repo, req, None)
    }

    /// [`Self::enforce_launch_gate`] for a launch that is one of `run`, if any:
    /// what the run's other worktrees hold does not refuse it.
    pub(crate) fn enforce_launch_gate_beside(
        &self,
        _trusted_repo: &TrustedRepoRoot,
        mut req: LaunchGateRequest,
        run: Option<&RunSiblings>,
    ) -> Result<LaunchGateOutcome, Box<LaunchGateRefusal>> {
        let scope = self.infer_scope(&req);
        req.preflight.candidate_files = scope.files.clone();
        req.preflight.candidate_symbols = scope.symbols.clone();

        let verdict_result = match crate::engine::agent_bus::restack_hold::launch_held(
            &req.preflight.repo_path,
            req.preflight.target_branch.as_deref(),
            req.preflight.checkout_path.as_deref(),
        ) {
            // Not a conflict to override: the branch is being rewritten right now.
            Ok(Some(held)) => return Err(refuse_unconditionally(held, scope)),
            Ok(None) if req.person_waiting && req.override_conflicts => {
                // The scan would have checked this. What it finds goes the way a
                // failed scan does, so nothing that refused an override stops doing so.
                match crate::engine::git_cli::validate_repo_git_safe(&req.preflight.repo_path) {
                    Ok(_) => return Ok(self.start_without_a_scan(&req, scope)),
                    Err(error) => Err(error),
                }
            }
            Ok(None) => {
                let budget = if req.person_waiting {
                    RadarBudget::PERSON_WAITING
                } else {
                    RadarBudget::REPORT
                };
                evaluate_launch_preflight_beside(&req.preflight, run, budget)
            }
            Err(unknown) => Err(unknown),
        };
        let policy = self.gate_policy();
        let res = evaluate_launch_gate_policy(
            verdict_result,
            scope,
            req.preflight.isolate_worktree,
            &policy,
            req.override_conflicts,
            req.override_reason.as_deref(),
        );

        if let Ok(ref outcome) = res {
            if outcome.policy.overridden {
                let code = outcome
                    .verdict
                    .as_ref()
                    .map(|v| {
                        if v.blocked {
                            "preflight_conflict"
                        } else {
                            "preflight_degraded"
                        }
                    })
                    .unwrap_or("preflight_error");
                self.record_launch_override(&req, code, &outcome.policy);
            }
        }

        res
    }

    /// The outcome of a launch whose override left the scan out, recorded as that.
    fn start_without_a_scan(
        &self,
        req: &LaunchGateRequest,
        inferred_scope: InferredLaunchScope,
    ) -> LaunchGateOutcome {
        let code = "preflight_not_scanned";
        let policy = decide_gate(
            vec![NOT_SCANNED.to_owned()],
            Vec::new(),
            true,
            true,
            sanitize_override_reason(req.override_reason.as_deref()),
            code,
            NOT_SCANNED,
            "",
        );
        self.record_launch_override(req, code, &policy);
        LaunchGateOutcome {
            policy,
            inferred_scope,
            verdict: None,
        }
    }

    fn record_launch_override(
        &self,
        req: &LaunchGateRequest,
        code: &str,
        policy: &PreflightPolicyOutcome,
    ) {
        self.record_override(
            if req.caller.is_empty() {
                "launch"
            } else {
                &req.caller
            },
            if req.target_label.is_empty() {
                req.preflight
                    .target_branch
                    .as_deref()
                    .unwrap_or(&req.preflight.repo_path)
            } else {
                &req.target_label
            },
            code,
            &policy.blockers,
            policy.override_reason.as_deref(),
        );
    }

    /// Checks a worktree that is about to be created against the other lanes.
    ///
    /// Advisory unless `check.required`: a finding, or a check that could not
    /// finish, is returned for the answer and the creation goes ahead. A caller
    /// that named nothing and did not require the check is told it was not
    /// made. Only a required check refuses, and only it can be overridden.
    pub fn check_new_worktree(
        &self,
        trusted_repo: &TrustedRepoRoot,
        check: NewWorktreeCheck,
    ) -> Result<NewWorktreePreflight, Box<LaunchGateRefusal>> {
        let named = !check.files.is_empty() || !check.symbols.is_empty() || check.task_id.is_some();
        if !named && !check.required {
            return Ok(NewWorktreePreflight::new(
                NewWorktreeCheckState::NotChecked,
                None,
                Some(
                    "No files, symbols or task were named, so collisions with other lanes were not checked."
                        .to_string(),
                ),
                None,
            ));
        }
        let required = check.required;
        let candidate_files = if check.files.is_empty() {
            check.sparse_paths
        } else {
            check.files
        };
        let gate = self.enforce_launch_gate(
            trusted_repo,
            LaunchGateRequest {
                preflight: LaunchPreflightRequest {
                    checkout_path: Some(check.repo_path.clone()),
                    repo_path: check.repo_path,
                    target_branch: Some(check.branch.clone()),
                    candidate_files,
                    candidate_symbols: check.symbols,
                    exclude_agent_id: check.agent_id,
                    exclude_session_id: check.session_id,
                    isolate_worktree: true,
                    ..LaunchPreflightRequest::default()
                },
                task_id: check.task_id,
                // Without `required` there is no refusal to override, so none
                // is recorded.
                override_conflicts: required && check.force,
                override_reason: check.override_reason,
                caller: check.caller,
                target_label: check.branch,
                ..LaunchGateRequest::default()
            },
        );
        match gate {
            Ok(outcome) if outcome.policy.overridden => Ok(NewWorktreePreflight::new(
                NewWorktreeCheckState::Overridden,
                None,
                outcome.policy.reason,
                outcome.verdict.as_ref(),
            )),
            Ok(outcome) => Ok(NewWorktreePreflight::new(
                NewWorktreeCheckState::Clear,
                None,
                None,
                outcome.verdict.as_ref(),
            )),
            Err(refusal) if required => Err(refusal),
            Err(refusal) => {
                // The refusal's own text says how to get past a refusal, and
                // there was none: the findings alone are the warning.
                let reason = if refusal.policy.blockers.is_empty() {
                    refusal.reason
                } else {
                    refusal.policy.blockers.join(" ")
                };
                Ok(NewWorktreePreflight::new(
                    NewWorktreeCheckState::Warning,
                    Some(refusal.code),
                    Some(reason),
                    refusal.verdict.as_ref(),
                ))
            }
        }
    }

    /// Returns recorded override justifications for this repository.
    pub fn override_audit_records(&self) -> Vec<PreflightOverrideAuditRecord> {
        self.override_audit
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn infer_scope(&self, req: &LaunchGateRequest) -> InferredLaunchScope {
        let extra_refs: Vec<&str> = req.extra_text.iter().map(String::as_str).collect();
        infer_launch_scope(&ScopeInferenceInput {
            repo_path: &req.preflight.repo_path,
            explicit_files: &req.preflight.candidate_files,
            explicit_symbols: &req.preflight.candidate_symbols,
            task_id: req.task_id.as_deref(),
            task_title: req.task_title.as_deref(),
            task_description: req.task_description.as_deref(),
            extra_text: &extra_refs,
            target_branch: req.preflight.target_branch.as_deref(),
        })
    }

    fn record_override(
        &self,
        action: &str,
        target: &str,
        code: &str,
        blockers: &[String],
        reason: Option<&str>,
    ) {
        let timestamp_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let record = PreflightOverrideAuditRecord {
            timestamp_unix,
            domain: "launch".to_string(),
            action: action.to_string(),
            target: target.to_string(),
            code: code.to_string(),
            blockers: blockers.to_vec(),
            reason: reason.map(str::to_string),
        };
        {
            let mut st = self
                .override_audit
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.push(record.clone());
            if st.len() > MAX_OVERRIDE_AUDIT_ENTRIES {
                let excess = st.len() - MAX_OVERRIDE_AUDIT_ENTRIES;
                st.drain(0..excess);
            }
        }
        if fs::create_dir_all(&self.cache_dir).is_ok() {
            if let Ok(line) = serde_json::to_string(&record) {
                let audit_path = self.cache_dir.join("override-audit.jsonl");
                if let Ok(mut file) = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(audit_path)
                {
                    use std::io::Write as _;
                    let _ = writeln!(file, "{line}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::agent_bus::{RadarScanError, RADAR_SCANS};

    fn clean_verdict() -> LaunchPreflightVerdict {
        LaunchPreflightVerdict {
            ok: true,
            blocked: false,
            degraded: false,
            summary: "Preflight passed with no detected conflicts.".into(),
            offending_paths: Vec::new(),
            holding_lanes: Vec::new(),
            claim_hits: Vec::new(),
            dirty_hits: Vec::new(),
            semantic_hits: Vec::new(),
            odb_hits: Vec::new(),
            branch_divergence: None,
            csr_graph_available: false,
            worktrees_scanned: 1,
            worktrees_unscanned: 0,
            truncated: false,
            scan_errors: Vec::new(),
            scope_source: PreflightScopeSource::Explicit,
            semantic_unchecked: None,
            inferred_files: vec!["src/lib.rs".into()],
            inferred_symbols: Vec::new(),
            policy_decision: PreflightGateDecision::Allow,
            policy_reason: None,
        }
    }

    #[test]
    fn decide_gate_enforces_allow_require_override_and_deny() {
        let allow = decide_gate(vec![], vec![], true, false, None, "c", "r", "h");
        assert_eq!(allow.decision, PreflightGateDecision::Allow);
        assert!(allow.allowed);
        assert!(!allow.overridden);

        let req = decide_gate(vec!["b".into()], vec![], true, false, None, "c", "r", "h");
        assert_eq!(req.decision, PreflightGateDecision::RequireOverride);
        assert!(!req.allowed);
        assert_eq!(req.code.as_deref(), Some("c"));

        let ovr = decide_gate(
            vec!["b".into()],
            vec![],
            true,
            true,
            Some("approved".into()),
            "c",
            "r",
            "h",
        );
        assert_eq!(ovr.decision, PreflightGateDecision::Allow);
        assert!(ovr.allowed);
        assert!(ovr.overridden);
        assert_eq!(ovr.override_reason.as_deref(), Some("approved"));

        let deny = decide_gate(vec!["b".into()], vec![], false, true, None, "c", "r", "h");
        assert_eq!(deny.decision, PreflightGateDecision::Deny);
        assert!(!deny.allowed);
    }

    fn request(repo: &Path, person_waiting: bool, override_conflicts: bool) -> LaunchGateRequest {
        LaunchGateRequest {
            preflight: LaunchPreflightRequest {
                repo_path: repo.to_str().unwrap().to_owned(),
                target_branch: Some("feat/held".to_owned()),
                ..Default::default()
            },
            override_conflicts,
            person_waiting,
            caller: "test".to_owned(),
            target_label: "tab".to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn only_a_person_who_answered_a_refusal_starts_without_a_scan() {
        let dir = crate::test_support::git_repo();
        crate::test_support::trust_repo(dir.path());
        let cache = tempfile::tempdir().unwrap();
        let gate =
            LaunchCoordinator::with_cache_dir(dir.path().to_owned(), cache.path().to_owned());
        let trusted = TrustedRepoRoot::require(dir.path()).unwrap();
        let scans = |person_waiting, overridden| {
            RADAR_SCANS.take();
            let passed = gate
                .enforce_launch_gate(&trusted, request(dir.path(), person_waiting, overridden))
                .unwrap();
            (RADAR_SCANS.take(), passed)
        };

        assert_eq!(scans(true, false).0, [RadarBudget::PERSON_WAITING]);
        assert_eq!(scans(false, false).0, [RadarBudget::REPORT]);
        // An agent's `force` may come before any refusal: it still learns what it ran over.
        assert_eq!(scans(false, true).0, [RadarBudget::REPORT]);
        assert!(!cache.path().join("override-audit.jsonl").exists());

        let (ran, passed) = scans(true, true);
        assert_eq!(ran, []);
        assert!(passed.policy.overridden && passed.verdict.is_none());
        // Recorded as what it was: not as a conflict, and not as a clean check.
        let audit = fs::read_to_string(cache.path().join("override-audit.jsonl")).unwrap();
        let record: PreflightOverrideAuditRecord = serde_json::from_str(audit.trim()).unwrap();
        assert_eq!(record.code, "preflight_not_scanned");
        assert_eq!(record.blockers, [NOT_SCANNED]);
    }

    #[test]
    fn an_override_without_a_scan_still_waits_for_a_branch_being_restacked() {
        let dir = crate::test_support::git_repo();
        crate::test_support::trust_repo(dir.path());
        let hold = crate::engine::agent_bus::restack_hold::take(
            dir.path().to_str().unwrap(),
            "feat/held",
            None,
        )
        .unwrap();
        let gate = LaunchCoordinator::for_repo(dir.path().to_str().unwrap());
        let trusted = TrustedRepoRoot::require(dir.path()).unwrap();
        let launch = || gate.enforce_launch_gate(&trusted, request(dir.path(), true, true));
        assert_eq!(launch().unwrap_err().code, "branch_held");
        drop(hold);
        assert!(launch().unwrap().policy.overridden);
    }

    #[test]
    fn launch_gate_policy_fails_closed_on_degraded_unscoped_and_error_states() {
        let policy = LaunchGatePolicy::default();
        let scoped = InferredLaunchScope {
            source: PreflightScopeSource::Explicit,
            files: vec!["src/lib.rs".into()],
            symbols: Vec::new(),
            sources: vec!["explicit".into()],
        };

        // 1. Degraded radar scan refuses fail-closed with preflight_degraded.
        let mut degraded = clean_verdict();
        degraded.degraded = true;
        degraded.scan_errors.push(RadarScanError {
            worktree: "/tmp/wt".into(),
            error: "git status failed".into(),
        });
        let err = evaluate_launch_gate_policy(
            Ok(degraded.clone()),
            scoped.clone(),
            true,
            &policy,
            false,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, "preflight_degraded");
        assert_eq!(err.policy.decision, PreflightGateDecision::RequireOverride);
        assert!(!err.verdict.unwrap().ok);

        // Explicit override allows degraded scan.
        let ok = evaluate_launch_gate_policy(
            Ok(degraded),
            scoped.clone(),
            true,
            &policy,
            true,
            Some("verified clean manually"),
        )
        .unwrap();
        assert!(ok.policy.allowed);
        assert!(ok.policy.overridden);

        // 2. Unscoped isolated launch refuses fail-closed with preflight_degraded.
        let empty_scope = InferredLaunchScope::default();
        let unscoped_err = evaluate_launch_gate_policy(
            Ok(clean_verdict()),
            empty_scope.clone(),
            true,
            &policy,
            false,
            None,
        )
        .unwrap_err();
        assert_eq!(unscoped_err.code, "preflight_degraded");
        assert!(unscoped_err.reason.contains("no explicit or inferred"));

        // 3. Evaluation error refuses fail-closed with preflight_error unless overridden.
        let eval_err = evaluate_launch_gate_policy(
            Err(CommandError::plain("store corrupted")),
            scoped.clone(),
            false,
            &policy,
            false,
            None,
        )
        .unwrap_err();
        assert_eq!(eval_err.code, "preflight_error");
        assert!(eval_err.reason.contains("store corrupted"));

        let eval_override = evaluate_launch_gate_policy(
            Err(CommandError::plain("store corrupted")),
            scoped.clone(),
            false,
            &policy,
            true,
            Some("emergency"),
        )
        .unwrap();
        assert!(eval_override.policy.allowed);
        assert!(eval_override.policy.overridden);

        // 4. RepositoryTrustRequired is never overridable, even with override_conflicts=true.
        let trust_err = CommandError::typed(
            IpcErrorKind::RepositoryTrustRequired,
            "REPOSITORY_TRUST_REQUIRED: untrusted repository",
        );
        let trust_refusal = evaluate_launch_gate_policy(
            Err(trust_err),
            scoped,
            false,
            &policy,
            true,
            Some("tried to override trust"),
        )
        .expect_err("RepositoryTrustRequired must never be overridden");
        assert_eq!(trust_refusal.code, "repository_trust_required");
        assert_eq!(trust_refusal.policy.decision, PreflightGateDecision::Deny);
        assert!(!trust_refusal.policy.allowed);
        assert!(!trust_refusal.policy.overridden);
        assert_eq!(
            trust_refusal.error.as_ref().map(CommandError::kind),
            Some(IpcErrorKind::RepositoryTrustRequired)
        );
    }

    /// A repository's own `preflight-policy.json` is written by whoever can
    /// write the checkout, the gated agents included, so it may only tighten
    /// the gate. Every relaxing value is ignored, in both locations, and an
    /// evaluation error stays a blocking refusal.
    #[test]
    fn repo_policy_file_cannot_loosen_the_launch_gate() {
        let relaxing = r#"{"block_on_conflicts":false,"block_on_degraded":false,"block_on_unscoped_isolated":false,"block_on_errors":false}"#;
        for rel in [".gitpulse", ".waylode"] {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join(rel)).unwrap();
            fs::write(dir.path().join(rel).join("preflight-policy.json"), relaxing).unwrap();
            let policy = load_launch_gate_policy(dir.path());
            assert_eq!(policy, LaunchGatePolicy::default(), "{rel}");

            let scoped = InferredLaunchScope {
                source: PreflightScopeSource::Explicit,
                files: vec!["src/lib.rs".into()],
                symbols: Vec::new(),
                sources: vec!["explicit".into()],
            };
            let refusal = evaluate_launch_gate_policy(
                Err(CommandError::plain("radar scan failed")),
                scoped.clone(),
                false,
                &policy,
                false,
                None,
            )
            .expect_err("an evaluation error must refuse the launch");
            assert_eq!(refusal.code, "preflight_error", "{rel}");
            assert_eq!(
                refusal.policy.decision,
                PreflightGateDecision::RequireOverride,
                "{rel}"
            );

            let mut degraded = clean_verdict();
            degraded.degraded = true;
            degraded.truncated = true;
            let refusal =
                evaluate_launch_gate_policy(Ok(degraded), scoped, true, &policy, false, None)
                    .expect_err("a degraded scan must refuse the launch");
            assert_eq!(refusal.code, "preflight_degraded", "{rel}");

            let refusal = evaluate_launch_gate_policy(
                Ok(clean_verdict()),
                InferredLaunchScope::default(),
                true,
                &policy,
                false,
                None,
            )
            .expect_err("an unscoped isolated launch must refuse");
            assert_eq!(refusal.code, "preflight_degraded", "{rel}");
        }
    }
}
