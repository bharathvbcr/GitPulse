// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode daemon --serve-stdio [--repo <path>]` entrypoint.

use crate::daemon::{serve_stdio, DaemonConfig};
use crate::engine::git_cli::validate_repo;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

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

pub fn run(
    serve_stdio_flag: bool,
    listen_flag: bool,
    socket: Option<&str>,
    repo: Option<&str>,
) -> i32 {
    if !serve_stdio_flag && !listen_flag {
        let _ = writeln!(
            std::io::stderr().lock(),
            "waylode daemon: `--serve-stdio` or `--listen` is required"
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

    let config = DaemonConfig::new(default_repo);
    if serve_stdio_flag {
        if let Err(err) = serve_stdio(config) {
            let _ = writeln!(std::io::stderr().lock(), "waylode daemon: {err}");
            return 1;
        }
        return 0;
    }

    #[cfg(unix)]
    {
        let socket_path = match crate::daemon::resolve_socket_path(socket.map(Path::new)) {
            Ok(p) => p,
            Err(err) => {
                let _ = writeln!(std::io::stderr().lock(), "waylode daemon: {err}");
                return 1;
            }
        };
        match crate::daemon::serve_unix_socket_with_outcome(&socket_path, config) {
            Ok(crate::daemon::DaemonServeOutcome::Shutdown) => 0,
            Ok(crate::daemon::DaemonServeOutcome::Restart(pending)) => {
                if crate::daemon::is_systemd_supervised() {
                    return crate::daemon::SYSTEMD_UPDATE_RESTART_EXIT_CODE;
                }
                use std::os::unix::process::CommandExt;
                let original_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
                // The `wl` the update put beside the new daemon. `current_exe`
                // would name the backup the old one was moved to.
                let exec_bin = pending.binary_path.with_file_name("wl");
                crate::procguard::reap_all(std::time::Duration::from_secs(2));
                let mut restart = std::process::Command::new(&exec_bin);
                restart.args(&original_args);
                crate::cred_broker::hand_over_to_exec(&mut restart);
                let err = restart.exec();
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "waylode daemon: failed to exec '{}': {err}",
                    exec_bin.display()
                );
                1
            }
            Err(err) => {
                let _ = writeln!(std::io::stderr().lock(), "waylode daemon: {err}");
                1
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = socket;
        let _ = writeln!(
            std::io::stderr().lock(),
            "waylode daemon: `--listen` over Unix domain sockets is not supported on this platform"
        );
        1
    }
}
