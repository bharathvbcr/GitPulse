// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unified `waylode` CLI dispatch (`status`, `commit-graph`, `doctor`, `open`, `worktree`, `daemon`, `campaign`, `workspace`, `pr`, `policy`, `update`, `a2a`).

pub mod a2a;
pub mod best_of_n;
pub mod campaign;
pub mod commit_graph;
pub mod conflict;
pub mod daemon;
pub mod doctor;
pub mod open;
pub mod policy;
pub mod pr;
pub mod proposals;
pub mod provenance;
pub mod status;
pub mod update;
pub mod workspace;
pub mod worktree;

use std::ffi::OsString;
use std::io::Write;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Status {
        repo: Option<String>,
        json: bool,
    },
    CommitGraph {
        repo: Option<String>,
        limit: usize,
        json: bool,
    },
    Doctor {
        fix: bool,
        json: bool,
    },
    Open {
        path: String,
    },
    Worktree {
        args: Vec<OsString>,
    },
    Daemon {
        serve_stdio: bool,
        listen: bool,
        socket: Option<String>,
        repo: Option<String>,
    },
    BestOfN(best_of_n::BestOfNCommand),
    Campaign(campaign::CampaignCommand),
    Conflict(conflict::ConflictCommand),
    Proposals(proposals::ProposalsCommand),
    Workspace(workspace::WorkspaceCommand),
    Pr(pr::PrCommand),
    Provenance(provenance::ProvenanceCommand),
    Landed(provenance::LandedCommand),
    Update(update::UpdateCommand),
    Policy(policy::PolicyCommand),
    A2a(a2a::A2aCommand),
    ManviFaultSuite(crate::harness::fault_suite::FaultSuiteConfig),
    Help(&'static str),
}

const STATUS_USAGE: &str = "\
waylode status — Show Waylode, sandbox, harness, and repository status

USAGE:
    waylode status [--repo <path>] [--json]

OPTIONS:
    --repo <path>    Repository path (defaults to current git checkout if any)
    --json           Emit machine-readable JSON
    -h, --help       Print this help message
";

const COMMIT_GRAPH_USAGE: &str = "\
waylode commit-graph — Walk history, solve commit-graph lanes, and encode wire payload

USAGE:
    waylode commit-graph [--repo <path>] [--limit <n>] [--json]

OPTIONS:
    --repo <path>    Repository path (defaults to current git checkout if any)
    --limit <n>      Maximum commits to walk and solve (default: 2000)
    --json           Emit machine-readable JSON summary
    -h, --help       Print this help message
";

const DOCTOR_USAGE: &str = "\
waylode doctor — Check companion binaries, stale MCP servers, duplicates, and OS sandbox

USAGE:
    waylode doctor [--fix] [--json]

OPTIONS:
    --fix            Terminate stale MCP servers (SIGTERM) and add WAYLODE_MCP_NO_DEVMAP=1
                     where devmap mcp is co-installed
    --json           Emit machine-readable JSON diagnostics
    -h, --help       Print this help message
";

const OPEN_USAGE: &str = "\
waylode open — Open a repository or directory in the Waylode desktop app

USAGE:
    waylode open <path>

OPTIONS:
    -h, --help       Print this help message
";

const DAEMON_USAGE: &str = "\
waylode daemon — Run Waylode as a headless workspace daemon over stdio or Unix socket

USAGE:
    waylode daemon --serve-stdio [--repo <path>]
    waylode daemon --listen [--socket <path>] [--repo <path>]

OPTIONS:
    --serve-stdio    Serve waylode-daemon/v1 NDJSON JSON-RPC over stdin/stdout
    --listen         Serve waylode-daemon/v1 NDJSON JSON-RPC over a local Unix socket
    --socket <path>  Socket path override for --listen
    --repo <path>    Default repository path (must be trusted)
    -h, --help       Print this help message
";

const MANVI_FAULT_SUITE_USAGE: &str = "\
waylode manvi-fault-suite — Run the repeatable Manvi host-plane fault and soak suite

