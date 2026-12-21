// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode-ptyd` — the process that holds Waylode's terminals.
//!
//! On Unix the app starts it unconditionally (in a session of its own) and
//! talks to it over a private unix socket. Because the PTY masters live here,
//! a Waylode that quits, crashes or is killed takes no terminal with it; the
//! next Waylode finds them again. See `docs/TERMINAL_HOST.md`.
//!
//! It is not meant to be run by hand, but it can be: `--dir` names the host
//! directory (socket, lock, receipts, transcripts), and a host with no app and no sessions
//! for `--idle-exit-ms` exits on its own.

use std::time::Duration;

const USAGE: &str = "\
waylode-ptyd — Waylode terminal host

USAGE:
    waylode-ptyd [--dir <PATH>] [--idle-exit-ms <MS>] [--runner-sessions]
    waylode-ptyd connect [--dir <PATH>] [--idle-exit-ms <MS>]
    waylode-ptyd session start [--dir <PATH>] [--idle-exit-ms <MS>] <SESSION_ID> -- <PROGRAM> [ARGS...]
    waylode-ptyd session attach [--dir <PATH>] <SESSION_ID>
    waylode-ptyd session list [--dir <PATH>]
    waylode-ptyd session kill [--dir <PATH>] <SESSION_ID>
    waylode-ptyd egress-bridge --socket <PATH> -- <PROGRAM> [ARGS...]

SUBCOMMANDS:
    connect               Bridge stdio to the terminal host socket (spawning the host if needed)
    session               Manage remote runner PTY sessions (start, attach, list, kill)
    egress-bridge         Run the in-sandbox loopback-to-Unix egress proxy bridge

OPTIONS:
    --dir <PATH>          The host directory (default: Waylode's config directory, pty-host;
                          for `session`: $HOME/.waylode-runner/ptyd)
    --idle-exit-ms <MS>   Exit after this long with no app and no sessions
                          (default 30000, min 1000, max 3600000)
    --runner-sessions     Enable stateless runner CLI session subcommands on this host
    --version             Print the build and protocol, and exit
    --help                Print this message

EXIT:
    0  idle, retired by a newer app, connect bridge closed cleanly, or session command succeeded
    1  could not start (directory, socket, receipts, connect bridge, or session error)
    2  the arguments could not be understood, or this platform has no host
    3  another host already serves this protocol in that directory
";

const MIN_IDLE_EXIT: Duration = Duration::from_secs(1);
const MAX_IDLE_EXIT: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, PartialEq)]
enum SessionParsed {
    Start {
        dir: Option<std::path::PathBuf>,
        idle_exit: Option<Duration>,
        sid: String,
        program: String,
        args: Vec<String>,
    },
    Attach {
        dir: Option<std::path::PathBuf>,
        sid: String,
    },
    List {
        dir: Option<std::path::PathBuf>,
    },
    Kill {
        dir: Option<std::path::PathBuf>,
        sid: String,
    },
}

#[derive(Debug, PartialEq)]
enum Parsed {
    Help,
    Version,
    Run {
        dir: Option<std::path::PathBuf>,
        idle_exit: Option<Duration>,
        runner_sessions: bool,
    },
    Connect {
        dir: Option<std::path::PathBuf>,
        idle_exit: Option<Duration>,
    },
    Session(SessionParsed),
    Error(String),
}

fn parse_abs_dir(value: Option<&String>) -> Result<std::path::PathBuf, String> {
    match value {
        Some(path) if std::path::Path::new(path).is_absolute() => {
            Ok(std::path::PathBuf::from(path))
        }
        Some(path) => Err(format!("--dir must be an absolute path, not {path:?}")),
        None => Err("--dir needs a path".into()),
    }
}

fn parse_idle_exit(value: Option<&String>) -> Result<Duration, String> {
    match value.and_then(|ms| ms.parse::<u64>().ok()) {
        Some(ms) => {
            let wanted = Duration::from_millis(ms);
            if !(MIN_IDLE_EXIT..=MAX_IDLE_EXIT).contains(&wanted) {
                return Err(format!(
                    "--idle-exit-ms must be between {} and {}",
                    MIN_IDLE_EXIT.as_millis(),
                    MAX_IDLE_EXIT.as_millis()
                ));
            }
            Ok(wanted)
        }
        None => Err("--idle-exit-ms needs a number of milliseconds".into()),
    }
}

