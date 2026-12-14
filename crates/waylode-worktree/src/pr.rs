//! Deterministic local pull request orchestration (`waylode-worktree pr`).
//!
//! Implements the four subcommands consumed by Manvi's `devcouncil_pr_*` agent
//! tools and `pr.*` serve operations:
//! - `sync`: fetches `refs/pull/<n>/head` locally without touching the working tree or index.
//! - `cluster`: groups locally fetched PR refs by canonical `git patch-id --stable`.
//! - `dry-run`: computes topological stack order, ODB-quarantined `git merge-tree --write-tree`
//!   conflict checks, locked-branch exclusions, and a deterministic SHA-256 `plan_hash`.
//! - `apply`: verifies `--plan-hash`, `--approval-receipt`, and optional `--expect-head-sha`
//!   assertions before applying merges/closures (never uses `--admin`, never force-pushes,
//!   never deletes locked branches).

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::{Duration, Instant};
use waylode_lib::engine::git_cli::{
    git_text, git_text_network, git_with_stdin, validate_repo_git_safe,
};
use waylode_lib::engine::git_reader::compute_default_base;
use waylode_lib::engine::object_quarantine::{MergeOutcome, ObjectQuarantine};
use waylode_lib::engine::process::run_command_in;
use waylode_lib::engine::provenance::compute_stable_patch_id;
use waylode_lib::github::pr_worktree::{
    parse_pr_head_ref, pr_head_ref, validate_fetchable_remote_name,
};
use waylode_lib::github::{gh_repo_flags, pick_named_github_remote};
use waylode_lib::ipc_error::CommandError;

