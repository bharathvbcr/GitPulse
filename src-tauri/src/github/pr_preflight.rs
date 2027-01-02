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

use super::pr_coordinator::{evaluate_preflight_gate, PrGateAction, REQUIRED_CHECKS_UNMET};
use super::{
    discover_github_remote, fetch_pr_branch_protection, find_named_github_remote,
    gh_unavailable_reason, probe_gh_cli, view_pull_request, PrBranchProtectionSummary,
    PrCoordinator, PullRequestCheckRun,
};
use crate::codeintel::{append_affected_reason, map_gaps, CodeintelAffectedTests, MapGaps};
use crate::engine::git_cli::{git_captured, git_text, git_text_network};
use crate::engine::git_reader::{default_base, GitReader};
use crate::engine::git_writer::{is_full_oid, validate_ref_name};
use crate::engine::object_quarantine::{
    refuse_partial_clone, render_path, MergeCandidate, ObjectQuarantine,
};
use crate::engine::provenance::{quote_note_text, read_verification_note};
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
    /// With `available: false`, why there are no counts. With `available: true`,
    /// what the counts leave out, so they are not the whole effect of the change.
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
    /// GitHub `mergeStateStatus` (`CLEAN`, `BLOCKED`, `BEHIND`, `DIRTY`, ...); empty for local branches.
    #[serde(default)]
    pub merge_state: String,
    /// GitHub `reviewDecision` (`APPROVED`, `REVIEW_REQUIRED`, `CHANGES_REQUESTED`, ...); empty when unset.
    #[serde(default)]
    pub review_decision: String,
    /// Read-only GraphQL branch-protection, approval, CODEOWNERS, and unresolved
    /// review-thread summary when inspecting an existing pull request.
    #[serde(default)]
    pub branch_protection: Option<PrBranchProtectionSummary>,
    /// Whether this repository's gate policy lets auto-merge be turned on.
    #[serde(default)]
    pub auto_merge_allowed: bool,
    /// Whether the merge gate, under that policy, lets this report through
    /// without an override. False for a local branch, which cannot be merged.
    #[serde(default)]
    pub merge_gate_passes: bool,
    /// Whether the auto-merge gate, under that policy, lets this report through
    /// without an override. False for a local branch or when `allow_auto_merge` is off.
    #[serde(default)]
    pub auto_merge_gate_passes: bool,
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

    fn fetch_pr_head(
        &mut self,
        remote_name: &str,
        number: u64,
        forge_kind: super::forge::ForgeKind,
    ) -> Result<String, String> {
        if remote_name.is_empty() || remote_name.starts_with('-') {
            return Err(format!("Unsafe remote name: {remote_name:?}"));
        }
        let remote_ref = match forge_kind {
            super::forge::ForgeKind::GitLab => format!("refs/merge-requests/{number}/head"),
            _ => format!("refs/pull/{number}/head"),
        };
        let refspec = format!("+{remote_ref}:{}", self.ref_name);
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

/// The commit a pull request into `base_ref` is compared with, as the preflight
/// reads it: the chosen GitHub remote's branch, else the local one.
pub(crate) fn base_commit(repo: &Path, base_ref: &str) -> Option<String> {
    resolve_base_oid(repo, base_ref, discover_remote_name(repo).as_deref())
}

/// The commit the local branch `branch` is at. A branch that is not here cannot
/// be checked, so it is an error rather than a report about something else.
fn local_branch_tip(repo: &Path, branch: &str) -> Result<String, CommandError> {
    validate_ref_name(branch)?;
    git_text(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )
    .map(|oid| oid.trim().to_string())
    .map_err(|_| {
        CommandError::plain(format!(
            "There is no local branch `{branch}`, so it can't be checked"
        ))
    })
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
                // The report also goes to agents over MCP, so it carries no
                // text of the note as Waylode's own.
                verdict: Some(note.verdict_word().to_string()),
                checked_by: Some(quote_note_text(&note.checked_by, 200)),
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
    if let Ok(Some(r)) = find_named_github_remote(repo) {
        return Some(r.name);
    }
    let repo_str = repo.to_str()?;
    super::forge::discover_named_forge_remote(repo_str)
        .ok()?
        .map(|named| named.remote_name)
}

fn active_forge_kind(repo_path: &str) -> super::forge::ForgeKind {
    if discover_github_remote(repo_path).ok().flatten().is_some() {
        return super::forge::ForgeKind::GitHub;
    }
    super::forge::discover_named_forge_remote(repo_path)
        .ok()
        .flatten()
        .map(|named| named.repo.kind)
        .unwrap_or(super::forge::ForgeKind::GitHub)
}

fn normalize_branch_ref(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("refs/heads/").unwrap_or(trimmed)
}

struct RadarCounts {
    odb_conflicts: usize,
    claim_conflicts: usize,
    semantic_conflicts: usize,
    odb_unknown: usize,
    scan_errors: usize,
    truncated: bool,
}

/// The radar's state and reason. A semantic layer that did not run is said in
/// every state, and is never counted as "0 semantic".
fn radar_state(counts: RadarCounts, unchecked: Option<&str>) -> (String, Option<String>) {
    let RadarCounts {
        odb_conflicts,
        claim_conflicts,
        semantic_conflicts,
        odb_unknown,
        scan_errors,
        truncated,
    } = counts;
    let with_note = |reason: String| match unchecked {
        Some(note) => format!("{reason}. {note}"),
        None => reason,
    };
    if odb_conflicts + claim_conflicts + semantic_conflicts > 0 {
        let semantic = match unchecked {
            Some(_) => String::new(),
            None => format!(", {semantic_conflicts} semantic"),
        };
        (
            "conflict".to_string(),
            Some(with_note(format!(
                "{odb_conflicts} ODB, {claim_conflicts} claim{semantic} collision(s)"
            ))),
        )
    } else if truncated || scan_errors > 0 || odb_unknown > 0 {
        (
            "incomplete".to_string(),
            Some(with_note(format!(
                "Radar scan incomplete (truncated={truncated}, scan_errors={scan_errors}, unknown_odb={odb_unknown})"
            ))),
        )
    } else if let Some(note) = unchecked {
        ("incomplete".to_string(), Some(note.to_string()))
    } else {
        ("clean".to_string(), None)
    }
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

    let (state, reason) = radar_state(
        RadarCounts {
            odb_conflicts,
            claim_conflicts,
            semantic_conflicts,
            odb_unknown,
            scan_errors: report.scan_errors.len(),
            truncated: report.truncated,
        },
        report.semantic_unchecked.as_deref(),
    );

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

/// Most changed files one clause of the blast reason names.
const BLAST_REASON_FILES: usize = 5;

/// `2 changed file(s) <what>: a.rs, b.rs`, with the ones past the limit counted.
fn name_changed_files(paths: &[String], what: &str) -> String {
    let shown: Vec<String> = paths
        .iter()
        .take(BLAST_REASON_FILES)
        .map(|path| render_path(path.as_bytes()))
        .collect();
    let more = match paths.len().saturating_sub(BLAST_REASON_FILES) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!(
        "{} changed file(s) {what}: {}{more}",
        paths.len(),
        shown.join(", ")
    )
}

/// Whether the map was walked from at least one changed file, so that there are
/// counts to give. The query runs in batches, and one batch in which nothing
/// matched marks the whole answer unavailable although the others were walked.
fn blast_was_walked(affected: &CodeintelAffectedTests) -> bool {
    (affected.available && affected.blast_radius.layers.available)
        || !affected.blast_radius.seeds.is_empty()
}

/// What the blast counts leave out, or `None` when nothing is known to be.
fn blast_gaps(
    repo_path: &str,
    head_oid: &str,
    seeds: &[String],
    affected: &CodeintelAffectedTests,
) -> Option<String> {
    let walked = blast_was_walked(affected);
    let unmatched = &affected.blast_radius.unmatched_targets;
    let mut gaps = Vec::new();
    match map_gaps(repo_path, seeds, head_oid, "the head being checked") {
        Ok(MapGaps { missing, differs }) => {
            let missing_files: Vec<String> = seeds
                .iter()
                .filter(|path| missing.contains(*path))
                .cloned()
                .collect();
            if !missing_files.is_empty() {
                gaps.push(name_changed_files(
                    &missing_files,
                    "are not in the code map",
                ));
            }
            // An answer refused before the walk lists every file as unmatched.
            if walked {
                let unused: Vec<String> = unmatched
                    .iter()
                    .filter(|path| !missing.contains(*path))
                    .cloned()
                    .collect();
                if !unused.is_empty() {
                    gaps.push(name_changed_files(
                        &unused,
                        "have no recorded use in the code map",
                    ));
                }
                gaps.extend(differs);
            }
        }
        Err(error) if walked => {
            if !unmatched.is_empty() {
                gaps.push(name_changed_files(
                    unmatched,
                    "matched nothing in the code map",
                ));
            }
            gaps.push(format!(
                "could not check which changed files the code map holds: {error}"
            ));
        }
        // The refusal already says why there is no map to ask.
        Err(_) => {}
    }
    let mut walk = affected.tests.walk_incomplete.clone();
    append_affected_reason(
        &mut walk,
        affected.blast_radius.layers.walk_incomplete.clone(),
    );
    // The walk counts the files that are named above.
    gaps.extend(
        walk.iter()
            .flat_map(|walk| walk.split("; "))
            .filter(|clause| !clause.contains("matched no indexed traversal start"))
            .map(str::to_string),
    );
    (!gaps.is_empty()).then(|| gaps.join("; "))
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
    let diff = match git_captured(repo, &["diff", "--name-only", "-z", &range])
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

    // `-z`: without it git quotes and escapes any name that is not plain ASCII,
    // and the map knows no file by that spelling.
    let seeds: Vec<String> = diff
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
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
    let gaps = blast_gaps(repo_path, head_oid, &seeds, &affected);
    if !blast_was_walked(&affected) {
        let refusal = affected
            .blast_radius
            .layers
            .reason
            .or(affected.fail_closed_reason)
            .or(affected.reason);
        return PrPreflightDevmapBlast {
            available: false,
            changed_files_count: seeds.len(),
            total_impacted: 0,
            affected_tests_count: 0,
            truncated: false,
            reason: match (refusal, gaps) {
                (Some(refusal), Some(gaps)) => Some(format!("{refusal}; {gaps}")),
                (refusal, gaps) => refusal.or(gaps),
            },
        };
    }

    PrPreflightDevmapBlast {
        available: true,
        changed_files_count: seeds.len(),
        total_impacted: affected.blast_radius.total_impacted,
        // Not the listed items: those stop at the query's size limit.
        affected_tests_count: affected.tests.total as usize,
        truncated: affected.blast_radius.layers.truncated || affected.tests.truncated,
        reason: gaps,
    }
}

/// Sorts the check runs that need attention into `blockers` and `warnings`, and returns the
/// failing and the pending ones. A check whose result is not understood is said to be so: left
/// out, it would read as one that passed.
fn report_checks(
    checks: &[PullRequestCheckRun],
    blockers: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> (Vec<PullRequestCheckRun>, Vec<PullRequestCheckRun>) {
    let of = |bucket: &str| -> Vec<PullRequestCheckRun> {
        checks
            .iter()
            .filter(|check| check.bucket == bucket)
            .cloned()
            .collect()
    };
    let names = |checks: &[PullRequestCheckRun]| {
        let shown: Vec<&str> = checks.iter().take(5).map(|c| c.name.as_str()).collect();
        shown.join(", ")
    };
    let (failing, pending) = (of("fail"), of("pending"));
    if !failing.is_empty() {
        blockers.push(format!(
            "{} check run(s) failed: {}",
            failing.len(),
            names(&failing)
        ));
    }
    if !pending.is_empty() {
        warnings.push(format!("{} check run(s) still pending", pending.len()));
    }
    let unknown: Vec<PullRequestCheckRun> = checks
        .iter()
        .filter(|c| !matches!(c.bucket.as_str(), "pass" | "fail" | "pending" | "skipping"))
        .cloned()
        .collect();
    if !unknown.is_empty() {
        warnings.push(format!(
            "{} check run(s) with an unknown result: {}",
            unknown.len(),
            names(&unknown)
        ));
    }
    (failing, pending)
}

/// Evaluates GitHub branch-protection, merge-state, review-decision, CODEOWNERS,
/// required-check, and unresolved-thread requirements into `blockers` and `warnings`.
pub(crate) fn report_branch_protection(
    merge_state: &str,
    review_decision: &str,
    checks: &[PullRequestCheckRun],
    branch_protection: Option<&PrBranchProtectionSummary>,
    blockers: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    match merge_state.trim().to_ascii_uppercase().as_str() {
        "BLOCKED" => {
            blockers.push("GitHub branch protection blocks merge (merge state: BLOCKED)".into());
        }
        "BEHIND" => {
            blockers
                .push("Pull request branch is behind its base branch (merge state: BEHIND)".into());
        }
        "DIRTY"
            if !blockers
                .iter()
                .any(|b| b.contains("reports merge conflicts on this")) =>
        {
            blockers.push("GitHub reports merge conflicts on this pull request".into());
        }
        _ => {}
    }

    match review_decision.trim().to_ascii_uppercase().as_str() {
        "REVIEW_REQUIRED" => {
            blockers.push(
                "Required approving review is missing (review decision: REVIEW_REQUIRED)".into(),
            );
        }
        "CHANGES_REQUESTED" => {
            blockers.push("Reviewer requested changes (review decision: CHANGES_REQUESTED)".into());
        }
        _ => {}
    }

    if let Some(bp) = branch_protection {
        if let Some(required) = bp.approvals_missing(review_decision) {
            blockers.push(format!(
                "Branch protection requires {required} approving review(s) ({} approved)",
                bp.approving_review_count
            ));
        }
        if bp.requires_code_owner_reviews == Some(true)
            && bp.code_owner_approval_satisfied != Some(true)
        {
            blockers.push("CODEOWNERS review approval is required before merging".into());
        }
        if !bp.required_checks.is_empty() {
            let unmet: Vec<&str> = bp
                .required_checks
                .iter()
                // GitHub counts a skipped or neutral required check as met.
                .filter(|req| {
                    !checks.iter().any(|c| {
                        c.name == **req && matches!(c.bucket.as_str(), "pass" | "skipping")
                    })
                })
                .map(String::as_str)
                .collect();
            if !unmet.is_empty() {
                blockers.push(format!("{REQUIRED_CHECKS_UNMET}: {}", unmet.join(", ")));
            }
        }
        if bp.unresolved_threads_block() {
            let plus = if bp.unresolved_threads_truncated {
                "+"
            } else {
                ""
            };
            blockers.push(format!(
                "{}{plus} unresolved review thread(s) must be resolved before merging",
                bp.unresolved_thread_count
            ));
        }
        if !bp.available {
            if let Some(ref notice) = bp.fallback_notice {
                warnings.push(notice.clone());
            }
        }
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
    preflight_against(repo_path, number, base_ref_override, BaseSource::Read, None)
}

/// Where [`preflight_against`] reads the base branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseSource<'a> {
    /// The repository pull requests are read from, as last fetched; the local
    /// branch of that name stands in for one that was never fetched.
    Read,
    /// This Git remote's branch. Nothing stands in for it: unfetched,
    /// mergeability is unknown.
    Remote(&'a str),
    /// The local branch, for one that is pushed before the pull request opens.
    Local,
}

/// [`preflight_pull_request`] with the base read from `base_source`. Without a
/// `number`, `head_ref` names the local branch a pull request would open from;
/// it need not be checked out. `None` is the checked-out branch.
pub(crate) fn preflight_against(
    repo_path: &str,
    number: Option<u64>,
    base_ref_override: Option<&str>,
    base_source: BaseSource<'_>,
    head_ref: Option<&str>,
) -> Result<PrPreflightReport, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let (working_tree_clean, dirty_files_count) = check_working_tree_clean(&repo)
        .map_err(|e| CommandError::plain(format!("could not check working tree: {e}")))?;

    let remote_name = discover_remote_name(&repo);
    let mut warnings: Vec<String> = Vec::new();
    let mut blockers: Vec<String> = Vec::new();

    let named_head = head_ref.map(str::trim).filter(|head| !head.is_empty());
    if number.is_some() && named_head.is_some() {
        return Err("A pull request number already names the head branch".into());
    }
    let named_head = named_head
        .map(|branch| local_branch_tip(&repo, branch).map(|oid| (branch.to_string(), oid)))
        .transpose()?;
    let checked_out = match number {
        Some(_) => None,
        None => GitReader::current_branch(repo_path)?,
    };
    // Uncommitted files say nothing about a branch that is not checked out.
    let is_checked_out = named_head
        .as_ref()
        .is_none_or(|(branch, _)| checked_out.as_deref() == Some(branch.as_str()));

    if !working_tree_clean && is_checked_out {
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

    let forge_kind = active_forge_kind(repo_path);
    let (
        head_ref,
        base_ref,
        head_oid,
        ci_status,
        failing_checks,
        pending_checks,
        merge_state,
        review_decision,
        branch_protection,
    ) = if let Some(pr_number) = number {
        if pr_number == 0 {
            return Err("Invalid pull request number".into());
        }
        if forge_kind == super::forge::ForgeKind::GitHub {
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
                    merge_state: String::new(),
                    review_decision: String::new(),
                    branch_protection: None,
                    auto_merge_allowed: false,
                    merge_gate_passes: false,
                    auto_merge_gate_passes: false,
                    warnings: vec![reason],
                    blockers: Vec::new(),
                });
            }
        }
        let detail = view_pull_request(repo_path, pr_number)?;
        if detail.is_draft {
            blockers.push("Pull request is still marked as draft".into());
        }
        if !detail.state.eq_ignore_ascii_case("OPEN") {
            blockers.push(format!("Pull request state is {}", detail.state));
        }
        if detail.mergeable.eq_ignore_ascii_case("CONFLICTING") {
            blockers.push(format!(
                "{} reports merge conflicts on this {}",
                forge_kind.label(),
                forge_kind.pr_noun().to_ascii_lowercase()
            ));
        }

        let mut resolved_head_oid = detail.head_oid.clone();
        if !commit_exists_locally(&repo, &resolved_head_oid) {
            if let Some(ref rname) = remote_name {
                let mut guard = PreflightStagingRef::new(repo.clone(), pr_number);
                match guard.fetch_pr_head(rname, pr_number, forge_kind) {
                    Ok(fetched_oid) => {
                        if is_full_oid(&resolved_head_oid) && fetched_oid != resolved_head_oid {
                            warnings.push(format!(
                                "Fetched remote head ({}) differs from forge head_oid ({})",
                                &fetched_oid[..8.min(fetched_oid.len())],
                                &resolved_head_oid[..8.min(resolved_head_oid.len())]
                            ));
                        }
                        resolved_head_oid = fetched_oid;
                        staging_guard = Some(guard);
                    }
                    Err(err) => {
                        warnings.push(format!(
                            "Could not fetch {} head ref locally: {err}",
                            forge_kind.pr_noun()
                        ));
                    }
                }
            } else {
                warnings.push(
                    "No forge remote found locally to fetch head commit for merge-tree check"
                        .into(),
                );
            }
        }

        let (failing, pending) = report_checks(&detail.checks, &mut blockers, &mut warnings);
        // Read here and not with the detail: only a merge asks for it, and the
        // query can take as long as the detail itself.
        let branch_protection = match discover_github_remote(repo_path)? {
            Some(remote) if detail.state.eq_ignore_ascii_case("OPEN") => {
                Some(fetch_pr_branch_protection(
                    &remote,
                    pr_number,
                    &detail.review_decision,
                    &detail.merge_state,
                ))
            }
            _ => None,
        };
        report_branch_protection(
            &detail.merge_state,
            &detail.review_decision,
            &detail.checks,
            branch_protection.as_ref(),
            &mut blockers,
            &mut warnings,
        );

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
            detail.merge_state,
            detail.review_decision,
            branch_protection,
        )
    } else {
        let named = named_head.is_some();
        let (head_branch, head_oid) = named_head.unwrap_or_else(|| {
            let head_oid = git_text(&repo, &["rev-parse", "HEAD"])
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            (checked_out.unwrap_or_default(), head_oid)
        });
        let base = base_ref_override
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| default_base(&repo).base.map(|(name, _)| name))
            .unwrap_or_else(|| "main".to_string());
        if head_branch.is_empty() {
            blockers.push("HEAD is detached; checkout a branch before opening a PR".into());
        } else if head_branch == base {
            let which = if named { "Head" } else { "Current" };
            blockers.push(format!("{which} branch and base branch are both {base}"));
        }
        (
            head_branch,
            base,
            head_oid,
            "none".to_string(),
            Vec::new(),
            Vec::new(),
            String::new(),
            String::new(),
            None,
        )
    };

    let base_oid = match base_source {
        BaseSource::Remote(remote) => {
            let tracked = format!("refs/remotes/{remote}/{base_ref}^{{commit}}");
            git_text(&repo, &["rev-parse", "--verify", &tracked])
                .map(|oid| oid.trim().to_string())
                .unwrap_or_default()
        }
        BaseSource::Local => local_branch_tip(&repo, &base_ref)?,
        BaseSource::Read => {
            resolve_base_oid(&repo, &base_ref, remote_name.as_deref()).unwrap_or_default()
        }
    };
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

    let mut mergeability =
        quarantined_merge_check(&repo, &base_oid, &head_oid, PREFLIGHT_MERGE_BUDGET);
    match base_source {
        BaseSource::Remote(remote) if base_oid.is_empty() => {
            mergeability.reason = Some(format!(
                "`{base_ref}` of the `{remote}` remote has not been fetched, so the merge was not checked against it"
            ));
        }
        _ => {}
    }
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
    let unchecked = collision_radar
        .reason
        .as_deref()
        .is_some_and(|reason| reason.contains("not checked"));
    // A conflict's reason is repeated only when it carries the unchecked note.
    let unchecked_in_conflict = collision_radar.state == "conflict" && unchecked;
    if collision_radar.claim_conflicts > 0 || collision_radar.semantic_conflicts > 0 {
        let semantic = collision_radar.semantic_conflicts;
        // A layer that did not run has no count to report.
        let semantic = if unchecked && semantic == 0 {
            String::new()
        } else {
            format!(" and {semantic} semantic")
        };
        warnings.push(format!(
            "Collision radar detected {} claim{semantic} overlap(s) for {head_ref}",
            collision_radar.claim_conflicts
        ));
    }
    if matches!(collision_radar.state.as_str(), "incomplete" | "unknown") || unchecked_in_conflict {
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

    let policy = PrCoordinator::for_repo(repo_path).gate_policy();
    let mut report = PrPreflightReport {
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
        merge_state,
        review_decision,
        branch_protection,
        auto_merge_allowed: number.is_some() && policy.allow_auto_merge,
        merge_gate_passes: false,
        auto_merge_gate_passes: false,
        warnings,
        blockers,
    };
    if let Some(number) = number {
        let merge = PrGateAction::Merge {
            number,
            expected_head_oid: report.head_oid.clone(),
        };
        report.merge_gate_passes =
            evaluate_preflight_gate(&report, &policy, &merge, false, None).is_ok();
        if policy.allow_auto_merge {
            let auto_merge = PrGateAction::AutoMerge {
                number,
                expected_head_oid: report.head_oid.clone(),
            };
            report.auto_merge_gate_passes =
                evaluate_preflight_gate(&report, &policy, &auto_merge, false, None).is_ok();
        }
    }
    Ok(report)
}