fn parse_session(argv: &[String]) -> Parsed {
    let Some(sub) = argv.first().map(String::as_str) else {
        return Parsed::Error("session requires a subcommand: start, attach, list, or kill".into());
    };
    if matches!(sub, "--help" | "-h") {
        return Parsed::Help;
    }
    let mut dir = None;
    let mut idle_exit = None;
    let mut args = argv[1..].iter();
    match sub {
        "list" => {
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--help" | "-h" => return Parsed::Help,
                    "--dir" => match parse_abs_dir(args.next()) {
                        Ok(d) => dir = Some(d),
                        Err(e) => return Parsed::Error(e),
                    },
                    other => return Parsed::Error(format!("unexpected argument {other:?}")),
                }
            }
            Parsed::Session(SessionParsed::List { dir })
        }
        "attach" | "kill" => {
            let mut sid: Option<String> = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--help" | "-h" => return Parsed::Help,
                    "--dir" => match parse_abs_dir(args.next()) {
                        Ok(d) => dir = Some(d),
                        Err(e) => return Parsed::Error(e),
                    },
                    other if other.starts_with('-') => {
                        return Parsed::Error(format!("unexpected argument {other:?}"));
                    }
                    other => {
                        if sid.is_some() {
                            return Parsed::Error(format!("unexpected argument {other:?}"));
                        }
                        if !waylode_lib::runner::wire::is_session_id(other) {
                            return Parsed::Error(format!("invalid session id {other:?}"));
                        }
                        sid = Some(other.to_string());
                    }
                }
            }
            let Some(sid) = sid else {
                return Parsed::Error(format!("session {sub} requires a session id"));
            };
            if sub == "attach" {
                Parsed::Session(SessionParsed::Attach { dir, sid })
            } else {
                Parsed::Session(SessionParsed::Kill { dir, sid })
            }
        }
        "start" => {
            let mut sid: Option<String> = None;
            let mut command: Vec<String> = Vec::new();
            let mut saw_separator = false;
            while let Some(arg) = args.next() {
                if saw_separator {
                    command.push(arg.clone());
                    continue;
                }
                match arg.as_str() {
                    "--help" | "-h" => return Parsed::Help,
                    "--dir" => match parse_abs_dir(args.next()) {
                        Ok(d) => dir = Some(d),
                        Err(e) => return Parsed::Error(e),
                    },
                    "--idle-exit-ms" => match parse_idle_exit(args.next()) {
                        Ok(d) => idle_exit = Some(d),
                        Err(e) => return Parsed::Error(e),
                    },
                    "--" => {
                        saw_separator = true;
                    }
                    other if other.starts_with('-') => {
                        return Parsed::Error(format!("unexpected argument {other:?}"));
                    }
                    other => {
                        if sid.is_some() {
                            return Parsed::Error(format!(
                                "unexpected argument {other:?}; pass command after '--'"
                            ));
                        }
                        if !waylode_lib::runner::wire::is_session_id(other) {
                            return Parsed::Error(format!("invalid session id {other:?}"));
                        }
                        sid = Some(other.to_string());
                    }
                }
            }
            let Some(sid) = sid else {
                return Parsed::Error("session start requires a session id".into());
            };
            if command.is_empty() {
                return Parsed::Error("session start requires '-- <PROGRAM> [ARGS...]'".into());
            }
            let program = command.remove(0);
            Parsed::Session(SessionParsed::Start {
                dir,
                idle_exit,
                sid,
                program,
                args: command,
            })
        }
        other => Parsed::Error(format!("unknown session subcommand {other:?}")),
    }
}

