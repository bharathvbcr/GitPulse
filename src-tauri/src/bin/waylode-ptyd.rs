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
    waylode-ptyd [--dir <PATH>] [--idle-exit-ms <MS>] [--detached-shell-ttl-ms <MS>]

OPTIONS:
    --dir <PATH>                   The host directory (default: Waylode's config directory, pty-host)
    --idle-exit-ms <MS>            Exit after this long with no app and no sessions
                                   (default 30000, min 1000, max 3600000)
    --detached-shell-ttl-ms <MS>   Reap provably idle detached plain shells after this long
                                   (default 900000, min 1000, max 86400000)
    --version                      Print the build and protocol, and exit
    --help                         Print this message

EXIT:
    0  idle, or retired by a newer app
    1  could not start (directory, socket, receipts)
    2  the arguments could not be understood, or this platform has no host
    3  another host already serves this protocol in that directory
";

const MIN_IDLE_EXIT: Duration = Duration::from_secs(1);
const MAX_IDLE_EXIT: Duration = Duration::from_secs(60 * 60);
const MIN_DETACHED_SHELL_TTL: Duration = Duration::from_secs(1);
const MAX_DETACHED_SHELL_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, PartialEq)]
enum Parsed {
    Help,
    Version,
    Run {
        dir: Option<std::path::PathBuf>,
        idle_exit: Option<Duration>,
        detached_shell_ttl: Option<Duration>,
    },
    Error(String),
}

fn parse(argv: &[String]) -> Parsed {
    let mut dir = None;
    let mut idle_exit = None;
    let mut detached_shell_ttl = None;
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
            "--detached-shell-ttl-ms" => match args.next().and_then(|ms| ms.parse::<u64>().ok()) {
                Some(ms) => {
                    let wanted = Duration::from_millis(ms);
                    if !(MIN_DETACHED_SHELL_TTL..=MAX_DETACHED_SHELL_TTL).contains(&wanted) {
                        return Parsed::Error(format!(
                            "--detached-shell-ttl-ms must be between {} and {}",
                            MIN_DETACHED_SHELL_TTL.as_millis(),
                            MAX_DETACHED_SHELL_TTL.as_millis()
                        ));
                    }
                    detached_shell_ttl = Some(wanted);
                }
                None => {
                    return Parsed::Error(
                        "--detached-shell-ttl-ms needs a number of milliseconds".into(),
                    )
                }
            },
            other => return Parsed::Error(format!("unexpected argument {other:?}")),
        }
    }
    Parsed::Run {
        dir,
        idle_exit,
        detached_shell_ttl,
    }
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
        Parsed::Run {
            dir,
            idle_exit,
            detached_shell_ttl,
        } => run(dir, idle_exit, detached_shell_ttl),
    };
    waylode_lib::procguard::exit(code);
}

#[cfg(unix)]
fn run(
    dir: Option<std::path::PathBuf>,
    idle_exit: Option<Duration>,
    detached_shell_ttl: Option<Duration>,
) -> i32 {
    use waylode_lib::terminal::host;
    let Some(dir) = dir.or_else(host::default_dir) else {
        eprintln!("waylode-ptyd: the application config directory is unavailable; pass --dir");
        return host::server::exit_code::FAILED;
    };
    host::server::serve(host::server::ServeConfig {
        dir,
        idle_exit: idle_exit.unwrap_or(host::server::DEFAULT_IDLE_EXIT),
        detached_shell_ttl: detached_shell_ttl.unwrap_or(host::server::DEFAULT_DETACHED_SHELL_TTL),
        wakeups: None,
    })
}

#[cfg(not(unix))]
fn run(
    _dir: Option<std::path::PathBuf>,
    _idle_exit: Option<Duration>,
    _detached_shell_ttl: Option<Duration>,
) -> i32 {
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
                detached_shell_ttl: None,
            }
        );
        // `/x/y` has no drive, so Windows reads it as relative.
        let absolute = if cfg!(windows) { r"C:\x\y" } else { "/x/y" };
        assert_eq!(
            parse(&args(&[
                "--dir",
                absolute,
                "--idle-exit-ms",
                "2500",
                "--detached-shell-ttl-ms",
                "120000"
            ])),
            Parsed::Run {
                dir: Some(absolute.into()),
                idle_exit: Some(Duration::from_millis(2500)),
                detached_shell_ttl: Some(Duration::from_millis(120_000)),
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
            &["--detached-shell-ttl-ms", "500"],
            &["--detached-shell-ttl-ms", "999999999"],
            &["--detached-shell-ttl-ms", "never"],
            &["--repo", "/x"],
        ] {
            assert!(matches!(parse(&args(bad)), Parsed::Error(_)), "{bad:?}");
        }
    }
}
