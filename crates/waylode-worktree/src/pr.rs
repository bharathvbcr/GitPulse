//! Pull-request deduplication, clustering, quarantined dry-run planning, and
//! approval-gated execution for `waylode-worktree pr <sync|cluster|dry-run|apply>`.
//!
//! Security and non-autonomous merge invariants:
//! - `cluster` and `dry-run` operate strictly on local `refs/pull/<n>/head` refs
//!   and the local Git ODB (`git patch-id --stable`, `git merge-tree --write-tree`)
//!   with zero forge API calls.
//! - `apply` fails closed unless BOTH a verified SHA-256 `plan_hash` (matching
//!   the recomputed local dry-run plan) AND an explicit non-empty
//!   `approval_receipt` are supplied.
//! - `apply` never passes `--admin`, never force-pushes, and never deletes a
//!   locked-in branch.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use waylode_lib::engine::campaign_formal::{hex_sha256, sha256_digest};
use waylode_lib::engine::git_cli::{git_text, git_with_stdin};
use waylode_lib::engine::git_reader::compute_default_base;
use waylode_lib::engine::process::capture_command;
use waylode_lib::engine::worktree::resolve_worktree_family_git_safe;
use waylode_lib::ipc_error::CommandError;

const MAX_RATE_LIMIT_DELAY_MS: u64 = 30_000;
const GIT_TIMEOUT_SECS: u64 = 120;
const GH_TIMEOUT_SECS: u64 = 60;

/// Parsed arguments for `waylode-worktree pr <action>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrArgs {
    pub repo: String,
    pub action: String,
    pub remote: Option<String>,
    pub pr_numbers: Vec<u64>,
    pub offline: bool,
    pub base: Option<String>,
    pub method: Option<String>,
    pub delete_branch: bool,
    pub locked_branches: Vec<String>,
    pub plan_hash: Option<String>,
    pub approval_receipt: Option<String>,
    pub approved_by: Option<String>,
    pub expected_head_shas: Vec<String>,
    pub rate_limit_delay_ms: Option<u64>,
}

/// One locally synced `refs/pull/<n>/head` reference.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncedPrRef {
    pub number: u64,
    pub r#ref: String,
    pub head_sha: String,
}

/// One pull request member inside a canonical `patch-id` cluster.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrClusterMember {
    pub number: u64,
    pub head_sha: String,
    pub merge_base_sha: String,
    pub changed_files: Vec<String>,
    pub locked: bool,
}

/// A deterministic group of pull requests sharing the same canonical
/// `git patch-id --stable` digest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrCluster {
    pub patch_id: String,
    pub canonical_pr: u64,
    pub duplicate_prs: Vec<u64>,
    pub members: Vec<PrClusterMember>,
}

/// One planned action in a hash-pinned dry-run plan.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannedPrAction {
    pub kind: String,
    pub pr_number: u64,
    pub head_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_branch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub conflict_paths: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub conflicts_with: Vec<u64>,
}

/// Deterministic conflict record between a PR and base or another canonical PR.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrConflict {
    pub pr_number: u64,
    pub against: String,
    pub conflict_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct DryRunPlan {
    base_ref: String,
    base_sha: String,
    merge_method: String,
    delete_branch: bool,
    locked_branches: Vec<String>,
    clusters: Vec<PrCluster>,
    actions: Vec<PlannedPrAction>,
    conflicts: Vec<PrConflict>,
    plan_hash: String,
}

/// Dispatches `waylode-worktree pr <sync|cluster|dry-run|apply>`.
pub fn execute_pr(args: PrArgs) -> Result<Value, String> {
    waylode_lib::repository_trust::require_git_safe(Path::new(&args.repo))
        .map_err(CommandError::into_message)?;
    let family = resolve_worktree_family_git_safe(&args.repo, &args.repo)
        .map_err(CommandError::into_message)?;
    let anchor = family.anchor;

    match args.action.as_str() {
        "sync" => execute_sync(&anchor, &args),
        "cluster" => execute_cluster(&anchor, &args),
        "dry-run" => execute_dry_run(&anchor, &args),
        "apply" => execute_apply(&anchor, &args),
        other => Err(format!(
            "unknown pr action {other:?} (expected sync, cluster, dry-run, or apply)"
        )),
    }
}

fn validate_remote_name(remote: &str) -> Result<&str, String> {
    let trimmed = remote.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.contains(char::is_whitespace) {
        return Err(format!("invalid git remote name {remote:?}"));
    }
    Ok(trimmed)
}