const MERGE_TREE_DEADLINE_SECS: u64 = 60;
const GH_COMMAND_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMethod {
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "squash" => Ok(Self::Squash),
            "merge" => Ok(Self::Merge),
            "rebase" => Ok(Self::Rebase),
            other => Err(format!(
                "invalid --method {other:?} (expected squash, merge, or rebase)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Squash => "squash",
            Self::Merge => "merge",
            Self::Rebase => "rebase",
        }
    }

    fn gh_flag(self) -> &'static str {
        match self {
            Self::Squash => "--squash",
            Self::Merge => "--merge",
            Self::Rebase => "--rebase",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PrAction {
    Sync {
        remote: String,
        pr_numbers: Vec<u64>,
        offline: bool,
    },
    Cluster {
        base: Option<String>,
        locked_branches: Vec<String>,
    },
    DryRun {
        base: Option<String>,
        method: MergeMethod,
        delete_branch: bool,
        locked_branches: Vec<String>,
    },
    Apply {
        plan_hash: String,
        approval_receipt: String,
        approved_by: Option<String>,
        base: Option<String>,
        method: MergeMethod,
        delete_branch: bool,
        locked_branches: Vec<String>,
        expected_head_shas: Vec<(u64, String)>,
        rate_limit_delay_ms: u64,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct PrArgs {
    pub repo: String,
    pub action: PrAction,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PrRefRecord {
    pub pr: u64,
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub head_sha: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PrClusterMember {
    pub pr: u64,
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub head_sha: String,
    pub merge_base: String,
    pub empty_diff: bool,
    pub locked: bool,
    pub locked_matches: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PrCluster {
    pub cluster_id: String,
    pub patch_id: Option<String>,
    pub canonical_pr: u64,
    pub duplicate_prs: Vec<u64>,
    pub members: Vec<PrClusterMember>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PrPlanAction {
    pub pr: u64,
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub head_sha: String,
    pub action: String,
    pub method: String,
    pub delete_branch: bool,
    pub locked: bool,
    pub locked_matches: Vec<String>,
    pub depends_on: Vec<u64>,
    pub conflict_status: String,
    pub conflict_paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PrDuplicateClosure {
    pub pr: u64,
    pub head_sha: String,
    pub canonical_pr: u64,
    pub patch_id: String,
}

#[derive(Debug, Clone, Serialize)]
struct ComputedPlan {
    repo_display: String,
    base_ref: String,
    base_full_ref: Option<String>,
    base_sha: String,
    method: String,
    delete_branch: bool,
    locked_branches: Vec<String>,
    plan_hash: String,
    merge_order: Vec<u64>,
    actions: Vec<PrPlanAction>,
    close_duplicates: Vec<PrDuplicateClosure>,
    skipped: Vec<PrPlanAction>,
    head_shas: BTreeMap<u64, String>,
}

/// Parses a `<pr_number>=<sha>` head-SHA assertion pair.
pub fn parse_expected_head_sha(raw: &str) -> Result<(u64, String), String> {
    let trimmed = raw.trim();
    let Some((pr_part, sha_part)) = trimmed.split_once('=') else {
        return Err(format!(
            "invalid --expect-head-sha {raw:?} (expected <pr_number>=<sha>)"
        ));
    };
    let pr: u64 = pr_part.trim().parse().map_err(|_| {
        format!("invalid PR number in --expect-head-sha {raw:?} (expected positive integer)")
    })?;
    if pr == 0 {
        return Err(format!(
            "invalid PR number 0 in --expect-head-sha {raw:?} (expected >= 1)"
        ));
    }
    let sha = sha_part.trim().to_ascii_lowercase();
    if sha.len() < 7 || sha.len() > 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid commit SHA in --expect-head-sha {raw:?} (expected hex SHA)"
        ));
    }
    Ok((pr, sha))
}

/// Executes a `waylode-worktree pr <sync|cluster|dry-run|apply>` command.
pub fn execute_pr(args: PrArgs) -> Result<Value, String> {
    let repo = validate_repo_git_safe(&args.repo).map_err(CommandError::into_message)?;
    match args.action {
        PrAction::Sync {
            remote,
            pr_numbers,
            offline,
        } => execute_sync(&repo, &remote, &pr_numbers, offline),
        PrAction::Cluster {
            base,
            locked_branches,
        } => execute_cluster(&repo, base.as_deref(), &locked_branches),
        PrAction::DryRun {
            base,
            method,
            delete_branch,
            locked_branches,
        } => execute_dry_run(
            &repo,
            base.as_deref(),
            method,
            delete_branch,
            &locked_branches,
        ),
        PrAction::Apply {
            plan_hash,
            approval_receipt,
            approved_by,
            base,
            method,
            delete_branch,
            locked_branches,
            expected_head_shas,
            rate_limit_delay_ms,
        } => execute_apply(
            &repo,
            &plan_hash,
            &approval_receipt,
            approved_by.as_deref(),
            base.as_deref(),
            method,
            delete_branch,
            &locked_branches,
            &expected_head_shas,
            rate_limit_delay_ms,
        ),
    }
}

fn execute_sync(
    repo: &Path,
    remote: &str,
    pr_numbers: &[u64],
    offline: bool,
) -> Result<Value, String> {
    validate_fetchable_remote_name(remote).map_err(CommandError::into_message)?;
    for &n in pr_numbers {
        if n == 0 {
            return Err("PR number must be >= 1".to_string());
        }
    }

    if !offline {
        let mut fetch_args: Vec<String> = vec![
            "fetch".to_string(),
            "--no-tags".to_string(),
            "--no-write-fetch-head".to_string(),
            "--".to_string(),
            remote.to_string(),
        ];
        if pr_numbers.is_empty() {
            fetch_args.push("+refs/pull/*/head:refs/pull/*/head".to_string());
        } else {
            let unique: BTreeSet<u64> = pr_numbers.iter().copied().collect();
            for n in unique {
                let r = pr_head_ref(n);
                fetch_args.push(format!("+{r}:{r}"));
            }
        }
        let arg_refs: Vec<&str> = fetch_args.iter().map(String::as_str).collect();
        git_text_network(repo, &arg_refs).map_err(CommandError::into_message)?;
    }

    let filter: Option<BTreeSet<u64>> = if pr_numbers.is_empty() {
        None
    } else {
        Some(pr_numbers.iter().copied().collect())
    };
    let refs = list_local_pr_refs(repo, filter.as_ref())?;
    Ok(json!({
        "ok": true,
        "subcommand": "sync",
        "repo": repo.display().to_string(),
        "remote": remote,
        "offline": offline,
        "fetched_count": refs.len(),
        "refs": refs,
    }))
}

fn execute_cluster(
    repo: &Path,
    base: Option<&str>,
    locked_branches: &[String],
) -> Result<Value, String> {
    let (base_ref, _base_full_ref, base_sha) = resolve_base(repo, base)?;
    let locked_set = normalize_locked_branches(locked_branches);
    let refs = list_local_pr_refs(repo, None)?;
    let clusters = build_clusters(repo, &base_sha, &refs, &locked_set)?;
    let duplicate_count: usize = clusters.iter().map(|c| c.duplicate_prs.len()).sum();

    Ok(json!({
        "ok": true,
        "subcommand": "cluster",
        "repo": repo.display().to_string(),
        "base_ref": base_ref,
        "base_sha": base_sha,
        "locked_branches": locked_set.iter().cloned().collect::<Vec<_>>(),
        "total_prs": refs.len(),
        "cluster_count": clusters.len(),
        "duplicate_count": duplicate_count,
        "clusters": clusters,
    }))
}

fn execute_dry_run(
    repo: &Path,
    base: Option<&str>,
    method: MergeMethod,
    delete_branch: bool,
    locked_branches: &[String],
) -> Result<Value, String> {
    let plan = compute_plan(repo, base, method, delete_branch, locked_branches)?;
    Ok(json!({
        "ok": true,
        "subcommand": "dry-run",
        "repo": plan.repo_display,
        "base_ref": plan.base_ref,
        "base_sha": plan.base_sha,
        "method": plan.method,
        "delete_branch": plan.delete_branch,
        "locked_branches": plan.locked_branches,
        "plan_hash": plan.plan_hash,
        "merge_order": plan.merge_order,
        "actions": plan.actions,
        "close_duplicates": plan.close_duplicates,
        "skipped": plan.skipped,
    }))
}

#[allow(clippy::too_many_arguments)]
fn execute_apply(
    repo: &Path,
    plan_hash: &str,
    approval_receipt: &str,
    approved_by: Option<&str>,
    base: Option<&str>,
    method: MergeMethod,
    delete_branch: bool,
    locked_branches: &[String],
    expected_head_shas: &[(u64, String)],
    rate_limit_delay_ms: u64,
) -> Result<Value, String> {
    let provided_hash = plan_hash.trim().to_ascii_lowercase();
    if provided_hash.is_empty() {
        return Err("refused: --plan-hash is required before applying PR mutations".to_string());
    }
    let receipt = approval_receipt.trim();
    if receipt.is_empty() {
        return Err(
            "refused: --approval-receipt is required before applying PR mutations".to_string(),
        );
    }

    let plan = compute_plan(repo, base, method, delete_branch, locked_branches)?;
    if plan.plan_hash != provided_hash {
        return Err(format!(
            "refused: plan_hash mismatch (expected {}, recomputed {})",
            provided_hash, plan.plan_hash
        ));
    }

    for (pr, expected_sha) in expected_head_shas {
        let Some(actual_sha) = plan.head_shas.get(pr) else {
            return Err(format!(
                "refused: head_sha mismatch for PR #{pr}: ref {} not found locally",
                pr_head_ref(*pr)
            ));
        };
        if !actual_sha
            .to_ascii_lowercase()
            .starts_with(&expected_sha.to_ascii_lowercase())
        {
            return Err(format!(
                "refused: head_sha mismatch for PR #{pr} (expected {expected_sha}, actual {actual_sha})"
            ));
        }
    }

    let locked_set = normalize_locked_branches(locked_branches);
    let remote_v = git_text(repo, &["remote", "-v"]).unwrap_or_default();
    let github_remote = pick_named_github_remote(&remote_v);
    let local_remote = if github_remote.is_none() {
        detect_local_remote(repo)
    } else {
        None
    };

    let delay = Duration::from_millis(rate_limit_delay_ms);
    let mut applied = Vec::new();
    let mut closed = Vec::new();
    let mut current_base_sha = plan.base_sha.clone();
    let mut first_mutation = true;

    let merge_actions: Vec<&PrPlanAction> = plan
        .actions
        .iter()
        .filter(|a| a.action == "merge")
        .collect();

    for action in merge_actions {
        if !first_mutation && !delay.is_zero() {
            std::thread::sleep(delay);
        }
        first_mutation = false;

        let allow_delete = delete_branch
            && !action.locked
            && !is_pr_locked_by_matches(&action.locked_matches, &locked_set);

        if let Some(ref gh_remote) = github_remote {
            // Never pass --admin; always pin --match-head-commit.
            let mut gh_args = vec![
                "pr".to_string(),
                "merge".to_string(),
                action.pr.to_string(),
                method.gh_flag().to_string(),
                "--match-head-commit".to_string(),
                action.head_sha.clone(),
            ];
            if allow_delete {
                gh_args.push("--delete-branch".to_string());
            }
            gh_args.extend(gh_repo_flags(&gh_remote.github));
            let refs: Vec<&str> = gh_args.iter().map(String::as_str).collect();
            run_command_in(
                "gh",
                &refs,
                Duration::from_secs(GH_COMMAND_TIMEOUT_SECS),
                Some(repo),
            )
            .map_err(|e| format!("gh pr merge #{} failed: {}", action.pr, e.message()))?;

            applied.push(json!({
                "pr": action.pr,
                "head_sha": action.head_sha,
                "method": method.as_str(),
                "delete_branch": allow_delete,
                "mode": "github",
                "status": "merged",
            }));
        } else {
            // Local / bare remote execution without --admin or force-push.
            let new_oid = apply_local_merge_commit(
                repo,
                &current_base_sha,
                &action.head_sha,
                action.pr,
                method,
            )?;

            if let Some(ref remote_name) = local_remote {
                let remote_target = format!("refs/heads/{}", strip_refs_heads(&plan.base_ref));
                let refspec = format!("{new_oid}:{remote_target}");
                // Never force-push: plain refspec fails if remote moved.
                git_text(repo, &["push", "--", remote_name, &refspec])
                    .map_err(|e| format!("git push to {remote_name} failed: {}", e.message()))?;
                let tracking = format!(
                    "refs/remotes/{remote_name}/{}",
                    strip_refs_heads(&plan.base_ref)
                );
                let _ = git_text(repo, &["update-ref", &tracking, &new_oid]);

                if allow_delete {
                    delete_non_locked_remote_pr_branches(
                        repo,
                        remote_name,
                        &action.head_sha,
                        strip_refs_heads(&plan.base_ref),
                        &locked_set,
                    );
                }
            } else if let Some(ref full_ref) = plan.base_full_ref {
                git_text(repo, &["update-ref", full_ref, &new_oid, &current_base_sha])
                    .map_err(|e| format!("git update-ref {full_ref} failed: {}", e.message()))?;
            }

            current_base_sha = new_oid.clone();
            applied.push(json!({
                "pr": action.pr,
                "head_sha": action.head_sha,
                "merge_commit": new_oid,
                "method": method.as_str(),
                "delete_branch": allow_delete,
                "mode": if local_remote.is_some() { "local_remote" } else { "local" },
                "status": "merged",
            }));
        }
    }

    for dup in &plan.close_duplicates {
        if !first_mutation && !delay.is_zero() {
            std::thread::sleep(delay);
        }
        first_mutation = false;

        let comment = format!(
            "Superseded by #{} (identical canonical patch-id {})",
            dup.canonical_pr, dup.patch_id
        );
        if let Some(ref gh_remote) = github_remote {
            let mut gh_args = vec![
                "pr".to_string(),
                "close".to_string(),
                dup.pr.to_string(),
                "--comment".to_string(),
                comment.clone(),
            ];
            gh_args.extend(gh_repo_flags(&gh_remote.github));
            let refs: Vec<&str> = gh_args.iter().map(String::as_str).collect();
            run_command_in(
                "gh",
                &refs,
                Duration::from_secs(GH_COMMAND_TIMEOUT_SECS),
                Some(repo),
            )
            .map_err(|e| format!("gh pr close #{} failed: {}", dup.pr, e.message()))?;
            closed.push(json!({
                "pr": dup.pr,
                "canonical_pr": dup.canonical_pr,
                "patch_id": dup.patch_id,
                "mode": "github",
                "status": "closed",
            }));
        } else {
            closed.push(json!({
                "pr": dup.pr,
                "canonical_pr": dup.canonical_pr,
                "patch_id": dup.patch_id,
                "mode": if local_remote.is_some() { "local_remote" } else { "local" },
                "status": "closed_local",
            }));
        }
    }

    Ok(json!({
        "ok": true,
        "subcommand": "apply",
        "repo": plan.repo_display,
        "plan_hash": plan.plan_hash,
        "approval_receipt": receipt,
        "approved_by": approved_by,
        "base_ref": plan.base_ref,
        "base_sha_before": plan.base_sha,
        "base_sha_after": current_base_sha,
        "method": plan.method,
        "applied": applied,
        "closed_duplicates": closed,
        "skipped": plan.skipped,
    }))
}

fn compute_plan(
    repo: &Path,
    base: Option<&str>,
    method: MergeMethod,
    delete_branch: bool,
    locked_branches: &[String],
) -> Result<ComputedPlan, String> {
    let (base_ref, base_full_ref, base_sha) = resolve_base(repo, base)?;
    let locked_set = normalize_locked_branches(locked_branches);
    let locked_vec: Vec<String> = locked_set.iter().cloned().collect();
    let refs = list_local_pr_refs(repo, None)?;
    let clusters = build_clusters(repo, &base_sha, &refs, &locked_set)?;

    let mut head_shas = BTreeMap::new();
    for r in &refs {
        head_shas.insert(r.pr, r.head_sha.clone());
    }

    let mut canonical_members: Vec<PrClusterMember> = Vec::new();
    let mut close_duplicates: Vec<PrDuplicateClosure> = Vec::new();

    for cluster in &clusters {
        if let Some(canon) = cluster
            .members
            .iter()
            .find(|m| m.pr == cluster.canonical_pr)
        {
            canonical_members.push(canon.clone());
        }
        if let Some(ref patch_id) = cluster.patch_id {
            for dup_pr in &cluster.duplicate_prs {
                if let Some(dup_member) = cluster.members.iter().find(|m| m.pr == *dup_pr) {
                    if !dup_member.locked {
                        close_duplicates.push(PrDuplicateClosure {
                            pr: *dup_pr,
                            head_sha: dup_member.head_sha.clone(),
                            canonical_pr: cluster.canonical_pr,
                            patch_id: patch_id.clone(),
                        });
                    }
                }
            }
        }
    }
    close_duplicates.sort_by_key(|d| d.pr);

    let (ordered_members, deps_map) = topological_order_prs(repo, &canonical_members)?;

    let quarantine = ObjectQuarantine::new(repo).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(MERGE_TREE_DEADLINE_SECS);

    let mut actions = Vec::new();
    let mut merge_order = Vec::new();
    let mut skipped = Vec::new();

    for member in ordered_members {
        let deps = deps_map.get(&member.pr).cloned().unwrap_or_default();
        if member.locked {
            let item = PrPlanAction {
                pr: member.pr,
                ref_name: member.ref_name,
                head_sha: member.head_sha,
                action: "skip_locked".to_string(),
                method: method.as_str().to_string(),
                delete_branch: false,
                locked: true,
                locked_matches: member.locked_matches,
                depends_on: deps,
                conflict_status: "skipped".to_string(),
                conflict_paths: Vec::new(),
                reason: Some("head branch matches locked_branches".to_string()),
            };
            skipped.push(item.clone());
            actions.push(item);
            continue;
        }
        if member.empty_diff {
            let item = PrPlanAction {
                pr: member.pr,
                ref_name: member.ref_name,
                head_sha: member.head_sha,
                action: "skip_empty".to_string(),
                method: method.as_str().to_string(),
                delete_branch: false,
                locked: false,
                locked_matches: Vec::new(),
                depends_on: deps,
                conflict_status: "clean".to_string(),
                conflict_paths: Vec::new(),
                reason: Some("no diff relative to base".to_string()),
            };
            skipped.push(item.clone());
            actions.push(item);
            continue;
        }

        match quarantine.merge_tree(repo, &base_sha, &member.head_sha, deadline) {
            Ok(MergeOutcome::Clean { .. }) => {
                merge_order.push(member.pr);
                actions.push(PrPlanAction {
                    pr: member.pr,
                    ref_name: member.ref_name,
                    head_sha: member.head_sha,
                    action: "merge".to_string(),
                    method: method.as_str().to_string(),
                    delete_branch,
                    locked: false,
                    locked_matches: Vec::new(),
                    depends_on: deps,
                    conflict_status: "clean".to_string(),
                    conflict_paths: Vec::new(),
                    reason: None,
                });
            }
            Ok(MergeOutcome::Conflicted { paths, .. }) => {
                let item = PrPlanAction {
                    pr: member.pr,
                    ref_name: member.ref_name,
                    head_sha: member.head_sha,
                    action: "skip_conflict".to_string(),
                    method: method.as_str().to_string(),
                    delete_branch: false,
                    locked: false,
                    locked_matches: Vec::new(),
                    depends_on: deps,
                    conflict_status: "conflict".to_string(),
                    conflict_paths: paths,
                    reason: Some("merge-tree reported conflicts against base".to_string()),
                };
                skipped.push(item.clone());
                actions.push(item);
            }
            Err(err) => {
                let item = PrPlanAction {
                    pr: member.pr,
                    ref_name: member.ref_name,
                    head_sha: member.head_sha,
                    action: "skip_unknown".to_string(),
                    method: method.as_str().to_string(),
                    delete_branch: false,
                    locked: false,
                    locked_matches: Vec::new(),
                    depends_on: deps,
                    conflict_status: "unknown".to_string(),
                    conflict_paths: Vec::new(),
                    reason: Some(err.to_string()),
                };
                skipped.push(item.clone());
                actions.push(item);
            }
        }
    }

    let hash_input = json!({
        "base_ref": base_ref,
        "base_sha": base_sha,
        "method": method.as_str(),
        "delete_branch": delete_branch,
        "locked_branches": locked_vec,
        "merge_order": merge_order,
        "actions": actions.iter().map(|a| json!({
            "pr": a.pr,
            "head_sha": a.head_sha,
            "action": a.action,
            "delete_branch": a.delete_branch,
        })).collect::<Vec<_>>(),
        "close_duplicates": close_duplicates,
    });
    let canonical_bytes = serde_json::to_vec(&hash_input)
        .map_err(|e| format!("failed to serialize plan hash input: {e}"))?;
    let plan_hash = sha256_hex(&canonical_bytes);

    Ok(ComputedPlan {
        repo_display: repo.display().to_string(),
        base_ref,
        base_full_ref,
        base_sha,
        method: method.as_str().to_string(),
        delete_branch,
        locked_branches: locked_vec,
        plan_hash,
        merge_order,
        actions,
        close_duplicates,
        skipped,
        head_shas,
    })
}

fn list_local_pr_refs(
    repo: &Path,
    filter: Option<&BTreeSet<u64>>,
) -> Result<Vec<PrRefRecord>, String> {
    let text = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)\t%(objectname)\t%(subject)",
            "refs/pull",
        ],
    )
    .map_err(CommandError::into_message)?;

    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(refname) = parts.next() else {
            continue;
        };
        let Some(oid) = parts.next() else {
            continue;
        };
        let subject = parts.next().unwrap_or_default();
        let Some(pr) = parse_pr_head_ref(refname.trim()) else {
            continue;
        };
        if let Some(allowed) = filter {
            if !allowed.contains(&pr) {
                continue;
            }
        }
        out.push(PrRefRecord {
            pr,
            ref_name: refname.trim().to_string(),
            head_sha: oid.trim().to_string(),
            subject: subject.trim().to_string(),
        });
    }
    out.sort_by_key(|r| r.pr);
    Ok(out)
}

fn resolve_base(
    repo: &Path,
    explicit: Option<&str>,
) -> Result<(String, Option<String>, String), String> {
    let base_ref = match explicit.map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => b.to_string(),
        None => compute_default_base(repo)
            .checked()
            .ok()
            .and_then(|d| d.base.map(|(name, _)| name))
            .unwrap_or_else(|| "HEAD".to_string()),
    };
    let rev_spec = format!("{base_ref}^{{commit}}");
    let base_sha = git_text(repo, &["rev-parse", "--verify", &rev_spec])
        .map_err(|e| format!("failed to resolve base ref {base_ref:?}: {}", e.message()))?
        .trim()
        .to_string();
    let base_full_ref = git_text(repo, &["rev-parse", "--symbolic-full-name", &base_ref])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with("refs/"));
    Ok((base_ref, base_full_ref, base_sha))
}

