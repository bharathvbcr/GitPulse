//! `waylode daemon --serve-stdio | --scheduler [--repo <path>] [--profile <dir>]` entrypoint.

use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use waylode_lib::daemon::{serve_scheduler, serve_stdio, DaemonConfig, SchedulerConfig};
use waylode_lib::engine::git_cli::validate_repo;

fn validate_startup_repo(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() || raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err("invalid `--repo` path".to_string());
    }
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err("`--repo` must not contain '..' traversal segments".to_string());
        }
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to read current directory: {e}"))?
            .join(p)
    };
    let s = abs.to_string_lossy().into_owned();
    validate_repo(&s).map_err(|e| e.into_message())
}

fn validate_profile_dir(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() || raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err("invalid `--profile` path".to_string());
    }
    let p = Path::new(raw);
    if !p.is_absolute() {
        return Err("`--profile` must be an absolute directory path".to_string());
    }
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("`--profile` must not contain '..' traversal segments".to_string());
    }
    Ok(p.to_path_buf())
}

pub fn run(
    serve_stdio_flag: bool,
    scheduler_flag: bool,
    tick_once: bool,
    poll_secs: Option<u64>,
    profile: Option<&str>,
    repo: Option<&str>,
) -> i32 {
    if serve_stdio_flag == scheduler_flag {
        let _ = writeln!(
            std::io::stderr().lock(),
            "waylode daemon: specify exactly one of `--serve-stdio` or `--scheduler`"
        );
        return 2;
    }

    let default_repo = match repo {
        Some(raw) => match validate_startup_repo(raw) {
            Ok(canon) => Some(canon),
            Err(err) => {
                let _ = writeln!(std::io::stderr().lock(), "waylode daemon: {err}");
                return 1;
            }
        },
        None => None,
    };

    let profile_dir = match profile {
        Some(raw) => match validate_profile_dir(raw) {
            Ok(dir) => Some(dir),
            Err(err) => {
                let _ = writeln!(std::io::stderr().lock(), "waylode daemon: {err}");
                return 1;
            }
        },
        None => None,
    };

    if scheduler_flag {
        let effective_profile =
            match profile_dir.or_else(waylode_lib::tool_config::default_config_dir) {
                Some(dir) => dir,
                None => {
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "waylode daemon: cannot resolve Waylode profile directory"
                    );
                    return 1;
                }
            };
        let mut cfg = SchedulerConfig::new(effective_profile, default_repo);
        cfg.tick_once = tick_once;
        if let Some(secs) = poll_secs {
            cfg.poll_interval = Duration::from_secs(secs.max(1));
        }
        if let Err(err) = serve_scheduler(cfg) {
            let _ = writeln!(std::io::stderr().lock(), "waylode daemon: {err}");
            return 1;
        }
        return 0;
    }

    let mut config = DaemonConfig::new(default_repo);
    config.profile_dir = profile_dir;
    if let Err(err) = serve_stdio(config) {
        let _ = writeln!(std::io::stderr().lock(), "waylode daemon: {err}");
        return 1;
    }
    0
}