fn validate_merge_method(raw: Option<&str>) -> Result<String, String> {
    let method = raw.unwrap_or("squash").trim().to_ascii_lowercase();
    match method.as_str() {
        "squash" | "merge" | "rebase" => Ok(method),
        other => Err(format!(
            "invalid --method {other:?} (expected squash, merge, or rebase)"
        )),
    }
}

fn resolve_base_ref(anchor: &Path, explicit: Option<&str>) -> Result<(String, String), String> {
    let base_ref = match explicit {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('-') {
                return Err(format!("invalid --base ref {raw:?}"));
            }
            trimmed.to_string()
        }
        None => compute_default_base(anchor)
            .checked()
            .ok()
            .and_then(|d| d.base.map(|(n, _)| n))
            .unwrap_or_else(|| "HEAD".to_string()),
    };

    let spec = format!("{base_ref}^{{commit}}");
    let sha = git_text(anchor, &["rev-parse", "--verify", &spec])
        .map_err(CommandError::into_message)?
        .trim()
        .to_string();
    if sha.is_empty() {
        return Err(format!("cannot resolve base revision {base_ref:?}"));
    }
    Ok((base_ref, sha))
}

fn list_local_pr_refs(anchor: &Path, filter: &[u64]) -> Result<Vec<SyncedPrRef>, String> {
    let out = git_text(
        anchor,
        &[
            "for-each-ref",
            "--format=%(refname)\t%(objectname)",
            "refs/pull/",
        ],
    )
    .map_err(CommandError::into_message)?;

    let filter_set: BTreeSet<u64> = filter.iter().copied().collect();
    let mut refs = Vec::new();
    for line in out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((refname, sha)) = trimmed.split_once('\t') else {
            continue;
        };
        let Some(rest) = refname.strip_prefix("refs/pull/") else {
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
        refs.push(SyncedPrRef {
            number,
            r#ref: refname.to_string(),
            head_sha: sha.trim().to_string(),
        });
    }
    refs.sort_by_key(|r| r.number);
    Ok(refs)
}

fn execute_sync(anchor: &Path, args: &PrArgs) -> Result<Value, String> {
    let remote = validate_remote_name(args.remote.as_deref().unwrap_or("origin"))?;
    let mut fetched_refspecs: Vec<String> = Vec::new();

    if !args.offline {
        let mut target_prs: Vec<u64> = args.pr_numbers.clone();
        target_prs.sort_unstable();
        target_prs.dedup();

        if target_prs.is_empty() {
            let ls_out = capture_command(
                "git",
                &["ls-remote", "--refs", remote, "refs/pull/*/head"],
                Some(anchor),
                Duration::from_secs(GIT_TIMEOUT_SECS),
                &[],
            )
            .map_err(CommandError::into_message)?;
            if !ls_out.success {
                return Err(format!(
                    "git ls-remote {remote} failed: {}",
                    ls_out.stderr_text().trim()
                ));
            }
            for line in ls_out.stdout_text().lines() {
                let mut parts = line.split_whitespace();
                let _sha = parts.next();
                let Some(refname) = parts.next() else {
                    continue;
                };
                if let Some(num) = refname
                    .strip_prefix("refs/pull/")
                    .and_then(|r| r.strip_suffix("/head"))
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    target_prs.push(num);
                }
            }
            target_prs.sort_unstable();
            target_prs.dedup();
        }

        if !target_prs.is_empty() {
            let mut fetch_args: Vec<String> = vec![
                "fetch".to_string(),
                "--no-tags".to_string(),
                remote.to_string(),
            ];
            for n in &target_prs {
                let spec = format!("+refs/pull/{n}/head:refs/pull/{n}/head");
                fetched_refspecs.push(spec.clone());
                fetch_args.push(spec);
            }
            let arg_refs: Vec<&str> = fetch_args.iter().map(String::as_str).collect();
            let fetch_out = capture_command(
                "git",
                &arg_refs,
                Some(anchor),
                Duration::from_secs(GIT_TIMEOUT_SECS),
                &[],
            )
            .map_err(CommandError::into_message)?;
            if !fetch_out.success {
                return Err(format!(
                    "git fetch {remote} PR refs failed: {}",
                    fetch_out.stderr_text().trim()
                ));
            }
        }
    }

    let pull_requests = list_local_pr_refs(anchor, &args.pr_numbers)?;
    Ok(json!({
        "ok": true,
        "action": "sync",
        "remote": remote,
        "offline": args.offline,
        "fetched_refspecs": fetched_refspecs,
        "synced_count": pull_requests.len(),
        "pull_requests": pull_requests,
    }))
}

