// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode daemon --serve-stdio [--repo <path>]` entrypoint.

use std::io::Write;
use std::path::{Component, Path, PathBuf};
use waylode_lib::daemon::{serve_stdio, DaemonConfig};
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

pub fn run(serve_stdio_flag: bool, repo: Option<&str>) -> i32 {
    if !serve_stdio_flag {
        let _ = writeln!(
            std::io::stderr().lock(),
            "waylode daemon: `--serve-stdio` is required"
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
    if let Err(err) = serve_stdio(config) {
        let _ = writeln!(std::io::stderr().lock(), "waylode daemon: {err}");
        return 1;
    }
    0
}
