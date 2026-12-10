//! Unified `waylode` CLI dispatch (`status`, `doctor`, `open`, `worktree`, `daemon`, `routine`).

pub mod daemon;
pub mod doctor;
pub mod open;
pub mod routine;
pub mod status;
pub mod worktree;

use std::ffi::OsString;
use std::io::Write;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Status {
        repo: Option<String>,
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
        repo: Option<String>,
    },
    RoutineRun {
        routine_id: String,
        json: bool,
        timeout_secs: Option<u64>,
    },
    RoutineList {
        json: bool,
    },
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
waylode daemon — Run Waylode as a headless workspace daemon over stdio NDJSON

USAGE:
    waylode daemon --serve-stdio [--repo <path>]

OPTIONS:
    --serve-stdio    Serve waylode-daemon/v1 NDJSON JSON-RPC over stdin/stdout
    --repo <path>    Default repository path (must be trusted)
    -h, --help       Print this help message
";

const ROUTINE_USAGE: &str = "\
waylode routine — Run or list saved Waylode routines headlessly

USAGE:
    waylode routine run <routine_id> [--timeout <secs>] [--json]
    waylode routine list [--json]

OPTIONS:
    --timeout <secs> Maximum seconds to wait for the managed run to finish (default: 1800)
    --json           Emit machine-readable JSON
    -h, --help       Print this help message

