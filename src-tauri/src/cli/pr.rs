// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode pr <sync|list|cluster|plan|execute>` headless PR orchestration CLI subcommands.
//!
//! Delegates directly to [`crate::github::orchestrate`] so developers and CI hosts
//! can fetch PR refs, inspect local PR lists, run 2-stage patch-ID + AST clustering,
//! generate deterministic SHA-256 dry-run merge plans, and execute receipt-gated
//! plans without launching the desktop app.

use crate::github::orchestrate::{
    cluster_prs, execute_plan, list_prs, plan_dry_run, sync_pr_refs, PrClusterRequest,
    PrExecuteRequest, PrListRequest, PrMergeMethod, PrPlanRequest, PrSyncRequest,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

pub const PR_USAGE: &str = "\
waylode pr - Local-first pull request sync, clustering, dry-run planning, and receipt-gated execution

USAGE:
    waylode pr sync [--repo <path>] [--remote <name>] [--pr <number>]... [--offline] [--json]
    waylode pr list [--repo <path>] [--base <ref>] [--locked-branch <name>]... [--json]
    waylode pr cluster [--repo <path>] [--base <ref>] [--locked-branch <name>]... [--json]
    waylode pr plan [--repo <path>] [--base <ref>] [--merge-method <squash|merge|rebase>] [--delete-branch] [--locked-branch <name>]... [--json]
    waylode pr execute [--repo <path>] [--base <ref>] [--merge-method <squash|merge|rebase>] [--delete-branch] [--locked-branch <name>]... --plan-hash <hash> --approval-receipt <id> [--approved-by <name>] [--expected-head-sha <pr:sha>]... [--rate-limit-delay-ms <ms>] [--json]

SUBCOMMANDS:
    sync       Fetch PR head refs from a remote into local refs/waylode/pr/<n>/head (or inspect offline)
    list       List locally fetched PR refs with commit metadata, merge-base, and stack detection
    cluster    Run 2-stage patch-ID and AST diff-fingerprint clustering locally (zero network calls)
    plan       Build a deterministic, quarantined dry-run merge plan with SHA-256 plan_hash
    execute    Execute an approved merge plan (fail-closed without --plan-hash and --approval-receipt)

OPTIONS:
    --repo <path>                    Repository root (defaults to current working directory / git checkout)
    --base <ref>                     Target base branch or ref override
    --remote <name>                  Git remote name for `sync` (defaults to origin)
    --pr <number>                    Specific PR number to sync (repeatable)
    --offline                        Do not run git fetch during `sync`; report local refs only
    --merge-method <method>          Merge strategy: squash (default), merge, or rebase
    --delete-branch                  Delete head branch after merge (refused for locked-in branches)
    --locked-branch <name>           Branch name to protect from deletion (repeatable)
    --plan-hash <hash>               Expected SHA-256 plan_hash from `pr plan`
    --approval-receipt <id>          Explicit approval receipt required before remote mutations
    --approved-by <name>             Optional approver identity recorded with the execution request
    --expected-head-sha <pr:sha>     Pin expected head SHA for a PR number (repeatable)
    --rate-limit-delay-ms <ms>       Spacing between remote mutations in milliseconds
    --json                           Emit machine-readable JSON output
    -h, --help                       Print this help message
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
        base: Option<String>,
        locked_branches: Vec<String>,
        json: bool,
    },
    Cluster {
        repo: Option<String>,
        base: Option<String>,
        locked_branches: Vec<String>,
        json: bool,
    },
    Plan {
        repo: Option<String>,
        base: Option<String>,
        merge_method: PrMergeMethod,
        delete_branch: bool,
        locked_branches: Vec<String>,
        json: bool,
    },
    Execute {
        repo: Option<String>,
        base: Option<String>,
        merge_method: PrMergeMethod,
        delete_branch: bool,
        locked_branches: Vec<String>,
        plan_hash: String,
        approval_receipt: String,
        approved_by: Option<String>,
        expected_head_shas: BTreeMap<u64, String>,
        rate_limit_delay_ms: Option<u64>,
        admin: bool,
        json: bool,
    },
    Help(&'static str),
}