fn normalize_locked_branches(raw: &[String]) -> BTreeSet<String> {
    raw.iter()
        .map(|s| strip_branch_prefixes(s.trim()).to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn strip_branch_prefixes(name: &str) -> &str {
    if let Some(s) = name.strip_prefix("refs/heads/") {
        return s;
    }
    if let Some(rest) = name.strip_prefix("refs/remotes/") {
        if let Some((_, branch)) = rest.split_once('/') {
            return branch;
        }
    }
    name
}

fn strip_refs_heads(name: &str) -> &str {
    name.strip_prefix("refs/heads/").unwrap_or(name)
}

fn collect_branch_tips(repo: &Path) -> HashMap<String, Vec<String>> {
    let mut by_oid: HashMap<String, Vec<String>> = HashMap::new();
    let Ok(text) = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(objectname)\t%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    ) else {
        return by_oid;
    };
    for line in text.lines() {
        let Some((oid, refname)) = line.split_once('\t') else {
            continue;
        };
        let short = strip_branch_prefixes(refname.trim()).to_string();
        if !short.is_empty() && short != "HEAD" {
            let entry = by_oid.entry(oid.trim().to_string()).or_default();
            if !entry.contains(&short) {
                entry.push(short);
            }
        }
    }
    by_oid
}

fn build_clusters(
    repo: &Path,
    base_sha: &str,
    refs: &[PrRefRecord],
    locked_set: &BTreeSet<String>,
) -> Result<Vec<PrCluster>, String> {
    let branch_tips = collect_branch_tips(repo);
    let mut grouped: BTreeMap<String, Vec<PrClusterMember>> = BTreeMap::new();
    let mut empty_members: Vec<PrClusterMember> = Vec::new();

    for pr_ref in refs {
        let merge_base = git_text(repo, &["merge-base", base_sha, &pr_ref.head_sha])
            .map_err(|e| {
                format!(
                    "git merge-base failed for PR #{}: {}",
                    pr_ref.pr,
                    e.message()
                )
            })?
            .trim()
            .to_string();

        let patch_id = compute_stable_patch_id(repo, &merge_base, &pr_ref.head_sha)
            .map_err(CommandError::into_message)?;

        let mut locked_matches = Vec::new();
        let synthetic = format!("pr/{}", pr_ref.pr);
        if locked_set.contains(&synthetic) {
            locked_matches.push(synthetic);
        }
        if pr_ref.head_sha != base_sha {
            if let Some(names) = branch_tips.get(&pr_ref.head_sha) {
                for name in names {
                    if locked_set.contains(name) && !locked_matches.contains(name) {
                        locked_matches.push(name.clone());
                    }
                }
            }
        }
        locked_matches.sort();

        let member = PrClusterMember {
            pr: pr_ref.pr,
            ref_name: pr_ref.ref_name.clone(),
            head_sha: pr_ref.head_sha.clone(),
            merge_base,
            empty_diff: patch_id.is_none(),
            locked: !locked_matches.is_empty(),
            locked_matches,
        };

        if let Some(pid) = patch_id {
            grouped.entry(pid).or_default().push(member);
        } else {
            empty_members.push(member);
        }
    }

    let mut clusters = Vec::new();
    for (patch_id, mut members) in grouped {
        members.sort_by_key(|m| m.pr);
        let canonical_pr = members[0].pr;
        let duplicate_prs = members.iter().skip(1).map(|m| m.pr).collect();
        clusters.push(PrCluster {
            cluster_id: patch_id.clone(),
            patch_id: Some(patch_id),
            canonical_pr,
            duplicate_prs,
            members,
        });
    }
    for member in empty_members {
        let pr = member.pr;
        clusters.push(PrCluster {
            cluster_id: format!("empty:{pr}"),
            patch_id: None,
            canonical_pr: pr,
            duplicate_prs: Vec::new(),
            members: vec![member],
        });
    }
    clusters.sort_by_key(|c| c.canonical_pr);
    Ok(clusters)
}

type TopologicalOrder = (Vec<PrClusterMember>, HashMap<u64, Vec<u64>>);

fn topological_order_prs(
    repo: &Path,
    members: &[PrClusterMember],
) -> Result<TopologicalOrder, String> {
    let by_pr: BTreeMap<u64, PrClusterMember> = members.iter().map(|m| (m.pr, m.clone())).collect();
    let mut deps: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut dependents: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut in_degree: BTreeMap<u64, usize> = BTreeMap::new();

    for &pr in by_pr.keys() {
        in_degree.insert(pr, 0);
    }

    for (&pr_a, a) in &by_pr {
        for (&pr_b, b) in &by_pr {
            if pr_a == pr_b || a.head_sha == b.head_sha {
                continue;
            }
            // If A's head is an ancestor of B's head, B is stacked on A -> A before B.
            if git_text(
                repo,
                &["merge-base", "--is-ancestor", &a.head_sha, &b.head_sha],
            )
            .is_ok()
            {
                deps.entry(pr_b).or_default().push(pr_a);
                dependents.entry(pr_a).or_default().push(pr_b);
                *in_degree.entry(pr_b).or_insert(0) += 1;
            }
        }
    }

    for list in deps.values_mut() {
        list.sort_unstable();
    }

    let mut ready: BTreeSet<u64> = in_degree
        .iter()
        .filter_map(|(&pr, &deg)| if deg == 0 { Some(pr) } else { None })
        .collect();
    let mut ordered = Vec::with_capacity(by_pr.len());

    while let Some(&pr) = ready.iter().next() {
        ready.remove(&pr);
        if let Some(m) = by_pr.get(&pr) {
            ordered.push(m.clone());
        }
        if let Some(children) = dependents.get(&pr) {
            for &child in children {
                if let Some(deg) = in_degree.get_mut(&child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(child);
                    }
                }
            }
        }
    }

    // Fallback for any unexpected cycle: append remaining deterministically by PR number.
    if ordered.len() < by_pr.len() {
        let seen: BTreeSet<u64> = ordered.iter().map(|m| m.pr).collect();
        for (&pr, m) in &by_pr {
            if !seen.contains(&pr) {
                ordered.push(m.clone());
            }
        }
    }

    Ok((ordered, deps))
}

