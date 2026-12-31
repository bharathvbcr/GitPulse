// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode proposals list|read|land|drop|sweep`: manage parked ODB conflict
//! proposals under `refs/gitpulse/proposals/` from the unified CLI.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use serde_json::json;

use crate::engine::conflict_service::{
    land_proposal_with_resolutions, LandProposalServiceRequest, ProposalResolutionInput,
};
use crate::engine::git_cli::validate_repo;
use crate::engine::git_reader::compute_default_base;
use crate::engine::git_writer::CommitSessionContext;
use crate::engine::land_proposals::{
    drop_proposal_with_gate, list_proposals_report, proposal_ref_name, read_proposal,
    read_proposal_by_ref, validate_proposal_ref, ProposalSweeper, PROPOSAL_MAX_PER_BRANCH,
    PROPOSAL_SWEEP_TIMEOUT, PROPOSAL_TTL_SECS,
};
use crate::harness::HostRoute;
use crate::ipc_error::CommandError;

use super::resolve_repo_arg;

/// Judged as an agent's own command line, which Manvi does not let move a ref.
const BY_COMMAND_LINE: HostRoute = HostRoute::PersonsOwn(
    "Land or drop proposals in the Waylode app instead, or with the MCP tool \
     waylode_land_proposals.",
);

