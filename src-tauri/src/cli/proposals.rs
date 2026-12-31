// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless `waylode proposals` CLI subcommand.
//!
//! Backs:
//! - `waylode proposals list [--repo <path>] [--branch <name>] [--json]`
//! - `waylode proposals read [--repo <path>] (--ref <ref> | --branch <name> --source-oid <oid>) [--include-blobs] [--json]`
//! - `waylode proposals land [--repo <path>] (--ref <ref> | --branch <name> --source-oid <oid>) (--resolutions-json <json> | --resolutions-file <path>) [options] [--json]`
//! - `waylode proposals drop [--repo <path>] (--ref <ref> | --branch <name> --source-oid <oid>) [--json]`
//! - `waylode proposals sweep [--repo <path>] [--branch <name>] [--ttl-secs <n>] [--max-per-branch <n>] [--json]`

use crate::engine::conflict_service::{
    land_proposal_headless, HeadlessProposalLandRequest, ProposalFileResolutionSpec,
};
use crate::engine::git_reader::compute_default_base;
use crate::engine::git_writer::CommitSessionContext;
use crate::engine::land_proposals::{
    self as lp, ProposalSweeper, PROPOSAL_MAX_PER_BRANCH, PROPOSAL_SWEEP_TIMEOUT, PROPOSAL_TTL_SECS,
};
use crate::engine::worktree::resolve_worktree_family;
use crate::ipc_error::CommandError;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

pub const PROPOSALS_USAGE: &str = "\
waylode proposals — List, read, land, drop, or sweep persisted ODB conflict proposals

USAGE:
    waylode proposals list [--repo <path>] [--branch <name>] [--json]
    waylode proposals read [--repo <path>] (--ref <ref> | --branch <name> --source-oid <oid>) [--include-blobs] [--json]
    waylode proposals land [--repo <path>] (--ref <ref> | --branch <name> --source-oid <oid>) (--resolutions-json <json> | --resolutions-file <path>) [options] [--json]
    waylode proposals drop [--repo <path>] (--ref <ref> | --branch <name> --source-oid <oid>) [--json]
    waylode proposals sweep [--repo <path>] [--branch <name>] [--ttl-secs <n>] [--max-per-branch <n>] [--json]

OPTIONS:
    --repo <path>                        Repository checkout path (defaults to current working directory)
    --branch <name>                      Target branch name
    --ref <refname>                      Exact refs/gitpulse/proposals/... ref
    --source-oid <oid>                   Source commit OID paired with --branch
    --include-blobs                      Include UTF-8 blob previews up to 32 KiB (for read)
    --resolutions-json <json>            JSON array of per-file ProposalFileResolutionSpec (for land)
    --resolutions-file <path>            Path to JSON file of per-file ProposalFileResolutionSpec (for land)
    --target-branch <name>               Target branch override (for land)
    --expected-proposal-commit-oid <oid> Optimistic proposal commit OID check (for land)
    --expected-target-tip-oid <oid>      Optimistic target tip OID check (for land)
    --tree-oid <oid>                     Expected resolved tree OID check (for land)
    --held                               Mark files as held for manual review (for land)
    --resolver <name>                    Resolver attribution identifier (for land)
    --requested-by <name>                Requester attribution identifier (for land)
    --message <msg>                      Explicit commit message (for land)
    --session-json <json>                JSON CommitSessionContext for author session trailers (for land)
    --resolver-session-json <json>       JSON CommitSessionContext for resolver session trailers (for land)
    --ttl-secs <n>                       Retention TTL in seconds (for sweep)
    --max-per-branch <n>                 Max retained proposals per branch (for sweep)
    --json                               Emit machine-readable JSON
    -h, --help                           Print this help message