/// Parses arguments following `pr` (excluding `argv[0]` and `"pr"`).
pub fn parse(args: &[OsString]) -> Result<PrCommand, String> {
    let Some(sub_os) = args.first() else {
        return Ok(PrCommand::Help(PR_USAGE));
    };
    let sub = sub_os
        .to_str()
        .ok_or_else(|| "non-UTF-8 subcommand to `waylode pr`".to_string())?;
    let rest = &args[1..];
    match sub {
        "-h" | "--help" => Ok(PrCommand::Help(PR_USAGE)),
        "sync" => parse_sync(rest),
        "list" => parse_list(rest),
        "cluster" => parse_cluster(rest),
        "plan" => parse_plan(rest),
        "execute" => parse_execute(rest),
        other => Err(format!(
            "unknown subcommand `{other}` for `waylode pr` (expected sync, list, cluster, plan, or execute)"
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

fn parse_pr_number(raw: &str) -> Result<u64, String> {
    let n = raw
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("invalid PR number `{raw}`: expected a positive integer"))?;
    if n == 0 {
        return Err("PR number must be >= 1".to_string());
    }
    Ok(n)
}

fn parse_expected_head_sha(raw: &str) -> Result<(u64, String), String> {
    let (num_raw, sha_raw) = raw.split_once(':').ok_or_else(|| {
        format!("invalid `--expected-head-sha` value `{raw}`: expected `<pr>:<sha>`")
    })?;
    let num = parse_pr_number(num_raw)?;
    let sha = sha_raw.trim();
    if sha.is_empty() {
        return Err(format!(
            "invalid `--expected-head-sha` value `{raw}`: commit SHA cannot be empty"
        ));
    }
    Ok((num, sha.to_string()))
}

fn parse_sync(args: &[OsString]) -> Result<PrCommand, String> {
    let mut repo: Option<String> = None;
    let mut remote: Option<String> = None;
    let mut pr_numbers: Vec<u64> = Vec::new();
    let mut offline = false;
    let mut json = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode pr sync`".to_string())?;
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
            pr_numbers.push(parse_pr_number(&val)?);
        } else if let Some(val) = strip_eq_value(arg, "--pr=")? {
            pr_numbers.push(parse_pr_number(&val)?);
        } else {
            return Err(format!("unknown option `{arg}` for `waylode pr sync`"));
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

fn parse_list(args: &[OsString]) -> Result<PrCommand, String> {
    let mut repo: Option<String> = None;
    let mut base: Option<String> = None;
    let mut locked_branches: Vec<String> = Vec::new();
    let mut json = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode pr list`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(PrCommand::Help(PR_USAGE));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--base" {
            base = Some(take_value(args, &mut i, "--base")?);
        } else if let Some(val) = strip_eq_value(arg, "--base=")? {
            base = Some(val);
        } else if arg == "--locked-branch" {
            locked_branches.push(take_value(args, &mut i, "--locked-branch")?);
        } else if let Some(val) = strip_eq_value(arg, "--locked-branch=")? {
            locked_branches.push(val);
        } else {
            return Err(format!("unknown option `{arg}` for `waylode pr list`"));
        }
        i += 1;
    }

    Ok(PrCommand::List {
        repo,
        base,
        locked_branches,
        json,
    })
}

fn parse_cluster(args: &[OsString]) -> Result<PrCommand, String> {
    let mut repo: Option<String> = None;
    let mut base: Option<String> = None;
    let mut locked_branches: Vec<String> = Vec::new();
    let mut json = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode pr cluster`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(PrCommand::Help(PR_USAGE));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--base" {
            base = Some(take_value(args, &mut i, "--base")?);
        } else if let Some(val) = strip_eq_value(arg, "--base=")? {
            base = Some(val);
        } else if arg == "--locked-branch" {
            locked_branches.push(take_value(args, &mut i, "--locked-branch")?);
        } else if let Some(val) = strip_eq_value(arg, "--locked-branch=")? {
            locked_branches.push(val);
        } else {
            return Err(format!("unknown option `{arg}` for `waylode pr cluster`"));
        }
        i += 1;
    }

    Ok(PrCommand::Cluster {
        repo,
        base,
        locked_branches,
        json,
    })
}

fn parse_plan(args: &[OsString]) -> Result<PrCommand, String> {
    let mut repo: Option<String> = None;
    let mut base: Option<String> = None;
    let mut merge_method = PrMergeMethod::Squash;
    let mut delete_branch = false;
    let mut locked_branches: Vec<String> = Vec::new();
    let mut json = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode pr plan`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(PrCommand::Help(PR_USAGE));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--delete-branch" {
            delete_branch = true;
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--base" {
            base = Some(take_value(args, &mut i, "--base")?);
        } else if let Some(val) = strip_eq_value(arg, "--base=")? {
            base = Some(val);
        } else if arg == "--merge-method" {
            let val = take_value(args, &mut i, "--merge-method")?;
            merge_method = PrMergeMethod::parse_str(&val)?;
        } else if let Some(val) = strip_eq_value(arg, "--merge-method=")? {
            merge_method = PrMergeMethod::parse_str(&val)?;
        } else if arg == "--locked-branch" {
            locked_branches.push(take_value(args, &mut i, "--locked-branch")?);
        } else if let Some(val) = strip_eq_value(arg, "--locked-branch=")? {
            locked_branches.push(val);
        } else {
            return Err(format!("unknown option `{arg}` for `waylode pr plan`"));
        }
        i += 1;
    }

    Ok(PrCommand::Plan {
        repo,
        base,
        merge_method,
        delete_branch,
        locked_branches,
        json,
    })
}

