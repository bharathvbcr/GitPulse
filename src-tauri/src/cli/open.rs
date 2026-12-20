// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode open <path>` implementation.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

fn resolve_open_target(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err("open path cannot be empty".into());
    }
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to resolve current directory: {e}"))?
            .join(p)
    };
    let canon = abs
        .canonicalize()
        .map_err(|e| format!("cannot access {}: {e}", abs.display()))?;
    if !canon.is_dir() {
        return Err(format!("not a directory: {}", canon.display()));
    }
    Ok(canon)
}

fn resolve_desktop_executable() -> Result<PathBuf, String> {
    let current = std::env::current_exe()
        .map_err(|err| format!("cannot locate waylode executable: {err}"))?;
    let stem = current
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if !stem.eq_ignore_ascii_case("wl") {
        return Ok(current);
    }
    let desktop_name = if cfg!(windows) {
        "waylode.exe"
    } else {
        "waylode"
    };
    if let Some(dir) = current.parent() {
        let sibling = dir.join(desktop_name);
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    if let Some(found) = crate::engine::process::find_external_tool_with(
        "waylode",
        path_var.as_deref(),
        home.as_deref(),
    ) {
        return Ok(PathBuf::from(found));
    }
    Err(
        "Waylode desktop binary `waylode` not found beside `wl` or on PATH (headless installation)"
            .into(),
    )
}

pub fn run(raw_path: &str) -> i32 {
    let target = match resolve_open_target(raw_path) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "waylode open: {err}");
            return 1;
        }
    };
    let target_str = target.to_string_lossy().into_owned();

    #[cfg(target_os = "macos")]
    if let Some(dir) = crate::path_layout::runtime_dir() {
        use crate::desktop::instance::{claim, Claim, Request, CLAIM_DEADLINE};
        if let Claim::Secondary(owner) = claim(&dir, CLAIM_DEADLINE) {
            let pid = owner.owner_pid();
            if let Err(err) = owner.forward(&Request::Open {
                paths: vec![target_str.clone()],
            }) {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "waylode open: failed to hand off to running Waylode ({pid}): {err}"
                );
                return 1;
            }
            return 0;
        }
    }

    let exe = match resolve_desktop_executable() {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "waylode open: {err}");
            return 1;
        }
    };
    match crate::procguard::spawn_detached(&exe, &[OsString::from(&target_str)]) {
        Ok(_pid) => 0,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "waylode open: failed to launch Waylode: {err}"
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_open_target_validates_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let resolved = resolve_open_target(dir.path().to_str().unwrap()).unwrap();
        assert_eq!(resolved, dir.path().canonicalize().unwrap());

        assert!(resolve_open_target("").is_err());
        assert!(resolve_open_target("/nonexistent/waylode/open/path").is_err());
    }
}