";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProposalsArgs {
    pub repo: Option<String>,
    pub action: String,
    pub branch: Option<String>,
    pub ref_name: Option<String>,
    pub source_oid: Option<String>,
    pub include_blobs: bool,
    pub resolutions_json: Option<String>,
    pub resolutions_file: Option<String>,
    pub target_branch: Option<String>,
    pub expected_proposal_commit_oid: Option<String>,
    pub expected_target_tip_oid: Option<String>,
    pub tree_oid: Option<String>,
    pub held: bool,
    pub resolver: Option<String>,
    pub requested_by: Option<String>,
    pub message: Option<String>,
    pub session_json: Option<String>,
    pub resolver_session_json: Option<String>,
    pub ttl_secs: Option<u64>,
    pub max_per_branch: Option<usize>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalsCommand {
    Run(Box<ProposalsArgs>),
    Help,
}

fn take_val(args: &[OsString], i: &mut usize, flag: &str) -> Result<String, String> {
    let val = args
        .get(*i + 1)
        .and_then(|v| v.to_str())
        .ok_or_else(|| format!("`{flag}` requires a value"))?;
    *i += 1;
    Ok(val.to_string())
}

pub fn parse(args: &[OsString]) -> Result<ProposalsCommand, String> {
    if args.is_empty() {
        return Ok(ProposalsCommand::Help);
    }
    let mut parsed = ProposalsArgs::default();
    let mut action: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode proposals`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(ProposalsCommand::Help),
            "list" | "read" | "land" | "drop" | "sweep" if action.is_none() => {
                action = Some(arg.to_string());
            }
            "--action" => action = Some(take_val(args, &mut i, "--action")?),
            "--repo" => parsed.repo = Some(take_val(args, &mut i, "--repo")?),
            _ if arg.starts_with("--repo=") => {
                parsed.repo = Some(arg["--repo=".len()..].to_string())
            }
            "--branch" => parsed.branch = Some(take_val(args, &mut i, "--branch")?),
            "--ref" => parsed.ref_name = Some(take_val(args, &mut i, "--ref")?),
            "--source-oid" => parsed.source_oid = Some(take_val(args, &mut i, "--source-oid")?),
            "--include-blobs" => parsed.include_blobs = true,
            "--resolutions-json" => {
                parsed.resolutions_json = Some(take_val(args, &mut i, "--resolutions-json")?)
            }
            "--resolutions-file" => {
                parsed.resolutions_file = Some(take_val(args, &mut i, "--resolutions-file")?)
            }
            "--target-branch" => {
                parsed.target_branch = Some(take_val(args, &mut i, "--target-branch")?)
            }
            "--expected-proposal-commit-oid" => {
                parsed.expected_proposal_commit_oid =
                    Some(take_val(args, &mut i, "--expected-proposal-commit-oid")?)
            }
            "--expected-target-tip-oid" => {
                parsed.expected_target_tip_oid =
                    Some(take_val(args, &mut i, "--expected-target-tip-oid")?)
            }
            "--tree-oid" => parsed.tree_oid = Some(take_val(args, &mut i, "--tree-oid")?),
            "--held" => parsed.held = true,
            "--resolver" => parsed.resolver = Some(take_val(args, &mut i, "--resolver")?),
            "--requested-by" => {
                parsed.requested_by = Some(take_val(args, &mut i, "--requested-by")?)
            }
            "--message" => parsed.message = Some(take_val(args, &mut i, "--message")?),
            "--session-json" => {
                parsed.session_json = Some(take_val(args, &mut i, "--session-json")?)
            }
            "--resolver-session-json" => {
                parsed.resolver_session_json =
                    Some(take_val(args, &mut i, "--resolver-session-json")?)
            }
            "--ttl-secs" => {
                let raw = take_val(args, &mut i, "--ttl-secs")?;
                parsed.ttl_secs = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("invalid u64 for --ttl-secs: {raw:?}"))?,
                );
            }
            "--max-per-branch" => {
                let raw = take_val(args, &mut i, "--max-per-branch")?;
                parsed.max_per_branch = Some(
                    raw.parse::<usize>()
                        .map_err(|_| format!("invalid usize for --max-per-branch: {raw:?}"))?,
                );
            }
            "--json" => parsed.json = true,
            other => return Err(format!("unknown option `{other}` for `waylode proposals`")),
        }
        i += 1;
    }

    let act = action.ok_or_else(|| {
        "`waylode proposals` requires an action: list, read, land, drop, or sweep".to_string()
    })?;
    let normalized = act.trim().to_ascii_lowercase();
    if !matches!(
        normalized.as_str(),
        "list" | "read" | "land" | "drop" | "sweep"
    ) {
        return Err(format!(
            "unknown proposals action {act:?} (expected list, read, land, drop, or sweep)"
        ));
    }
    parsed.action = normalized;
    Ok(ProposalsCommand::Run(Box::new(parsed)))
}

fn resolve_repo_path(repo: Option<&str>) -> Result<String, String> {
    if let Some(path) = repo {
        return Ok(path.to_string());
    }
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .map_err(|e| format!("failed to determine current directory: {e}"))
}

fn resolve_proposal_ref(
    ref_name: Option<&str>,
    branch: Option<&str>,
    source_oid: Option<&str>,
    action: &str,
) -> Result<String, String> {
    if let Some(r) = ref_name {
        return Ok(r.to_string());
    }
    let b = branch.ok_or_else(|| {
        format!("proposals {action} requires --ref or both --branch and --source-oid")
    })?;
    let oid = source_oid.ok_or_else(|| {
        format!("proposals {action} requires --ref or both --branch and --source-oid")
    })?;
    lp::proposal_ref_name(b, oid).map_err(CommandError::into_message)
}

pub fn run(cmd: ProposalsCommand) -> i32 {
    match cmd {
        ProposalsCommand::Help => {
            let mut out = std::io::stdout().lock();
            let _ = out
                .write_all(PROPOSALS_USAGE.as_bytes())
                .and_then(|()| out.flush());
            0
        }
        ProposalsCommand::Run(args) => {
            let json_mode = args.json;
            match execute_proposals(*args) {
                Ok(payload) => {
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(
                        out,
                        "{}",
                        serde_json::to_string_pretty(&payload).unwrap_or_default()
                    );
                    0
                }
                Err((code, msg)) => {
                    if json_mode {
                        let mut out = std::io::stdout().lock();
                        let _ = writeln!(out, "{}", json!({ "ok": false, "error": msg }));
                    } else {
                        let _ = writeln!(std::io::stderr().lock(), "error: {msg}");
                    }
                    code
                }
            }
        }
    }
}

fn execute_proposals(args: ProposalsArgs) -> Result<Value, (i32, String)> {
    let repo_path = resolve_repo_path(args.repo.as_deref()).map_err(|e| (2, e))?;
    crate::repository_trust::require(Path::new(&repo_path)).map_err(|e| (2, e.into_message()))?;
    let family =
        resolve_worktree_family(&repo_path, &repo_path).map_err(|e| (1, e.into_message()))?;
    let anchor = family.anchor;

    match args.action.as_str() {
        "list" => {
            let report = lp::list_proposals_report(&anchor, args.branch.as_deref())
                .map_err(|e| (1, e.into_message()))?;
            Ok(json!({
                "ok": true,
                "action": "list",
                "branch": args.branch,
                "proposals": report.proposals,
                "skipped": report.skipped,
            }))
        }
        "read" => {
            let pkg = if let Some(ref r) = args.ref_name {
                lp::read_proposal_by_ref(&anchor, r).map_err(|e| (1, e.into_message()))?
            } else {
                let b = args.branch.as_deref().ok_or_else(|| {
                    (
                        2,
                        "proposals read requires --ref or both --branch and --source-oid"
                            .to_string(),
                    )
                })?;
                let oid = args.source_oid.as_deref().ok_or_else(|| {
                    (
                        2,
                        "proposals read requires --ref or both --branch and --source-oid"
                            .to_string(),
                    )
                })?;
                lp::read_proposal(&anchor, b, oid).map_err(|e| (1, e.into_message()))?
            };
            let proposal_json = pkg.map(|p| {
                let files: Vec<Value> = p
                    .files
                    .iter()
                    .map(|f| {
                        let mut entry = json!({
                            "path": f.path,
                            "mode": f.mode,
                            "blob_oid": f.blob_oid,
                            "size_bytes": f.bytes.len(),
                        });
                        if args.include_blobs {
                            const BLOB_PREVIEW_CAP: usize = 32 * 1024;
                            let truncated = f.bytes.len() > BLOB_PREVIEW_CAP;
                            let slice = &f.bytes[..f.bytes.len().min(BLOB_PREVIEW_CAP)];
                            entry["content"] = json!(String::from_utf8_lossy(slice));
                            entry["truncated"] = json!(truncated);
                        }
                        entry
                    })
                    .collect();
                json!({
                    "summary": p.summary,
                    "files": files,
                })
            });
            Ok(json!({
                "ok": true,
                "action": "read",
                "proposal": proposal_json,
            }))
        }
        "drop" => {
            let prop_ref = resolve_proposal_ref(
                args.ref_name.as_deref(),
                args.branch.as_deref(),
                args.source_oid.as_deref(),
                "drop",
            )
            .map_err(|e| (2, e))?;
            crate::harness::guard_command(&repo_path, &["git", "update-ref", "-d", &prop_ref])
                .map_err(|e| (1, e))?;
            let dropped =
                lp::drop_proposal_by_ref(&anchor, &prop_ref).map_err(|e| (1, e.into_message()))?;
            Ok(json!({
                "ok": true,
                "action": "drop",
                "ref_name": prop_ref,
                "dropped": dropped,
            }))
        }
        "land" => {
            let prop_ref = resolve_proposal_ref(
                args.ref_name.as_deref(),
                args.branch.as_deref(),
                args.source_oid.as_deref(),
                "land",
            )
            .map_err(|e| (2, e))?;
            let pkg = lp::read_proposal_by_ref(&anchor, &prop_ref)
                .map_err(|e| (1, e.into_message()))?
                .ok_or_else(|| (1, format!("proposal ref {prop_ref} does not exist")))?;
            let resolved_target = args.target_branch.or(args.branch).unwrap_or_else(|| {
                compute_default_base(&anchor)
                    .checked()
                    .ok()
                    .and_then(|d| d.base.map(|(n, _)| n))
                    .unwrap_or_else(|| "main".to_string())
            });
            let ref_arg = format!("refs/heads/{resolved_target}");
            crate::harness::guard_command(
                &repo_path,
                &[
                    "git",
                    "update-ref",
                    &ref_arg,
                    &pkg.summary.source_commit_oid,
                ],
            )
            .map_err(|e| (1, e))?;

            let raw_resolutions = match (args.resolutions_json, args.resolutions_file) {
                (Some(_), Some(_)) => {
                    return Err((
                        2,
                        "specify at most one of --resolutions-json or --resolutions-file"
                            .to_string(),
                    ));
                }
                (Some(s), None) => s,
                (None, Some(path)) => std::fs::read_to_string(&path).map_err(|e| {
                    (
                        1,
                        format!("failed to read --resolutions-file {path:?}: {e}"),
                    )
                })?,
                (None, None) => {
                    return Err((
                        2,
                        "proposals land requires --resolutions-json or --resolutions-file"
                            .to_string(),
                    ));
                }
            };
            let resolutions: Vec<ProposalFileResolutionSpec> =
                serde_json::from_str(&raw_resolutions)
                    .map_err(|e| (2, format!("invalid resolutions JSON: {e}")))?;
            let session: Option<CommitSessionContext> = match args.session_json {
                Some(raw) => Some(
                    serde_json::from_str(&raw)
                        .map_err(|e| (2, format!("invalid --session-json: {e}")))?,
                ),
                None => None,
            };
            let resolver_session: Option<CommitSessionContext> = match args.resolver_session_json {
                Some(raw) => Some(
                    serde_json::from_str(&raw)
                        .map_err(|e| (2, format!("invalid --resolver-session-json: {e}")))?,
                ),
                None => None,
            };

            let outcome = land_proposal_headless(HeadlessProposalLandRequest {
                repo_path: anchor.to_string_lossy().to_string(),
                proposal_ref: prop_ref.clone(),
                target_branch: resolved_target.clone(),
                expected_proposal_commit_oid: args.expected_proposal_commit_oid,
                expected_target_tip_oid: args.expected_target_tip_oid,
                tree_oid: args.tree_oid,
                resolutions,
                held: args.held,
                resolver: args.resolver,
                default_resolver: "waylode-cli",
                requested_by: args.requested_by,
                default_requested_by: "waylode-cli",
                commit_message: args.message,
                session,
                resolver_session,
            })
            .map_err(|e| (1, e.to_string()))?;

            Ok(json!({
                "ok": true,
                "action": "land",
                "ref_name": prop_ref,
                "target_branch": resolved_target,
                "outcome": outcome,
            }))
        }
        "sweep" => {
            let target_branch = match args.branch {
                Some(b) => b,
                None => compute_default_base(&anchor)
                    .checked()
                    .ok()
                    .and_then(|d| d.base.map(|(n, _)| n))
                    .unwrap_or_else(|| "main".to_string()),
            };
            let sweeper = ProposalSweeper::new(
                Duration::from_secs(args.ttl_secs.unwrap_or(PROPOSAL_TTL_SECS)),
                args.max_per_branch.unwrap_or(PROPOSAL_MAX_PER_BRANCH),
                PROPOSAL_SWEEP_TIMEOUT,
            );
            let report = sweeper
                .sweep_branch(&anchor, &target_branch)
                .map_err(|e| (1, e.into_message()))?;
            Ok(json!({
                "ok": true,
                "action": "sweep",
                "branch": target_branch,
                "report": report,
            }))
        }
        other => Err((2, format!("unknown proposals action {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_proposals_actions_and_flags() {
        assert_eq!(parse(&os(&[])).unwrap(), ProposalsCommand::Help);
        assert_eq!(
            parse(&os(&[
                "read",
                "--repo",
                "/tmp/r",
                "--ref",
                "refs/gitpulse/proposals/abc/def",
                "--include-blobs",
                "--json"
            ]))
            .unwrap(),
            ProposalsCommand::Run(Box::new(ProposalsArgs {
                repo: Some("/tmp/r".into()),
                action: "read".into(),
                ref_name: Some("refs/gitpulse/proposals/abc/def".into()),
                include_blobs: true,
                json: true,
                ..Default::default()
            }))
        );
        assert_eq!(
            parse(&os(&[
                "land",
                "--repo=/tmp/r",
                "--ref",
                "refs/gitpulse/proposals/abc/def",
                "--resolutions-json",
                "[]",
                "--session-json",
                "{\"session_id\":\"s1\",\"actor_kind\":\"agent\"}",
                "--json"
            ]))
            .unwrap(),
            ProposalsCommand::Run(Box::new(ProposalsArgs {
                repo: Some("/tmp/r".into()),
                action: "land".into(),
                ref_name: Some("refs/gitpulse/proposals/abc/def".into()),
                resolutions_json: Some("[]".into()),
                session_json: Some("{\"session_id\":\"s1\",\"actor_kind\":\"agent\"}".into()),
                json: true,
                ..Default::default()
            }))
        );
        assert_eq!(
            parse(&os(&["drop", "--ref", "refs/gitpulse/proposals/abc/def"])).unwrap(),
            ProposalsCommand::Run(Box::new(ProposalsArgs {
                action: "drop".into(),
                ref_name: Some("refs/gitpulse/proposals/abc/def".into()),
                ..Default::default()
            }))
        );
        assert!(parse(&os(&["bogus"])).is_err());
    }
}
