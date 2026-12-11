//! Local-first, standard-Git pull request orchestration primitive.
//!
//! Prepares and executes standard Git push + `gh pr` handoffs from local
//! branches and worktrees without proprietary VCS lock-in or cloud-only state:
//! - [`plan_pr_handoff`] inspects the local repository (HEAD/branch, base
//!   branch, ahead/behind counts, diff summary, locked-in branch status,
//!   quarantined ODB dry-run mergeability against base, configured standard Git
//!   remote) and computes exact `git`/`gh` argvs plus a deterministic SHA-256
//!   `plan_digest` without mutating any local or remote ref.
//! - [`execute_pr_handoff`] enforces an explicit fail-closed confirmation gate
//!   before any remote-mutating or destructive operation: the caller must pass
//!   `confirm: true` AND an `expected_plan_digest` matching the freshly
//!   recomputed plan (rejecting stale plans if HEAD or base moved), locked-in
//!   branches are never deleted or force-pushed, and every exact argv is judged
//!   by [`crate::harness::guard_command`] before execution.

use crate::engine::git_cli::{git_captured, git_text, git_text_network, validate_repo};
use crate::engine::git_reader::compute_default_base;
use crate::engine::git_writer::validate_ref_name;
use crate::engine::land_queue::{simulate_batch, DryRunLaneOutcome, LandRequest};
use crate::engine::worktree::check_branch_locked_in;
use crate::github::{
    pick_named_github_remote, pr_action_argv, run_pr_action, PrAction, PrMergeMethod,
    PrReviewVerdict,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

/// Orchestration action requested by an agent or operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrOrchestrateAction {
    /// Read-only local-first handoff plan (commits, dry-run mergeability,
    /// locked-in status, exact planned commands, and confirmation digest).
    Plan,
    /// Push branch (when requested) and open a pull request via `gh pr create`.
    Create,
    /// Merge an open pull request pinned to its reviewed head OID via `gh pr merge`.
    Merge,
    /// Submit a pull request review via `gh pr review`.
    Review,
}

impl PrOrchestrateAction {
    pub const NAMES: [&'static str; 4] = ["plan", "create", "merge", "review"];

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "plan" => Ok(Self::Plan),
            "create" => Ok(Self::Create),
            "merge" => Ok(Self::Merge),
            "review" => Ok(Self::Review),
            other => Err(format!(
                "unknown pr orchestrate action {other:?}; expected one of {:?}",
                Self::NAMES
            )),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Create => "create",
            Self::Merge => "merge",
            Self::Review => "review",
        }
    }

    #[must_use]
    pub fn is_remote_mutating(self) -> bool {
        !matches!(self, Self::Plan)
    }
}

/// Request payload for [`plan_pr_handoff`] and [`execute_pr_handoff`].
#[derive(Debug, Clone)]
pub struct PrOrchestrateRequest {
    pub repo_path: String,
    pub action: PrOrchestrateAction,
    pub head_branch: Option<String>,
    pub base_branch: Option<String>,
    pub remote: Option<String>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub draft: bool,
    pub push_before_create: bool,
    pub pr_number: Option<u64>,
    pub merge_method: PrMergeMethod,
    pub delete_branch: bool,
    pub review_verdict: PrReviewVerdict,
    /// Must be `true` (alongside a matching `expected_plan_digest`) before any
    /// remote-mutating or destructive action executes.
    pub confirm: bool,
    /// SHA-256 digest returned by a prior `plan` or `approval_required` response.
    pub expected_plan_digest: Option<String>,
}

/// Read-only local-first handoff plan and verification summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrHandoffPlan {
    pub action: PrOrchestrateAction,
    pub repo_root: String,
    pub remote_name: Option<String>,
    pub github_repo: Option<String>,
    pub head_branch: String,
    pub head_oid: String,
    pub base_branch: String,
    pub base_oid: Option<String>,
    pub ahead_count: usize,
    pub behind_count: usize,
    pub commit_subjects: Vec<String>,
    pub locked_in_reason: Option<String>,
    pub merge_simulation: Option<DryRunLaneOutcome>,
    pub planned_commands: Vec<Vec<String>>,
    pub requires_confirmation: bool,
    pub plan_digest: String,
    pub warnings: Vec<String>,
}

/// Recorded execution output for a single approved standard Git / `gh` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutedCommand {
    pub argv: Vec<String>,
    pub output: String,
}

/// Result of [`execute_pr_handoff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrOrchestrateResult {
    pub executed: bool,
    pub approval_required: bool,
    pub plan: PrHandoffPlan,
    pub executed_commands: Vec<ExecutedCommand>,
    pub message: String,
}

