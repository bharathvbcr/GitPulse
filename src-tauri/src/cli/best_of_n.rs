// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `wl best-of-n` / `waylode best-of-n` CLI subcommand forwarding to the headless daemon.

use crate::daemon::call_daemon_rpc;
use crate::engine::best_of_n::validate_supported_provider;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

const USAGE: &str = "\
wl best-of-n — Manage headless Best-of-N candidate races via the Waylode daemon

USAGE:
    wl best-of-n <subcommand> [options]

SUBCOMMANDS:
    list        List active and historical Best-of-N races for a repository
    start       Start a new Best-of-N race (isolated candidate worktrees + launchers)
    compare     Compare candidates in a race (churn, verification, fusion readiness)
    verify      Run or re-run the verification command for a candidate
    promote     Promote a winning candidate onto the target branch and retire losing lanes
    cancel      Cancel a race and clean up unretired candidate worktrees
    record-run  Record or update an external candidate run result

COMMON OPTIONS:
    --repo <path>      Repository path (defaults to current directory)
    --socket <path>    Daemon Unix socket path (overrides WAYLODE_DAEMON_SOCKET)
    --json             Emit compact JSON output
    -h, --help         Print this help message

START OPTIONS:
    --title <text>             Race title (required)
    --prompt <text>            Prompt given to each candidate (required)
    --candidate <spec>         Candidate spec: `<provider>`, `<label>:<provider>`, or `<label>:<provider>:<model>` (repeatable, min 2)
    --consent                  Explicitly confirm spawning multiple isolated agent lanes (required)

COMPARE / CANCEL OPTIONS:
    --race-id <id>             Race identifier (required)

VERIFY OPTIONS:
    --race-id <id>             Race identifier (required)
    --candidate-id <id>        Candidate identifier (required)

PROMOTE OPTIONS:
    --race-id <id>             Race identifier (required)
    --candidate-id <id>        Candidate identifier (required)
    --target-branch <branch>   Optional target branch override

