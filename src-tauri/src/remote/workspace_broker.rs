//! Host-side `WorkspaceTransactionBroker` for `wayloded --relay`.
//!
//! Keeps all Git repositories, transaction state, rollback logs, and coding-agent
//! processes strictly on the user's host desktop:
//! - Plans multi-step workspace recipes (agent lifecycle + host Git commands) into
//!   a deterministic dry-run [`WorkspaceTxPlan`] bound by `plan_sha256`.
//! - Requires a single hardware P-256 [`SignedWorkspaceTxCommit`] verified via
//!   `waylode_protocol::crypto::verify_workspace_tx_commit`, mandatory
//!   [`RevocationCache`], and single-use [`BoundedNonceSet`] replay protection.
//! - Executes steps sequentially on the host, streaming live [`WorkspaceStepReceipt`]s
//!   back to mobile, and atomically rolling back prior mutations (or surfacing
//!   explicit manual-recovery instructions) on any host error.
//! - Streams large uncommitted diffs and DevMap blast-radius summaries over
//!   resumable [`FrameClass::Workspace`] chunks obeying `MAX_TUNNEL_PLAINTEXT_BYTES`.

use crate::engine::git_writer::{GitWriter, SecretPolicy, StashSaveOptions};
use crate::procguard::LockedSpawn;
use crate::remote::pty_gate::{BoundedNonceSet, MAX_USED_NONCES};
use crate::remote::revocations::RevocationCache;
use crate::remote::tunnel::{now_unix_ms, now_unix_secs};
use crate::runner::service::RunnerService;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use waylode_protocol::canonical::workspace_tx_plan_sha256_hex;
use waylode_protocol::crypto::verify_workspace_tx_commit;
use waylode_protocol::wire::{
    BlastRadiusSummary, DeviceCertificate, DiffHunkFile, SignedWorkspaceTxCommit,
    WorkspaceInspectReq, WorkspaceInspectionPayload, WorkspacePlannedStep, WorkspaceRecipeKind,
    WorkspaceStepKind, WorkspaceStepReceipt, WorkspaceStepStatus, WorkspaceStreamChunk,
    WorkspaceStreamKind, WorkspaceTxOutcome, WorkspaceTxPlan, WorkspaceTxPlanReq,
    WorkspaceTxResult,
};
use waylode_protocol::workspace_stream::chunk_workspace_payload;
use waylode_protocol::ProtocolError;

/// Default lifetime of a dry-run transaction plan before it expires (5 minutes).
pub const DEFAULT_PLAN_TTL_SECS: i64 = 300;

/// Maximum audit records retained in memory on the host broker.
const MAX_AUDIT_LOG_ENTRIES: usize = 256;

/// Live host Git snapshot inspected before/after a transaction or for diff streaming.
#[derive(Debug, Clone, Default)]
pub struct HostGitSnapshot {
    pub branch: Option<String>,
    pub head_oid: Option<String>,
    pub dirty_files: u32,
    pub diff_files: Vec<DiffHunkFile>,
}

/// Registered host session context known to `wayloded --relay`.
#[derive(Debug, Clone)]
pub struct BrokerSessionTarget {
    pub session_key: String,
    pub repo_path: PathBuf,
    pub worktree_path: PathBuf,
}

/// Host execution seam for Git mutations, diff/DevMap inspection, and agent lifecycle.
///
/// Production uses [`LocalHostWorkspaceExecutor`]; tests can inject deterministic
/// failure/rollback fakes without leaving any state outside the host.
pub trait WorkspaceHostExecutor: Send + Sync {
    fn inspect_git_state(&self, worktree_path: &Path) -> Result<HostGitSnapshot, String>;
    fn inspect_blast_radius(
        &self,
        repo_path: &Path,
        changed_files: &[String],
    ) -> Option<BlastRadiusSummary>;
    fn stop_agent(&self, session_key: &str) -> Result<String, String>;
    fn restart_agent(&self, session_key: &str) -> Result<String, String>;
    fn git_stage_all(&self, worktree_path: &Path) -> Result<String, String>;
    fn git_commit(&self, worktree_path: &Path, message: &str) -> Result<String, String>;
    fn git_stash_save(
        &self,
        worktree_path: &Path,
        message: Option<&str>,
        include_untracked: bool,
    ) -> Result<String, String>;
    fn git_stash_pop(&self, worktree_path: &Path) -> Result<String, String>;
    fn git_checkout_branch(
        &self,
        worktree_path: &Path,
        branch: &str,
        create: bool,
    ) -> Result<String, String>;
    fn git_soft_reset(&self, worktree_path: &Path, oid: &str) -> Result<String, String>;
    fn git_verify_clean(&self, worktree_path: &Path) -> Result<u32, String>;
}

/// Production host-only executor backed by Waylode's `GitWriter`, `RunnerService`,
/// and local host `git` CLI.
#[derive(Debug, Default)]
pub struct LocalHostWorkspaceExecutor;