fn parse(argv: &[String]) -> Parsed {
    if argv.first().map(String::as_str) == Some("session") {
        return parse_session(&argv[1..]);
    }
    let mut dir = None;
    let mut idle_exit = None;
    let mut connect = false;
    let mut runner_sessions = false;
    let mut args = argv.iter().peekable();
    if args.peek().map(|s| s.as_str()) == Some("connect") {
        connect = true;
        args.next();
    }
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Parsed::Help,
            "--version" => return Parsed::Version,
            "--dir" => match parse_abs_dir(args.next()) {
                Ok(d) => dir = Some(d),
                Err(e) => return Parsed::Error(e),
            },
            "--idle-exit-ms" => match parse_idle_exit(args.next()) {
                Ok(d) => idle_exit = Some(d),
                Err(e) => return Parsed::Error(e),
            },
            "--runner-sessions" if !connect => {
                runner_sessions = true;
            }
            other => return Parsed::Error(format!("unexpected argument {other:?}")),
        }
    }
    if connect {
        Parsed::Connect { dir, idle_exit }
    } else {
        Parsed::Run {
            dir,
            idle_exit,
            runner_sessions,
        }
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // Run the in-sandbox egress bridge BEFORE touching host logs, spawn budget
    // state, or daemon signal handlers so it executes cleanly inside a
    // read-only `bwrap --unshare-net` sandbox.
    if argv.first().map(String::as_str)
        == Some(waylode_lib::isolation::egress_bridge::EGRESS_BRIDGE_SUBCOMMAND)
    {
        std::process::exit(waylode_lib::isolation::egress_bridge::run_cli(&argv[1..]));
    }
    // Parse early so stateless `session` subcommands and `--help`/`--version`
    // execute without daemon signal hooks or startup log noise.
    let parsed = parse(&argv);
    match parsed {
        Parsed::Help => {
            print!("{USAGE}");
            std::process::exit(0);
        }
        Parsed::Version => {
            #[cfg(unix)]
            let protocol = waylode_lib::terminal::host::PROTOCOL.to_string();
            #[cfg(not(unix))]
            let protocol = "none".to_string();
            println!(
                "waylode-ptyd {} protocol {protocol}",
                env!("CARGO_PKG_VERSION")
            );
            std::process::exit(0);
        }
        Parsed::Error(reason) => {
            eprintln!("waylode-ptyd: {reason}; run waylode-ptyd --help for usage");
            std::process::exit(2);
        }
        Parsed::Session(session_cmd) => {
            waylode_lib::engine::process::run_process_with_shared_spawn_budget();
            std::process::exit(run_session_cli(session_cmd));
        }
        Parsed::Run {
            dir,
            idle_exit,
            runner_sessions,
        } => {
            waylode_lib::engine::process::run_process_with_shared_spawn_budget();
            waylode_lib::logging::init();
            waylode_lib::logging::install_panic_hook();
            log::info!(target: "setup", "{}", waylode_lib::limits::raise_open_file_limit().describe());
            let signals = waylode_lib::procguard::install_signal_handlers();
            signals.log_setup();
            let code = run(dir, idle_exit, runner_sessions);
            waylode_lib::procguard::exit(code);
        }
        Parsed::Connect { dir, idle_exit } => {
            waylode_lib::engine::process::run_process_with_shared_spawn_budget();
            waylode_lib::logging::init();
            waylode_lib::logging::install_panic_hook();
            log::info!(target: "setup", "{}", waylode_lib::limits::raise_open_file_limit().describe());
            let signals = waylode_lib::procguard::install_signal_handlers();
            signals.log_setup();
            let code = run_connect(dir, idle_exit);
            waylode_lib::procguard::exit(code);
        }
    }
}

#[cfg(unix)]
fn run(dir: Option<std::path::PathBuf>, idle_exit: Option<Duration>, runner_sessions: bool) -> i32 {
    use waylode_lib::terminal::host;
    let Some(dir) = dir.or_else(host::default_dir) else {
        eprintln!("waylode-ptyd: the application config directory is unavailable; pass --dir");
        return host::server::exit_code::FAILED;
    };
    let config = host::server::ServeConfig {
        dir,
        idle_exit: idle_exit.unwrap_or(host::server::DEFAULT_IDLE_EXIT),
        wakeups: None,
    };
    if runner_sessions {
        host::server::serve_runner(config)
    } else {
        host::server::serve(config)
    }
}

#[cfg(unix)]
fn run_connect(dir: Option<std::path::PathBuf>, idle_exit: Option<Duration>) -> i32 {
    waylode_lib::terminal::host::bridge::run_connect(dir, idle_exit)
}

#[cfg(unix)]
fn run_session_cli(cmd: SessionParsed) -> i32 {
    use waylode_lib::terminal::host::session_cli::{run_session, SessionCommand};
    let mapped = match cmd {
        SessionParsed::Start {
            dir,
            idle_exit,
            sid,
            program,
            args,
        } => SessionCommand::Start {
            dir,
            idle_exit,
            sid,
            program,
            args,
        },
        SessionParsed::Attach { dir, sid } => SessionCommand::Attach { dir, sid },
        SessionParsed::List { dir } => SessionCommand::List { dir },
        SessionParsed::Kill { dir, sid } => SessionCommand::Kill { dir, sid },
    };
    run_session(mapped)
}

#[cfg(not(unix))]
fn run(
    _dir: Option<std::path::PathBuf>,
    _idle_exit: Option<Duration>,
    _runner_sessions: bool,
) -> i32 {
    eprintln!("waylode-ptyd: this platform has no terminal host; terminals stay in the app");
    2
}

#[cfg(not(unix))]
fn run_connect(_dir: Option<std::path::PathBuf>, _idle_exit: Option<Duration>) -> i32 {
    eprintln!("waylode-ptyd: this platform has no terminal host; terminals stay in the app");
    2
}