EXIT CODES:
    0  Routine completed successfully
    1  Routine failed, not found, or timed out
    2  Invalid CLI usage
    3  Repository is untrusted (no worktree created)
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
        "routine" => Some(parse_routine(rest)),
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
    let mut repo: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode daemon`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(DAEMON_USAGE)),
            "--serve-stdio" => serve_stdio = true,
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
    if !serve_stdio {
        return Err(
            "`waylode daemon` requires `--serve-stdio` (run `waylode daemon --help` for usage)"
                .to_string(),
        );
    }
    Ok(CliCommand::Daemon { serve_stdio, repo })
}

fn parse_routine(args: &[OsString]) -> Result<CliCommand, String> {
    let Some(first_os) = args.first() else {
        return Ok(CliCommand::Help(ROUTINE_USAGE));
    };
    let first = first_os
        .to_str()
        .ok_or_else(|| "non-UTF-8 argument to `waylode routine`".to_string())?;
    let rest = &args[1..];
    match first {
        "-h" | "--help" => Ok(CliCommand::Help(ROUTINE_USAGE)),
        "list" => {
            let mut json = false;
            for arg_os in rest {
                let arg = arg_os
                    .to_str()
                    .ok_or_else(|| "non-UTF-8 argument to `waylode routine list`".to_string())?;
                match arg {
                    "-h" | "--help" => return Ok(CliCommand::Help(ROUTINE_USAGE)),
                    "--json" => json = true,
                    other => {
                        return Err(format!(
                            "unknown option `{other}` for `waylode routine list`"
                        ));
                    }
                }
            }
            Ok(CliCommand::RoutineList { json })
        }
        "run" => {
            let mut routine_id: Option<String> = None;
            let mut json = false;
            let mut timeout_secs: Option<u64> = None;
            let mut i = 0usize;
            while i < rest.len() {
                let arg = rest[i]
                    .to_str()
                    .ok_or_else(|| "non-UTF-8 argument to `waylode routine run`".to_string())?;
                match arg {
                    "-h" | "--help" => return Ok(CliCommand::Help(ROUTINE_USAGE)),
                    "--json" => json = true,
                    "--timeout" => {
                        let val = rest
                            .get(i + 1)
                            .and_then(|v| v.to_str())
                            .ok_or_else(|| "`--timeout` requires a seconds value".to_string())?;
                        let secs = val.parse::<u64>().map_err(|_| {
                            format!("invalid `--timeout` value `{val}`: expected positive integer")
                        })?;
                        if secs == 0 {
                            return Err("`--timeout` must be greater than 0".to_string());
                        }
                        timeout_secs = Some(secs);
                        i += 1;
                    }
                    _ if arg.starts_with("--timeout=") => {
                        let val = &arg["--timeout=".len()..];
                        let secs = val.parse::<u64>().map_err(|_| {
                            format!("invalid `--timeout` value `{val}`: expected positive integer")
                        })?;
                        if secs == 0 {
                            return Err("`--timeout` must be greater than 0".to_string());
                        }
                        timeout_secs = Some(secs);
                    }
                    other if other.starts_with('-') => {
                        return Err(format!(
                            "unknown option `{other}` for `waylode routine run`"
                        ));
                    }
                    other => {
                        if routine_id.is_some() {
                            return Err("`waylode routine run` accepts exactly one <routine_id>"
                                .to_string());
                        }
                        routine_id = Some(other.to_string());
                    }
                }
                i += 1;
            }
            let routine_id = routine_id.ok_or_else(|| {
                "`waylode routine run` requires a <routine_id> argument".to_string()
            })?;
            Ok(CliCommand::RoutineRun {
                routine_id,
                json,
                timeout_secs,
            })
        }
        other => Err(format!(
            "unknown subcommand `{other}` for `waylode routine` (expected `run` or `list`)"
        )),
    }
}

/// Executes a parsed CLI command and returns the process exit code.
pub fn execute(cmd: CliCommand) -> i32 {
    match cmd {
        CliCommand::Help(text) => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            0
        }
        CliCommand::Status { repo, json } => status::run(repo.as_deref(), json),
        CliCommand::Doctor { fix, json } => doctor::run(fix, json),
        CliCommand::Open { path } => open::run(&path),
        CliCommand::Worktree { args } => worktree::run(&args),
        CliCommand::Daemon { serve_stdio, repo } => daemon::run(serve_stdio, repo.as_deref()),
        CliCommand::RoutineRun {
            routine_id,
            json,
            timeout_secs,
        } => routine::run(&routine_id, json, timeout_secs),
        CliCommand::RoutineList { json } => routine::list(json),
    }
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
                repo: None,
            }))
        );
        assert_eq!(
            parse_args(&os(&["daemon", "--serve-stdio", "--repo", "/srv/app"])),
            Some(Ok(CliCommand::Daemon {
                serve_stdio: true,
                repo: Some("/srv/app".into()),
            }))
        );
        assert_eq!(
            parse_args(&os(&["daemon", "--serve-stdio", "--repo=/srv/app2"])),
            Some(Ok(CliCommand::Daemon {
                serve_stdio: true,
                repo: Some("/srv/app2".into()),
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
    fn parses_routine_options() {
        assert_eq!(
            parse_args(&os(&["routine", "run", "nightly-audit"])),
            Some(Ok(CliCommand::RoutineRun {
                routine_id: "nightly-audit".into(),
                json: false,
                timeout_secs: None,
            }))
        );
        assert_eq!(
            parse_args(&os(&[
                "routine",
                "run",
                "nightly-audit",
                "--timeout",
                "600",
                "--json"
            ])),
            Some(Ok(CliCommand::RoutineRun {
                routine_id: "nightly-audit".into(),
                json: true,
                timeout_secs: Some(600),
            }))
        );
        assert_eq!(
            parse_args(&os(&["routine", "run", "nightly-audit", "--timeout=120"])),
            Some(Ok(CliCommand::RoutineRun {
                routine_id: "nightly-audit".into(),
                json: false,
                timeout_secs: Some(120),
            }))
        );
        assert_eq!(
            parse_args(&os(&["routine", "list", "--json"])),
            Some(Ok(CliCommand::RoutineList { json: true }))
        );
        assert!(matches!(
            parse_args(&os(&["routine"])),
            Some(Ok(CliCommand::Help(_)))
        ));
        assert!(matches!(parse_args(&os(&["routine", "run"])), Some(Err(_))));
        assert!(matches!(
            parse_args(&os(&["routine", "run", "a", "b"])),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_args(&os(&["routine", "run", "a", "--timeout=0"])),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_args(&os(&["routine", "exec", "rm -rf /"])),
            Some(Err(_))
        ));
    }
}