RECORD-RUN OPTIONS:
    --race-id <id>             Race identifier (required)
    --candidate-id <id>        Candidate identifier (required)
    --duration-ms <n>          Elapsed runtime in milliseconds (default: 0)
    --cost-usd <f>             Estimated USD cost (default: 0)
    --error <text>             Optional error detail
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateArg {
    pub id: String,
    pub provider: String,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BestOfNCommand {
    Help(&'static str),
    List {
        repo: Option<String>,
        socket: Option<String>,
        json: bool,
    },
    Start {
        repo: Option<String>,
        socket: Option<String>,
        title: String,
        prompt: String,
        base_branch: Option<String>,
        verify_command: Option<String>,
        candidates: Vec<CandidateArg>,
        consent: bool,
        json: bool,
    },
    Compare {
        repo: Option<String>,
        socket: Option<String>,
        race_id: String,
        json: bool,
    },
    Verify {
        repo: Option<String>,
        socket: Option<String>,
        race_id: String,
        candidate_id: String,
        command: Option<String>,
        json: bool,
    },
    Promote {
        repo: Option<String>,
        socket: Option<String>,
        race_id: String,
        candidate_id: String,
        target_branch: Option<String>,
        json: bool,
    },
    Cancel {
        repo: Option<String>,
        socket: Option<String>,
        race_id: String,
        json: bool,
    },
    RecordRun {
        repo: Option<String>,
        socket: Option<String>,
        race_id: String,
        candidate_id: String,
        run_id: String,
        status: String,
        tokens: Option<u64>,
        cost_usd: Option<String>,
        elapsed_ms: Option<u64>,
        error: Option<String>,
        json: bool,
    },
}

fn next_value<'a>(args: &'a [OsString], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    let raw = args
        .get(*i + 1)
        .and_then(|v| v.to_str())
        .ok_or_else(|| format!("`{flag}` requires a value"))?;
    *i += 1;
    Ok(raw)
}

fn parse_candidate_spec(raw: &str, index: usize) -> Result<CandidateArg, String> {
    let parts: Vec<&str> = raw.split(':').collect();
    let (id, provider, model) = match parts.as_slice() {
        [provider] => (format!("cand-{}", index + 1), (*provider).trim(), None),
        [id, provider] => ((*id).trim().to_string(), (*provider).trim(), None),
        [id, provider, model] => (
            (*id).trim().to_string(),
            (*provider).trim(),
            Some((*model).trim().to_string()).filter(|m| !m.is_empty()),
        ),
        _ => {
            return Err(format!(
                "invalid `--candidate` spec `{raw}`; expected `<provider>`, `<id>:<provider>`, or `<id>:<provider>:<model>`"
            ));
        }
    };
    if id.is_empty() {
        return Err(format!("candidate id cannot be empty in `{raw}`"));
    }
    let provider = validate_supported_provider(provider).map_err(|e| e.into_message())?;
    Ok(CandidateArg {
        id,
        provider: provider.to_string(),
        model,
    })
}

pub fn parse(args: &[OsString]) -> Result<BestOfNCommand, String> {
    let Some(first) = args.first().and_then(|v| v.to_str()) else {
        return Ok(BestOfNCommand::Help(USAGE));
    };
    let rest = &args[1..];
    match first {
        "-h" | "--help" | "help" => Ok(BestOfNCommand::Help(USAGE)),
        "list" => parse_list(rest),
        "start" => parse_start(rest),
        "compare" => parse_race_only(rest, true),
        "verify" => parse_verify(rest),
        "promote" => parse_promote(rest),
        "cancel" => parse_race_only(rest, false),
        "record-run" => parse_record_run(rest),
        other => Err(format!(
            "unknown `best-of-n` subcommand `{other}` (run `wl best-of-n --help` for usage)"
        )),
    }
}

fn parse_list(args: &[OsString]) -> Result<BestOfNCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl best-of-n list`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(BestOfNCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--json" => json_flag = true,
            other => return Err(format!("unknown option `{other}` for `wl best-of-n list`")),
        }
        i += 1;
    }
    Ok(BestOfNCommand::List {
        repo,
        socket,
        json: json_flag,
    })
}

fn parse_start(args: &[OsString]) -> Result<BestOfNCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut title = None;
    let mut prompt = None;
    let mut base_branch = None;
    let mut verify_command = None;
    let mut candidates = Vec::new();
    let mut consent = false;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl best-of-n start`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(BestOfNCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--title" => title = Some(next_value(args, &mut i, "--title")?.to_string()),
            "--prompt" => prompt = Some(next_value(args, &mut i, "--prompt")?.to_string()),
            "--base-branch" => {
                base_branch = Some(next_value(args, &mut i, "--base-branch")?.to_string());
            }
            "--verify-command" => {
                verify_command = Some(next_value(args, &mut i, "--verify-command")?.to_string());
            }
            "--candidate" => {
                let spec = next_value(args, &mut i, "--candidate")?;
                candidates.push(parse_candidate_spec(spec, candidates.len())?);
            }
            "--consent" => consent = true,
            "--json" => json_flag = true,
            other => return Err(format!("unknown option `{other}` for `wl best-of-n start`")),
        }
        i += 1;
    }
    let title =
        title.ok_or_else(|| "`--title` is required for `wl best-of-n start`".to_string())?;
    let prompt =
        prompt.ok_or_else(|| "`--prompt` is required for `wl best-of-n start`".to_string())?;
    if candidates.len() < 2 {
        return Err("at least two `--candidate` arguments are required".to_string());
    }
    Ok(BestOfNCommand::Start {
        repo,
        socket,
        title,
        prompt,
        base_branch,
        verify_command,
        candidates,
        consent,
        json: json_flag,
    })
}

