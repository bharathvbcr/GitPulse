// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode conflict preview|apply`: local-first deterministic Tier 1 / Tier 2
//! working-tree conflict resolution from the unified CLI.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::Path;

use serde_json::json;

use crate::engine::conflict_service::{
    auto_resolve_conflicts_with_gate, AutoResolveAllRequest, AutoResolveBatchFileInput,
};
use crate::harness::HostRoute;
use crate::ipc_error::CommandError;

use super::resolve_repo_arg;

/// Judged as an agent's own command line, which Manvi does not let write to the
/// index past `git add`.
const BY_COMMAND_LINE: HostRoute = HostRoute::PersonsOwn(
    "Settle the conflicts in the Waylode app instead, or with the MCP tool \
     waylode_resolve_conflicts.",
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictCommand {
    Preview {
        repo: Option<String>,
        file: Option<String>,
        json: bool,
    },
    Apply {
        repo: Option<String>,
        file: Option<String>,
        expected_revisions: Vec<(String, String)>,
        revisions_json: Option<String>,
        json: bool,
    },
    Help,
}

const USAGE: &str = "\
waylode conflict — Preview or apply deterministic Tier 1 / Tier 2 conflict resolution

USAGE:
    waylode conflict preview [--repo <path>] [--file <path>] [--json]
    waylode conflict apply [--repo <path>] [--file <path>] (--revisions-json <json> | --revision <path=rev>...) [--json]

SUBCOMMANDS:
    preview              Evaluate conflicted files without modifying the working tree or index
    apply                Write and stage verified marker-free resolutions under revision and policy checks

OPTIONS:
    --repo <path>              Repository path (defaults to current working directory)
    --file <path>              Target a single repo-relative conflicted file
    --revisions-json <json>    JSON array of {\"file_path\":...,\"revision\":...} tokens from preview
    --revision <path=rev>      Repeatable file_path=revision token from preview
    --json                     Emit machine-readable JSON
    -h, --help                 Print this help message
";

pub fn parse(args: &[OsString]) -> Result<ConflictCommand, String> {
    if args.is_empty() {
        return Ok(ConflictCommand::Help);
    }
    let first = args[0]
        .to_str()
        .ok_or_else(|| "non-UTF-8 argument to `waylode conflict`".to_string())?;
    match first {
        "-h" | "--help" => return Ok(ConflictCommand::Help),
        "preview" | "apply" => {}
        other => {
            return Err(format!(
                "unknown subcommand `{other}` for `waylode conflict` (expected `preview` or `apply`)"
            ));
        }
    }

    let is_apply = first == "apply";
    let mut repo: Option<String> = None;
    let mut file: Option<String> = None;
    let mut revisions_json: Option<String> = None;
    let mut expected_revisions: Vec<(String, String)> = Vec::new();
    let mut json = false;

    let mut i = 1usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode conflict`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(ConflictCommand::Help),
            "--json" => json = true,
            "--repo" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--repo` requires a path argument".to_string())?;
                repo = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--repo=") => {
                let val = &arg["--repo=".len()..];
                if val.is_empty() {
                    return Err("`--repo=` requires a non-empty path".to_string());
                }
                repo = Some(val.to_string());
            }
            "--file" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--file` requires a path argument".to_string())?;
                file = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--file=") => {
                let val = &arg["--file=".len()..];
                if val.is_empty() {
                    return Err("`--file=` requires a non-empty path".to_string());
                }
                file = Some(val.to_string());
            }
            "--revisions-json" if is_apply => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--revisions-json` requires a JSON argument".to_string())?;
                revisions_json = Some(val.to_string());
                i += 1;
            }
            "--revision" if is_apply => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--revision` requires `<path>=<revision>`".to_string())?;
                let (p, rev) = val
                    .split_once('=')
                    .ok_or_else(|| "`--revision` expects `<path>=<revision>`".to_string())?;
                if p.trim().is_empty() || rev.trim().is_empty() {
                    return Err("`--revision` requires non-empty path and revision".to_string());
                }
                expected_revisions.push((p.to_string(), rev.to_string()));
                i += 1;
            }
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode conflict {first}`"
                ));
            }
        }
        i += 1;
    }

    if is_apply {
        Ok(ConflictCommand::Apply {
            repo,
            file,
            expected_revisions,
            revisions_json,
            json,
        })
    } else {
        Ok(ConflictCommand::Preview { repo, file, json })
    }
}

