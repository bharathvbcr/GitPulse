// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode campaign` / `wl campaign` CLI subcommand forwarding to `waylode daemon`.

use crate::campaigns::{AgreedCampaign, CampaignDagView, CampaignNodeSpec};
use crate::daemon::call_daemon_rpc;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

const USAGE: &str = "\
waylode campaign — Create, inspect, start, resume, cancel, and land Campaign DAGs via waylode daemon

USAGE:
    waylode campaign <subcommand> [options]

SUBCOMMANDS:
    create      Create a draft Campaign DAG from --nodes-json or --spec <file>
    list        List Campaign DAGs for a repository
    status      Inspect one Campaign DAG by --campaign-id
    start       Start a pending Campaign DAG (requires --consent-unattended)
    resume      Resume an interrupted/failed Campaign DAG from its last passed wave (requires --consent-unattended)
    cancel      Cancel a pending or running Campaign DAG (or a specific --node-id)
    land        Land a verified Campaign DAG onto its target branch (requires --consent-unattended)

COMMON OPTIONS:
    --repo <path>           Repository path (defaults to current directory)
    --socket <path>         Daemon Unix socket path (overrides WAYLODE_DAEMON_SOCKET)
    --json                  Emit compact JSON output
    -h, --help              Print this help message

CREATE OPTIONS:
    --title <text>          Campaign title (required)
    --max-parallel <n>      Maximum concurrent author nodes (default: 2)
    --nodes-json <json>     JSON array of CampaignNodeSpec objects
    --spec <path>           Path to JSON file containing CampaignNodeSpec array

MUTATING LIFECYCLE OPTIONS:
    --campaign-id <id>      Campaign identifier (required for status, start, resume, cancel, land)
    --consent-unattended    Explicit human consent required for start, resume, and land
    --node-id <id>          Optional node identifier to cancel
    --reason <text>         Optional cancellation reason
";

const CONSENT_REQUIRED_MSG: &str =
    "Explicit human consent is required: pass `--consent-unattended` to confirm unattended agent execution or branch landing.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CampaignCommand {
    Help(&'static str),
    Create {
        repo: Option<String>,
        socket: Option<String>,
        title: String,
        max_parallel: usize,
        nodes: Vec<CampaignNodeSpec>,
        json: bool,
    },
    List {
        repo: Option<String>,
        socket: Option<String>,
        json: bool,
    },
    Status {
        repo: Option<String>,
        socket: Option<String>,
        campaign_id: String,
        json: bool,
    },
    Start {
        repo: Option<String>,
        socket: Option<String>,
        campaign_id: String,
        consent_unattended: bool,
        json: bool,
    },
    Resume {
        repo: Option<String>,
        socket: Option<String>,
        campaign_id: String,
        consent_unattended: bool,
        json: bool,
    },
    Cancel {
        repo: Option<String>,
        socket: Option<String>,
        campaign_id: String,
        node_id: Option<String>,
        reason: Option<String>,
        json: bool,
    },
    Land {
        repo: Option<String>,
        socket: Option<String>,
        campaign_id: String,
        consent_unattended: bool,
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

pub fn parse(args: &[OsString]) -> Result<CampaignCommand, String> {
    let Some(first) = args.first().and_then(|v| v.to_str()) else {
        return Ok(CampaignCommand::Help(USAGE));
    };
    let rest = &args[1..];
    match first {
        "-h" | "--help" | "help" => Ok(CampaignCommand::Help(USAGE)),
        "create" => parse_create(rest),
        "list" => parse_list(rest),
        "status" => parse_status(rest),
        "start" => parse_consented(rest, "start"),
        "resume" => parse_consented(rest, "resume"),
        "cancel" => parse_cancel(rest),
        "land" => parse_consented(rest, "land"),
        other => Err(format!(
            "unknown `campaign` subcommand `{other}` (run `waylode campaign --help` for usage)"
        )),
    }
}

fn parse_create(args: &[OsString]) -> Result<CampaignCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut title = None;
    let mut max_parallel = 2usize;
    let mut nodes_json: Option<String> = None;
    let mut spec_path: Option<String> = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode campaign create`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CampaignCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--title" => title = Some(next_value(args, &mut i, "--title")?.to_string()),
            "--max-parallel" => {
                let raw = next_value(args, &mut i, "--max-parallel")?;
                max_parallel = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid `--max-parallel` value `{raw}`"))?;
            }
            "--nodes-json" => {
                nodes_json = Some(next_value(args, &mut i, "--nodes-json")?.to_string())
            }
            "--spec" => spec_path = Some(next_value(args, &mut i, "--spec")?.to_string()),
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode campaign create`"
                ))
            }
        }
        i += 1;
    }
    let title =
        title.ok_or_else(|| "`--title` is required for `waylode campaign create`".to_string())?;
    let raw_nodes = match (nodes_json, spec_path) {
        (Some(raw), None) => raw,
        (None, Some(path)) => std::fs::read_to_string(&path)
            .map_err(|e| format!("failed to read `--spec` file `{path}`: {e}"))?,
        (Some(_), Some(_)) => {
            return Err("pass either `--nodes-json` or `--spec`, not both".to_string())
        }
        (None, None) => {
            return Err(
                "`--nodes-json` or `--spec` is required for `waylode campaign create`".to_string(),
            )
        }
    };
    let nodes: Vec<CampaignNodeSpec> = serde_json::from_str(&raw_nodes)
        .map_err(|e| format!("invalid campaign nodes JSON: {e}"))?;
    Ok(CampaignCommand::Create {
        repo,
        socket,
        title,
        max_parallel,
        nodes,
        json: json_flag,
    })
}