fn apply_local_merge_commit(
    repo: &Path,
    base_sha: &str,
    head_sha: &str,
    pr: u64,
    method: MergeMethod,
) -> Result<String, String> {
    let merged = git_text(
        repo,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            base_sha,
            head_sha,
        ],
    )
    .map_err(|e| format!("merge-tree failed for PR #{pr}: {}", e.message()))?;
    let tree_oid = merged
        .lines()
        .next()
        .map(str::trim)
        .filter(|s| s.len() >= 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("merge-tree returned unexpected tree OID for PR #{pr}"))?;

    let message = format!("Merge PR #{pr} ({})\n", method.as_str());
    let commit_args: Vec<&str> = match method {
        MergeMethod::Merge => vec!["commit-tree", tree_oid, "-p", base_sha, "-p", head_sha],
        MergeMethod::Squash | MergeMethod::Rebase => vec!["commit-tree", tree_oid, "-p", base_sha],
    };
    let out = git_with_stdin(repo, &commit_args, message.as_bytes())
        .map_err(|e| format!("git commit-tree failed for PR #{pr}: {}", e.message()))?;
    let new_oid = String::from_utf8_lossy(&out).trim().to_string();
    if new_oid.len() < 40 || !new_oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "git commit-tree returned invalid OID {new_oid:?} for PR #{pr}"
        ));
    }
    Ok(new_oid)
}