fn locked_shas_for_branches(anchor: &Path, locked_branches: &[String]) -> BTreeSet<String> {
    let mut shas = BTreeSet::new();
    for branch in locked_branches {
        let trimmed = branch.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            continue;
        }
        for candidate in [
            format!("refs/heads/{trimmed}^{{commit}}"),
            format!("refs/remotes/origin/{trimmed}^{{commit}}"),
            format!("{trimmed}^{{commit}}"),
        ] {
            if let Ok(out) = git_text(anchor, &["rev-parse", "--verify", &candidate]) {
                let sha = out.trim();
                if !sha.is_empty() {
                    shas.insert(sha.to_string());
                }
            }
        }
    }
    shas
}

fn compute_clusters(
    anchor: &Path,
    base_sha: &str,
    locked_branches: &[String],
) -> Result<(Vec<PrCluster>, usize), String> {
    let refs = list_local_pr_refs(anchor, &[])?;
    let total_prs = refs.len();
    let locked_shas = locked_shas_for_branches(anchor, locked_branches);

    let mut groups: BTreeMap<String, Vec<PrClusterMember>> = BTreeMap::new();

    for pr in refs {
        let merge_base = git_text(anchor, &["merge-base", base_sha, &pr.head_sha])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| base_sha.to_string());

        let diff_out = capture_command(
            "git",
            &[
                "-c",
                "core.quotePath=false",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--binary",
                &merge_base,
                &pr.head_sha,
            ],
            Some(anchor),
            Duration::from_secs(GIT_TIMEOUT_SECS),
            &[],
        )
        .map_err(CommandError::into_message)?;
        if !diff_out.success {
            return Err(format!(
                "git diff for PR #{} failed: {}",
                pr.number,
                diff_out.stderr_text().trim()
            ));
        }

        let patch_id = if diff_out.stdout.iter().all(|b| b.is_ascii_whitespace()) {
            "empty".to_string()
        } else {
            let pid_bytes = git_with_stdin(anchor, &["patch-id", "--stable"], &diff_out.stdout)
                .map_err(CommandError::into_message)?;
            let pid_text = String::from_utf8_lossy(&pid_bytes);
            pid_text
                .split_whitespace()
                .next()
                .unwrap_or("empty")
                .to_string()
        };

        let files_text = git_text(
            anchor,
            &[
                "-c",
                "core.quotePath=false",
                "diff",
                "--name-only",
                "--no-renames",
                &merge_base,
                &pr.head_sha,
            ],
        )
        .map_err(CommandError::into_message)?;
        let mut changed_files: Vec<String> = files_text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToString::to_string)
            .collect();
        changed_files.sort();
        changed_files.dedup();

        let locked = locked_shas.contains(&pr.head_sha);
        groups.entry(patch_id).or_default().push(PrClusterMember {
            number: pr.number,
            head_sha: pr.head_sha,
            merge_base_sha: merge_base,
            changed_files,
            locked,
        });
    }

    let mut clusters = Vec::with_capacity(groups.len());
    for (patch_id, mut members) in groups {
        members.sort_by_key(|m| m.number);
        // Prefer the lowest-numbered locked PR as canonical if any member is locked;
        // otherwise prefer the lowest PR number.
        let canonical_pr = members
            .iter()
            .find(|m| m.locked)
            .or_else(|| members.first())
            .map(|m| m.number)
            .unwrap_or(0);
        let duplicate_prs: Vec<u64> = members
            .iter()
            .filter(|m| m.number != canonical_pr)
            .map(|m| m.number)
            .collect();
        clusters.push(PrCluster {
            patch_id,
            canonical_pr,
            duplicate_prs,
            members,
        });
    }
    clusters.sort_by_key(|c| c.canonical_pr);
    Ok((clusters, total_prs))
}

fn execute_cluster(anchor: &Path, args: &PrArgs) -> Result<Value, String> {
    let (base_ref, base_sha) = resolve_base_ref(anchor, args.base.as_deref())?;
    let (clusters, total_prs) = compute_clusters(anchor, &base_sha, &args.locked_branches)?;
    let duplicate_count: usize = clusters.iter().map(|c| c.duplicate_prs.len()).sum();

    Ok(json!({
        "ok": true,
        "action": "cluster",
        "base_ref": base_ref,
        "base_sha": base_sha,
        "total_prs": total_prs,
        "cluster_count": clusters.len(),
        "duplicate_count": duplicate_count,
        "clusters": clusters,
    }))
}

fn is_ancestor(anchor: &Path, ancestor_sha: &str, descendant_sha: &str) -> bool {
    if ancestor_sha == descendant_sha {
        return false;
    }
    capture_command(
        "git",
        &["merge-base", "--is-ancestor", ancestor_sha, descendant_sha],
        Some(anchor),
        Duration::from_secs(15),
        &[],
    )
    .map(|out| out.success)
    .unwrap_or(false)
}