fn resolve_head_branch(repo: &Path, requested: Option<&str>) -> Result<String, CommandError> {
    if let Some(name) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        validate_ref_name(name)?;
        return Ok(name.to_string());
    }
    let sym = git_text(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map_err(|_| CommandError::plain("HEAD is detached; specify head_branch explicitly"))?;
    let branch = sym.trim().to_string();
    validate_ref_name(&branch)?;
    Ok(branch)
}

fn resolve_base_branch(repo: &Path, requested: Option<&str>) -> Result<String, CommandError> {
    if let Some(name) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        validate_ref_name(name)?;
        return Ok(name.to_string());
    }
    Ok(compute_default_base(repo)
        .checked()
        .ok()
        .and_then(|d| d.base.map(|(n, _)| n))
        .unwrap_or_else(|| "main".to_string()))
}

fn parse_ahead_behind(repo: &Path, base_ref: &str, head_ref: &str) -> (usize, usize) {
    let range = format!("{base_ref}...{head_ref}");
    let Ok(out) = git_text(repo, &["rev-list", "--left-right", "--count", &range]) else {
        return (0, 0);
    };
    let mut parts = out.split_whitespace();
    let behind = parts
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let ahead = parts
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    (ahead, behind)
}

fn discover_remote_name(
    repo: &Path,
    requested: Option<&str>,
) -> Result<Option<String>, CommandError> {
    if let Some(name) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if name.starts_with('-') || name.contains(char::is_whitespace) {
            return Err(format!("Invalid remote name {name:?}").into());
        }
        return Ok(Some(name.to_string()));
    }
    let remotes_raw = git_text(repo, &["remote"]).unwrap_or_default();
    let remotes: Vec<&str> = remotes_raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if remotes.contains(&"origin") {
        return Ok(Some("origin".to_string()));
    }
    Ok(remotes.first().map(|s| (*s).to_string()))
}