USAGE:
    waylode manvi-fault-suite --candidate <path> [options]

OPTIONS:
    --candidate <path>          Path to candidate manvi binary (required)
    --baseline <path>           Optional path to pinned release manvi binary for comparison
    --soak-seconds <secs>       Soak test duration in seconds (default: 10)
    --json-out <path>           Write structured JSON report to <path>
    --markdown-out <path>       Write Markdown summary to <path>
    --platform-override <os>    Override detected OS name (linux|macos; for testing)
    -h, --help                  Print this help message
";

/// Parses unified CLI subcommands from `args` (excluding `argv[0]`).
///
/// Returns `None` when `args` does not name a CLI subcommand so GUI launches,
/// LaunchServices `-psn_*`, `--cleaner-due`, `--background`, and bare paths
/// fall through to the desktop app unchanged.
pub fn parse_args(args: &[OsString]) -> Option<Result<CliCommand, String>> {
    let first = args.first()?.to_str()?;
    let rest = &args[1..];
    match first {
        "status" => Some(parse_status(rest)),
        "commit-graph" => Some(parse_commit_graph(rest)),
        "doctor" => Some(parse_doctor(rest)),
        "open" => Some(parse_open(rest)),
        "worktree" => Some(Ok(CliCommand::Worktree {
            args: if rest.is_empty() {
                vec![OsString::from("--help")]
            } else {
                rest.to_vec()
            },
        })),
        "daemon" => Some(parse_daemon(rest)),
        "campaign" => Some(campaign::parse(rest).map(CliCommand::Campaign)),
        "best-of-n" => Some(best_of_n::parse(rest).map(CliCommand::BestOfN)),
        "conflict" => Some(conflict::parse(rest).map(CliCommand::Conflict)),
        "proposals" => Some(proposals::parse(rest).map(CliCommand::Proposals)),
        "workspace" => Some(workspace::parse(rest).map(CliCommand::Workspace)),
        "pr" => Some(pr::parse(rest).map(CliCommand::Pr)),
        "provenance" => Some(provenance::parse_provenance(rest).map(CliCommand::Provenance)),
        "landed" => Some(provenance::parse_landed(rest).map(CliCommand::Landed)),
        "policy" => Some(policy::parse(rest).map(CliCommand::Policy)),
        "update" => Some(update::parse(rest).map(CliCommand::Update)),
        "a2a" => Some(a2a::parse(rest).map(CliCommand::A2a)),
        "manvi-fault-suite" => Some(parse_manvi_fault_suite(rest)),
        _ => None,
    }
}

fn parse_status(args: &[OsString]) -> Result<CliCommand, String> {
    let mut repo: Option<String> = None;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode status`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(STATUS_USAGE)),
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
            other => return Err(format!("unknown option `{other}` for `waylode status`")),
        }
        i += 1;
    }
    Ok(CliCommand::Status { repo, json })
}

fn parse_commit_graph(args: &[OsString]) -> Result<CliCommand, String> {
    let mut repo: Option<String> = None;
    let mut limit = commit_graph::DEFAULT_LIMIT;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode commit-graph`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(COMMIT_GRAPH_USAGE)),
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
            "--limit" => {
                let raw = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--limit` requires a positive integer".to_string())?;
                let parsed = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid `--limit` value `{raw}`"))?;
                if parsed == 0 {
                    return Err("`--limit` must be greater than zero".to_string());
                }
                limit = parsed;
                i += 1;
            }
            _ if arg.starts_with("--limit=") => {
                let raw = &arg["--limit=".len()..];
                let parsed = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid `--limit=` value `{raw}`"))?;
                if parsed == 0 {
                    return Err("`--limit` must be greater than zero".to_string());
                }
                limit = parsed;
            }
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode commit-graph`"
                ))
            }
        }
        i += 1;
    }
    Ok(CliCommand::CommitGraph { repo, limit, json })
}

