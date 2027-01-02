// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Direct headless `waylode campaign` / `wl campaign` CLI subcommand.
//!
//! Runs [`CampaignRunner`] in-process with a cross-process lock, explicit
//! `--consent-unattended` confirmation, `HostRoute` policy gating, and
//! streaming NDJSON status updates — without requiring `waylode daemon`.

use crate::campaigns::{
    create_campaign_draft, list_supervisor_records, load_supervisor, to_dag_view, AgreedCampaign,
    CampaignConsent, CampaignNodeLauncher, CampaignNodeSpec, CampaignRunner,
    HeadlessCliCampaignLauncher,
};
use crate::engine::git_cli::validate_repo;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "\
waylode campaign — Run, inspect, and land Campaign DAGs directly without a daemon

USAGE:
    waylode campaign <subcommand> [options]

SUBCOMMANDS:
    list        List persisted Campaign DAGs for a repository
    status      Show detailed status and summary for a Campaign DAG
    create      Create a draft Campaign DAG from --nodes JSON or --spec file
    start       Start (or recover and resume) a Campaign DAG in-process
    resume      Alias for `start` (recovers interrupted worktrees and resumes)
    land        Land a verified Campaign DAG via LandQueue batching
    cancel      Cancel a pending or running Campaign DAG (or a specific step)

COMMON OPTIONS:
    --repo <path>              Repository path (defaults to current directory)
    --json                     Emit compact JSON output
    -h, --help                 Print this help message

START / RESUME OPTIONS:
    --campaign-id <id>         Campaign identifier (required)
    --consent-unattended       Explicitly confirm unattended agent execution (required)

CREATE OPTIONS:
    --title <title>            Campaign title (required)
    --nodes <json>             JSON array of CampaignNodeSpec objects
    --spec <path>              Path to a JSON file containing CampaignNodeSpec objects
    --max-parallel <n>         Maximum concurrent nodes (default: 2)

STATUS / LAND / CANCEL OPTIONS:
    --campaign-id <id>         Campaign identifier (required)
    --node-id <id>             Specific node to cancel (optional for `cancel`)
    --reason <text>            Cancellation reason (optional for `cancel`)
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CampaignCommand {
    Help(&'static str),
    List {
        repo: Option<String>,
        json: bool,
    },
    Status {
        repo: Option<String>,
        campaign_id: String,
        json: bool,
    },
    Create {
        repo: Option<String>,
        title: String,
        nodes_json: Option<String>,
        spec_path: Option<String>,
        max_parallel: usize,
        json: bool,
    },
    Start {
        repo: Option<String>,
        campaign_id: String,
        consent_unattended: bool,
        json: bool,
    },
    Land {
        repo: Option<String>,
        campaign_id: String,
        json: bool,
    },
    Cancel {
        repo: Option<String>,
        campaign_id: String,
        node_id: Option<String>,
        reason: Option<String>,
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
        "list" => parse_list(rest),
        "status" => parse_status(rest),
        "create" => parse_create(rest),
        "start" | "resume" => parse_start(rest),
        "land" => parse_land(rest),
        "cancel" => parse_cancel(rest),
        other => Err(format!(
            "unknown `campaign` subcommand `{other}` (run `waylode campaign --help` for usage)"
        )),
    }
}

fn parse_list(args: &[OsString]) -> Result<CampaignCommand, String> {
    let mut repo = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode campaign list`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CampaignCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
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
        json: json_flag,
    })
}

fn parse_status(args: &[OsString]) -> Result<CampaignCommand, String> {
    let mut repo = None;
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
        campaign_id,
        json: json_flag,
    })
}

fn parse_create(args: &[OsString]) -> Result<CampaignCommand, String> {
    let mut repo = None;
    let mut title = None;
    let mut nodes_json = None;
    let mut spec_path = None;
    let mut max_parallel = 2usize;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode campaign create`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CampaignCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--title" => title = Some(next_value(args, &mut i, "--title")?.to_string()),
            "--nodes" => nodes_json = Some(next_value(args, &mut i, "--nodes")?.to_string()),
            "--spec" => spec_path = Some(next_value(args, &mut i, "--spec")?.to_string()),
            "--max-parallel" => {
                let raw = next_value(args, &mut i, "--max-parallel")?;
                max_parallel = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid `--max-parallel` value `{raw}`"))?;
            }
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
    if nodes_json.is_none() && spec_path.is_none() {
        return Err(
            "either `--nodes <json>` or `--spec <path>` is required for `waylode campaign create`"
                .to_string(),
        );
    }
    Ok(CampaignCommand::Create {
        repo,
        title,
        nodes_json,
        spec_path,
        max_parallel,
        json: json_flag,
    })
}

fn parse_start(args: &[OsString]) -> Result<CampaignCommand, String> {
    let mut repo = None;
    let mut campaign_id = None;
    let mut consent_unattended = false;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode campaign start`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CampaignCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--campaign-id" => {
                campaign_id = Some(next_value(args, &mut i, "--campaign-id")?.to_string())
            }
            "--consent-unattended" => consent_unattended = true,
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode campaign start`"
                ))
            }
        }
        i += 1;
    }
    let campaign_id = campaign_id
        .ok_or_else(|| "`--campaign-id` is required for `waylode campaign start`".to_string())?;
    Ok(CampaignCommand::Start {
        repo,
        campaign_id,
        consent_unattended,
        json: json_flag,
    })
}