fn parse_race_only(args: &[OsString], is_compare: bool) -> Result<BestOfNCommand, String> {
    let sub = if is_compare { "compare" } else { "cancel" };
    let mut repo = None;
    let mut socket = None;
    let mut race_id = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 argument to `wl best-of-n {sub}`"))?;
        match arg {
            "-h" | "--help" => return Ok(BestOfNCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--race-id" => race_id = Some(next_value(args, &mut i, "--race-id")?.to_string()),
            "--json" => json_flag = true,
            other => return Err(format!("unknown option `{other}` for `wl best-of-n {sub}`")),
        }
        i += 1;
    }
    let race_id =
        race_id.ok_or_else(|| format!("`--race-id` is required for `wl best-of-n {sub}`"))?;
    if is_compare {
        Ok(BestOfNCommand::Compare {
            repo,
            socket,
            race_id,
            json: json_flag,
        })
    } else {
        Ok(BestOfNCommand::Cancel {
            repo,
            socket,
            race_id,
            json: json_flag,
        })
    }
}

fn parse_verify(args: &[OsString]) -> Result<BestOfNCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut race_id = None;
    let mut candidate_id = None;
    let mut command = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl best-of-n verify`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(BestOfNCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--race-id" => race_id = Some(next_value(args, &mut i, "--race-id")?.to_string()),
            "--candidate-id" => {
                candidate_id = Some(next_value(args, &mut i, "--candidate-id")?.to_string());
            }
            "--command" => command = Some(next_value(args, &mut i, "--command")?.to_string()),
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `wl best-of-n verify`"
                ))
            }
        }
        i += 1;
    }
    let race_id =
        race_id.ok_or_else(|| "`--race-id` is required for `wl best-of-n verify`".to_string())?;
    let candidate_id = candidate_id
        .ok_or_else(|| "`--candidate-id` is required for `wl best-of-n verify`".to_string())?;
    Ok(BestOfNCommand::Verify {
        repo,
        socket,
        race_id,
        candidate_id,
        command,
        json: json_flag,
    })
}

fn parse_promote(args: &[OsString]) -> Result<BestOfNCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut race_id = None;
    let mut candidate_id = None;
    let mut target_branch = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl best-of-n promote`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(BestOfNCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--race-id" => race_id = Some(next_value(args, &mut i, "--race-id")?.to_string()),
            "--candidate-id" => {
                candidate_id = Some(next_value(args, &mut i, "--candidate-id")?.to_string());
            }
            "--target-branch" => {
                target_branch = Some(next_value(args, &mut i, "--target-branch")?.to_string());
            }
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `wl best-of-n promote`"
                ))
            }
        }
        i += 1;
    }
    let race_id =
        race_id.ok_or_else(|| "`--race-id` is required for `wl best-of-n promote`".to_string())?;
    let candidate_id = candidate_id
        .ok_or_else(|| "`--candidate-id` is required for `wl best-of-n promote`".to_string())?;
    Ok(BestOfNCommand::Promote {
        repo,
        socket,
        race_id,
        candidate_id,
        target_branch,
        json: json_flag,
    })
}

