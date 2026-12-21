//! Local-first pull request preflight verification.
//!
//! Answers "is this branch or pull request safe to create or merge?" using
//! local Git state before touching GitHub:
//!
//! 1. Working-tree cleanliness (`git status --porcelain`).
//! 2. Git-native `ci_local` verification note on `head_oid`
//!    (`refs/notes/gitpulse/verification`).
//! 3. Quarantined `git merge-tree --write-tree` dry run against the target base
//!    branch via [`ObjectQuarantine`], so the repository's working tree,
//!    branches, and object database are never mutated.
//! 4. Local Collision Radar scan (`scan_parallel_agent_radar`) filtered to the
//!    target branch so active sibling-worktree ODB, claim, and semantic
//!    collisions surface before push or merge.
//! 5. Read-only DevMap change blast-radius summary (`codeintel::affected_tests`)
//!    over `base_oid...head_oid` changed files, degrading gracefully when DevMap
//!    data is absent.
//! 6. When checking an existing pull request (`number: Some(n)`), individual
//!    failing/pending GitHub Check Runs from `statusCheckRollup`.
//!
//! When a pull request's `head_oid` is not yet in the local object store, it is
//! fetched from `refs/pull/N/head` into a per-call staging ref that is
//! unconditionally deleted on drop.

use super::{
    gh_unavailable_reason, pick_named_github_remote, probe_gh_cli, view_pull_request,
    PullRequestCheckRun,
};
use crate::engine::git_cli::{git_captured, git_text, git_text_network};
use crate::engine::git_reader::{default_base, GitReader};
use crate::engine::git_writer::{is_full_oid, validate_ref_name};
use crate::engine::object_quarantine::{refuse_partial_clone, MergeCandidate, ObjectQuarantine};
use crate::engine::provenance::read_verification_note;
use crate::engine::validate_repo_git_safe;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Budget for the quarantined `git merge-tree` dry run during preflight.
const PREFLIGHT_MERGE_BUDGET: Duration = Duration::from_secs(10);

/// Git-native `ci_local` verification note status for `head_oid`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrPreflightCiNote {
    /// `passed` | `failed` | `missing` | `unknown`.
    pub status: String,
    pub verdict: Option<String>,
    pub checked_by: Option<String>,
    pub verified_at: Option<i64>,
    pub reason: Option<String>,
}

/// Quarantined `git merge-tree` dry-run verdict against the target base branch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrPreflightMergeability {
    /// `clean` | `conflict` | `unknown`.
    pub state: String,
    pub conflict_paths: Vec<String>,
    pub conflict_paths_total: usize,
    pub reason: Option<String>,
}

/// Summary of active local Collision Radar conflicts involving the preflight target.
///
/// Surfaces ODB merge, pre-edit claim, and 1-hop semantic collisions alongside
/// base-branch mergeability so developers see sibling-lane contention before
/// pushing or merging.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrPreflightCollisionRadar {
    /// `clean` | `conflict` | `incomplete` | `unknown`.
    pub state: String,
    pub odb_conflicts: usize,
    pub claim_conflicts: usize,
    pub semantic_conflicts: usize,
    pub conflict_paths: Vec<String>,
    pub truncated: bool,
    pub reason: Option<String>,
}

/// Read-only DevMap change blast-radius summary computed via the `codeintel`
/// integration contract (`affected_tests`) over changed files between base and head.
///
/// Degrades gracefully (`available: false`) when DevMap data has not been built
/// for the repository so plain-Git workflows are never blocked.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrPreflightDevmapBlast {
    pub available: bool,
    pub changed_files_count: usize,
    pub total_impacted: u32,
    pub affected_tests_count: usize,
    pub truncated: bool,
    pub reason: Option<String>,
}

/// Deterministic local-first preflight report for a pull request or local branch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrPreflightReport {
    /// Overall verdict: `ready` | `warn` | `blocked` | `unknown`.
    pub verdict: String,
    pub number: Option<u64>,
    pub head_ref: String,
    pub base_ref: String,
    pub head_oid: String,
    pub base_oid: String,
    pub working_tree_clean: bool,
    pub dirty_files_count: usize,
    pub ci_note: PrPreflightCiNote,
    pub mergeability: PrPreflightMergeability,
    pub collision_radar: PrPreflightCollisionRadar,
    pub devmap_blast: PrPreflightDevmapBlast,
    pub ci_status: String,
    pub failing_checks: Vec<PullRequestCheckRun>,
    pub pending_checks: Vec<PullRequestCheckRun>,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
}

/// RAII guard for a per-call staging ref (`refs/gitpulse/pr-preflight/...`).
/// Unconditionally deletes the ref on drop so aborted or failed preflight calls
/// never leave stray refs behind.
struct PreflightStagingRef {
    repo: PathBuf,
    ref_name: String,
    created: bool,
}