fn merge_tree_conflict_paths(
    anchor: &Path,
    merge_base: &str,
    head_a: &str,
    head_b: &str,
) -> Result<Option<Vec<String>>, String> {
    let base_arg = format!("--merge-base={merge_base}");
    let out = capture_command(
        "git",
        &[
            "-c",
            "core.quotePath=false",
            "merge-tree",
            "--write-tree",
            "--name-only",
            &base_arg,
            head_a,
            head_b,
        ],
        Some(anchor),
        Duration::from_secs(GIT_TIMEOUT_SECS),
        &[],
    )
    .map_err(CommandError::into_message)?;

    if out.success {
        return Ok(None);
    }
    if out.status_code == 1 {
        let text = out.stdout_text();
        let mut paths: Vec<String> = Vec::new();
        for line in text.lines().skip(1) {
            if line.trim().is_empty() {
                break;
            }
            paths.push(line.to_string());
        }
        paths.sort();
        paths.dedup();
        return Ok(Some(paths));
    }
    Err(format!(
        "git merge-tree failed (status {}): {}",
        out.status_code,
        out.stderr_text().trim()
    ))
}

fn topological_order_members(anchor: &Path, members: &[PrClusterMember]) -> Vec<PrClusterMember> {
    // Kahn's algorithm with deterministic min-PR-number tie breaking.
    let n = members.len();
    let mut in_degree = vec![0usize; n];
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];

    for i in 0..n {
        for j in 0..n {
            if i != j && is_ancestor(anchor, &members[i].head_sha, &members[j].head_sha) {
                edges[i].push(j);
                in_degree[j] += 1;
            }
        }
    }

    let mut ready: BTreeSet<(u64, usize)> = BTreeSet::new();
    for (idx, deg) in in_degree.iter().enumerate() {
        if *deg == 0 {
            ready.insert((members[idx].number, idx));
        }
    }

    let mut ordered = Vec::with_capacity(n);
    while let Some((_, u)) = ready.pop_first() {
        ordered.push(members[u].clone());
        for &v in &edges[u] {
            in_degree[v] = in_degree[v].saturating_sub(1);
            if in_degree[v] == 0 {
                ready.insert((members[v].number, v));
            }
        }
    }

    // Fallback if any cycle occurred (impossible in a Git DAG, but defensive).
    if ordered.len() < n {
        let seen: BTreeSet<u64> = ordered.iter().map(|m| m.number).collect();
        for m in members {
            if !seen.contains(&m.number) {
                ordered.push(m.clone());
            }
        }
    }
    ordered
}

