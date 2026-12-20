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
//! 4. When checking an existing pull request (`number: Some(n)`), individual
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
/// Refuses the merge when:
/// - The pull request's current `head_oid` no longer matches `expected_head_oid` (stale head).
/// - Local quarantined `git merge-tree` reports a conflict against the base branch.
pub fn verify_merge_preflight(
    repo_path: &str,
    number: u64,
    expected_head_oid: &str,
) -> Result<PrPreflightReport, CommandError> {
    let report = preflight_pull_request(repo_path, Some(number), None)?;
    if !report.head_oid.is_empty() && report.head_oid != expected_head_oid {
        return Err(CommandError::plain(format!(
            "Preflight refused merge for PR #{number}: head commit is stale (expected {}, found {}). Refresh the PR or pass an explicit override.",
            &expected_head_oid[..8.min(expected_head_oid.len())],
            &report.head_oid[..8.min(report.head_oid.len())]
        )));
    }
    if report.mergeability.state == "conflict" {
        let preview = report
            .mergeability
            .conflict_paths
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Err(CommandError::plain(format!(
            "Preflight refused merge for PR #{number}: local merge-tree detected {} conflict(s) against {} ({preview}). Resolve conflicts or pass an explicit override.",
            report.mergeability.conflict_paths_total, report.base_ref
        )));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::provenance::{write_verification_note, VerificationNote};
    use crate::test_support::{git_in, init_repo};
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
        let dir = init_repo();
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
        let dir = init_repo();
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
        let dir = init_repo();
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
    }
}