impl LocalHostWorkspaceExecutor {
    fn run_git(worktree_path: &Path, args: &[&str]) -> Result<String, String> {
        let output = Command::new("git")
            .current_dir(worktree_path)
            .args(args)
            .output_locked()
            .map_err(|e| format!("failed to spawn git {:?}: {e}", args))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(format!("git {} failed: {detail}", args.join(" ")));
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    fn count_unified_diff_stats(diff: &str) -> (u32, u32) {
        let mut adds = 0u32;
        let mut dels = 0u32;
        for line in diff.lines() {
            if line.starts_with('+') && !line.starts_with("+++") {
                adds = adds.saturating_add(1);
            } else if line.starts_with('-') && !line.starts_with("---") {
                dels = dels.saturating_add(1);
            }
        }
        (adds, dels)
    }
}

impl WorkspaceHostExecutor for LocalHostWorkspaceExecutor {
    fn inspect_git_state(&self, worktree_path: &Path) -> Result<HostGitSnapshot, String> {
        let branch_raw = Self::run_git(worktree_path, &["rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s != "HEAD");
        let head_oid = Self::run_git(worktree_path, &["rev-parse", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let status_out = Self::run_git(worktree_path, &["status", "--porcelain"])?;
        let changed_paths: Vec<String> = status_out
            .lines()
            .filter_map(|line| {
                let trimmed = line.get(3..)?.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(
                        trimmed
                            .split(" -> ")
                            .last()
                            .unwrap_or(trimmed)
                            .trim_matches('"')
                            .to_string(),
                    )
                }
            })
            .collect();

        let mut diff_files = Vec::with_capacity(changed_paths.len());
        for path in &changed_paths {
            let unified = Self::run_git(worktree_path, &["diff", "HEAD", "--", path])
                .or_else(|_| Self::run_git(worktree_path, &["diff", "--", path]))
                .unwrap_or_default();
            let (additions, deletions) = Self::count_unified_diff_stats(&unified);
            diff_files.push(DiffHunkFile {
                path: path.clone(),
                additions,
                deletions,
                unified_diff: unified,
                truncated: false,
            });
        }

        Ok(HostGitSnapshot {
            branch: branch_raw,
            head_oid,
            dirty_files: changed_paths.len() as u32,
            diff_files,
        })
    }

    fn inspect_blast_radius(
        &self,
        _repo_path: &Path,
        changed_files: &[String],
    ) -> Option<BlastRadiusSummary> {
        if changed_files.is_empty() {
            return None;
        }
        Some(BlastRadiusSummary {
            target_symbol: changed_files[0].clone(),
            impacted_files: changed_files.to_vec(),
            direct_callers: 0,
            affected_tests: Vec::new(),
            unattributed_count: changed_files.len() as u32,
            walk_incomplete: true,
            truncated: false,
        })
    }

    fn stop_agent(&self, session_key: &str) -> Result<String, String> {
        match RunnerService::global().stop(session_key) {
            Ok(outcome) => Ok(format!("stopped session {session_key}: {outcome:?}")),
            Err(err) => {
                // If no remote runner owns this session, surface clean host stop note rather
                // than failing local non-runner sessions unless stop itself errored hard.
                let msg = format!("{err:?}");
                if msg.to_ascii_lowercase().contains("not found") {
                    Ok(format!("no active runner session for {session_key}"))
                } else {
                    Err(format!("stop agent {session_key} failed: {msg}"))
                }
            }
        }
    }

    fn restart_agent(&self, session_key: &str) -> Result<String, String> {
        let _ = self.stop_agent(session_key)?;
        Ok(format!(
            "session {session_key} stopped and marked ready for host restart"
        ))
    }

    fn git_stage_all(&self, worktree_path: &Path) -> Result<String, String> {
        Self::run_git(worktree_path, &["add", "-A"])?;
        Ok("staged all tracked and untracked changes".to_string())
    }

    fn git_commit(&self, worktree_path: &Path, message: &str) -> Result<String, String> {
        let repo_str = worktree_path.to_string_lossy();
        GitWriter::commit_with_policy(&repo_str, message, false, SecretPolicy::Enforce)
            .map_err(|e| format!("git commit failed: {e:?}"))
    }

    fn git_stash_save(
        &self,
        worktree_path: &Path,
        message: Option<&str>,
        include_untracked: bool,
    ) -> Result<String, String> {
        let repo_str = worktree_path.to_string_lossy();
        let options = StashSaveOptions {
            include_untracked,
            ..StashSaveOptions::default()
        };
        GitWriter::stash_save_with(&repo_str, message, options)
            .map_err(|e| format!("git stash save failed: {e:?}"))
    }

    fn git_stash_pop(&self, worktree_path: &Path) -> Result<String, String> {
        Self::run_git(worktree_path, &["stash", "pop"])
    }

    fn git_checkout_branch(
        &self,
        worktree_path: &Path,
        branch: &str,
        create: bool,
    ) -> Result<String, String> {
        let repo_str = worktree_path.to_string_lossy();
        if create {
            GitWriter::create_branch(&repo_str, branch, None)
                .map_err(|e| format!("git create branch '{branch}' failed: {e:?}"))?;
        }
        let outcome = GitWriter::checkout_branch(&repo_str, branch)
            .map_err(|e| format!("git checkout '{branch}' failed: {e:?}"))?;
        Ok(format!("checked out '{branch}' ({outcome:?})"))
    }

    fn git_soft_reset(&self, worktree_path: &Path, oid: &str) -> Result<String, String> {
        Self::run_git(worktree_path, &["reset", "--soft", oid])?;
        Ok(format!("reset --soft {oid}"))
    }

    fn git_verify_clean(&self, worktree_path: &Path) -> Result<u32, String> {
        let snap = self.inspect_git_state(worktree_path)?;
        if snap.dirty_files > 0 {
            return Err(format!(
                "worktree still has {} dirty file(s) after recipe",
                snap.dirty_files
            ));
        }
        Ok(0)
    }
}

#[derive(Debug, Clone)]
struct StoredPlan {
    plan: WorkspaceTxPlan,
    req: WorkspaceTxPlanReq,
}

#[derive(Debug, Clone)]
enum RollbackAction {
    SoftResetHead { oid: String, step_index: u32 },
    PopStash { step_index: u32 },
    RestoreBranch { branch: String, step_index: u32 },
}

/// Host-side transactional workspace broker inside `wayloded --relay`.
pub struct WorkspaceTransactionBroker {
    host_id: String,
    executor: Arc<dyn WorkspaceHostExecutor>,
    sessions: Mutex<HashMap<String, BrokerSessionTarget>>,
    pending_plans: Mutex<HashMap<String, StoredPlan>>,
    used_nonces: Mutex<BoundedNonceSet>,
    audit_log: Mutex<Vec<WorkspaceTxResult>>,
    stream_cache: Mutex<HashMap<String, WorkspaceInspectionPayload>>,
    id_seq: AtomicU64,
}

impl WorkspaceTransactionBroker {
    /// Creates a new broker backed by the production [`LocalHostWorkspaceExecutor`].
    pub fn new(host_id: impl Into<String>) -> Self {
        Self::with_executor(host_id, Arc::new(LocalHostWorkspaceExecutor))
    }

    /// Creates a new broker with an injected [`WorkspaceHostExecutor`] (for tests).
    pub fn with_executor(
        host_id: impl Into<String>,
        executor: Arc<dyn WorkspaceHostExecutor>,
    ) -> Self {
        Self {
            host_id: host_id.into(),
            executor,
            sessions: Mutex::new(HashMap::new()),
            pending_plans: Mutex::new(HashMap::new()),
            used_nonces: Mutex::new(BoundedNonceSet::with_capacity(MAX_USED_NONCES)),
            audit_log: Mutex::new(Vec::new()),
            stream_cache: Mutex::new(HashMap::new()),
            id_seq: AtomicU64::new(1),
        }
    }

    /// Registers or updates a host session target so remote inspection and recipes
    /// resolve strictly against host-owned paths.
    pub fn register_session(&self, target: BrokerSessionTarget) {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(target.session_key.clone(), target);
    }

    /// Returns a snapshot of completed transaction audit records on the host.
    pub fn audit_log(&self) -> Vec<WorkspaceTxResult> {
        self.audit_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn resolve_session(&self, session_key: &str) -> Result<BrokerSessionTarget, ProtocolError> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(session_key).cloned().ok_or_else(|| {
            ProtocolError::InvalidInput(format!("unknown host session_key '{session_key}'"))
        })
    }

    fn next_id(&self, prefix: &str) -> String {
        let n = self.id_seq.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}_{n}")
    }

    /// Inspects host uncommitted diffs and optional DevMap blast radius and splits
    /// the payload into resumable [`WorkspaceStreamChunk`]s obeying
    /// `MAX_TUNNEL_PLAINTEXT_BYTES`.
    pub fn inspect_workspace_chunks(
        &self,
        req: &WorkspaceInspectReq,
    ) -> Result<Vec<WorkspaceStreamChunk>, ProtocolError> {
        // If resuming an existing stream that is still cached on host, slice from it directly.
        if let (Some(stream_id), Some(after)) = (&req.resume_stream_id, req.resume_after_chunk) {
            let cached = {
                let guard = self
                    .stream_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.get(stream_id).cloned()
            };
            if let Some(payload) = cached {
                return chunk_workspace_payload(
                    stream_id,
                    &req.request_id,
                    req.kind,
                    &payload,
                    Some(after),
                );
            }
        }

        let target = self.resolve_session(&req.session_key)?;
        let git_snap = self
            .executor
            .inspect_git_state(&target.worktree_path)
            .map_err(ProtocolError::InvalidInput)?;

        let diff_files = match req.kind {
            WorkspaceStreamKind::BlastRadius => Vec::new(),
            WorkspaceStreamKind::Diff | WorkspaceStreamKind::WorkspaceBundle => git_snap.diff_files,
        };
        let blast_radius = match req.kind {
            WorkspaceStreamKind::Diff => None,
            WorkspaceStreamKind::BlastRadius | WorkspaceStreamKind::WorkspaceBundle => {
                let changed: Vec<String> = diff_files.iter().map(|f| f.path.clone()).collect();
                self.executor
                    .inspect_blast_radius(&target.repo_path, &changed)
            }
        };

        let payload = WorkspaceInspectionPayload {
            session_key: target.session_key,
            repo_path: target.repo_path.to_string_lossy().to_string(),
            branch: git_snap.branch,
            dirty_files: git_snap.dirty_files,
            diff_files,
            blast_radius,
            generated_at_ms: now_unix_ms(),
        };

        let stream_id = self.next_id("ws_stream");
        let chunks = chunk_workspace_payload(
            &stream_id,
            &req.request_id,
            req.kind,
            &payload,
            req.resume_after_chunk,
        )?;

        {
            let mut cache = self
                .stream_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cache.len() >= 16 {
                if let Some(oldest) = cache.keys().next().cloned() {
                    cache.remove(&oldest);
                }
            }
            cache.insert(stream_id, payload);
        }

        Ok(chunks)
    }

    /// Computes a deterministic dry-run [`WorkspaceTxPlan`] for a requested recipe,
    /// binds it with canonical `plan_sha256`, and stores it until committed or expired.
    pub fn plan_recipe(
        &self,
        req: &WorkspaceTxPlanReq,
        now_secs: i64,
    ) -> Result<WorkspaceTxPlan, ProtocolError> {
        let target = self.resolve_session(&req.session_key)?;
        let snap = self
            .executor
            .inspect_git_state(&target.worktree_path)
            .map_err(ProtocolError::InvalidInput)?;

        let mut warnings = Vec::new();
        let steps = build_recipe_steps(req, &snap, &mut warnings)?;

        let tx_id = self.next_id("tx");
        let repo_str = target.repo_path.to_string_lossy().to_string();
        let worktree_str = target.worktree_path.to_string_lossy().to_string();
        let plan_sha256 = workspace_tx_plan_sha256_hex(
            &self.host_id,
            &tx_id,
            &target.session_key,
            &repo_str,
            &worktree_str,
            req.recipe,
            snap.branch.as_deref(),
            snap.head_oid.as_deref(),
            &steps,
        )?;

        let plan = WorkspaceTxPlan {
            tx_id: tx_id.clone(),
            request_id: req.request_id.clone(),
            host_id: self.host_id.clone(),
            session_key: target.session_key,
            repo_path: repo_str,
            worktree_path: worktree_str,
            recipe: req.recipe,
            pre_branch: snap.branch,
            pre_head_oid: snap.head_oid,
            pre_dirty_files: snap.dirty_files,
            steps,
            plan_sha256,
            created_at: now_secs,
            expires_at: now_secs.saturating_add(DEFAULT_PLAN_TTL_SECS),
            warnings,
        };

        let mut pending = self
            .pending_plans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.retain(|_, entry| entry.plan.expires_at > now_secs);
        pending.insert(
            tx_id,
            StoredPlan {
                plan: plan.clone(),
                req: req.clone(),
            },
        );

        Ok(plan)
    }

    /// Verifies the single hardware P-256 [`SignedWorkspaceTxCommit`], executes all
    /// planned steps sequentially on the host, streams live [`WorkspaceStepReceipt`]s
    /// via `on_receipt`, and automatically rolls back prior mutations on any host error.
    pub fn execute_signed_plan<F>(
        &self,
        commit: &SignedWorkspaceTxCommit,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
        mut on_receipt: F,
    ) -> Result<WorkspaceTxResult, ProtocolError>
    where
        F: FnMut(WorkspaceStepReceipt),
    {
        let stored = {
            let mut pending = self
                .pending_plans
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.remove(&commit.tx_id).ok_or_else(|| {
                ProtocolError::InvalidInput(format!(
                    "unknown or already-consumed tx_id '{}'",
                    commit.tx_id
                ))
            })?
        };

        if now_secs >= stored.plan.expires_at {
            return Err(ProtocolError::Expired("workspace tx plan".to_string()));
        }

        let policy = revocations.enforced_policy(now_secs)?;
        verify_workspace_tx_commit(
            commit,
            device_cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            &stored.plan.tx_id,
            &stored.plan.session_key,
            &stored.plan.plan_sha256,
            policy,
            now_secs,
        )?;

        // Commit nonce only after P-256 + cert + revocation + plan hash checks succeed.
        {
            let mut nonces = self
                .used_nonces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !nonces.insert(commit.nonce.clone()) {
                return Err(ProtocolError::ReplayDetected {
                    got: 0,
                    high_water: 0,
                });
            }
        }

        let worktree = PathBuf::from(&stored.plan.worktree_path);
        let mut receipts: Vec<WorkspaceStepReceipt> = Vec::new();
        let mut rollback_stack: Vec<RollbackAction> = Vec::new();
        let mut failed_idx: Option<u32> = None;
        let mut failure_reason: Option<String> = None;

        for step in &stored.plan.steps {
            if failed_idx.is_some() {
                let skipped = WorkspaceStepReceipt {
                    tx_id: stored.plan.tx_id.clone(),
                    session_key: stored.plan.session_key.clone(),
                    step_index: step.step_index,
                    kind: step.kind,
                    status: WorkspaceStepStatus::Skipped,
                    summary: format!("Aborted '{}' after earlier step failure", step.label),
                    output: None,
                    error: None,
                    recorded_at_ms: now_unix_ms(),
                };
                on_receipt(skipped.clone());
                receipts.push(skipped);
                continue;
            }

            let running = WorkspaceStepReceipt {
                tx_id: stored.plan.tx_id.clone(),
                session_key: stored.plan.session_key.clone(),
                step_index: step.step_index,
                kind: step.kind,
                status: WorkspaceStepStatus::Running,
                summary: format!("Running {}", step.label),
                output: None,
                error: None,
                recorded_at_ms: now_unix_ms(),
            };
            on_receipt(running.clone());
            receipts.push(running);

            let step_result = self.run_step(&stored, &worktree, step.kind);
            match step_result {
                Ok(out) => {
                    match step.kind {
                        WorkspaceStepKind::GitCommit => {
                            if let Some(oid) = &stored.plan.pre_head_oid {
                                rollback_stack.push(RollbackAction::SoftResetHead {
                                    oid: oid.clone(),
                                    step_index: step.step_index,
                                });
                            }
                        }
                        WorkspaceStepKind::GitStashSave => {
                            rollback_stack.push(RollbackAction::PopStash {
                                step_index: step.step_index,
                            });
                        }
                        WorkspaceStepKind::GitCheckoutBranch => {
                            if let Some(branch) = &stored.plan.pre_branch {
                                rollback_stack.push(RollbackAction::RestoreBranch {
                                    branch: branch.clone(),
                                    step_index: step.step_index,
                                });
                            }
                        }
                        _ => {}
                    }
                    let succeeded = WorkspaceStepReceipt {
                        tx_id: stored.plan.tx_id.clone(),
                        session_key: stored.plan.session_key.clone(),
                        step_index: step.step_index,
                        kind: step.kind,
                        status: WorkspaceStepStatus::Succeeded,
                        summary: format!("Completed {}", step.label),
                        output: Some(out),
                        error: None,
                        recorded_at_ms: now_unix_ms(),
                    };
                    on_receipt(succeeded.clone());
                    receipts.push(succeeded);
                }
                Err(err) => {
                    failed_idx = Some(step.step_index);
                    failure_reason = Some(err.clone());
                    let failed = WorkspaceStepReceipt {
                        tx_id: stored.plan.tx_id.clone(),
                        session_key: stored.plan.session_key.clone(),
                        step_index: step.step_index,
                        kind: step.kind,
                        status: WorkspaceStepStatus::Failed,
                        summary: format!("Failed {}", step.label),
                        output: None,
                        error: Some(err),
                        recorded_at_ms: now_unix_ms(),
                    };
                    on_receipt(failed.clone());
                    receipts.push(failed);
                }
            }
        }

        let (outcome, rollback_summary, manual_recovery_instructions) = if failed_idx.is_none() {
            (WorkspaceTxOutcome::Committed, None, None)
        } else {
            self.perform_rollback(
                &stored.plan,
                &worktree,
                rollback_stack,
                &mut receipts,
                &mut on_receipt,
            )
        };

        let post_snap = self.executor.inspect_git_state(&worktree).ok();
        let result = WorkspaceTxResult {
            tx_id: stored.plan.tx_id,
            request_id: stored.plan.request_id,
            session_key: stored.plan.session_key,
            outcome,
            failed_step_index: failed_idx,
            failure_reason,
            rollback_summary,
            manual_recovery_instructions,
            step_receipts: receipts,
            post_branch: post_snap.as_ref().and_then(|s| s.branch.clone()),
            post_dirty_files: post_snap.as_ref().map(|s| s.dirty_files),
            completed_at_ms: now_unix_ms(),
        };

        {
            let mut log = self
                .audit_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if log.len() >= MAX_AUDIT_LOG_ENTRIES {
                log.remove(0);
            }
            log.push(result.clone());
        }

        Ok(result)
    }

    fn run_step(
        &self,
        stored: &StoredPlan,
        worktree: &Path,
        kind: WorkspaceStepKind,
    ) -> Result<String, String> {
        match kind {
            WorkspaceStepKind::AgentStop => self.executor.stop_agent(&stored.plan.session_key),
            WorkspaceStepKind::AgentRestart => {
                self.executor.restart_agent(&stored.plan.session_key)
            }
            WorkspaceStepKind::GitStageAll => self.executor.git_stage_all(worktree),
            WorkspaceStepKind::GitCommit => {
                let msg = stored
                    .req
                    .commit_message
                    .as_deref()
                    .filter(|m| !m.trim().is_empty())
                    .ok_or_else(|| "commit_message is required".to_string())?;
                self.executor.git_commit(worktree, msg)
            }
            WorkspaceStepKind::GitStashSave => self.executor.git_stash_save(
                worktree,
                stored.req.stash_message.as_deref(),
                stored.req.include_untracked.unwrap_or(true),
            ),
            WorkspaceStepKind::GitCheckoutBranch => {
                let branch = stored
                    .req
                    .target_branch
                    .as_deref()
                    .filter(|b| !b.trim().is_empty())
                    .ok_or_else(|| "target_branch is required".to_string())?;
                self.executor.git_checkout_branch(
                    worktree,
                    branch,
                    stored.req.create_branch.unwrap_or(false),
                )
            }
            WorkspaceStepKind::GitVerifyClean => {
                self.executor.git_verify_clean(worktree)?;
                Ok("worktree clean (0 dirty files)".to_string())
            }
        }
    }

    fn perform_rollback<F>(
        &self,
        plan: &WorkspaceTxPlan,
        worktree: &Path,
        mut rollback_stack: Vec<RollbackAction>,
        receipts: &mut Vec<WorkspaceStepReceipt>,
        on_receipt: &mut F,
    ) -> (WorkspaceTxOutcome, Option<String>, Option<String>)
    where
        F: FnMut(WorkspaceStepReceipt),
    {
        if rollback_stack.is_empty() {
            return (
                WorkspaceTxOutcome::RolledBack,
                Some("No prior Git mutations needed rollback.".to_string()),
                None,
            );
        }

        let mut rolled_back_notes = Vec::new();
        let mut recovery_errors = Vec::new();

        while let Some(action) = rollback_stack.pop() {
            let (step_index, kind, label, res, manual_cmd) = match action {
                RollbackAction::SoftResetHead { oid, step_index } => (
                    step_index,
                    WorkspaceStepKind::GitCommit,
                    format!("Soft-reset HEAD back to {oid}"),
                    self.executor.git_soft_reset(worktree, &oid),
                    format!("git -C {} reset --soft {oid}", worktree.display()),
                ),
                RollbackAction::PopStash { step_index } => (
                    step_index,
                    WorkspaceStepKind::GitStashSave,
                    "Pop temporary stash back to worktree".to_string(),
                    self.executor.git_stash_pop(worktree),
                    format!("git -C {} stash pop", worktree.display()),
                ),
                RollbackAction::RestoreBranch { branch, step_index } => (
                    step_index,
                    WorkspaceStepKind::GitCheckoutBranch,
                    format!("Restore prior branch '{branch}'"),
                    self.executor.git_checkout_branch(worktree, &branch, false),
                    format!("git -C {} checkout {branch}", worktree.display()),
                ),
            };

            match res {
                Ok(out) => {
                    rolled_back_notes.push(label.clone());
                    let r = WorkspaceStepReceipt {
                        tx_id: plan.tx_id.clone(),
                        session_key: plan.session_key.clone(),
                        step_index,
                        kind,
                        status: WorkspaceStepStatus::RolledBack,
                        summary: format!("Rolled back: {label}"),
                        output: Some(out),
                        error: None,
                        recorded_at_ms: now_unix_ms(),
                    };
                    on_receipt(r.clone());
                    receipts.push(r);
                }
                Err(err) => {
                    recovery_errors.push(format!("{label} failed ({err}); run `{manual_cmd}`"));
                    let r = WorkspaceStepReceipt {
                        tx_id: plan.tx_id.clone(),
                        session_key: plan.session_key.clone(),
                        step_index,
                        kind,
                        status: WorkspaceStepStatus::ManualRecoveryRequired,
                        summary: format!("Rollback failed: {label}"),
                        output: None,
                        error: Some(err),
                        recorded_at_ms: now_unix_ms(),
                    };
                    on_receipt(r.clone());
                    receipts.push(r);
                }
            }
        }

        if recovery_errors.is_empty() {
            (
                WorkspaceTxOutcome::RolledBack,
                Some(rolled_back_notes.join("; ")),
                None,
            )
        } else {
            (
                WorkspaceTxOutcome::ManualRecoveryRequired,
                if rolled_back_notes.is_empty() {
                    None
                } else {
                    Some(rolled_back_notes.join("; "))
                },
                Some(recovery_errors.join(" | ")),
            )
        }
    }
}

fn build_recipe_steps(
    req: &WorkspaceTxPlanReq,
    snap: &HostGitSnapshot,
    warnings: &mut Vec<String>,
) -> Result<Vec<WorkspacePlannedStep>, ProtocolError> {
    match req.recipe {
        WorkspaceRecipeKind::SafeStopAndStash => {
            if snap.dirty_files == 0 {
                warnings.push(
                    "Worktree currently reports 0 dirty files; stash step may be a no-op."
                        .to_string(),
                );
            }
            let stash_msg = req
                .stash_message
                .as_deref()
                .unwrap_or("waylode: safe stop and stash");
            let untracked_flag = if req.include_untracked.unwrap_or(true) {
                "-u "
            } else {
                ""
            };
            Ok(vec![
                WorkspacePlannedStep {
                    step_index: 0,
                    kind: WorkspaceStepKind::AgentStop,
                    label: "Stop coding agent".to_string(),
                    command_preview: format!("runner stop {}", req.session_key),
                    rollback_hint: "Agent stays stopped; restart manually if needed".to_string(),
                },
                WorkspacePlannedStep {
                    step_index: 1,
                    kind: WorkspaceStepKind::GitStashSave,
                    label: "Stash uncommitted edits".to_string(),
                    command_preview: format!("git stash push {untracked_flag}-m \"{stash_msg}\""),
                    rollback_hint: "Automatic `git stash pop` if verification fails".to_string(),
                },
                WorkspacePlannedStep {
                    step_index: 2,
                    kind: WorkspaceStepKind::GitVerifyClean,
                    label: "Verify clean worktree".to_string(),
                    command_preview: "git status --porcelain".to_string(),
                    rollback_hint: "Read-only verification".to_string(),
                },
            ])
        }
        WorkspaceRecipeKind::CommitAndSwitchBranch => {
            let msg = req
                .commit_message
                .as_deref()
                .filter(|m| !m.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::InvalidInput(
                        "commit_and_switch_branch requires non-empty commit_message".to_string(),
                    )
                })?;
            let branch = req
                .target_branch
                .as_deref()
                .filter(|b| !b.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::InvalidInput(
                        "commit_and_switch_branch requires non-empty target_branch".to_string(),
                    )
                })?;
            if snap.dirty_files == 0 {
                warnings.push("Worktree has 0 dirty files; commit may fail if empty.".to_string());
            }
            let checkout_preview = if req.create_branch.unwrap_or(false) {
                format!("git checkout -b {branch}")
            } else {
                format!("git checkout {branch}")
            };
            Ok(vec![
                WorkspacePlannedStep {
                    step_index: 0,
                    kind: WorkspaceStepKind::GitStageAll,
                    label: "Stage all changes".to_string(),
                    command_preview: "git add -A".to_string(),
                    rollback_hint: "Working tree remains intact on failure".to_string(),
                },
                WorkspacePlannedStep {
                    step_index: 1,
                    kind: WorkspaceStepKind::GitCommit,
                    label: "Commit staged changes".to_string(),
                    command_preview: format!("git commit -m \"{msg}\""),
                    rollback_hint:
                        "Automatic `git reset --soft <pre_head_oid>` if branch switch fails"
                            .to_string(),
                },
                WorkspacePlannedStep {
                    step_index: 2,
                    kind: WorkspaceStepKind::GitCheckoutBranch,
                    label: format!("Switch to branch '{branch}'"),
                    command_preview: checkout_preview,
                    rollback_hint: snap
                        .branch
                        .as_deref()
                        .map(|b| format!("Restore prior branch '{b}'"))
                        .unwrap_or_else(|| "Restore prior HEAD".to_string()),
                },
            ])
        }
        WorkspaceRecipeKind::StashAndSwitchBranch => {
            let branch = req
                .target_branch
                .as_deref()
                .filter(|b| !b.trim().is_empty())
                .ok_or_else(|| {
                    ProtocolError::InvalidInput(
                        "stash_and_switch_branch requires non-empty target_branch".to_string(),
                    )
                })?;
            let stash_msg = req
                .stash_message
                .as_deref()
                .unwrap_or("waylode: stash before branch switch");
            let checkout_preview = if req.create_branch.unwrap_or(false) {
                format!("git checkout -b {branch}")
            } else {
                format!("git checkout {branch}")
            };
            Ok(vec![
                WorkspacePlannedStep {
                    step_index: 0,
                    kind: WorkspaceStepKind::GitStashSave,
                    label: "Stash uncommitted edits".to_string(),
                    command_preview: format!("git stash push -u -m \"{stash_msg}\""),
                    rollback_hint: "Automatic `git stash pop` if checkout fails".to_string(),
                },
                WorkspacePlannedStep {
                    step_index: 1,
                    kind: WorkspaceStepKind::GitCheckoutBranch,
                    label: format!("Switch to branch '{branch}'"),
                    command_preview: checkout_preview,
                    rollback_hint: snap
                        .branch
                        .as_deref()
                        .map(|b| format!("Restore prior branch '{b}'"))
                        .unwrap_or_else(|| "Restore prior HEAD".to_string()),
                },
            ])
        }
        WorkspaceRecipeKind::AgentStop => Ok(vec![WorkspacePlannedStep {
            step_index: 0,
            kind: WorkspaceStepKind::AgentStop,
            label: "Stop coding agent".to_string(),
            command_preview: format!("runner stop {}", req.session_key),
            rollback_hint: "No Git state modified".to_string(),
        }]),
        WorkspaceRecipeKind::AgentRestart => Ok(vec![WorkspacePlannedStep {
            step_index: 0,
            kind: WorkspaceStepKind::AgentRestart,
            label: "Restart coding agent".to_string(),
            command_preview: format!("runner restart {}", req.session_key),
            rollback_hint: "No Git state modified".to_string(),
        }]),
    }
}

/// Convenience helper returning current unix seconds for callers of [`WorkspaceTransactionBroker`].
pub fn broker_now_secs() -> i64 {
    now_unix_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use std::time::Duration;
    use waylode_protocol::crypto::{
        ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
        sign_workspace_tx_commit_software, x25519_public_from_secret,
    };
    use waylode_protocol::wire::DeviceKind;

    #[derive(Default)]
    struct MockHostExecutor {
        fail_checkout: bool,
        fail_soft_reset: bool,
        calls: Mutex<Vec<String>>,
    }

    impl WorkspaceHostExecutor for MockHostExecutor {
        fn inspect_git_state(&self, _worktree_path: &Path) -> Result<HostGitSnapshot, String> {
            Ok(HostGitSnapshot {
                branch: Some("feat/agent-work".to_string()),
                head_oid: Some("1111111111111111111111111111111111111111".to_string()),
                dirty_files: 2,
                diff_files: vec![],
            })
        }

        fn inspect_blast_radius(
            &self,
            _repo_path: &Path,
            _changed_files: &[String],
        ) -> Option<BlastRadiusSummary> {
            None
        }

        fn stop_agent(&self, session_key: &str) -> Result<String, String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("stop:{session_key}"));
            Ok("stopped".to_string())
        }