/// Most bytes read from `--resolutions-file`.
const MAX_RESOLUTIONS_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProposalsOptions {
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub target_branch: Option<String>,
    pub source_oid: Option<String>,
    pub ref_name: Option<String>,
    pub include_blobs: bool,
    pub resolutions_json: Option<String>,
    pub resolutions_file: Option<String>,
    pub tree_oid: Option<String>,
    pub expected_proposal_commit_oid: Option<String>,
    pub expected_target_tip_oid: Option<String>,
    pub resolver: Option<String>,
    pub requested_by: Option<String>,
    pub commit_message: Option<String>,
    pub session_json: Option<String>,
    pub resolver_session_json: Option<String>,
    pub held: bool,
    pub ttl_secs: Option<u64>,
    pub max_per_branch: Option<usize>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalsCommand {
    List(Box<ProposalsOptions>),
    Read(Box<ProposalsOptions>),
    Land(Box<ProposalsOptions>),
    Drop(Box<ProposalsOptions>),
    Sweep(Box<ProposalsOptions>),
    Help,
}

const USAGE: &str = "\
waylode proposals — Inspect, land, drop, or sweep parked ODB conflict proposals

USAGE:
    waylode proposals list [--repo <path>] [--branch <name>] [--json]
    waylode proposals read [--repo <path>] (--ref <ref> | --branch <name> --source-oid <oid>) [--include-blobs] [--json]
    waylode proposals land [--repo <path>] (--ref <ref> | --source-oid <oid>) --target <branch> (--resolutions-json <json> | --resolutions-file <path>) [--session-json <json>] [--resolver-session-json <json>] [--json]
    waylode proposals drop [--repo <path>] (--ref <ref> | --branch <name> --source-oid <oid>) [--json]
    waylode proposals sweep [--repo <path>] [--branch <name>] [--ttl-secs <n>] [--max-per-branch <n>] [--json]

OPTIONS:
    --repo <path>                  Repository path (defaults to current working directory)
    --branch <name>                Branch filter or fallback target branch
    --target, --target-branch <b>  Target branch for `land`
    --ref, --ref-name <ref>        Exact proposal ref under refs/gitpulse/proposals/
    --source-oid <oid>             40-char source commit OID when --ref is omitted
    --include-blobs                Include bounded UTF-8 file contents in `read`
    --resolutions-json <json>      JSON array of per-file resolution objects for `land`
    --resolutions-file <path>      File containing JSON array of per-file resolution objects
    --tree-oid <oid>               Optional expected tree OID check for `land`
    --expected-proposal-oid <oid>  Optional CAS proposal commit OID check for `land`
    --expected-target-tip <oid>    Optional CAS target tip OID check for `land`
    --resolver <name>              Optional Resolver trailer value
    --requested-by <name>          Optional Requested-By trailer value
    --message <text>               Optional commit message subject
    --session-json <json>          Optional CommitSessionContext JSON for originating session
    --resolver-session-json <json> Optional CommitSessionContext JSON for resolver session
    --held                         Mark resolutions as held for manual review
    --ttl-secs <n>                 Proposal TTL seconds for `sweep`
    --max-per-branch <n>           Maximum kept proposals per branch for `sweep`
    --json                         Emit machine-readable JSON
    -h, --help                     Print this help message
";

pub fn parse(args: &[OsString]) -> Result<ProposalsCommand, String> {
    if args.is_empty() {
        return Ok(ProposalsCommand::Help);
    }
    let action = args[0]
        .to_str()
        .ok_or_else(|| "non-UTF-8 argument to `waylode proposals`".to_string())?;
    if matches!(action, "-h" | "--help") {
        return Ok(ProposalsCommand::Help);
    }
    if !matches!(action, "list" | "read" | "land" | "drop" | "sweep") {
        return Err(format!(
            "unknown subcommand `{action}` for `waylode proposals` (expected list, read, land, drop, or sweep)"
        ));
    }

    let mut opts = ProposalsOptions::default();
    let mut i = 1usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode proposals`".to_string())?;
        let next_val = |idx: &mut usize, flag: &str| -> Result<String, String> {
            let val = args
                .get(*idx + 1)
                .and_then(|v| v.to_str())
                .ok_or_else(|| format!("`{flag}` requires a value"))?;
            *idx += 1;
            Ok(val.to_string())
        };
        match arg {
            "-h" | "--help" => return Ok(ProposalsCommand::Help),
            "--json" => opts.json = true,
            "--include-blobs" => opts.include_blobs = true,
            "--held" => opts.held = true,
            "--repo" => opts.repo = Some(next_val(&mut i, "--repo")?),
            _ if arg.starts_with("--repo=") => opts.repo = Some(arg["--repo=".len()..].to_string()),
            "--branch" => opts.branch = Some(next_val(&mut i, "--branch")?),
            "--target" | "--target-branch" => opts.target_branch = Some(next_val(&mut i, arg)?),
            "--source-oid" => opts.source_oid = Some(next_val(&mut i, "--source-oid")?),
            "--ref" | "--ref-name" => opts.ref_name = Some(next_val(&mut i, arg)?),
            "--resolutions-json" => {
                opts.resolutions_json = Some(next_val(&mut i, "--resolutions-json")?)
            }
            "--resolutions-file" => {
                opts.resolutions_file = Some(next_val(&mut i, "--resolutions-file")?)
            }
            "--tree-oid" => opts.tree_oid = Some(next_val(&mut i, "--tree-oid")?),
            "--expected-proposal-oid" => {
                opts.expected_proposal_commit_oid =
                    Some(next_val(&mut i, "--expected-proposal-oid")?)
            }
            "--expected-target-tip" => {
                opts.expected_target_tip_oid = Some(next_val(&mut i, "--expected-target-tip")?)
            }
            "--resolver" => opts.resolver = Some(next_val(&mut i, "--resolver")?),
            "--requested-by" => opts.requested_by = Some(next_val(&mut i, "--requested-by")?),
            "--message" | "--commit-message" => opts.commit_message = Some(next_val(&mut i, arg)?),
            "--session-json" => opts.session_json = Some(next_val(&mut i, "--session-json")?),
            "--resolver-session-json" => {
                opts.resolver_session_json = Some(next_val(&mut i, "--resolver-session-json")?)
            }
            "--ttl-secs" => {
                let raw = next_val(&mut i, "--ttl-secs")?;
                opts.ttl_secs = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("invalid u64 for `--ttl-secs`: {raw:?}"))?,
                );
            }
            "--max-per-branch" => {
                let raw = next_val(&mut i, "--max-per-branch")?;
                opts.max_per_branch = Some(
                    raw.parse::<usize>()
                        .map_err(|_| format!("invalid usize for `--max-per-branch`: {raw:?}"))?,
                );
            }
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode proposals {action}`"
                ));
            }
        }
        i += 1;
    }

    let boxed = Box::new(opts);
    Ok(match action {
        "list" => ProposalsCommand::List(boxed),
        "read" => ProposalsCommand::Read(boxed),
        "land" => ProposalsCommand::Land(boxed),
        "drop" => ProposalsCommand::Drop(boxed),
        "sweep" => ProposalsCommand::Sweep(boxed),
        _ => unreachable!(),
    })
}