/// Fail-closed preflight gate invoked before `gh pr merge` unless the caller
/// passes an explicit override.
///
/// Always evaluates fresh preflight state against the repository's
/// [`super::pr_coordinator::PrGatePolicy`] (fail-closed by default: stale head,
/// merge conflicts, failing CI checks, and failed `ci_local` notes).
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
mod tests {
    use super::*;
    use crate::engine::provenance::{write_verification_note, VerificationNote};
    use crate::test_support::{git_in, git_repo};

    #[test]
    fn report_branch_protection_records_blockers_and_fallback_warning() {
        let bp = PrBranchProtectionSummary {
            available: true,
            required_checks: vec!["CI / test".into(), "lint".into()],
            required_approving_review_count: Some(2),
            approving_review_count: 1,
            requires_code_owner_reviews: Some(true),
            code_owner_approval_satisfied: Some(false),
            requires_conversation_resolution: Some(true),
            unresolved_thread_count: 2,
            unresolved_threads_truncated: false,
            fallback_notice: None,
        };
        let checks = vec![PullRequestCheckRun {
            name: "CI / test".into(),
            status: "COMPLETED".into(),
            conclusion: "SUCCESS".into(),
            check_run_id: Some(1),
            workflow_run_id: None,
            is_actions_job: false,
            details_url: String::new(),
            workflow_name: "CI".into(),
            bucket: "pass".into(),
        }];
        let mut blockers = Vec::new();
        let mut warnings = Vec::new();
        report_branch_protection(
            "BLOCKED",
            "REVIEW_REQUIRED",
            &checks,
            Some(&bp),
            &mut blockers,
            &mut warnings,
        );
        assert!(blockers.iter().any(|b| b.contains("BLOCKED")));
        assert!(blockers.iter().any(|b| b.contains("REVIEW_REQUIRED")));
        assert!(blockers.iter().any(|b| b.contains("2 approving review")));
        assert!(blockers.iter().any(|b| b.contains("CODEOWNERS")));
        assert!(blockers.iter().any(|b| b.contains("lint")));
        assert!(blockers
            .iter()
            .any(|b| b.contains("2 unresolved review thread")));
        assert!(warnings.is_empty());

        // An open thread blocks only where the repository requires it resolved,
        // and a required check that was skipped is met.
        for required in [Some(false), None] {
            let open_threads = PrBranchProtectionSummary {
                available: true,
                required_checks: vec!["docs".into()],
                requires_conversation_resolution: required,
                unresolved_thread_count: 3,
                ..PrBranchProtectionSummary::default()
            };
            let skipped = [PullRequestCheckRun {
                name: "docs".into(),
                bucket: "skipping".into(),
                ..checks[0].clone()
            }];
            let mut none = Vec::new();
            report_branch_protection(
                "CLEAN",
                "",
                &skipped,
                Some(&open_threads),
                &mut none,
                &mut warnings,
            );
            assert!(none.is_empty(), "{required:?}: {none:?}");
        }

        // Counted approvals decide; where the reviews could not be read, GitHub's
        // own decision does. The merge gate goes by the same rule.
        for (available, blocked) in [(false, false), (true, true)] {
            let unapproved = PrBranchProtectionSummary {
                available,
                required_approving_review_count: Some(1),
                ..PrBranchProtectionSummary::default()
            };
            let mut found = Vec::new();
            report_branch_protection(
                "CLEAN",
                "APPROVED",
                &[],
                Some(&unapproved),
                &mut found,
                &mut Vec::new(),
            );
            assert_eq!(!found.is_empty(), blocked, "available: {available}");
        }

        // Fallback mode still blocks on BEHIND / CHANGES_REQUESTED and warns on unavailable GraphQL.
        let degraded = PrBranchProtectionSummary {
            available: false,
            fallback_notice: Some("GraphQL unavailable".into()),
            ..PrBranchProtectionSummary::default()
        };
        let mut fb_blockers = Vec::new();
        let mut fb_warnings = Vec::new();
        report_branch_protection(
            "BEHIND",
            "CHANGES_REQUESTED",
            &[],
            Some(&degraded),
            &mut fb_blockers,
            &mut fb_warnings,
        );
        assert!(fb_blockers.iter().any(|b| b.contains("BEHIND")));
        assert!(fb_blockers.iter().any(|b| b.contains("CHANGES_REQUESTED")));
        assert_eq!(fb_warnings, vec!["GraphQL unavailable"]);
    }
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
    fn a_base_of_another_repository_is_never_stood_in_for() {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "shared.txt", "line1\n", "base");
        let base = git_text(root, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        git_in(root, &["checkout", "-b", "feat/clean"]);
        make_commit(root, "feature.txt", "hello\n", "feat");
        let path = root.to_str().unwrap();

        // The local branch of that name is there and does merge cleanly.
        let report =
            preflight_against(path, None, Some(&base), BaseSource::Remote("origin"), None).unwrap();
        assert_eq!(report.mergeability.state, "unknown");
        assert_eq!(report.base_oid, "");
        assert!(
            report
                .mergeability
                .reason
                .as_deref()
                .is_some_and(|why| why.contains("has not been fetched")),
            "{:?}",
            report.mergeability.reason
        );

        let tracked = format!("refs/remotes/origin/{base}");
        git_in(root, &["update-ref", &tracked, &base]);
        let report =
            preflight_against(path, None, Some(&base), BaseSource::Remote("origin"), None).unwrap();
        assert_eq!(report.mergeability.state, "clean");
    }

