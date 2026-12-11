//! CLI entry point for `waylode-hook daemon`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::protocol::{DEFAULT_IDLE_EXIT, MAX_IDLE_EXIT, MIN_IDLE_EXIT, PROTOCOL};
use super::server::{self, exit_code, ServeConfig};

pub const SUBCOMMAND: &str = "daemon";

const USAGE: &str = "\
waylode-hook daemon — Waylode standalone turn checkpoint daemon

USAGE:
    waylode-hook daemon [--dir <PATH>] [--idle-exit-ms <MS>]

OPTIONS:
    --dir <PATH>          Profile directory (default: Waylode's config directory)
    --idle-exit-ms <MS>   Exit after this long with no active captures
                          (default 300000, min 100, max 3600000)
    --version             Print the build and protocol version, and exit
    --help                Print this message

EXIT:
    0  idle timeout reached, or retired cleanly for upgrade
    1  could not start (directory, lock, or socket error)
    2  invalid arguments
    3  another checkpoint daemon already owns this directory
";

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Help,
    Version,
    Run {
        dir: Option<PathBuf>,
        idle_exit: Duration,
    },
    Error(String),
}

pub fn parse(argv: &[String]) -> Parsed {
    let mut dir = None;
    let mut idle_exit = DEFAULT_IDLE_EXIT;
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Parsed::Help,
            "--version" | "-V" => return Parsed::Version,
            "--dir" => match args.next() {
                Some(path) if Path::new(path).is_absolute() => dir = Some(PathBuf::from(path)),
                Some(path) => {
                    return Parsed::Error(format!("--dir must be an absolute path, not {path:?}"))
                }
                None => return Parsed::Error("--dir requires a path".into()),
            },
            "--idle-exit-ms" => match args.next().and_then(|s| s.parse::<u64>().ok()) {
                Some(ms) => {
                    let wanted = Duration::from_millis(ms);
                    if !(MIN_IDLE_EXIT..=MAX_IDLE_EXIT).contains(&wanted) {
                        return Parsed::Error(format!(
                            "--idle-exit-ms must be between {} and {}",
                            MIN_IDLE_EXIT.as_millis(),
                            MAX_IDLE_EXIT.as_millis()
                        ));
                    }
                    idle_exit = wanted;
                }
                None => {
                    return Parsed::Error("--idle-exit-ms requires a number of milliseconds".into())
                }
            },
            other => return Parsed::Error(format!("unexpected argument {other:?}")),
        }
    }
    Parsed::Run { dir, idle_exit }
}

/// Runs `waylode-hook daemon` and returns its process exit code.
pub fn run(argv: &[String]) -> i32 {
    crate::logging::init();
    crate::logging::install_panic_hook();
    let _ = crate::procguard::install_signal_handlers();

    match parse(argv) {
        Parsed::Help => {
            print!("{USAGE}");
            exit_code::OK
        }
        Parsed::Version => {
            println!(
                "waylode-hook daemon {} protocol {PROTOCOL}",
                env!("CARGO_PKG_VERSION")
            );
            exit_code::OK
        }
        Parsed::Error(reason) => {
            eprintln!("waylode-hook daemon: {reason}; run `waylode-hook daemon --help` for usage");
            exit_code::USAGE
        }
        Parsed::Run { dir, idle_exit } => {
            let Some(dir) = dir.or_else(crate::tool_config::default_config_dir) else {
                eprintln!(
                    "waylode-hook daemon: application config directory is unavailable; pass --dir"
                );
                return exit_code::FAILED;
            };
            let mut config = ServeConfig::new(dir);
            config.idle_exit = idle_exit;
            server::serve(config)
        }
    }
}
