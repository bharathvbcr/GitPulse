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
//!
//! It also exposes `waylode-ptyd connect [--role observer|controller]`, a clean
//! stdio <-> local `waylode-ptyd` socket bridge supporting both length-prefixed
//! binary frames and NDJSON handshakes (with MOTD banner skipping) so remote
//! `ssh box waylode-ptyd connect` and `--via` transports speak the native
//! multi-client protocol without requiring `tmux`.

use std::time::Duration;

const USAGE: &str = "\
waylode-ptyd — Waylode terminal host

USAGE:
    waylode-ptyd [--dir <PATH>] [--idle-exit-ms <MS>]
    waylode-ptyd connect [--role observer|controller] [--dir <PATH>] [--format auto|framed|ndjson]
    waylode-ptyd attach <SESSION> [--read-only] [--dir <PATH>]

OPTIONS:
    --dir <PATH>          The host directory (default: Waylode's config directory, pty-host)
    --idle-exit-ms <MS>   Exit after this long with no app and no sessions
                          (default 30000, min 1000, max 3600000)
    --role <ROLE>         (connect) Connection role: controller (default) or observer
    --format <FMT>        (connect) Stdio wire format: auto (default), framed, or ndjson
    --read-only           (attach) Attach as a read-only observer without resizing (Ctrl-] detaches)
    --version             Print the build and protocol, and exit
    --help                Print this message

EXIT:
    0  idle, retired by a newer app, clean connect EOF, or clean attach detach
    1  could not start or connect (directory, socket, receipts, UID mismatch)
    2  the arguments could not be understood, stdin/stdout is not a TTY, or this platform has no host
    3  another host already serves this protocol in that directory
";

const MIN_IDLE_EXIT: Duration = Duration::from_secs(1);
const MAX_IDLE_EXIT: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectRole {
    Controller,
    Observer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectFormat {
    Auto,
    Framed,
    Ndjson,
}

#[derive(Debug, PartialEq)]
enum Parsed {
    Help,
    Version,
    Run {
        dir: Option<std::path::PathBuf>,
        idle_exit: Option<Duration>,
    },
    Connect {
        dir: Option<std::path::PathBuf>,
        role: ConnectRole,
        format: ConnectFormat,
    },
    Attach {
        dir: Option<std::path::PathBuf>,
        session: String,
        read_only: bool,
    },
    Error(String),
}

fn parse_attach(argv: &[String]) -> Parsed {
    let mut dir = None;
    let mut session: Option<String> = None;
    let mut read_only = false;
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Parsed::Help,
            "--version" => return Parsed::Version,
            "--read-only" => read_only = true,
            "--dir" => match args.next() {
                Some(path) if std::path::Path::new(path).is_absolute() => {
                    dir = Some(std::path::PathBuf::from(path))
                }
                Some(path) => {
                    return Parsed::Error(format!("--dir must be an absolute path, not {path:?}"))
                }
                None => return Parsed::Error("--dir needs a path".into()),
            },
            other if other.starts_with('-') => {
                return Parsed::Error(format!("unexpected attach argument {other:?}"))
            }
            other => {
                if session.is_some() {
                    return Parsed::Error(format!("unexpected extra attach argument {other:?}"));
                }
                session = Some(other.to_string());
            }
        }
    }
    match session {
        Some(session) if !session.is_empty() => Parsed::Attach {
            dir,
            session,
            read_only,
        },
        _ => Parsed::Error("attach needs a <SESSION> id".into()),
    }
}

fn parse_connect(argv: &[String]) -> Parsed {
    let mut dir = None;
    let mut role = ConnectRole::Controller;
    let mut format = ConnectFormat::Auto;
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Parsed::Help,
            "--version" => return Parsed::Version,
            "--dir" => match args.next() {
                Some(path) if std::path::Path::new(path).is_absolute() => {
                    dir = Some(std::path::PathBuf::from(path))
                }
                Some(path) => {
                    return Parsed::Error(format!("--dir must be an absolute path, not {path:?}"))
                }
                None => return Parsed::Error("--dir needs a path".into()),
            },
            "--role" => match args.next().map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("controller") => role = ConnectRole::Controller,
                Some("observer") => role = ConnectRole::Observer,
                Some(other) => {
                    return Parsed::Error(format!(
                        "--role must be 'controller' or 'observer', not {other:?}"
                    ))
                }
                None => return Parsed::Error("--role needs 'controller' or 'observer'".into()),
            },
            "--format" => match args.next().map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("auto") => format = ConnectFormat::Auto,
                Some("framed") => format = ConnectFormat::Framed,
                Some("ndjson") => format = ConnectFormat::Ndjson,
                Some(other) => {
                    return Parsed::Error(format!(
                        "--format must be 'auto', 'framed', or 'ndjson', not {other:?}"
                    ))
                }
                None => {
                    return Parsed::Error("--format needs 'auto', 'framed', or 'ndjson'".into())
                }
            },
            other => return Parsed::Error(format!("unexpected connect argument {other:?}")),
        }
    }
    Parsed::Connect { dir, role, format }
}