fn build_dry_run_plan(anchor: &Path, args: &PrArgs) -> Result<DryRunPlan, String> {
    let (base_ref, base_sha) = resolve_base_ref(anchor, args.base.as_deref())?;
    let merge_method = validate_merge_method(args.method.as_deref())?;
    let mut locked_branches: Vec<String> = args
        .locked_branches
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    locked_branches.sort();
    locked_branches.dedup();

    let (clusters, _) = compute_clusters(anchor, &base_sha, &locked_branches)?;

    let mut canonicals: Vec<PrClusterMember> = Vec::with_capacity(clusters.len());
    for c in &clusters {
        if let Some(m) = c.members.iter().find(|m| m.number == c.canonical_pr) {
            canonicals.push(m.clone());
        }
    }
    let ordered_canonicals = topological_order_members(anchor, &canonicals);

    // Check conflicts against base_sha and pairwise between non-stacked canonical PRs.
    let mut conflicts: Vec<PrConflict> = Vec::new();
    let mut conflict_paths_by_pr: BTreeMap<u64, BTreeSet<String>> = BTreeMap::new();
    let mut conflicts_with_by_pr: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();

    for m in &ordered_canonicals {
        if let Some(paths) =
            merge_tree_conflict_paths(anchor, &m.merge_base_sha, &base_sha, &m.head_sha)?
        {
            for p in &paths {
                conflict_paths_by_pr
                    .entry(m.number)
                    .or_default()
                    .insert(p.clone());
            }
            conflicts.push(PrConflict {
                pr_number: m.number,
                against: base_ref.clone(),
                conflict_paths: paths,
            });
        }
    }

    for i in 0..ordered_canonicals.len() {
        for j in (i + 1)..ordered_canonicals.len() {
            let a = &ordered_canonicals[i];
            let b = &ordered_canonicals[j];
            // Stacked PRs (where a is an ancestor of b) are expected to share files cleanly.
            if is_ancestor(anchor, &a.head_sha, &b.head_sha) {
                continue;
            }
            let mb = git_text(anchor, &["merge-base", &a.head_sha, &b.head_sha])
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| base_sha.clone());
            if let Some(paths) = merge_tree_conflict_paths(anchor, &mb, &a.head_sha, &b.head_sha)? {
                for p in &paths {
                    conflict_paths_by_pr
                        .entry(a.number)
                        .or_default()
                        .insert(p.clone());
                    conflict_paths_by_pr
                        .entry(b.number)
                        .or_default()
                        .insert(p.clone());
                }
                conflicts_with_by_pr
                    .entry(a.number)
                    .or_default()
                    .insert(b.number);
                conflicts_with_by_pr
                    .entry(b.number)
                    .or_default()
                    .insert(a.number);
                conflicts.push(PrConflict {
                    pr_number: a.number,
                    against: format!("#{}", b.number),
                    conflict_paths: paths,
                });
            }
        }
    }

    let mut actions: Vec<PlannedPrAction> = Vec::new();
    for m in &ordered_canonicals {
        if let Some(cpaths) = conflict_paths_by_pr.get(&m.number) {
            let paths_vec: Vec<String> = cpaths.iter().cloned().collect();
            let with_vec: Vec<u64> = conflicts_with_by_pr
                .get(&m.number)
                .map(|s| s.iter().copied().collect())
                .unwrap_or_default();
            actions.push(PlannedPrAction {
                kind: "skip_conflict".to_string(),
                pr_number: m.number,
                head_sha: m.head_sha.clone(),
                method: None,
                delete_branch: None,
                locked: Some(m.locked),
                duplicate_of: None,
                patch_id: None,
                conflict_paths: paths_vec,
                conflicts_with: with_vec,
            });
        } else {
            actions.push(PlannedPrAction {
                kind: "merge".to_string(),
                pr_number: m.number,
                head_sha: m.head_sha.clone(),
                method: Some(merge_method.clone()),
                delete_branch: Some(args.delete_branch && !m.locked),
                locked: Some(m.locked),
                duplicate_of: None,
                patch_id: None,
                conflict_paths: Vec::new(),
                conflicts_with: Vec::new(),
            });
        }
    }

    let mut dup_actions: Vec<PlannedPrAction> = Vec::new();
    for c in &clusters {
        for &dup_num in &c.duplicate_prs {
            if let Some(m) = c.members.iter().find(|m| m.number == dup_num) {
                dup_actions.push(PlannedPrAction {
                    kind: "close_duplicate".to_string(),
                    pr_number: dup_num,
                    head_sha: m.head_sha.clone(),
                    method: None,
                    delete_branch: None,
                    locked: Some(m.locked),
                    duplicate_of: Some(c.canonical_pr),
                    patch_id: Some(c.patch_id.clone()),
                    conflict_paths: Vec::new(),
                    conflicts_with: Vec::new(),
                });
            }
        }
    }
    dup_actions.sort_by_key(|a| a.pr_number);
    actions.extend(dup_actions);

    let hash_input = json!({
        "base_ref": base_ref,
        "base_sha": base_sha,
        "merge_method": merge_method,
        "delete_branch": args.delete_branch,
        "locked_branches": locked_branches,
        "actions": actions,
    });
    let canonical_bytes =
        serde_json::to_vec(&hash_input).map_err(|e| format!("serialize plan for hash: {e}"))?;
    let plan_hash = hex_sha256(&sha256_digest(&[&canonical_bytes]));

    Ok(DryRunPlan {
        base_ref,
        base_sha,
        merge_method,
        delete_branch: args.delete_branch,
        locked_branches,
        clusters,
        actions,
        conflicts,
        plan_hash,
    })
}

fn execute_dry_run(anchor: &Path, args: &PrArgs) -> Result<Value, String> {
    let plan = build_dry_run_plan(anchor, args)?;
    Ok(json!({
        "ok": true,
        "action": "dry-run",
        "plan_hash": plan.plan_hash,
        "base_ref": plan.base_ref,
        "base_sha": plan.base_sha,
        "merge_method": plan.merge_method,
        "delete_branch": plan.delete_branch,
        "locked_branches": plan.locked_branches,
        "clusters": plan.clusters,
        "actions": plan.actions,
        "conflicts": plan.conflicts,
    }))
}

fn refusal(code: &str, message: impl Into<String>) -> Value {
    let msg = message.into();
    json!({
        "ok": false,
        "action": "apply",
        "error": msg,
        "refusal": {
            "code": code,
            "message": msg,
        }
    })
}

