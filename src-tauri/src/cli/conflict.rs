// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless `waylode conflict` CLI subcommand.
//!
//! Backs:
//! - `waylode conflict preview [--repo <path>] [--json]`
//! - `waylode conflict resolve [--repo <path>] [--apply] [--expected-revisions-json <json>] [--json]`

use crate::engine::conflict_service::{
    auto_resolve_all_conflicts_with_gate, AutoResolveAllRequest, AutoResolveBatchFileInput,
};
use crate::harness::{HostRoute, McpTool};
use crate::ipc_error::CommandError;
use serde::Deserialize;
use serde_json::json;
use std::ffi::OsString;
use std::io::Write as _;
use std::path::Path;

pub const CONFLICT_USAGE: &str = "\
waylode conflict — Preview or apply local-first deterministic conflict resolution

USAGE:
    waylode conflict preview [--repo <path>] [--json]
    waylode conflict resolve [--repo <path>] [--apply] [--expected-revisions-json <json>] [--json]

SUBCOMMANDS:
    preview     Evaluate all conflicted working-tree files without modifying disk or index
    resolve     Evaluate conflicts (preview by default, or write & stage with --apply)

OPTIONS:
    --repo <path>                    Repository checkout path (defaults to current working directory)
    --apply                          Write & stage deterministically resolved files (gated by harness policy)
    --expected-revisions-json <json> JSON array of {\"file_path\":\"...\",\"revision\":\"...\"} optimistic locks
    --json                           Emit machine-readable JSON
    -h, --help                       Print this help message

EXIT STATUS:
    0  completed cleanly (stopped_on_error is null)
    1  failed or stopped on an error (policy refusal, revision mismatch, or I/O error)
    2  usage error or untrusted repository
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictCommand {
    Resolve {
        repo: Option<String>,
        apply: bool,
        expected_revisions_json: Option<String>,
        json: bool,
    },
    Help,
}

#[derive(Debug, Deserialize)]
struct ExpectedRevisionArg {
    file_path: String,
    revision: String,
}

pub fn parse(args: &[OsString]) -> Result<ConflictCommand, String> {
    if args.is_empty() {
        return Ok(ConflictCommand::Help);
    }
    let first = args[0]
        .to_str()
        .ok_or_else(|| "non-UTF-8 argument to `waylode conflict`".to_string())?;
    let (mut apply, rest, allow_apply_flag) = match first {
        "-h" | "--help" => return Ok(ConflictCommand::Help),
        "preview" => (false, &args[1..], false),
        "resolve" => (false, &args[1..], true),
        other => {
            return Err(format!(
                "unknown subcommand `{other}` for `waylode conflict` (expected `preview` or `resolve`)"
            ));
        }
    };

    let mut repo: Option<String> = None;
    let mut expected_revisions_json: Option<String> = None;
    let mut json = false;
    let mut i = 0usize;
    while i < rest.len() {
        let arg = rest[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode conflict`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(ConflictCommand::Help),
            "--json" => json = true,
            "--apply" => {
                if !allow_apply_flag {
                    return Err("`--apply` is only valid with `waylode conflict resolve`".into());
                }
                apply = true;
            }
            "--repo" => {
                let val = rest
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--repo` requires a path argument".to_string())?;
                if val.is_empty() {
                    return Err("`--repo` requires a non-empty path".to_string());
                }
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
            "--expected-revisions-json" => {
                let val = rest.get(i + 1).and_then(|v| v.to_str()).ok_or_else(|| {
                    "`--expected-revisions-json` requires a JSON argument".to_string()
                })?;
                expected_revisions_json = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--expected-revisions-json=") => {
                expected_revisions_json =
                    Some(arg["--expected-revisions-json=".len()..].to_string());
            }
            other => return Err(format!("unknown option `{other}` for `waylode conflict`")),
        }
        i += 1;
    }

    Ok(ConflictCommand::Resolve {
        repo,
        apply,
        expected_revisions_json,
        json,
    })
}

fn resolve_repo_path(repo: Option<&str>) -> Result<String, String> {
    if let Some(path) = repo {
        return Ok(path.to_string());
    }
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .map_err(|e| format!("failed to determine current directory: {e}"))
}

pub fn run(cmd: ConflictCommand) -> i32 {
    match cmd {
        ConflictCommand::Help => {
            let mut out = std::io::stdout().lock();
            let _ = out
                .write_all(CONFLICT_USAGE.as_bytes())
                .and_then(|()| out.flush());
            0
        }
        ConflictCommand::Resolve {
            repo,
            apply,
            expected_revisions_json,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(msg) => {
                    emit_error(&msg, json);
                    return 2;
                }
            };
            if let Err(err) = crate::repository_trust::require(Path::new(&repo_path)) {
                emit_error(&err.into_message(), json);
                return 2;
            }
            let expected_revisions = match expected_revisions_json {
                Some(raw) => match serde_json::from_str::<Vec<ExpectedRevisionArg>>(&raw) {
                    Ok(items) => items
                        .into_iter()
                        .map(|e| AutoResolveBatchFileInput {
                            file_path: e.file_path,
                            revision: e.revision,
                        })
                        .collect(),
                    Err(e) => {
                        emit_error(&format!("invalid --expected-revisions-json: {e}"), json);
                        return 2;
                    }
                },
                None => Vec::new(),
            };

            let route = HostRoute::tool(McpTool::ResolveConflicts, false);
            let request = AutoResolveAllRequest {
                apply,
                expected_revisions,
            };

            let outcome = match auto_resolve_all_conflicts_with_gate(
                &repo_path,
                &request,
                |file, op| crate::harness::guard_file(&repo_path, file, op),
                |argv| route.guard(&repo_path, argv),
            ) {
                Ok(outcome) => outcome,
                Err(err) => {
                    emit_error(&CommandError::into_message(err), json);
                    return 1;
                }
            };

            let ok = outcome.stopped_on_error.is_none();
            if json {
                let payload = json!({
                    "ok": ok,
                    "repo_path": repo_path,
                    "apply": outcome.apply,
                    "total_conflicted": outcome.total_conflicted,
                    "resolved_count": outcome.resolved_count,
                    "applied_count": outcome.applied_count,
                    "unresolved_count": outcome.unresolved_count,
                    "stopped_on_error": outcome.stopped_on_error,
                    "policy": outcome.policy,
                    "files": outcome.files,
                });
                let mut out = std::io::stdout().lock();
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                );
            } else {
                let mut out = std::io::stdout().lock();
                let mode = if outcome.apply { "apply" } else { "preview" };
                let _ = writeln!(
                    out,
                    "conflict {mode}: {}/{} resolved ({} applied, {} unresolved)",
                    outcome.resolved_count,
                    outcome.total_conflicted,
                    outcome.applied_count,
                    outcome.unresolved_count
                );
                for f in &outcome.files {
                    let status = if f.applied {
                        "applied"
                    } else if f.resolved {
                        "resolvable"
                    } else {
                        "unresolved"
                    };
                    let _ = writeln!(
                        out,
                        "  [{status}] {} ({})",
                        f.file_path,
                        f.reason.as_deref().unwrap_or("ok")
                    );
                }
                if let Some(ref err) = outcome.stopped_on_error {
                    let _ = writeln!(std::io::stderr().lock(), "stopped on error: {err}");
                }
            }
            if ok {
                0
            } else {
                1
            }
        }
    }
}

fn emit_error(msg: &str, json: bool) {
    if json {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{}", json!({ "ok": false, "error": msg }));
    } else {
        let _ = writeln!(std::io::stderr().lock(), "error: {msg}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_conflict_preview_and_resolve_flags() {
        assert_eq!(parse(&os(&[])).unwrap(), ConflictCommand::Help);
        assert_eq!(
            parse(&os(&["preview", "--repo", "/tmp/r", "--json"])).unwrap(),
            ConflictCommand::Resolve {
                repo: Some("/tmp/r".into()),
                apply: false,
                expected_revisions_json: None,
                json: true,
            }
        );
        assert_eq!(
            parse(&os(&[
                "resolve",
                "--repo=/tmp/r",
                "--apply",
                "--expected-revisions-json",
                "[]",
                "--json"
            ]))
            .unwrap(),
            ConflictCommand::Resolve {
                repo: Some("/tmp/r".into()),
                apply: true,
                expected_revisions_json: Some("[]".into()),
                json: true,
            }
        );
        assert!(parse(&os(&["preview", "--apply"])).is_err());
        assert!(parse(&os(&["unknown"])).is_err());
    }
}