pub fn execute_json(cmd: &ProposalsCommand) -> Result<serde_json::Value, String> {
    let opts = match cmd {
        ProposalsCommand::Help => return Ok(json!({ "ok": true, "help": USAGE })),
        ProposalsCommand::List(o)
        | ProposalsCommand::Read(o)
        | ProposalsCommand::Land(o)
        | ProposalsCommand::Drop(o)
        | ProposalsCommand::Sweep(o) => o,
    };
    let repo_path = resolve_repo_arg(opts.repo.as_deref())?;
    crate::repository_trust::require(Path::new(&repo_path)).map_err(CommandError::into_message)?;
    let repo = validate_repo(&repo_path).map_err(CommandError::into_message)?;

    match cmd {
        ProposalsCommand::Help => unreachable!(),
        ProposalsCommand::List(_) => {
            let report = list_proposals_report(&repo, opts.branch.as_deref())
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "action": "list",
                "repo_path": repo_path,
                "proposals": report.proposals,
                "total": report.proposals.len(),
                "malformed_refs": report.skipped,
            }))
        }
        ProposalsCommand::Read(_) => {
            let pkg = if let Some(ref exact_ref) = opts.ref_name {
                read_proposal_by_ref(&repo, exact_ref).map_err(CommandError::into_message)?
            } else {
                let b = opts.branch.as_deref().ok_or(
                    "`proposals read` requires `--ref` or both `--branch` and `--source-oid`",
                )?;
                let oid = opts.source_oid.as_deref().ok_or(
                    "`proposals read` requires `--ref` or both `--branch` and `--source-oid`",
                )?;
                read_proposal(&repo, b, oid).map_err(CommandError::into_message)?
            };
            let proposal_json = pkg.map(|p| {
                let files: Vec<serde_json::Value> = p
                    .files
                    .iter()
                    .map(|f| {
                        let mut entry = json!({
                            "path": f.path,
                            "mode": f.mode,
                            "blob_oid": f.blob_oid,
                            "size_bytes": f.bytes.len(),
                        });
                        if opts.include_blobs {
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
                "repo_path": repo_path,
                "proposal": proposal_json,
            }))
        }
        ProposalsCommand::Drop(_) => {
            let exact_ref = if let Some(ref r) = opts.ref_name {
                validate_proposal_ref(r).map_err(CommandError::into_message)?;
                r.clone()
            } else {
                let b = opts.branch.as_deref().ok_or(
                    "`proposals drop` requires `--ref` or both `--branch` and `--source-oid`",
                )?;
                let oid = opts.source_oid.as_deref().ok_or(
                    "`proposals drop` requires `--ref` or both `--branch` and `--source-oid`",
                )?;
                proposal_ref_name(b, oid).map_err(CommandError::into_message)?
            };
            let dropped = drop_proposal_with_gate(&repo, &exact_ref, &mut |argv| {
                BY_COMMAND_LINE
                    .guard(&repo_path, argv)
                    .map(drop)
                    .map_err(CommandError::plain)
            })
            .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "action": "drop",
                "repo_path": repo_path,
                "ref_name": exact_ref,
                "dropped": dropped,
            }))
        }
        ProposalsCommand::Land(_) => {
            let target_branch = opts
                .target_branch
                .as_deref()
                .or(opts.branch.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("`proposals land` requires `--target` (or `--branch`)")?
                .to_string();
            let exact_ref = if let Some(ref r) = opts.ref_name {
                validate_proposal_ref(r).map_err(CommandError::into_message)?;
                r.clone()
            } else {
                let oid = opts
                    .source_oid
                    .as_deref()
                    .ok_or("`proposals land` requires `--ref` or `--source-oid`")?;
                proposal_ref_name(&target_branch, oid).map_err(CommandError::into_message)?
            };
            let raw_resolutions = match (&opts.resolutions_json, &opts.resolutions_file) {
                (Some(raw), None) => raw.clone(),
                (None, Some(path)) => read_resolutions(path)
                    .map_err(|e| format!("failed to read `--resolutions-file` {path:?}: {e}"))?,
                (Some(_), Some(_)) => {
                    return Err(
                        "pass only one of `--resolutions-json` or `--resolutions-file`".into(),
                    );
                }
                (None, None) => {
                    return Err(
                        "`proposals land` requires `--resolutions-json` or `--resolutions-file`"
                            .into(),
                    );
                }
            };
            let resolutions: Vec<ProposalResolutionInput> = serde_json::from_str(&raw_resolutions)
                .map_err(|e| format!("invalid resolutions JSON: {e}"))?;
            let session: Option<CommitSessionContext> = match &opts.session_json {
                Some(raw) => Some(
                    serde_json::from_str(raw)
                        .map_err(|e| format!("invalid `--session-json`: {e}"))?,
                ),
                None => None,
            };
            let resolver_session: Option<CommitSessionContext> = match &opts.resolver_session_json {
                Some(raw) => Some(
                    serde_json::from_str(raw)
                        .map_err(|e| format!("invalid `--resolver-session-json`: {e}"))?,
                ),
                None => None,
            };
            let request = LandProposalServiceRequest {
                repo_path: repo_path.clone(),
                proposal_ref: exact_ref,
                target_branch,
                expected_proposal_commit_oid: opts.expected_proposal_commit_oid.clone(),
                expected_target_tip_oid: opts.expected_target_tip_oid.clone(),
                tree_oid: opts.tree_oid.clone(),
                resolutions,
                held: opts.held,
                resolver: opts.resolver.clone(),
                default_resolver: "waylode-cli".to_string(),
                requested_by: opts.requested_by.clone(),
                default_requested_by: "cli".to_string(),
                commit_message: opts.commit_message.clone(),
                session,
                resolver_session,
            };
            let outcome = land_proposal_with_resolutions(request, BY_COMMAND_LINE)
                .map_err(|refusal| refusal.to_string())?;
            Ok(json!({
                "ok": true,
                "action": "land",
                "repo_path": repo_path,
                "landed": outcome,
            }))
        }
        ProposalsCommand::Sweep(_) => {
            let target_branch = match opts.branch.clone() {
                Some(b) => b,
                // A read that failed is no answer: `main` could be another branch than the default.
                None => compute_default_base(&repo)
                    .checked()
                    .map_err(|e| {
                        format!(
                            "The default branch could not be read, so nothing was swept: {}",
                            e.message()
                        )
                    })?
                    .base
                    .map(|(name, _)| name)
                    .ok_or("No default branch could be found; name one with `--branch`")?,
            };
            let sweeper = ProposalSweeper::new(
                Duration::from_secs(opts.ttl_secs.unwrap_or(PROPOSAL_TTL_SECS)),
                opts.max_per_branch.unwrap_or(PROPOSAL_MAX_PER_BRANCH),
                PROPOSAL_SWEEP_TIMEOUT,
            );
            let report = sweeper
                .sweep_branch_with_gate(&repo, &target_branch, &mut |argv| {
                    BY_COMMAND_LINE
                        .guard(&repo_path, argv)
                        .map(drop)
                        .map_err(CommandError::plain)
                })
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "action": "sweep",
                "repo_path": repo_path,
                "branch": target_branch,
                "report": report,
            }))
        }
    }
}