fn parse_expected_head_shas(raw_pairs: &[String]) -> Result<BTreeMap<u64, String>, String> {
    let mut map = BTreeMap::new();
    for pair in raw_pairs {
        let Some((num_str, sha_str)) = pair.split_once('=') else {
            return Err(format!(
                "invalid --expect-head-sha {pair:?} (expected <pr_number>=<sha>)"
            ));
        };
        let num = num_str
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid PR number in --expect-head-sha {pair:?}"))?;
        let sha = sha_str.trim();
        if sha.is_empty() {
            return Err(format!("empty SHA in --expect-head-sha {pair:?}"));
        }
        map.insert(num, sha.to_string());
    }
    Ok(map)
}

fn execute_apply(anchor: &Path, args: &PrArgs) -> Result<Value, String> {
    // CRITICAL NON-AUTONOMOUS MERGE GUARDRAIL:
    // Fail closed unless BOTH plan_hash AND approval_receipt are present and valid.
    let plan_hash = args.plan_hash.as_deref().map(str::trim).unwrap_or("");
    if plan_hash.is_empty() {
        return Ok(refusal(
            "missing_plan_hash",
            "Refused: --plan-hash is required before executing PR mutations.",
        ));
    }
    if plan_hash.len() != 64 || !plan_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(refusal(
            "invalid_plan_hash",
            "Refused: --plan-hash must be a 64-character SHA-256 hex digest from `waylode-worktree pr dry-run`.",
        ));
    }

    let receipt = args
        .approval_receipt
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    if receipt.is_empty() {
        return Ok(refusal(
            "missing_approval_receipt",
            "Refused: explicit --approval-receipt is required before remote PR mutations.",
        ));
    }

    let expected_shas = parse_expected_head_shas(&args.expected_head_shas)?;
    let plan = build_dry_run_plan(anchor, args)?;

    if !plan.plan_hash.eq_ignore_ascii_case(plan_hash) {
        return Ok(refusal(
            "plan_hash_mismatch",
            format!(
                "Refused: supplied plan_hash ({plan_hash}) does not match current dry-run plan ({}). Re-run `waylode-worktree pr dry-run` and obtain fresh approval.",
                plan.plan_hash
            ),
        ));
    }

    // Verify all pinned --expect-head-sha assertions before any remote mutation.
    let local_refs = list_local_pr_refs(anchor, &[])?;
    let local_sha_map: BTreeMap<u64, String> = local_refs
        .into_iter()
        .map(|r| (r.number, r.head_sha))
        .collect();
    for (pr_num, want_sha) in &expected_shas {
        match local_sha_map.get(pr_num) {
            Some(actual) if actual.eq_ignore_ascii_case(want_sha) => {}
            Some(actual) => {
                return Ok(refusal(
                    "head_sha_mismatch",
                    format!("Refused: PR #{pr_num} head SHA is {actual}, expected {want_sha}."),
                ));
            }
            None => {
                return Ok(refusal(
                    "head_sha_missing",
                    format!(
                        "Refused: PR #{pr_num} is not synced locally in refs/pull/{pr_num}/head."
                    ),
                ));
            }
        }
    }

    let delay_ms = args
        .rate_limit_delay_ms
        .unwrap_or(0)
        .min(MAX_RATE_LIMIT_DELAY_MS);
    let mut executed = Vec::new();
    let mut mutation_count = 0usize;

    for act in &plan.actions {
        if act.kind == "skip_conflict" {
            executed.push(json!({
                "pr_number": act.pr_number,
                "kind": "skip_conflict",
                "status": "skipped",
                "conflict_paths": act.conflict_paths,
            }));
            continue;
        }

        if mutation_count > 0 && delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }

        match act.kind.as_str() {
            "merge" => {
                let method = act.method.as_deref().unwrap_or("squash");
                let method_flag = format!("--{method}");
                let pr_str = act.pr_number.to_string();
                // Never pass --admin and never force-push.
                let mut gh_args: Vec<&str> = vec![
                    "pr",
                    "merge",
                    &pr_str,
                    &method_flag,
                    "--match-head-commit",
                    &act.head_sha,
                ];
                if act.delete_branch == Some(true) && act.locked != Some(true) {
                    gh_args.push("--delete-branch");
                }
                let out = capture_command(
                    "gh",
                    &gh_args,
                    Some(anchor),
                    Duration::from_secs(GH_TIMEOUT_SECS),
                    &[],
                )
                .map_err(CommandError::into_message)?;
                mutation_count += 1;
                if !out.success {
                    return Err(format!(
                        "gh pr merge #{} failed (status {}): {}",
                        act.pr_number,
                        out.status_code,
                        out.stderr_text().trim()
                    ));
                }
                executed.push(json!({
                    "pr_number": act.pr_number,
                    "kind": "merge",
                    "status": "merged",
                    "head_sha": act.head_sha,
                    "method": method,
                }));
            }
            "close_duplicate" => {
                let pr_str = act.pr_number.to_string();
                let canonical = act.duplicate_of.unwrap_or(0);
                let short_pid: String = act
                    .patch_id
                    .as_deref()
                    .unwrap_or("unknown")
                    .chars()
                    .take(12)
                    .collect();
                let comment = format!(
                    "Superseded by #{canonical} (identical canonical patch-id `{short_pid}`)."
                );
                let out = capture_command(
                    "gh",
                    &["pr", "close", &pr_str, "--comment", &comment],
                    Some(anchor),
                    Duration::from_secs(GH_TIMEOUT_SECS),
                    &[],
                )
                .map_err(CommandError::into_message)?;
                mutation_count += 1;
                if !out.success {
                    return Err(format!(
                        "gh pr close #{} failed (status {}): {}",
                        act.pr_number,
                        out.status_code,
                        out.stderr_text().trim()
                    ));
                }
                executed.push(json!({
                    "pr_number": act.pr_number,
                    "kind": "close_duplicate",
                    "status": "closed",
                    "duplicate_of": canonical,
                }));
            }
            _ => {}
        }
    }

    Ok(json!({
        "ok": true,
        "action": "apply",
        "plan_hash": plan.plan_hash,
        "approval_receipt": receipt,
        "approved_by": args.approved_by,
        "executed": executed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = capture_command(
            "git",
            args,
            Some(dir),
            Duration::from_secs(30),
            &[
                ("GIT_AUTHOR_NAME", "Test"),
                ("GIT_AUTHOR_EMAIL", "test@example.com"),
                ("GIT_COMMITTER_NAME", "Test"),
                ("GIT_COMMITTER_EMAIL", "test@example.com"),
            ],
        )
        .expect("git spawn");
        assert!(out.success, "git {:?} failed: {}", args, out.stderr_text());
        out.stdout_text().trim().to_string()
    }

    fn setup_repo_with_pr_refs() -> (TempDir, std::path::PathBuf, String, String, String, String) {
        let tmp = TempDir::new().expect("tempdir");
        let bare = tmp.path().join("remote.git");
        let work = tmp.path().join("work");
        fs::create_dir_all(&bare).unwrap();
        fs::create_dir_all(&work).unwrap();

        run_git(&bare, &["init", "--bare", "-b", "main"]);
        run_git(&work, &["init", "-b", "main"]);
        run_git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);

        fs::write(work.join("shared.txt"), "line1\nline2\nline3\n").unwrap();
        run_git(&work, &["add", "shared.txt"]);
        run_git(&work, &["commit", "-m", "initial"]);
        run_git(&work, &["push", "origin", "main"]);
        let base_sha = run_git(&work, &["rev-parse", "HEAD"]);

        // PR #10: edits line2 -> line2-pr10
        run_git(&work, &["checkout", "-b", "feat/pr10", &base_sha]);
        fs::write(work.join("shared.txt"), "line1\nline2-pr10\nline3\n").unwrap();
        run_git(&work, &["commit", "-am", "pr10 edit"]);
        let pr10_sha = run_git(&work, &["rev-parse", "HEAD"]);
        run_git(&work, &["push", "origin", "HEAD:refs/pull/10/head"]);

        // PR #11: identical patch to PR #10 (different commit message)
        run_git(&work, &["checkout", "-b", "feat/pr11", &base_sha]);
        fs::write(work.join("shared.txt"), "line1\nline2-pr10\nline3\n").unwrap();
        run_git(&work, &["commit", "-am", "pr11 duplicate edit"]);
        let pr11_sha = run_git(&work, &["rev-parse", "HEAD"]);
        run_git(&work, &["push", "origin", "HEAD:refs/pull/11/head"]);

        // PR #12: conflicting edit on line2 -> line2-pr12
        run_git(&work, &["checkout", "-b", "feat/pr12", &base_sha]);
        fs::write(work.join("shared.txt"), "line1\nline2-pr12\nline3\n").unwrap();
        run_git(&work, &["commit", "-am", "pr12 conflict"]);
        let pr12_sha = run_git(&work, &["rev-parse", "HEAD"]);
        run_git(&work, &["push", "origin", "HEAD:refs/pull/12/head"]);

        run_git(&work, &["checkout", "main"]);
        (tmp, work, base_sha, pr10_sha, pr11_sha, pr12_sha)
    }

    fn base_pr_args(repo: &Path, action: &str) -> PrArgs {
        PrArgs {
            repo: repo.to_string_lossy().to_string(),
            action: action.to_string(),
            remote: None,
            pr_numbers: Vec::new(),
            offline: false,
            base: Some("main".to_string()),
            method: None,
            delete_branch: false,
            locked_branches: Vec::new(),
            plan_hash: None,
            approval_receipt: None,
            approved_by: None,
            expected_head_shas: Vec::new(),
            rate_limit_delay_ms: None,
        }
    }

    #[test]
    fn sync_cluster_dry_run_and_apply_fail_closed_end_to_end() {
        let (_tmp, work, _base_sha, pr10_sha, _pr11_sha, _pr12_sha) = setup_repo_with_pr_refs();

        // 1. Sync PR refs from local bare remote
        let sync_res = execute_pr(base_pr_args(&work, "sync")).expect("pr sync");
        assert_eq!(sync_res["ok"], json!(true));
        assert_eq!(sync_res["synced_count"], json!(3));

        // 2. Offline sync inspects locally fetched refs
        let mut offline_args = base_pr_args(&work, "sync");
        offline_args.offline = true;
        let off_res = execute_pr(offline_args).expect("pr sync --offline");
        assert_eq!(off_res["synced_count"], json!(3));

        // 3. Cluster groups PR #10 and PR #11 as identical patch-id duplicates
        let cluster_res = execute_pr(base_pr_args(&work, "cluster")).expect("pr cluster");
        assert_eq!(cluster_res["ok"], json!(true));
        assert_eq!(cluster_res["total_prs"], json!(3));
        assert_eq!(cluster_res["cluster_count"], json!(2));
        assert_eq!(cluster_res["duplicate_count"], json!(1));
        assert_eq!(cluster_res["clusters"][0]["canonical_pr"], json!(10));
        assert_eq!(cluster_res["clusters"][0]["duplicate_prs"], json!([11]));

        // 4. Dry-run detects 3-way conflict between PR #10 and PR #12 and returns deterministic plan_hash
        let dry1 = execute_pr(base_pr_args(&work, "dry-run")).expect("pr dry-run 1");
        let dry2 = execute_pr(base_pr_args(&work, "dry-run")).expect("pr dry-run 2");
        assert_eq!(dry1["ok"], json!(true));
        let plan_hash = dry1["plan_hash"].as_str().expect("plan_hash");
        assert_eq!(plan_hash.len(), 64);
        assert_eq!(plan_hash, dry2["plan_hash"].as_str().unwrap());
        assert!(!dry1["conflicts"].as_array().unwrap().is_empty());

        // 5. Apply fails closed when plan_hash is missing
        let missing_hash = execute_pr(base_pr_args(&work, "apply")).expect("apply missing hash");
        assert_eq!(missing_hash["ok"], json!(false));
        assert_eq!(missing_hash["refusal"]["code"], json!("missing_plan_hash"));

        // 6. Apply fails closed when approval_receipt is missing
        let mut no_receipt = base_pr_args(&work, "apply");
        no_receipt.plan_hash = Some(plan_hash.to_string());
        let missing_receipt = execute_pr(no_receipt).expect("apply missing receipt");
        assert_eq!(missing_receipt["ok"], json!(false));
        assert_eq!(
            missing_receipt["refusal"]["code"],
            json!("missing_approval_receipt")
        );

        // 7. Apply fails closed on plan_hash mismatch
        let mut bad_hash = base_pr_args(&work, "apply");
        bad_hash.plan_hash = Some("0".repeat(64));
        bad_hash.approval_receipt = Some("owner-approved-123".to_string());
        let mismatch = execute_pr(bad_hash).expect("apply mismatch");
        assert_eq!(mismatch["ok"], json!(false));
        assert_eq!(mismatch["refusal"]["code"], json!("plan_hash_mismatch"));

        // 8. Apply fails closed on --expect-head-sha mismatch
        let mut bad_sha = base_pr_args(&work, "apply");
        bad_sha.plan_hash = Some(plan_hash.to_string());
        bad_sha.approval_receipt = Some("owner-approved-123".to_string());
        bad_sha.expected_head_shas = vec![format!("10={}", "f".repeat(40))];
        let sha_mismatch = execute_pr(bad_sha).expect("apply sha mismatch");
        assert_eq!(sha_mismatch["ok"], json!(false));
        assert_eq!(sha_mismatch["refusal"]["code"], json!("head_sha_mismatch"));
        assert_ne!(pr10_sha, "f".repeat(40));
    }
}
