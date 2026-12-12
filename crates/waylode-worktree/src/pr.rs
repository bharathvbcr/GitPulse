//! Pull-request sync, patch-ID clustering, dry-run planning, and approval-gated
//! execution for `waylode-worktree pr <sync|cluster|dry-run|apply>`.
//!
//! Matches the CLI contract expected by `Manvi/manvi/devcouncil/pr_tools.go`:
//! - `sync`: fetches `refs/pull/<n>/head` locally (or inspects offline)
//! - `cluster`: clusters locally fetched PRs by canonical `git patch-id --stable`
//!   with zero forge API calls
//! - `dry-run`: builds a deterministic, SHA-256 hash-pinned merge and
//!   duplicate-closure plan with topological stack ordering, local
//!   `git merge-tree --write-tree` conflict checks, and locked-branch protection
//! - `apply`: fails closed unless a valid `plan_hash` matching the recomputed
//!   plan, an explicit `approval_receipt`, and all `--expect-head-sha` assertions
//!   verify; never uses `--admin` or force-pushes.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use waylode_lib::engine::git_cli::{
    git, git_text, git_text_network, git_with_stdin, validate_repo,
};
use waylode_lib::engine::git_reader::compute_default_base;
use waylode_lib::engine::process::capture_command;
use waylode_lib::ipc_error::CommandError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrMergeMethod {
    Squash,
    Merge,
    Rebase,
}