    /// `main`, and three branches off it: `feat/a` and `feat/c` merge cleanly,
    /// `feat/b` conflicts. `main` is checked out.
    fn three_branches() -> tempfile::TempDir {
        let dir = git_repo();
        let root = dir.path();
        make_commit(root, "shared.txt", "line1\n", "base");
        git_in(root, &["branch", "-M", "main"]);
        for (branch, file) in [
            ("feat/a", "a.txt"),
            ("feat/b", "shared.txt"),
            ("feat/c", "c.txt"),
        ] {
            git_in(root, &["checkout", "-b", branch, "main"]);
            make_commit(root, file, branch, branch);
        }
        git_in(root, &["checkout", "main"]);
        make_commit(root, "shared.txt", "main change\n", "main moves");
        dir
    }

    #[test]
    fn a_named_head_is_judged_instead_of_the_checked_out_branch() {
        let dir = three_branches();
        let root = dir.path();
        let path = root.to_str().unwrap();
        let judge = |head| preflight_against(path, None, Some("main"), BaseSource::Read, head);

        git_in(root, &["checkout", "feat/a"]);
        fs::write(root.join("untracked.txt"), "dirty").unwrap();
        let conflicting = judge(Some("feat/b")).unwrap();
        assert_eq!(conflicting.head_ref, "feat/b");
        assert_eq!(conflicting.verdict, "blocked");
        assert_eq!(conflicting.mergeability.state, "conflict");
        assert!(
            !conflicting
                .warnings
                .iter()
                .any(|w| w.contains("uncommitted")),
            "another branch's files: {:?}",
            conflicting.warnings
        );
        let here = judge(None).unwrap();
        assert_eq!(here.head_ref, "feat/a");
        assert_eq!(here.mergeability.state, "clean");
        assert!(here.warnings.iter().any(|w| w.contains("uncommitted")));

        // Neither the base branch nor a detached HEAD checked out refuses it.
        for at in [["checkout", "main"], ["checkout", "--detach"]] {
            git_in(root, &at);
            let clean = judge(Some("feat/c")).unwrap();
            assert_eq!(clean.blockers, Vec::<String>::new(), "{at:?}");
            assert_eq!(clean.mergeability.state, "clean", "{at:?}");
        }
        assert!(judge(Some("main"))
            .unwrap()
            .blockers
            .iter()
            .any(|b| b == "Head branch and base branch are both main"));
    }