pub fn run(cmd: ProposalsCommand) -> i32 {
    if matches!(cmd, ProposalsCommand::Help) {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(USAGE.as_bytes()).and_then(|()| out.flush());
        return 0;
    }
    let json_mode = match &cmd {
        ProposalsCommand::List(o)
        | ProposalsCommand::Read(o)
        | ProposalsCommand::Land(o)
        | ProposalsCommand::Drop(o)
        | ProposalsCommand::Sweep(o) => o.json,
        ProposalsCommand::Help => false,
    };
    match execute_json(&cmd) {
        Ok(payload) => {
            let mut out = std::io::stdout().lock();
            if json_mode {
                let _ = writeln!(out, "{payload}");
            } else {
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
                );
            }
            0
        }
        Err(err) => {
            if json_mode {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{}", json!({ "ok": false, "error": err }));
            } else {
                let mut err_out = std::io::stderr().lock();
                let _ = writeln!(err_out, "error: {err}");
            }
            1
        }
    }
}

fn read_resolutions(path: &str) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(MAX_RESOLUTIONS_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_RESOLUTIONS_BYTES {
        return Err(std::io::Error::other(format!(
            "it is larger than {MAX_RESOLUTIONS_BYTES} bytes"
        )));
    }
    Ok(text)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::engine::land_proposals::{
        create_proposal, CreateProposalRequest, ProposedFileInput,
    };
    use crate::harness::host_route::tests::sent::{
        recorder, recorder_unless, HOST_ACTION, NOT_AN_AGENTS,
    };
    use crate::harness::sidecar::{bind_test_binary, test_serial};

    #[test]
    fn a_sweep_is_judged_like_a_drop() {
        let repo = crate::test_support::git_repo();
        let first = ["commit", "-q", "--allow-empty", "-m", "first"];
        crate::test_support::git_in(repo.path(), &first);
        let head = crate::engine::git_cli::git_text(repo.path(), &["rev-parse", "HEAD"]).unwrap();
        let head = head.trim().to_string();
        let parked = create_proposal(
            repo.path(),
            &CreateProposalRequest {
                branch: "main".into(),
                tip_oid: head.clone(),
                source_commit_oid: head,
                resolver: "test".into(),
                requested_by: "test".into(),
                files: vec![ProposedFileInput {
                    path: "a.txt".into(),
                    mode: "100644".into(),
                    bytes: b"a\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .unwrap();
        let sweep = || {
            execute_json(&ProposalsCommand::Sweep(Box::new(ProposalsOptions {
                repo: Some(repo.path().to_str().unwrap().into()),
                branch: Some("main".into()),
                max_per_branch: Some(0),
                ..Default::default()
            })))
        };
        let held = || {
            read_proposal_by_ref(repo.path(), &parked.ref_name)
                .unwrap()
                .is_some()
        };

        let serial = test_serial();
        let refusing = tempfile::tempdir().unwrap();
        let binary = bind_test_binary(
            &serial,
            recorder_unless(refusing.path(), HOST_ACTION, "update-ref", NOT_AN_AGENTS),
        );
        let why = sweep().expect_err("deleted past the gate");
        assert!(why.contains("waylode_land_proposals"), "{why}");
        assert!(held());
        drop(binary);

        let allowing = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(&serial, recorder(allowing.path(), HOST_ACTION));
        assert_eq!(sweep().unwrap()["report"]["deleted_excess"], 1);
        assert!(!held());
    }
}
