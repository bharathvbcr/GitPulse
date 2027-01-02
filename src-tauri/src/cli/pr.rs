// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode pr <sync|list|cluster|plan|execute>` headless CLI subcommands.

use crate::engine::conflict_service::AutoResolvedFile;
use crate::github::orchestrate::{
    cluster_prs, execute_plan, list_prs, plan_dry_run, sync_pr_refs, PrClusterMatchKind,
    PrClusterRequest, PrExecuteRequest, PrListRequest, PrMergeMethod, PrPlanActionKind,
    PrPlanRequest, PrSyncRequest, RequestedDependencyPolicy, DEPENDENCY_POLICY_IN_APP,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;

pub const PR_USAGE: &str = "\
waylode pr — Local-first pull request orchestration (sync, list, AST cluster, dry-run plan, fail-closed execute)

USAGE:
    wl pr sync    [--repo <path>] [--remote <name>] [--pr <n>...] [--offline] [--json]
    wl pr list    [--repo <path>] [--base <ref>] [--lock <branch>...] [--json]
    wl pr cluster [--repo <path>] [--base <ref>] [--lock <branch>...] [--json]
    wl pr plan    [--repo <path>] [--base <ref>] [--method <squash|merge|rebase>] [--delete-branch] [--lock <branch>...] [--auto-resolve] [--json]
    wl pr execute [--repo <path>] --plan-hash <sha256> --approval-receipt <id> [--approved-by <name>] [--base <ref>] [--method <squash|merge|rebase>] [--delete-branch] [--lock <branch>...] [--expect-head <n=sha>...] [--rate-limit-ms <ms>] [--admin] [--json]

SUBCOMMANDS:
    sync       Fetch remote PR head refs into refs/waylode/pr/<n>/head (or inspect local refs with --offline)
    list       List locally fetched PR refs with commit metadata and stack detection
    cluster    Run 2-stage canonical git patch-id + AST diff-fingerprint clustering locally
    plan       Run cumulative speculative merge simulation inside ObjectQuarantine and emit SHA-256 plan_hash
    execute    Execute an approved dry-run plan via gh (fails closed on missing/mismatched receipt, hash, or head SHA)

DEPENDENCIES:
    A pull request is skipped while one it is stacked on, or one its code depends on, is skipped, and
    while it is in a dependency cycle. Only a person can loosen this, in the Waylode app.

OPTIONS:
    --repo <path>              Repository path (defaults to current working directory)
    --repository <owner/name>  GitHub repository `execute` writes to; required when the default one is not `origin`'s
    --remote <name>            Git remote name for `sync` (default: the one pull requests are read from)
    --pr <number>              Specific PR number to sync (repeatable)
    --offline                  Skip network fetch in `sync` and report local PR refs only
    --base <ref>               Base branch ref override (defaults to repository default branch)
    --method <strategy>        Merge method: squash (default), merge, or rebase
    --delete-branch            Delete non-locked head branches after merge
    --lock <branch>            Extra branch name to treat as locked-in (repeatable)
    --auto-resolve             Also say in `plan` which conflicts the conflict rules would settle; changes no action
    --plan-hash <sha256>       Expected SHA-256 plan_hash from `wl pr plan`
    --approval-receipt <id>    Human approval receipt for `execute`; must contain the whole plan_hash `wl pr plan` printed
    --approved-by <name>       Optional approver identity recorded with the receipt
    --expect-head <n=sha>      Pinned head SHA for PR #<n> (repeatable; required for every PR merged or closed)
    --rate-limit-ms <ms>       Spacing between remote mutations in milliseconds (default: 500)
    --admin                    Always refused; --admin bypass is forbidden
    --json                     Emit machine-readable JSON
    -h, --help                 Print this help message
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrCommand {
    Sync {
        repo: Option<String>,
        remote: Option<String>,
        pr_numbers: Vec<u64>,
        offline: bool,
        json: bool,
    },
    List {
        repo: Option<String>,
        base_ref: Option<String>,
        locked_branches: Vec<String>,
        json: bool,
    },
    Cluster {
        repo: Option<String>,
        base_ref: Option<String>,
        locked_branches: Vec<String>,
        json: bool,
    },
    Plan {
        repo: Option<String>,
        base_ref: Option<String>,
        merge_method: PrMergeMethod,
        delete_branch: bool,
        locked_branches: Vec<String>,
        auto_resolve: bool,
        json: bool,
    },
    Execute {
        repo: Option<String>,
        repository: Option<String>,
        plan_hash: String,
        approval_receipt: String,
        approved_by: Option<String>,
        base_ref: Option<String>,
        merge_method: PrMergeMethod,
        delete_branch: bool,
        locked_branches: Vec<String>,
        expected_head_shas: BTreeMap<u64, String>,
        rate_limit_delay_ms: Option<u64>,
        admin: bool,
        json: bool,
    },
    Help(&'static str),
}

pub fn parse(args: &[OsString]) -> Result<PrCommand, String> {
    let Some(sub_os) = args.first() else {
        return Ok(PrCommand::Help(PR_USAGE));
    };
    let sub = sub_os
        .to_str()
        .ok_or_else(|| "non-UTF-8 subcommand to `wl pr`".to_string())?;
    let rest = &args[1..];
    match sub {
        "-h" | "--help" => Ok(PrCommand::Help(PR_USAGE)),
        "sync" => parse_sync(rest),
        "list" => parse_list(rest),
        "cluster" => parse_cluster(rest),
        "plan" => parse_plan(rest),
        "execute" => parse_execute(rest),
        other => Err(format!(
            "unknown subcommand `{other}` for `wl pr` (expected sync, list, cluster, plan, or execute)"
        )),
    }
}

fn take_value(args: &[OsString], idx: &mut usize, flag: &str) -> Result<String, String> {
    let val = args
        .get(*idx + 1)
        .and_then(|v| v.to_str())
        .ok_or_else(|| format!("`{flag}` requires a value"))?;
    if val.is_empty() {
        return Err(format!("`{flag}` requires a non-empty value"));
    }
    *idx += 1;
    Ok(val.to_string())
}

fn strip_eq_value(arg: &str, prefix: &str) -> Result<Option<String>, String> {
    if let Some(val) = arg.strip_prefix(prefix) {
        if val.is_empty() {
            return Err(format!("`{prefix}` requires a non-empty value"));
        }
        return Ok(Some(val.to_string()));
    }
    Ok(None)
}

/// `--dependency-policy`, with its value in the same word or the next.
fn names_dependency_policy(arg: &str) -> bool {
    arg == "--dependency-policy" || arg.starts_with("--dependency-policy=")
}

fn parse_u64_flag(raw: &str, flag: &str) -> Result<u64, String> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| format!("invalid integer `{raw}` for `{flag}`"))
}