    #[test]
    fn a_head_that_is_not_a_local_branch_is_an_error() {
        let dir = three_branches();
        let path = dir.path().to_str().unwrap();
        for head in ["feat/none", "me:feat/a", "-x"] {
            assert!(
                preflight_against(path, None, Some("main"), BaseSource::Read, Some(head)).is_err(),
                "{head}"
            );
        }
        assert!(
            preflight_against(path, Some(7), None, BaseSource::Read, Some("feat/a")).is_err(),
            "a number names its own head"
        );
    }

    #[test]
    fn a_base_that_is_pushed_first_is_judged_as_it_is_here() {
        let dir = three_branches();
        let root = dir.path();
        let path = root.to_str().unwrap();
        git_in(
            root,
            &["remote", "add", "origin", "https://github.com/acme/app.git"],
        );
        // `feat/b` was published, then rewritten here; `feat/top` sits on the rewrite.
        git_in(
            root,
            &["update-ref", "refs/remotes/origin/feat/b", "feat/b"],
        );
        git_in(root, &["checkout", "-B", "feat/b", "feat/a"]);
        make_commit(root, "shared.txt", "rewritten\n", "rewritten");
        git_in(root, &["checkout", "-b", "feat/top"]);
        make_commit(root, "shared.txt", "on top\n", "top");
        let judge = |from| {
            preflight_against(path, None, Some("feat/b"), from, Some("feat/top"))
                .unwrap()
                .mergeability
                .state
        };
        assert_eq!(judge(BaseSource::Read), "conflict");
        assert_eq!(judge(BaseSource::Local), "clean");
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

    /// A branch that changes `src/callee.rs` and adds `tests/callee_test.rs`, which
    /// calls it, with a fresh map of its head. `extra` files are committed between
    /// the two. The map holds the `.rs` ones, as a real one would. Returns the repository, its canonical path, the base branch and the map's database.
    fn mapped_branch(extra: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, String, PathBuf) {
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
        for (path, text) in extra {
            fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            make_commit(root, path, text, "extra file");
        }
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
        let mut files = vec!["tests/callee_test.rs", "src/callee.rs"];
        files.extend(
            extra
                .iter()
                .map(|(path, _)| *path)
                .filter(|path| path.ends_with(".rs")),
        );
        for (id, path) in (1i64..).zip(files.iter().copied()) {
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
                .unwrap();
        }
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, '{\"total_files\":2,\"total_symbols\":2,\"total_edges\":1,\"dead_symbols\":[],\"communities\":[],\"status\":\"Ok\",\"unresolved_calls\":0}', ?2)",
            (&head_sha, canon_root.to_string_lossy().as_ref()),
        )
        .unwrap();
        crate::test_support::stamp_current_resolver_epoch(&conn);
        for (id, path) in (1i64..).zip(files.iter().copied()) {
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
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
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
        (dir, canon_root, base_branch, db_path)
    }