impl PrMergeMethod {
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrAction {
    Sync {
        remote: String,
        pr_numbers: Vec<u64>,
        offline: bool,
    },
    Cluster {
        base_ref: Option<String>,
        locked_branches: Vec<String>,
    },
    DryRun {
        base_ref: Option<String>,
        merge_method: PrMergeMethod,
        delete_branch: bool,
        locked_branches: Vec<String>,
    },
    Apply {
        plan_hash: Option<String>,
        approval_receipt: Option<String>,
        approved_by: Option<String>,
        base_ref: Option<String>,
        merge_method: PrMergeMethod,
        delete_branch: bool,
        locked_branches: Vec<String>,
        expected_head_shas: Vec<String>,
        rate_limit_delay_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalPrRef {
    pub number: u64,
    pub ref_name: String,
    pub head_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClusteredPr {
    pub number: u64,
    pub ref_name: String,
    pub head_sha: String,
    pub merge_base: String,
    pub patch_id: String,
    pub changed_files: Vec<String>,
    pub locked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrCluster {
    pub patch_id: String,
    pub canonical_pr: u64,
    pub duplicate_prs: Vec<u64>,
    pub prs: Vec<u64>,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanAction {
    pub kind: String,
    pub pr_number: u64,
    pub head_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical_pr: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_method: Option<String>,
    pub delete_branch: bool,
    pub locked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanConflict {
    pub pr_number: u64,
    pub head_sha: String,
    pub base_sha: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
struct CanonicalPlanPayload {
    base_ref: String,
    base_sha: String,
    merge_method: String,
    delete_branch: bool,
    locked_branches: Vec<String>,
    actions: Vec<PlanAction>,
    conflicts: Vec<PlanConflict>,
}

pub fn execute_pr(repo: &str, action: PrAction) -> Result<Value, String> {
    // Fail closed on missing/invalid approval gates BEFORE touching git or the network.
    if let PrAction::Apply {
        ref plan_hash,
        ref approval_receipt,
        ..
    } = action
    {
        let ph = plan_hash.as_deref().map(str::trim).unwrap_or("");
        if ph.is_empty() {
            return Ok(refusal_json(
                "missing_plan_hash",
                "Refused: --plan-hash is required before PR mutations.",
            ));
        }
        if !is_sha256_hex(ph) {
            return Ok(refusal_json(
                "invalid_plan_hash",
                "Refused: --plan-hash must be a 64-character lowercase SHA-256 hex digest.",
            ));
        }
        let receipt = approval_receipt.as_deref().map(str::trim).unwrap_or("");
        if receipt.is_empty() {
            return Ok(refusal_json(
                "missing_approval_receipt",
                "Refused: explicit --approval-receipt is required before remote PR mutations.",
            ));
        }
    }

    waylode_lib::repository_trust::require(Path::new(repo)).map_err(CommandError::into_message)?;
    let repo_root = validate_repo(repo).map_err(CommandError::into_message)?;

    match action {
        PrAction::Sync {
            remote,
            pr_numbers,
            offline,
        } => run_sync(&repo_root, &remote, &pr_numbers, offline),
        PrAction::Cluster {
            base_ref,
            locked_branches,
        } => run_cluster(&repo_root, base_ref.as_deref(), &locked_branches),
        PrAction::DryRun {
            base_ref,
            merge_method,
            delete_branch,
            locked_branches,
        } => run_dry_run(
            &repo_root,
            base_ref.as_deref(),
            merge_method,
            delete_branch,
            &locked_branches,
        ),
        PrAction::Apply {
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
            &repo_root,
            plan_hash.as_deref().unwrap_or(""),
            approval_receipt.as_deref().unwrap_or(""),
            approved_by.as_deref(),
            base_ref.as_deref(),
            merge_method,
            delete_branch,
            &locked_branches,
            &expected_head_shas,
            rate_limit_delay_ms,
        ),
    }
}

fn refusal_json(code: &str, message: &str) -> Value {
    json!({
        "ok": false,
        "refusal": {
            "code": code,
            "message": message,
        }
    })
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_sha40_hex(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_remote_name(remote: &str) -> Result<String, String> {
    let trimmed = remote.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(format!("invalid git remote name: {remote:?}"));
    }
    Ok(trimmed.to_string())
}

fn list_local_pr_refs(repo: &Path) -> Result<Vec<LocalPrRef>, String> {
    let out = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/pull",
        ],
    )
    .map_err(CommandError::into_message)?;

    let mut prs = Vec::new();
    for line in out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(ref_name) = parts.next() else {
            continue;
        };
        let Some(head_sha) = parts.next() else {
            continue;
        };
        let Some(rest) = ref_name.strip_prefix("refs/pull/") else {
            continue;
        };
        let Some(num_str) = rest.strip_suffix("/head") else {
            continue;
        };
        if let Ok(number) = num_str.parse::<u64>() {
            if number > 0 {
                prs.push(LocalPrRef {
                    number,
                    ref_name: ref_name.to_string(),
                    head_sha: head_sha.to_string(),
                });
            }
        }
    }
    prs.sort_by_key(|p| p.number);
    Ok(prs)
}

fn resolve_base_ref(repo: &Path, explicit: Option<&str>) -> Result<(String, String), String> {
    let base_ref = match explicit.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => {
            if r.starts_with('-') {
                return Err(format!("invalid --base ref {r:?}"));
            }
            r.to_string()
        }
        None => compute_default_base(repo)
            .base
            .map(|(name, _)| name)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "HEAD".to_string()),
    };
    let sha = git_text(
        repo,
        &["rev-parse", "--verify", &format!("{base_ref}^{{commit}}")],
    )
    .map_err(CommandError::into_message)?
    .trim()
    .to_string();
    Ok((base_ref, sha))
}

fn run_sync(repo: &Path, remote: &str, pr_numbers: &[u64], offline: bool) -> Result<Value, String> {
    let remote = validate_remote_name(remote)?;
    let mut fetched_refspecs = Vec::new();
    if !offline {
        let mut args: Vec<String> = vec!["fetch".into(), "--no-tags".into(), remote.clone()];
        if pr_numbers.is_empty() {
            let spec = "+refs/pull/*/head:refs/pull/*/head".to_string();
            fetched_refspecs.push(spec.clone());
            args.push(spec);
        } else {
            let mut sorted: Vec<u64> = pr_numbers.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            for n in sorted {
                let spec = format!("+refs/pull/{n}/head:refs/pull/{n}/head");
                fetched_refspecs.push(spec.clone());
                args.push(spec);
            }
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let _ = git_text_network(repo, &arg_refs).map_err(CommandError::into_message)?;
    }

    let mut prs = list_local_pr_refs(repo)?;
    if !pr_numbers.is_empty() {
        let filter: BTreeSet<u64> = pr_numbers.iter().copied().collect();
        prs.retain(|p| filter.contains(&p.number));
    }
    Ok(json!({
        "ok": true,
        "remote": remote,
        "offline": offline,
        "fetched_refspecs": fetched_refspecs,
        "synced_count": prs.len(),
        "prs": prs,
    }))
}

fn compute_clustered_prs(
    repo: &Path,
    base_sha: &str,
    locked_branches: &[String],
) -> Result<(Vec<ClusteredPr>, Vec<PrCluster>), String> {
    let local_prs = list_local_pr_refs(repo)?;
    let locked_set: BTreeSet<String> = locked_branches
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    // Map commit SHA -> local branch names pointing to it, so locked_branches
    // can match either a branch name or `pr-<n>`.
    let mut locked_shas: BTreeSet<String> = BTreeSet::new();
    for branch in &locked_set {
        if let Ok(sha) = git_text(repo, &["rev-parse", "--verify", branch]) {
            let s = sha.trim().to_string();
            if !s.is_empty() {
                locked_shas.insert(s);
            }
        }
    }

    let mut items = Vec::with_capacity(local_prs.len());
    for pr in local_prs {
        let merge_base = git_text(repo, &["merge-base", base_sha, &pr.head_sha])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| base_sha.to_string());

        let diff_bytes = git(
            repo,
            &[
                "diff",
                "--no-ext-diff",
                "--binary",
                &merge_base,
                &pr.head_sha,
            ],
        )
        .map_err(CommandError::into_message)?;

        let patch_id = if diff_bytes.is_empty() {
            String::new()
        } else {
            let pid_bytes = git_with_stdin(repo, &["patch-id", "--stable"], &diff_bytes)
                .map_err(CommandError::into_message)?;
            String::from_utf8_lossy(&pid_bytes)
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_string()
        };

        let files_raw =
            git_text(repo, &["diff", "--name-only", &merge_base, &pr.head_sha]).unwrap_or_default();
        let mut changed_files: Vec<String> = files_raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        changed_files.sort();
        changed_files.dedup();

        let locked = locked_shas.contains(&pr.head_sha)
            || locked_set.contains(&pr.ref_name)
            || locked_set.contains(&format!("pr-{}", pr.number));

        items.push(ClusteredPr {
            number: pr.number,
            ref_name: pr.ref_name,
            head_sha: pr.head_sha,
            merge_base,
            patch_id,
            changed_files,
            locked,
        });
    }

    let mut by_patch: BTreeMap<String, Vec<&ClusteredPr>> = BTreeMap::new();
    for item in &items {
        if !item.patch_id.is_empty() {
            by_patch
                .entry(item.patch_id.clone())
                .or_default()
                .push(item);
        }
    }

    let mut clusters = Vec::new();
    for (patch_id, mut group) in by_patch {
        group.sort_by_key(|p| p.number);
        let canonical = group.iter().find(|p| p.locked).copied().unwrap_or(group[0]);
        let prs: Vec<u64> = group.iter().map(|p| p.number).collect();
        let duplicate_prs: Vec<u64> = group
            .iter()
            .filter(|p| p.number != canonical.number)
            .map(|p| p.number)
            .collect();
        let mut files: BTreeSet<String> = BTreeSet::new();
        for p in &group {
            for f in &p.changed_files {
                files.insert(f.clone());
            }
        }
        clusters.push(PrCluster {
            patch_id,
            canonical_pr: canonical.number,
            duplicate_prs,
            prs,
            files: files.into_iter().collect(),
        });
    }
    clusters.sort_by_key(|c| c.canonical_pr);

    Ok((items, clusters))
}

fn run_cluster(
    repo: &Path,
    base_ref: Option<&str>,
    locked_branches: &[String],
) -> Result<Value, String> {
    let (resolved_base, base_sha) = resolve_base_ref(repo, base_ref)?;
    let (prs, clusters) = compute_clustered_prs(repo, &base_sha, locked_branches)?;
    let duplicate_count: usize = clusters.iter().map(|c| c.duplicate_prs.len()).sum();
    Ok(json!({
        "ok": true,
        "base_ref": resolved_base,
        "base_sha": base_sha,
        "locked_branches": normalize_sorted(locked_branches),
        "pr_count": prs.len(),
        "cluster_count": clusters.len(),
        "duplicate_count": duplicate_count,
        "clusters": clusters,
        "prs": prs,
    }))
}

fn build_dry_run_plan(
    repo: &Path,
    base_ref: Option<&str>,
    merge_method: PrMergeMethod,
    delete_branch: bool,
    locked_branches: &[String],
) -> Result<
    (
        CanonicalPlanPayload,
        String,
        Vec<PrCluster>,
        Vec<ClusteredPr>,
    ),
    String,
> {
    let (resolved_base, base_sha) = resolve_base_ref(repo, base_ref)?;
    let (prs, clusters) = compute_clustered_prs(repo, &base_sha, locked_branches)?;

    let pr_by_num: BTreeMap<u64, &ClusteredPr> = prs.iter().map(|p| (p.number, p)).collect();
    let mut duplicate_to_canonical: BTreeMap<u64, u64> = BTreeMap::new();
    for c in &clusters {
        for &dup in &c.duplicate_prs {
            duplicate_to_canonical.insert(dup, c.canonical_pr);
        }
    }

    // Collect canonical (non-duplicate) PRs and sort topologically: if A is an
    // ancestor of B (`merge-base --is-ancestor A B`), A precedes B.
    let mut canonicals: Vec<&ClusteredPr> = prs
        .iter()
        .filter(|p| !duplicate_to_canonical.contains_key(&p.number))
        .collect();
    canonicals.sort_by_key(|p| p.number);

    let ordered_canonicals = topological_order_prs(repo, &canonicals);

    let mut actions = Vec::new();
    let mut conflicts = Vec::new();

    for pr in ordered_canonicals {
        match check_merge_tree_clean(repo, &base_sha, &pr.head_sha) {
            Ok(()) => {
                actions.push(PlanAction {
                    kind: "merge".to_string(),
                    pr_number: pr.number,
                    head_sha: pr.head_sha.clone(),
                    canonical_pr: None,
                    merge_method: Some(merge_method.as_str().to_string()),
                    delete_branch: delete_branch && !pr.locked,
                    locked: pr.locked,
                    reason: None,
                });
            }
            Err(conflict_msg) => {
                conflicts.push(PlanConflict {
                    pr_number: pr.number,
                    head_sha: pr.head_sha.clone(),
                    base_sha: base_sha.clone(),
                    message: conflict_msg.clone(),
                });
                actions.push(PlanAction {
                    kind: "skip_conflict".to_string(),
                    pr_number: pr.number,
                    head_sha: pr.head_sha.clone(),
                    canonical_pr: None,
                    merge_method: None,
                    delete_branch: false,
                    locked: pr.locked,
                    reason: Some(conflict_msg),
                });
            }
        }
    }

    // Schedule duplicate closures (never closing locked branches).
    for (dup_num, canon_num) in duplicate_to_canonical {
        if let Some(pr) = pr_by_num.get(&dup_num) {
            if pr.locked {
                actions.push(PlanAction {
                    kind: "skip_locked".to_string(),
                    pr_number: pr.number,
                    head_sha: pr.head_sha.clone(),
                    canonical_pr: Some(canon_num),
                    merge_method: None,
                    delete_branch: false,
                    locked: true,
                    reason: Some("locked branch protected from duplicate closure".to_string()),
                });
            } else {
                actions.push(PlanAction {
                    kind: "close_duplicate".to_string(),
                    pr_number: pr.number,
                    head_sha: pr.head_sha.clone(),
                    canonical_pr: Some(canon_num),
                    merge_method: None,
                    delete_branch: false,
                    locked: false,
                    reason: Some(format!("duplicate patch-id of PR #{canon_num}")),
                });
            }
        }
    }

    let payload = CanonicalPlanPayload {
        base_ref: resolved_base,
        base_sha,
        merge_method: merge_method.as_str().to_string(),
        delete_branch,
        locked_branches: normalize_sorted(locked_branches),
        actions,
        conflicts,
    };
    let canonical_json =
        serde_json::to_vec(&payload).map_err(|e| format!("serialize plan payload: {e}"))?;
    let plan_hash = sha256_hex(&canonical_json);

    Ok((payload, plan_hash, clusters, prs))
}

fn topological_order_prs<'a>(repo: &Path, prs: &[&'a ClusteredPr]) -> Vec<&'a ClusteredPr> {
    if prs.len() <= 1 {
        return prs.to_vec();
    }
    let mut deps: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    for p in prs {
        deps.entry(p.number).or_default();
    }
    for a in prs {
        for b in prs {
            if a.number == b.number || a.head_sha == b.head_sha {
                continue;
            }
            if git_text(
                repo,
                &["merge-base", "--is-ancestor", &a.head_sha, &b.head_sha],
            )
            .is_ok()
            {
                deps.entry(b.number).or_default().insert(a.number);
            }
        }
    }
    let by_num: BTreeMap<u64, &'a ClusteredPr> = prs.iter().map(|p| (p.number, *p)).collect();
    let mut remaining: BTreeSet<u64> = prs.iter().map(|p| p.number).collect();
    let mut ordered = Vec::with_capacity(prs.len());

    while !remaining.is_empty() {
        let next = remaining
            .iter()
            .copied()
            .find(|n| {
                deps.get(n)
                    .map(|ds| ds.iter().all(|d| !remaining.contains(d)))
                    .unwrap_or(true)
            })
            .unwrap_or_else(|| *remaining.iter().next().unwrap());
        remaining.remove(&next);
        if let Some(p) = by_num.get(&next) {
            ordered.push(*p);
        }
    }
    ordered
}

fn check_merge_tree_clean(repo: &Path, base_sha: &str, head_sha: &str) -> Result<(), String> {
    match git_text(repo, &["merge-tree", "--write-tree", base_sha, head_sha]) {
        Ok(_) => Ok(()),
        Err(err) => Err(format!("merge-tree conflict: {}", err.into_message())),
    }
}

fn run_dry_run(
    repo: &Path,
    base_ref: Option<&str>,
    merge_method: PrMergeMethod,
    delete_branch: bool,
    locked_branches: &[String],
) -> Result<Value, String> {
    let (payload, plan_hash, clusters, _prs) =
        build_dry_run_plan(repo, base_ref, merge_method, delete_branch, locked_branches)?;
    Ok(json!({
        "ok": true,
        "plan_hash": plan_hash,
        "base_ref": payload.base_ref,
        "base_sha": payload.base_sha,
        "merge_method": payload.merge_method,
        "delete_branch": payload.delete_branch,
        "locked_branches": payload.locked_branches,
        "actions": payload.actions,
        "conflicts": payload.conflicts,
        "clusters": clusters,
    }))
}

#[allow(clippy::too_many_arguments)]
fn run_apply(
    repo: &Path,
    plan_hash: &str,
    approval_receipt: &str,
    approved_by: Option<&str>,
    base_ref: Option<&str>,
    merge_method: PrMergeMethod,
    delete_branch: bool,
    locked_branches: &[String],
    expected_head_shas: &[String],
    rate_limit_delay_ms: u64,
) -> Result<Value, String> {
    let plan_hash = plan_hash.trim();
    let approval_receipt = approval_receipt.trim();

    // 1. Recompute deterministic plan and verify plan_hash (anti-TOCTOU).
    let (payload, computed_hash, _clusters, prs) =
        build_dry_run_plan(repo, base_ref, merge_method, delete_branch, locked_branches)?;
    if computed_hash != plan_hash {
        return Ok(refusal_json(
            "plan_hash_mismatch",
            &format!(
                "Refused: supplied plan_hash {plan_hash} does not match recomputed plan_hash {computed_hash}. Re-run `waylode-worktree pr dry-run` and re-approve."
            ),
        ));
    }

    // 2. Verify all `--expect-head-sha <pr=sha>` assertions against local PR refs.
    let sha_by_pr: BTreeMap<u64, &str> = prs
        .iter()
        .map(|p| (p.number, p.head_sha.as_str()))
        .collect();
    for pair in expected_head_shas {
        let Some((num_raw, want_sha_raw)) = pair.split_once('=') else {
            return Ok(refusal_json(
                "invalid_expect_head_sha",
                &format!("Refused: invalid --expect-head-sha {pair:?} (expected '<pr_number>=<40-hex-sha>')."),
            ));
        };
        let Ok(pr_num) = num_raw.trim().parse::<u64>() else {
            return Ok(refusal_json(
                "invalid_expect_head_sha",
                &format!("Refused: invalid PR number in --expect-head-sha {pair:?}."),
            ));
        };
        let want_sha = want_sha_raw.trim().to_ascii_lowercase();
        if !is_sha40_hex(&want_sha) {
            return Ok(refusal_json(
                "invalid_expect_head_sha",
                &format!("Refused: invalid 40-hex SHA in --expect-head-sha {pair:?}."),
            ));
        }
        match sha_by_pr.get(&pr_num) {
            Some(&actual) if actual.eq_ignore_ascii_case(&want_sha) => {}
            Some(&actual) => {
                return Ok(refusal_json(
                    "head_sha_mismatch",
                    &format!(
                        "Refused: PR #{pr_num} head SHA changed (expected {want_sha}, actual {actual})."
                    ),
                ));
            }
            None => {
                return Ok(refusal_json(
                    "head_sha_mismatch",
                    &format!("Refused: PR #{pr_num} is not present in local refs/pull/*/head."),
                ));
            }
        }
    }

    // 3. Execute verified mutations via `gh` (never `--admin`, never force-push).
    let mut executed = Vec::new();
    let mut skipped = Vec::new();
    let delay = Duration::from_millis(rate_limit_delay_ms);

    for (idx, action) in payload.actions.iter().enumerate() {
        match action.kind.as_str() {
            "merge" => {
                let pr_str = action.pr_number.to_string();
                let method_flag = match action.merge_method.as_deref().unwrap_or("squash") {
                    "merge" => "--merge",
                    "rebase" => "--rebase",
                    _ => "--squash",
                };
                let mut gh_args = vec![
                    "pr",
                    "merge",
                    pr_str.as_str(),
                    method_flag,
                    "--match-head-commit",
                    action.head_sha.as_str(),
                ];
                if action.delete_branch && !action.locked {
                    gh_args.push("--delete-branch");
                }
                let out = capture_command("gh", &gh_args, Some(repo), Duration::from_secs(60), &[])
                    .map_err(CommandError::into_message)?;
                if !out.success {
                    return Err(format!(
                        "gh pr merge #{} failed (exit {}): {}",
                        action.pr_number,
                        out.status_code,
                        out.stderr_text().trim()
                    ));
                }
                executed.push(json!({
                    "kind": "merge",
                    "pr_number": action.pr_number,
                    "head_sha": action.head_sha,
                    "method": method_flag,
                }));
            }
            "close_duplicate" => {
                let pr_str = action.pr_number.to_string();
                let comment = format!(
                    "Closing as duplicate of PR #{} (verified plan_hash {}, approval_receipt {}).",
                    action.canonical_pr.unwrap_or(0),
                    &plan_hash[..12],
                    approval_receipt
                );
                let gh_args = vec![
                    "pr",
                    "close",
                    pr_str.as_str(),
                    "--comment",
                    comment.as_str(),
                ];
                let out = capture_command("gh", &gh_args, Some(repo), Duration::from_secs(60), &[])
                    .map_err(CommandError::into_message)?;
                if !out.success {
                    return Err(format!(
                        "gh pr close #{} failed (exit {}): {}",
                        action.pr_number,
                        out.status_code,
                        out.stderr_text().trim()
                    ));
                }
                executed.push(json!({
                    "kind": "close_duplicate",
                    "pr_number": action.pr_number,
                    "canonical_pr": action.canonical_pr,
                }));
            }
            _ => {
                skipped.push(json!({
                    "kind": action.kind,
                    "pr_number": action.pr_number,
                    "reason": action.reason,
                }));
            }
        }
        if !delay.is_zero() && idx + 1 < payload.actions.len() {
            std::thread::sleep(delay);
        }
    }

    Ok(json!({
        "ok": true,
        "plan_hash": plan_hash,
        "approval_receipt": approval_receipt,
        "approved_by": approved_by,
        "executed": executed,
        "skipped": skipped,
    }))
}

fn normalize_sorted(items: &[String]) -> Vec<String> {
    let mut out: Vec<String> = items
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest (zero extra crate dependencies).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            let base = i * 4;
            w[i] = u32::from_be_bytes([
                chunk[base],
                chunk[base + 1],
                chunk[base + 2],
                chunk[base + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn apply_refuses_missing_plan_hash_and_approval_receipt_before_git() {
        let res = execute_pr(
            "/nonexistent-repo-never-touched",
            PrAction::Apply {
                plan_hash: None,
                approval_receipt: Some("rcpt-1".into()),
                approved_by: None,
                base_ref: None,
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: vec![],
                expected_head_shas: vec![],
                rate_limit_delay_ms: 0,
            },
        )
        .expect("structured refusal");
        assert_eq!(res["ok"], false);
        assert_eq!(res["refusal"]["code"], "missing_plan_hash");

        let res2 = execute_pr(
            "/nonexistent-repo-never-touched",
            PrAction::Apply {
                plan_hash: Some("a".repeat(64)),
                approval_receipt: Some("   ".into()),
                approved_by: None,
                base_ref: None,
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: vec![],
                expected_head_shas: vec![],
                rate_limit_delay_ms: 0,
            },
        )
        .expect("structured refusal");
        assert_eq!(res2["ok"], false);
        assert_eq!(res2["refusal"]["code"], "missing_approval_receipt");
    }
}