fn parse_record_run(args: &[OsString]) -> Result<BestOfNCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut race_id = None;
    let mut candidate_id = None;
    let mut run_id = None;
    let mut status = None;
    let mut tokens = None;
    let mut cost_usd = None;
    let mut elapsed_ms = None;
    let mut error = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl best-of-n record-run`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(BestOfNCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--race-id" => race_id = Some(next_value(args, &mut i, "--race-id")?.to_string()),
            "--candidate-id" => {
                candidate_id = Some(next_value(args, &mut i, "--candidate-id")?.to_string());
            }
            "--run-id" => run_id = Some(next_value(args, &mut i, "--run-id")?.to_string()),
            "--status" => status = Some(next_value(args, &mut i, "--status")?.to_string()),
            "--tokens" => {
                let raw = next_value(args, &mut i, "--tokens")?;
                tokens = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("`--tokens` must be an integer, got `{raw}`"))?,
                );
            }
            "--cost-usd" => {
                let raw = next_value(args, &mut i, "--cost-usd")?;
                let parsed = raw
                    .parse::<f64>()
                    .map_err(|_| format!("`--cost-usd` must be a number, got `{raw}`"))?;
                if !parsed.is_finite() || parsed < 0.0 {
                    return Err(format!(
                        "`--cost-usd` must be a non-negative finite number, got `{raw}`"
                    ));
                }
                cost_usd = Some(raw.to_string());
            }
            "--elapsed-ms" => {
                let raw = next_value(args, &mut i, "--elapsed-ms")?;
                elapsed_ms = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("`--elapsed-ms` must be an integer, got `{raw}`"))?,
                );
            }
            "--error" => error = Some(next_value(args, &mut i, "--error")?.to_string()),
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `wl best-of-n record-run`"
                ))
            }
        }
        i += 1;
    }
    let race_id = race_id
        .ok_or_else(|| "`--race-id` is required for `wl best-of-n record-run`".to_string())?;
    let candidate_id = candidate_id
        .ok_or_else(|| "`--candidate-id` is required for `wl best-of-n record-run`".to_string())?;
    let run_id =
        run_id.ok_or_else(|| "`--run-id` is required for `wl best-of-n record-run`".to_string())?;
    let status =
        status.ok_or_else(|| "`--status` is required for `wl best-of-n record-run`".to_string())?;
    Ok(BestOfNCommand::RecordRun {
        repo,
        socket,
        race_id,
        candidate_id,
        run_id,
        status,
        tokens,
        cost_usd,
        elapsed_ms,
        error,
        json: json_flag,
    })
}

fn resolve_repo_arg(repo: Option<String>) -> Result<String, String> {
    if let Some(r) = repo {
        return Ok(r);
    }
    let cwd = std::env::current_dir()
        .map_err(|e| format!("failed to determine current directory: {e}"))?;
    Ok(cwd.to_string_lossy().into_owned())
}

fn emit_result(value: &Value, compact_json: bool) -> i32 {
    let serialized = if compact_json {
        serde_json::to_string(value)
    } else {
        serde_json::to_string_pretty(value)
    };
    match serialized {
        Ok(text) => {
            let _ = writeln!(std::io::stdout().lock(), "{text}");
            0
        }
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "wl best-of-n: {e}");
            1
        }
    }
}

pub fn run(cmd: BestOfNCommand) -> i32 {
    if let BestOfNCommand::Help(text) = cmd {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
        return 0;
    }

    let (socket_override, compact_json, method, params) = match cmd {
        BestOfNCommand::Help(_) => unreachable!(),
        BestOfNCommand::List { repo, socket, json } => {
            let repo_path = match resolve_repo_arg(repo) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(std::io::stderr().lock(), "wl best-of-n: {e}");
                    return 1;
                }
            };
            (
                socket,
                json,
                "best_of_n.list",
                json!({ "repo_path": repo_path }),
            )
        }
        BestOfNCommand::Start {
            repo,
            socket,
            title,
            prompt,
            base_branch: _,
            verify_command: _,
            candidates,
            consent,
            json,
        } => {
            let repo_path = match resolve_repo_arg(repo) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(std::io::stderr().lock(), "wl best-of-n: {e}");
                    return 1;
                }
            };
            let cand_json: Vec<Value> = candidates
                .into_iter()
                .map(|c| {
                    json!({
                        "label": c.id,
                        "provider": c.provider,
                        "model": c.model,
                    })
                })
                .collect();
            (
                socket,
                json,
                "best_of_n.start",
                json!({
                    "repo_path": repo_path,
                    "title": title,
                    "prompt": prompt,
                    "candidates": cand_json,
                    "acknowledged": consent,
                }),
            )
        }
        BestOfNCommand::Compare {
            repo,
            socket,
            race_id,
            json,
        } => {
            let repo_path = match resolve_repo_arg(repo) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(std::io::stderr().lock(), "wl best-of-n: {e}");
                    return 1;
                }
            };
            (
                socket,
                json,
                "best_of_n.compare",
                json!({ "repo_path": repo_path, "race_id": race_id }),
            )
        }
        BestOfNCommand::Verify {
            repo,
            socket,
            race_id,
            candidate_id,
            command: _,
            json,
        } => {
            let repo_path = match resolve_repo_arg(repo) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(std::io::stderr().lock(), "wl best-of-n: {e}");
                    return 1;
                }
            };
            (
                socket,
                json,
                "best_of_n.verify",
                json!({
                    "repo_path": repo_path,
                    "race_id": race_id,
                    "candidate_id": candidate_id,
                }),
            )
        }
        BestOfNCommand::Promote {
            repo,
            socket,
            race_id,
            candidate_id,
            target_branch,
            json,
        } => {
            let repo_path = match resolve_repo_arg(repo) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(std::io::stderr().lock(), "wl best-of-n: {e}");
                    return 1;
                }
            };
            (
                socket,
                json,
                "best_of_n.promote",
                json!({
                    "repo_path": repo_path,
                    "race_id": race_id,
                    "candidate_id": candidate_id,
                    "target_branch": target_branch,
                }),
            )
        }
        BestOfNCommand::Cancel {
            repo,
            socket,
            race_id,
            json,
        } => {
            let repo_path = match resolve_repo_arg(repo) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(std::io::stderr().lock(), "wl best-of-n: {e}");
                    return 1;
                }
            };
            (
                socket,
                json,
                "best_of_n.cancel",
                json!({ "repo_path": repo_path, "race_id": race_id }),
            )
        }
        BestOfNCommand::RecordRun {
            repo,
            socket,
            race_id,
            candidate_id,
            run_id: _,
            status: _,
            tokens: _,
            cost_usd,
            elapsed_ms,
            error,
            json,
        } => {
            let repo_path = match resolve_repo_arg(repo) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(std::io::stderr().lock(), "wl best-of-n: {e}");
                    return 1;
                }
            };
            let cost_usd_num = cost_usd
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            (
                socket,
                json,
                "best_of_n.record_run",
                json!({
                    "repo_path": repo_path,
                    "race_id": race_id,
                    "candidate_id": candidate_id,
                    "duration_ms": elapsed_ms.unwrap_or(0),
                    "cost_usd": cost_usd_num,
                    "error": error,
                }),
            )
        }
    };

    match call_daemon_rpc(method, params, socket_override.as_deref().map(Path::new)) {
        Ok(result) => emit_result(&result, compact_json),
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "wl best-of-n: {err}");
            1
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
    fn parses_list_and_start() {
        let list = parse(&os(&["list", "--repo", "/tmp/r", "--json"])).unwrap();
        assert_eq!(
            list,
            BestOfNCommand::List {
                repo: Some("/tmp/r".into()),
                socket: None,
                json: true,
            }
        );

        let start = parse(&os(&[
            "start",
            "--title",
            "Fix bug",
            "--prompt",
            "Fix it",
            "--candidate",
            "a:claude:sonnet",
            "--candidate",
            "codex",
            "--consent",
        ]))
        .unwrap();
        match start {
            BestOfNCommand::Start {
                title,
                candidates,
                consent,
                ..
            } => {
                assert_eq!(title, "Fix bug");
                assert!(consent);
                assert_eq!(candidates.len(), 2);
                assert_eq!(candidates[0].id, "a");
                assert_eq!(candidates[0].provider, "claude");
                assert_eq!(candidates[0].model.as_deref(), Some("sonnet"));
                assert_eq!(candidates[1].id, "cand-2");
                assert_eq!(candidates[1].provider, "codex");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn rejects_unsupported_provider_in_start() {
        let err = parse(&os(&[
            "start",
            "--title",
            "Fix",
            "--prompt",
            "Fix",
            "--candidate",
            "a:claude",
            "--candidate",
            "b:gemini",
            "--consent",
        ]))
        .unwrap_err();
        assert!(err.contains("claude") && err.contains("codex"), "{err}");
    }
}
