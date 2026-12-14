//! Unified `waylode` CLI dispatch (`status`, `doctor`, `open`, `worktree`, `daemon`, `collisions`).

pub mod collisions;
pub mod daemon;
pub mod doctor;
pub mod open;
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
    Collisions {
        repo: Option<String>,
        fail_on: String,
        remote: String,
        no_fetch: bool,
        publish: bool,
        push_notes: bool,
        prune_notes: bool,
        salt: Option<String>,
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

const COLLISIONS_USAGE: &str = "\
waylode collisions — Check, publish, or prune cross-branch symbol claims in refs/notes/waylode-claims

USAGE:
    waylode collisions [--repo <path>] [--fail-on none|file|symbol|any] [--remote <name>]
                       [--no-fetch] [--publish] [--push-notes] [--prune-notes]
                       [--salt <value>] [--json]

OPTIONS:
    --repo <path>              Repository path (defaults to current git checkout)
    --fail-on <level>          Exit 1 when collision threshold is met: none, file, symbol, or any (default: none)
    --remote <name>            Git remote name for notes sync (default: origin)
    --no-fetch                 Skip fetching refs/notes/waylode-claims before checking
    --publish                  Write current branch symbol claim to refs/notes/waylode-claims
    --push-notes               Push refs/notes/waylode-claims after --publish or --prune-notes
    --prune-notes              Remove notes for commits no longer tipped by active branches
    --salt <value>             Optional salt for symbol hashing (defaults to WAYLODE_CLAIM_SALT or empty)
    --json                     Emit machine-readable JSON
    -h, --help                 Print this help message

EXIT CODES:
    0   Clean (or --publish / --prune-notes succeeded)
    1   Collision threshold (--fail-on) met or command error
    2   Invalid CLI usage
    3   Incomplete remote sync (offline fallback to local worktrees and cached notes)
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
        "collisions" => Some(parse_collisions(rest)),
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

fn parse_collisions(args: &[OsString]) -> Result<CliCommand, String> {
    let mut repo: Option<String> = None;
    let mut fail_on = "none".to_string();
    let mut remote = "origin".to_string();
    let mut no_fetch = false;
    let mut publish = false;
    let mut push_notes = false;
    let mut prune_notes = false;
    let mut salt: Option<String> = None;
    let mut json = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode collisions`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(CliCommand::Help(COLLISIONS_USAGE)),
            "--json" => json = true,
            "--no-fetch" => no_fetch = true,
            "--publish" => publish = true,
            "--push-notes" => push_notes = true,
            "--prune-notes" => prune_notes = true,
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
                let val = arg.strip_prefix("--repo=").unwrap_or("");
                if val.is_empty() {
                    return Err("`--repo=` requires a non-empty path".to_string());
                }
                repo = Some(val.to_string());
            }
            "--fail-on" => {
                let val = args.get(i + 1).and_then(|v| v.to_str()).ok_or_else(|| {
                    "`--fail-on` requires a level (none|file|symbol|any)".to_string()
                })?;
                fail_on = val.to_string();
                i += 1;
            }
            _ if arg.starts_with("--fail-on=") => {
                let val = arg.strip_prefix("--fail-on=").unwrap_or("");
                if val.is_empty() {
                    return Err("`--fail-on=` requires a non-empty level".to_string());
                }
                fail_on = val.to_string();
            }
            "--remote" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--remote` requires a remote name".to_string())?;
                if val.is_empty() {
                    return Err("`--remote` requires a non-empty remote name".to_string());
                }
                remote = val.to_string();
                i += 1;
            }
            _ if arg.starts_with("--remote=") => {
                let val = arg.strip_prefix("--remote=").unwrap_or("");
                if val.is_empty() {
                    return Err("`--remote=` requires a non-empty remote name".to_string());
                }
                remote = val.to_string();
            }
            "--salt" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--salt` requires a value".to_string())?;
                salt = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--salt=") => {
                let val = arg.strip_prefix("--salt=").unwrap_or("");
                salt = Some(val.to_string());
            }
            other => return Err(format!("unknown option `{other}` for `waylode collisions`")),
        }
        i += 1;
    }

    Ok(CliCommand::Collisions {
        repo,
        fail_on,
        remote,
        no_fetch,
        publish,
        push_notes,
        prune_notes,
        salt,
        json,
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
        CliCommand::Collisions {
            repo,
            fail_on,
            remote,
            no_fetch,
            publish,
            push_notes,
            prune_notes,
            salt,
            json,
        } => collisions::run(collisions::CollisionsOptions {
            repo,
            fail_on,
            remote,
            no_fetch,
            publish,
            push_notes,
            prune_notes,
            salt,
            json,
        }),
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
    fn parses_collisions_options() {
        assert_eq!(
            parse_args(&os(&[
                "collisions",
                "--repo",
                "/tmp/r",
                "--fail-on",
                "symbol",
                "--remote",
                "upstream",
                "--no-fetch",
                "--json",
            ])),
            Some(Ok(CliCommand::Collisions {
                repo: Some("/tmp/r".into()),
                fail_on: "symbol".into(),
                remote: "upstream".into(),
                no_fetch: true,
                publish: false,
                push_notes: false,
                prune_notes: false,
                salt: None,
                json: true,
            }))
        );
        assert_eq!(
            parse_args(&os(&["collisions", "--prune-notes", "--push-notes"])),
            Some(Ok(CliCommand::Collisions {
                repo: None,
                fail_on: "none".into(),
                remote: "origin".into(),
                no_fetch: false,
                publish: false,
                push_notes: true,
                prune_notes: true,
                salt: None,
                json: false,
            }))
        );
        assert!(matches!(
            parse_args(&os(&["collisions", "--help"])),
            Some(Ok(CliCommand::Help(_)))
        ));
        assert!(matches!(
            parse_args(&os(&["collisions", "--bogus"])),
            Some(Err(_))
        ));
    }
}
