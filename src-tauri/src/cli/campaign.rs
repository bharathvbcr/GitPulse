// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode campaign` / `wl campaign`: Campaign DAGs through `waylode daemon`,
//! or in this process with `--direct`. Both take the daemon's own RPC path, so
//! the same checks, consent and locks hold either way.

use crate::campaigns::{
    AgreedCampaign, CampaignDagView, CampaignNodeSpec, CampaignRunner, CampaignUpdatedEvent,
};
use crate::daemon::{call_daemon_rpc, call_in_process, DaemonConfig};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "\
waylode campaign — Create, inspect, start, resume, cancel, and land Campaign DAGs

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
    --direct                Run without a daemon; start and resume then last until the
                            campaign stops, and end with exit code 1 unless it is verified
                            or waiting for your commit
    --json                  Emit compact JSON output (with --direct, one line per update)
    -h, --help              Print this help message

CREATE OPTIONS:
    --title <text>          Campaign title (required)
    --max-parallel <n>      Maximum concurrent author nodes (default: 2)
    --nodes-json <json>     JSON array of CampaignNodeSpec objects (also --nodes)
    --spec <path>           Path to JSON file containing CampaignNodeSpec array

MUTATING LIFECYCLE OPTIONS:
    --campaign-id <id>      Campaign identifier (required for status, start, resume, cancel, land)
    --consent-unattended    Explicit human consent required for start, resume, and land
    --node-id <id>          Optional node identifier to cancel
    --reason <text>         Optional cancellation reason
";

const CONSENT_REQUIRED_MSG: &str =
    "Explicit human consent is required: pass `--consent-unattended` to confirm unattended agent execution or branch landing.";

/// Who runs the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Via {
    Daemon { socket: Option<String> },
    Direct,
}