impl PreflightStagingRef {
    fn new(repo: PathBuf, number: u64) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let ref_name = format!(
            "refs/gitpulse/pr-preflight/{number}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        Self {
            repo,
            ref_name,
            created: false,
        }
    }

    fn fetch_pr_head(&mut self, remote_name: &str, number: u64) -> Result<String, String> {
        if remote_name.is_empty() || remote_name.starts_with('-') {
            return Err(format!("Unsafe remote name: {remote_name:?}"));
        }
        let refspec = format!("+refs/pull/{number}/head:{}", self.ref_name);
        git_text_network(
            &self.repo,
            &["fetch", "--no-tags", "--", remote_name, &refspec],
        )
        .map_err(|e| e.into_message())?;
        self.created = true;
        git_text(&self.repo, &["rev-parse", "--verify", &self.ref_name])
            .map(|s| s.trim().to_string())
            .map_err(|e| e.into_message())
    }
}

impl Drop for PreflightStagingRef {
    fn drop(&mut self) {
        if self.created {
            let _ = git_captured(&self.repo, &["update-ref", "-d", &self.ref_name]);
        }
    }
}

fn check_working_tree_clean(repo: &Path) -> Result<(bool, usize), String> {
    let status = git_text(repo, &["status", "--porcelain"]).map_err(|e| e.into_message())?;
    let dirty_count = status.lines().filter(|l| !l.trim().is_empty()).count();
    Ok((dirty_count == 0, dirty_count))
}

fn commit_exists_locally(repo: &Path, oid: &str) -> bool {
    if !is_full_oid(oid) {
        return false;
    }
    let spec = format!("{oid}^{{commit}}");
    git_captured(repo, &["cat-file", "-e", &spec])
        .map(|run| run.success)
        .unwrap_or(false)
}