    #[test]
    fn local_preflight_surfaces_devmap_blast_radius_when_store_present() {
        let (_dir, canon_root, base_branch, _db) = mapped_branch(&[]);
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

    fn blast_of(root: &Path, base: &str, head: &str) -> PrPreflightDevmapBlast {
        let oid = |rev: &str| {
            git_text(root, &["rev-parse", rev])
                .unwrap()
                .trim()
                .to_string()
        };
        inspect_devmap_blast(root, root.to_str().unwrap(), &oid(base), &oid(head))
    }

    #[test]
    fn a_blast_names_the_changed_files_the_code_map_does_not_know() {
        let (_dir, root, base, _db) = mapped_branch(&[
            ("docs/notes.txt", "a\n"),
            ("src/naïve.rs", "pub fn n() {}\n"),
        ]);

        let report = preflight_pull_request(root.to_str().unwrap(), None, Some(&base)).unwrap();
        let blast = report.devmap_blast;
        assert!(blast.available, "{blast:?}");
        assert_eq!(blast.changed_files_count, 4);
        let reason = blast.reason.expect("the counts leave a file out");
        assert!(
            reason.contains("1 changed file(s) are not in the code map: docs/notes.txt"),
            "{reason}"
        );
        assert!(
            reason.contains(
                "2 changed file(s) have no recorded use in the code map: \
                 src/naïve.rs, tests/callee_test.rs"
            ),
            "{reason}"
        );

        // With nothing left to count, the file is named beside the refusal.
        let blast = blast_of(&root, "HEAD~3", "HEAD~2");
        assert!(!blast.available, "{blast:?}");
        let reason = blast.reason.expect("a refusal states a reason");
        assert!(
            reason.ends_with("1 changed file(s) are not in the code map: docs/notes.txt"),
            "{reason}"
        );
    }

    /// Adds calls to the map. `test_callee` is in `tests/callee_test.rs`, and every
    /// other symbol is in `src/callee.rs`.
    fn link(db: &Path, calls: impl IntoIterator<Item = (String, String)>) {
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
        for (id, (source, target)) in (1i64..).zip(calls) {
            conn.execute(
                "INSERT INTO edge_rows
                   (edge_id, source_file_id, target_file_id, source_symbol, target_symbol,
                    edge_kind, confidence, valid_from, valid_to)
                 VALUES (?1, 2, ?4, ?2, ?3, 'Calls', 0.9, 1, NULL)",
                (
                    id,
                    &source,
                    &target,
                    if target == "test_callee" { 1 } else { 2 },
                ),
            )
            .unwrap();
        }
    }

    #[test]
    fn a_blast_gives_no_reason_when_its_counts_are_whole() {
        let (_dir, root, base, db) = mapped_branch(&[]);
        link(&db, [("run_all".to_string(), "test_callee".to_string())]);
        let blast = blast_of(&root, &base, "HEAD");
        assert!(blast.available, "{blast:?}");
        assert_eq!(blast.reason, None);

        // The map is of the checkout. Asked about another head, it says so.
        let blast = blast_of(&root, &base, "HEAD~1");
        assert!(blast.available, "{blast:?}");
        let reason = blast.reason.expect("the map is not of this head");
        assert!(
            reason.contains("the head being checked, in tests/callee_test.rs"),
            "{reason}"
        );
    }

    /// Freshness compares the map with the files on disk, so a map that took in an
    /// uncommitted edit is fresh and still is not a map of the head.
    #[test]
    fn a_blast_says_when_the_checkout_differs_from_the_head() {
        let (_dir, root, base, db) = mapped_branch(&[("docs/notes.txt", "a\n")]);
        link(&db, [("run_all".to_string(), "test_callee".to_string())]);
        fs::write(root.join("docs/notes.txt"), "edited\n").unwrap();
        let blast = blast_of(&root, &base, "HEAD");
        assert!(blast.available, "{blast:?}");
        let reason = blast.reason.expect("the map is not of the head");
        assert!(
            reason.contains("the head being checked, in docs/notes.txt"),
            "{reason}"
        );
    }

    /// The engine matches `lib.rs` to any `…/lib.rs`, so an unknown file can be
    /// counted by another file's callers without being unmatched.
    #[test]
    fn a_blast_names_an_unknown_file_that_another_files_name_matched() {
        let (_dir, root, base, db) = mapped_branch(&[("callee.rs", "pub fn gone() {}\n")]);
        git_in(&root, &["rm", "-q", "callee.rs"]);
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("DELETE FROM file_rows WHERE file_id = 3", [])
            .unwrap();
        drop(conn);
        let blast = blast_of(&root, &base, "HEAD");
        assert!(blast.available, "{blast:?}");
        let reason = blast.reason.expect("the map does not hold the file");
        assert!(
            reason.contains("1 changed file(s) are not in the code map: callee.rs"),
            "{reason}"
        );
    }

    /// Sixteen files are asked about at a time.
    #[test]
    fn a_batch_of_unknown_files_does_not_discard_the_other_counts() {
        let notes: Vec<String> = (10..40).map(|n| format!("docs/{n}.txt")).collect();
        let extra: Vec<(&str, &str)> = notes.iter().map(|path| (path.as_str(), "a\n")).collect();
        let (_dir, root, base, _db) = mapped_branch(&extra);
        let blast = blast_of(&root, &base, "HEAD");
        assert!(blast.available, "{blast:?}");
        assert_eq!(blast.changed_files_count, 32);
        assert_eq!((blast.total_impacted, blast.affected_tests_count), (1, 1));
        let reason = blast.reason.expect("the counts leave files out");
        assert!(
            reason.starts_with("30 changed file(s) are not in the code map: docs/10.txt, "),
            "{reason}"
        );
        assert!(!reason.contains("traversal start"), "{reason}");
    }

    #[test]
    fn a_blast_says_when_the_walk_stopped_early() {
        let (_dir, root, _base, db) = mapped_branch(&[]);
        let caller = |n: usize| match n {
            0 => "test_callee".to_string(),
            n => format!("caller_{n}"),
        };
        link(&db, (0..20).map(|n| (caller(n + 1), caller(n))));
        let blast = blast_of(&root, "HEAD~1", "HEAD");
        assert!(blast.available, "{blast:?}");
        let reason = blast.reason.expect("callers past the limit are left out");
        assert!(reason.contains("depth"), "{reason}");
    }

    #[test]
    fn a_long_list_of_changed_files_is_counted_not_spelled_out() {
        let paths: Vec<String> = (0..8).map(|n| format!("f{n}.txt")).collect();
        assert_eq!(
            name_changed_files(&paths, "are missing"),
            "8 changed file(s) are missing: f0.txt, f1.txt, f2.txt, f3.txt, f4.txt and 3 more"
        );
    }

    #[test]
    fn a_check_with_an_unknown_result_is_reported() {
        let check = |name: &str, bucket: &str| PullRequestCheckRun {
            name: name.into(),
            bucket: bucket.into(),
            status: String::new(),
            conclusion: String::new(),
            check_run_id: None,
            workflow_run_id: None,
            is_actions_job: false,
            details_url: String::new(),
            workflow_name: String::new(),
        };
        let checks = [
            check("lint", "pass"),
            check("docs", "skipping"),
            check("build", "unknown"),
            check("test", "fail"),
            check("slow", "pending"),
        ];
        let (mut blockers, mut warnings) = (Vec::new(), Vec::new());
        let (failing, pending) = report_checks(&checks, &mut blockers, &mut warnings);
        assert_eq!((failing.len(), pending.len()), (1, 1));
        assert_eq!(blockers, ["1 check run(s) failed: test"]);
        assert!(
            warnings.contains(&"1 check run(s) with an unknown result: build".to_string()),
            "{warnings:?}"
        );
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn an_unchecked_semantic_layer_is_said_beside_conflicts_and_incomplete_scans() {
        let note = "Symbol-level collisions not checked. why";
        let counts = |claim_conflicts, truncated| RadarCounts {
            odb_conflicts: 0,
            claim_conflicts,
            semantic_conflicts: 0,
            odb_unknown: 0,
            scan_errors: 0,
            truncated,
        };
        for (claims, truncated, state) in [(1, false, "conflict"), (0, true, "incomplete")] {
            let (got, reason) = radar_state(counts(claims, truncated), Some(note));
            let reason = reason.expect("states a reason");
            assert_eq!(got, state);
            assert!(reason.contains(note), "{reason}");
            assert!(!reason.contains("0 semantic"), "{reason}");
        }
        let (state, reason) = radar_state(counts(0, false), Some(note));
        assert_eq!(
            (state.as_str(), reason.as_deref()),
            ("incomplete", Some(note))
        );
        assert_eq!(radar_state(counts(0, false), None).0, "clean");
    }
}