fn parse_land(args: &[OsString]) -> Result<CampaignCommand, String> {
    let mut repo = None;
    let mut campaign_id = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode campaign land`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CampaignCommand::Help(USAGE)),
            "--repo" => repo = Some(next_value(args, &mut i, "--repo")?.to_string()),
            "--campaign-id" => {
                campaign_id = Some(next_value(args, &mut i, "--campaign-id")?.to_string())
            }
            "--json" => json_flag = true,
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode campaign land`"
                ))
            }
        }
        i += 1;
    }
    let campaign_id = campaign_id
        .ok_or_else(|| "`--campaign-id` is required for `waylode campaign land`".to_string())?;
    Ok(CampaignCommand::Land {
        repo,
        campaign_id,
        json: json_flag,
    })
}

fn parse_cancel(args: &[OsString]) -> Result<CampaignCommand, String> {
    let mut repo = None;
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
        campaign_id,
        node_id,
        reason,
        json: json_flag,
    })
}

fn emit_json(value: &Value, compact: bool) -> i32 {
    let serialized = if compact {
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
    run_with_launcher(cmd, Arc::new(HeadlessCliCampaignLauncher))
}

/// Executes a parsed `CampaignCommand` using the supplied `launcher` (used by
/// integration tests to exercise the direct CLI without external agent binaries).
pub fn run_with_launcher(cmd: CampaignCommand, launcher: Arc<dyn CampaignNodeLauncher>) -> i32 {
    if let CampaignCommand::Help(text) = cmd {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
        return 0;
    }

    match execute_inner(cmd, launcher) {
        Ok((value, compact, ok)) => {
            let code = emit_json(&value, compact);
            if code != 0 {
                code
            } else if ok {
                0
            } else {
                1
            }
        }
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "waylode campaign: {err}");
            1
        }
    }
}