#[cfg(not(unix))]
fn run_session_cli(_cmd: SessionParsed) -> i32 {
    eprintln!("waylode-ptyd: this platform has no terminal host; terminals stay in the app");
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn arguments_are_read_strictly() {
        assert_eq!(
            parse(&args(&[])),
            Parsed::Run {
                dir: None,
                idle_exit: None,
                runner_sessions: false,
            }
        );
        // `/x/y` has no drive, so Windows reads it as relative.
        let absolute = if cfg!(windows) { r"C:\x\y" } else { "/x/y" };
        assert_eq!(
            parse(&args(&["--dir", absolute, "--idle-exit-ms", "2500"])),
            Parsed::Run {
                dir: Some(absolute.into()),
                idle_exit: Some(Duration::from_millis(2500)),
                runner_sessions: false,
            }
        );
        assert_eq!(
            parse(&args(&["--dir", absolute, "--runner-sessions"])),
            Parsed::Run {
                dir: Some(absolute.into()),
                idle_exit: None,
                runner_sessions: true,
            }
        );
        assert_eq!(
            parse(&args(&["connect"])),
            Parsed::Connect {
                dir: None,
                idle_exit: None
            }
        );
        assert_eq!(
            parse(&args(&[
                "connect",
                "--dir",
                absolute,
                "--idle-exit-ms",
                "2500"
            ])),
            Parsed::Connect {
                dir: Some(absolute.into()),
                idle_exit: Some(Duration::from_millis(2500))
            }
        );
        assert_eq!(parse(&args(&["connect", "--help"])), Parsed::Help);
        assert_eq!(parse(&args(&["--help"])), Parsed::Help);
        assert_eq!(parse(&args(&["--version"])), Parsed::Version);
        for bad in [
            &["--dir"][..],
            &["--dir", "relative"],
            &["--idle-exit-ms", "5"],
            &["--idle-exit-ms", "999999999"],
            &["--idle-exit-ms", "soon"],
            &["--repo", "/x"],
            &["connect", "--bogus"],
            &["connect", "--runner-sessions"],
        ] {
            assert!(matches!(parse(&args(bad)), Parsed::Error(_)), "{bad:?}");
        }
    }

    #[test]
    fn session_subcommands_are_parsed_strictly() {
        let absolute = if cfg!(windows) { r"C:\x\y" } else { "/x/y" };
        let sid = "0123456789abcdef";

        assert_eq!(
            parse(&args(&["session", "list"])),
            Parsed::Session(SessionParsed::List { dir: None })
        );
        assert_eq!(
            parse(&args(&["session", "list", "--dir", absolute])),
            Parsed::Session(SessionParsed::List {
                dir: Some(absolute.into())
            })
        );
        assert_eq!(
            parse(&args(&["session", "attach", sid])),
            Parsed::Session(SessionParsed::Attach {
                dir: None,
                sid: sid.into(),
            })
        );
        assert_eq!(
            parse(&args(&["session", "kill", "--dir", absolute, sid])),
            Parsed::Session(SessionParsed::Kill {
                dir: Some(absolute.into()),
                sid: sid.into(),
            })
        );
        assert_eq!(
            parse(&args(&[
                "session",
                "start",
                "--dir",
                absolute,
                "--idle-exit-ms",
                "5000",
                sid,
                "--",
                "/bin/sh",
                ".waylode-runner/sessions/0123456789abcdef/start.sh",
            ])),
            Parsed::Session(SessionParsed::Start {
                dir: Some(absolute.into()),
                idle_exit: Some(Duration::from_millis(5000)),
                sid: sid.into(),
                program: "/bin/sh".into(),
                args: vec![".waylode-runner/sessions/0123456789abcdef/start.sh".into()],
            })
        );
        assert_eq!(parse(&args(&["session", "--help"])), Parsed::Help);
        assert_eq!(parse(&args(&["session", "start", "--help"])), Parsed::Help);
        assert!(USAGE.contains("session"));

        for bad in [
            &["session"][..],
            &["session", "bogus"],
            &["session", "list", "extra"],
            &["session", "list", "--dir", "relative"],
            &["session", "attach"],
            &["session", "attach", "not-a-sid"],
            &["session", "attach", sid, "extra"],
            &["session", "kill"],
            &["session", "kill", "UPPERCASE0123456"],
            &["session", "start"],
            &["session", "start", sid],
            &["session", "start", sid, "--"],
            &["session", "start", "bad", "--", "/bin/sh"],
            &["session", "start", sid, "/bin/sh"],
        ] {
            assert!(matches!(parse(&args(bad)), Parsed::Error(_)), "{bad:?}");
        }
    }
}