fn parse_expect_head(raw: &str) -> Result<(u64, String), String> {
    let (num_str, sha) = raw.split_once('=').ok_or_else(|| {
        format!("invalid `--expect-head` value `{raw}`; expected `<pr_number>=<sha>`")
    })?;
    let pr_num = parse_u64_flag(num_str, "--expect-head")?;
    if pr_num == 0 {
        return Err("`--expect-head` PR number must be >= 1".to_string());
    }
    let sha = sha.trim();
    if sha.is_empty() {
        return Err("`--expect-head` requires a non-empty commit SHA".to_string());
    }
    Ok((pr_num, sha.to_string()))
}

fn parse_sync(args: &[OsString]) -> Result<PrCommand, String> {
    let mut repo = None;
    let mut remote = None;
    let mut pr_numbers = Vec::new();
    let mut offline = false;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl pr sync`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(PrCommand::Help(PR_USAGE));
        } else if arg == "--offline" {
            offline = true;
        } else if arg == "--json" {
            json = true;
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--remote" {
            remote = Some(take_value(args, &mut i, "--remote")?);
        } else if let Some(val) = strip_eq_value(arg, "--remote=")? {
            remote = Some(val);
        } else if arg == "--pr" {
            let val = take_value(args, &mut i, "--pr")?;
            pr_numbers.push(parse_u64_flag(&val, "--pr")?);
        } else if let Some(val) = strip_eq_value(arg, "--pr=")? {
            pr_numbers.push(parse_u64_flag(&val, "--pr")?);
        } else {
            return Err(format!("unknown option `{arg}` for `wl pr sync`"));
        }
        i += 1;
    }
    Ok(PrCommand::Sync {
        repo,
        remote,
        pr_numbers,
        offline,
        json,
    })
}

/// Parsed `wl pr list|cluster` flags: repo, base ref, locked branches, json,
/// and help.
type ListOrClusterArgs = (Option<String>, Option<String>, Vec<String>, bool, bool);

fn parse_list_or_cluster(args: &[OsString], sub: &str) -> Result<ListOrClusterArgs, String> {
    let mut repo = None;
    let mut base_ref = None;
    let mut locked_branches = Vec::new();
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 argument to `wl pr {sub}`"))?;
        if matches!(arg, "-h" | "--help") {
            return Ok((None, None, Vec::new(), false, true));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--base" {
            base_ref = Some(take_value(args, &mut i, "--base")?);
        } else if let Some(val) = strip_eq_value(arg, "--base=")? {
            base_ref = Some(val);
        } else if arg == "--lock" {
            locked_branches.push(take_value(args, &mut i, "--lock")?);
        } else if let Some(val) = strip_eq_value(arg, "--lock=")? {
            locked_branches.push(val);
        } else {
            return Err(format!("unknown option `{arg}` for `wl pr {sub}`"));
        }
        i += 1;
    }
    Ok((repo, base_ref, locked_branches, json, false))
}

fn parse_list(args: &[OsString]) -> Result<PrCommand, String> {
    let (repo, base_ref, locked_branches, json, help) = parse_list_or_cluster(args, "list")?;
    if help {
        return Ok(PrCommand::Help(PR_USAGE));
    }
    Ok(PrCommand::List {
        repo,
        base_ref,
        locked_branches,
        json,
    })
}

fn parse_cluster(args: &[OsString]) -> Result<PrCommand, String> {
    let (repo, base_ref, locked_branches, json, help) = parse_list_or_cluster(args, "cluster")?;
    if help {
        return Ok(PrCommand::Help(PR_USAGE));
    }
    Ok(PrCommand::Cluster {
        repo,
        base_ref,
        locked_branches,
        json,
    })
}

fn parse_plan(args: &[OsString]) -> Result<PrCommand, String> {
    let mut repo = None;
    let mut base_ref = None;
    let mut merge_method = PrMergeMethod::default();
    let mut delete_branch = false;
    let mut locked_branches = Vec::new();
    let mut auto_resolve = false;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl pr plan`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(PrCommand::Help(PR_USAGE));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--delete-branch" {
            delete_branch = true;
        } else if arg == "--auto-resolve" {
            auto_resolve = true;
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--base" {
            base_ref = Some(take_value(args, &mut i, "--base")?);
        } else if let Some(val) = strip_eq_value(arg, "--base=")? {
            base_ref = Some(val);
        } else if arg == "--method" {
            let val = take_value(args, &mut i, "--method")?;
            merge_method = PrMergeMethod::parse_str(&val)?;
        } else if let Some(val) = strip_eq_value(arg, "--method=")? {
            merge_method = PrMergeMethod::parse_str(&val)?;
        } else if names_dependency_policy(arg) {
            return Err(DEPENDENCY_POLICY_IN_APP.to_string());
        } else if arg == "--lock" {
            locked_branches.push(take_value(args, &mut i, "--lock")?);
        } else if let Some(val) = strip_eq_value(arg, "--lock=")? {
            locked_branches.push(val);
        } else {
            return Err(format!("unknown option `{arg}` for `wl pr plan`"));
        }
        i += 1;
    }
    Ok(PrCommand::Plan {
        repo,
        base_ref,
        merge_method,
        delete_branch,
        locked_branches,
        auto_resolve,
        json,
    })
}