/// Core execution returning `(json_payload, compact, succeeded)` for both CLI
/// output and direct test assertions.
pub fn execute_inner(
    cmd: CampaignCommand,
    launcher: Arc<dyn CampaignNodeLauncher>,
) -> Result<(Value, bool, bool), String> {
    match cmd {
        CampaignCommand::Help(_) => unreachable!(),
        CampaignCommand::List {
            repo,
            json: compact,
        } => {
            let repo_path = super::resolve_repo_arg(repo.as_deref())?;
            let sups = list_supervisor_records(&repo_path).map_err(|e| e.to_string())?;
            let views: Vec<_> = sups.iter().map(|s| to_dag_view(s, false)).collect();
            Ok((
                json!({
                    "ok": true,
                    "repo_path": repo_path,
                    "campaigns": views,
                }),
                compact,
                true,
            ))
        }
        CampaignCommand::Status {
            repo,
            campaign_id,
            json: compact,
        } => {
            let repo_path = super::resolve_repo_arg(repo.as_deref())?;
            let sup = load_supervisor(&repo_path, &campaign_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("campaign not found: {campaign_id}"))?;
            let view = to_dag_view(&sup, false);
            let summary = sup.summary();
            Ok((
                json!({
                    "ok": true,
                    "repo_path": repo_path,
                    "campaign": view,
                    "summary": summary,
                }),
                compact,
                true,
            ))
        }
        CampaignCommand::Create {
            repo,
            title,
            nodes_json,
            spec_path,
            max_parallel,
            json: compact,
        } => {
            let repo_path = super::resolve_repo_arg(repo.as_deref())?;
            let raw_nodes = if let Some(raw) = nodes_json {
                raw
            } else if let Some(path) = spec_path {
                std::fs::read_to_string(&path)
                    .map_err(|e| format!("failed to read spec file {path}: {e}"))?
            } else {
                return Err("missing `--nodes` or `--spec`".to_string());
            };
            let nodes: Vec<CampaignNodeSpec> = serde_json::from_str(&raw_nodes)
                .map_err(|e| format!("invalid campaign nodes JSON: {e}"))?;
            let sup = create_campaign_draft(&repo_path, title, max_parallel, nodes)
                .map_err(|e| e.into_message())?;
            let view = to_dag_view(&sup, false);
            Ok((
                json!({
                    "ok": true,
                    "repo_path": repo_path,
                    "campaign": view,
                }),
                compact,
                true,
            ))
        }
        CampaignCommand::Start {
            repo,
            campaign_id,
            consent_unattended,
            json: compact,
        } => {
            let consent =
                CampaignConsent::from_acknowledgement(Some(consent_unattended)).map_err(|e| {
                    format!(
                        "{} Pass `--consent-unattended` to confirm.",
                        e.into_message()
                    )
                })?;
            let repo_path = super::resolve_repo_arg(repo.as_deref())?;
            let canon = validate_repo(&repo_path)
                .map_err(|e| e.into_message())?
                .to_string_lossy()
                .into_owned();
            let initial = load_supervisor(&canon, &campaign_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("campaign not found: {campaign_id}"))?;
            let agreed = AgreedCampaign::of(&to_dag_view(&initial, false));
            let runner = Arc::new(CampaignRunner::with_update_emitter(Arc::new(
                move |event| {
                    if let Ok(line) = serde_json::to_string(&event) {
                        let _ = writeln!(std::io::stdout().lock(), "{line}");
                    }
                },
            )));
            runner
                .start_campaign_direct(&canon, &campaign_id, &agreed, launcher, consent)
                .map_err(|e| e.into_message())?;
            while runner.is_live(&canon, &campaign_id) {
                std::thread::sleep(Duration::from_millis(25));
            }
            let final_sup = load_supervisor(&canon, &campaign_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("campaign not found after run: {campaign_id}"))?;
            let view = to_dag_view(&final_sup, false);
            let ok = matches!(view.status.as_str(), "verified" | "landed");
            Ok((
                json!({
                    "ok": ok,
                    "repo_path": canon,
                    "campaign": view,
                }),
                compact,
                ok,
            ))
        }
        CampaignCommand::Land {
            repo,
            campaign_id,
            json: compact,
        } => {
            let repo_path = super::resolve_repo_arg(repo.as_deref())?;
            let runner = Arc::new(CampaignRunner::new());
            let sup = runner
                .land_campaign_direct(&repo_path, &campaign_id)
                .map_err(|e| e.into_message())?;
            let view = to_dag_view(&sup, false);
            Ok((
                json!({
                    "ok": sup.landed,
                    "repo_path": repo_path,
                    "campaign": view,
                }),
                compact,
                sup.landed,
            ))
        }
        CampaignCommand::Cancel {
            repo,
            campaign_id,
            node_id,
            reason,
            json: compact,
        } => {
            let repo_path = super::resolve_repo_arg(repo.as_deref())?;
            let runner = CampaignRunner::new();
            let sup = runner
                .cancel_node(&repo_path, &campaign_id, node_id.as_deref(), reason)
                .map_err(|e| e.into_message())?;
            let view = to_dag_view(&sup, false);
            Ok((
                json!({
                    "ok": true,
                    "repo_path": repo_path,
                    "campaign": view,
                }),
                compact,
                true,
            ))
        }
    }
}
