//! `waylode worktree <args...>` delegation to `waylode-worktree`.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use waylode_lib::engine::process::find_external_tool_with;

pub fn locate_worktree_binary() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("WAYLODE_WORKTREE_BIN").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe_name = if cfg!(windows) {
        "waylode-worktree.exe"
    } else {
        "waylode-worktree"
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(exe_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        for dir in [
            home.join(".local").join("bin"),
            home.join(".cargo").join("bin"),
        ] {
            let cand = dir.join(exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    find_external_tool_with("waylode-worktree", path_var.as_deref(), home.as_deref())
        .map(PathBuf::from)
}

/// Locates the companion `waylode-rustc` binary beside `waylode`, under `~/.local/bin`
/// or `~/.cargo/bin`, via `WAYLODE_RUSTC_BIN`, or on `PATH`.
pub fn locate_rustc_binary() -> Option<PathBuf> {
    waylode_lib::engine::cow_clone::locate_waylode_rustc_binary()
}

pub fn run(args: &[OsString]) -> i32 {
    let Some(bin) = locate_worktree_binary() else {
        let _ = writeln!(
            std::io::stderr().lock(),
            "waylode worktree: `waylode-worktree` binary not found beside waylode or on PATH"
        );
        return 1;
    };
    match waylode_lib::procguard::run_passthrough(&bin, args) {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "waylode worktree: failed to execute {}: {err}",
                bin.display()
            );
            1
        }
    }
}