fn compute_plan_digest(
    action: PrOrchestrateAction,
    repo_root: &str,
    remote_name: Option<&str>,
    head_branch: &str,
    head_oid: &str,
    base_branch: &str,
    base_oid: Option<&str>,
    planned_commands: &[Vec<String>],
) -> String {
    let payload = serde_json::json!({
        "v": 1,
        "action": action.as_str(),
        "repo_root": repo_root,
        "remote_name": remote_name,
        "head_branch": head_branch,
        "head_oid": head_oid,
        "base_branch": base_branch,
        "base_oid": base_oid,
        "planned_commands": planned_commands,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Build a strictly local-first, read-only PR handoff plan without mutating any
/// local or remote ref.
pub fn plan_pr_handoff(req: &PrOrchestrateRequest) -> Result<PrHandoffPlan, CommandError> {
    let repo = validate_repo(&req.repo_path)?;
    let repo_root = repo.to_string_lossy().into_owned();
    let head_branch = resolve_head_branch(&repo, req.head_branch.as_deref())?;
    let base_branch = resolve_base_branch(&repo, req.base_branch.as_deref())?;

    let head_ref = format!("refs/heads/{head_branch}");
    let head_oid = git_text(
        &repo,
        &["rev-parse", "--verify", &format!("{head_ref}^{{commit}}")],
    )?
    .trim()
    .to_string();

    let base_ref = format!("refs/heads/{base_branch}");
    let base_oid = git_text(
        &repo,
        &["rev-parse", "--verify", &format!("{base_ref}^{{commit}}")],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty());

    let (ahead_count, behind_count) = if base_oid.is_some() {
        parse_ahead_behind(&repo, &base_ref, &head_ref)
    } else {
        (0, 0)
    };

    let commit_subjects: Vec<String> = if base_oid.is_some() {
        let range = format!("{base_ref}..{head_ref}");
        git_text(&repo, &["log", "--format=%s", "-n", "20", &range])
            .ok()
            .map(|raw| {
                raw.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let locked_in_reason = check_branch_locked_in(&repo, &head_branch)?;

    // Local dry-run mergeability preview using quarantined ODB (`git merge-tree`).
    let mut warnings = Vec::new();
    let merge_simulation = if base_oid.is_some() && head_branch != base_branch {
        let sim_req = LandRequest::new(&repo, &head_branch, &base_branch, &head_oid);
        match simulate_batch(&repo, &base_branch, &[sim_req]) {
            Ok(report) => report.outcomes.into_iter().next(),
            Err(err) => {
                warnings.push(format!("Dry-run merge preview unavailable: {err}"));
                None
            }
        }
    } else {
        None
    };

    let remote_v = git_text(&repo, &["remote", "-v"]).unwrap_or_default();
    let named_github = pick_named_github_remote(&remote_v);
    let remote_name = match req
        .remote
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(explicit) => discover_remote_name(&repo, Some(explicit))?,
        None => named_github
            .as_ref()
            .map(|r| r.name.clone())
            .or(discover_remote_name(&repo, None)?),
    };
    let github_repo = named_github.as_ref().map(|r| r.github.slug());

    let mut planned_commands: Vec<Vec<String>> = Vec::new();
    if let Some(ref remote) = remote_name {
        if matches!(
            req.action,
            PrOrchestrateAction::Plan | PrOrchestrateAction::Create
        ) && req.push_before_create
        {
            // Never use --force or --force-with-lease; standard fast-forward push only.
            planned_commands.push(vec![
                "git".to_string(),
                "push".to_string(),
                "-u".to_string(),
                remote.clone(),
                format!("refs/heads/{head_branch}:refs/heads/{head_branch}"),
            ]);
        }
    } else if matches!(
        req.action,
        PrOrchestrateAction::Plan | PrOrchestrateAction::Create
    ) {
        warnings
            .push("No Git remote configured; push and PR creation require a remote.".to_string());
    }

    match req.action {
        PrOrchestrateAction::Plan | PrOrchestrateAction::Create => {
            if let Some(ref gh) = named_github {
                let title = req
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| commit_subjects.first().cloned())
                    .unwrap_or_else(|| format!("Merge {head_branch} into {base_branch}"));
                let body = req.body.clone().unwrap_or_default();
                let pr_action = PrAction::Create {
                    title,
                    body,
                    base: base_branch.clone(),
                    draft: req.draft,
                };
                match pr_action_argv(&gh.github, &pr_action, Some(&head_branch)) {
                    Ok(argv) => planned_commands.push(argv),
                    Err(err) => {
                        if req.action == PrOrchestrateAction::Create {
                            return Err(err);
                        }
                        warnings.push(err.into_message());
                    }
                }
            } else if req.action == PrOrchestrateAction::Create {
                return Err("No GitHub remote configured for `gh pr create`".into());
            } else {
                warnings.push(
                    "No GitHub remote detected; only standard `git push` command planned."
                        .to_string(),
                );
            }
        }
        PrOrchestrateAction::Merge => {
            if req.delete_branch && locked_in_reason.is_some() {
                return Err(format!(
                    "locked_branch_refused: cannot delete locked-in branch {head_branch:?} ({})",
                    locked_in_reason.as_deref().unwrap_or("locked")
                )
                .into());
            }
            let gh = named_github.as_ref().ok_or_else(|| {
                CommandError::plain("No GitHub remote configured for `gh pr merge`")
            })?;
            let number = req
                .pr_number
                .filter(|&n| n > 0)
                .ok_or_else(|| CommandError::plain("pr_number is required for merge"))?;
            let pr_action = PrAction::Merge {
                number,
                method: req.merge_method,
                delete_branch: req.delete_branch,
                head_oid: head_oid.clone(),
            };
            planned_commands.push(pr_action_argv(&gh.github, &pr_action, None)?);
        }
        PrOrchestrateAction::Review => {
            let gh = named_github.as_ref().ok_or_else(|| {
                CommandError::plain("No GitHub remote configured for `gh pr review`")
            })?;
            let number = req
                .pr_number
                .filter(|&n| n > 0)
                .ok_or_else(|| CommandError::plain("pr_number is required for review"))?;
            let pr_action = PrAction::Review {
                number,
                verdict: req.review_verdict,
                body: req.body.clone().unwrap_or_default(),
            };
            planned_commands.push(pr_action_argv(&gh.github, &pr_action, None)?);
        }
    }

    if let Some(ref sim) = merge_simulation {
        if !sim.conflict_paths.is_empty() {
            warnings.push(format!(
                "Dry-run merge into {base_branch} detected {} conflicting file(s): {}",
                sim.conflict_total,
                sim.conflict_paths
                    .iter()
                    .take(5)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }

    // Check if the working tree has uncommitted changes (warn, never silently stage/push).
    if let Ok(status) = git_captured(&repo, &["status", "--porcelain"]) {
        if status.success && !status.stdout.iter().all(|b| b.is_ascii_whitespace()) {
            warnings.push(
                "Working tree has uncommitted changes; only committed HEAD state will be pushed."
                    .to_string(),
            );
        }
    }

    let plan_digest = compute_plan_digest(
        req.action,
        &repo_root,
        remote_name.as_deref(),
        &head_branch,
        &head_oid,
        &base_branch,
        base_oid.as_deref(),
        &planned_commands,
    );

    Ok(PrHandoffPlan {
        action: req.action,
        repo_root,
        remote_name,
        github_repo,
        head_branch,
        head_oid,
        base_branch,
        base_oid,
        ahead_count,
        behind_count,
        commit_subjects,
        locked_in_reason,
        merge_simulation,
        planned_commands,
        requires_confirmation: req.action.is_remote_mutating(),
        plan_digest,
        warnings,
    })
}

/// Orchestrate a standard Git / PR handoff with a strict fail-closed
/// confirmation gate on every remote-mutating or destructive operation.
pub fn execute_pr_handoff(req: &PrOrchestrateRequest) -> Result<PrOrchestrateResult, CommandError> {
    let plan = plan_pr_handoff(req)?;
    if !req.action.is_remote_mutating() {
        return Ok(PrOrchestrateResult {
            executed: false,
            approval_required: false,
            plan,
            executed_commands: Vec::new(),
            message:
                "Read-only PR handoff plan computed locally without mutating any ref or remote."
                    .to_string(),
        });
    }

    // Fail closed: require explicit confirmation AND a matching plan_digest
    // so a stale approval after HEAD or base moved can never execute.
    if !req.confirm {
        return Ok(PrOrchestrateResult {
            executed: false,
            approval_required: true,
            plan,
            executed_commands: Vec::new(),
            message: "Explicit confirmation required before executing remote-mutating Git/PR commands. Re-submit with confirm: true and expected_plan_digest matching plan.plan_digest."
                .to_string(),
        });
    }

    let expected = req
        .expected_plan_digest
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CommandError::plain(
                "confirmation_required: expected_plan_digest must match plan.plan_digest when confirm is true",
            )
        })?;
    if expected != plan.plan_digest {
        return Err(format!(
            "plan_stale: expected_plan_digest ({expected}) does not match current plan_digest ({}); re-run action 'plan' to review updated state",
            plan.plan_digest
        )
        .into());
    }

    if req.delete_branch && plan.locked_in_reason.is_some() {
        return Err(format!(
            "locked_branch_refused: cannot delete locked-in branch {:?}",
            plan.head_branch
        )
        .into());
    }

    // Policy-gate every exact planned argv before executing any step.
    for argv in &plan.planned_commands {
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        crate::harness::guard_command(&req.repo_path, &refs).map_err(CommandError::plain)?;
    }

    let repo = validate_repo(&req.repo_path)?;
    let mut executed_commands = Vec::with_capacity(plan.planned_commands.len());
    for argv in &plan.planned_commands {
        let output = match argv.first().map(String::as_str) {
            Some("git") => {
                let git_args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
                git_text_network(&repo, &git_args)?
            }
            Some("gh") => run_pr_action(&req.repo_path, argv)?,
            other => {
                return Err(format!("Unsupported orchestration program {other:?}").into());
            }
        };
        executed_commands.push(ExecutedCommand {
            argv: argv.clone(),
            output,
        });
    }

    Ok(PrOrchestrateResult {
        executed: true,
        approval_required: false,
        plan,
        executed_commands,
        message: "Approved PR handoff commands executed successfully.".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::land_queue::DryRunLaneStatus;
    use crate::test_support::git_in;

    fn git_out(repo: &Path, args: &[&str]) -> String {
        git_text(repo, args).unwrap().trim().to_string()
    }

    fn setup_repo_with_feature() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-b", "main"]);
        git_in(&repo, &["config", "user.name", "Waylode Test"]);
        git_in(&repo, &["config", "user.email", "test@waylode.dev"]);
        git_in(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/example-org/example-repo.git",
            ],
        );
        std::fs::write(repo.join("shared.txt"), "base line\n").unwrap();
        git_in(&repo, &["add", "shared.txt"]);
        git_in(&repo, &["commit", "-m", "chore: initial commit"]);

        git_in(&repo, &["checkout", "-b", "feat/agent-pr", "main"]);
        std::fs::write(repo.join("feature.txt"), "agent feature\n").unwrap();
        git_in(&repo, &["add", "feature.txt"]);
        git_in(&repo, &["commit", "-m", "feat: add agent feature"]);

        (dir, repo)
    }

    #[test]
    fn plan_pr_handoff_runs_locally_and_simulates_mergeability_without_mutation() {
        let (_dir, repo) = setup_repo_with_feature();
        let req = PrOrchestrateRequest {
            repo_path: repo.to_str().unwrap().to_string(),
            action: PrOrchestrateAction::Plan,
            head_branch: Some("feat/agent-pr".to_string()),
            base_branch: Some("main".to_string()),
            remote: None,
            title: Some("feat: agent PR".to_string()),
            body: Some("Automated PR handoff".to_string()),
            draft: true,
            push_before_create: true,
            pr_number: None,
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            review_verdict: PrReviewVerdict::Comment,
            confirm: false,
            expected_plan_digest: None,
        };

        let result = execute_pr_handoff(&req).expect("plan succeeds locally");
        assert!(!result.executed);
        assert!(!result.approval_required);
        assert_eq!(result.plan.ahead_count, 1);
        assert_eq!(result.plan.behind_count, 0);
        assert_eq!(
            result.plan.github_repo.as_deref(),
            Some("example-org/example-repo")
        );
        assert_eq!(result.plan.planned_commands.len(), 2);
        assert_eq!(result.plan.planned_commands[0][0], "git");
        assert_eq!(result.plan.planned_commands[0][1], "push");
        assert_eq!(result.plan.planned_commands[1][0], "gh");
        assert_eq!(result.plan.planned_commands[1][1], "pr");
        assert_eq!(result.plan.planned_commands[1][2], "create");
        assert!(result.plan.planned_commands[1].contains(&"--draft".to_string()));
        assert_eq!(result.plan.plan_digest.len(), 64);

        let sim = result
            .plan
            .merge_simulation
            .as_ref()
            .expect("merge simulation present");
        assert_eq!(sim.status, DryRunLaneStatus::WouldLand);
        assert!(sim.conflict_paths.is_empty());
    }

    #[test]
    fn execute_pr_handoff_fails_closed_without_confirmation_or_when_plan_is_stale() {
        let (_dir, repo) = setup_repo_with_feature();
        let mut req = PrOrchestrateRequest {
            repo_path: repo.to_str().unwrap().to_string(),
            action: PrOrchestrateAction::Create,
            head_branch: Some("feat/agent-pr".to_string()),
            base_branch: Some("main".to_string()),
            remote: None,
            title: Some("feat: gated PR".to_string()),
            body: Some("Needs approval".to_string()),
            draft: false,
            push_before_create: true,
            pr_number: None,
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            review_verdict: PrReviewVerdict::Comment,
            confirm: false,
            expected_plan_digest: None,
        };

        // 1. confirm=false -> approval_required, nothing executed.
        let unconfirmed = execute_pr_handoff(&req).expect("returns approval_required");
        assert!(!unconfirmed.executed);
        assert!(unconfirmed.approval_required);
        assert!(unconfirmed.executed_commands.is_empty());
        let first_digest = unconfirmed.plan.plan_digest.clone();

        // 2. confirm=true without expected_plan_digest -> refused.
        req.confirm = true;
        let err = execute_pr_handoff(&req).expect_err("missing digest must fail closed");
        assert!(err.message().contains("expected_plan_digest"), "{err:?}");

        // 3. Move HEAD on the branch so the previously approved digest is stale -> refused.
        std::fs::write(repo.join("extra.txt"), "moved head\n").unwrap();
        git_in(&repo, &["add", "extra.txt"]);
        git_in(&repo, &["commit", "-m", "feat: move head"]);
        req.expected_plan_digest = Some(first_digest);
        let stale_err = execute_pr_handoff(&req).expect_err("stale digest must fail closed");
        assert!(stale_err.message().contains("plan_stale"), "{stale_err:?}");
    }

    #[test]
    fn merge_pr_refuses_deleting_locked_in_branch() {
        let (_dir, repo) = setup_repo_with_feature();
        git_in(
            &repo,
            &[
                "config",
                "--local",
                "gitpulse.lockedBranch",
                "feat/agent-pr",
            ],
        );
        let head_before = git_out(&repo, &["rev-parse", "HEAD"]);

        let req = PrOrchestrateRequest {
            repo_path: repo.to_str().unwrap().to_string(),
            action: PrOrchestrateAction::Merge,
            head_branch: Some("feat/agent-pr".to_string()),
            base_branch: Some("main".to_string()),
            remote: None,
            title: None,
            body: None,
            draft: false,
            push_before_create: false,
            pr_number: Some(42),
            merge_method: PrMergeMethod::Squash,
            delete_branch: true,
            review_verdict: PrReviewVerdict::Approve,
            confirm: true,
            expected_plan_digest: Some("0".repeat(64)),
        };

        let err = execute_pr_handoff(&req).expect_err("locked-in branch deletion must be refused");
        assert!(err.message().contains("locked_branch_refused"), "{err:?}");
        assert_eq!(git_out(&repo, &["rev-parse", "HEAD"]), head_before);
    }
}
