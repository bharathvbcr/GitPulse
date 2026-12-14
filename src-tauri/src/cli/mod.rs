//! Unified `waylode` CLI dispatch (`status`, `doctor`, `open`, `worktree`, `daemon`, `attach`, `sessions`, `tui`).

pub mod daemon;
pub mod doctor;
pub mod open;
pub mod status;
pub mod terminal;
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
    Attach {
        session: Option<String>,
        ssh: Option<String>,
        dir: Option<String>,
        read_only: bool,
    },
    Sessions {
        ssh: Option<String>,
        dir: Option<String>,
        json: bool,
    },
    Tui {
        ssh: Option<String>,
        dir: Option<String>,
        read_only: bool,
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

const ATTACH_USAGE: &str = "\
waylode attach — Attach interactively to a running waylode-ptyd terminal session

USAGE:
    waylode attach [<session-id>] [--ssh <host>] [--dir <path>] [--read-only]

OPTIONS:
    --ssh <host>     Attach over SSH via `waylode-ptyd connect`
    --dir <path>     Custom local or remote waylode-ptyd host directory
    --read-only      Attach as a read-only observer without sending keystrokes or resizes
    -h, --help       Print this help message

DETACH:
    Press Ctrl-] d or Ctrl-] . to detach without terminating the session.
";

const SESSIONS_USAGE: &str = "\
waylode sessions — List active waylode-ptyd terminal sessions

USAGE:
    waylode sessions [--ssh <host>] [--dir <path>] [--json]

OPTIONS:
    --ssh <host>     Query a remote host over SSH via `waylode-ptyd connect`
    --dir <path>     Custom local or remote waylode-ptyd host directory
    --json           Emit machine-readable JSON
    -h, --help       Print this help message
";

const TUI_USAGE: &str = "\
waylode tui — Interactive terminal session picker and attachment

USAGE:
    waylode tui [--ssh <host>] [--dir <path>] [--read-only]

OPTIONS:
    --ssh <host>     Connect to a remote host over SSH via `waylode-ptyd connect`
    --dir <path>     Custom local or remote waylode-ptyd host directory
    --read-only      Attach in read-only observer mode
    -h, --help       Print this help message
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
        "attach" => Some(parse_attach(rest)),
        "sessions" => Some(parse_sessions(rest)),
        "tui" => Some(parse_tui(rest)),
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

fn parse_attach(args: &[OsString]) -> Result<CliCommand, String> {
    let mut session: Option<String> = None;
    let mut ssh: Option<String> = None;
    let mut dir: Option<String> = None;
    let mut read_only = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode attach`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(ATTACH_USAGE)),
            "--read-only" | "--observer" => read_only = true,
            "--ssh" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| "`--ssh` requires a host argument".to_string())?;
                ssh = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--ssh=") => {
                let val = &arg["--ssh=".len()..];
                if val.is_empty() {
                    return Err("`--ssh=` requires a non-empty host".to_string());
                }
                ssh = Some(val.to_string());
            }
            "--dir" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| "`--dir` requires a path argument".to_string())?;
                dir = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--dir=") => {
                let val = &arg["--dir=".len()..];
                if val.is_empty() {
                    return Err("`--dir=` requires a non-empty path".to_string());
                }
                dir = Some(val.to_string());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}` for `waylode attach`"));
            }
            other => {
                if session.is_some() {
                    return Err("`waylode attach` accepts at most one <session-id>".to_string());
                }
                session = Some(other.to_string());
            }
        }
        i += 1;
    }
    Ok(CliCommand::Attach {
        session,
        ssh,
        dir,
        read_only,
    })
}

fn parse_sessions(args: &[OsString]) -> Result<CliCommand, String> {
    let mut ssh: Option<String> = None;
    let mut dir: Option<String> = None;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode sessions`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(SESSIONS_USAGE)),
            "--json" => json = true,
            "--ssh" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| "`--ssh` requires a host argument".to_string())?;
                ssh = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--ssh=") => {
                let val = &arg["--ssh=".len()..];
                if val.is_empty() {
                    return Err("`--ssh=` requires a non-empty host".to_string());
                }
                ssh = Some(val.to_string());
            }
            "--dir" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| "`--dir` requires a path argument".to_string())?;
                dir = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--dir=") => {
                let val = &arg["--dir=".len()..];
                if val.is_empty() {
                    return Err("`--dir=` requires a non-empty path".to_string());
                }
                dir = Some(val.to_string());
            }
            other => return Err(format!("unknown option `{other}` for `waylode sessions`")),
        }
        i += 1;
    }
    Ok(CliCommand::Sessions { ssh, dir, json })
}

fn parse_tui(args: &[OsString]) -> Result<CliCommand, String> {
    let mut ssh: Option<String> = None;
    let mut dir: Option<String> = None;
    let mut read_only = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode tui`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(TUI_USAGE)),
            "--read-only" | "--observer" => read_only = true,
            "--ssh" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| "`--ssh` requires a host argument".to_string())?;
                ssh = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--ssh=") => {
                let val = &arg["--ssh=".len()..];
                if val.is_empty() {
                    return Err("`--ssh=` requires a non-empty host".to_string());
                }
                ssh = Some(val.to_string());
            }
            "--dir" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| "`--dir` requires a path argument".to_string())?;
                dir = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--dir=") => {
                let val = &arg["--dir=".len()..];
                if val.is_empty() {
                    return Err("`--dir=` requires a non-empty path".to_string());
                }
                dir = Some(val.to_string());
            }
            other => return Err(format!("unknown option `{other}` for `waylode tui`")),
        }
        i += 1;
    }
    Ok(CliCommand::Tui {
        ssh,
        dir,
        read_only,
    })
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
        CliCommand::Attach {
            session,
            ssh,
            dir,
            read_only,
        } => terminal::run_attach(
            session.as_deref(),
            ssh.as_deref(),
            dir.as_deref(),
            read_only,
        ),
        CliCommand::Sessions { ssh, dir, json } => {
            terminal::run_sessions(ssh.as_deref(), dir.as_deref(), json)
        }
        CliCommand::Tui {
            ssh,
            dir,
            read_only,
        } => terminal::run_tui(ssh.as_deref(), dir.as_deref(), read_only),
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
}