fn detect_local_remote(repo: &Path) -> Option<String> {
    let text = git_text(repo, &["remote"]).ok()?;
    let remotes: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if remotes.contains(&"origin") {
        return Some("origin".to_string());
    }
    remotes.first().map(|s| (*s).to_string())
}

fn is_pr_locked_by_matches(matches: &[String], locked_set: &BTreeSet<String>) -> bool {
    matches.iter().any(|m| locked_set.contains(m))
}

fn delete_non_locked_remote_pr_branches(
    repo: &Path,
    remote_name: &str,
    head_sha: &str,
    base_branch: &str,
    locked_set: &BTreeSet<String>,
) {
    let Ok(text) = git_text(repo, &["ls-remote", "--heads", "--", remote_name]) else {
        return;
    };
    for line in text.lines() {
        let Some((oid, refname)) = line.split_once('\t') else {
            continue;
        };
        if oid.trim() != head_sha {
            continue;
        }
        let branch = strip_refs_heads(refname.trim());
        if branch == base_branch || locked_set.contains(branch) {
            continue;
        }
        let del_spec = format!(":refs/heads/{branch}");
        let _ = git_text(repo, &["push", "--", remote_name, &del_spec]);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git should run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn setup_bare_and_clone() -> (tempfile::TempDir, tempfile::TempDir) {
        let bare = tempfile::tempdir().expect("bare tempdir");
        run_git(bare.path(), &["init", "-q", "--bare", "-b", "main"]);

        let work = tempfile::tempdir().expect("work tempdir");
        run_git(work.path(), &["init", "-q", "-b", "main"]);
        run_git(work.path(), &["config", "user.name", "PR Tester"]);
        run_git(work.path(), &["config", "user.email", "pr@example.test"]);
        run_git(
            work.path(),
            &["remote", "add", "origin", bare.path().to_str().unwrap()],
        );
        std::fs::write(work.path().join("README.md"), "hello\n").unwrap();
        run_git(work.path(), &["add", "README.md"]);
        run_git(work.path(), &["commit", "-q", "-m", "initial"]);
        run_git(work.path(), &["push", "-q", "-u", "origin", "main"]);

        (bare, work)
    }

    #[test]
    fn pr_sync_cluster_dry_run_and_apply_end_to_end() {
        let (bare, work) = setup_bare_and_clone();
        let base_oid = run_git(work.path(), &["rev-parse", "HEAD"]);

        // PR #1: adds a.txt
        run_git(work.path(), &["checkout", "-q", "-b", "feat/a", &base_oid]);
        std::fs::write(work.path().join("a.txt"), "alpha\n").unwrap();
        run_git(work.path(), &["add", "a.txt"]);
        run_git(work.path(), &["commit", "-q", "-m", "add alpha"]);
        let pr1_sha = run_git(work.path(), &["rev-parse", "HEAD"]);
        run_git(
            work.path(),
            &[
                "push",
                "-q",
                "origin",
                &format!("{pr1_sha}:refs/pull/1/head"),
            ],
        );

        // PR #2: identical patch to PR #1 (duplicate cluster)
        run_git(
            work.path(),
            &["checkout", "-q", "-b", "feat/a-dup", &base_oid],
        );
        std::fs::write(work.path().join("a.txt"), "alpha\n").unwrap();
        run_git(work.path(), &["add", "a.txt"]);
        run_git(work.path(), &["commit", "-q", "-m", "duplicate alpha"]);
        let pr2_sha = run_git(work.path(), &["rev-parse", "HEAD"]);
        run_git(
            work.path(),
            &[
                "push",
                "-q",
                "origin",
                &format!("{pr2_sha}:refs/pull/2/head"),
            ],
        );

        // PR #3: stacked on PR #1, adds b.txt
        run_git(work.path(), &["checkout", "-q", "-b", "feat/b", &pr1_sha]);
        std::fs::write(work.path().join("b.txt"), "beta\n").unwrap();
        run_git(work.path(), &["add", "b.txt"]);
        run_git(work.path(), &["commit", "-q", "-m", "add beta"]);
        let pr3_sha = run_git(work.path(), &["rev-parse", "HEAD"]);
        run_git(
            work.path(),
            &[
                "push",
                "-q",
                "origin",
                &format!("{pr3_sha}:refs/pull/3/head"),
            ],
        );

        // PR #4: locked branch
        run_git(
            work.path(),
            &["checkout", "-q", "-b", "release/v1", &base_oid],
        );
        std::fs::write(work.path().join("rel.txt"), "v1\n").unwrap();
        run_git(work.path(), &["add", "rel.txt"]);
        run_git(work.path(), &["commit", "-q", "-m", "release v1"]);
        let pr4_sha = run_git(work.path(), &["rev-parse", "HEAD"]);
        run_git(
            work.path(),
            &[
                "push",
                "-q",
                "origin",
                &format!("{pr4_sha}:refs/pull/4/head"),
            ],
        );
        run_git(work.path(), &["push", "-q", "origin", "release/v1"]);

        run_git(work.path(), &["checkout", "-q", "main"]);
        let repo_str = work.path().to_str().unwrap().to_string();

        // 1. sync
        let synced = execute_pr(PrArgs {
            repo: repo_str.clone(),
            action: PrAction::Sync {
                remote: "origin".to_string(),
                pr_numbers: Vec::new(),
                offline: false,
            },
        })
        .expect("pr sync");
        assert_eq!(synced["ok"], json!(true));
        assert_eq!(synced["fetched_count"], json!(4));

        // 2. cluster
        let clustered = execute_pr(PrArgs {
            repo: repo_str.clone(),
            action: PrAction::Cluster {
                base: Some("main".to_string()),
                locked_branches: vec!["release/v1".to_string()],
            },
        })
        .expect("pr cluster");
        assert_eq!(clustered["ok"], json!(true));
        assert_eq!(clustered["total_prs"], json!(4));
        assert_eq!(clustered["cluster_count"], json!(3));
        assert_eq!(clustered["duplicate_count"], json!(1));

        // 3. dry-run (deterministic hash + topological order 1 before 3 + locked exclusion for 4)
        let dry1 = execute_pr(PrArgs {
            repo: repo_str.clone(),
            action: PrAction::DryRun {
                base: Some("main".to_string()),
                method: MergeMethod::Squash,
                delete_branch: true,
                locked_branches: vec!["release/v1".to_string()],
            },
        })
        .expect("pr dry-run 1");
        let dry2 = execute_pr(PrArgs {
            repo: repo_str.clone(),
            action: PrAction::DryRun {
                base: Some("main".to_string()),
                method: MergeMethod::Squash,
                delete_branch: true,
                locked_branches: vec!["release/v1".to_string()],
            },
        })
        .expect("pr dry-run 2");
        assert_eq!(dry1["plan_hash"], dry2["plan_hash"]);
        let plan_hash = dry1["plan_hash"].as_str().unwrap().to_string();
        assert_eq!(plan_hash.len(), 64);
        assert_eq!(dry1["merge_order"], json!([1, 3]));
        assert_eq!(dry1["close_duplicates"][0]["pr"], json!(2));
        assert_eq!(dry1["skipped"][0]["pr"], json!(4));
        assert_eq!(dry1["skipped"][0]["action"], json!("skip_locked"));

        // 4. apply fails closed on hash mismatch or head SHA mismatch without mutating bare remote
        let bad_hash = execute_pr(PrArgs {
            repo: repo_str.clone(),
            action: PrAction::Apply {
                plan_hash: "0".repeat(64),
                approval_receipt: "rcpt-1".to_string(),
                approved_by: Some("owner".to_string()),
                base: Some("main".to_string()),
                method: MergeMethod::Squash,
                delete_branch: true,
                locked_branches: vec!["release/v1".to_string()],
                expected_head_shas: Vec::new(),
                rate_limit_delay_ms: 0,
            },
        });
        assert!(bad_hash.is_err());
        assert_eq!(run_git(bare.path(), &["rev-parse", "main"]), base_oid);

        let bad_sha = execute_pr(PrArgs {
            repo: repo_str.clone(),
            action: PrAction::Apply {
                plan_hash: plan_hash.clone(),
                approval_receipt: "rcpt-1".to_string(),
                approved_by: Some("owner".to_string()),
                base: Some("main".to_string()),
                method: MergeMethod::Squash,
                delete_branch: true,
                locked_branches: vec!["release/v1".to_string()],
                expected_head_shas: vec![(1, "deadbeef".to_string())],
                rate_limit_delay_ms: 0,
            },
        });
        assert!(bad_sha.is_err());
        assert_eq!(run_git(bare.path(), &["rev-parse", "main"]), base_oid);

        // 5. apply with matching plan_hash, receipt, and expected_head_shas merges PR #1 and #3
        let applied = execute_pr(PrArgs {
            repo: repo_str,
            action: PrAction::Apply {
                plan_hash,
                approval_receipt: "rcpt-42".to_string(),
                approved_by: Some("owner".to_string()),
                base: Some("main".to_string()),
                method: MergeMethod::Squash,
                delete_branch: true,
                locked_branches: vec!["release/v1".to_string()],
                expected_head_shas: vec![(1, pr1_sha), (3, pr3_sha)],
                rate_limit_delay_ms: 0,
            },
        })
        .expect("pr apply");
        assert_eq!(applied["ok"], json!(true));
        assert_eq!(applied["applied"].as_array().unwrap().len(), 2);
        assert_eq!(applied["closed_duplicates"].as_array().unwrap().len(), 1);
        assert_eq!(run_git(bare.path(), &["show", "main:a.txt"]), "alpha");
        assert_eq!(run_git(bare.path(), &["show", "main:b.txt"]), "beta");
        // Locked branch release/v1 must still exist on bare remote!
        assert_eq!(run_git(bare.path(), &["rev-parse", "release/v1"]), pr4_sha);
    }
}