/// What every subcommand takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Common {
    pub repo: Option<String>,
    pub via: Via,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CampaignCommand {
    Help(&'static str),
    Create {
        common: Common,
        title: String,
        max_parallel: usize,
        nodes: Vec<CampaignNodeSpec>,
    },
    List {
        common: Common,
    },
    Status {
        common: Common,
        campaign_id: String,
    },
    Start {
        common: Common,
        campaign_id: String,
        consent_unattended: bool,
    },
    Resume {
        common: Common,
        campaign_id: String,
        consent_unattended: bool,
    },
    Cancel {
        common: Common,
        campaign_id: String,
        node_id: Option<String>,
        reason: Option<String>,
    },
    Land {
        common: Common,
        campaign_id: String,
        consent_unattended: bool,
    },
}

/// The arguments of one subcommand, as `--flag value` and bare `--flag`.
struct Flags {
    verb: &'static str,
    values: Vec<(&'static str, String)>,
    switches: Vec<&'static str>,
}

const COMMON_VALUES: [&str; 2] = ["--repo", "--socket"];
const COMMON_SWITCHES: [&str; 2] = ["--json", "--direct"];

impl Flags {
    /// `None` for `--help`.
    fn read(
        verb: &'static str,
        args: &[OsString],
        values: &[&'static str],
        switches: &[&'static str],
    ) -> Result<Option<Self>, String> {
        let mut out = Self {
            verb,
            values: Vec::new(),
            switches: Vec::new(),
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let arg = arg
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 argument to `waylode campaign {verb}`"))?;
            if matches!(arg, "-h" | "--help") {
                return Ok(None);
            }
            let known = |of: [&'static str; 2], own: &[&'static str]| {
                of.iter().chain(own).copied().find(|f| *f == arg)
            };
            if let Some(switch) = known(COMMON_SWITCHES, switches) {
                out.switches.push(switch);
            } else if let Some(flag) = known(COMMON_VALUES, values) {
                let value = args
                    .next()
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| format!("`{flag}` requires a value"))?;
                out.values.push((flag, value.to_string()));
            } else {
                return Err(format!(
                    "unknown option `{arg}` for `waylode campaign {verb}`"
                ));
            }
        }
        Ok(Some(out))
    }

    fn has(&self, switch: &str) -> bool {
        self.switches.contains(&switch)
    }

    /// The last value given for `flag`.
    fn take(&self, flag: &str) -> Option<String> {
        let given = self.values.iter().rev().find(|(name, _)| *name == flag);
        given.map(|(_, value)| value.clone())
    }

    fn require(&self, flag: &str) -> Result<String, String> {
        self.take(flag)
            .ok_or_else(|| format!("`{flag}` is required for `waylode campaign {}`", self.verb))
    }

    fn common(&self) -> Result<Common, String> {
        let socket = self.take("--socket");
        let via = match (self.has("--direct"), socket) {
            (true, Some(_)) => {
                return Err("pass either `--direct` or `--socket`, not both".to_string())
            }
            (true, None) => Via::Direct,
            (false, socket) => Via::Daemon { socket },
        };
        Ok(Common {
            repo: self.take("--repo"),
            via,
            json: self.has("--json"),
        })
    }
}

pub fn parse(args: &[OsString]) -> Result<CampaignCommand, String> {
    let Some(first) = args.first().and_then(|v| v.to_str()) else {
        return Ok(CampaignCommand::Help(USAGE));
    };
    let rest = &args[1..];
    match first {
        "-h" | "--help" | "help" => Ok(CampaignCommand::Help(USAGE)),
        "create" => parse_create(rest),
        "list" => Ok(match Flags::read("list", rest, &[], &[])? {
            None => CampaignCommand::Help(USAGE),
            Some(flags) => CampaignCommand::List {
                common: flags.common()?,
            },
        }),
        "status" => Ok(
            match Flags::read("status", rest, &["--campaign-id"], &[])? {
                None => CampaignCommand::Help(USAGE),
                Some(flags) => CampaignCommand::Status {
                    common: flags.common()?,
                    campaign_id: flags.require("--campaign-id")?,
                },
            },
        ),
        "start" => parse_consented(rest, "start"),
        "resume" => parse_consented(rest, "resume"),
        "land" => parse_consented(rest, "land"),
        "cancel" => Ok(
            match Flags::read(
                "cancel",
                rest,
                &["--campaign-id", "--node-id", "--reason"],
                &[],
            )? {
                None => CampaignCommand::Help(USAGE),
                Some(flags) => CampaignCommand::Cancel {
                    common: flags.common()?,
                    campaign_id: flags.require("--campaign-id")?,
                    node_id: flags.take("--node-id"),
                    reason: flags.take("--reason"),
                },
            },
        ),
        other => Err(format!(
            "unknown `campaign` subcommand `{other}` (run `waylode campaign --help` for usage)"
        )),
    }
}

fn parse_create(args: &[OsString]) -> Result<CampaignCommand, String> {
    let own = [
        "--title",
        "--max-parallel",
        "--nodes-json",
        "--nodes",
        "--spec",
    ];
    let Some(flags) = Flags::read("create", args, &own, &[])? else {
        return Ok(CampaignCommand::Help(USAGE));
    };
    let common = flags.common()?;
    let title = flags.require("--title")?;
    let max_parallel = match flags.take("--max-parallel") {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| format!("invalid `--max-parallel` value `{raw}`"))?,
        None => 2,
    };
    let inline = flags.take("--nodes-json").or_else(|| flags.take("--nodes"));
    let raw_nodes = match (inline, flags.take("--spec")) {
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
        common,
        title,
        max_parallel,
        nodes,
    })
}

fn parse_consented(args: &[OsString], verb: &'static str) -> Result<CampaignCommand, String> {
    let Some(flags) = Flags::read(verb, args, &["--campaign-id"], &["--consent-unattended"])?
    else {
        return Ok(CampaignCommand::Help(USAGE));
    };
    let common = flags.common()?;
    let campaign_id = flags.require("--campaign-id")?;
    let consent_unattended = flags.has("--consent-unattended");
    if !consent_unattended {
        return Err(CONSENT_REQUIRED_MSG.to_string());
    }
    Ok(match verb {
        "start" => CampaignCommand::Start {
            common,
            campaign_id,
            consent_unattended,
        },
        "resume" => CampaignCommand::Resume {
            common,
            campaign_id,
            consent_unattended,
        },
        _ => CampaignCommand::Land {
            common,
            campaign_id,
            consent_unattended,
        },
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

    let (direct, json) = match &cmd {
        CampaignCommand::Help(_) => (false, false),
        CampaignCommand::Create { common, .. }
        | CampaignCommand::List { common }
        | CampaignCommand::Status { common, .. }
        | CampaignCommand::Start { common, .. }
        | CampaignCommand::Resume { common, .. }
        | CampaignCommand::Cancel { common, .. }
        | CampaignCommand::Land { common, .. } => (common.via == Via::Direct, common.json),
    };
    // A direct run has agents of its own, which an interrupt has to end.
    let _signals = direct.then(crate::procguard::install_signal_handlers);
    match execute(cmd, direct_config(json)) {
        Ok(value) => {
            let printed = emit_result(&value, json);
            if direct && printed == 0 && ended_badly(&value) {
                1
            } else {
                printed
            }
        }
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "waylode campaign: {err}");
            1
        }
    }
}

/// Whether a campaign stopped without a result a person can go on with.
fn ended_badly(value: &Value) -> bool {
    matches!(
        value.get("status").and_then(Value::as_str),
        Some("failed" | "interrupted")
    )
}

/// What a `--direct` command runs on: a runner of this process that says each
/// change, as a JSON line on stdout or in words on stderr.
fn direct_config(json: bool) -> DaemonConfig {
    let runner =
        CampaignRunner::with_update_emitter(Arc::new(move |update: CampaignUpdatedEvent| {
            if json {
                if let Ok(line) = serde_json::to_string(&json!({
                    "event": crate::campaigns::CAMPAIGN_UPDATED_EVENT,
                    "campaign": update.campaign,
                })) {
                    let _ = writeln!(std::io::stdout().lock(), "{line}");
                }
                return;
            }
            let steps: Vec<String> = update
                .campaign
                .nodes
                .iter()
                .map(|n| format!("{} {}", n.id, n.status))
                .collect();
            let _ = writeln!(
                std::io::stderr().lock(),
                "{}: {} ({})",
                update.campaign.id,
                update.campaign.status,
                steps.join(", ")
            );
        }));
    DaemonConfig {
        campaign_runner: Some(Arc::new(runner)),
        ..DaemonConfig::new(None)
    }
}

/// Runs `cmd`. `direct` is what a `--direct` one runs on.
pub fn execute(cmd: CampaignCommand, direct: DaemonConfig) -> Result<Value, String> {
    let call = |common: &Common, method: &str, params: Value| match &common.via {
        Via::Daemon { socket } => call_daemon_rpc(method, params, socket.as_deref().map(Path::new)),
        Via::Direct => call_in_process(method, params, &direct),
    };
    match cmd {
        CampaignCommand::Help(text) => Ok(json!({ "usage": text })),
        CampaignCommand::Create {
            common,
            title,
            max_parallel,
            nodes,
        } => {
            let repo_path = resolve_repo_arg(common.repo.clone())?;
            call(
                &common,
                "campaign.create",
                json!({
                    "repo_path": repo_path,
                    "title": title,
                    "max_parallel": max_parallel,
                    "nodes": nodes,
                }),
            )
        }
        CampaignCommand::List { common } => {
            let repo_path = resolve_repo_arg(common.repo.clone())?;
            call(&common, "campaign.list", json!({ "repo_path": repo_path }))
        }
        CampaignCommand::Status {
            common,
            campaign_id,
        } => {
            let repo_path = resolve_repo_arg(common.repo.clone())?;
            call(
                &common,
                "campaign.status",
                json!({ "repo_path": repo_path, "campaign_id": campaign_id }),
            )
        }
        CampaignCommand::Start {
            common,
            campaign_id,
            consent_unattended,
        } => run_campaign(
            &call,
            &direct,
            &common,
            "campaign.start",
            &campaign_id,
            consent_unattended,
        ),
        CampaignCommand::Resume {
            common,
            campaign_id,
            consent_unattended,
        } => run_campaign(
            &call,
            &direct,
            &common,
            "campaign.resume",
            &campaign_id,
            consent_unattended,
        ),
        CampaignCommand::Cancel {
            common,
            campaign_id,
            node_id,
            reason,
        } => {
            let repo_path = resolve_repo_arg(common.repo.clone())?;
            call(
                &common,
                "campaign.cancel",
                json!({
                    "repo_path": repo_path,
                    "campaign_id": campaign_id,
                    "node_id": node_id,
                    "reason": reason,
                }),
            )
        }
        CampaignCommand::Land {
            common,
            campaign_id,
            consent_unattended,
        } => {
            if !consent_unattended {
                return Err(CONSENT_REQUIRED_MSG.to_string());
            }
            let repo_path = resolve_repo_arg(common.repo.clone())?;
            call(
                &common,
                "campaign.land",
                json!({
                    "repo_path": repo_path,
                    "campaign_id": campaign_id,
                    "acknowledged": true,
                }),
            )
        }
    }
}

/// Starts or resumes a campaign as it reads now. A daemon goes on by itself; a
/// direct run is this process, which stays until the campaign stops.
fn run_campaign(
    call: &dyn Fn(&Common, &str, Value) -> Result<Value, String>,
    direct: &DaemonConfig,
    common: &Common,
    method: &str,
    campaign_id: &str,
    consent_unattended: bool,
) -> Result<Value, String> {
    if !consent_unattended {
        return Err(CONSENT_REQUIRED_MSG.to_string());
    }
    let repo_path = resolve_repo_arg(common.repo.clone())?;
    let which = json!({ "repo_path": repo_path, "campaign_id": campaign_id });
    let view: CampaignDagView =
        serde_json::from_value(call(common, "campaign.status", which.clone())?)
            .map_err(|e| format!("invalid campaign.status payload: {e}"))?;
    let started = call(
        common,
        method,
        json!({
            "repo_path": repo_path,
            "campaign_id": campaign_id,
            "agreed": AgreedCampaign::of(&view),
            "acknowledged": true,
        }),
    )?;
    let (Via::Direct, Some(runner)) = (&common.via, &direct.campaign_runner) else {
        return Ok(started);
    };
    while runner.is_live(&view.repo_path, campaign_id) {
        std::thread::sleep(Duration::from_millis(100));
    }
    call(common, "campaign.status", which)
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
                common: Common { json: true, .. },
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
    #[test]
    fn direct_needs_no_daemon_and_excludes_a_socket() {
        let parsed = parse(&os(&["list", "--direct", "--repo", "/tmp/r"])).unwrap();
        assert!(matches!(
            parsed,
            CampaignCommand::List {
                common: Common {
                    via: Via::Direct,
                    ..
                }
            }
        ));
        let err = parse(&os(&["list", "--direct", "--socket", "/tmp/s"])).unwrap_err();
        assert!(err.contains("not both"), "{err}");
        // Without it a daemon is asked, and consent is needed either way.
        let err = parse(&os(&["land", "--direct", "--campaign-id", "c1"])).unwrap_err();
        assert!(err.contains("--consent-unattended"), "{err}");
        assert!(parse(&os(&["list", "--nope"])).is_err());
        assert!(parse(&os(&["list", "--repo"])).is_err());
    }

    #[test]
    fn nodes_is_another_name_for_nodes_json() {
        let nodes = r#"[{"id":"a","title":"A","launcher":"claude","role":"author"}]"#;
        let parsed = parse(&os(&["create", "--title", "T", "--nodes", nodes])).unwrap();
        assert!(matches!(
            parsed,
            CampaignCommand::Create { nodes, .. } if nodes.len() == 1
        ));
    }
}