fn parse_execute(args: &[OsString]) -> Result<PrCommand, String> {
    let mut repo = None;
    let mut plan_hash = String::new();
    let mut approval_receipt = String::new();
    let mut approved_by = None;
    let mut base_ref = None;
    let mut merge_method = PrMergeMethod::default();
    let mut delete_branch = false;
    let mut locked_branches = Vec::new();
    let mut expected_head_shas = BTreeMap::new();
    let mut rate_limit_delay_ms = None;
    let mut admin = false;
    let mut repository = None;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl pr execute`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(PrCommand::Help(PR_USAGE));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--delete-branch" {
            delete_branch = true;
        } else if arg == "--admin" {
            admin = true;
        } else if arg == "--repository" {
            repository = Some(take_value(args, &mut i, "--repository")?);
        } else if let Some(val) = strip_eq_value(arg, "--repository=")? {
            repository = Some(val);
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--plan-hash" {
            plan_hash = take_value(args, &mut i, "--plan-hash")?;
        } else if let Some(val) = strip_eq_value(arg, "--plan-hash=")? {
            plan_hash = val;
        } else if arg == "--approval-receipt" {
            approval_receipt = take_value(args, &mut i, "--approval-receipt")?;
        } else if let Some(val) = strip_eq_value(arg, "--approval-receipt=")? {
            approval_receipt = val;
        } else if arg == "--approved-by" {
            approved_by = Some(take_value(args, &mut i, "--approved-by")?);
        } else if let Some(val) = strip_eq_value(arg, "--approved-by=")? {
            approved_by = Some(val);
        } else if arg == "--base" {
            base_ref = Some(take_value(args, &mut i, "--base")?);
        } else if let Some(val) = strip_eq_value(arg, "--base=")? {
            base_ref = Some(val);
        } else if arg == "--method" {
            let val = take_value(args, &mut i, "--method")?;
            merge_method = PrMergeMethod::parse_str(&val)?;
        } else if let Some(val) = strip_eq_value(arg, "--method=")? {
            merge_method = PrMergeMethod::parse_str(&val)?;
        } else if names_dependency_policy(arg) {
            return Err(DEPENDENCY_POLICY_IN_APP.to_string());
        } else if arg == "--lock" {
            locked_branches.push(take_value(args, &mut i, "--lock")?);
        } else if let Some(val) = strip_eq_value(arg, "--lock=")? {
            locked_branches.push(val);
        } else if arg == "--expect-head" {
            let val = take_value(args, &mut i, "--expect-head")?;
            let (n, sha) = parse_expect_head(&val)?;
            expected_head_shas.insert(n, sha);
        } else if let Some(val) = strip_eq_value(arg, "--expect-head=")? {
            let (n, sha) = parse_expect_head(&val)?;
            expected_head_shas.insert(n, sha);
        } else if arg == "--rate-limit-ms" {
            let val = take_value(args, &mut i, "--rate-limit-ms")?;
            rate_limit_delay_ms = Some(parse_u64_flag(&val, "--rate-limit-ms")?);
        } else if let Some(val) = strip_eq_value(arg, "--rate-limit-ms=")? {
            rate_limit_delay_ms = Some(parse_u64_flag(&val, "--rate-limit-ms")?);
        } else {
            return Err(format!("unknown option `{arg}` for `wl pr execute`"));
        }
        i += 1;
    }
    Ok(PrCommand::Execute {
        repo,
        repository,
        plan_hash,
        approval_receipt,
        approved_by,
        base_ref,
        merge_method,
        delete_branch,
        locked_branches,
        expected_head_shas,
        rate_limit_delay_ms,
        admin,
        json,
    })
}

fn resolve_repo_path(repo: Option<&str>) -> Result<String, String> {
    if let Some(p) = repo {
        return Ok(p.to_string());
    }
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .map_err(|e| format!("failed to determine current directory: {e}"))
}

fn emit_json<T: Serialize>(value: &T) -> i32 {
    match serde_json::to_string_pretty(value) {
        Ok(rendered) => {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{rendered}");
            0
        }
        Err(err) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "wl pr: failed to serialize JSON: {err}"
            );
            1
        }
    }
}

fn emit_error(err: &str, json: bool) -> i32 {
    if json {
        let payload = serde_json::json!({ "ok": false, "error": err });
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{payload}");
    } else {
        let _ = writeln!(std::io::stderr().lock(), "wl pr: {err}");
    }
    1
}

pub fn run(cmd: PrCommand) -> i32 {
    match cmd {
        PrCommand::Help(text) => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            0
        }
        PrCommand::Sync {
            repo,
            remote,
            pr_numbers,
            offline,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(&e, json),
            };
            let req = PrSyncRequest {
                repo_path,
                remote,
                pr_numbers,
                offline,
            };
            match sync_pr_refs(&req) {
                Ok(res) => {
                    if json {
                        emit_json(&res)
                    } else {
                        let mut out = std::io::stdout().lock();
                        let mode = if res.offline { "offline" } else { "online" };
                        let _ = writeln!(
                            out,
                            "Synced PR refs ({mode}, remote={}): {} local ref(s)",
                            res.remote, res.total_local_refs
                        );
                        for w in &res.warnings {
                            let _ = writeln!(out, "  warning: {w}");
                        }
                        0
                    }
                }
                Err(err) => emit_error(&err.into_message(), json),
            }
        }
        PrCommand::List {
            repo,
            base_ref,
            locked_branches,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(&e, json),
            };
            let req = PrListRequest {
                repo_path,
                base_ref,
                locked_branches,
            };
            match list_prs(&req) {
                Ok(res) => {
                    if json {
                        emit_json(&res)
                    } else {
                        let mut out = std::io::stdout().lock();
                        let _ = writeln!(
                            out,
                            "Local PR refs against {} ({} total):",
                            res.base_ref, res.total
                        );
                        for pr in &res.prs {
                            let short = &pr.head_sha[..pr.head_sha.len().min(8)];
                            let stack = pr
                                .stacked_on
                                .map(|p| format!(" [stacked on #{p}]"))
                                .unwrap_or_default();
                            let locked = if pr.is_locked_in { " [locked]" } else { "" };
                            let _ = writeln!(
                                out,
                                "  #{} {} ({} files){} {} — {}",
                                pr.number, short, pr.changed_files, stack, locked, pr.title
                            );
                        }
                        0
                    }
                }
                Err(err) => emit_error(&err.into_message(), json),
            }
        }
        PrCommand::Cluster {
            repo,
            base_ref,
            locked_branches,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(&e, json),
            };
            let req = PrClusterRequest {
                repo_path,
                base_ref,
                locked_branches,
            };
            match cluster_prs(&req) {
                Ok(res) => {
                    if json {
                        emit_json(&res)
                    } else {
                        let mut out = std::io::stdout().lock();
                        let _ = writeln!(
                            out,
                            "PR clusters ({} PRs -> {} unique, {} duplicate(s), {} advisory):",
                            res.total_prs,
                            res.unique_clusters,
                            res.duplicate_count,
                            res.advisory_clusters.len()
                        );
                        for c in &res.clusters {
                            let kind = match c.match_kind {
                                PrClusterMatchKind::PatchId => "patch_id",
                                PrClusterMatchKind::AstType1Exact => "ast_type1_exact",
                            };
                            let dups = if c.duplicate_prs.is_empty() {
                                "unique".to_string()
                            } else {
                                format!(
                                    "duplicates: {}",
                                    c.duplicate_prs
                                        .iter()
                                        .map(|n| format!("#{n}"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            };
                            let _ = writeln!(out, "  #{} [{}] {}", c.canonical_pr, kind, dups);
                        }
                        for adv in &res.advisory_clusters {
                            let _ = writeln!(
                                out,
                                "  advisory #{} <-> {:?} ({:.0}%): {}",
                                adv.canonical_pr,
                                adv.related_prs,
                                adv.similarity * 100.0,
                                adv.reason
                            );
                        }
                        0
                    }
                }
                Err(err) => emit_error(&err.into_message(), json),
            }
        }
        PrCommand::Plan {
            repo,
            base_ref,
            merge_method,
            delete_branch,
            locked_branches,
            auto_resolve,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(&e, json),
            };
            let req = PrPlanRequest {
                repo_path,
                base_ref,
                merge_method,
                delete_branch,
                locked_branches,
                dependency_policy: RequestedDependencyPolicy::default(),
                auto_resolve,
            };
            match plan_dry_run(&req) {
                Ok(plan) => {
                    if json {
                        emit_json(&plan)
                    } else {
                        let mut out = std::io::stdout().lock();
                        let devmap_label = if plan.devmap_available {
                            "active"
                        } else {
                            "unavailable"
                        };
                        let conflict_pairs = plan
                            .conflicts
                            .iter()
                            .filter(|c| c.state == "conflict")
                            .count();
                        let _ = writeln!(
                            out,
                            "Dry-run plan for {} (plan_hash={}, policy={}, devmap={}, deps={}, conflicts={}, cycles={}): {} merge, {} close_duplicate, {} skipped",
                            plan.base_ref,
                            plan.plan_hash,
                            plan.dependency_policy.as_str(),
                            devmap_label,
                            plan.dependencies.len(),
                            conflict_pairs,
                            plan.cycles.len(),
                            plan.ready_to_merge,
                            plan.duplicate_closures,
                            plan.skipped
                        );
                        for warning in &plan.warnings {
                            let _ = writeln!(out, "  warning: {warning}");
                        }
                        for step in &plan.actions {
                            let label = match step.action {
                                PrPlanActionKind::Merge => "merge",
                                PrPlanActionKind::CloseDuplicate => "close_duplicate",
                                PrPlanActionKind::SkipConflict => "skip_conflict",
                                PrPlanActionKind::SkipDependency => "skip_dependency",
                                PrPlanActionKind::SkipCycle => "skip_cycle",
                                PrPlanActionKind::SkipEmpty => "skip_empty",
                                PrPlanActionKind::SkipUnknown => "skip_unknown",
                            };
                            let mut tags = Vec::new();
                            if !step.blocked_by.is_empty() {
                                let blockers = step
                                    .blocked_by
                                    .iter()
                                    .map(|n| format!("#{n}"))
                                    .collect::<Vec<_>>()
                                    .join(",");
                                tags.push(format!("blocked by {blockers}"));
                            }
                            if !step.depends_on.is_empty() {
                                let deps = step
                                    .depends_on
                                    .iter()
                                    .map(|n| format!("#{n}"))
                                    .collect::<Vec<_>>()
                                    .join(",");
                                tags.push(format!("after {deps}"));
                            }
                            if !step.conflicts_with.is_empty() {
                                let peers = step
                                    .conflicts_with
                                    .iter()
                                    .map(|n| format!("#{n}"))
                                    .collect::<Vec<_>>()
                                    .join(",");
                                tags.push(format!("conflicts {peers}"));
                            }
                            if step.in_cycle {
                                tags.push("cycle".to_string());
                            }
                            let suffix = if tags.is_empty() {
                                String::new()
                            } else {
                                format!(" ({})", tags.join("; "))
                            };
                            let _ = writeln!(
                                out,
                                "  {}. #{} [{}] {}{}",
                                step.order, step.pr_number, label, step.reason, suffix
                            );
                            for line in settled_lines(&step.auto_resolvable) {
                                let _ = writeln!(out, "     {line}");
                            }
                        }
                        0
                    }
                }
                Err(err) => emit_error(&err.into_message(), json),
            }
        }
        PrCommand::Execute {
            repo,
            repository,
            plan_hash,
            approval_receipt,
            approved_by,
            base_ref,
            merge_method,
            delete_branch,
            locked_branches,
            expected_head_shas,
            rate_limit_delay_ms,
            admin,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(&e, json),
            };
            let req = PrExecuteRequest {
                repo_path,
                repository,
                plan_hash,
                approval_receipt,
                approved_by,
                base_ref,
                merge_method,
                delete_branch,
                locked_branches,
                dependency_policy: RequestedDependencyPolicy::default(),
                expected_head_shas,
                rate_limit_delay_ms,
                admin,
                approval_ticket: None,
            };
            match execute_plan(&req) {
                Ok(res) => {
                    if json {
                        let code = emit_json(&res);
                        if res.ok {
                            code
                        } else {
                            1
                        }
                    } else if let Some(refusal) = &res.refusal {
                        let _ = writeln!(
                            std::io::stderr().lock(),
                            "wl pr execute refused ({:?}): {}",
                            refusal.code,
                            refusal.message
                        );
                        1
                    } else {
                        let mut out = std::io::stdout().lock();
                        let _ = writeln!(
                            out,
                            "Executed plan {}: {} executed, {} skipped",
                            res.plan_hash, res.executed_count, res.skipped_count
                        );
                        0
                    }
                }
                Err(err) => emit_error(&err.into_message(), json),
            }
        }
    }
}

/// One line for each file the rules would settle.
fn settled_lines(files: &[AutoResolvedFile]) -> impl Iterator<Item = String> + '_ {
    files
        .iter()
        .map(|file| format!("{} ({})", file.path.escape_debug(), file.tier.label()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_all_pr_subcommands() {
        assert_eq!(
            parse(&os(&[
                "sync",
                "--repo",
                "/tmp/r",
                "--remote",
                "upstream",
                "--pr",
                "12",
                "--offline",
                "--json"
            ])),
            Ok(PrCommand::Sync {
                repo: Some("/tmp/r".into()),
                remote: Some("upstream".into()),
                pr_numbers: vec![12],
                offline: true,
                json: true,
            })
        );
        assert_eq!(
            parse(&os(&[
                "list",
                "--repo=/tmp/r",
                "--base",
                "main",
                "--lock",
                "release",
                "--json"
            ])),
            Ok(PrCommand::List {
                repo: Some("/tmp/r".into()),
                base_ref: Some("main".into()),
                locked_branches: vec!["release".into()],
                json: true,
            })
        );
        assert_eq!(
            parse(&os(&["cluster", "--repo", "/tmp/r", "--json"])),
            Ok(PrCommand::Cluster {
                repo: Some("/tmp/r".into()),
                base_ref: None,
                locked_branches: Vec::new(),
                json: true,
            })
        );
        assert_eq!(
            parse(&os(&[
                "plan",
                "--repo",
                "/tmp/r",
                "--method",
                "rebase",
                "--delete-branch",
                "--auto-resolve",
                "--json"
            ])),
            Ok(PrCommand::Plan {
                repo: Some("/tmp/r".into()),
                base_ref: None,
                merge_method: PrMergeMethod::Rebase,
                delete_branch: true,
                locked_branches: Vec::new(),
                auto_resolve: true,
                json: true,
            })
        );
        let mut expected = BTreeMap::new();
        expected.insert(42, "a".repeat(40));
        assert_eq!(
            parse(&os(&[
                "execute",
                "--repo",
                "/tmp/r",
                "--plan-hash",
                "deadbeef",
                "--approval-receipt",
                "rcpt-1",
                "--approved-by",
                "dev",
                "--expect-head",
                &format!("42={}", "a".repeat(40)),
                "--rate-limit-ms",
                "100",
                "--json"
            ])),
            Ok(PrCommand::Execute {
                repo: Some("/tmp/r".into()),
                repository: None,
                plan_hash: "deadbeef".into(),
                approval_receipt: "rcpt-1".into(),
                approved_by: Some("dev".into()),
                base_ref: None,
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: Vec::new(),
                expected_head_shas: expected,
                rate_limit_delay_ms: Some(100),
                admin: false,
                json: true,
            })
        );
    }

    #[test]
    fn execute_reads_the_repository_it_writes_to() {
        for given in [
            &["--repository", "acme/app"][..],
            &["--repository=acme/app"][..],
        ] {
            let args = [&["execute", "--repo", "/tmp/r"][..], given].concat();
            let parsed = parse(&os(&args)).expect("parses");
            assert!(
                matches!(
                    &parsed,
                    PrCommand::Execute { repo: Some(path), repository: Some(named), .. }
                        if path == "/tmp/r" && named == "acme/app"
                ),
                "{parsed:?}"
            );
        }
        assert!(parse(&os(&["execute", "--repository="])).is_err());
        assert!(parse(&os(&["plan", "--repository", "acme/app"])).is_err());
    }

    #[test]
    fn rejects_unknown_subcommand_or_flag() {
        assert!(parse(&os(&["bogus"])).is_err());
        assert!(parse(&os(&["plan", "--method", "invalid"])).is_err());
        assert!(parse(&os(&["execute", "--expect-head", "bad"])).is_err());
    }

    /// Whatever value is given, the strict one included, so nothing of it is
    /// read and nothing is ignored in silence.
    #[test]
    fn a_dependency_policy_is_refused_and_not_offered() {
        for sub in ["plan", "execute"] {
            for given in [
                &["--dependency-policy", "stacked_only"][..],
                &["--dependency-policy", "strict"][..],
                &["--dependency-policy"][..],
                &["--dependency-policy=stacked_only"][..],
                &["--json", "--dependency-policy="][..],
            ] {
                let args: Vec<&str> = std::iter::once(sub).chain(given.iter().copied()).collect();
                assert_eq!(
                    parse(&os(&args)),
                    Err(DEPENDENCY_POLICY_IN_APP.to_string()),
                    "{args:?}"
                );
            }
        }
        for offered in ["dependency-policy", "stacked_only"] {
            assert!(!PR_USAGE.contains(offered), "{offered} is offered");
        }
    }

    #[test]
    fn the_plan_names_each_file_the_rules_would_settle() {
        let files = [AutoResolvedFile {
            path: "src/a\u{1b}.rs".into(),
            tier: crate::engine::conflict_resolver::ResolutionTier::Tier1Imports,
        }];
        let lines: Vec<String> = settled_lines(&files).collect();
        assert_eq!(lines, ["src/a\\u{1b}.rs (added imports)"]);
    }
}
