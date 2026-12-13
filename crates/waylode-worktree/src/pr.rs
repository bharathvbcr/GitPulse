//! Local PR sync, deterministic `git patch-id --stable` clustering, hash-pinned
//! dry-run planning, and approval-gated apply (`waylode-worktree pr`).
//!
//! Satisfies the CLI contract invoked by Manvi's `manvi/devcouncil/pr_tools.go`:
//! - `waylode-worktree pr sync [--remote <name>] [--pr <n1,n2,...>] [--offline] --repo <path> [--json]`
//! - `waylode-worktree pr cluster [--base <ref>] [--locked-branch <b1,b2,...>] --repo <path> [--json]`
//! - `waylode-worktree pr dry-run [--base <ref>] [--method <squash|merge|rebase>] [--delete-branch] [--locked-branch <b1,b2,...>] --repo <path> [--json]`
//! - `waylode-worktree pr apply --plan-hash <hash> --approval-receipt <receipt> [--approved-by <id>] [--base <ref>] [--method <squash|merge|rebase>] [--delete-branch] [--locked-branch <b1,b2,...>] [--expect-head-sha <n=sha> ...] [--rate-limit-delay-ms <ms>] --repo <path> [--json]`

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrAction {
    Sync {
        repo: String,
        remote: String,
        pr_numbers: Vec<u64>,
        offline: bool,
    },
    Cluster {
        repo: String,
        base_ref: Option<String>,
        locked_branches: Vec<String>,
    },
    DryRun {
        repo: String,
        base_ref: Option<String>,
        merge_method: String,
        delete_branch: bool,
        locked_branches: Vec<String>,
    },
    Apply {
        repo: String,
        plan_hash: String,
        approval_receipt: String,
        approved_by: Option<String>,
        base_ref: Option<String>,
        merge_method: String,
        delete_branch: bool,
        locked_branches: Vec<String>,
        expected_head_shas: Vec<(u64, String)>,
        rate_limit_delay_ms: u64,
    },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LocalPrRef {
    pub number: u64,
    pub ref_name: String,
    pub head_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PrCluster {
    pub patch_id: String,
    pub keeper: u64,
    pub duplicates: Vec<u64>,
    pub members: Vec<LocalPrRef>,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FileOverlap {
    pub path: String,
    pub pr_numbers: Vec<u64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PlannedAction {
    pub kind: String, // "close_duplicate" | "merge"
    pub pr_number: u64,
    pub head_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_method: Option<String>,
    pub delete_branch: bool,
    pub locked: bool,
    pub conflict_free: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PlanConflict {
    pub pr_number: u64,
    pub head_sha: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DryRunPlan {
    pub base_ref: String,
    pub merge_method: String,
    pub delete_branch: bool,
    pub locked_branches: Vec<String>,
    pub actions: Vec<PlannedAction>,
    pub conflicts: Vec<PlanConflict>,
    pub plan_hash: String,
}

pub fn execute_pr(action: PrAction) -> Result<Value, String> {
    match action {
        PrAction::Sync {
            repo,
            remote,
            pr_numbers,
            offline,
        } => run_sync(&repo, &remote, &pr_numbers, offline),
        PrAction::Cluster {
            repo,
            base_ref,
            locked_branches,
        } => run_cluster(&repo, base_ref.as_deref(), &locked_branches),
        PrAction::DryRun {
            repo,
            base_ref,
            merge_method,
            delete_branch,
            locked_branches,
        } => run_dry_run(
            &repo,
            base_ref.as_deref(),
            &merge_method,
            delete_branch,
            &locked_branches,
        ),
        PrAction::Apply {
            repo,
            plan_hash,
            approval_receipt,
            approved_by,
            base_ref,
            merge_method,
            delete_branch,
            locked_branches,
            expected_head_shas,
            rate_limit_delay_ms,
        } => run_apply(
            &repo,
            &plan_hash,
            &approval_receipt,
            approved_by.as_deref(),
            base_ref.as_deref(),
            &merge_method,
            delete_branch,
            &locked_branches,
            &expected_head_shas,
            rate_limit_delay_ms,
        ),
    }
}

fn git_cmd(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| {
            format!(
                "failed to spawn git {}: {e}",
                args.first().copied().unwrap_or("")
            )
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git {} failed with status {}", args.join(" "), out.status)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn ensure_git_repo(repo: &str) -> Result<&Path, String> {
    let p = Path::new(repo);
    git_cmd(p, &["rev-parse", "--git-dir"])?;
    Ok(p)
}

fn resolve_base_ref(repo: &Path, requested: Option<&str>) -> Result<String, String> {
    if let Some(r) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        git_cmd(repo, &["rev-parse", "--verify", r])?;
        return Ok(r.to_string());
    }
    for candidate in ["main", "master", "HEAD"] {
        if git_cmd(repo, &["rev-parse", "--verify", candidate]).is_ok() {
            return Ok(candidate.to_string());
        }
    }
    Err("could not resolve a base ref (specify --base <ref>)".to_string())
}

fn list_local_pr_refs(repo: &Path, filter: &[u64]) -> Result<Vec<LocalPrRef>, String> {
    let raw = git_cmd(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)\t%(objectname)",
            "refs/pull",
        ],
    )?;

    // Also map commit SHAs to local branch names if any branch points at the same SHA.
    let branch_raw = git_cmd(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:short)\t%(objectname)",
            "refs/heads",
        ],
    )
    .unwrap_or_default();
    let mut sha_to_branch: BTreeMap<String, String> = BTreeMap::new();
    for line in branch_raw.lines() {
        if let Some((branch, sha)) = line.split_once('\t') {
            sha_to_branch
                .entry(sha.trim().to_string())
                .or_insert_with(|| branch.trim().to_string());
        }
    }

    let filter_set: BTreeSet<u64> = filter.iter().copied().collect();
    let mut prs = Vec::new();
    for line in raw.lines() {
        let Some((ref_name, sha)) = line.split_once('\t') else {
            continue;
        };
        let ref_name = ref_name.trim();
        let Some(rest) = ref_name.strip_prefix("refs/pull/") else {
            continue;
        };
        let Some(num_str) = rest.strip_suffix("/head") else {
            continue;
        };
        let Ok(number) = num_str.parse::<u64>() else {
            continue;
        };
        if !filter_set.is_empty() && !filter_set.contains(&number) {
            continue;
        }
        let head_sha = sha.trim().to_ascii_lowercase();
        let branch = sha_to_branch.get(&head_sha).cloned();
        prs.push(LocalPrRef {
            number,
            ref_name: ref_name.to_string(),
            head_sha,
            branch,
        });
    }
    prs.sort_by_key(|p| p.number);
    Ok(prs)
}

fn run_sync(repo: &str, remote: &str, pr_numbers: &[u64], offline: bool) -> Result<Value, String> {
    let repo_path = ensure_git_repo(repo)?;
    let mut fetched = 0usize;
    if !offline {
        let mut refspecs: Vec<String> = Vec::new();
        if pr_numbers.is_empty() {
            let ls = git_cmd(repo_path, &["ls-remote", remote, "refs/pull/*/head"])?;
            for line in ls.lines() {
                if let Some((_sha, r)) = line.split_once('\t') {
                    let r = r.trim();
                    if r.starts_with("refs/pull/") && r.ends_with("/head") {
                        refspecs.push(format!("+{r}:{r}"));
                    }
                }
            }
        } else {
            for n in pr_numbers {
                refspecs.push(format!("+refs/pull/{n}/head:refs/pull/{n}/head"));
            }
        }
        if !refspecs.is_empty() {
            let mut args: Vec<&str> = vec!["fetch", "--no-tags", remote];
            for spec in &refspecs {
                args.push(spec.as_str());
            }
            git_cmd(repo_path, &args)?;
            fetched = refspecs.len();
        }
    }

    let prs = list_local_pr_refs(repo_path, pr_numbers)?;
    Ok(json!({
        "ok": true,
        "command": "pr sync",
        "remote": remote,
        "offline": offline,
        "fetched": fetched,
        "count": prs.len(),
        "prs": prs,
    }))
}

fn compute_patch_id(repo: &Path, base_ref: &str, head_sha: &str) -> Result<String, String> {
    let diff_out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["diff", &format!("{base_ref}...{head_sha}")])
        .output()
        .map_err(|e| format!("failed to run git diff: {e}"))?;
    if !diff_out.status.success() {
        return Err(format!(
            "git diff {base_ref}...{head_sha} failed: {}",
            String::from_utf8_lossy(&diff_out.stderr).trim()
        ));
    }
    if diff_out.stdout.is_empty() {
        return Ok(String::new());
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["patch-id", "--stable"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn git patch-id: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&diff_out.stdout)
            .map_err(|e| format!("failed to pipe diff to git patch-id: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git patch-id failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git patch-id --stable failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let patch_id = stdout
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    Ok(patch_id)
}

fn changed_files(repo: &Path, base_ref: &str, head_sha: &str) -> Result<Vec<String>, String> {
    let raw = git_cmd(
        repo,
        &["diff", "--name-only", &format!("{base_ref}...{head_sha}")],
    )?;
    let mut files: Vec<String> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

fn is_locked(pr: &LocalPrRef, locked_set: &BTreeSet<String>) -> bool {
    pr.branch.as_deref().is_some_and(|b| locked_set.contains(b))
}

fn compute_clusters(
    repo: &Path,
    base_ref: &str,
    locked_branches: &[String],
) -> Result<
    (
        Vec<LocalPrRef>,
        Vec<PrCluster>,
        Vec<LocalPrRef>,
        Vec<FileOverlap>,
    ),
    String,
> {
    let prs = list_local_pr_refs(repo, &[])?;
    let locked_set: BTreeSet<String> = locked_branches
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let mut by_patch_id: BTreeMap<String, Vec<(LocalPrRef, Vec<String>)>> = BTreeMap::new();
    let mut file_to_prs: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    let mut empty_diff_singletons: Vec<LocalPrRef> = Vec::new();

    for pr in &prs {
        let patch_id = compute_patch_id(repo, base_ref, &pr.head_sha)?;
        let files = changed_files(repo, base_ref, &pr.head_sha)?;
        for f in &files {
            file_to_prs.entry(f.clone()).or_default().insert(pr.number);
        }
        if patch_id.is_empty() {
            empty_diff_singletons.push(pr.clone());
        } else {
            by_patch_id
                .entry(patch_id)
                .or_default()
                .push((pr.clone(), files));
        }
    }

    let mut clusters = Vec::new();
    let mut singletons = empty_diff_singletons;

    for (patch_id, mut entries) in by_patch_id {
        entries.sort_by_key(|(pr, _)| pr.number);
        if entries.len() == 1 {
            singletons.push(entries.remove(0).0);
            continue;
        }
        // Prefer a locked-branch PR as keeper, otherwise the lowest PR number.
        let keeper_idx = entries
            .iter()
            .position(|(pr, _)| is_locked(pr, &locked_set))
            .unwrap_or(0);
        let keeper = entries[keeper_idx].0.number;
        let duplicates: Vec<u64> = entries
            .iter()
            .enumerate()
            .filter(|(idx, _)| *idx != keeper_idx)
            .map(|(_, (pr, _))| pr.number)
            .collect();
        let mut union_files = BTreeSet::new();
        let mut members = Vec::with_capacity(entries.len());
        for (pr, files) in entries {
            for f in files {
                union_files.insert(f);
            }
            members.push(pr);
        }
        clusters.push(PrCluster {
            patch_id,
            keeper,
            duplicates,
            members,
            files: union_files.into_iter().collect(),
        });
    }

    singletons.sort_by_key(|p| p.number);
    let overlaps: Vec<FileOverlap> = file_to_prs
        .into_iter()
        .filter(|(_, nums)| nums.len() > 1)
        .map(|(path, nums)| FileOverlap {
            path,
            pr_numbers: nums.into_iter().collect(),
        })
        .collect();

    Ok((prs, clusters, singletons, overlaps))
}

fn run_cluster(
    repo: &str,
    base_ref: Option<&str>,
    locked_branches: &[String],
) -> Result<Value, String> {
    let repo_path = ensure_git_repo(repo)?;
    let base = resolve_base_ref(repo_path, base_ref)?;
    let (prs, clusters, singletons, overlaps) =
        compute_clusters(repo_path, &base, locked_branches)?;
    Ok(json!({
        "ok": true,
        "command": "pr cluster",
        "base_ref": base,
        "total_prs": prs.len(),
        "clusters": clusters,
        "singletons": singletons,
        "overlaps": overlaps,
    }))
}

fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .status()
        .is_ok_and(|s| s.success())
}

fn merge_tree_conflict_free(repo: &Path, base_ref: &str, head_sha: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-tree", "--write-tree", base_ref, head_sha])
        .output()
        .is_ok_and(|out| out.status.success())
}

fn build_dry_run_plan(
    repo: &Path,
    base_ref: &str,
    merge_method: &str,
    delete_branch: bool,
    locked_branches: &[String],
) -> Result<DryRunPlan, String> {
    if !matches!(merge_method, "squash" | "merge" | "rebase") {
        return Err(format!(
            "invalid merge method {merge_method:?} (expected squash, merge, or rebase)"
        ));
    }
    let locked_set: BTreeSet<String> = locked_branches
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let (_prs, clusters, singletons, _overlaps) =
        compute_clusters(repo, base_ref, locked_branches)?;

    let mut actions: Vec<PlannedAction> = Vec::new();
    let mut merge_candidates: Vec<LocalPrRef> = singletons;

    for cluster in &clusters {
        for member in &cluster.members {
            if member.number == cluster.keeper {
                merge_candidates.push(member.clone());
            } else {
                let locked = is_locked(member, &locked_set);
                if !locked {
                    actions.push(PlannedAction {
                        kind: "close_duplicate".to_string(),
                        pr_number: member.number,
                        head_sha: member.head_sha.clone(),
                        duplicate_of: Some(cluster.keeper),
                        merge_method: None,
                        delete_branch: false,
                        locked: false,
                        conflict_free: true,
                    });
                }
            }
        }
    }

    // Topological stack ordering: if PR A's head is an ancestor of PR B's head,
    // PR A must merge before PR B; break ties deterministically by PR number.
    merge_candidates.sort_by_key(|p| p.number);
    let mut ordered: Vec<LocalPrRef> = Vec::with_capacity(merge_candidates.len());
    let mut remaining = merge_candidates;
    while !remaining.is_empty() {
        let pick_idx = remaining
            .iter()
            .position(|cand| {
                !remaining.iter().any(|other| {
                    other.number != cand.number
                        && other.head_sha != cand.head_sha
                        && is_ancestor(repo, &other.head_sha, &cand.head_sha)
                })
            })
            .unwrap_or(0);
        ordered.push(remaining.remove(pick_idx));
    }

    let mut conflicts: Vec<PlanConflict> = Vec::new();
    for pr in ordered {
        let locked = is_locked(&pr, &locked_set);
        let clean = merge_tree_conflict_free(repo, base_ref, &pr.head_sha);
        if !clean {
            conflicts.push(PlanConflict {
                pr_number: pr.number,
                head_sha: pr.head_sha.clone(),
                reason: format!("git merge-tree reported conflicts against {base_ref}"),
            });
        }
        actions.push(PlannedAction {
            kind: "merge".to_string(),
            pr_number: pr.number,
            head_sha: pr.head_sha,
            duplicate_of: None,
            merge_method: Some(merge_method.to_string()),
            delete_branch: delete_branch && !locked,
            locked,
            conflict_free: clean,
        });
    }

    let locked_sorted: Vec<String> = locked_set.into_iter().collect();
    let hash_input = json!({
        "base_ref": base_ref,
        "merge_method": merge_method,
        "delete_branch": delete_branch,
        "locked_branches": &locked_sorted,
        "actions": &actions,
    });
    let canonical = serde_json::to_vec(&hash_input)
        .map_err(|e| format!("failed to serialize canonical plan: {e}"))?;
    let digest = Sha256::digest(&canonical);
    let mut plan_hash = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut plan_hash, "{b:02x}");
    }

    Ok(DryRunPlan {
        base_ref: base_ref.to_string(),
        merge_method: merge_method.to_string(),
        delete_branch,
        locked_branches: locked_sorted,
        actions,
        conflicts,
        plan_hash,
    })
}

fn run_dry_run(
    repo: &str,
    base_ref: Option<&str>,
    merge_method: &str,
    delete_branch: bool,
    locked_branches: &[String],
) -> Result<Value, String> {
    let repo_path = ensure_git_repo(repo)?;
    let base = resolve_base_ref(repo_path, base_ref)?;
    let plan = build_dry_run_plan(
        repo_path,
        &base,
        merge_method,
        delete_branch,
        locked_branches,
    )?;
    Ok(json!({
        "ok": true,
        "command": "pr dry-run",
        "base_ref": plan.base_ref,
        "merge_method": plan.merge_method,
        "delete_branch": plan.delete_branch,
        "locked_branches": plan.locked_branches,
        "plan_hash": plan.plan_hash,
        "actions": plan.actions,
        "conflicts": plan.conflicts,
    }))
}

#[allow(clippy::too_many_arguments)]
fn run_apply(
    repo: &str,
    plan_hash: &str,
    approval_receipt: &str,
    approved_by: Option<&str>,
    base_ref: Option<&str>,
    merge_method: &str,
    delete_branch: bool,
    locked_branches: &[String],
    expected_head_shas: &[(u64, String)],
    rate_limit_delay_ms: u64,
) -> Result<Value, String> {
    if plan_hash.trim().is_empty() {
        return Ok(json!({
            "ok": false,
            "refusal": {
                "code": "missing_plan_hash",
                "message": "Refused: --plan-hash is required."
            }
        }));
    }
    if approval_receipt.trim().is_empty() {
        return Ok(json!({
            "ok": false,
            "refusal": {
                "code": "missing_approval_receipt",
                "message": "Refused: explicit --approval-receipt is required before remote PR mutations."
            }
        }));
    }

    let repo_path = ensure_git_repo(repo)?;
    let base = resolve_base_ref(repo_path, base_ref)?;

    // Verify any pinned expected head SHAs against current local PR refs.
    if !expected_head_shas.is_empty() {
        let local_prs = list_local_pr_refs(repo_path, &[])?;
        let by_num: BTreeMap<u64, &str> = local_prs
            .iter()
            .map(|p| (p.number, p.head_sha.as_str()))
            .collect();
        for (num, expected_sha) in expected_head_shas {
            let actual = by_num.get(num).copied().unwrap_or("");
            if !actual.eq_ignore_ascii_case(expected_sha.trim()) {
                return Ok(json!({
                    "ok": false,
                    "refusal": {
                        "code": "head_sha_mismatch",
                        "message": format!("Refused: PR #{num} head SHA mismatch (expected {}, got {actual}).", expected_sha.trim()),
                        "pr_number": num,
                    }
                }));
            }
        }
    }

    let plan = build_dry_run_plan(
        repo_path,
        &base,
        merge_method,
        delete_branch,
        locked_branches,
    )?;
    if !plan.plan_hash.eq_ignore_ascii_case(plan_hash.trim()) {
        return Ok(json!({
            "ok": false,
            "refusal": {
                "code": "plan_hash_mismatch",
                "message": "Refused: repository PR state drifted from --plan-hash; re-run `pr dry-run` and re-approve.",
                "expected_plan_hash": plan_hash.trim(),
                "actual_plan_hash": plan.plan_hash,
            }
        }));
    }

    let mut executed = Vec::new();
    for (idx, act) in plan.actions.iter().enumerate() {
        if idx > 0 && rate_limit_delay_ms > 0 {
            thread::sleep(Duration::from_millis(rate_limit_delay_ms));
        }
        let argv: Vec<String> = match act.kind.as_str() {
            "close_duplicate" => {
                let mut v = vec!["pr".into(), "close".into(), act.pr_number.to_string()];
                if let Some(keeper) = act.duplicate_of {
                    v.push("--comment".into());
                    v.push(format!("Closing as duplicate of #{keeper} (verified via waylode-worktree pr apply)."));
                }
                v
            }
            "merge" => {
                if !act.conflict_free {
                    return Ok(json!({
                        "ok": false,
                        "refusal": {
                            "code": "merge_conflict",
                            "message": format!("Refused: PR #{} has merge conflicts against {base}.", act.pr_number),
                            "pr_number": act.pr_number,
                        }
                    }));
                }
                let method_flag = match act.merge_method.as_deref().unwrap_or("squash") {
                    "merge" => "--merge",
                    "rebase" => "--rebase",
                    _ => "--squash",
                };
                // Never uses --admin or force-push.
                let mut v = vec![
                    "pr".into(),
                    "merge".into(),
                    act.pr_number.to_string(),
                    method_flag.into(),
                    "--match-head-commit".into(),
                    act.head_sha.clone(),
                ];
                if act.delete_branch && !act.locked {
                    v.push("--delete-branch".into());
                }
                v
            }
            other => return Err(format!("unknown planned action kind {other:?}")),
        };

        let out = Command::new("gh")
            .current_dir(repo_path)
            .args(&argv)
            .output()
            .map_err(|e| format!("failed to run gh {}: {e}", argv.join(" ")))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!(
                "gh {} failed: {}",
                argv.join(" "),
                if stderr.is_empty() {
                    out.status.to_string()
                } else {
                    stderr
                }
            ));
        }
        executed.push(json!({
            "kind": act.kind,
            "pr_number": act.pr_number,
            "head_sha": act.head_sha,
            "argv": argv,
        }));
    }

    Ok(json!({
        "ok": true,
        "command": "pr apply",
        "plan_hash": plan.plan_hash,
        "approval_receipt": approval_receipt.trim(),
        "approved_by": approved_by,
        "applied_count": executed.len(),
        "executed": executed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn setup_repo_with_duplicate_prs() -> (TempDir, String, String, String) {
        let dir = TempDir::new().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]);
        std::fs::write(p.join("base.txt"), "hello\n").unwrap();
        git(p, &["add", "base.txt"]);
        git(p, &["commit", "-q", "-m", "init"]);
        let base_sha = git(p, &["rev-parse", "HEAD"]);

        // PR #10: adds feature.txt
        git(p, &["checkout", "-q", "-b", "pr-10", "main"]);
        std::fs::write(p.join("feature.txt"), "fn feature() {}\n").unwrap();
        git(p, &["add", "feature.txt"]);
        git(p, &["commit", "-q", "-m", "add feature"]);
        let pr10_sha = git(p, &["rev-parse", "HEAD"]);
        git(p, &["update-ref", "refs/pull/10/head", &pr10_sha]);

        // PR #11: identical patch on a separate commit (different message -> different SHA, same patch-id)
        git(p, &["checkout", "-q", "-b", "pr-11", "main"]);
        std::fs::write(p.join("feature.txt"), "fn feature() {}\n").unwrap();
        git(p, &["add", "feature.txt"]);
        git(p, &["commit", "-q", "-m", "duplicate feature commit"]);
        let pr11_sha = git(p, &["rev-parse", "HEAD"]);
        git(p, &["update-ref", "refs/pull/11/head", &pr11_sha]);

        git(p, &["checkout", "-q", "main"]);
        (dir, base_sha, pr10_sha, pr11_sha)
    }

    #[test]
    fn pr_sync_offline_cluster_dry_run_and_apply_refusal() {
        let (dir, _base, pr10_sha, pr11_sha) = setup_repo_with_duplicate_prs();
        let repo = dir.path().to_str().unwrap().to_string();

        // 1. Offline sync discovers refs/pull/10/head and refs/pull/11/head.
        let sync_res = execute_pr(PrAction::Sync {
            repo: repo.clone(),
            remote: "origin".into(),
            pr_numbers: vec![],
            offline: true,
        })
        .unwrap();
        assert_eq!(sync_res["ok"], true);
        assert_eq!(sync_res["count"], 2);

        // 2. Cluster detects PR #10 and PR #11 as patch-ID duplicates.
        let cluster_res = execute_pr(PrAction::Cluster {
            repo: repo.clone(),
            base_ref: Some("main".into()),
            locked_branches: vec![],
        })
        .unwrap();
        assert_eq!(cluster_res["ok"], true);
        let clusters = cluster_res["clusters"].as_array().unwrap();
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0]["keeper"], 10);
        assert_eq!(clusters[0]["duplicates"], json!([11]));

        // 3. Dry-run produces deterministic plan_hash and close_duplicate + merge actions.
        let plan1 = execute_pr(PrAction::DryRun {
            repo: repo.clone(),
            base_ref: Some("main".into()),
            merge_method: "squash".into(),
            delete_branch: true,
            locked_branches: vec![],
        })
        .unwrap();
        let plan2 = execute_pr(PrAction::DryRun {
            repo: repo.clone(),
            base_ref: Some("main".into()),
            merge_method: "squash".into(),
            delete_branch: true,
            locked_branches: vec![],
        })
        .unwrap();
        let hash = plan1["plan_hash"].as_str().unwrap();
        assert_eq!(hash.len(), 64);
        assert_eq!(hash, plan2["plan_hash"].as_str().unwrap());

        // 4. Apply refuses missing approval receipt.
        let no_receipt = execute_pr(PrAction::Apply {
            repo: repo.clone(),
            plan_hash: hash.to_string(),
            approval_receipt: "   ".into(),
            approved_by: None,
            base_ref: Some("main".into()),
            merge_method: "squash".into(),
            delete_branch: true,
            locked_branches: vec![],
            expected_head_shas: vec![],
            rate_limit_delay_ms: 0,
        })
        .unwrap();
        assert_eq!(no_receipt["ok"], false);
        assert_eq!(no_receipt["refusal"]["code"], "missing_approval_receipt");

        // 5. Apply refuses mismatched plan_hash.
        let bad_hash = execute_pr(PrAction::Apply {
            repo: repo.clone(),
            plan_hash: "0".repeat(64),
            approval_receipt: "receipt-123".into(),
            approved_by: Some("owner".into()),
            base_ref: Some("main".into()),
            merge_method: "squash".into(),
            delete_branch: true,
            locked_branches: vec![],
            expected_head_shas: vec![(10, pr10_sha.clone()), (11, pr11_sha.clone())],
            rate_limit_delay_ms: 0,
        })
        .unwrap();
        assert_eq!(bad_hash["ok"], false);
        assert_eq!(bad_hash["refusal"]["code"], "plan_hash_mismatch");

        // 6. Apply refuses mismatched expected head SHA.
        let bad_sha = execute_pr(PrAction::Apply {
            repo,
            plan_hash: hash.to_string(),
            approval_receipt: "receipt-123".into(),
            approved_by: Some("owner".into()),
            base_ref: Some("main".into()),
            merge_method: "squash".into(),
            delete_branch: true,
            locked_branches: vec![],
            expected_head_shas: vec![(10, "deadbeef".into())],
            rate_limit_delay_ms: 0,
        })
        .unwrap();
        assert_eq!(bad_sha["ok"], false);
        assert_eq!(bad_sha["refusal"]["code"], "head_sha_mismatch");
    }
}