fn parse(argv: &[String]) -> Parsed {
    if let Some((first, tail)) = argv.split_first() {
        if first == "connect" || first == "--stdio" {
            return parse_connect(tail);
        }
        if first == "attach" {
            return parse_attach(tail);
        }
    }
    let mut dir = None;
    let mut idle_exit = None;
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Parsed::Help,
            "--version" => return Parsed::Version,
            "--dir" => match args.next() {
                Some(path) if std::path::Path::new(path).is_absolute() => {
                    dir = Some(std::path::PathBuf::from(path))
                }
                Some(path) => {
                    return Parsed::Error(format!("--dir must be an absolute path, not {path:?}"))
                }
                None => return Parsed::Error("--dir needs a path".into()),
            },
            "--idle-exit-ms" => match args.next().and_then(|ms| ms.parse::<u64>().ok()) {
                Some(ms) => {
                    let wanted = Duration::from_millis(ms);
                    if !(MIN_IDLE_EXIT..=MAX_IDLE_EXIT).contains(&wanted) {
                        return Parsed::Error(format!(
                            "--idle-exit-ms must be between {} and {}",
                            MIN_IDLE_EXIT.as_millis(),
                            MAX_IDLE_EXIT.as_millis()
                        ));
                    }
                    idle_exit = Some(wanted);
                }
                None => {
                    return Parsed::Error("--idle-exit-ms needs a number of milliseconds".into())
                }
            },
            other => return Parsed::Error(format!("unexpected argument {other:?}")),
        }
    }
    Parsed::Run { dir, idle_exit }
}

fn main() {
    // From the per-user spawn budget every GitPulse process shares, before any
    // spawn builds the gate.
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    waylode_lib::logging::init();
    waylode_lib::logging::install_panic_hook();
    // Two descriptors per terminal, for every terminal the user has open.
    log::info!(target: "setup", "{}", waylode_lib::limits::raise_open_file_limit().describe());
    // A signal stops every session with the hangup grace and records each
    // exit (the shutdown hook `serve` registers), then exits.
    let signals = waylode_lib::procguard::install_signal_handlers();
    signals.log_setup();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = match parse(&argv) {
        Parsed::Help => {
            print!("{USAGE}");
            0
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
            0
        }
        Parsed::Error(reason) => {
            eprintln!("waylode-ptyd: {reason}; run waylode-ptyd --help for usage");
            2
        }
        Parsed::Run { dir, idle_exit } => run(dir, idle_exit),
        Parsed::Connect { dir, role, format } => run_connect(dir, role, format),
        Parsed::Attach {
            dir,
            session,
            read_only,
        } => run_attach(dir, session, read_only),
    };
    waylode_lib::procguard::exit(code);
}

#[cfg(unix)]
fn run(dir: Option<std::path::PathBuf>, idle_exit: Option<Duration>) -> i32 {
    use waylode_lib::terminal::host;
    let Some(dir) = dir.or_else(host::default_dir) else {
        eprintln!("waylode-ptyd: the application config directory is unavailable; pass --dir");
        return host::server::exit_code::FAILED;
    };
    host::server::serve(host::server::ServeConfig {
        dir,
        idle_exit: idle_exit.unwrap_or(host::server::DEFAULT_IDLE_EXIT),
        wakeups: None,
    })
}

#[cfg(not(unix))]
fn run(_dir: Option<std::path::PathBuf>, _idle_exit: Option<Duration>) -> i32 {
    eprintln!("waylode-ptyd: this platform has no terminal host; terminals stay in the app");
    2
}

#[cfg(unix)]
fn run_connect(dir: Option<std::path::PathBuf>, role: ConnectRole, format: ConnectFormat) -> i32 {
    use waylode_lib::terminal::host;
    let Some(dir) = dir.or_else(host::default_dir) else {
        eprintln!(
            "waylode-ptyd connect: the application config directory is unavailable; pass --dir"
        );
        return host::server::exit_code::FAILED;
    };
    let proto_role = match role {
        ConnectRole::Controller => host::proto::ClientRole::Controller,
        ConnectRole::Observer => host::proto::ClientRole::Observer,
    };
    let wire_format = match format {
        ConnectFormat::Auto => host::connect::WireFormat::Auto,
        ConnectFormat::Framed => host::connect::WireFormat::Framed,
        ConnectFormat::Ndjson => host::connect::WireFormat::Ndjson,
    };
    host::connect::run_connect(&host::connect::ConnectConfig {
        dir,
        role: proto_role,
        format: wire_format,
    })
}