fn parse_doctor(args: &[OsString]) -> Result<CliCommand, String> {
    let mut fix = false;
    let mut json = false;
    for arg_os in args {
        let arg = arg_os
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode doctor`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(DOCTOR_USAGE)),
            "--fix" => fix = true,
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `waylode doctor`")),
        }
    }
    Ok(CliCommand::Doctor { fix, json })
}

fn parse_open(args: &[OsString]) -> Result<CliCommand, String> {
    let mut path: Option<String> = None;
    for arg_os in args {
        let arg = arg_os
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode open`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(OPEN_USAGE)),
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}` for `waylode open`"));
            }
            other => {
                if path.is_some() {
                    return Err("`waylode open` accepts exactly one <path>".to_string());
                }
                path = Some(other.to_string());
            }
        }
    }
    let path = path.ok_or_else(|| "`waylode open` requires a <path> argument".to_string())?;
    Ok(CliCommand::Open { path })
}

fn parse_daemon(args: &[OsString]) -> Result<CliCommand, String> {
    let mut serve_stdio = false;
    let mut listen = false;
    let mut socket: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode daemon`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(DAEMON_USAGE)),
            "--serve-stdio" => serve_stdio = true,
            "--listen" => listen = true,
            "--socket" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--socket` requires a path argument".to_string())?;
                if val.is_empty() {
                    return Err("`--socket` requires a non-empty path".to_string());
                }
                socket = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--socket=") => {
                let val = &arg["--socket=".len()..];
                if val.is_empty() {
                    return Err("`--socket=` requires a non-empty path".to_string());
                }
                socket = Some(val.to_string());
            }
            "--repo" => {
                let val = args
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
            other => return Err(format!("unknown option `{other}` for `waylode daemon`")),
        }
        i += 1;
    }
    if serve_stdio && listen {
        return Err("`--serve-stdio` and `--listen` cannot be combined".to_string());
    }
    if !serve_stdio && !listen {
        return Err(
            "`waylode daemon` requires `--serve-stdio` or `--listen` (run `waylode daemon --help` for usage)"
                .to_string(),
        );
    }
    if serve_stdio && socket.is_some() {
        return Err("`--socket` is only valid with `--listen`".to_string());
    }
    Ok(CliCommand::Daemon {
        serve_stdio,
        listen,
        socket,
        repo,
    })
}

fn parse_manvi_fault_suite(args: &[OsString]) -> Result<CliCommand, String> {
    let mut candidate: Option<std::path::PathBuf> = None;
    let mut baseline: Option<std::path::PathBuf> = None;
    let mut soak_seconds: u64 = 10;
    let mut json_out: Option<std::path::PathBuf> = None;
    let mut markdown_out: Option<std::path::PathBuf> = None;
    let mut platform_override: Option<String> = None;

    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode manvi-fault-suite`".to_string())?;
        let next_val = |idx: &mut usize, flag: &str| -> Result<String, String> {
            let val = args
                .get(*idx + 1)
                .and_then(|v| v.to_str())
                .ok_or_else(|| format!("`{flag}` requires a value"))?;
            if val.is_empty() {
                return Err(format!("`{flag}` requires a non-empty value"));
            }
            *idx += 1;
            Ok(val.to_string())
        };
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(MANVI_FAULT_SUITE_USAGE)),
            "--candidate" => {
                candidate = Some(std::path::PathBuf::from(next_val(&mut i, "--candidate")?))
            }
            "--baseline" => {
                baseline = Some(std::path::PathBuf::from(next_val(&mut i, "--baseline")?))
            }
            "--soak-seconds" => {
                let raw = next_val(&mut i, "--soak-seconds")?;
                soak_seconds = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid `--soak-seconds` value `{raw}`"))?;
            }
            "--json-out" => {
                json_out = Some(std::path::PathBuf::from(next_val(&mut i, "--json-out")?))
            }
            "--markdown-out" => {
                markdown_out = Some(std::path::PathBuf::from(next_val(
                    &mut i,
                    "--markdown-out",
                )?))
            }
            "--platform-override" => {
                platform_override = Some(next_val(&mut i, "--platform-override")?)
            }
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode manvi-fault-suite`"
                ))
            }
        }
        i += 1;
    }

    // Check platform before requiring --candidate so unsupported OSes fail immediately.
    let target_os = platform_override.as_deref().unwrap_or(std::env::consts::OS);
    crate::harness::fault_suite::ensure_supported_platform(target_os)?;

    let candidate = candidate
        .ok_or_else(|| "`waylode manvi-fault-suite` requires `--candidate <path>`".to_string())?;
    Ok(CliCommand::ManviFaultSuite(
        crate::harness::fault_suite::FaultSuiteConfig {
            candidate,
            baseline,
            soak_seconds,
            json_out,
            markdown_out,
            platform_override,
        },
    ))
}

/// Executes a parsed CLI command and returns the process exit code.
pub fn execute(cmd: CliCommand) -> i32 {
    let code = run(cmd);
    if let Some(note) = crate::engine::process::where_it_is_written() {
        let _ = writeln!(std::io::stderr().lock(), "{note}");
    }
    code
}

fn run(cmd: CliCommand) -> i32 {
    match cmd {
        CliCommand::Help(text) => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            0
        }
        CliCommand::Status { repo, json } => status::run(repo.as_deref(), json),
        CliCommand::CommitGraph { repo, limit, json } => {
            commit_graph::run(repo.as_deref(), limit, json)
        }
        CliCommand::Doctor { fix, json } => doctor::run(fix, json),
        CliCommand::Open { path } => open::run(&path),
        CliCommand::Worktree { args } => worktree::run(&args),
        CliCommand::Daemon {
            serve_stdio,
            listen,
            socket,
            repo,
        } => daemon::run(serve_stdio, listen, socket.as_deref(), repo.as_deref()),
        CliCommand::BestOfN(sub) => best_of_n::run(sub),
        CliCommand::Campaign(sub) => campaign::run(sub),
        CliCommand::Conflict(sub) => conflict::run(sub),
        CliCommand::Proposals(sub) => proposals::run(sub),
        CliCommand::Workspace(sub) => workspace::run(sub),
        CliCommand::Pr(sub) => pr::run(sub),
        CliCommand::Provenance(sub) => provenance::run_provenance(sub),
        CliCommand::Landed(sub) => provenance::run_landed(sub),
        CliCommand::Update(sub) => update::run(sub),
        CliCommand::Policy(sub) => policy::run(sub),
        CliCommand::A2a(sub) => a2a::run(sub),
        CliCommand::ManviFaultSuite(cfg) => match crate::harness::fault_suite::run_suite(&cfg) {
            Ok(report) => {
                let summary = crate::harness::fault_suite::render_markdown_summary(&report);
                let _ = writeln!(std::io::stdout().lock(), "{summary}");
                if report.passed {
                    0
                } else {
                    1
                }
            }
            Err(err) => {
                let _ = writeln!(std::io::stderr().lock(), "manvi-fault-suite: {err}");
                2
            }
        },
    }
}

/// The repository a command is about: the one given, else the current directory.
fn resolve_repo_arg(repo: Option<&str>) -> Result<String, String> {
    if let Some(path) = repo.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(path.to_string());
    }
    std::env::current_dir()
        .map_err(|e| format!("cannot determine current directory: {e}"))?
        .to_str()
        .map(str::to_string)
        .ok_or_else(|| "current directory path is not valid UTF-8".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn non_subcommand_args_fall_through_to_gui() {
        assert!(parse_args(&os(&[])).is_none());
        assert!(parse_args(&os(&["/tmp/some/repo"])).is_none());
        assert!(parse_args(&os(&["-psn_0_1234"])).is_none());
        assert!(parse_args(&os(&["--background"])).is_none());
        assert!(parse_args(&os(&["--cleaner-due"])).is_none());
    }

    #[test]
    fn parses_status_options() {
        assert_eq!(
            parse_args(&os(&["status", "--repo", "/tmp/r", "--json"])),
            Some(Ok(CliCommand::Status {
                repo: Some("/tmp/r".into()),
                json: true,
            }))
        );
        assert_eq!(
            parse_args(&os(&["status", "--repo=/tmp/r2"])),
            Some(Ok(CliCommand::Status {
                repo: Some("/tmp/r2".into()),
                json: false,
            }))
        );
        assert!(matches!(
            parse_args(&os(&["status", "--bogus"])),
            Some(Err(_))
        ));
    }

    #[test]
    fn parses_commit_graph_options() {
        assert_eq!(
            parse_args(&os(&[
                "commit-graph",
                "--repo",
                "/tmp/r",
                "--limit",
                "2000",
                "--json"
            ])),
            Some(Ok(CliCommand::CommitGraph {
                repo: Some("/tmp/r".into()),
                limit: 2000,
                json: true,
            }))
        );
        assert_eq!(
            parse_args(&os(&["commit-graph", "--repo=/tmp/r2", "--limit=500"])),
            Some(Ok(CliCommand::CommitGraph {
                repo: Some("/tmp/r2".into()),
                limit: 500,
                json: false,
            }))
        );
        assert!(matches!(
            parse_args(&os(&["commit-graph", "--limit", "0"])),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_args(&os(&["commit-graph", "--bogus"])),
            Some(Err(_))
        ));
    }

    #[test]
    fn parses_doctor_options() {
        assert_eq!(
            parse_args(&os(&["doctor", "--fix", "--json"])),
            Some(Ok(CliCommand::Doctor {
                fix: true,
                json: true,
            }))
        );
        assert_eq!(
            parse_args(&os(&["doctor"])),
            Some(Ok(CliCommand::Doctor {
                fix: false,
                json: false,
            }))
        );
        assert!(matches!(
            parse_args(&os(&["doctor", "--unknown"])),
            Some(Err(_))
        ));
    }

    #[test]
    fn parses_open_and_worktree() {
        assert_eq!(
            parse_args(&os(&["open", "."])),
            Some(Ok(CliCommand::Open { path: ".".into() }))
        );
        assert!(matches!(parse_args(&os(&["open"])), Some(Err(_))));
        assert!(matches!(parse_args(&os(&["open", "a", "b"])), Some(Err(_))));
        assert_eq!(
            parse_args(&os(&["worktree", "status", "--repo", "/tmp/r", "--json"])),
            Some(Ok(CliCommand::Worktree {
                args: os(&["status", "--repo", "/tmp/r", "--json"]),
            }))
        );
        assert_eq!(
            parse_args(&os(&["worktree"])),
            Some(Ok(CliCommand::Worktree {
                args: os(&["--help"]),
            }))
        );
    }

    #[test]
    fn parses_daemon_options() {
        assert_eq!(
            parse_args(&os(&["daemon", "--serve-stdio"])),
            Some(Ok(CliCommand::Daemon {
                serve_stdio: true,
                listen: false,
                socket: None,
                repo: None,
            }))
        );
        assert_eq!(
            parse_args(&os(&["daemon", "--serve-stdio", "--repo", "/srv/app"])),
            Some(Ok(CliCommand::Daemon {
                serve_stdio: true,
                listen: false,
                socket: None,
                repo: Some("/srv/app".into()),
            }))
        );
        assert_eq!(
            parse_args(&os(&["daemon", "--serve-stdio", "--repo=/srv/app2"])),
            Some(Ok(CliCommand::Daemon {
                serve_stdio: true,
                listen: false,
                socket: None,
                repo: Some("/srv/app2".into()),
            }))
        );
        assert_eq!(
            parse_args(&os(&["daemon", "--listen", "--socket", "/tmp/wl.sock"])),
            Some(Ok(CliCommand::Daemon {
                serve_stdio: false,
                listen: true,
                socket: Some("/tmp/wl.sock".into()),
                repo: None,
            }))
        );
        assert!(matches!(
            parse_args(&os(&["daemon", "--help"])),
            Some(Ok(CliCommand::Help(_)))
        ));
        assert!(matches!(parse_args(&os(&["daemon"])), Some(Err(_))));
        assert!(matches!(
            parse_args(&os(&["daemon", "--serve-stdio", "--repo"])),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_args(&os(&["daemon", "--serve-stdio", "--repo="])),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_args(&os(&["daemon", "--serve-stdio", "--bogus"])),
            Some(Err(_))
        ));
    }

    #[test]
    fn parses_workspace_pack_and_unpack() {
        assert_eq!(
            parse_args(&os(&[
                "workspace",
                "pack",
                "--repo",
                "/tmp/a",
                "--out",
                "/tmp/a.waylode-pack",
                "--include-refs",
                "--json"
            ])),
            Some(Ok(CliCommand::Workspace(
                workspace::WorkspaceCommand::Pack {
                    repo: Some("/tmp/a".into()),
                    out: "/tmp/a.waylode-pack".into(),
                    profile_dir: None,
                    include_refs: true,
                    json: true,
                }
            )))
        );
        assert_eq!(
            parse_args(&os(&[
                "workspace",
                "unpack",
                "--in=/tmp/a.waylode-pack",
                "--repo=/tmp/b",
                "--profile-dir=/tmp/prof",
                "--force"
            ])),
            Some(Ok(CliCommand::Workspace(
                workspace::WorkspaceCommand::Unpack {
                    archive: "/tmp/a.waylode-pack".into(),
                    repo: Some("/tmp/b".into()),
                    profile_dir: Some("/tmp/prof".into()),
                    force: true,
                    json: false,
                }
            )))
        );
        assert!(matches!(
            parse_args(&os(&["workspace"])),
            Some(Ok(CliCommand::Workspace(
                workspace::WorkspaceCommand::Help(_)
            )))
        ));
        assert!(matches!(
            parse_args(&os(&["workspace", "pack"])),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_args(&os(&["workspace", "unpack"])),
            Some(Err(_))
        ));
    }

    #[test]
    fn parses_workspace_options() {
        assert_eq!(
            parse_args(&os(&[
                "workspace",
                "export",
                "--repo",
                "/vm-a/repo",
                "--output",
                "/tmp/ws.tar",
                "--no-index",
                "--json"
            ])),
            Some(Ok(CliCommand::Workspace(
                workspace::WorkspaceCommand::Export {
                    repo: Some("/vm-a/repo".into()),
                    output: "/tmp/ws.tar".into(),
                    config_dir: None,
                    include_index: false,
                    json: true,
                }
            )))
        );
        assert_eq!(
            parse_args(&os(&[
                "workspace",
                "import",
                "--archive=/tmp/ws.tar",
                "--repo=/vm-b/repo",
                "--no-replace"
            ])),
            Some(Ok(CliCommand::Workspace(
                workspace::WorkspaceCommand::Import {
                    archive: "/tmp/ws.tar".into(),
                    repo: Some("/vm-b/repo".into()),
                    config_dir: None,
                    no_replace: true,
                    json: false,
                }
            )))
        );
        assert_eq!(
            parse_args(&os(&[
                "workspace",
                "rebind",
                "--old-root",
                "/vm-a/repo",
                "--new-root",
                "/vm-b/repo",
                "--config-dir",
                "/vm-b/config"
            ])),
            Some(Ok(CliCommand::Workspace(
                workspace::WorkspaceCommand::Rebind {
                    old_root: "/vm-a/repo".into(),
                    new_root: "/vm-b/repo".into(),
                    old_common_git_dir: None,
                    config_dir: Some("/vm-b/config".into()),
                    json: false,
                }
            )))
        );
        assert_eq!(
            parse_args(&os(&[
                "workspace",
                "rebind",
                "--old-root",
                "/vm-a/wt",
                "--new-root",
                "/vm-b/repo",
                "--old-common-git-dir",
                "/vm-a/repo/.git",
            ])),
            Some(Ok(CliCommand::Workspace(
                workspace::WorkspaceCommand::Rebind {
                    old_root: "/vm-a/wt".into(),
                    new_root: "/vm-b/repo".into(),
                    old_common_git_dir: Some("/vm-a/repo/.git".into()),
                    config_dir: None,
                    json: false,
                }
            )))
        );
        assert_eq!(
            parse_args(&os(&[
                "workspace",
                "rebind",
                "--old-root=/vm-a/wt",
                "--new-root=/vm-b/repo",
                "--old-common-git-dir=/vm-a/repo/.git",
            ])),
            Some(Ok(CliCommand::Workspace(
                workspace::WorkspaceCommand::Rebind {
                    old_root: "/vm-a/wt".into(),
                    new_root: "/vm-b/repo".into(),
                    old_common_git_dir: Some("/vm-a/repo/.git".into()),
                    config_dir: None,
                    json: false,
                }
            )))
        );
        assert!(matches!(
            parse_args(&os(&["workspace", "rebind", "--old-root", "/vm-a/repo"])),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_args(&os(&["workspace", "bogus"])),
            Some(Err(_))
        ));
    }

    #[test]
    fn parses_update_options() {
        assert_eq!(
            parse_args(&os(&["update", "check", "--json"])),
            Some(Ok(CliCommand::Update(update::UpdateCommand::Check {
                json: true,
                channel: None,
                manifest: None,
                pubkey: None,
            })))
        );
        assert_eq!(
            parse_args(&os(&["update", "apply", "--yes", "--json"])),
            Some(Ok(CliCommand::Update(update::UpdateCommand::Apply {
                yes: true,
                force: false,
                json: true,
                channel: None,
                manifest: None,
                pubkey: None,
                bin_dir: None,
                payload: None,
            })))
        );
        assert!(matches!(
            parse_args(&os(&["update", "--help"])),
            Some(Ok(CliCommand::Update(update::UpdateCommand::Help(_))))
        ));
        assert!(matches!(
            parse_args(&os(&["update", "bogus"])),
            Some(Err(_))
        ));
    }

    #[test]
    fn parses_conflict_and_proposals_commands() {
        assert!(matches!(
            parse_args(&os(&[
                "conflict",
                "preview",
                "--repo",
                "/tmp/repo",
                "--file",
                "src/lib.rs",
                "--json"
            ])),
            Some(Ok(CliCommand::Conflict(
                conflict::ConflictCommand::Preview { .. }
            )))
        ));
        assert!(matches!(
            parse_args(&os(&[
                "conflict",
                "apply",
                "--repo",
                "/tmp/repo",
                "--revision",
                "src/lib.rs=abc123",
                "--json"
            ])),
            Some(Ok(CliCommand::Conflict(
                conflict::ConflictCommand::Apply { .. }
            )))
        ));
        assert!(matches!(
            parse_args(&os(&[
                "proposals",
                "read",
                "--repo",
                "/tmp/repo",
                "--ref",
                "refs/gitpulse/proposals/0123456789abcdef/1234",
                "--json"
            ])),
            Some(Ok(CliCommand::Proposals(
                proposals::ProposalsCommand::Read(_)
            )))
        ));
        assert!(matches!(
            parse_args(&os(&[
                "proposals",
                "land",
                "--repo",
                "/tmp/repo",
                "--ref",
                "refs/gitpulse/proposals/0123456789abcdef/1234",
                "--target",
                "main",
                "--resolutions-json",
                "[{\"file_path\":\"src/lib.rs\",\"choice\":\"content\",\"content\":\"ok\\n\"}]",
                "--session-json",
                "{\"session_id\":\"s1\",\"actor_kind\":\"claude\"}",
                "--resolver-session-json",
                "{\"session_id\":\"s2\",\"actor_kind\":\"codex\"}",
                "--json"
            ])),
            Some(Ok(CliCommand::Proposals(
                proposals::ProposalsCommand::Land(_)
            )))
        ));
        assert!(matches!(
            parse_args(&os(&[
                "proposals",
                "drop",
                "--repo",
                "/tmp/repo",
                "--ref",
                "refs/gitpulse/proposals/0123456789abcdef/1234",
                "--json"
            ])),
            Some(Ok(CliCommand::Proposals(
                proposals::ProposalsCommand::Drop(_)
            )))
        ));
    }
}