fn resolve_base_oid(repo: &Path, base_ref: &str, remote_name: Option<&str>) -> Option<String> {
    let mut candidates = Vec::new();
    if let Some(remote) = remote_name {
        if !remote.is_empty() && !remote.starts_with('-') {
            candidates.push(format!("refs/remotes/{remote}/{base_ref}"));
        }
    }
    candidates.push(format!("refs/heads/{base_ref}"));
    candidates.push(base_ref.to_string());
    for candidate in candidates {
        if let Ok(oid) = git_text(
            repo,
            &["rev-parse", "--verify", &format!("{candidate}^{{commit}}")],
        ) {
            let trimmed = oid.trim();
            if is_full_oid(trimmed) {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn inspect_ci_note(repo_path: &str, head_oid: &str) -> PrPreflightCiNote {
    if !is_full_oid(head_oid) {
        return PrPreflightCiNote {
            status: "unknown".into(),
            verdict: None,
            checked_by: None,
            verified_at: None,
            reason: Some("head commit OID is unavailable".into()),
        };
    }
    match read_verification_note(repo_path, head_oid) {
        Ok(Some(note)) => {
            let status = if note.verdict.eq_ignore_ascii_case("pass")
                || note.verdict.eq_ignore_ascii_case("passed")
            {
                "passed"
            } else if note.verdict.eq_ignore_ascii_case("fail")
                || note.verdict.eq_ignore_ascii_case("failed")
            {
                "failed"
            } else {
                "unknown"
            };
            PrPreflightCiNote {
                status: status.into(),
                verdict: Some(note.verdict),
                checked_by: Some(note.checked_by),
                verified_at: Some(note.verified_at),
                reason: None,
            }
        }
        Ok(None) => PrPreflightCiNote {
            status: "missing".into(),
            verdict: None,
            checked_by: None,
            verified_at: None,
            reason: Some("No local ci_local verification note recorded for this commit".into()),
        },
        Err(err) => PrPreflightCiNote {
            status: "unknown".into(),
            verdict: None,
            checked_by: None,
            verified_at: None,
            reason: Some(err.into_message()),
        },
    }
}

/// Runs a quarantined `git merge-tree --write-tree` dry run between `base_oid`
/// and `head_oid` without modifying the working tree or repository object store.
pub(crate) fn quarantined_merge_check(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
    budget: Duration,
) -> PrPreflightMergeability {
    if let Err(reason) = refuse_partial_clone(repo) {
        return PrPreflightMergeability {
            state: "unknown".into(),
            conflict_paths: Vec::new(),
            conflict_paths_total: 0,
            reason: Some(reason.into_message()),
        };
    }
    if !is_full_oid(base_oid) || !is_full_oid(head_oid) {
        return PrPreflightMergeability {
            state: "unknown".into(),
            conflict_paths: Vec::new(),
            conflict_paths_total: 0,
            reason: Some("Base or head commit could not be resolved locally".into()),
        };
    }
    let deadline = Instant::now()
        .checked_add(budget)
        .unwrap_or_else(Instant::now);
    let mut stream = match ObjectQuarantine::open_stream(repo, deadline) {
        Ok(s) => s,
        Err(err) => {
            return PrPreflightMergeability {
                state: "unknown".into(),
                conflict_paths: Vec::new(),
                conflict_paths_total: 0,
                reason: Some(err.to_string()),
            };
        }
    };
    match stream.merge_candidate_until(base_oid, head_oid, deadline) {
        MergeCandidate::Clean { .. } => PrPreflightMergeability {
            state: "clean".into(),
            conflict_paths: Vec::new(),
            conflict_paths_total: 0,
            reason: None,
        },
        MergeCandidate::Conflict { paths, paths_total } => PrPreflightMergeability {
            state: "conflict".into(),
            conflict_paths: paths,
            conflict_paths_total: paths_total,
            reason: Some(format!("{paths_total} conflicting path(s) against base")),
        },
        MergeCandidate::Unknown { reason } => PrPreflightMergeability {
            state: "unknown".into(),
            conflict_paths: Vec::new(),
            conflict_paths_total: 0,
            reason: Some(reason),
        },
    }
}

fn discover_remote_name(repo: &Path) -> Option<String> {
    let remote_v = git_text(repo, &["remote", "-v"]).ok()?;
    pick_named_github_remote(&remote_v).map(|r| r.name)
}

fn normalize_branch_ref(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("refs/heads/").unwrap_or(trimmed)
}

fn inspect_collision_radar(repo_path: &str, head_ref: &str) -> PrPreflightCollisionRadar {
    let report = match crate::engine::agent_bus::scan_parallel_agent_radar(repo_path) {
        Ok(report) => report,
        Err(err) => {
            return PrPreflightCollisionRadar {
                state: "unknown".into(),
                odb_conflicts: 0,
                claim_conflicts: 0,
                semantic_conflicts: 0,
                conflict_paths: Vec::new(),
                truncated: false,
                reason: Some(err.into_message()),
            };
        }
    };

    let target = normalize_branch_ref(head_ref);
    let matches_branch = |branch: Option<&str>| -> bool {
        if target.is_empty() {
            true
        } else {
            branch.is_some_and(|b| normalize_branch_ref(b) == target)
        }
    };

    let mut odb_conflicts = 0usize;
    let mut odb_unknown = 0usize;
    let mut path_set = std::collections::BTreeSet::new();

    for c in &report.odb_merge_conflicts {
        if !matches_branch(c.branch_a.as_deref()) && !matches_branch(c.branch_b.as_deref()) {
            continue;
        }
        if c.state == "conflict" {
            odb_conflicts += 1;
            for p in &c.paths {
                path_set.insert(p.clone());
            }
        } else {
            odb_unknown += 1;
        }
    }

    let mut claim_conflicts = 0usize;
    for c in &report.claim_conflicts {
        if !matches_branch(Some(&c.branch_a)) && !matches_branch(Some(&c.branch_b)) {
            continue;
        }
        claim_conflicts += 1;
        for p in &c.overlapping_files {
            path_set.insert(p.clone());
        }
    }

    let semantic_conflicts = report
        .semantic_conflicts
        .iter()
        .filter(|c| matches_branch(c.branch_a.as_deref()) || matches_branch(c.branch_b.as_deref()))
        .count();

    let total = odb_conflicts + claim_conflicts + semantic_conflicts;
    let incomplete = report.truncated || !report.scan_errors.is_empty() || odb_unknown > 0;
    let (state, reason) = if total > 0 {
        (
            "conflict".to_string(),
            Some(format!(
                "{odb_conflicts} ODB, {claim_conflicts} claim, {semantic_conflicts} semantic collision(s)"
            )),
        )
    } else if incomplete {
        (
            "incomplete".to_string(),
            Some(format!(
                "Radar scan incomplete (truncated={}, scan_errors={}, unknown_odb={odb_unknown})",
                report.truncated,
                report.scan_errors.len()
            )),
        )
    } else {
        ("clean".to_string(), None)
    };

    PrPreflightCollisionRadar {
        state,
        odb_conflicts,
        claim_conflicts,
        semantic_conflicts,
        conflict_paths: path_set.into_iter().take(20).collect(),
        truncated: report.truncated,
        reason,
    }
}

fn inspect_devmap_blast(
    repo: &Path,
    repo_path: &str,
    base_oid: &str,
    head_oid: &str,
) -> PrPreflightDevmapBlast {
    if !is_full_oid(base_oid) || !is_full_oid(head_oid) {
        return PrPreflightDevmapBlast {
            available: false,
            changed_files_count: 0,
            total_impacted: 0,
            affected_tests_count: 0,
            truncated: false,
            reason: Some("Base or head commit OID is unavailable for DevMap blast check".into()),
        };
    }

    let range = format!("{base_oid}...{head_oid}");
    let diff = match git_captured(repo, &["diff", "--name-only", &range])
        .and_then(|out| out.require_complete("git diff"))
    {
        Ok(out) if out.success => out,
        Ok(_) => {
            return PrPreflightDevmapBlast {
                available: false,
                changed_files_count: 0,
                total_impacted: 0,
                affected_tests_count: 0,
                truncated: false,
                reason: Some("Could not compute changed files between base and head".into()),
            };
        }
        Err(err) => {
            return PrPreflightDevmapBlast {
                available: false,
                changed_files_count: 0,
                total_impacted: 0,
                affected_tests_count: 0,
                truncated: false,
                reason: Some(err.into_message()),
            };
        }
    };

    let seeds: Vec<String> = String::from_utf8_lossy(&diff.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.replace('\\', "/"))
        .collect();
    if seeds.is_empty() {
        return PrPreflightDevmapBlast {
            available: false,
            changed_files_count: 0,
            total_impacted: 0,
            affected_tests_count: 0,
            truncated: false,
            reason: Some("No changed files between base and head".into()),
        };
    }

    let affected = crate::codeintel::affected_tests(
        repo_path,
        &seeds,
        None,
        crate::codeintel::WalkBounds::default(),
    );
    if !affected.available || !affected.blast_radius.layers.available {
        return PrPreflightDevmapBlast {
            available: false,
            changed_files_count: seeds.len(),
            total_impacted: 0,
            affected_tests_count: 0,
            truncated: false,
            reason: affected
                .blast_radius
                .layers
                .reason
                .or(affected.fail_closed_reason)
                .or(affected.reason),
        };
    }

    PrPreflightDevmapBlast {
        available: true,
        changed_files_count: seeds.len(),
        total_impacted: affected.blast_radius.total_impacted,
        affected_tests_count: affected.tests.items.len(),
        truncated: affected.blast_radius.layers.truncated || affected.tests.truncated,
        reason: None,
    }
}

/// Runs local-first preflight verification for either an existing pull request
/// (`number: Some(n)`) or the current local branch (`number: None`, before
/// `gh pr create`).
pub fn preflight_pull_request(
    repo_path: &str,
    number: Option<u64>,
    base_ref_override: Option<&str>,
) -> Result<PrPreflightReport, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let (working_tree_clean, dirty_files_count) = check_working_tree_clean(&repo)
        .map_err(|e| CommandError::plain(format!("could not check working tree: {e}")))?;

    let remote_name = discover_remote_name(&repo);
    let mut warnings: Vec<String> = Vec::new();
    let mut blockers: Vec<String> = Vec::new();

    if !working_tree_clean {
        warnings.push(format!(
            "Working tree has {dirty_files_count} uncommitted change(s)"
        ));
    }

    if let Some(base_override) = base_ref_override {
        if !base_override.is_empty() {
            validate_ref_name(base_override)?;
        }
    }

    let mut staging_guard: Option<PreflightStagingRef> = None;

    let (head_ref, base_ref, head_oid, ci_status, failing_checks, pending_checks) = if let Some(
        pr_number,
    ) = number
    {
        if pr_number == 0 {
            return Err("Invalid pull request number".into());
        }
        if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
            return Ok(PrPreflightReport {
                verdict: "unknown".into(),
                number: Some(pr_number),
                head_ref: String::new(),
                base_ref: base_ref_override.unwrap_or_default().to_string(),
                head_oid: String::new(),
                base_oid: String::new(),
                working_tree_clean,
                dirty_files_count,
                ci_note: PrPreflightCiNote {
                    status: "unknown".into(),
                    verdict: None,
                    checked_by: None,
                    verified_at: None,
                    reason: Some(reason.clone()),
                },
                mergeability: PrPreflightMergeability {
                    state: "unknown".into(),
                    conflict_paths: Vec::new(),
                    conflict_paths_total: 0,
                    reason: Some(reason.clone()),
                },
                collision_radar: PrPreflightCollisionRadar {
                    state: "unknown".into(),
                    odb_conflicts: 0,
                    claim_conflicts: 0,
                    semantic_conflicts: 0,
                    conflict_paths: Vec::new(),
                    truncated: false,
                    reason: Some(reason.clone()),
                },
                devmap_blast: PrPreflightDevmapBlast {
                    available: false,
                    changed_files_count: 0,
                    total_impacted: 0,
                    affected_tests_count: 0,
                    truncated: false,
                    reason: Some(reason.clone()),
                },
                ci_status: "unknown".into(),
                failing_checks: Vec::new(),
                pending_checks: Vec::new(),
                warnings: vec![reason],
                blockers: Vec::new(),
            });
        }
        let detail = view_pull_request(repo_path, pr_number)?;
        if detail.is_draft {
            blockers.push("Pull request is still marked as draft".into());
        }
        if !detail.state.eq_ignore_ascii_case("OPEN") {
            blockers.push(format!("Pull request state is {}", detail.state));
        }
        if detail.mergeable.eq_ignore_ascii_case("CONFLICTING") {
            blockers.push("GitHub reports merge conflicts on this pull request".into());
        }

        let mut resolved_head_oid = detail.head_oid.clone();
        if !commit_exists_locally(&repo, &resolved_head_oid) {
            if let Some(ref rname) = remote_name {
                let mut guard = PreflightStagingRef::new(repo.clone(), pr_number);
                match guard.fetch_pr_head(rname, pr_number) {
                    Ok(fetched_oid) => {
                        if is_full_oid(&resolved_head_oid) && fetched_oid != resolved_head_oid {
                            warnings.push(format!(
                                    "Fetched refs/pull/{pr_number}/head ({}) differs from gh pr view head_oid ({})",
                                    &fetched_oid[..8.min(fetched_oid.len())],
                                    &resolved_head_oid[..8.min(resolved_head_oid.len())]
                                ));
                        }
                        resolved_head_oid = fetched_oid;
                        staging_guard = Some(guard);
                    }
                    Err(err) => {
                        warnings.push(format!(
                            "Could not fetch refs/pull/{pr_number}/head locally: {err}"
                        ));
                    }
                }
            } else {
                warnings.push(
                    "No GitHub remote found locally to fetch PR head for merge-tree check".into(),
                );
            }
        }

        let failing: Vec<PullRequestCheckRun> = detail
            .checks
            .iter()
            .filter(|c| c.bucket == "fail")
            .cloned()
            .collect();
        let pending: Vec<PullRequestCheckRun> = detail
            .checks
            .iter()
            .filter(|c| c.bucket == "pending")
            .cloned()
            .collect();

        if !failing.is_empty() {
            blockers.push(format!(
                "{} check run(s) failed: {}",
                failing.len(),
                failing
                    .iter()
                    .take(5)
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !pending.is_empty() {
            warnings.push(format!("{} check run(s) still pending", pending.len()));
        }

        let effective_base = base_ref_override
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(detail.base_ref);
        (
            detail.head_ref,
            effective_base,
            resolved_head_oid,
            detail.ci_status,
            failing,
            pending,
        )
    } else {
        let head_branch = GitReader::current_branch(repo_path)?.unwrap_or_default();
        let head_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let base = base_ref_override
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| default_base(&repo).base.map(|(name, _)| name))
            .unwrap_or_else(|| "main".to_string());
        if head_branch.is_empty() {
            blockers.push("HEAD is detached; checkout a branch before opening a PR".into());
        } else if head_branch == base {
            blockers.push(format!("Current branch and base branch are both {base}"));
        }
        (
            head_branch,
            base,
            head_oid,
            "none".to_string(),
            Vec::new(),
            Vec::new(),
        )
    };

    let base_oid = resolve_base_oid(&repo, &base_ref, remote_name.as_deref()).unwrap_or_default();
    let ci_note = inspect_ci_note(repo_path, &head_oid);
    match ci_note.status.as_str() {
        "failed" => blockers.push("Local ci_local verification note recorded a failure".into()),
        "missing" => warnings.push("No local ci_local verification note on head commit".into()),
        "unknown" => {
            if let Some(ref reason) = ci_note.reason {
                warnings.push(format!("Local ci_local note status unknown: {reason}"));
            }
        }
        _ => {}
    }

    let mergeability = quarantined_merge_check(&repo, &base_oid, &head_oid, PREFLIGHT_MERGE_BUDGET);
    match mergeability.state.as_str() {
        "conflict" => blockers.push(format!(
            "Local merge-tree dry run found {} conflicting path(s) against {base_ref}",
            mergeability.conflict_paths_total
        )),
        "unknown" => {
            if let Some(ref reason) = mergeability.reason {
                warnings.push(format!("Local merge-tree check unavailable: {reason}"));
            }
        }
        _ => {}
    }

    let collision_radar = inspect_collision_radar(repo_path, &head_ref);
    if collision_radar.odb_conflicts > 0 {
        blockers.push(format!(
            "Collision radar detected {} active ODB merge conflict(s) for {head_ref}",
            collision_radar.odb_conflicts
        ));
    }
    if collision_radar.claim_conflicts > 0 || collision_radar.semantic_conflicts > 0 {
        warnings.push(format!(
            "Collision radar detected {} claim and {} semantic overlap(s) for {head_ref}",
            collision_radar.claim_conflicts, collision_radar.semantic_conflicts
        ));
    }
    if matches!(collision_radar.state.as_str(), "incomplete" | "unknown") {
        if let Some(ref reason) = collision_radar.reason {
            warnings.push(format!("Collision radar check: {reason}"));
        }
    }

    let devmap_blast = inspect_devmap_blast(&repo, repo_path, &base_oid, &head_oid);

    // Explicitly drop staging ref before returning so cleanup is deterministic.
    drop(staging_guard);

    let verdict = if !blockers.is_empty() {
        "blocked"
    } else if mergeability.state == "unknown" {
        "unknown"
    } else if !warnings.is_empty() {
        "warn"
    } else {
        "ready"
    };

    Ok(PrPreflightReport {
        verdict: verdict.into(),
        number,
        head_ref,
        base_ref,
        head_oid,
        base_oid,
        working_tree_clean,
        dirty_files_count,
        ci_note,
        mergeability,
        collision_radar,
        devmap_blast,
        ci_status,
        failing_checks,
        pending_checks,
        warnings,
        blockers,
    })
}

/// Fail-closed preflight gate invoked before `gh pr merge` unless the caller
/// passes an explicit override.
///
/// Always evaluates fresh preflight state against the repository's
/// [`super::pr_coordinator::PrGatePolicy`] (fail-closed by default: empty or
/// stale head, non-clean mergeability, failing CI checks, failed `ci_local`
/// notes, and blocked/unknown verdicts).
pub fn verify_merge_preflight(
    repo_path: &str,
    number: u64,
    expected_head_oid: &str,
) -> Result<PrPreflightReport, CommandError> {
    let coordinator = super::pr_coordinator::PrCoordinator::for_repo(repo_path);
    let (report, _eval) =
        coordinator.enforce_merge_gate(repo_path, number, expected_head_oid, false, None)?;
    Ok(report)
}

#[cfg(test)]
fn verify_merge_preflight_report(
    report: PrPreflightReport,
    number: u64,
    expected_head_oid: &str,
) -> Result<PrPreflightReport, CommandError> {
    let policy = super::pr_coordinator::PrGatePolicy::default();
    let action = super::pr_coordinator::PrGateAction::Merge {
        number,
        expected_head_oid: expected_head_oid.to_string(),
    };
    super::pr_coordinator::evaluate_preflight_gate(&report, &policy, &action, false, None)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::provenance::{write_verification_note, VerificationNote};
    use crate::test_support::{git_in, git_repo};
    use std::fs;

    fn make_commit(dir: &Path, file: &str, content: &str, msg: &str) -> String {
        fs::write(dir.join(file), content).unwrap();
        git_in(dir, &["add", file]);
        git_in(dir, &["commit", "-m", msg]);
        git_text(dir, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    #[test]
    fn local_preflight_reports_ready_with_clean_tree_passing_note_and_clean_merge() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "base.txt", "v1\n", "base");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        git_in(root, &["checkout", "-b", "feat/clean"]);
        let head_oid = make_commit(root, "feature.txt", "hello\n", "feat");

        write_verification_note(
            root.to_str().unwrap(),
            &head_oid,
            &VerificationNote {
                verdict: "pass".into(),
                verified_at: 1_700_000_000,
                checked_by: "ci_local".into(),
                task_id: None,
                details: None,
                tree_oid: None,
            },
        )
        .unwrap();

        let report =
            preflight_pull_request(root.to_str().unwrap(), None, Some(&base_branch)).unwrap();
        assert_eq!(report.verdict, "ready");
        assert!(report.working_tree_clean);
        assert_eq!(report.dirty_files_count, 0);
        assert_eq!(report.ci_note.status, "passed");
        assert_eq!(report.mergeability.state, "clean");
        assert!(report.blockers.is_empty());
        assert!(report.warnings.is_empty());
    }

    #[test]
    fn local_preflight_blocks_on_merge_conflict_and_preserves_working_tree() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "shared.txt", "line1\n", "base");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        git_in(root, &["checkout", "-b", "feat/conflict"]);
        make_commit(root, "shared.txt", "feature change\n", "feat");

        git_in(root, &["checkout", &base_branch]);
        make_commit(root, "shared.txt", "main change\n", "main");

        git_in(root, &["checkout", "feat/conflict"]);
        let before_status = git_text(root, &["status", "--porcelain"]).unwrap();
        let report =
            preflight_pull_request(root.to_str().unwrap(), None, Some(&base_branch)).unwrap();
        let after_status = git_text(root, &["status", "--porcelain"]).unwrap();

        assert_eq!(before_status, after_status);
        assert_eq!(report.verdict, "blocked");
        assert_eq!(report.mergeability.state, "conflict");
        assert!(report
            .mergeability
            .conflict_paths
            .iter()
            .any(|p| p == "shared.txt"));
        assert!(report.mergeability.conflict_paths_total >= 1);
        assert!(report
            .blockers
            .iter()
            .any(|b| b.contains("conflicting path")));
    }

    #[test]
    fn local_preflight_warns_on_dirty_working_tree_and_missing_ci_note() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "a.txt", "1\n", "base");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        git_in(root, &["checkout", "-b", "feat/dirty"]);
        make_commit(root, "b.txt", "2\n", "feat");
        fs::write(root.join("untracked.txt"), "dirty").unwrap();

        let report =
            preflight_pull_request(root.to_str().unwrap(), None, Some(&base_branch)).unwrap();
        assert_eq!(report.verdict, "warn");
        assert!(!report.working_tree_clean);
        assert_eq!(report.dirty_files_count, 1);
        assert_eq!(report.ci_note.status, "missing");
        assert_eq!(report.mergeability.state, "clean");
        assert!(report.warnings.iter().any(|w| w.contains("uncommitted")));
        assert!(report.warnings.iter().any(|w| w.contains("ci_local")));
        assert_eq!(report.collision_radar.state, "clean");
        assert!(!report.devmap_blast.available);
    }

    #[test]
    fn local_preflight_surfaces_collision_radar_conflicts_and_degrades_without_devmap() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "shared.txt", "line1\nbase\nline3\n", "base");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        git_in(root, &["checkout", "-b", "feat/pr-a"]);
        make_commit(root, "shared.txt", "line1\nfrom-a\nline3\n", "feat a");

        let peer_dir = tempfile::tempdir().unwrap();
        let peer_wt = peer_dir.path().join("wt-peer");
        git_in(
            root,
            &[
                "worktree",
                "add",
                "-b",
                "feat/pr-b",
                peer_wt.to_str().unwrap(),
                &base_branch,
            ],
        );
        make_commit(&peer_wt, "shared.txt", "line1\nfrom-b\nline3\n", "feat b");

        let report =
            preflight_pull_request(root.to_str().unwrap(), None, Some(&base_branch)).unwrap();

        assert_eq!(report.verdict, "blocked");
        assert_eq!(report.mergeability.state, "clean");
        assert_eq!(report.collision_radar.state, "conflict");
        assert!(report.collision_radar.odb_conflicts >= 1);
        assert!(report
            .collision_radar
            .conflict_paths
            .iter()
            .any(|p| p == "shared.txt"));
        assert!(report
            .blockers
            .iter()
            .any(|b| b.contains("Collision radar detected")));
        // DevMap store is absent on this repo: degrades gracefully without crashing.
        assert!(!report.devmap_blast.available);
        assert_eq!(report.devmap_blast.changed_files_count, 1);
    }

    #[test]
    fn local_preflight_surfaces_devmap_blast_radius_when_store_present() {
        let dir = git_repo();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("tests")).unwrap();
        make_commit(root, "src/callee.rs", "pub fn probe_callee() {}\n", "base");
        let base_branch = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Create a feature branch modifying src/callee.rs and adding tests/callee_test.rs.
        git_in(root, &["checkout", "-b", "feat/blast"]);
        make_commit(
            root,
            "src/callee.rs",
            "pub fn probe_callee() { /* changed */ }\n",
            "modify callee",
        );
        let head_sha = make_commit(
            root,
            "tests/callee_test.rs",
            "#[test]\nfn test_callee() { probe_callee(); }\n",
            "add test",
        );

        let canon_root = fs::canonicalize(root).unwrap();
        let scanned = devmap_extract::scan_tree(&canon_root).unwrap();
        let hashes: std::collections::BTreeMap<String, u64> = scanned
            .file_hashes()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");

        let db_path = devmap_query::paths::store_path(&canon_root);
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let store = devmap_store::Store::open(&db_path).unwrap();
        store.bind_repo_root(&canon_root).unwrap();
        drop(store);

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let files = ["tests/callee_test.rs", "src/callee.rs"];
        for (id, path) in (1i64..).zip(files) {
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
                .unwrap();
        }
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, '{\"resolver_epoch\":\"36\",\"total_files\":2,\"total_symbols\":2,\"total_edges\":1,\"dead_symbols\":[],\"communities\":[],\"status\":\"Ok\",\"unresolved_calls\":0}', ?2)",
            (&head_sha, canon_root.to_string_lossy().as_ref()),
        )
        .unwrap();
        for (id, path) in (1i64..).zip(files) {
            let hash = hashes.get(path).copied().unwrap_or(id as u64) as i64;
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', ?3, ?4)",
                (id, hash, &grammar_ver, &analyzer_ver),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to) VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .unwrap();
        }
        for (file_id, name) in [(1i64, "test_callee"), (2, "probe_callee")] {
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind, span_start, span_end, is_exported)
                 VALUES (?1, 0, ?2, ?2, 'Function', 0, 20, 1)",
                (file_id, name),
            )
            .unwrap();
            let fts_rowid = file_id << 24;
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path) VALUES (?1, ?2, ?2, ?3)",
                (fts_rowid, name, files[(file_id - 1) as usize]),
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id, source_symbol, target_symbol, edge_kind, confidence, valid_from, valid_to)
             VALUES (0, 1, 2, 'test_callee', 'probe_callee', 'Calls', 0.9, 1, NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO build_history
               (generation_id, built_at, head_sha, files, symbols, edges,
                dead_confident, dead_ambiguous, parse_failed, languages_covered,
                build_ms, db_bytes)
             VALUES (1, 0.0, ?1, 2, 2, 1, 0, 0, 0, 1, NULL, 0)",
            [&head_sha],
        )
        .unwrap();
        drop(conn);

        let report =
            preflight_pull_request(canon_root.to_str().unwrap(), None, Some(&base_branch)).unwrap();

        assert!(
            report.devmap_blast.available,
            "expected DevMap blast to be available: {:?}",
            report.devmap_blast
        );
        assert_eq!(report.devmap_blast.changed_files_count, 2);
        assert!(
            report.devmap_blast.total_impacted >= 1,
            "expected impacted nodes >= 1: {:?}",
            report.devmap_blast
        );
        assert!(
            report.devmap_blast.affected_tests_count >= 1,
            "expected affected tests >= 1: {:?}",
            report.devmap_blast
        );
    }

    fn clean_merge_report(head_oid: &str) -> PrPreflightReport {
        PrPreflightReport {
            verdict: "ready".into(),
            number: Some(77),
            head_ref: "feat/safe".into(),
            base_ref: "main".into(),
            head_oid: head_oid.into(),
            base_oid: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            working_tree_clean: true,
            dirty_files_count: 0,
            ci_note: PrPreflightCiNote {
                status: "passed".into(),
                verdict: Some("pass".into()),
                checked_by: Some("ci_local".into()),
                verified_at: Some(1_700_000_000),
                reason: None,
            },
            mergeability: PrPreflightMergeability {
                state: "clean".into(),
                conflict_paths: Vec::new(),
                conflict_paths_total: 0,
                reason: None,
            },
            collision_radar: PrPreflightCollisionRadar {
                state: "clean".into(),
                odb_conflicts: 0,
                claim_conflicts: 0,
                semantic_conflicts: 0,
                conflict_paths: Vec::new(),
                truncated: false,
                reason: None,
            },
            devmap_blast: PrPreflightDevmapBlast {
                available: false,
                changed_files_count: 0,
                total_impacted: 0,
                affected_tests_count: 0,
                truncated: false,
                reason: None,
            },
            ci_status: "success".into(),
            failing_checks: Vec::new(),
            pending_checks: Vec::new(),
            warnings: Vec::new(),
            blockers: Vec::new(),
        }
    }

    #[test]
    fn verify_merge_preflight_fails_closed_on_all_unsafe_branches_and_allows_ready_or_warn() {
        let head = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

        // Ready + clean + matching head passes.
        assert!(verify_merge_preflight_report(clean_merge_report(head), 77, head).is_ok());

        // Warn + clean + matching head passes.
        let mut warn = clean_merge_report(head);
        warn.verdict = "warn".into();
        warn.warnings
            .push("No local ci_local verification note".into());
        assert!(verify_merge_preflight_report(warn, 77, head).is_ok());

        // Empty head_oid fails closed.
        let empty_head = clean_merge_report("");
        let err = verify_merge_preflight_report(empty_head, 77, head)
            .unwrap_err()
            .into_message();
        assert!(err.contains("could not be resolved"), "{err}");

        // Stale head_oid fails closed.
        let stale_head = clean_merge_report("cccccccccccccccccccccccccccccccccccccccc");
        let err = verify_merge_preflight_report(stale_head, 77, head)
            .unwrap_err()
            .into_message();
        assert!(err.contains("stale"), "{err}");

        // Unknown mergeability fails closed.
        let mut unknown_merge = clean_merge_report(head);
        unknown_merge.mergeability.state = "unknown".into();
        unknown_merge.mergeability.reason = Some("partial clone detected".into());
        let err = verify_merge_preflight_report(unknown_merge, 77, head)
            .unwrap_err()
            .into_message();
        assert!(err.contains("unknown"), "{err}");
        assert!(err.contains("partial clone"), "{err}");

        // Conflict mergeability fails closed.
        let mut conflict_merge = clean_merge_report(head);
        conflict_merge.mergeability.state = "conflict".into();
        conflict_merge.mergeability.conflict_paths = vec!["src/main.rs".into()];
        conflict_merge.mergeability.conflict_paths_total = 1;
        let err = verify_merge_preflight_report(conflict_merge, 77, head)
            .unwrap_err()
            .into_message();
        assert!(err.contains("src/main.rs"), "{err}");

        // Blocked verdicts (draft, non-OPEN, GitHub CONFLICTING, failing CI, failed ci_local, radar ODB) fail closed.
        let mut non_open = clean_merge_report(head);
        non_open.verdict = "blocked".into();
        non_open
            .blockers
            .push("Pull request state is CLOSED".into());
        assert!(verify_merge_preflight_report(non_open, 77, head).is_err());

        let mut gh_conflict = clean_merge_report(head);
        gh_conflict.verdict = "blocked".into();
        gh_conflict
            .blockers
            .push("GitHub reports merge conflicts on this pull request".into());
        assert!(verify_merge_preflight_report(gh_conflict, 77, head).is_err());

        let mut failed_ci = clean_merge_report(head);
        failed_ci.verdict = "blocked".into();
        failed_ci.failing_checks.push(PullRequestCheckRun {
            name: "clippy".into(),
            status: "COMPLETED".into(),
            conclusion: "FAILURE".into(),
            check_run_id: Some(12),
            details_url: String::new(),
            workflow_name: "CI".into(),
            bucket: "fail".into(),
        });
        assert!(verify_merge_preflight_report(failed_ci, 77, head).is_err());

        let mut failed_note = clean_merge_report(head);
        failed_note.verdict = "blocked".into();
        failed_note.ci_note.status = "failed".into();
        assert!(verify_merge_preflight_report(failed_note, 77, head).is_err());

        // Unknown verdict fails closed.
        let mut unknown_verdict = clean_merge_report(head);
        unknown_verdict.verdict = "unknown".into();
        assert!(verify_merge_preflight_report(unknown_verdict, 77, head).is_err());
    }
}