#[cfg(not(unix))]
fn run_connect(
    _dir: Option<std::path::PathBuf>,
    _role: ConnectRole,
    _format: ConnectFormat,
) -> i32 {
    eprintln!("waylode-ptyd connect: stdio bridge requires a terminal host");
    2
}

#[cfg(unix)]
fn run_attach(dir: Option<std::path::PathBuf>, session: String, read_only: bool) -> i32 {
    use waylode_lib::terminal::host;
    let Some(dir) = dir.or_else(host::default_dir) else {
        eprintln!(
            "waylode-ptyd attach: the application config directory is unavailable; pass --dir"
        );
        return host::server::exit_code::FAILED;
    };
    host::attach::run_attach(&host::attach::AttachConfig {
        dir,
        session,
        read_only,
    })
}

#[cfg(not(unix))]
fn run_attach(_dir: Option<std::path::PathBuf>, _session: String, _read_only: bool) -> i32 {
    eprintln!("waylode-ptyd attach: interactive attach requires a terminal host");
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
                idle_exit: None
            }
        );
        // `/x/y` has no drive, so Windows reads it as relative.
        let absolute = if cfg!(windows) { r"C:\x\y" } else { "/x/y" };
        assert_eq!(
            parse(&args(&["--dir", absolute, "--idle-exit-ms", "2500"])),
            Parsed::Run {
                dir: Some(absolute.into()),
                idle_exit: Some(Duration::from_millis(2500))
            }
        );
        assert_eq!(parse(&args(&["--help"])), Parsed::Help);
        assert_eq!(parse(&args(&["--version"])), Parsed::Version);
        for bad in [
            &["--dir"][..],
            &["--dir", "relative"],
            &["--idle-exit-ms", "5"],
            &["--idle-exit-ms", "999999999"],
            &["--idle-exit-ms", "soon"],
            &["--repo", "/x"],
        ] {
            assert!(matches!(parse(&args(bad)), Parsed::Error(_)), "{bad:?}");
        }
    }

    #[test]
    fn connect_subcommand_parses_roles_formats_and_stdio_alias() {
        let absolute = if cfg!(windows) { r"C:\x\y" } else { "/x/y" };
        assert_eq!(
            parse(&args(&["connect"])),
            Parsed::Connect {
                dir: None,
                role: ConnectRole::Controller,
                format: ConnectFormat::Auto,
            }
        );
        assert_eq!(
            parse(&args(&[
                "connect", "--role", "observer", "--dir", absolute, "--format", "ndjson",
            ])),
            Parsed::Connect {
                dir: Some(absolute.into()),
                role: ConnectRole::Observer,
                format: ConnectFormat::Ndjson,
            }
        );
        assert_eq!(
            parse(&args(&[
                "--stdio",
                "--role",
                "controller",
                "--format",
                "framed"
            ])),
            Parsed::Connect {
                dir: None,
                role: ConnectRole::Controller,
                format: ConnectFormat::Framed,
            }
        );
        for bad in [
            &["connect", "--role", "admin"][..],
            &["connect", "--role"],
            &["connect", "--format", "xml"],
            &["connect", "--dir", "relative"],
            &["connect", "--unknown"],
        ] {
            assert!(matches!(parse(&args(bad)), Parsed::Error(_)), "{bad:?}");
        }
    }

    #[test]
    fn attach_subcommand_parses_session_read_only_and_dir() {
        let absolute = if cfg!(windows) { r"C:\x\y" } else { "/x/y" };
        assert_eq!(
            parse(&args(&["attach", "term-1-a"])),
            Parsed::Attach {
                dir: None,
                session: "term-1-a".into(),
                read_only: false,
            }
        );
        assert_eq!(
            parse(&args(&[
                "attach",
                "--read-only",
                "term-1-a",
                "--dir",
                absolute
            ])),
            Parsed::Attach {
                dir: Some(absolute.into()),
                session: "term-1-a".into(),
                read_only: true,
            }
        );
        assert_eq!(
            parse(&args(&["attach", "term-2", "--read-only"])),
            Parsed::Attach {
                dir: None,
                session: "term-2".into(),
                read_only: true,
            }
        );
        assert_eq!(parse(&args(&["attach", "--help"])), Parsed::Help);
        for bad in [
            &["attach"][..],
            &["attach", "--read-only"],
            &["attach", "s1", "s2"],
            &["attach", "s1", "--dir", "relative"],
            &["attach", "s1", "--unknown"],
        ] {
            assert!(matches!(parse(&args(bad)), Parsed::Error(_)), "{bad:?}");
        }
    }
}