fn parse_execute(args: &[OsString]) -> Result<PrCommand, String> {
    let mut repo: Option<String> = None;
    let mut base: Option<String> = None;
    let mut merge_method = PrMergeMethod::Squash;
    let mut delete_branch = false;
    let mut locked_branches: Vec<String> = Vec::new();
    let mut plan_hash = String::new();
    let mut approval_receipt = String::new();
    let mut approved_by: Option<String> = None;
    let mut expected_head_shas: BTreeMap<u64, String> = BTreeMap::new();
    let mut rate_limit_delay_ms: Option<u64> = None;
    let mut admin = false;
    let mut json = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode pr execute`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(PrCommand::Help(PR_USAGE));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--delete-branch" {
            delete_branch = true;
        } else if arg == "--admin" {
            // Accepted at CLI parsing time so `execute_plan` fails closed with
            // typed `PrRefusalCode::AdminBypassForbidden` and exit code 1.
            admin = true;
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--base" {
            base = Some(take_value(args, &mut i, "--base")?);
        } else if let Some(val) = strip_eq_value(arg, "--base=")? {
            base = Some(val);
        } else if arg == "--merge-method" {
            let val = take_value(args, &mut i, "--merge-method")?;
            merge_method = PrMergeMethod::parse_str(&val)?;
        } else if let Some(val) = strip_eq_value(arg, "--merge-method=")? {
            merge_method = PrMergeMethod::parse_str(&val)?;
        } else if arg == "--locked-branch" {
            locked_branches.push(take_value(args, &mut i, "--locked-branch")?);
        } else if let Some(val) = strip_eq_value(arg, "--locked-branch=")? {
            locked_branches.push(val);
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
        } else if arg == "--expected-head-sha" {
            let val = take_value(args, &mut i, "--expected-head-sha")?;
            let (num, sha) = parse_expected_head_sha(&val)?;
            expected_head_shas.insert(num, sha);
        } else if let Some(val) = strip_eq_value(arg, "--expected-head-sha=")? {
            let (num, sha) = parse_expected_head_sha(&val)?;
            expected_head_shas.insert(num, sha);
        } else if arg == "--rate-limit-delay-ms" {
            let val = take_value(args, &mut i, "--rate-limit-delay-ms")?;
            let ms = val.parse::<u64>().map_err(|_| {
                format!("invalid `--rate-limit-delay-ms` value `{val}`: expected integer >= 0")
            })?;
            rate_limit_delay_ms = Some(ms);
        } else if let Some(val) = strip_eq_value(arg, "--rate-limit-delay-ms=")? {
            let ms = val.parse::<u64>().map_err(|_| {
                format!("invalid `--rate-limit-delay-ms` value `{val}`: expected integer >= 0")
            })?;
            rate_limit_delay_ms = Some(ms);
        } else {
            return Err(format!("unknown option `{arg}` for `waylode pr execute`"));
        }
        i += 1;
    }

    Ok(PrCommand::Execute {
        repo,
        base,
        merge_method,
        delete_branch,
        locked_branches,
        plan_hash,
        approval_receipt,
        approved_by,
        expected_head_shas,
        rate_limit_delay_ms,
        admin,
        json,
    })
}

fn resolve_repo_path(repo: Option<&str>) -> Result<String, String> {
    if let Some(raw) = repo {
        Ok(PathBuf::from(raw).to_string_lossy().to_string())
    } else {
        let cwd = std::env::current_dir()
            .map_err(|e| format!("failed to read current directory: {e}"))?;
        let root = crate::engine::find_git_root(&cwd).ok_or_else(|| {
            "not inside a Git repository; pass `--repo <path>` explicitly".to_string()
        })?;
        Ok(root.to_string_lossy().to_string())
    }
}

fn emit_json<T: serde::Serialize>(value: &T) {
    let mut stdout = std::io::stdout().lock();
    let line = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned());
    let _ = writeln!(stdout, "{line}");
}

fn emit_error(json: bool, sub: &str, err: &str) -> i32 {
    if json {
        let payload = serde_json::json!({ "ok": false, "error": err });
        let _ = writeln!(std::io::stdout().lock(), "{payload}");
    } else {
        let _ = writeln!(std::io::stderr().lock(), "waylode pr {sub}: {err}");
    }
    1
}

/// Executes a parsed `waylode pr` subcommand and returns the process exit code
/// (0 on success, 1 on refusal or runtime error).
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
                Err(e) => return emit_error(json, "sync", &e),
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
                        emit_json(&res);
                    } else {
                        let mut stdout = std::io::stdout().lock();
                        let _ = writeln!(
                            stdout,
                            "Synced {} PR ref(s) from {} (total local refs: {}, offline: {})",
                            res.synced_prs.len(),
                            res.remote,
                            res.total_local_refs,
                            res.offline
                        );
                        for warn in &res.warnings {
                            let _ = writeln!(stdout, "warning: {warn}");
                        }
                    }
                    0
                }
                Err(err) => emit_error(json, "sync", &err.into_message()),
            }
        }
        PrCommand::List {
            repo,
            base,
            locked_branches,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, "list", &e),
            };
            let req = PrListRequest {
                repo_path,
                base_ref: base,
                locked_branches,
            };
            match list_prs(&req) {
                Ok(res) => {
                    if json {
                        emit_json(&res);
                    } else {
                        let mut stdout = std::io::stdout().lock();
                        let _ = writeln!(
                            stdout,
                            "Local PR refs ({} total, base {}):",
                            res.total, res.base_ref
                        );
                        for pr in &res.prs {
                            let stack = pr
                                .stacked_on
                                .map(|p| format!(" [stacked on #{p}]"))
                                .unwrap_or_default();
                            let _ = writeln!(
                                stdout,
                                "  #{} {} ({} files){} - {}",
                                pr.number,
                                &pr.head_sha[..pr.head_sha.len().min(12)],
                                pr.changed_files,
                                stack,
                                pr.title
                            );
                        }
                    }
                    0
                }
                Err(err) => emit_error(json, "list", &err.into_message()),
            }
        }
        PrCommand::Cluster {
            repo,
            base,
            locked_branches,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, "cluster", &e),
            };
            let req = PrClusterRequest {
                repo_path,
                base_ref: base,
                locked_branches,
            };
            match cluster_prs(&req) {
                Ok(res) => {
                    if json {
                        emit_json(&res);
                    } else {
                        let mut stdout = std::io::stdout().lock();
                        let _ = writeln!(
                            stdout,
                            "Clustered {} PR(s) into {} unique cluster(s) ({} exact duplicate(s), {} advisory cluster(s)):",
                            res.total_prs,
                            res.unique_clusters,
                            res.duplicate_count,
                            res.advisory_clusters.len()
                        );
                        for cluster in &res.clusters {
                            let _ = writeln!(
                                stdout,
                                "  canonical #{} ({:?}) duplicates={:?}",
                                cluster.canonical_pr, cluster.match_kind, cluster.duplicate_prs
                            );
                        }
                        for adv in &res.advisory_clusters {
                            let _ = writeln!(
                                stdout,
                                "  advisory ({:?}, {:.2}) canonical #{} related={:?}: {}",
                                adv.match_kind,
                                adv.similarity,
                                adv.canonical_pr,
                                adv.related_prs,
                                adv.reason
                            );
                        }
                    }
                    0
                }
                Err(err) => emit_error(json, "cluster", &err.into_message()),
            }
        }
        PrCommand::Plan {
            repo,
            base,
            merge_method,
            delete_branch,
            locked_branches,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, "plan", &e),
            };
            let req = PrPlanRequest {
                repo_path,
                base_ref: base,
                merge_method,
                delete_branch,
                locked_branches,
            };
            match plan_dry_run(&req) {
                Ok(res) => {
                    if json {
                        emit_json(&res);
                    } else {
                        let mut stdout = std::io::stdout().lock();
                        let _ = writeln!(
                            stdout,
                            "Dry-run plan {} (base {}, {} ready, {} duplicates, {} skipped):",
                            res.plan_hash,
                            res.base_ref,
                            res.ready_to_merge,
                            res.duplicate_closures,
                            res.skipped
                        );
                        for action in &res.actions {
                            let _ = writeln!(
                                stdout,
                                "  {}. PR #{} {:?} - {}",
                                action.order, action.pr_number, action.action, action.reason
                            );
                        }
                    }
                    0
                }
                Err(err) => emit_error(json, "plan", &err.into_message()),
            }
        }
        PrCommand::Execute {
            repo,
            base,
            merge_method,
            delete_branch,
            locked_branches,
            plan_hash,
            approval_receipt,
            approved_by,
            expected_head_shas,
            rate_limit_delay_ms,
            admin,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, "execute", &e),
            };
            let req = PrExecuteRequest {
                repo_path,
                plan_hash,
                approval_receipt,
                approved_by,
                base_ref: base,
                merge_method,
                delete_branch,
                locked_branches,
                expected_head_shas,
                rate_limit_delay_ms,
                admin,
            };
            match execute_plan(&req) {
                Ok(res) => {
                    if json {
                        emit_json(&res);
                    } else if res.ok {
                        let mut stdout = std::io::stdout().lock();
                        let _ = writeln!(
                            stdout,
                            "Executed plan {} ({} executed, {} skipped)",
                            res.plan_hash, res.executed_count, res.skipped_count
                        );
                    } else if let Some(refusal) = &res.refusal {
                        let _ = writeln!(
                            std::io::stderr().lock(),
                            "waylode pr execute: refused ({:?}): {}",
                            refusal.code,
                            refusal.message
                        );
                    } else {
                        let _ = writeln!(
                            std::io::stderr().lock(),
                            "waylode pr execute: execution did not succeed"
                        );
                    }
                    if res.ok {
                        0
                    } else {
                        1
                    }
                }
                Err(err) => emit_error(json, "execute", &err.into_message()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_help_and_empty_args() {
        assert!(matches!(parse(&os(&[])), Ok(PrCommand::Help(_))));
        assert!(matches!(parse(&os(&["--help"])), Ok(PrCommand::Help(_))));
        assert!(matches!(
            parse(&os(&["plan", "-h"])),
            Ok(PrCommand::Help(_))
        ));
    }

    #[test]
    fn parse_sync_flags() {
        let cmd = parse(&os(&[
            "sync",
            "--repo",
            "/tmp/r",
            "--remote=upstream",
            "--pr",
            "12",
            "--pr=34",
            "--offline",
            "--json",
        ]))
        .expect("sync parses");
        assert_eq!(
            cmd,
            PrCommand::Sync {
                repo: Some("/tmp/r".to_string()),
                remote: Some("upstream".to_string()),
                pr_numbers: vec![12, 34],
                offline: true,
                json: true,
            }
        );
    }

    #[test]
    fn parse_list_and_cluster_flags() {
        let list = parse(&os(&[
            "list",
            "--repo=/tmp/r",
            "--base",
            "main",
            "--locked-branch",
            "release",
            "--json",
        ]))
        .expect("list parses");
        assert_eq!(
            list,
            PrCommand::List {
                repo: Some("/tmp/r".to_string()),
                base: Some("main".to_string()),
                locked_branches: vec!["release".to_string()],
                json: true,
            }
        );

        let cluster = parse(&os(&[
            "cluster",
            "--repo",
            "/tmp/r",
            "--base=develop",
            "--locked-branch=main",
        ]))
        .expect("cluster parses");
        assert_eq!(
            cluster,
            PrCommand::Cluster {
                repo: Some("/tmp/r".to_string()),
                base: Some("develop".to_string()),
                locked_branches: vec!["main".to_string()],
                json: false,
            }
        );
    }

    #[test]
    fn parse_plan_and_execute_flags() {
        let plan = parse(&os(&[
            "plan",
            "--repo",
            "/tmp/r",
            "--base",
            "main",
            "--merge-method",
            "rebase",
            "--delete-branch",
            "--locked-branch",
            "stable",
            "--json",
        ]))
        .expect("plan parses");
        assert_eq!(
            plan,
            PrCommand::Plan {
                repo: Some("/tmp/r".to_string()),
                base: Some("main".to_string()),
                merge_method: PrMergeMethod::Rebase,
                delete_branch: true,
                locked_branches: vec!["stable".to_string()],
                json: true,
            }
        );

        let exec = parse(&os(&[
            "execute",
            "--repo",
            "/tmp/r",
            "--plan-hash",
            "abc123",
            "--approval-receipt=rcpt-9999",
            "--approved-by",
            "maintainer",
            "--expected-head-sha",
            "42:deadbeef",
            "--rate-limit-delay-ms",
            "250",
            "--admin",
            "--json",
        ]))
        .expect("execute parses");
        let mut expected_shas = BTreeMap::new();
        expected_shas.insert(42, "deadbeef".to_string());
        assert_eq!(
            exec,
            PrCommand::Execute {
                repo: Some("/tmp/r".to_string()),
                base: None,
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: Vec::new(),
                plan_hash: "abc123".to_string(),
                approval_receipt: "rcpt-9999".to_string(),
                approved_by: Some("maintainer".to_string()),
                expected_head_shas: expected_shas,
                rate_limit_delay_ms: Some(250),
                admin: true,
                json: true,
            }
        );
    }

    #[test]
    fn parse_rejects_invalid_arguments() {
        assert!(parse(&os(&["unknown"])).is_err());
        assert!(parse(&os(&["sync", "--pr", "0"])).is_err());
        assert!(parse(&os(&["sync", "--pr", "abc"])).is_err());
        assert!(parse(&os(&["plan", "--merge-method", "fast-forward"])).is_err());
        assert!(parse(&os(&["execute", "--expected-head-sha", "missing-colon"])).is_err());
        assert!(parse(&os(&["list", "--bogus"])).is_err());
    }
}
