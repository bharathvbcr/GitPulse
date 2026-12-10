//! `waylode-browserd` — standalone loopback browser daemon for Waylode.
//!
//! Manages isolated, non-persistent headless Chrome/Chromium browser contexts
//! over a user-only Unix socket in Waylode's profile directory so coding agents
//! can inspect, snapshot, and declaratively patch loopback pages even when no
//! desktop GUI window is running.

use std::path::PathBuf;
use std::time::Duration;

const USAGE: &str = "\
waylode-browserd — Waylode local loopback browser daemon

USAGE:
    waylode-browserd [--dir <PATH>] [--idle-exit-ms <MS>] [--reap-interval-ms <MS>] [--chrome <PATH>]

OPTIONS:
    --dir <PATH>              Profile directory for socket and lock (default: Waylode profile dir)
    --idle-exit-ms <MS>       Exit after this long with no active sessions
                              (default 60000, min 1000, max 3600000)
    --reap-interval-ms <MS>   Orphan owner-check interval in milliseconds
                              (default 1000, min 50, max 60000)
    --chrome <PATH>           Explicit path to Chrome/Chromium executable
    --version                 Print the build and protocol version, and exit
    --help                    Print this message

EXIT:
    0  idle or clean shutdown
    1  could not start (directory, socket, or backend error)
    2  invalid arguments or unsupported platform
    3  another daemon already serves this protocol in that directory
";

const MIN_IDLE_EXIT: Duration = Duration::from_secs(1);
const MAX_IDLE_EXIT: Duration = Duration::from_secs(60 * 60);
const MIN_REAP_INTERVAL: Duration = Duration::from_millis(50);
const MAX_REAP_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq)]
enum Parsed {
    Help,
    Version,
    Run {
        dir: Option<PathBuf>,
        idle_exit: Option<Duration>,
        reap_interval: Option<Duration>,
        chrome: Option<PathBuf>,
    },
    Error(String),
}

fn parse(argv: &[String]) -> Parsed {
    let mut dir = None;
    let mut idle_exit = None;
    let mut reap_interval = None;
    let mut chrome = None;
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Parsed::Help,
            "--version" => return Parsed::Version,
            "--dir" => match args.next() {
                Some(path) if std::path::Path::new(path).is_absolute() => {
                    dir = Some(PathBuf::from(path));
                }
                Some(path) => {
                    return Parsed::Error(format!("--dir must be an absolute path, not {path:?}"));
                }
                None => return Parsed::Error("--dir needs a path".into()),
            },
            "--chrome" => match args.next() {
                Some(path) if !path.trim().is_empty() => {
                    chrome = Some(PathBuf::from(path));
                }
                _ => return Parsed::Error("--chrome needs a path".into()),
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
                    return Parsed::Error("--idle-exit-ms needs a number of milliseconds".into());
                }
            },
            "--reap-interval-ms" => match args.next().and_then(|ms| ms.parse::<u64>().ok()) {
                Some(ms) => {
                    let wanted = Duration::from_millis(ms);
                    if !(MIN_REAP_INTERVAL..=MAX_REAP_INTERVAL).contains(&wanted) {
                        return Parsed::Error(format!(
                            "--reap-interval-ms must be between {} and {}",
                            MIN_REAP_INTERVAL.as_millis(),
                            MAX_REAP_INTERVAL.as_millis()
                        ));
                    }
                    reap_interval = Some(wanted);
                }
                None => {
                    return Parsed::Error(
                        "--reap-interval-ms needs a number of milliseconds".into(),
                    );
                }
            },
            other => return Parsed::Error(format!("unexpected argument {other:?}")),
        }
    }
    Parsed::Run {
        dir,
        idle_exit,
        reap_interval,
        chrome,
    }
}

fn main() {
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    waylode_lib::logging::init();
    waylode_lib::logging::install_panic_hook();
    let signals = waylode_lib::procguard::install_signal_handlers();
    signals.log_setup();

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = match parse(&argv) {
        Parsed::Help => {
            print!("{USAGE}");
            0
        }
        Parsed::Version => {
            println!(
                "waylode-browserd {} protocol {}",
                env!("CARGO_PKG_VERSION"),
                waylode_lib::browser::daemon::PROTOCOL
            );
            0
        }
        Parsed::Error(reason) => {
            eprintln!("waylode-browserd: {reason}; run waylode-browserd --help for usage");
            2
        }
        Parsed::Run {
            dir,
            idle_exit,
            reap_interval,
            chrome,
        } => run(dir, idle_exit, reap_interval, chrome),
    };
    waylode_lib::procguard::exit(code);
}

#[cfg(unix)]
fn run(
    dir: Option<PathBuf>,
    idle_exit: Option<Duration>,
    reap_interval: Option<Duration>,
    chrome: Option<PathBuf>,
) -> i32 {
    use waylode_lib::browser::daemon::{self, server};
    let Some(dir) = dir.or_else(daemon::default_dir) else {
        eprintln!("waylode-browserd: profile directory is unavailable; pass --dir");
        return server::exit_code::FAILED;
    };
    let mut cfg = server::ServeConfig::with_dir(dir);
    if let Some(d) = idle_exit {
        cfg.idle_exit = d;
    }
    if let Some(r) = reap_interval {
        cfg.reap_interval = r;
    }
    cfg.chrome_binary = chrome;
    server::serve(cfg)
}

#[cfg(not(unix))]
fn run(
    _dir: Option<PathBuf>,
    _idle_exit: Option<Duration>,
    _reap_interval: Option<Duration>,
    _chrome: Option<PathBuf>,
) -> i32 {
    eprintln!("waylode-browserd: Unix socket browser daemon is not available on this platform");
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn arguments_are_parsed_strictly() {
        assert_eq!(
            parse(&args(&[])),
            Parsed::Run {
                dir: None,
                idle_exit: None,
                reap_interval: None,
                chrome: None,
            }
        );
        let absolute = if cfg!(windows) { r"C:\x\y" } else { "/x/y" };
        assert_eq!(
            parse(&args(&[
                "--dir",
                absolute,
                "--idle-exit-ms",
                "5000",
                "--reap-interval-ms",
                "250",
                "--chrome",
                "/usr/bin/google-chrome",
            ])),
            Parsed::Run {
                dir: Some(absolute.into()),
                idle_exit: Some(Duration::from_millis(5000)),
                reap_interval: Some(Duration::from_millis(250)),
                chrome: Some("/usr/bin/google-chrome".into()),
            }
        );
        assert_eq!(parse(&args(&["--help"])), Parsed::Help);
        assert_eq!(parse(&args(&["--version"])), Parsed::Version);
        for bad in [
            &["--dir"][..],
            &["--dir", "relative"],
            &["--idle-exit-ms", "10"],
            &["--reap-interval-ms", "10"],
            &["--unknown"],
        ] {
            assert!(matches!(parse(&args(bad)), Parsed::Error(_)), "{bad:?}");
        }
    }
}