pub fn execute_json(cmd: &ConflictCommand) -> Result<serde_json::Value, String> {
    let (repo, file, apply) = match cmd {
        ConflictCommand::Help => return Ok(json!({ "ok": true, "help": USAGE })),
        ConflictCommand::Preview { repo, file, .. } => (repo, file, false),
        ConflictCommand::Apply { repo, file, .. } => (repo, file, true),
    };
    let mut seen = Vec::new();
    if let ConflictCommand::Apply {
        expected_revisions,
        revisions_json,
        ..
    } = cmd
    {
        seen.extend(
            expected_revisions
                .iter()
                .map(|(path, revision)| AutoResolveBatchFileInput {
                    file_path: path.clone(),
                    revision: revision.clone(),
                }),
        );
        if let Some(raw) = revisions_json {
            let more: Vec<AutoResolveBatchFileInput> = serde_json::from_str(raw)
                .map_err(|e| format!("invalid `--revisions-json`: {e}"))?;
            seen.extend(more);
        }
    }
    let repo_path = resolve_repo_arg(repo.as_deref())?;
    crate::repository_trust::require(Path::new(&repo_path)).map_err(CommandError::into_message)?;
    auto_resolve_conflicts_with_gate(
        &repo_path,
        &AutoResolveAllRequest {
            apply,
            expected_revisions: seen,
        },
        file.as_deref(),
        |f, op| crate::harness::guard_file(&repo_path, f, op),
        |argv| BY_COMMAND_LINE.guard(&repo_path, argv),
    )
    .map_err(CommandError::into_message)?
    .to_answer(&repo_path)
}

pub fn run(cmd: ConflictCommand) -> i32 {
    if matches!(cmd, ConflictCommand::Help) {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(USAGE.as_bytes()).and_then(|()| out.flush());
        return 0;
    }
    let json_mode = match &cmd {
        ConflictCommand::Preview { json, .. } | ConflictCommand::Apply { json, .. } => *json,
        ConflictCommand::Help => false,
    };
    match execute_json(&cmd) {
        Ok(payload) => {
            let ok = payload.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            if json_mode {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{payload}");
            } else {
                let mut out = std::io::stdout().lock();
                let total = payload["total_conflicted"].as_u64().unwrap_or(0);
                let resolved = payload["resolved_count"].as_u64().unwrap_or(0);
                let applied = payload["applied_count"].as_u64().unwrap_or(0);
                let unresolved = payload["unresolved_count"].as_u64().unwrap_or(0);
                let _ = writeln!(
                    out,
                    "conflicted={total} resolved={resolved} applied={applied} unresolved={unresolved}"
                );
                for file in payload["files"].as_array().into_iter().flatten() {
                    let path = file["file_path"].as_str().unwrap_or("?");
                    let state = if file["staged"] == true {
                        "settled and staged"
                    } else if file["resolved"] == true {
                        "a rule settles it"
                    } else {
                        "left"
                    };
                    let detail = file["reason"].as_str().or(file["tier"].as_str());
                    let _ = writeln!(out, "  {path}: {state} ({})", detail.unwrap_or("-"));
                    if let Some(revision) = file["revision"].as_str().filter(|r| !r.is_empty()) {
                        let _ = writeln!(out, "    revision: {revision}");
                    }
                }
                if let Some(err) = payload["stopped_on_error"].as_str() {
                    let _ = writeln!(out, "error: {err}");
                }
            }
            if ok {
                0
            } else {
                1
            }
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
