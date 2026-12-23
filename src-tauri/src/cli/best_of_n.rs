// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `wl best-of-n` / `waylode best-of-n` CLI subcommand forwarding to the headless daemon.

use crate::daemon::call_daemon_rpc;
use crate::engine::best_of_n::person_only_race_refusal;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

const USAGE: &str = "\
wl best-of-n — List and compare Best-of-N candidate races via the Waylode daemon

USAGE:
    wl best-of-n <subcommand> [options]

SUBCOMMANDS:
    list        List active and historical Best-of-N races for a repository
    compare     Compare candidates in a race (churn, verification, fusion readiness)

A person starts, verifies, promotes and cancels races in Waylode, under
Tasks > Campaigns & Races. Those actions are refused here.

COMMON OPTIONS:
    --repo <path>      Repository path (defaults to current directory)
    --socket <path>    Daemon Unix socket path (overrides WAYLODE_DAEMON_SOCKET)
    --json             Emit compact JSON output
    -h, --help         Print this help message

COMPARE OPTIONS:
    --race-id <id>             Race identifier (required)
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BestOfNCommand {
    Help(&'static str),
    List {
        repo: Option<String>,
        socket: Option<String>,
        json: bool,
    },
    Compare {
        repo: Option<String>,
        socket: Option<String>,
        race_id: String,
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

pub fn parse(args: &[OsString]) -> Result<BestOfNCommand, String> {
    let Some(first) = args.first().and_then(|v| v.to_str()) else {
        return Ok(BestOfNCommand::Help(USAGE));
    };
    let rest = &args[1..];
    match first {
        "-h" | "--help" | "help" => Ok(BestOfNCommand::Help(USAGE)),
        "list" => parse_list(rest),
        "compare" => parse_compare(rest),
        other => Err(
            person_only_race_refusal(&other.replace('-', "_")).unwrap_or_else(|| {
                format!(
                    "unknown `best-of-n` subcommand `{other}` (run `wl best-of-n --help` for usage)"
                )
            }),
        ),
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

fn parse_compare(args: &[OsString]) -> Result<BestOfNCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut race_id = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl best-of-n compare`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(BestOfNCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--race-id" => race_id = Some(next_value(args, &mut i, "--race-id")?.to_string()),
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `wl best-of-n compare`"
                ))
            }
        }
        i += 1;
    }
    let race_id =
        race_id.ok_or_else(|| "`--race-id` is required for `wl best-of-n compare`".to_string())?;
    Ok(BestOfNCommand::Compare {
        repo,
        socket,
        race_id,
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
    fn parses_list_and_compare() {
        let list = parse(&os(&["list", "--repo", "/tmp/r", "--json"])).unwrap();
        assert_eq!(
            list,
            BestOfNCommand::List {
                repo: Some("/tmp/r".into()),
                socket: None,
                json: true,
            }
        );
        assert_eq!(
            parse(&os(&["compare", "--race-id", "race-1"])).unwrap(),
            BestOfNCommand::Compare {
                repo: None,
                socket: None,
                race_id: "race-1".into(),
                json: false,
            }
        );
        assert!(parse(&os(&["compare"])).unwrap_err().contains("--race-id"));
    }

    #[test]
    fn refuses_what_only_a_person_does_with_and_without_consent() {
        for sub in ["start", "verify", "promote", "cancel", "record-run"] {
            for rest in [
                &[][..],
                &["--consent"][..],
                &[
                    "--title",
                    "t",
                    "--prompt",
                    "p",
                    "--candidate",
                    "claude",
                    "--candidate",
                    "codex",
                    "--consent",
                ][..],
                &["--race-id", "r", "--candidate-id", "c"][..],
            ] {
                let args: Vec<&str> = std::iter::once(sub).chain(rest.iter().copied()).collect();
                let refused = parse(&os(&args)).expect_err(sub);
                assert_eq!(
                    Some(refused),
                    person_only_race_refusal(&sub.replace('-', "_")),
                    "{args:?}"
                );
            }
            assert!(!USAGE.contains(&format!("\n    {sub} ")), "{sub}");
        }
        assert!(parse(&os(&["nope"])).unwrap_err().contains("unknown"));
    }
}