fn parse_list(args: &[OsString]) -> Result<CampaignCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode campaign list`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CampaignCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode campaign list`"
                ))
            }
        }
        i += 1;
    }
    Ok(CampaignCommand::List {
        repo,
        socket,
        json: json_flag,
    })
}

fn parse_status(args: &[OsString]) -> Result<CampaignCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut campaign_id = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode campaign status`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CampaignCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--campaign-id" => {
                campaign_id = Some(next_value(args, &mut i, "--campaign-id")?.to_string())
            }
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode campaign status`"
                ))
            }
        }
        i += 1;
    }
    let campaign_id = campaign_id
        .ok_or_else(|| "`--campaign-id` is required for `waylode campaign status`".to_string())?;
    Ok(CampaignCommand::Status {
        repo,
        socket,
        campaign_id,
        json: json_flag,
    })
}

fn parse_consented(args: &[OsString], verb: &str) -> Result<CampaignCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut campaign_id = None;
    let mut consent_unattended = false;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 argument to `waylode campaign {verb}`"))?;
        match arg {
            "-h" | "--help" => return Ok(CampaignCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--campaign-id" => {
                campaign_id = Some(next_value(args, &mut i, "--campaign-id")?.to_string())
            }
            "--consent-unattended" => consent_unattended = true,
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode campaign {verb}`"
                ))
            }
        }
        i += 1;
    }
    let campaign_id = campaign_id
        .ok_or_else(|| format!("`--campaign-id` is required for `waylode campaign {verb}`"))?;
    if !consent_unattended {
        return Err(CONSENT_REQUIRED_MSG.to_string());
    }
    Ok(match verb {
        "start" => CampaignCommand::Start {
            repo,
            socket,
            campaign_id,
            consent_unattended,
            json: json_flag,
        },
        "resume" => CampaignCommand::Resume {
            repo,
            socket,
            campaign_id,
            consent_unattended,
            json: json_flag,
        },
        "land" => CampaignCommand::Land {
            repo,
            socket,
            campaign_id,
            consent_unattended,
            json: json_flag,
        },
        _ => unreachable!(),
    })
}

fn parse_cancel(args: &[OsString]) -> Result<CampaignCommand, String> {
    let mut repo = None;
    let mut socket = None;
    let mut campaign_id = None;
    let mut node_id = None;
    let mut reason = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode campaign cancel`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CampaignCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--socket" => socket = Some(next_value(args, &mut i, "--socket")?.to_string()),
            "--campaign-id" => {
                campaign_id = Some(next_value(args, &mut i, "--campaign-id")?.to_string())
            }
            "--node-id" => node_id = Some(next_value(args, &mut i, "--node-id")?.to_string()),
            "--reason" => reason = Some(next_value(args, &mut i, "--reason")?.to_string()),
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode campaign cancel`"
                ))
            }
        }
        i += 1;
    }
    let campaign_id = campaign_id
        .ok_or_else(|| "`--campaign-id` is required for `waylode campaign cancel`".to_string())?;
    Ok(CampaignCommand::Cancel {
        repo,
        socket,
        campaign_id,
        node_id,
        reason,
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
            let _ = writeln!(std::io::stderr().lock(), "waylode campaign: {e}");
            1
        }
    }
}

pub fn run(cmd: CampaignCommand) -> i32 {
    if let CampaignCommand::Help(text) = cmd {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
        return 0;
    }

    match execute_command(cmd) {
        Ok((value, compact_json)) => emit_result(&value, compact_json),
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "waylode campaign: {err}");
            1
        }
    }
}

fn execute_command(cmd: CampaignCommand) -> Result<(Value, bool), String> {
    match cmd {
        CampaignCommand::Help(_) => unreachable!(),
        CampaignCommand::Create {
            repo,
            socket,
            title,
            max_parallel,
            nodes,
            json,
        } => {
            let repo_path = resolve_repo_arg(repo)?;
            let res = call_daemon_rpc(
                "campaign.create",
                json!({
                    "repo_path": repo_path,
                    "title": title,
                    "max_parallel": max_parallel,
                    "nodes": nodes,
                }),
                socket.as_deref().map(Path::new),
            )?;
            Ok((res, json))
        }
        CampaignCommand::List { repo, socket, json } => {
            let repo_path = resolve_repo_arg(repo)?;
            let res = call_daemon_rpc(
                "campaign.list",
                json!({ "repo_path": repo_path }),
                socket.as_deref().map(Path::new),
            )?;
            Ok((res, json))
        }
        CampaignCommand::Status {
            repo,
            socket,
            campaign_id,
            json,
        } => {
            let repo_path = resolve_repo_arg(repo)?;
            let res = call_daemon_rpc(
                "campaign.status",
                json!({ "repo_path": repo_path, "campaign_id": campaign_id }),
                socket.as_deref().map(Path::new),
            )?;
            Ok((res, json))
        }
        CampaignCommand::Start {
            repo,
            socket,
            campaign_id,
            consent_unattended,
            json,
        } => {
            if !consent_unattended {
                return Err(CONSENT_REQUIRED_MSG.to_string());
            }
            let repo_path = resolve_repo_arg(repo)?;
            let sock = socket.as_deref().map(Path::new);
            let status_val = call_daemon_rpc(
                "campaign.status",
                json!({ "repo_path": repo_path, "campaign_id": campaign_id }),
                sock,
            )?;
            let view: CampaignDagView = serde_json::from_value(status_val)
                .map_err(|e| format!("invalid campaign.status payload: {e}"))?;
            let agreed = AgreedCampaign::of(&view);
            let res = call_daemon_rpc(
                "campaign.start",
                json!({
                    "repo_path": repo_path,
                    "campaign_id": campaign_id,
                    "agreed": agreed,
                    "acknowledged": true,
                }),
                sock,
            )?;
            Ok((res, json))
        }
        CampaignCommand::Resume {
            repo,
            socket,
            campaign_id,
            consent_unattended,
            json,
        } => {
            if !consent_unattended {
                return Err(CONSENT_REQUIRED_MSG.to_string());
            }
            let repo_path = resolve_repo_arg(repo)?;
            let sock = socket.as_deref().map(Path::new);
            let status_val = call_daemon_rpc(
                "campaign.status",
                json!({ "repo_path": repo_path, "campaign_id": campaign_id }),
                sock,
            )?;
            let view: CampaignDagView = serde_json::from_value(status_val)
                .map_err(|e| format!("invalid campaign.status payload: {e}"))?;
            let agreed = AgreedCampaign::of(&view);
            let res = call_daemon_rpc(
                "campaign.resume",
                json!({
                    "repo_path": repo_path,
                    "campaign_id": campaign_id,
                    "agreed": agreed,
                    "acknowledged": true,
                }),
                sock,
            )?;
            Ok((res, json))
        }
        CampaignCommand::Cancel {
            repo,
            socket,
            campaign_id,
            node_id,
            reason,
            json,
        } => {
            let repo_path = resolve_repo_arg(repo)?;
            let res = call_daemon_rpc(
                "campaign.cancel",
                json!({
                    "repo_path": repo_path,
                    "campaign_id": campaign_id,
                    "node_id": node_id,
                    "reason": reason,
                }),
                socket.as_deref().map(Path::new),
            )?;
            Ok((res, json))
        }
        CampaignCommand::Land {
            repo,
            socket,
            campaign_id,
            consent_unattended,
            json,
        } => {
            if !consent_unattended {
                return Err(CONSENT_REQUIRED_MSG.to_string());
            }
            let repo_path = resolve_repo_arg(repo)?;
            let res = call_daemon_rpc(
                "campaign.land",
                json!({
                    "repo_path": repo_path,
                    "campaign_id": campaign_id,
                    "acknowledged": true,
                }),
                socket.as_deref().map(Path::new),
            )?;
            Ok((res, json))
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
    fn start_resume_and_land_require_consent_unattended() {
        for verb in ["start", "resume", "land"] {
            let err = parse(&os(&[verb, "--campaign-id", "camp-1"])).unwrap_err();
            assert!(
                err.contains("--consent-unattended"),
                "{verb} must require --consent-unattended, got: {err}"
            );
            let ok = parse(&os(&[
                verb,
                "--campaign-id",
                "camp-1",
                "--consent-unattended",
                "--json",
            ]))
            .unwrap();
            assert!(matches!(
                ok,
                CampaignCommand::Start {
                    consent_unattended: true,
                    ..
                } | CampaignCommand::Resume {
                    consent_unattended: true,
                    ..
                } | CampaignCommand::Land {
                    consent_unattended: true,
                    ..
                }
            ));
        }
    }

    #[test]
    fn parses_create_list_status_and_cancel() {
        let nodes_json = r#"[{"id":"a","title":"A","launcher":"claude","role":"author"},{"id":"v","title":"V","depends_on":["a"],"launcher":"codex","role":"verifier"}]"#;
        let created = parse(&os(&[
            "create",
            "--title",
            "Parallel Wave",
            "--max-parallel",
            "2",
            "--nodes-json",
            nodes_json,
            "--repo",
            "/tmp/r",
            "--json",
        ]))
        .unwrap();
        assert!(matches!(
            created,
            CampaignCommand::Create {
                max_parallel: 2,
                json: true,
                ..
            }
        ));
        assert!(matches!(
            parse(&os(&["list", "--repo", "/tmp/r"])).unwrap(),
            CampaignCommand::List { .. }
        ));
        assert!(matches!(
            parse(&os(&["status", "--campaign-id", "c1"])).unwrap(),
            CampaignCommand::Status { .. }
        ));
        assert!(matches!(
            parse(&os(&[
                "cancel",
                "--campaign-id",
                "c1",
                "--node-id",
                "a",
                "--reason",
                "stop"
            ]))
            .unwrap(),
            CampaignCommand::Cancel { .. }
        ));
    }
}