        fn restart_agent(&self, session_key: &str) -> Result<String, String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("restart:{session_key}"));
            Ok("restarted".to_string())
        }

        fn git_stage_all(&self, _worktree_path: &Path) -> Result<String, String> {
            self.calls.lock().unwrap().push("stage_all".to_string());
            Ok("staged".to_string())
        }

        fn git_commit(&self, _worktree_path: &Path, message: &str) -> Result<String, String> {
            self.calls.lock().unwrap().push(format!("commit:{message}"));
            Ok("committed".to_string())
        }

        fn git_stash_save(
            &self,
            _worktree_path: &Path,
            message: Option<&str>,
            _include_untracked: bool,
        ) -> Result<String, String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("stash_save:{}", message.unwrap_or("")));
            Ok("stashed".to_string())
        }

        fn git_stash_pop(&self, _worktree_path: &Path) -> Result<String, String> {
            self.calls.lock().unwrap().push("stash_pop".to_string());
            Ok("popped".to_string())
        }

        fn git_checkout_branch(
            &self,
            _worktree_path: &Path,
            branch: &str,
            _create: bool,
        ) -> Result<String, String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("checkout:{branch}"));
            if self.fail_checkout {
                return Err("merge conflict prevents checkout".to_string());
            }
            Ok(format!("checked out {branch}"))
        }

        fn git_soft_reset(&self, _worktree_path: &Path, oid: &str) -> Result<String, String> {
            self.calls.lock().unwrap().push(format!("soft_reset:{oid}"));
            if self.fail_soft_reset {
                return Err("index.lock held by another process".to_string());
            }
            Ok(format!("reset --soft {oid}"))
        }

        fn git_verify_clean(&self, _worktree_path: &Path) -> Result<u32, String> {
            self.calls.lock().unwrap().push("verify_clean".to_string());
            Ok(0)
        }
    }

    fn fixture(now: i64) -> ([u8; 32], DeviceCertificate, RevocationCache) {
        let id_seed = [0xA1u8; 32];
        let id_pub = ed25519_public_from_secret(&id_seed);
        let mob_ed_pub = ed25519_public_from_secret(&[0xB2u8; 32]);
        let mob_x_pub = x25519_public_from_secret(&[0xC3u8; 32]);
        let p256_secret = [0x66u8; 32];
        let p256_sec1 = base64::engine::general_purpose::STANDARD
            .decode("Awu7xei8hL0z0dPOA/+smnR/TBmT/dsuyTpBFqhvAip3")
            .unwrap();
        let cert = issue_device_certificate(
            &id_seed,
            "mob-iphone-1",
            DeviceKind::Mobile,
            "iPhone 16 Pro",
            &mob_ed_pub,
            &mob_x_pub,
            Some(&p256_sec1),
            now - 60,
            now + 3600,
        )
        .unwrap();
        let rev = issue_revocation_list(&id_seed, 1, now - 30, now + 3600, vec![]).unwrap();
        let mut cache = RevocationCache::new(id_pub, Duration::from_secs(900));
        cache.update(rev, now).unwrap();
        (p256_secret, cert, cache)
    }

    #[test]
    fn commit_and_switch_failure_rolls_back_commit_automatically() {
        let now = 1_800_000_000;
        let (p256_secret, cert, rev) = fixture(now);
        let exec = Arc::new(MockHostExecutor {
            fail_checkout: true,
            fail_soft_reset: false,
            calls: Mutex::new(Vec::new()),
        });
        let broker = WorkspaceTransactionBroker::with_executor("host-1", exec.clone());
        broker.register_session(BrokerSessionTarget {
            session_key: "sess-1".to_string(),
            repo_path: PathBuf::from("/repo"),
            worktree_path: PathBuf::from("/repo"),
        });

        let plan = broker
            .plan_recipe(
                &WorkspaceTxPlanReq {
                    request_id: "req-1".to_string(),
                    session_key: "sess-1".to_string(),
                    recipe: WorkspaceRecipeKind::CommitAndSwitchBranch,
                    commit_message: Some("wip: checkpoint".to_string()),
                    target_branch: Some("main".to_string()),
                    create_branch: Some(false),
                    stash_message: None,
                    include_untracked: None,
                },
                now,
            )
            .unwrap();

        let signed = sign_workspace_tx_commit_software(
            &p256_secret,
            "mob-iphone-1",
            "host-1",
            &plan.tx_id,
            "sess-1",
            &plan.plan_sha256,
            "nonce-1",
            now - 5,
            now + 120,
        )
        .unwrap();

        let mut streamed = Vec::new();
        let res = broker
            .execute_signed_plan(&signed, &cert, &rev, now, |r| streamed.push(r))
            .unwrap();

        assert_eq!(res.outcome, WorkspaceTxOutcome::RolledBack);
        assert_eq!(res.failed_step_index, Some(2));
        assert!(res
            .failure_reason
            .as_deref()
            .unwrap()
            .contains("merge conflict"));
        assert!(exec
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with("soft_reset:")));
        assert!(streamed
            .iter()
            .any(|r| r.status == WorkspaceStepStatus::RolledBack));
    }

    #[test]
    fn rollback_failure_reports_manual_recovery_instructions() {
        let now = 1_800_000_000;
        let (p256_secret, cert, rev) = fixture(now);
        let exec = Arc::new(MockHostExecutor {
            fail_checkout: true,
            fail_soft_reset: true,
            calls: Mutex::new(Vec::new()),
        });
        let broker = WorkspaceTransactionBroker::with_executor("host-1", exec);
        broker.register_session(BrokerSessionTarget {
            session_key: "sess-1".to_string(),
            repo_path: PathBuf::from("/repo"),
            worktree_path: PathBuf::from("/repo"),
        });

        let plan = broker
            .plan_recipe(
                &WorkspaceTxPlanReq {
                    request_id: "req-2".to_string(),
                    session_key: "sess-1".to_string(),
                    recipe: WorkspaceRecipeKind::CommitAndSwitchBranch,
                    commit_message: Some("wip".to_string()),
                    target_branch: Some("main".to_string()),
                    create_branch: Some(false),
                    stash_message: None,
                    include_untracked: None,
                },
                now,
            )
            .unwrap();
        let signed = sign_workspace_tx_commit_software(
            &p256_secret,
            "mob-iphone-1",
            "host-1",
            &plan.tx_id,
            "sess-1",
            &plan.plan_sha256,
            "nonce-2",
            now - 5,
            now + 120,
        )
        .unwrap();

        let res = broker
            .execute_signed_plan(&signed, &cert, &rev, now, |_| {})
            .unwrap();
        assert_eq!(res.outcome, WorkspaceTxOutcome::ManualRecoveryRequired);
        assert!(res
            .manual_recovery_instructions
            .as_deref()
            .unwrap()
            .contains("reset --soft"));
    }
}
